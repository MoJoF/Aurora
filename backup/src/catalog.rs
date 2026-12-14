//! Каталог резервных копий (`STORAGE_V1.md` §6.2, `BACKUP_AND_RECOVERY.md` §12).
//!
//! Журнал JSONL с цепочкой SHA-256: записи только добавляются, состояние копии вычисляется из всех
//! записей о ней. Изменять каталог может только один процесс одновременно (файловая блокировка).

use std::collections::BTreeMap;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use aurora_audit_chain::{AuditLog, OpenOutcome};
use serde::{Deserialize, Serialize};
use tracing::error;

/// Файл каталога.
pub const CATALOG_FILE: &str = "catalog.jsonl";
/// Файл блокировки изменений каталога и копий.
pub const LOCK_FILE: &str = "catalog.lock";
/// Каталог файлов копий.
pub const COPIES_DIR: &str = "copies";

/// Вид копии.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BackupKind {
    /// По расписанию: удаляется политикой хранения.
    Scheduled,
    /// Перед миграцией: удаляет только владелец.
    PreMigration,
    /// По команде владельца: удаляет только владелец.
    Manual,
}

/// Идентичность в копии (`IDENTITY_V1.md` §7): якорь для проверки восстановленной истории.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdentityMark {
    pub aurora_id: uuid::Uuid,
    pub head_seq: i64,
    /// SHA-256 последнего события истории (hex).
    pub head_hash: String,
}

/// Личность в копии (`PERSONALITY_V1.md` §10): последнее событие истории изменений.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonalityMark {
    pub head_seq: i64,
    /// SHA-256 последнего события истории (hex).
    pub head_hash: String,
}

/// Память в копии (`MEMORY_V1.md` §12): последнее событие истории памяти; форма та же, что у личности.
pub type MemoryMark = PersonalityMark;

/// Знания и опыт в копии (`KNOWLEDGE_V1.md` §13): последнее событие истории знаний.
pub type KnowledgeMark = PersonalityMark;

/// Запись каталога.
// Крупнейший вариант — `BackupCreated` с отметками четырёх историй; записей каталога немного (одна на
// операцию резервирования), поэтому упаковка в `Box` не нужна.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", deny_unknown_fields)]
pub enum Event {
    #[serde(rename = "backup.created")]
    BackupCreated {
        backup_id: String,
        kind: BackupKind,
        file: String,
        size_bytes: u64,
        sha256: String,
        schema_version: i64,
        program_version: String,
        row_counts: BTreeMap<String, i64>,
        /// Нет у копий без идентичности (база до PHASE-05 или идентичность не создана).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        identity: Option<IdentityMark>,
        /// Нет у копий без личности (база до PHASE-06 или личность не создана).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        personality: Option<PersonalityMark>,
        /// Нет у копий без памяти (база до PHASE-07 или память пуста).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        memory: Option<MemoryMark>,
        /// Нет у копий без знаний (база до PHASE-11 или знания пусты).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        knowledge: Option<KnowledgeMark>,
        at_unix: u64,
    },
    #[serde(rename = "backup.verified")]
    BackupVerified { backup_id: String, at_unix: u64 },
    #[serde(rename = "backup.verification_failed")]
    BackupVerificationFailed {
        backup_id: String,
        reason: String,
        at_unix: u64,
    },
    #[serde(rename = "backup.deleted")]
    BackupDeleted {
        backup_id: String,
        reason: String,
        at_unix: u64,
    },
    #[serde(rename = "migration.applied")]
    MigrationApplied {
        versions: Vec<i64>,
        pre_migration_backup: Option<String>,
        at_unix: u64,
    },
    #[serde(rename = "migration.failed")]
    MigrationFailed { reason: String, at_unix: u64 },
    #[serde(rename = "restore.completed")]
    RestoreCompleted {
        backup_id: String,
        database: String,
        previous_kept_as: String,
        at_unix: u64,
    },
    #[serde(rename = "restore.failed")]
    RestoreFailed {
        backup_id: String,
        reason: String,
        at_unix: u64,
    },
    /// Цепочка каталога была нарушена: прежний файл сохранён, его копии не считаются проверенными.
    #[serde(rename = "catalog.broken_preserved")]
    CatalogBrokenPreserved {
        preserved_as: String,
        reason: String,
        at_unix: u64,
    },
}

