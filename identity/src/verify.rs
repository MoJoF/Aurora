//! Проверка целостности идентичности (`IDENTITY_V1.md` §6).
//!
//! Проверка не доверяет ни одному полю: номера, хеши, нагрузки, подписи и запись идентичности сверяются
//! друг с другом. Якорь доверия — внешний (ключ из секрета ядра или сведения каталога копий): он
//! сверяется отдельно, потому что самосогласованную историю можно подделать целиком.

use aurora_storage::identity::{EventRecord, IdentityRecord};
use uuid::Uuid;

use crate::event::{self, Change, FORMAT, Payload};
use crate::key::{IdentityPublicKey, IdentitySigningKey};

/// Нарушение целостности. `seq` — номер события, на котором проверка остановилась.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IntegrityError {
    #[error("история идентичности пуста")]
    EmptyHistory,
    #[error("событие {seq}: ожидался номер {expected}")]
    Sequence { seq: i64, expected: i64 },
    #[error("событие {seq}: хеш не совпадает с нагрузкой")]
    Hash { seq: i64 },
    #[error("событие {seq}: нагрузка не разбирается: {reason}")]
    Malformed { seq: i64, reason: String },
    #[error("событие {seq}: неизвестная версия формата {format}")]
    Format { seq: i64, format: u32 },
    #[error("событие {seq}: принадлежит другой идентичности {aurora_id}")]
    ForeignEvent { seq: i64, aurora_id: Uuid },
    #[error("событие {seq}: поле `{field}` строки не совпадает с подписанной нагрузкой")]
    Column { seq: i64, field: &'static str },
    #[error("событие {seq}: цепочка хешей разорвана")]
    BrokenChain { seq: i64 },
    #[error("событие {seq}: недопустимое событие: {reason}")]
    UnexpectedChange { seq: i64, reason: &'static str },
    #[error("событие {seq}: недопустимый открытый ключ")]
    InvalidKey { seq: i64 },
    #[error("событие {seq}: подпись неверна")]
    Signature { seq: i64 },
    #[error("запись идентичности не совпадает с историей: `{field}`")]
    Record { field: &'static str },
}

/// Последнее событие истории.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryHead {
    pub seq: i64,
    pub hash: Vec<u8>,
}

/// Идентичность, прошедшая проверку.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedIdentity {
    pub aurora_id: Uuid,
    pub official_name: String,
    pub created_at_ms: i64,
    pub identity_version: i64,
    /// Открытые ключи по версиям: индекс 0 — версия 1. Последний — текущий.
    keys: Vec<IdentityPublicKey>,
    /// Время введения каждой версии ключа, мс Unix (тот же порядок, что `keys`).
    keys_introduced_at_ms: Vec<i64>,
    pub head: HistoryHead,
    /// Версия записи идентичности (для изменения с проверкой одновременности).
    pub record_version: i64,
    /// Время последнего события, мс Unix.
    pub last_event_at_ms: i64,
}

/// Ключ из секрета не подтверждает идентичность.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeyMismatch {
    #[error("ключ из секрета — прежний ключ версии {used}, текущая версия ключа {current}")]
    Outdated { used: i32, current: i32 },
    #[error("ключ из секрета не принадлежит этой идентичности (текущая версия ключа {current})")]
    Unknown { current: i32 },
}

impl VerifiedIdentity {
    /// Версия текущего ключа.
    #[must_use]
    pub fn key_version(&self) -> i32 {
        i32::try_from(self.keys.len()).unwrap_or(i32::MAX)
    }

    /// Текущий открытый ключ.
    #[must_use]
    pub fn current_key(&self) -> &IdentityPublicKey {
        // Проверка гарантирует хотя бы один ключ (событие создания).
        &self.keys[self.keys.len() - 1]
    }

    /// Версия ключа, если он когда-либо принадлежал идентичности.
    #[must_use]
    pub fn key_version_of(&self, key: &IdentityPublicKey) -> Option<i32> {
        self.keys
            .iter()
            .position(|k| k == key)
            .and_then(|i| i32::try_from(i + 1).ok())
    }

    /// Открытый ключ версии `version`.
    #[must_use]
    pub fn key(&self, version: i32) -> Option<&IdentityPublicKey> {
        usize::try_from(version)
            .ok()
            .and_then(|v| v.checked_sub(1))
            .and_then(|i| self.keys.get(i))
    }

    /// Когда ключ версии `version` введён (событие создания или смены ключа), мс Unix.
    #[must_use]
    pub fn key_introduced_at_ms(&self, version: i32) -> Option<i64> {
        usize::try_from(version)
            .ok()
            .and_then(|v| v.checked_sub(1))
            .and_then(|i| self.keys_introduced_at_ms.get(i))
            .copied()
    }

    /// Когда ключ версии `version` перестал действовать (введена следующая версия), мс Unix.
    /// `None` — версия текущая или неизвестна.
    #[must_use]
    pub fn key_retired_at_ms(&self, version: i32) -> Option<i64> {
        // Версия v вводится элементом v − 1, следующая версия — элементом v.
        usize::try_from(version)
            .ok()
            .filter(|v| *v >= 1)
            .and_then(|v| self.keys_introduced_at_ms.get(v))
            .copied()
    }

    /// Якорь доверия: закрытый ключ из секрета должен быть текущим ключом идентичности.
    ///
    /// # Errors
    /// [`KeyMismatch`] — ключ прежний или чужой.
    pub fn check_key(&self, key: &IdentitySigningKey) -> Result<(), KeyMismatch> {
        let public = key.public_key();
        let current = self.key_version();
        match self.key_version_of(&public) {
            Some(used) if used == current => Ok(()),
            Some(used) => Err(KeyMismatch::Outdated { used, current }),
            None => Err(KeyMismatch::Unknown { current }),
        }
    }
}

