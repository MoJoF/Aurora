//! События истории памяти (`MEMORY_V1.md` §4).
//!
//! Подписываются и хешируются точные байты JSON-нагрузки, как события идентичности и личности. Содержание
//! воспоминания в нагрузку не входит — только его хеш.

use aurora_identity::event::payload_hash;
use aurora_identity::{IdentitySigningKey, Reason, SignaturePurpose};
use aurora_storage::identity::EventRecord;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::model::{Link, RecordMeta};

/// Версия формата нагрузки.
pub const FORMAT: u32 = 1;
/// Назначение подписи ключом Авроры.
pub const PURPOSE: SignaturePurpose = SignaturePurpose::MemoryEvent;

/// Кто инициировал изменение.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Initiator {
    /// Владелец через консоль сервера (`aurora memory …`).
    #[serde(rename = "owner-console")]
    OwnerConsole,
    /// Сама Аврора. В версии 1 механизма записи от её имени нет: правила действуют заранее
    /// (`MEMORY_V1.md` §6).
    #[serde(rename = "aurora")]
    Aurora,
}

/// Изменение, которое вносит событие.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", deny_unknown_fields)]
pub enum Change {
    /// Новое воспоминание (сведения и хеш содержания).
    #[serde(rename = "memory.recorded")]
    Recorded { record: RecordMeta },
    /// Новая связь.
    #[serde(rename = "memory.linked")]
    Linked { link: Link },
    #[serde(rename = "memory.archived")]
    Archived { record_id: Uuid },
    #[serde(rename = "memory.forgotten")]
    Forgotten { record_id: Uuid },
    #[serde(rename = "memory.restored")]
    Restored { record_id: Uuid },
    /// Содержание стёрто (только владелец).
    #[serde(rename = "memory.erased")]
    Erased { record_id: Uuid },
}

impl Change {
    /// Тип события (столбец `event_type`).
    #[must_use]
    pub fn event_type(&self) -> &'static str {
        match self {
            Self::Recorded { .. } => "memory.recorded",
            Self::Linked { .. } => "memory.linked",
            Self::Archived { .. } => "memory.archived",
            Self::Forgotten { .. } => "memory.forgotten",
            Self::Restored { .. } => "memory.restored",
            Self::Erased { .. } => "memory.erased",
        }
    }

    /// Воспоминания, которых касается изменение.
    #[must_use]
    pub fn records(&self) -> Vec<Uuid> {
        match self {
            Self::Recorded { record } => {
                let mut ids = vec![record.record_id];
                ids.extend(record.supersedes);
                ids.extend(&record.sources);
                ids
            }
            Self::Linked { link } => vec![link.from, link.to],
            Self::Archived { record_id }
            | Self::Forgotten { record_id }
            | Self::Restored { record_id }
            | Self::Erased { record_id } => vec![*record_id],
        }
    }
}

/// Нагрузка события.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Payload {
    pub format: u32,
    pub aurora_id: Uuid,
    pub seq: i64,
    pub event_id: Uuid,
    /// SHA-256 предыдущей нагрузки (hex); у первого события — `None`.
    pub prev_hash: Option<String>,
    pub recorded_at_ms: i64,
    /// Версия ключа Авроры, которым подписано событие.
    pub key_version: i32,
    pub initiator: Initiator,
    pub reason: Option<Reason>,
    pub change: Change,
}

/// Сериализует, хеширует и подписывает нагрузку ключом Авроры.
///
/// # Errors
/// Ошибка сериализации (на практике не возникает для типов крейта).
pub fn seal(payload: &Payload, key: &IdentitySigningKey) -> Result<EventRecord, serde_json::Error> {
    let bytes = serde_json::to_vec(payload)?;
    Ok(EventRecord {
        seq: payload.seq,
        event_id: payload.event_id,
        event_type: payload.change.event_type().to_owned(),
        recorded_at_ms: payload.recorded_at_ms,
        hash: payload_hash(&bytes).to_vec(),
        signature: key.sign_for(PURPOSE, &bytes).to_vec(),
        payload: bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_format_is_stable() {
        let payload = Payload {
            format: FORMAT,
            aurora_id: Uuid::nil(),
            seq: 2,
            event_id: Uuid::nil(),
            prev_hash: Some("ab".into()),
            recorded_at_ms: 5,
            key_version: 1,
            initiator: Initiator::OwnerConsole,
            reason: Some(Reason::new("попросил забыть").unwrap()),
            change: Change::Erased {
                record_id: Uuid::nil(),
            },
        };
        let text = serde_json::to_string(&payload).unwrap();
        assert_eq!(
            text,
            "{\"format\":1,\"aurora_id\":\"00000000-0000-0000-0000-000000000000\",\"seq\":2,\
             \"event_id\":\"00000000-0000-0000-0000-000000000000\",\"prev_hash\":\"ab\",\
             \"recorded_at_ms\":5,\"key_version\":1,\"initiator\":\"owner-console\",\
             \"reason\":\"попросил забыть\",\"change\":{\"type\":\"memory.erased\",\
             \"record_id\":\"00000000-0000-0000-0000-000000000000\"}}"
        );
        assert_eq!(serde_json::from_str::<Payload>(&text).unwrap(), payload);
        let extra = text.replacen("{\"format\":1,", "{\"format\":1,\"extra\":0,", 1);
        assert!(serde_json::from_str::<Payload>(&extra).is_err());
        let deleted = text.replace("memory.erased", "memory.deleted");
        assert!(serde_json::from_str::<Payload>(&deleted).is_err());
    }
}