/// Состояние проверки копии.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verification {
    Unverified,
    Verified,
    Failed(String),
}

/// Копия по данным каталога.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Copy {
    pub id: String,
    pub kind: BackupKind,
    pub file: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub schema_version: i64,
    pub row_counts: BTreeMap<String, i64>,
    pub identity: Option<IdentityMark>,
    pub personality: Option<PersonalityMark>,
    pub memory: Option<MemoryMark>,
    pub knowledge: Option<KnowledgeMark>,
    pub created_unix: u64,
    pub verification: Verification,
    pub deleted: bool,
}

/// Имя файла копии; идентификатор — UUID. Иное значение (подделанный каталог) отклоняется:
/// путь к файлу не может выйти за каталог копий.
#[must_use]
pub fn file_name(id: &str) -> Option<String> {
    uuid::Uuid::parse_str(id)
        .ok()
        .map(|u| format!("{}.dump", u.hyphenated()))
}

/// Состояние всех копий: последняя запись о проверке определяет результат.
#[must_use]
pub fn fold(events: &[Event]) -> BTreeMap<String, Copy> {
    let mut copies = BTreeMap::new();
    for event in events {
        match event {
            Event::BackupCreated {
                backup_id,
                kind,
                file,
                size_bytes,
                sha256,
                schema_version,
                row_counts,
                identity,
                personality,
                memory,
                knowledge,
                at_unix,
                ..
            } => {
                copies.insert(
                    backup_id.clone(),
                    Copy {
                        id: backup_id.clone(),
                        kind: *kind,
                        file: file.clone(),
                        size_bytes: *size_bytes,
                        sha256: sha256.clone(),
                        schema_version: *schema_version,
                        row_counts: row_counts.clone(),
                        identity: identity.clone(),
                        personality: personality.clone(),
                        memory: memory.clone(),
                        knowledge: knowledge.clone(),
                        created_unix: *at_unix,
                        verification: Verification::Unverified,
                        deleted: false,
                    },
                );
            }
            Event::BackupVerified { backup_id, .. } => {
                if let Some(c) = copies.get_mut(backup_id) {
                    c.verification = Verification::Verified;
                }
            }
            Event::BackupVerificationFailed {
                backup_id, reason, ..
            } => {
                if let Some(c) = copies.get_mut(backup_id) {
                    c.verification = Verification::Failed(reason.clone());
                }
            }
            Event::BackupDeleted { backup_id, .. } => {
                if let Some(c) = copies.get_mut(backup_id) {
                    c.deleted = true;
                }
            }
            _ => {}
        }
    }
    copies
}

/// Плановые копии к удалению: старше `keep` последних, и только если среди оставшихся есть проверенная
/// (`STORAGE_V1.md` §6.4). Копии перед миграцией и ручные не удаляются никогда.
#[must_use]
pub fn retention(copies: &BTreeMap<String, Copy>, keep: usize) -> Vec<String> {
    let mut scheduled: Vec<&Copy> = copies
        .values()
        .filter(|c| c.kind == BackupKind::Scheduled && !c.deleted)
        .collect();
    scheduled.sort_by(|a, b| b.created_unix.cmp(&a.created_unix).then(b.id.cmp(&a.id)));
    let (kept, older) = scheduled.split_at(keep.min(scheduled.len()));
    if !kept
        .iter()
        .any(|c| c.verification == Verification::Verified)
    {
        return Vec::new();
    }
    older.iter().map(|c| c.id.clone()).collect()
}

/// Исключительный доступ к каталогу и копиям на время операции.
#[derive(Debug)]
pub struct CatalogLock {
    _file: File,
}

impl CatalogLock {
    /// Ждёт освобождения каталога другим процессом (плановая копия, команда владельца).
    ///
    /// # Errors
    /// Ошибка файла блокировки или ожидание дольше `timeout`.
    pub async fn acquire(dir: &Path, timeout: Duration) -> io::Result<Self> {
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(LOCK_FILE))?;
        let started = std::time::Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self { _file: file }),
                Err(std::fs::TryLockError::WouldBlock) if started.elapsed() < timeout => {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
                Err(std::fs::TryLockError::WouldBlock) => {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "каталог занят другой операцией",
                    ));
                }
                Err(std::fs::TryLockError::Error(e)) => return Err(e),
            }
        }
    }
}

