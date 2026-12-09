//! Audit System ядра (`AUTHORIZATION_PROCESS.md` §4, `AUDIT_AND_PRIVACY.md` §5, ADR-0012).
//!
//! Ядро не хранит свой аудит само: в рабочем окружении записи уходят guardian, который дописывает их
//! в журнал с цепочкой хешей и недоступен Авроре для изменения. Локальный файл — только для разработки.

use std::path::Path;
use std::sync::{Arc, Mutex};

use aurora_audit_chain::{AuditLog, OpenOutcome};
use aurora_owner_auth::{AuditHead, unix_now};
use uuid::Uuid;

use crate::component::BoxFuture;

/// Ошибка записи аудита.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AuditError {
    #[error("ошибка записи журнала аудита: {0}")]
    Write(String),
    #[error("хранилище аудита недоступно: {0}")]
    Unavailable(String),
}

/// Хранилище записей аудита. Запись считается сделанной, только когда хранилище подтвердило её
/// сохранение (для guardian — после `fsync`).
pub trait AuditSink: Send + Sync + std::fmt::Debug {
    fn append(&self, entry: serde_json::Value) -> BoxFuture<'_, Result<AuditHead, AuditError>>;
}

/// Журнал аудита ядра.
#[derive(Debug, Clone)]
pub struct AuditTrail {
    sink: Arc<dyn AuditSink>,
}

impl AuditTrail {
    #[must_use]
    pub fn new(sink: Arc<dyn AuditSink>) -> Self {
        Self { sink }
    }

    /// Записывает событие. Обязательные поля (`AUDIT_AND_PRIVACY.md` §5.1) дополняются здесь:
    /// идентификатор, тип, категория, время, источник, важность.
    ///
    /// # Errors
    /// [`AuditError`], если хранилище не подтвердило запись.
    pub async fn record(
        &self,
        event: &str,
        category: &str,
        fields: serde_json::Value,
    ) -> Result<AuditHead, AuditError> {
        let mut entry = match fields {
            serde_json::Value::Object(map) => map,
            _ => serde_json::Map::new(),
        };
        entry.insert("event_id".into(), Uuid::now_v7().to_string().into());
        entry.insert("event".into(), event.into());
        entry.insert("category".into(), category.into());
        entry.insert("time_unix".into(), unix_now().into());
        entry.insert("source".into(), "core".into());
        entry.entry("severity").or_insert_with(|| "high".into());
        self.sink.append(serde_json::Value::Object(entry)).await
    }
}

/// Локальный журнал с цепочкой хешей — для разработки и запуска без guardian.
/// Аврора может изменить такой файл, поэтому в рабочем окружении он запрещён (TASK-0040).
#[derive(Debug)]
pub struct FileSink {
    log: Mutex<AuditLog>,
}

impl FileSink {
    /// Открывает (или создаёт) журнал. Нарушенный журнал сохраняется рядом, начинается новый.
    ///
    /// # Errors
    /// [`AuditError::Unavailable`] при ошибке ввода-вывода.
    pub fn open(path: &Path) -> Result<Self, AuditError> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| AuditError::Unavailable(e.to_string()))?;
        }
        let (log, outcome) =
            AuditLog::open(path, unix_now()).map_err(|e| AuditError::Unavailable(e.to_string()))?;
        if let OpenOutcome::BrokenPreserved {
            error,
            preserved_as,
        } = outcome
        {
            tracing::error!(%error, preserved_as = %preserved_as.display(), "журнал аудита нарушен, начат новый");
        }
        Ok(Self {
            log: Mutex::new(log),
        })
    }
}

impl AuditSink for FileSink {
    fn append(&self, entry: serde_json::Value) -> BoxFuture<'_, Result<AuditHead, AuditError>> {
        let result = self
            .log
            .lock()
            .map_err(|_| AuditError::Unavailable("журнал заблокирован после сбоя".into()))
            .and_then(|mut log| {
                log.append(entry)
                    .map_err(|e| AuditError::Write(e.to_string()))
            });
        Box::pin(std::future::ready(result))
    }
}

/// Переменная окружения с путём к сокету аудита guardian (задаёт guardian).
pub const ENV_AUDIT_SOCKET: &str = "AURORA_AUDIT_SOCKET";

/// Время ожидания подтверждения записи от guardian.
#[cfg(unix)]
const GUARDIAN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Журнал guardian: запись передаётся строкой JSON, guardian отвечает `ok <seq> <hash>` после `fsync`
/// или `err <причина>`. Записанное ядро изменить не может (ADR-0012).
#[cfg(unix)]
#[derive(Debug)]
pub struct GuardianSink {
    path: std::path::PathBuf,
    connection: tokio::sync::Mutex<Option<tokio::io::BufReader<tokio::net::UnixStream>>>,
}

#[cfg(unix)]
impl GuardianSink {
    #[must_use]
    pub fn new(path: std::path::PathBuf) -> Self {
        Self {
            path,
            connection: tokio::sync::Mutex::new(None),
        }
    }

