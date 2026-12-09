//! События истории личности (`PERSONALITY_V1.md` §4).
//!
//! Подписываются и хешируются точные байты JSON-нагрузки, как события идентичности: канонизация не нужна.

use aurora_identity::event::payload_hash;
use aurora_identity::{IdentitySigningKey, Reason, SignaturePurpose};
use aurora_storage::identity::EventRecord;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::model::{Element, ElementKey, Kind};

/// Версия формата нагрузки.
pub const FORMAT: u32 = 1;
/// Назначение подписи ключом Авроры.
pub const PURPOSE: SignaturePurpose = SignaturePurpose::PersonalityEvent;

/// Кто инициировал изменение.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Initiator {
    /// Владелец через консоль сервера (`aurora personality …`).
    #[serde(rename = "owner-console")]
    OwnerConsole,
    /// Сама Аврора. В версии 1 механизма, который принимал бы такие решения, нет: правила для него
    /// действуют заранее (`PERSONALITY_V1.md` §6).
    #[serde(rename = "aurora")]
    Aurora,
}

/// Изменение, которое вносит событие.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", deny_unknown_fields)]
pub enum Change {
    /// Начальный профиль целиком. Только первым событием.
    #[serde(rename = "profile.created")]
    ProfileCreated { elements: Vec<Element> },
    /// Новый элемент.
    #[serde(rename = "element.added")]
    ElementAdded { element: Element },
    /// Новые значения действующего элемента (вид и ключ те же).
    #[serde(rename = "element.updated")]
    ElementUpdated { element: Element },
    /// Элемент перестаёт действовать; история сохраняется.
    #[serde(rename = "element.retired")]
    ElementRetired { kind: Kind, key: ElementKey },
}

impl Change {
    /// Тип события (столбец `event_type`).
    #[must_use]
    pub fn event_type(&self) -> &'static str {
        match self {
            Self::ProfileCreated { .. } => "profile.created",
            Self::ElementAdded { .. } => "element.added",
            Self::ElementUpdated { .. } => "element.updated",
            Self::ElementRetired { .. } => "element.retired",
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
    pub profile_version: i64,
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
            profile_version: 2,
            key_version: 1,
            initiator: Initiator::Aurora,
            reason: Some(Reason::new("опыт").unwrap()),
            change: Change::ElementRetired {
                kind: Kind::Interest,
                key: ElementKey::new("chess").unwrap(),
            },
        };
        let text = serde_json::to_string(&payload).unwrap();
        assert_eq!(
            text,
            "{\"format\":1,\"aurora_id\":\"00000000-0000-0000-0000-000000000000\",\"seq\":2,\
             \"event_id\":\"00000000-0000-0000-0000-000000000000\",\"prev_hash\":\"ab\",\
             \"recorded_at_ms\":5,\"profile_version\":2,\"key_version\":1,\"initiator\":\"aurora\",\
             \"reason\":\"опыт\",\"change\":{\"type\":\"element.retired\",\"kind\":\"interest\",\
             \"key\":\"chess\"}}"
        );
        assert_eq!(serde_json::from_str::<Payload>(&text).unwrap(), payload);
        let extra = text.replacen("{\"format\":1,", "{\"format\":1,\"extra\":0,", 1);
        assert!(serde_json::from_str::<Payload>(&extra).is_err());
        let mood = text.replace("\"kind\":\"interest\"", "\"kind\":\"mood\"");
        assert!(serde_json::from_str::<Payload>(&mood).is_err());
    }
}
