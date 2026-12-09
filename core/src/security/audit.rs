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