fn parse_key(entry: &event::KeyEntry, seq: i64) -> Result<IdentityPublicKey, IntegrityError> {
    IdentityPublicKey::from_base64(&entry.public_key)
        .map_err(|_| IntegrityError::InvalidKey { seq })
}

/// Проверяет запись идентичности и всю историю.
///
/// # Errors
/// [`IntegrityError`] — первое найденное нарушение.
pub fn verify(
    record: &IdentityRecord,
    events: &[EventRecord],
) -> Result<VerifiedIdentity, IntegrityError> {
    if events.is_empty() {
        return Err(IntegrityError::EmptyHistory);
    }
    let mut keys: Vec<IdentityPublicKey> = Vec::new();
    let mut keys_introduced_at_ms: Vec<i64> = Vec::new();
    let mut created: Option<(String, i64)> = None;
    let mut prev_hash: Option<String> = None;

    for (index, row) in events.iter().enumerate() {
        let expected = i64::try_from(index + 1).unwrap_or(i64::MAX);
        let seq = row.seq;
        if seq != expected {
            return Err(IntegrityError::Sequence { seq, expected });
        }
        let hash = event::payload_hash(&row.payload);
        if row.hash != hash {
            return Err(IntegrityError::Hash { seq });
        }
        let payload: Payload =
            serde_json::from_slice(&row.payload).map_err(|e| IntegrityError::Malformed {
                seq,
                reason: e.to_string(),
            })?;
        if payload.format != FORMAT {
            return Err(IntegrityError::Format {
                seq,
                format: payload.format,
            });
        }
        if payload.aurora_id != record.aurora_id {
            return Err(IntegrityError::ForeignEvent {
                seq,
                aurora_id: payload.aurora_id,
            });
        }
        let column = |field| Err(IntegrityError::Column { seq, field });
        if payload.seq != seq {
            return column("seq");
        }
        if payload.event_id != row.event_id {
            return column("event_id");
        }
        if payload.change.event_type() != row.event_type {
            return column("event_type");
        }
        if payload.recorded_at_ms != row.recorded_at_ms {
            return column("recorded_at");
        }
        if payload.prev_hash != prev_hash {
            return Err(IntegrityError::BrokenChain { seq });
        }
        if payload.identity_version != seq {
            return Err(IntegrityError::UnexpectedChange {
                seq,
                reason: "версия идентичности не равна номеру события",
            });
        }

        let signer_version = payload.key_version;
        let introduced = match (&payload.change, seq) {
            (Change::Created { official_name, key }, 1) => {
                if key.version != 1 || signer_version != 1 {
                    return Err(IntegrityError::UnexpectedChange {
                        seq,
                        reason: "создание идентичности должно вводить и использовать ключ версии 1",
                    });
                }
                created = Some((official_name.clone(), payload.recorded_at_ms));
                Some(parse_key(key, seq)?)
            }
            (Change::Created { .. }, _) => {
                return Err(IntegrityError::UnexpectedChange {
                    seq,
                    reason: "повторное создание идентичности",
                });
            }
            (Change::KeyRotated { .. }, 1) => {
                return Err(IntegrityError::UnexpectedChange {
                    seq,
                    reason: "история должна начинаться с создания идентичности",
                });
            }
            (Change::KeyRotated { key }, _) => {
                let current = i32::try_from(keys.len()).unwrap_or(i32::MAX);
                if signer_version != current || key.version != current.saturating_add(1) {
                    return Err(IntegrityError::UnexpectedChange {
                        seq,
                        reason: "смена ключа должна быть подписана текущим ключом и вводить следующую версию",
                    });
                }
                let new_key = parse_key(key, seq)?;
                if keys.contains(&new_key) {
                    return Err(IntegrityError::UnexpectedChange {
                        seq,
                        reason: "ключ уже использовался",
                    });
                }
                Some(new_key)
            }
        };

        // Подписавший ключ: при создании — ключ из самого события, иначе — текущий.
        let signer = if seq == 1 {
            introduced.as_ref()
        } else {
            keys.last()
        };
        let signed = event::signed_message(&row.payload);
        if !signer.is_some_and(|key| key.verify(&signed, &row.signature)) {
            return Err(IntegrityError::Signature { seq });
        }
        if let Some(key) = introduced {
            keys.push(key);
            keys_introduced_at_ms.push(payload.recorded_at_ms);
        }
        prev_hash = Some(event::hex(&hash));
    }

    let last = &events[events.len() - 1];
    let (official_name, created_at_ms) = created.ok_or(IntegrityError::EmptyHistory)?;
    let mismatch = |field| Err(IntegrityError::Record { field });
    if record.official_name != official_name {
        return mismatch("official_name");
    }
    if record.created_at_ms != created_at_ms {
        return mismatch("created_at");
    }
    if record.identity_version != last.seq {
        return mismatch("identity_version");
    }
    if usize::try_from(record.key_version).ok() != Some(keys.len()) {
        return mismatch("key_version");
    }
    if record.head_seq != last.seq {
        return mismatch("head_seq");
    }
    if record.head_hash != last.hash {
        return mismatch("head_hash");
    }
    Ok(VerifiedIdentity {
        aurora_id: record.aurora_id,
        official_name,
        created_at_ms,
        identity_version: record.identity_version,
        keys,
        keys_introduced_at_ms,
        head: HistoryHead {
            seq: last.seq,
            hash: last.hash.clone(),
        },
        record_version: record.version,
        last_event_at_ms: last.recorded_at_ms,
    })
}
