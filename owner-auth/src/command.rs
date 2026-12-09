//! Команда владельца: полезная нагрузка, конверт, подпись и проверка (`EMERGENCY_STOP_PROTOCOL.md` §4).

use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use ed25519_dalek::Signature;
use ed25519_dalek::Signer as _;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::ident::{KeyId, NodeId};
use crate::keys::{OwnerPublicKey, OwnerSigningKey};
use crate::{MAX_CLOCK_SKEW_SECS, MAX_REQUEST_BYTES, MAX_VALIDITY_SECS, PROTOCOL_VERSION};

/// Получатель команды.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    /// Аварийный контроллер `aurora-guardian`.
    Guardian,
    /// Административный канал Aurora Core.
    Core,
}

/// Набор действий одного получателя.
pub trait Action: Serialize + DeserializeOwned {
    /// Получатель, которому предназначены действия этого типа.
    const TARGET: Target;
}

/// Наибольшая длина причины, символов.
const MAX_REASON_CHARS: usize = 500;

/// Причина, указанная владельцем: до 500 символов, без управляющих символов.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Reason(String);

impl Reason {
    /// Проверяет и создаёт причину.
    ///
    /// # Errors
    /// Текст ошибки, если причина пуста, длиннее 500 символов или содержит управляющие символы.
    pub fn new(text: impl Into<String>) -> Result<Self, String> {
        let text = text.into();
        if text.trim().is_empty() {
            return Err("причина пуста".into());
        }
        if text.chars().count() > MAX_REASON_CHARS {
            return Err(format!("причина длиннее {MAX_REASON_CHARS} символов"));
        }
        if text.chars().any(char::is_control) {
            return Err("причина содержит управляющие символы".into());
        }
        Ok(Self(text))
    }

    /// Текст причины.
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

/// Уровень аварийной остановки. В версии 1 поддерживается только LEVEL 3 (ADR-0011).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u8", into = "u8")]
pub struct StopLevel(u8);

impl StopLevel {
    /// LEVEL 3 — полная программная остановка.
    pub const LEVEL_3: Self = Self(3);

    /// Номер уровня.
    #[must_use]
    pub fn number(self) -> u8 {
        self.0
    }
}

impl TryFrom<u8> for StopLevel {
    type Error = String;
    fn try_from(value: u8) -> Result<Self, String> {
        if value == 3 {
            Ok(Self(value))
        } else {
            Err(format!(
                "уровень остановки {value} не поддерживается (только 3)"
            ))
        }
    }
}

impl From<StopLevel> for u8 {
    fn from(level: StopLevel) -> u8 {
        level.0
    }
}

/// Действия аварийного контроллера.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum GuardianAction {
    /// Запрос состояния.
    Status,
    /// Аварийная остановка.
    EmergencyStop {
        level: StopLevel,
        reason: Option<Reason>,
    },
    /// Снятие аварийной блокировки.
    Release { reason: Option<Reason> },
}

impl Action for GuardianAction {
    const TARGET: Target = Target::Guardian;
}

/// Наибольшая длина имени компонента в команде. Правила идентификатора проверяет ядро.
const MAX_COMPONENT_CHARS: usize = 128;

/// Имя компонента в команде ядру.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ComponentName(String);

impl ComponentName {
    /// Проверяет длину и отсутствие управляющих символов.
    ///
    /// # Errors
    /// Текст ошибки при нарушении ограничений.
    pub fn new(name: impl Into<String>) -> Result<Self, String> {
        let name = name.into();
        if name.is_empty() || name.chars().count() > MAX_COMPONENT_CHARS {
            return Err(format!(
                "имя компонента должно быть от 1 до {MAX_COMPONENT_CHARS} символов"
            ));
        }
        if name.chars().any(char::is_control) {
            return Err("имя компонента содержит управляющие символы".into());
        }
        Ok(Self(name))
    }

    /// Имя компонента.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ComponentName {
    type Error = String;
    fn try_from(value: String) -> Result<Self, String> {
        Self::new(value)
    }
}

impl From<ComponentName> for String {
    fn from(name: ComponentName) -> String {
        name.0
    }
}

/// Действия административного канала ядра (`AUTHORIZATION_PROCESS.md` §5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum CoreAction {
    /// Состояние системы и компонентов.
    SystemStatus,
    /// Остановить компонент и зависящие от него.
    ComponentStop { component: ComponentName },
    /// Перезапустить компонент и зависящие от него.
    ComponentRestart { component: ComponentName },
    /// Отключить компонент до явного запуска.
    ComponentDisable { component: ComponentName },
}

