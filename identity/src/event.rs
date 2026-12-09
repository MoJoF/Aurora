//! События истории идентичности (`IDENTITY_V1.md` §5).
//!
//! Подписываются и хешируются точные байты JSON-нагрузки, поэтому канонизация JSON не нужна: проверяющий
//! работает с теми же байтами, что хранятся в базе.

use aurora_storage::identity::EventRecord;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use uuid::Uuid;

use crate::key::IdentitySigningKey;

/// Версия формата нагрузки.
pub const FORMAT: u32 = 1;

/// Разделитель назначения подписи: ключ Авроры подписывает события истории только в этом виде.
pub(crate) const SIGNATURE_DOMAIN: &[u8] = b"aurora-identity-event-v1\n";

/// Наибольшая длина основания, символов.
const MAX_REASON_CHARS: usize = 500;

/// Тип события «создание идентичности».
pub const IDENTITY_CREATED: &str = "identity.created";
/// Тип события «смена ключа».
pub const KEY_ROTATED: &str = "key.rotated";

/// Кто инициировал изменение. В версии 1 — только владелец через консоль сервера.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Initiator {
    #[serde(rename = "owner-console")]
    OwnerConsole,
}

/// Основание изменения: до 500 символов, без управляющих.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Reason(String);

impl Reason {
    /// Проверяет и создаёт основание.
    ///
    /// # Errors
    /// Текст ошибки, если основание пусто, длиннее 500 символов или содержит управляющие символы.
    pub fn new(text: impl Into<String>) -> Result<Self, String> {
        let text = text.into();
        if text.trim().is_empty() {
            return Err("основание пусто".into());
        }
        if text.chars().count() > MAX_REASON_CHARS {
            return Err(format!("основание длиннее {MAX_REASON_CHARS} символов"));
        }
        if text.chars().any(char::is_control) {
            return Err("основание содержит управляющие символы".into());
        }
        Ok(Self(text))
    }

    /// Текст основания.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Reason {
    type Error = String;
    fn try_from(value: String) -> Result<Self, String> {
        Self::new(value)
    }
}

impl From<Reason> for String {
    fn from(reason: Reason) -> String {
        reason.0
    }
}

/// Открытый ключ с версией в событии.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyEntry {
    pub version: i32,
    /// Открытый ключ Ed25519 в base64.
    pub public_key: String,
}

/// Изменение, которое вносит событие.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", deny_unknown_fields)]
pub enum Change {
    /// Создание идентичности: имя и ключ версии 1.
    #[serde(rename = "identity.created")]
    Created {
        official_name: String,
        key: KeyEntry,
    },
    /// Смена ключа: ключ следующей версии, подписано текущим ключом.
    #[serde(rename = "key.rotated")]
    KeyRotated { key: KeyEntry },
}

impl Change {
    /// Тип события (столбец `event_type`).
    #[must_use]
    pub fn event_type(&self) -> &'static str {
        match self {
            Self::Created { .. } => IDENTITY_CREATED,
            Self::KeyRotated { .. } => KEY_ROTATED,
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
    pub identity_version: i64,
    /// Версия ключа, которым подписано событие.
    pub key_version: i32,
    pub initiator: Initiator,
    pub reason: Option<Reason>,
    pub change: Change,
}

/// SHA-256 байтов нагрузки.
#[must_use]
pub fn payload_hash(payload: &[u8]) -> [u8; 32] {
    Sha256::digest(payload).into()
}

/// Строчная шестнадцатеричная запись.
#[must_use]
pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut out, b| {
            let _ = write!(out, "{b:02x}");
            out
        })
}

pub(crate) fn signed_message(payload: &[u8]) -> Vec<u8> {
    [SIGNATURE_DOMAIN, payload].concat()
}

/// Сериализует, хеширует и подписывает нагрузку.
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
        signature: key.sign(&signed_message(&bytes)).to_vec(),
        payload: bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reason_rules() {
        assert!(Reason::new("плановая смена").is_ok());
        assert!(Reason::new(" ").is_err());
        assert!(Reason::new("a".repeat(501)).is_err());
        assert!(Reason::new("a\nb").is_err());
    }

    #[test]
    fn payload_format_is_stable() {
        let payload = Payload {
            format: FORMAT,
            aurora_id: Uuid::nil(),
            seq: 1,
            event_id: Uuid::nil(),
            prev_hash: None,
            recorded_at_ms: 5,
            identity_version: 1,
            key_version: 1,
            initiator: Initiator::OwnerConsole,
            reason: None,
            change: Change::Created {
                official_name: "Аврора".into(),
                key: KeyEntry {
                    version: 1,
                    public_key: "K".into(),
                },
            },
        };
        let text = serde_json::to_string(&payload).unwrap();
        assert_eq!(
            text,
            "{\"format\":1,\"aurora_id\":\"00000000-0000-0000-0000-000000000000\",\"seq\":1,\
             \"event_id\":\"00000000-0000-0000-0000-000000000000\",\"prev_hash\":null,\
             \"recorded_at_ms\":5,\"identity_version\":1,\"key_version\":1,\
             \"initiator\":\"owner-console\",\"reason\":null,\"change\":{\"type\":\"identity.created\",\
             \"official_name\":\"Аврора\",\"key\":{\"version\":1,\"public_key\":\"K\"}}}"
        );
        // Неизвестные поля не принимаются: подписанная нагрузка не может нести непроверенных сведений.
        let extra = text.replacen("{\"format\":1,", "{\"format\":1,\"extra\":0,", 1);
        assert!(serde_json::from_str::<Payload>(&extra).is_err());
    }

    #[test]
    fn hex_is_lowercase() {
        assert_eq!(hex(&[0x00, 0xab, 0xff]), "00abff");
    }
}
