//! События истории знаний и опыта (`KNOWLEDGE_V1.md` §5).
//!
//! Подписываются и хешируются точные байты JSON-нагрузки, как события идентичности, личности и памяти.
//! Содержание сущности, утверждения и опыта в нагрузку не входит — только его хеш.

use aurora_identity::event::payload_hash;
use aurora_identity::{IdentitySigningKey, Reason, SignaturePurpose};
use aurora_storage::identity::EventRecord;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::model::{ClaimMeta, EntityMeta, ExperienceMeta, Relation};

/// Версия формата нагрузки.
pub const FORMAT: u32 = 1;
/// Назначение подписи ключом Авроры.
pub const PURPOSE: SignaturePurpose = SignaturePurpose::KnowledgeEvent;

/// Кто инициировал изменение.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Initiator {
    /// Владелец через консоль сервера (`aurora knowledge …`, `aurora experience …`).
    #[serde(rename = "owner-console")]
    OwnerConsole,
    /// Сама Аврора.
    #[serde(rename = "aurora")]
    Aurora,
}

/// Изменение, которое вносит событие.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", deny_unknown_fields)]
pub enum Change {
    /// Новая сущность (сведения и хеш содержания).
    #[serde(rename = "knowledge.entity_added")]
    EntityAdded { entity: EntityMeta },
    #[serde(rename = "knowledge.entity_archived")]
    EntityArchived { entity_id: Uuid },
    #[serde(rename = "knowledge.entity_restored")]
    EntityRestored { entity_id: Uuid },
    /// Содержание сущности стёрто (только владелец).
    #[serde(rename = "knowledge.entity_erased")]
    EntityErased { entity_id: Uuid },
    /// Новое утверждение.
    #[serde(rename = "knowledge.claim_added")]
    ClaimAdded { claim: ClaimMeta },
    #[serde(rename = "knowledge.claim_archived")]
    ClaimArchived { claim_id: Uuid },
    #[serde(rename = "knowledge.claim_restored")]
    ClaimRestored { claim_id: Uuid },
    #[serde(rename = "knowledge.claim_erased")]
    ClaimErased { claim_id: Uuid },
    /// Новая связь сущностей; содержание связи целиком в событии.
    #[serde(rename = "knowledge.relation_added")]
    RelationAdded { relation: Relation },
    /// Новая запись опыта.
    #[serde(rename = "experience.recorded")]
    ExperienceRecorded { experience: ExperienceMeta },
    #[serde(rename = "experience.archived")]
    ExperienceArchived { experience_id: Uuid },
    #[serde(rename = "experience.restored")]
    ExperienceRestored { experience_id: Uuid },
    #[serde(rename = "experience.erased")]
    ExperienceErased { experience_id: Uuid },
}