impl Action for CoreAction {
    const TARGET: Target = Target::Core;
}

/// Полезная нагрузка команды.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Payload<A> {
    pub version: u32,
    pub command_id: Uuid,
    pub issued_at: u64,
    pub expires_at: u64,
    pub node: NodeId,
    pub target: Target,
    pub action: A,
}

impl<A: Action> Payload<A> {
    /// Новая команда с уникальным идентификатором (UUIDv7).
    /// Срок действия ограничивается [`MAX_VALIDITY_SECS`].
    #[must_use]
    pub fn new(node: NodeId, action: A, issued_at: u64, validity_secs: u64) -> Self {
        Self {
            version: PROTOCOL_VERSION,
            command_id: Uuid::now_v7(),
            issued_at,
            expires_at: issued_at.saturating_add(validity_secs.min(MAX_VALIDITY_SECS)),
            node,
            target: A::TARGET,
            action,
        }
    }
}

/// Конверт: подписанная полезная нагрузка.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Envelope {
    pub key_id: KeyId,
    /// Байты полезной нагрузки в base64 — подписаны именно они.
    pub payload: String,
    /// Подпись Ed25519 в base64.
    pub signature: String,
}

impl Envelope {
    /// Сериализует и подписывает полезную нагрузку.
    ///
    /// # Errors
    /// Ошибка сериализации (на практике не возникает для типов крейта).
    pub fn sign<A: Action>(
        key: &OwnerSigningKey,
        payload: &Payload<A>,
    ) -> Result<Self, serde_json::Error> {
        let bytes = serde_json::to_vec(payload)?;
        let signature = key.signing_key().sign(&bytes);
        Ok(Self {
            key_id: key.id().clone(),
            payload: BASE64.encode(&bytes),
            signature: BASE64.encode(signature.to_bytes()),
        })
    }

    /// Строка для отправки по каналу (без перевода строки).
    ///
    /// # Errors
    /// Ошибка сериализации (на практике не возникает).
    pub fn to_line(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }
}

/// Причина отклонения команды.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VerifyError {
    #[error("запрос больше допустимого размера")]
    TooLarge,
    #[error("некорректный конверт")]
    MalformedEnvelope,
    #[error("неизвестный ключ")]
    UnknownKey,
    #[error("неверная подпись")]
    BadSignature,
    #[error("неподдерживаемая версия формата {0}")]
    UnsupportedVersion(u64),
    #[error("некорректная команда: {0}")]
    MalformedPayload(String),
    #[error("команда предназначена другому узлу")]
    WrongNode,
    #[error("команда предназначена другому получателю")]
    WrongTarget,
    #[error("команда выдана в будущем (часы отправителя спешат)")]
    NotYetValid,
    #[error("срок действия команды истёк")]
    Expired,
    #[error("срок действия команды больше допустимого")]
    ValidityTooLong,
    #[error("команда уже исполнялась")]
    Replayed,
}

/// Отклонённая команда с тем, что о ней удалось достоверно установить.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{reason}")]
pub struct Rejected {
    pub reason: VerifyError,
    /// Ключ, подпись которого проверена. `None` — подлинность не установлена,
    /// и запрос не должен попадать в журнал аудита (защита журнала от засорения).
    pub authenticated_by: Option<KeyId>,
    /// Идентификатор команды, если подпись верна и он прочитан.
    pub command_id: Option<Uuid>,
}

impl Rejected {
    fn unauthenticated(reason: VerifyError) -> Self {
        Self {
            reason,
            authenticated_by: None,
            command_id: None,
        }
    }
}

/// Проверенная команда: подпись, формат, узел, получатель и срок проверены.
/// Повтор проверяется отдельно ([`crate::ReplayCache`]), потому что кэш хранит получатель.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedCommand<A> {
    pub key_id: KeyId,
    pub command_id: Uuid,
    pub issued_at: u64,
    pub expires_at: u64,
    pub action: A,
}

/// Проверяет команды для одного узла по набору открытых ключей владельца.
#[derive(Debug, Clone)]
pub struct Verifier {
    node: NodeId,
    keys: BTreeMap<KeyId, OwnerPublicKey>,
}

impl Verifier {
    /// Создаёт проверяющего.
    #[must_use]
    pub fn new(node: NodeId, keys: impl IntoIterator<Item = (KeyId, OwnerPublicKey)>) -> Self {
        Self {
            node,
            keys: keys.into_iter().collect(),
        }
    }

    /// Узел, для которого проверяются команды.
    #[must_use]
    pub fn node(&self) -> &NodeId {
        &self.node
    }

