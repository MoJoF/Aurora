//! Канал команд: одна строка JSON в запросе, одна в ответе (`EMERGENCY_STOP_PROTOCOL.md` §5).

use std::sync::Arc;
use std::time::Duration;

use aurora_owner_auth::{MAX_REQUEST_BYTES, Reply, ReplyStatus};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, mpsc, oneshot};
use tracing::{debug, warn};

use crate::controller::Request;

/// Наибольшее число одновременно обслуживаемых соединений.
const MAX_CONNECTIONS: usize = 8;
/// Время на получение запроса.
const READ_TIMEOUT: Duration = Duration::from_secs(10);
/// Время на ответ: аварийная остановка включает ожидание `grace_period` и зачистку.
const REPLY_TIMEOUT: Duration = Duration::from_secs(300);

/// Принимает соединения и передаёт запросы контроллеру. Работает, пока жив контроллер.
pub async fn serve(listener: TcpListener, requests: mpsc::Sender<Request>) {
    let limit = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        if requests.is_closed() {
            return;
        }
        let (stream, peer) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(e) => {
                warn!(error = %e, "ошибка приёма соединения");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let Ok(permit) = Arc::clone(&limit).try_acquire_owned() else {
            warn!(%peer, "слишком много соединений, соединение закрыто");
            continue;
        };
        let requests = requests.clone();
        tokio::spawn(async move {
            handle_connection(stream, requests).await;
            drop(permit);
        });
    }
}

async fn handle_connection(stream: TcpStream, requests: mpsc::Sender<Request>) {
    let (read, mut write) = stream.into_split();
    let reply = match read_request(read).await {
        Err(reply) => reply,
        Ok(bytes) => {
            let (reply_tx, reply_rx) = oneshot::channel();
            if requests
                .send(Request {
                    bytes,
                    reply: reply_tx,
                })
                .await
                .is_err()
            {
                Reply::new(ReplyStatus::Error, "контроллер недоступен")
            } else {
                match tokio::time::timeout(REPLY_TIMEOUT, reply_rx).await {
                    Ok(Ok(reply)) => reply,
                    Ok(Err(_)) => Reply::new(ReplyStatus::Error, "контроллер не ответил"),
                    Err(_) => Reply::new(ReplyStatus::Error, "истекло время ответа"),
                }
            }
        }
    };
    match serde_json::to_string(&reply) {
        Ok(mut line) => {
            line.push('\n');
            if let Err(e) = write.write_all(line.as_bytes()).await {
                debug!(error = %e, "ответ не отправлен");
            }
            let _ = write.shutdown().await;
        }
        Err(e) => warn!(error = %e, "ответ не сериализован"),
    }
}

/// Читает одну строку не длиннее [`MAX_REQUEST_BYTES`].
async fn read_request(read: tokio::net::tcp::OwnedReadHalf) -> Result<Vec<u8>, Reply> {
    let limit = u64::try_from(MAX_REQUEST_BYTES).unwrap_or(u64::MAX) + 1;
    let mut reader = BufReader::new(read.take(limit));
    let mut bytes = Vec::new();
    match tokio::time::timeout(READ_TIMEOUT, reader.read_until(b'\n', &mut bytes)).await {
        Err(_) => Err(Reply::new(
            ReplyStatus::Rejected,
            "истекло время получения запроса",
        )),
        Ok(Err(e)) => Err(Reply::new(
            ReplyStatus::Rejected,
            format!("ошибка чтения: {e}"),
        )),
        Ok(Ok(_)) => {
            if bytes.last() == Some(&b'\n') {
                bytes.pop();
            } else if bytes.len() > MAX_REQUEST_BYTES {
                return Err(Reply::new(
                    ReplyStatus::Rejected,
                    "запрос больше допустимого размера",
                ));
            }
            Ok(bytes)
        }
    }
}