impl Change {
    /// Тип события (столбец `event_type`).
    #[must_use]
    pub fn event_type(&self) -> &'static str {
        match self {
            Self::EntityAdded { .. } => "knowledge.entity_added",
            Self::EntityArchived { .. } => "knowledge.entity_archived",
            Self::EntityRestored { .. } => "knowledge.entity_restored",
            Self::EntityErased { .. } => "knowledge.entity_erased",
            Self::ClaimAdded { .. } => "knowledge.claim_added",
            Self::ClaimArchived { .. } => "knowledge.claim_archived",
            Self::ClaimRestored { .. } => "knowledge.claim_restored",
            Self::ClaimErased { .. } => "knowledge.claim_erased",
            Self::RelationAdded { .. } => "knowledge.relation_added",
            Self::ExperienceRecorded { .. } => "experience.recorded",
            Self::ExperienceArchived { .. } => "experience.archived",
            Self::ExperienceRestored { .. } => "experience.restored",
            Self::ExperienceErased { .. } => "experience.erased",
        }
    }

    /// Записи, которых касается изменение.
    #[must_use]
    pub fn records(&self) -> Vec<Uuid> {
        match self {
            Self::EntityAdded { entity } => vec![entity.entity_id],
            Self::EntityArchived { entity_id }
            | Self::EntityRestored { entity_id }
            | Self::EntityErased { entity_id } => vec![*entity_id],
            Self::ClaimAdded { claim } => {
                let mut ids = vec![claim.claim_id, claim.subject_id];
                ids.extend(claim.supersedes);
                ids.extend(&claim.evidence);
                ids
            }
            Self::ClaimArchived { claim_id }
            | Self::ClaimRestored { claim_id }
            | Self::ClaimErased { claim_id } => vec![*claim_id],
            Self::RelationAdded { relation } => {
                let mut ids = vec![relation.relation_id, relation.from, relation.to];
                ids.extend(&relation.evidence);
                ids
            }
            Self::ExperienceRecorded { experience } => {
                let mut ids = vec![experience.experience_id];
                ids.extend(&experience.memory_refs);
                ids
            }
            Self::ExperienceArchived { experience_id }
            | Self::ExperienceRestored { experience_id }
            | Self::ExperienceErased { experience_id } => vec![*experience_id],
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
    use crate::model::EntityKind;
    use crate::{Basis, Sensitivity, Source};
    use aurora_memory::Key as MemoryKey;

    #[test]
    fn payload_format_is_stable() {
        let payload = Payload {
            format: FORMAT,
            aurora_id: Uuid::nil(),
            seq: 1,
            event_id: Uuid::nil(),
            prev_hash: None,
            recorded_at_ms: 7,
            key_version: 1,
            initiator: Initiator::Aurora,
            reason: Some(Reason::new("вывод").unwrap()),
            change: Change::EntityAdded {
                entity: EntityMeta {
                    entity_id: Uuid::nil(),
                    kind: EntityKind::Concept,
                    name: MemoryKey::new("rust").unwrap(),
                    source: Source::Aurora,
                    basis: Basis::Inferred,
                    confidence: Some(70),
                    sensitivity: Sensitivity::Normal,
                    content_hash: "0".repeat(64),
                },
            },
        };
        let text = serde_json::to_string(&payload).unwrap();
        assert!(text.contains("\"type\":\"knowledge.entity_added\""));
        assert_eq!(serde_json::from_str::<Payload>(&text).unwrap(), payload);
        let extra = text.replacen("{\"format\":1,", "{\"format\":1,\"extra\":0,", 1);
        assert!(serde_json::from_str::<Payload>(&extra).is_err());
        let unknown = text.replace("knowledge.entity_added", "knowledge.entity_removed");
        assert!(serde_json::from_str::<Payload>(&unknown).is_err());
        assert_eq!(payload.change.event_type(), "knowledge.entity_added");
        assert_eq!(payload.change.records(), vec![Uuid::nil()]);
    }

    #[test]
    fn event_types_match_database_check() {
        // Ограничение базы: `^[a-z]+(\.[a-z_]+)+$`.
        let entity_id = Uuid::nil();
        let changes = [
            Change::EntityArchived { entity_id },
            Change::EntityRestored { entity_id },
            Change::EntityErased { entity_id },
            Change::ClaimArchived {
                claim_id: entity_id,
            },
            Change::ClaimRestored {
                claim_id: entity_id,
            },
            Change::ClaimErased {
                claim_id: entity_id,
            },
            Change::ExperienceArchived {
                experience_id: entity_id,
            },
            Change::ExperienceRestored {
                experience_id: entity_id,
            },
            Change::ExperienceErased {
                experience_id: entity_id,
            },
        ];
        for change in changes {
            let name = change.event_type();
            let (head, rest) = name.split_once('.').expect("точка");
            assert!(!head.is_empty() && head.chars().all(|c| c.is_ascii_lowercase()));
            assert!(
                !rest.is_empty() && rest.chars().all(|c| c.is_ascii_lowercase() || c == '_'),
                "{name}"
            );
        }
    }
}