    /// Проверяет строку запроса в порядке `EMERGENCY_STOP_PROTOCOL.md` §4.2 (кроме повтора).
    ///
    /// # Errors
    /// [`Rejected`] с первой обнаруженной причиной.
    pub fn verify<A: Action>(
        &self,
        request: &[u8],
        now: u64,
    ) -> Result<VerifiedCommand<A>, Rejected> {
        // 1. Размер и конверт.
        if request.len() > MAX_REQUEST_BYTES {
            return Err(Rejected::unauthenticated(VerifyError::TooLarge));
        }
        let envelope: Envelope = serde_json::from_slice(request)
            .map_err(|_| Rejected::unauthenticated(VerifyError::MalformedEnvelope))?;
        // 2. Ключ.
        let key = self
            .keys
            .get(&envelope.key_id)
            .ok_or_else(|| Rejected::unauthenticated(VerifyError::UnknownKey))?;
        // 3. Подпись над точными байтами полезной нагрузки.
        let payload = BASE64
            .decode(&envelope.payload)
            .map_err(|_| Rejected::unauthenticated(VerifyError::MalformedEnvelope))?;
        let signature = BASE64
            .decode(&envelope.signature)
            .ok()
            .and_then(|bytes| <[u8; Signature::BYTE_SIZE]>::try_from(bytes.as_slice()).ok())
            .map(|bytes| Signature::from_bytes(&bytes))
            .ok_or_else(|| Rejected::unauthenticated(VerifyError::MalformedEnvelope))?;
        key.verifying_key()
            .verify_strict(&payload, &signature)
            .map_err(|_| Rejected::unauthenticated(VerifyError::BadSignature))?;

        // Дальше подлинность установлена: отказ можно связывать с ключом.
        let mut rejected = Rejected {
            reason: VerifyError::MalformedEnvelope,
            authenticated_by: Some(envelope.key_id.clone()),
            command_id: None,
        };
        let reject = |rejected: &Rejected, reason| Rejected {
            reason,
            ..rejected.clone()
        };

        // 4. Версия и заголовок читаются до разбора действия, чтобы точно назвать причину отказа.
        let value: serde_json::Value = serde_json::from_slice(&payload)
            .map_err(|e| reject(&rejected, VerifyError::MalformedPayload(e.to_string())))?;
        rejected.command_id = value
            .get("command_id")
            .and_then(serde_json::Value::as_str)
            .and_then(|s| Uuid::parse_str(s).ok());
        match value.get("version").and_then(serde_json::Value::as_u64) {
            Some(v) if v == u64::from(PROTOCOL_VERSION) => {}
            Some(v) => return Err(reject(&rejected, VerifyError::UnsupportedVersion(v))),
            None => {
                return Err(reject(
                    &rejected,
                    VerifyError::MalformedPayload("нет версии".into()),
                ));
            }
        }
        // 5. Узел и получатель.
        if value.get("node").and_then(serde_json::Value::as_str) != Some(self.node.as_str()) {
            return Err(reject(&rejected, VerifyError::WrongNode));
        }
        let target = value
            .get("target")
            .cloned()
            .and_then(|t| serde_json::from_value::<Target>(t).ok());
        if target != Some(A::TARGET) {
            return Err(reject(&rejected, VerifyError::WrongTarget));
        }
        let payload: Payload<A> = serde_json::from_value(value)
            .map_err(|e| reject(&rejected, VerifyError::MalformedPayload(e.to_string())))?;

        // 6. Срок действия.
        if payload.expires_at <= payload.issued_at {
            return Err(reject(
                &rejected,
                VerifyError::MalformedPayload("срок действия не положителен".into()),
            ));
        }
        if payload.expires_at - payload.issued_at > MAX_VALIDITY_SECS {
            return Err(reject(&rejected, VerifyError::ValidityTooLong));
        }
        if payload.issued_at > now.saturating_add(MAX_CLOCK_SKEW_SECS) {
            return Err(reject(&rejected, VerifyError::NotYetValid));
        }
        if now >= payload.expires_at {
            return Err(reject(&rejected, VerifyError::Expired));
        }

        Ok(VerifiedCommand {
            key_id: envelope.key_id,
            command_id: payload.command_id,
            issued_at: payload.issued_at,
            expires_at: payload.expires_at,
            action: payload.action,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;

    fn node() -> NodeId {
        NodeId::new("aurora-test").unwrap()
    }

    fn key(id: &str) -> OwnerSigningKey {
        OwnerSigningKey::generate(KeyId::new(id).unwrap()).unwrap()
    }

    fn verifier(keys: &[&OwnerSigningKey]) -> Verifier {
        Verifier::new(
            node(),
            keys.iter().map(|k| (k.id().clone(), k.public_key())),
        )
    }

    fn stop() -> GuardianAction {
        GuardianAction::EmergencyStop {
            level: StopLevel::LEVEL_3,
            reason: Some(Reason::new("проверка").unwrap()),
        }
    }

    fn signed<A: Action>(key: &OwnerSigningKey, payload: &Payload<A>) -> Vec<u8> {
        Envelope::sign(key, payload)
            .unwrap()
            .to_line()
            .unwrap()
            .into_bytes()
    }

    /// Подписывает произвольные байты как полезную нагрузку (для проверки отказов разбора).
    fn signed_raw(key: &OwnerSigningKey, payload: &[u8]) -> Vec<u8> {
        let envelope = Envelope {
            key_id: key.id().clone(),
            payload: BASE64.encode(payload),
            signature: BASE64.encode(key.signing_key().sign(payload).to_bytes()),
        };
        envelope.to_line().unwrap().into_bytes()
    }

    fn reason<A: Action + std::fmt::Debug>(
        result: Result<VerifiedCommand<A>, Rejected>,
    ) -> VerifyError {
        result.unwrap_err().reason
    }

    #[test]
    fn valid_command_is_accepted() {
        let owner = key("owner");
        let payload = Payload::new(node(), stop(), NOW, 120);
        let command = verifier(&[&owner])
            .verify::<GuardianAction>(&signed(&owner, &payload), NOW)
            .unwrap();
        assert_eq!(command.action, stop());
        assert_eq!(command.command_id, payload.command_id);
        assert_eq!(command.key_id, *owner.id());
    }

    #[test]
    fn forged_or_foreign_signatures_are_rejected_without_authentication() {
        let owner = key("owner");
        let intruder = key("owner"); // тот же id, другой ключ
        let stranger = key("stranger");
        let payload = Payload::new(node(), stop(), NOW, 120);
        let v = verifier(&[&owner]);

        let err = v
            .verify::<GuardianAction>(&signed(&intruder, &payload), NOW)
            .unwrap_err();
        assert_eq!(err.reason, VerifyError::BadSignature);
        assert_eq!(err.authenticated_by, None);
        assert_eq!(
            reason(v.verify::<GuardianAction>(&signed(&stranger, &payload), NOW)),
            VerifyError::UnknownKey
        );
    }

    #[test]
    fn tampered_payload_is_rejected() {
        let owner = key("owner");
        let payload = Payload::new(node(), GuardianAction::Status, NOW, 120);
        let mut envelope = Envelope::sign(&owner, &payload).unwrap();
        let mut bytes = BASE64.decode(&envelope.payload).unwrap();
        let text = String::from_utf8(bytes.clone())
            .unwrap()
            .replace("status", "release");
        bytes = text.into_bytes();
        envelope.payload = BASE64.encode(&bytes);
        let line = envelope.to_line().unwrap();
        assert_eq!(
            reason(verifier(&[&owner]).verify::<GuardianAction>(line.as_bytes(), NOW)),
            VerifyError::BadSignature
        );
    }

    #[test]
    fn wrong_node_and_target_are_rejected() {
        let owner = key("owner");
        let v = verifier(&[&owner]);
        let other = Payload::new(NodeId::new("other").unwrap(), stop(), NOW, 120);
        let err = v
            .verify::<GuardianAction>(&signed(&owner, &other), NOW)
            .unwrap_err();
        assert_eq!(err.reason, VerifyError::WrongNode);
        assert_eq!(err.authenticated_by.as_ref(), Some(owner.id()));
        assert_eq!(err.command_id, Some(other.command_id));

        // Команда ядру не исполняется guardian'ом, и наоборот.
        let core = Payload::new(node(), CoreAction::SystemStatus, NOW, 120);
        assert_eq!(
            reason(v.verify::<GuardianAction>(&signed(&owner, &core), NOW)),
            VerifyError::WrongTarget
        );
        let guardian = Payload::new(node(), GuardianAction::Status, NOW, 120);
        assert_eq!(
            reason(v.verify::<CoreAction>(&signed(&owner, &guardian), NOW)),
            VerifyError::WrongTarget
        );
    }

    #[test]
    fn time_window_is_enforced() {
        let owner = key("owner");
        let v = verifier(&[&owner]);
        let payload = Payload::new(node(), stop(), NOW, 120);
        let line = signed(&owner, &payload);
        assert!(v.verify::<GuardianAction>(&line, NOW + 119).is_ok());
        assert_eq!(
            reason(v.verify::<GuardianAction>(&line, NOW + 120)),
            VerifyError::Expired
        );
        assert!(
            v.verify::<GuardianAction>(&line, NOW - MAX_CLOCK_SKEW_SECS)
                .is_ok()
        );
        assert_eq!(
            reason(v.verify::<GuardianAction>(&line, NOW - MAX_CLOCK_SKEW_SECS - 1)),
            VerifyError::NotYetValid
        );

        let mut long = Payload::new(node(), stop(), NOW, 120);
        long.expires_at = NOW + MAX_VALIDITY_SECS + 1;
        assert_eq!(
            reason(v.verify::<GuardianAction>(&signed(&owner, &long), NOW)),
            VerifyError::ValidityTooLong
        );
        let mut inverted = Payload::new(node(), stop(), NOW, 120);
        inverted.expires_at = NOW;
        assert!(matches!(
            reason(v.verify::<GuardianAction>(&signed(&owner, &inverted), NOW)),
            VerifyError::MalformedPayload(_)
        ));
    }

    #[test]
    fn validity_is_capped_when_creating() {
        let payload = Payload::new(node(), stop(), NOW, 10_000);
        assert_eq!(payload.expires_at - payload.issued_at, MAX_VALIDITY_SECS);
    }

    #[test]
    fn unsupported_version_and_unknown_fields_are_rejected() {
        let owner = key("owner");
        let v = verifier(&[&owner]);
        let mut payload = serde_json::to_value(Payload::new(node(), stop(), NOW, 120)).unwrap();
        payload["version"] = 2.into();
        assert_eq!(
            reason(v.verify::<GuardianAction>(
                &signed_raw(&owner, &serde_json::to_vec(&payload).unwrap()),
                NOW
            )),
            VerifyError::UnsupportedVersion(2)
        );

        let mut payload = serde_json::to_value(Payload::new(node(), stop(), NOW, 120)).unwrap();
        payload["extra"] = true.into();
        assert!(matches!(
            reason(v.verify::<GuardianAction>(
                &signed_raw(&owner, &serde_json::to_vec(&payload).unwrap()),
                NOW
            )),
            VerifyError::MalformedPayload(_)
        ));

        let mut payload = serde_json::to_value(Payload::new(node(), stop(), NOW, 120)).unwrap();
        payload["action"]["level"] = 4.into();
        assert!(matches!(
            reason(v.verify::<GuardianAction>(
                &signed_raw(&owner, &serde_json::to_vec(&payload).unwrap()),
                NOW
            )),
            VerifyError::MalformedPayload(_)
        ));

        assert!(matches!(
            reason(v.verify::<GuardianAction>(&signed_raw(&owner, b"not json"), NOW)),
            VerifyError::MalformedPayload(_)
        ));
    }

    #[test]
    fn oversized_and_malformed_envelopes_are_rejected() {
        let owner = key("owner");
        let v = verifier(&[&owner]);
        let big = vec![b' '; MAX_REQUEST_BYTES + 1];
        assert_eq!(
            reason(v.verify::<GuardianAction>(&big, NOW)),
            VerifyError::TooLarge
        );
        for bad in [
            &b"{}"[..],
            b"",
            b"[1,2]",
            br#"{"key_id":"owner","payload":"!!","signature":"AA=="}"#,
        ] {
            assert_eq!(
                reason(v.verify::<GuardianAction>(bad, NOW)),
                VerifyError::MalformedEnvelope,
                "{}",
                String::from_utf8_lossy(bad)
            );
        }
    }

    #[test]
    fn reason_and_component_name_limits() {
        assert!(Reason::new("ok").is_ok());
        assert!(Reason::new("   ").is_err());
        assert!(Reason::new("a\u{0}b").is_err());
        assert!(Reason::new("я".repeat(500)).is_ok());
        assert!(Reason::new("я".repeat(501)).is_err());
        assert!(ComponentName::new("memory").is_ok());
        assert!(ComponentName::new("").is_err());
        assert!(ComponentName::new("a\nb").is_err());
    }

    #[test]
    fn core_actions_round_trip() {
        let owner = key("owner");
        let action = CoreAction::ComponentRestart {
            component: ComponentName::new("memory").unwrap(),
        };
        let payload = Payload::new(node(), action.clone(), NOW, 60);
        let command = verifier(&[&owner])
            .verify::<CoreAction>(&signed(&owner, &payload), NOW)
            .unwrap();
        assert_eq!(command.action, action);
    }
}
