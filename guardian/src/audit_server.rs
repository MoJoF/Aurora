//! Приём записей аудита ядра (ADR-0012, `AUTHORIZATION_PROCESS.md` §4).
//!
//! Ядро передаёт строки JSON через локальный сокет; guardian не интерпретирует их, а дописывает как
//! непрозрачную строку в собственный журнал `core-audit.jsonl` с цепочкой хешей и отвечает
//! `ok <seq> <hash>` после `fsync` или `err <причина>`. Каталог журнала недоступен `aurora`, поэтому
//! записанное ядро изменить или удалить не может.

use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};

use aurora_audit_chain::AuditLog;
use serde_json::json;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tracing::{error, warn};

/// Имя журнала записей ядра в каталоге состояния guardian.
pub const CORE_AUDIT_FILE: &str = "core-audit.jsonl";
/// Наибольший размер одной записи ядра.
pub const MAX_RECORD_BYTES: usize = 16 * 1024;
/// Предел размера журнала ядра: ядро не может заполнить диск guardian (аварийный журнал важнее).
/// По достижении записи отклоняются, и защищённые операции ядра запрещаются (безопасный отказ).
pub const MAX_CORE_AUDIT_BYTES: u64 = 100 * 1024 * 1024;

/// Открывает сокет: старый файл сокета удаляется, права `0666` — подключиться может `aurora`.
///
/// # Errors
/// Ошибка ввода-вывода.
pub fn bind(path: &Path) -> io::Result<UnixListener> {
    use std::os::unix::fs::PermissionsExt as _;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666))?;
    Ok(listener)
}

/// Принимает соединения ядра.
pub async fn serve(listener: UnixListener, log: Arc<Mutex<AuditLog>>) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                let log = Arc::clone(&log);
                tokio::spawn(async move { handle(stream, &log).await });
            }
            Err(e) => {
                warn!(error = %e, "ошибка приёма соединения аудита");
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        }
    }
}

async fn handle(stream: UnixStream, log: &Mutex<AuditLog>) {
    let (read, mut write) = stream.into_split();
    let mut reader = BufReader::new(read);
    let mut line = Vec::new();
    loop {
        line.clear();
        let limit = u64::try_from(MAX_RECORD_BYTES).unwrap_or(u64::MAX) + 1;
        match (&mut reader).take(limit).read_until(b'\n', &mut line).await {
            Ok(0) => return,
            Ok(_) => {}
            Err(e) => {
                warn!(error = %e, "ошибка чтения записи аудита");
                return;
            }
        }
        if line.last() != Some(&b'\n') {
            // Запись больше предела или оборвана: соединение закрывается, чтобы не разбирать остаток как запись.
            let _ = write.write_all(b"err record too large\n").await;
            return;
        }
        line.pop();
        let reply = append(log, &line);
        if write.write_all(reply.as_bytes()).await.is_err() {
            return;
        }
    }
}

/// Дописывает запись и формирует ответ.
fn append(log: &Mutex<AuditLog>, record: &[u8]) -> String {
    let Ok(record) = std::str::from_utf8(record) else {
        return "err record is not utf-8\n".into();
    };
    if record.trim().is_empty() {
        return "err empty record\n".into();
    }
    let Ok(mut log) = log.lock() else {
        return "err journal unavailable\n".into();
    };
    match std::fs::metadata(log.path()) {
        Ok(meta) if meta.len() >= MAX_CORE_AUDIT_BYTES => {
            error!("журнал аудита ядра достиг предела размера: записи отклоняются");
            return "err journal size limit reached\n".into();
        }
        Err(e) => return format!("err {e}\n"),
        Ok(_) => {}
    }
    match log.append(json!({ "core_record": record })) {
        Ok(head) => format!("ok {} {}\n", head.seq, head.hash),
        Err(e) => {
            error!(error = %e, "не удалось записать аудит ядра");
            format!("err {e}\n")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn exchange(stream: &mut BufReader<UnixStream>, line: &[u8]) -> String {
        stream.get_mut().write_all(line).await.unwrap();
        let mut reply = String::new();
        stream.read_line(&mut reply).await.unwrap();
        reply
    }

    #[tokio::test]
    async fn records_are_chained_and_acknowledged() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("run").join("audit.sock");
        let journal = dir.path().join(CORE_AUDIT_FILE);
        let (log, _) = AuditLog::open(&journal, 1).unwrap();
        let listener = bind(&socket).unwrap();
        tokio::spawn(serve(listener, Arc::new(Mutex::new(log))));

        let mut stream = BufReader::new(UnixStream::connect(&socket).await.unwrap());
        assert!(
            exchange(&mut stream, b"{\"event\":\"a\"}\n")
                .await
                .starts_with("ok 1 ")
        );
        assert!(
            exchange(&mut stream, b"{\"event\":\"b\"}\n")
                .await
                .starts_with("ok 2 ")
        );
        assert!(exchange(&mut stream, b"\n").await.starts_with("err"));
        assert_eq!(
            aurora_audit_chain::verify_file(&journal)
                .unwrap()
                .unwrap()
                .seq,
            2
        );

        let mut big = vec![b'x'; MAX_RECORD_BYTES + 10];
        big.push(b'\n');
        assert!(exchange(&mut stream, &big).await.starts_with("err"));
        // После слишком большой записи соединение закрыто; новое работает.
        let mut stream = BufReader::new(UnixStream::connect(&socket).await.unwrap());
        assert!(exchange(&mut stream, b"{}\n").await.starts_with("ok 3 "));
    }

    #[tokio::test]
    async fn stale_socket_file_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("audit.sock");
        std::fs::write(&socket, b"stale").unwrap();
        assert!(bind(&socket).is_ok());
    }
}
