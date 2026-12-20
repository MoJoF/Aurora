//! Проверка знаний и опыта (`KNOWLEDGE_V1.md` §5): цепочка подписанных событий, правила, совпадение таблиц
//! с историей, вершина.
//!
//! Проверка не доверяет ни одному полю: состояние собирается из истории заново, а таблицы должны с ним
//! совпасть до байта. Содержание берётся из таблиц и сверяется с хешем в событии.

use std::collections::BTreeMap;

use aurora_identity::chain::{Chain, ChainError, Envelope};
use aurora_identity::{HistoryHead, VerifiedIdentity};
use aurora_storage::knowledge::{ClaimRow, EntityRow, ExperienceRow, RelationRow, Snapshot};
use uuid::Uuid;

use crate::convert::{
    claim_content_from_row, entity_content_from_row, experience_content_from_row, row_from_claim,
    row_from_entity, row_from_experience, row_from_stored_relation,
};
use crate::event::{Change, FORMAT, PURPOSE, Payload};
use crate::rules::{Content, EventContext, RuleViolation, State};

/// Нарушение целостности знаний.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IntegrityError {
    #[error("история знаний есть, а вершины нет")]
    MissingHead,
    #[error("вершина знаний есть, а истории нет")]
    EmptyHistory,
    #[error("записи знаний есть, а истории знаний нет")]
    Orphans,
    #[error(transparent)]
    Chain(#[from] ChainError),
    #[error("событие {seq}: нагрузка не разбирается: {reason}")]
    Malformed { seq: i64, reason: String },
    #[error("событие {seq}: неизвестная версия формата {format}")]
    Format { seq: i64, format: u32 },
    #[error("событие {seq}: изменение нарушает правила: {violation}")]
    Rule { seq: i64, violation: RuleViolation },
    #[error("{table} {id}: строка не соответствует модели: {reason}")]
    Row {
        table: &'static str,
        id: Uuid,
        reason: String,
    },
    #[error("{table} {id}: содержание не совпадает с хешем в истории")]
    ContentHash { table: &'static str, id: Uuid },
    #[error("{table} не совпадает с историей: {reason}")]
    Mismatch { table: &'static str, reason: String },
    #[error("вершина знаний не совпадает с историей: `{field}`")]
    Head { field: &'static str },
}

/// Знания, прошедшие проверку.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedKnowledge {
    pub aurora_id: Uuid,
    /// Состояние, собранное из истории.
    pub state: State,
    /// Последнее событие; `None` — знаний нет.
    pub head: Option<HistoryHead>,
    /// Версия записи вершины (для записи с проверкой одновременности).
    pub record_version: Option<i64>,
    pub last_event_at_ms: Option<i64>,
    /// Проверенные нагрузки событий по порядку.
    pub history: Vec<Payload>,
}

fn row_error(table: &'static str, id: Uuid) -> impl Fn(String) -> IntegrityError {
    move |reason| IntegrityError::Row { table, id, reason }
}

/// Содержание, прочитанное из таблицы для события.
enum Held {
    Entity(Option<crate::model::EntityContent>),
    Claim(Option<crate::model::ClaimContent>),
    Experience(Option<crate::model::ExperienceContent>),
    None,
}

/// Проверяет знания идентичности `identity`.
///
/// # Errors
/// [`IntegrityError`] — первое найденное нарушение.
pub fn verify(
    identity: &VerifiedIdentity,
    snapshot: &Snapshot,
) -> Result<VerifiedKnowledge, IntegrityError> {
    let head = match (&snapshot.head, snapshot.events.is_empty()) {
        (None, true) => {
            if snapshot.is_empty() {
                return Ok(VerifiedKnowledge {
                    aurora_id: identity.aurora_id,
                    state: State::default(),
                    head: None,
                    record_version: None,
                    last_event_at_ms: None,
                    history: Vec::new(),
                });
            }
            return Err(IntegrityError::Orphans);
        }
        (None, false) => return Err(IntegrityError::MissingHead),
        (Some(_), true) => return Err(IntegrityError::EmptyHistory),
        (Some(head), false) => head,
    };
    if head.aurora_id != identity.aurora_id {
        return Err(IntegrityError::Head { field: "aurora_id" });
    }
    let entities: BTreeMap<Uuid, &EntityRow> = snapshot
        .entities
        .iter()
        .map(|row| (row.entity_id, row))
        .collect();
    let claims: BTreeMap<Uuid, &ClaimRow> = snapshot
        .claims
        .iter()
        .map(|row| (row.claim_id, row))
        .collect();
    let experiences: BTreeMap<Uuid, &ExperienceRow> = snapshot
        .experiences
        .iter()
        .map(|row| (row.experience_id, row))
        .collect();

    let mut chain = Chain::new(identity, PURPOSE);
    let mut state = State::default();
    let mut history = Vec::with_capacity(snapshot.events.len());
    for row in &snapshot.events {
        chain.check_row(row)?;
        let seq = row.seq;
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
        chain.check_event(
            row,
            &Envelope {
                aurora_id: payload.aurora_id,
                seq: payload.seq,
                event_id: payload.event_id,
                event_type: payload.change.event_type(),
                prev_hash: payload.prev_hash.as_deref(),
                recorded_at_ms: payload.recorded_at_ms,
                key_version: payload.key_version,
            },
        )?;
        let held = match &payload.change {
            Change::EntityAdded { entity } => Held::Entity(row_content(
                "сущность",
                entity.entity_id,
                entities
                    .get(&entity.entity_id)
                    .and_then(|r| r.content.as_ref()),
                entity_content_from_row,
            )?),
            Change::ClaimAdded { claim } => Held::Claim(row_content(
                "утверждение",
                claim.claim_id,
                claims.get(&claim.claim_id).and_then(|r| r.content.as_ref()),
                claim_content_from_row,
            )?),
            Change::ExperienceRecorded { experience } => Held::Experience(row_content(
                "опыт",
                experience.experience_id,
                experiences
                    .get(&experience.experience_id)
                    .and_then(|r| r.content.as_ref()),
                experience_content_from_row,
            )?),
            _ => Held::None,
        };
        let content = match (&payload.change, &held) {
            (Change::EntityAdded { entity }, Held::Entity(Some(content))) => {
                check_content_hash(
                    "сущность",
                    entity.entity_id,
                    &entity.content_hash,
                    &content.hash(),
                )?;
                Some(Content::Entity(content))
            }
            (Change::ClaimAdded { claim }, Held::Claim(Some(content))) => {
                check_content_hash(
                    "утверждение",
                    claim.claim_id,
                    &claim.content_hash,
                    &content.hash(),
                )?;
                Some(Content::Claim(content))
            }
            (Change::ExperienceRecorded { experience }, Held::Experience(Some(content))) => {
                check_content_hash(
                    "опыт",
                    experience.experience_id,
                    &experience.content_hash,
                    &content.hash(),
                )?;
                Some(Content::Experience(content))
            }
            _ => None,
        };
        state
            .apply(
                EventContext {
                    seq,
                    recorded_at_ms: payload.recorded_at_ms,
                    initiator: payload.initiator,
                    reason: payload.reason.as_ref(),
                },
                &payload.change,
                content,
            )
            .map_err(|violation| IntegrityError::Rule { seq, violation })?;
        history.push(payload);
    }

    compare_entities(&state, &snapshot.entities)?;
    compare_claims(&state, &snapshot.claims)?;
    compare_relations(&state, &snapshot.relations)?;
    compare_experiences(&state, &snapshot.experiences)?;

    let last = &snapshot.events[snapshot.events.len() - 1];
    if head.head_seq != last.seq {
        return Err(IntegrityError::Head { field: "head_seq" });
    }
    if head.head_hash != last.hash {
        return Err(IntegrityError::Head { field: "head_hash" });
    }
    Ok(VerifiedKnowledge {
        aurora_id: identity.aurora_id,
        state,
        head: Some(HistoryHead {
            seq: last.seq,
            hash: last.hash.clone(),
        }),
        record_version: Some(head.version),
        last_event_at_ms: Some(last.recorded_at_ms),
        history,
    })
}

fn check_content_hash(
    table: &'static str,
    id: Uuid,
    expected: &str,
    actual: &[u8; 32],
) -> Result<(), IntegrityError> {
    if aurora_identity::event::hex(actual) == expected {
        Ok(())
    } else {
        Err(IntegrityError::ContentHash { table, id })
    }
}

fn row_content<T, R>(
    table: &'static str,
    id: Uuid,
    row: Option<&R>,
    convert: impl Fn(&R) -> Result<T, String>,
) -> Result<Option<T>, IntegrityError> {
    row.map(convert).transpose().map_err(row_error(table, id))
}

fn compare_entities(state: &State, actual: &[EntityRow]) -> Result<(), IntegrityError> {
    let mut actual: BTreeMap<Uuid, &EntityRow> = actual.iter().map(|r| (r.entity_id, r)).collect();
    for entity in state.entities() {
        let id = entity.meta.entity_id;
        let expected = row_from_entity(entity).map_err(row_error("сущность", id))?;
        let Some(row) = actual.remove(&id) else {
            return Err(IntegrityError::Mismatch {
                table: "сущности",
                reason: format!("нет сущности {id}"),
            });
        };
        if let Some(field) = entity_difference(&expected, row) {
            return Err(IntegrityError::Mismatch {
                table: "сущности",
                reason: format!("сущность {id}: `{field}`"),
            });
        }
    }
    if let Some(id) = actual.keys().next() {
        return Err(IntegrityError::Mismatch {
            table: "сущности",
            reason: format!("сущность {id} не записана в истории"),
        });
    }
    Ok(())
}

fn entity_difference(expected: &EntityRow, actual: &EntityRow) -> Option<&'static str> {
    let checks: [(&'static str, bool); 12] = [
        ("entity_id", expected.entity_id == actual.entity_id),
        ("created_seq", expected.created_seq == actual.created_seq),
        ("created_at", expected.created_at_ms == actual.created_at_ms),
        ("kind", expected.kind == actual.kind),
        ("status", expected.status == actual.status),
        ("name", expected.name == actual.name),
        ("source", expected.source == actual.source),
        ("basis", expected.basis == actual.basis),
        ("confidence", expected.confidence == actual.confidence),
        ("sensitivity", expected.sensitivity == actual.sensitivity),
        ("content_hash", expected.content_hash == actual.content_hash),
        ("content", expected.content == actual.content),
    ];
    checks
        .iter()
        .find(|(_, same)| !same)
        .map(|(field, _)| *field)
}

fn compare_claims(state: &State, actual: &[ClaimRow]) -> Result<(), IntegrityError> {
    let mut actual: BTreeMap<Uuid, &ClaimRow> = actual.iter().map(|r| (r.claim_id, r)).collect();
    for claim in state.claims() {
        let id = claim.meta.claim_id;
        let expected = row_from_claim(claim).map_err(row_error("утверждение", id))?;
        let Some(row) = actual.remove(&id) else {
            return Err(IntegrityError::Mismatch {
                table: "утверждения",
                reason: format!("нет утверждения {id}"),
            });
        };
        if let Some(field) = claim_difference(&expected, row) {
            return Err(IntegrityError::Mismatch {
                table: "утверждения",
                reason: format!("утверждение {id}: `{field}`"),
            });
        }
    }
    if let Some(id) = actual.keys().next() {
        return Err(IntegrityError::Mismatch {
            table: "утверждения",
            reason: format!("утверждение {id} не записано в истории"),
        });
    }
    Ok(())
}

fn claim_difference(expected: &ClaimRow, actual: &ClaimRow) -> Option<&'static str> {
    let checks: [(&'static str, bool); 17] = [
        ("claim_id", expected.claim_id == actual.claim_id),
        ("created_seq", expected.created_seq == actual.created_seq),
        ("created_at", expected.created_at_ms == actual.created_at_ms),
        ("status", expected.status == actual.status),
        ("subject", expected.subject_id == actual.subject_id),
        ("predicate", expected.predicate == actual.predicate),
        ("source", expected.source == actual.source),
        ("basis", expected.basis == actual.basis),
        ("confidence", expected.confidence == actual.confidence),
        ("sensitivity", expected.sensitivity == actual.sensitivity),
        ("valid_from", expected.valid_from_ms == actual.valid_from_ms),
        (
            "valid_until",
            expected.valid_until_ms == actual.valid_until_ms,
        ),
        ("supersedes", expected.supersedes == actual.supersedes),
        ("evidence", expected.evidence == actual.evidence),
        ("content_hash", expected.content_hash == actual.content_hash),
        ("content", expected.content == actual.content),
        ("dedup_hash", expected.dedup_hash == actual.dedup_hash),
    ];
    checks
        .iter()
        .find(|(_, same)| !same)
        .map(|(field, _)| *field)
}

fn compare_relations(state: &State, actual: &[RelationRow]) -> Result<(), IntegrityError> {
    let mut actual: BTreeMap<Uuid, &RelationRow> =
        actual.iter().map(|r| (r.relation_id, r)).collect();
    for stored in state.relations() {
        let id = stored.relation.relation_id;
        let expected =
            row_from_stored_relation(&stored.relation, stored.created_seq, stored.created_at_ms);
        match actual.remove(&id) {
            Some(row) if *row == expected => {}
            Some(_) => {
                return Err(IntegrityError::Mismatch {
                    table: "связи",
                    reason: format!("связь {id} изменена"),
                });
            }
            None => {
                return Err(IntegrityError::Mismatch {
                    table: "связи",
                    reason: format!("нет связи {id}"),
                });
            }
        }
    }
    if let Some(id) = actual.keys().next() {
        return Err(IntegrityError::Mismatch {
            table: "связи",
            reason: format!("связь {id} не записана в истории"),
        });
    }
    Ok(())
}

fn compare_experiences(state: &State, actual: &[ExperienceRow]) -> Result<(), IntegrityError> {
    let mut actual: BTreeMap<Uuid, &ExperienceRow> =
        actual.iter().map(|r| (r.experience_id, r)).collect();
    for experience in state.experiences() {
        let id = experience.meta.experience_id;
        let expected = row_from_experience(experience).map_err(row_error("опыт", id))?;
        let Some(row) = actual.remove(&id) else {
            return Err(IntegrityError::Mismatch {
                table: "опыт",
                reason: format!("нет записи опыта {id}"),
            });
        };
        if let Some(field) = experience_difference(&expected, row) {
            return Err(IntegrityError::Mismatch {
                table: "опыт",
                reason: format!("запись опыта {id}: `{field}`"),
            });
        }
    }
    if let Some(id) = actual.keys().next() {
        return Err(IntegrityError::Mismatch {
            table: "опыт",
            reason: format!("запись опыта {id} не записана в истории"),
        });
    }
    Ok(())
}

fn experience_difference(expected: &ExperienceRow, actual: &ExperienceRow) -> Option<&'static str> {
    let checks: [(&'static str, bool); 12] = [
        (
            "experience_id",
            expected.experience_id == actual.experience_id,
        ),
        ("created_seq", expected.created_seq == actual.created_seq),
        ("created_at", expected.created_at_ms == actual.created_at_ms),
        ("status", expected.status == actual.status),
        ("outcome", expected.outcome == actual.outcome),
        ("source", expected.source == actual.source),
        ("basis", expected.basis == actual.basis),
        ("confidence", expected.confidence == actual.confidence),
        ("sensitivity", expected.sensitivity == actual.sensitivity),
        ("memory_refs", expected.memory_refs == actual.memory_refs),
        ("content_hash", expected.content_hash == actual.content_hash),
        ("content", expected.content == actual.content),
    ];
    checks
        .iter()
        .find(|(_, same)| !same)
        .map(|(field, _)| *field)
}