/// Каталог, открытый под блокировкой.
#[derive(Debug)]
pub struct Catalog {
    log: AuditLog,
    events: Vec<Event>,
}

impl Catalog {
    /// Открывает каталог. Нарушенная цепочка сохраняется отдельным файлом; новый каталог начинается
    /// с записи об этом, и прежние копии в нём не числятся (не считаются проверенными).
    ///
    /// # Errors
    /// Ошибки ввода-вывода или неизвестный формат записи.
    pub fn open(dir: &Path, _lock: &CatalogLock, now_unix: u64) -> io::Result<Self> {
        let path = dir.join(CATALOG_FILE);
        let (log, outcome) = AuditLog::open(&path, now_unix)?;
        let mut catalog = Self {
            log,
            events: Vec::new(),
        };
        match outcome {
            OpenOutcome::Verified => {
                let entries = aurora_audit_chain::read_entries(&path)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
                for entry in entries {
                    let event: Event = serde_json::from_value(entry).map_err(|e| {
                        io::Error::new(io::ErrorKind::InvalidData, format!("запись каталога: {e}"))
                    })?;
                    catalog.events.push(event);
                }
            }
            OpenOutcome::BrokenPreserved {
                error,
                preserved_as,
            } => {
                error!(
                    reason = %error,
                    preserved_as = %preserved_as.display(),
                    "цепочка каталога копий нарушена: прежние копии не считаются проверенными до решения владельца"
                );
                catalog.append(Event::CatalogBrokenPreserved {
                    preserved_as: preserved_as.display().to_string(),
                    reason: error.to_string(),
                    at_unix: now_unix,
                })?;
            }
        }
        Ok(catalog)
    }

    /// Добавляет запись (с `fsync`).
    ///
    /// # Errors
    /// Ошибки ввода-вывода.
    pub fn append(&mut self, event: Event) -> io::Result<()> {
        let value = serde_json::to_value(&event)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
        self.log.append(value)?;
        self.events.push(event);
        Ok(())
    }

    /// Все записи по порядку.
    #[must_use]
    pub fn events(&self) -> &[Event] {
        &self.events
    }

    /// Состояние копий.
    #[must_use]
    pub fn copies(&self) -> BTreeMap<String, Copy> {
        fold(&self.events)
    }