    async fn exchange(&self, line: String) -> Result<AuditHead, AuditError> {
        use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};
        let mut connection = self.connection.lock().await;
        let mut last_error = String::new();
        // Вторая попытка — после переподключения (guardian мог перезапуститься).
        for _ in 0..2 {
            if connection.is_none() {
                match tokio::net::UnixStream::connect(&self.path).await {
                    Ok(stream) => *connection = Some(tokio::io::BufReader::new(stream)),
                    Err(e) => {
                        return Err(AuditError::Unavailable(format!(
                            "{}: {e}",
                            self.path.display()
                        )));
                    }
                }
            }
            let Some(stream) = connection.as_mut() else {
                continue;
            };
            let attempt = async {
                stream.get_mut().write_all(line.as_bytes()).await?;
                let mut reply = String::new();
                stream.read_line(&mut reply).await?;
                Ok::<_, std::io::Error>(reply)
            };
            match tokio::time::timeout(GUARDIAN_TIMEOUT, attempt).await {
                Ok(Ok(reply)) if !reply.is_empty() => return parse_reply(reply.trim_end()),
                Ok(Ok(_)) => last_error = "guardian закрыл соединение".into(),
                Ok(Err(e)) => last_error = e.to_string(),
                Err(_) => last_error = "guardian не ответил вовремя".into(),
            }
            *connection = None;
        }
        Err(AuditError::Unavailable(last_error))
    }
}

#[cfg(unix)]
fn parse_reply(reply: &str) -> Result<AuditHead, AuditError> {
    let mut parts = reply.splitn(3, ' ');
    match (parts.next(), parts.next(), parts.next()) {
        (Some("ok"), Some(seq), Some(hash)) => seq
            .parse()
            .map(|seq| AuditHead {
                seq,
                hash: hash.to_string(),
            })
            .map_err(|_| AuditError::Write(format!("некорректный ответ guardian: {reply}"))),
        (Some("err"), ..) => Err(AuditError::Write(reply.to_string())),
        _ => Err(AuditError::Write(format!(
            "некорректный ответ guardian: {reply}"
        ))),
    }
}

#[cfg(unix)]
impl AuditSink for GuardianSink {
    fn append(&self, entry: serde_json::Value) -> BoxFuture<'_, Result<AuditHead, AuditError>> {
        Box::pin(async move {
            let mut line =
                serde_json::to_string(&entry).map_err(|e| AuditError::Write(e.to_string()))?;
            line.push('\n');
            self.exchange(line).await
        })
    }
}

/// Открывает хранилище аудита по конфигурации.
///
/// # Errors
/// [`AuditError::Unavailable`], если хранилище не открыть или оно не поддерживается на этой ОС.
pub fn open(
    config: &crate::config::AuditConfig,
    socket: Option<std::path::PathBuf>,
) -> Result<AuditTrail, AuditError> {
    use crate::config::AuditSinkKind;
    match (config.sink, &config.file_path) {
        (AuditSinkKind::File, Some(path)) => Ok(AuditTrail::new(Arc::new(FileSink::open(path)?))),
        (AuditSinkKind::File, None) => {
            Err(AuditError::Unavailable("не указан audit.file_path".into()))
        }
        (AuditSinkKind::Guardian, _) => {
            let socket = socket.ok_or_else(|| {
                AuditError::Unavailable(format!(
                    "не задана {ENV_AUDIT_SOCKET} (её задаёт guardian)"
                ))
            })?;
            #[cfg(unix)]
            {
                Ok(AuditTrail::new(Arc::new(GuardianSink::new(socket))))
            }
            #[cfg(not(unix))]
            {
                let _ = socket;
                Err(AuditError::Unavailable(
                    "аудит через guardian поддерживается только на Unix".into(),
                ))
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// Хранилище в памяти.
    #[derive(Debug, Default)]
    pub(crate) struct MemorySink {
        entries: Mutex<Vec<serde_json::Value>>,
    }

    impl MemorySink {
        pub(crate) fn entries(&self) -> Vec<serde_json::Value> {
            self.entries.lock().unwrap().clone()
        }
    }

    impl AuditSink for MemorySink {
        fn append(&self, entry: serde_json::Value) -> BoxFuture<'_, Result<AuditHead, AuditError>> {
            let mut entries = self.entries.lock().unwrap();
            entries.push(entry);
            let head = AuditHead {
                seq: entries.len() as u64,
                hash: String::new(),
            };
            Box::pin(std::future::ready(Ok(head)))
        }
    }

    /// Недоступное хранилище.
    #[derive(Debug)]
    pub(crate) struct FailingSink;

    impl AuditSink for FailingSink {
        fn append(&self, _: serde_json::Value) -> BoxFuture<'_, Result<AuditHead, AuditError>> {
            Box::pin(std::future::ready(Err(AuditError::Unavailable(
                "испытание".into(),
            ))))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn file_sink_writes_verifiable_chain() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit").join("core-audit.jsonl");
        let trail = AuditTrail::new(Arc::new(FileSink::open(&path).unwrap()));
        trail
            .record(
                "authorization",
                "authorization",
                serde_json::json!({"result": "allow"}),
            )
            .await
            .unwrap();
        let head = trail
            .record("operation", "operation", serde_json::json!({}))
            .await
            .unwrap();
        assert_eq!(head.seq, 2);
        assert_eq!(aurora_audit_chain::verify_file(&path).unwrap(), Some(head));
    }
}