    /// Путь к журналу каталога.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.log.path().to_path_buf()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn created(id: &str, kind: BackupKind, at: u64) -> Event {
        Event::BackupCreated {
            backup_id: id.into(),
            kind,
            file: format!("{id}.dump"),
            size_bytes: 1,
            sha256: "00".into(),
            schema_version: 1,
            program_version: "0.0.1".into(),
            row_counts: BTreeMap::new(),
            identity: None,
            personality: None,
            memory: None,
            knowledge: None,
            at_unix: at,
        }
    }

    fn verified(id: &str) -> Event {
        Event::BackupVerified {
            backup_id: id.into(),
            at_unix: 0,
        }
    }

    #[test]
    fn latest_verification_wins() {
        let events = vec![
            created("a", BackupKind::Scheduled, 1),
            verified("a"),
            Event::BackupVerificationFailed {
                backup_id: "a".into(),
                reason: "контрольная сумма".into(),
                at_unix: 2,
            },
        ];
        let copies = fold(&events);
        assert!(matches!(copies["a"].verification, Verification::Failed(_)));
    }

    #[test]
    fn retention_keeps_recent_and_never_owner_copies() {
        let mut events = Vec::new();
        for (i, id) in ["s1", "s2", "s3", "s4", "s5"].iter().enumerate() {
            events.push(created(id, BackupKind::Scheduled, i as u64));
        }
        events.push(created("m", BackupKind::Manual, 0));
        events.push(created("p", BackupKind::PreMigration, 0));
        // Ни одна из оставляемых копий не проверена — ничего не удаляется.
        assert!(retention(&fold(&events), 3).is_empty());
        events.push(verified("s4"));
        let mut gone = retention(&fold(&events), 3);
        gone.sort();
        assert_eq!(gone, vec!["s1".to_string(), "s2".to_string()]);
        events.push(Event::BackupDeleted {
            backup_id: "s1".into(),
            reason: "политика".into(),
            at_unix: 9,
        });
        assert_eq!(retention(&fold(&events), 3), vec!["s2".to_string()]);
    }

    #[test]
    fn records_before_identity_still_parse_and_mark_round_trips() {
        // Запись PHASE-04 без поля `identity`.
        let old = "{\"event\":\"backup.created\",\"backup_id\":\"a\",\"kind\":\"manual\",\
                   \"file\":\"a.dump\",\"size_bytes\":1,\"sha256\":\"00\",\"schema_version\":1,\
                   \"program_version\":\"0.0.1\",\"row_counts\":{},\"at_unix\":1}";
        let event: Event = serde_json::from_str(old).unwrap();
        assert_eq!(fold(&[event])["a"].identity, None);

        let mark = IdentityMark {
            aurora_id: uuid::Uuid::now_v7(),
            head_seq: 2,
            head_hash: "ab".repeat(32),
        };
        let mut event = created("b", BackupKind::Manual, 1);
        if let Event::BackupCreated { identity, .. } = &mut event {
            *identity = Some(mark.clone());
        }
        let text = serde_json::to_string(&event).unwrap();
        let parsed: Event = serde_json::from_str(&text).unwrap();
        assert_eq!(fold(&[parsed])["b"].identity, Some(mark));
        // Без идентичности поле не записывается: формат записей PHASE-04 не меняется.
        let plain = serde_json::to_string(&created("c", BackupKind::Manual, 1)).unwrap();
        assert!(!plain.contains("identity"));
        assert!(!plain.contains("personality"));
        assert!(!plain.contains("memory"));
        assert!(!plain.contains("knowledge"));
    }

    #[test]
    fn records_before_personality_still_parse_and_mark_round_trips() {
        // Запись PHASE-05: идентичность есть, личности нет.
        let old = "{\"event\":\"backup.created\",\"backup_id\":\"a\",\"kind\":\"manual\",\
                   \"file\":\"a.dump\",\"size_bytes\":1,\"sha256\":\"00\",\"schema_version\":2,\
                   \"program_version\":\"0.0.1\",\"row_counts\":{},\"identity\":{\"aurora_id\":\
                   \"00000000-0000-0000-0000-000000000000\",\"head_seq\":1,\"head_hash\":\"ab\"},\
                   \"at_unix\":1}";
        let event: Event = serde_json::from_str(old).unwrap();
        assert_eq!(fold(&[event])["a"].personality, None);

        let mark = PersonalityMark {
            head_seq: 3,
            head_hash: "cd".repeat(32),
        };
        let mut event = created("b", BackupKind::Manual, 1);
        if let Event::BackupCreated { personality, .. } = &mut event {
            *personality = Some(mark.clone());
        }
        let text = serde_json::to_string(&event).unwrap();
        let parsed: Event = serde_json::from_str(&text).unwrap();
        assert_eq!(fold(&[parsed])["b"].personality, Some(mark));
    }

    #[test]
    fn records_before_memory_still_parse_and_mark_round_trips() {
        // Запись PHASE-06: идентичность и личность есть, памяти нет.
        let old = "{\"event\":\"backup.created\",\"backup_id\":\"a\",\"kind\":\"manual\",\
                   \"file\":\"a.dump\",\"size_bytes\":1,\"sha256\":\"00\",\"schema_version\":3,\
                   \"program_version\":\"0.0.1\",\"row_counts\":{},\"personality\":{\"head_seq\":1,\
                   \"head_hash\":\"ab\"},\"at_unix\":1}";
        let event: Event = serde_json::from_str(old).unwrap();
        let copy = &fold(&[event])["a"];
        assert!(copy.personality.is_some());
        assert_eq!(copy.memory, None);

        let mark = MemoryMark {
            head_seq: 7,
            head_hash: "ef".repeat(32),
        };
        let mut event = created("b", BackupKind::Manual, 1);
        if let Event::BackupCreated { memory, .. } = &mut event {
            *memory = Some(mark.clone());
        }
        let text = serde_json::to_string(&event).unwrap();
        let parsed: Event = serde_json::from_str(&text).unwrap();
        assert_eq!(fold(&[parsed])["b"].memory, Some(mark));
    }

    #[test]
    fn records_before_knowledge_still_parse_and_mark_round_trips() {
        // Запись PHASE-10: знания не отмечены, формат PHASE-10 читается.
        let old = "{\"event\":\"backup.created\",\"backup_id\":\"a\",\"kind\":\"manual\",\
                   \"file\":\"a.dump\",\"size_bytes\":1,\"sha256\":\"00\",\"schema_version\":6,\
                   \"program_version\":\"0.0.1\",\"row_counts\":{},\"memory\":{\"head_seq\":4,\
                   \"head_hash\":\"ab\"},\"at_unix\":1}";
        let event: Event = serde_json::from_str(old).unwrap();
        let copy = &fold(&[event])["a"];
        assert!(copy.memory.is_some());
        assert_eq!(copy.knowledge, None);

        let mark = KnowledgeMark {
            head_seq: 9,
            head_hash: "12".repeat(32),
        };
        let mut event = created("b", BackupKind::Manual, 1);
        if let Event::BackupCreated { knowledge, .. } = &mut event {
            *knowledge = Some(mark.clone());
        }
        let text = serde_json::to_string(&event).unwrap();
        let parsed: Event = serde_json::from_str(&text).unwrap();
        assert_eq!(fold(&[parsed])["b"].knowledge, Some(mark));
    }

    #[test]
    fn file_name_rejects_paths() {
        let id = uuid::Uuid::now_v7().to_string();
        assert_eq!(file_name(&id), Some(format!("{id}.dump")));
        assert_eq!(file_name("../../etc/passwd"), None);
        assert_eq!(file_name("x/y"), None);
    }

    #[test]
    fn events_round_trip_and_survive_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let lock = rt
            .block_on(CatalogLock::acquire(dir.path(), Duration::from_secs(1)))
            .unwrap();
        let mut catalog = Catalog::open(dir.path(), &lock, 1).unwrap();
        catalog.append(created("a", BackupKind::Manual, 5)).unwrap();
        catalog.append(verified("a")).unwrap();
        drop(catalog);
        let catalog = Catalog::open(dir.path(), &lock, 2).unwrap();
        assert_eq!(catalog.events().len(), 2);
        assert_eq!(catalog.copies()["a"].verification, Verification::Verified);
    }

    #[test]
    fn broken_catalog_forgets_previous_copies() {
        let dir = tempfile::tempdir().unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let lock = rt
            .block_on(CatalogLock::acquire(dir.path(), Duration::from_secs(1)))
            .unwrap();
        let mut catalog = Catalog::open(dir.path(), &lock, 1).unwrap();
        catalog.append(created("a", BackupKind::Manual, 5)).unwrap();
        catalog.append(verified("a")).unwrap();
        drop(catalog);
        let path = dir.path().join(CATALOG_FILE);
        let text = std::fs::read_to_string(&path)
            .unwrap()
            .replace("manual", "scheduled");
        std::fs::write(&path, text).unwrap();
        let catalog = Catalog::open(dir.path(), &lock, 2).unwrap();
        assert!(catalog.copies().is_empty());
        assert!(matches!(
            catalog.events()[0],
            Event::CatalogBrokenPreserved { .. }
        ));
    }

    #[test]
    fn second_holder_waits_for_lock() {
        let dir = tempfile::tempdir().unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let first = rt
            .block_on(CatalogLock::acquire(dir.path(), Duration::from_secs(1)))
            .unwrap();
        let second = rt.block_on(CatalogLock::acquire(dir.path(), Duration::from_millis(600)));
        assert_eq!(second.unwrap_err().kind(), io::ErrorKind::TimedOut);
        drop(first);
        assert!(
            rt.block_on(CatalogLock::acquire(dir.path(), Duration::from_secs(1)))
                .is_ok()
        );
    }
}
