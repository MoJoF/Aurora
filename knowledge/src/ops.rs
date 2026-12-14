//! Операции со знаниями и опытом в базе (`KNOWLEDGE_V1.md` §6–10).
//!
//! Запись выполняется в одной транзакции: идентичность проверяется, состояние собирается из таблиц, изменение
//! проходит правила (`crate::rules`), затем записываются событие и его следствия. Вся история при записи не
//! перепроверяется: это делают запуск ядра, команда `verify` и проверка копии.

use aurora_identity::event::hex;
use aurora_identity::{IdentityError, IdentitySigningKey, KeyMismatch, Reason, VerifiedIdentity};
use aurora_memory::{Sensitivity, Source};
use aurora_storage::knowledge::{
    ClaimQuery, EntityQuery, ExperienceQuery, HeadRecord, MAX_SEARCH_RESULTS,
};
use aurora_storage::{Database, StorageError, Transaction};
use uuid::Uuid;

use crate::convert::{
    claim_from_row, entity_from_row, experience_from_row, relation_from_row, row_from_claim,
    row_from_entity, row_from_experience, row_from_stored_relation,
};
use crate::event::{self, Change, FORMAT, Initiator, Payload};
use crate::model::{
    Claim, ClaimContent, ClaimMeta, Entity, EntityContent, EntityMeta, Experience,
    ExperienceContent, ExperienceMeta, NewClaim, NewEntity, NewExperience, NewRelation, Relation,
    random_nonce,
};
use crate::rules::{Conflict, Content, EventContext, RuleViolation, State, StoredRelation};
use crate::verify::{IntegrityError, VerifiedKnowledge, verify};

/// Ошибка операции со знаниями.
#[derive(Debug, thiserror::Error)]
pub enum KnowledgeError {
    #[error("идентичность: {0}")]
    Identity(#[from] IdentityError),
    #[error("нарушена целостность знаний: {0}")]
    Integrity(#[from] IntegrityError),
    #[error("изменение отклонено: {0}")]
    Rule(#[from] RuleViolation),
    #[error("неверные данные: {0}")]
    Input(String),
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error("внутренняя ошибка: {0}")]
    Internal(String),
}

impl From<KeyMismatch> for KnowledgeError {
    fn from(error: KeyMismatch) -> Self {
        Self::Identity(IdentityError::Key(error))
    }
}

/// Проверенные идентичность и знания.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loaded {
    pub identity: VerifiedIdentity,
    pub knowledge: VerifiedKnowledge,
}

/// Результат изменения.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    /// Номер события.
    pub seq: i64,
    /// Записанная или изменённая запись.
    pub id: Option<Uuid>,
    /// Противоречия, которых касается изменение (§7).
    pub conflicts: Vec<Conflict>,
}

async fn identity_in(tx: &mut Transaction) -> Result<VerifiedIdentity, KnowledgeError> {
    let record = tx
        .identity()
        .load()
        .await?
        .ok_or(IdentityError::NotCreated)?;
    let events = tx.identity().events(record.aurora_id).await?;
    Ok(aurora_identity::verify(&record, &events).map_err(IdentityError::from)?)
}

/// Загружает и полностью проверяет идентичность и знания (§5).
///
/// # Errors
/// [`KnowledgeError::Identity`] — идентичности нет или она не проходит проверку;
/// [`KnowledgeError::Integrity`]; ошибки базы.
pub async fn load(db: &Database) -> Result<Loaded, KnowledgeError> {
    let mut tx = db.begin_consistent().await?;
    let identity = identity_in(&mut tx).await?;
    let snapshot = tx.knowledge().snapshot(identity.aurora_id).await?;
    let knowledge = verify(&identity, &snapshot)?;
    tx.rollback().await?;
    Ok(Loaded {
        identity,
        knowledge,
    })
}

/// Состояние из таблиц, без проверки истории.
async fn state_in(tx: &mut Transaction, aurora_id: Uuid) -> Result<State, KnowledgeError> {
    let mut state = State::default();
    for row in tx.knowledge().entities(aurora_id).await? {
        let entity = entity_from_row(&row).map_err(|reason| IntegrityError::Row {
            table: "сущность",
            id: row.entity_id,
            reason,
        })?;
        state
            .insert_loaded_entity(entity)
            .map_err(|v| IntegrityError::Mismatch {
                table: "сущности",
                reason: v.to_string(),
            })?;
    }
    for row in tx.knowledge().claims(aurora_id).await? {
        let claim = claim_from_row(&row).map_err(|reason| IntegrityError::Row {
            table: "утверждение",
            id: row.claim_id,
            reason,
        })?;
        state
            .insert_loaded_claim(claim)
            .map_err(|v| IntegrityError::Mismatch {
                table: "утверждения",
                reason: v.to_string(),
            })?;
    }
    for row in tx.knowledge().relations(aurora_id).await? {
        let relation = relation_from_row(&row).map_err(|reason| IntegrityError::Row {
            table: "связь",
            id: row.relation_id,
            reason,
        })?;
        state
            .insert_loaded_relation(StoredRelation {
                relation,
                created_seq: row.created_seq,
                created_at_ms: row.created_at_ms,
            })
            .map_err(|v| IntegrityError::Mismatch {
                table: "связи",
                reason: v.to_string(),
            })?;
    }
    for row in tx.knowledge().experiences(aurora_id).await? {
        let experience = experience_from_row(&row).map_err(|reason| IntegrityError::Row {
            table: "опыт",
            id: row.experience_id,
            reason,
        })?;
        state
            .insert_loaded_experience(experience)
            .map_err(|v| IntegrityError::Mismatch {
                table: "опыт",
                reason: v.to_string(),
            })?;
    }
    Ok(state)
}

struct Current {
    state: State,
    head: Option<HeadRecord>,
    last_event_at_ms: Option<i64>,
}

async fn current_in(tx: &mut Transaction, aurora_id: Uuid) -> Result<Current, KnowledgeError> {
    Ok(Current {
        state: state_in(tx, aurora_id).await?,
        head: tx.knowledge().head(aurora_id).await?,
        last_event_at_ms: tx.knowledge().last_event_at_ms(aurora_id).await?,
    })
}

/// Содержание, подготовленное к записи.
enum Prepared {
    Entity(EntityContent),
    Claim(ClaimContent),
    Experience(ExperienceContent),
}

impl Prepared {
    fn as_content(&self) -> Content<'_> {
        match self {
            Self::Entity(content) => Content::Entity(content),
            Self::Claim(content) => Content::Claim(content),
            Self::Experience(content) => Content::Experience(content),
        }
    }
}

fn memory_refs(change: &Change) -> Vec<Uuid> {
    match change {
        Change::ClaimAdded { claim } => claim.evidence.clone(),
        Change::RelationAdded { relation } => relation.evidence.clone(),
        Change::ExperienceRecorded { experience } => experience.memory_refs.clone(),
        _ => Vec::new(),
    }
}

async fn check_memory_refs(
    tx: &mut Transaction,
    aurora_id: Uuid,
    ids: &[Uuid],
) -> Result<(), KnowledgeError> {
    if ids.is_empty() {
        return Ok(());
    }
    let present = tx.knowledge().memories_present(aurora_id, ids).await?;
    let missing: Vec<String> = ids
        .iter()
        .filter(|id| !present.contains(id))
        .map(ToString::to_string)
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(KnowledgeError::Input(format!(
            "нет таких воспоминаний: {}",
            missing.join(", ")
        )))
    }
}

/// Записывает одно изменение: правила, событие, следствия в таблицах.
async fn commit(
    db: &Database,
    key: &IdentitySigningKey,
    initiator: Initiator,
    reason: Option<Reason>,
    change: Change,
    content: Option<Prepared>,
) -> Result<(i64, State), KnowledgeError> {
    let mut tx = db.begin_consistent().await?;
    let identity = identity_in(&mut tx).await?;
    identity.check_key(key)?;
    let aurora_id = identity.aurora_id;
    check_memory_refs(&mut tx, aurora_id, &memory_refs(&change)).await?;
    let Current {
        mut state,
        head,
        last_event_at_ms,
    } = current_in(&mut tx, aurora_id).await?;
    let recorded_at_ms = tx
        .identity()
        .now_ms()
        .await?
        .max(last_event_at_ms.unwrap_or(i64::MIN))
        .max(
            identity
                .key_introduced_at_ms(identity.key_version())
                .unwrap_or(i64::MIN),
        );
    let seq = head.as_ref().map_or(1, |h| h.head_seq + 1);
    state.apply(
        EventContext {
            seq,
            recorded_at_ms,
            initiator,
            reason: reason.as_ref(),
        },
        &change,
        content.as_ref().map(Prepared::as_content),
    )?;
    let payload = Payload {
        format: FORMAT,
        aurora_id,
        seq,
        event_id: Uuid::now_v7(),
        prev_hash: head.as_ref().map(|h| hex(&h.head_hash)),
        recorded_at_ms,
        key_version: identity.key_version(),
        initiator,
        reason,
        change,
    };
    let sealed = event::seal(&payload, key).map_err(|e| KnowledgeError::Internal(e.to_string()))?;
    tx.knowledge()
        .append(aurora_id, head.as_ref().map(|h| h.version), &sealed)
        .await?;
    write_consequences(&mut tx, aurora_id, &state, &payload.change).await?;
    tx.commit().await?;
    Ok((seq, state))
}

async fn write_consequences(
    tx: &mut Transaction,
    aurora_id: Uuid,
    state: &State,
    change: &Change,
) -> Result<(), KnowledgeError> {
    match change {
        Change::EntityAdded { entity } => {
            let stored = state
                .entity(entity.entity_id)
                .ok_or_else(|| KnowledgeError::Internal("записанная сущность исчезла".into()))?;
            let row = row_from_entity(stored).map_err(KnowledgeError::Internal)?;
            tx.knowledge().insert_entity(aurora_id, &row).await?;
        }
        Change::EntityArchived { entity_id } | Change::EntityRestored { entity_id } => {
            let status = state
                .entity(*entity_id)
                .map(|e| e.status.as_str())
                .ok_or_else(|| KnowledgeError::Internal("сущность исчезла".into()))?;
            tx.knowledge()
                .set_entity_status(aurora_id, *entity_id, status)
                .await?;
        }
        Change::EntityErased { entity_id } => {
            tx.knowledge().erase_entity(aurora_id, *entity_id).await?;
        }
        Change::ClaimAdded { claim } => {
            // Сначала замена: освобождает ключ дубликата заменяемого утверждения.
            if let Some(target) = claim.supersedes {
                let status = state
                    .claim(target)
                    .map(|c| c.status.as_str())
                    .ok_or_else(|| {
                        KnowledgeError::Internal("заменяемое утверждение исчезло".into())
                    })?;
                tx.knowledge()
                    .set_claim_status(aurora_id, target, status)
                    .await?;
            }
            let stored = state
                .claim(claim.claim_id)
                .ok_or_else(|| KnowledgeError::Internal("записанное утверждение исчезло".into()))?;
            let row = row_from_claim(stored).map_err(KnowledgeError::Internal)?;
            tx.knowledge().insert_claim(aurora_id, &row).await?;
        }
        Change::ClaimArchived { claim_id } | Change::ClaimRestored { claim_id } => {
            let status = state
                .claim(*claim_id)
                .map(|c| c.status.as_str())
                .ok_or_else(|| KnowledgeError::Internal("утверждение исчезло".into()))?;
            tx.knowledge()
                .set_claim_status(aurora_id, *claim_id, status)
                .await?;
        }
        Change::ClaimErased { claim_id } => {
            tx.knowledge().erase_claim(aurora_id, *claim_id).await?;
        }
        Change::RelationAdded { relation } => {
            let stored = state
                .relations()
                .find(|stored| stored.relation.relation_id == relation.relation_id)
                .ok_or_else(|| KnowledgeError::Internal("записанная связь исчезла".into()))?;
            tx.knowledge()
                .insert_relation(
                    aurora_id,
                    &row_from_stored_relation(
                        &stored.relation,
                        stored.created_seq,
                        stored.created_at_ms,
                    ),
                )
                .await?;
        }
        Change::ExperienceRecorded { experience } => {
            let stored = state.experience(experience.experience_id).ok_or_else(|| {
                KnowledgeError::Internal("записанная запись опыта исчезла".into())
            })?;
            let row = row_from_experience(stored).map_err(KnowledgeError::Internal)?;
            tx.knowledge().insert_experience(aurora_id, &row).await?;
        }
        Change::ExperienceArchived { experience_id }
        | Change::ExperienceRestored { experience_id } => {
            let status = state
                .experience(*experience_id)
                .map(|e| e.status.as_str())
                .ok_or_else(|| KnowledgeError::Internal("запись опыта исчезла".into()))?;
            tx.knowledge()
                .set_experience_status(aurora_id, *experience_id, status)
                .await?;
        }
        Change::ExperienceErased { experience_id } => {
            tx.knowledge()
                .erase_experience(aurora_id, *experience_id)
                .await?;
        }
    }
    Ok(())
}

fn conflicts_of(state: &State, ids: &[Uuid]) -> Vec<Conflict> {
    state
        .conflicts()
        .into_iter()
        .filter(|c| ids.iter().any(|id| c.involves(*id)))
        .collect()
}

fn default_source(initiator: Initiator) -> Source {
    match initiator {
        Initiator::OwnerConsole => Source::Owner,
        Initiator::Aurora => Source::Aurora,
    }
}

/// Готовит сущность к записи.
///
/// # Errors
/// [`KnowledgeError::Input`] — поля не соответствуют §2.
pub fn prepare_entity(
    new: NewEntity,
    initiator: Initiator,
) -> Result<(EntityMeta, EntityContent), KnowledgeError> {
    let content = EntityContent {
        nonce: random_nonce().map_err(KnowledgeError::Internal)?,
        title: new.title,
        description: new.description,
        domain: new.domain,
        aliases: new.aliases,
        source_ref: new.source_ref,
    };
    content.validate().map_err(KnowledgeError::Input)?;
    let meta = EntityMeta {
        entity_id: Uuid::now_v7(),
        kind: new.kind,
        name: new.name,
        source: new.source.unwrap_or_else(|| default_source(initiator)),
        basis: new.basis,
        confidence: new.confidence,
        sensitivity: new.sensitivity.unwrap_or(Sensitivity::Normal),
        content_hash: hex(&content.hash()),
    };
    meta.validate().map_err(KnowledgeError::Input)?;
    Ok((meta, content))
}

/// Записывает сущность (§6.1).
///
/// # Errors
/// [`KnowledgeError::Input`]; [`KnowledgeError::Rule`] — имя занято; [`KnowledgeError::Identity`];
/// [`StorageError::Conflict`] — знания изменены одновременно; ошибки базы.
pub async fn add_entity(
    db: &Database,
    key: &IdentitySigningKey,
    initiator: Initiator,
    new: NewEntity,
    reason: Option<Reason>,
) -> Result<Written, KnowledgeError> {
    let (meta, content) = prepare_entity(new, initiator)?;
    let id = meta.entity_id;
    let (seq, state) = commit(
        db,
        key,
        initiator,
        reason,
        Change::EntityAdded { entity: meta },
        Some(Prepared::Entity(content)),
    )
    .await?;
    Ok(Written {
        seq,
        id: Some(id),
        conflicts: conflicts_of(&state, &[id]),
    })
}

/// Разрешает сущность по идентификатору или имени.
///
/// # Errors
/// [`KnowledgeError::Input`] — сущности нет; ошибки базы.
pub async fn resolve_entity(
    tx: &mut Transaction,
    aurora_id: Uuid,
    text: &str,
) -> Result<Uuid, KnowledgeError> {
    if let Ok(id) = Uuid::parse_str(text)
        && tx.knowledge().entity(aurora_id, id).await?.is_some()
    {
        return Ok(id);
    }
    tx.knowledge()
        .entity_by_name(aurora_id, text)
        .await?
        .map(|e| e.entity_id)
        .ok_or_else(|| KnowledgeError::Input(format!("сущности `{text}` нет")))
}

/// Готовит утверждение к записи: субъект и объект заданы идентификаторами.
fn prepare_claim(
    new: NewClaim,
    subject_id: Uuid,
    object_id: Option<Uuid>,
    initiator: Initiator,
) -> Result<(ClaimMeta, ClaimContent), KnowledgeError> {
    let time = |text: Option<String>| {
        text.map(|t| aurora_memory::time::parse_utc(&t))
            .transpose()
            .map_err(KnowledgeError::Input)
    };
    let content = ClaimContent {
        nonce: random_nonce().map_err(KnowledgeError::Internal)?,
        object_id,
        value: new.value,
        statement: new.statement,
        source_ref: new.source_ref,
    };
    content.validate().map_err(KnowledgeError::Input)?;
    let meta = ClaimMeta {
        claim_id: Uuid::now_v7(),
        subject_id,
        predicate: new.predicate,
        source: new.source.unwrap_or_else(|| default_source(initiator)),
        basis: new.basis,
        confidence: new.confidence,
        sensitivity: new.sensitivity.unwrap_or(Sensitivity::Normal),
        valid_from_ms: time(new.valid_from)?,
        valid_until_ms: time(new.valid_until)?,
        supersedes: new.supersedes,
        evidence: new.evidence,
        content_hash: hex(&content.hash()),
    };
    meta.validate().map_err(KnowledgeError::Input)?;
    Ok((meta, content))
}

/// Записывает утверждение (§6.1–6.2). `subject` и `object` — идентификаторы или имена сущностей.
///
/// # Errors
/// [`KnowledgeError::Input`] — неверные поля или нет сущности; [`KnowledgeError::Rule`] — дубликат,
/// неверная замена; [`KnowledgeError::Identity`]; ошибки базы.
pub async fn add_claim(
    db: &Database,
    key: &IdentitySigningKey,
    initiator: Initiator,
    new: NewClaim,
    reason: Option<Reason>,
) -> Result<Written, KnowledgeError> {
    let (subject_id, object_id) = {
        let mut tx = db.begin_consistent().await?;
        let identity = identity_in(&mut tx).await?;
        let subject_id = resolve_entity(&mut tx, identity.aurora_id, &new.subject).await?;
        let object_id = match &new.object {
            Some(object) => Some(resolve_entity(&mut tx, identity.aurora_id, object).await?),
            None => None,
        };
        tx.rollback().await?;
        (subject_id, object_id)
    };
    let (meta, content) = prepare_claim(new, subject_id, object_id, initiator)?;
    let id = meta.claim_id;
    let (seq, state) = commit(
        db,
        key,
        initiator,
        reason,
        Change::ClaimAdded { claim: meta },
        Some(Prepared::Claim(content)),
    )
    .await?;
    Ok(Written {
        seq,
        id: Some(id),
        conflicts: conflicts_of(&state, &[id, subject_id]),
    })
}

/// Записывает связь сущностей (§4). `from` и `to` — идентификаторы или имена.
///
/// # Errors
/// [`KnowledgeError::Input`]; [`KnowledgeError::Rule`] — такая связь уже есть; ошибки базы.
pub async fn add_relation(
    db: &Database,
    key: &IdentitySigningKey,
    initiator: Initiator,
    new: NewRelation,
    reason: Reason,
) -> Result<Written, KnowledgeError> {
    let (from, to) = {
        let mut tx = db.begin_consistent().await?;
        let identity = identity_in(&mut tx).await?;
        let from = resolve_entity(&mut tx, identity.aurora_id, &new.from).await?;
        let to = resolve_entity(&mut tx, identity.aurora_id, &new.to).await?;
        tx.rollback().await?;
        (from, to)
    };
    let relation = Relation {
        relation_id: Uuid::now_v7(),
        from,
        to,
        relation_type: new.relation_type,
        source: new.source.unwrap_or_else(|| default_source(initiator)),
        basis: new.basis,
        confidence: new.confidence,
        evidence: new.evidence,
    };
    relation.validate().map_err(KnowledgeError::Input)?;
    let id = relation.relation_id;
    let (seq, state) = commit(
        db,
        key,
        initiator,
        Some(reason),
        Change::RelationAdded {
            relation: relation.clone(),
        },
        None,
    )
    .await?;
    Ok(Written {
        seq,
        id: Some(id),
        conflicts: conflicts_of(&state, &[from, to]),
    })
}

/// Готовит запись опыта к записи.
///
/// # Errors
/// [`KnowledgeError::Input`] — поля не соответствуют §8.
pub fn prepare_experience(
    new: NewExperience,
    initiator: Initiator,
) -> Result<(ExperienceMeta, ExperienceContent), KnowledgeError> {
    let content = ExperienceContent {
        nonce: random_nonce().map_err(KnowledgeError::Internal)?,
        situation: new.situation,
        action: new.action,
        lesson: new.lesson,
        applies_to: new.applies_to,
        domain: new.domain,
    };
    content.validate().map_err(KnowledgeError::Input)?;
    let meta = ExperienceMeta {
        experience_id: Uuid::now_v7(),
        outcome: new.outcome,
        source: new.source.unwrap_or_else(|| default_source(initiator)),
        basis: new.basis,
        confidence: new.confidence,
        sensitivity: new.sensitivity.unwrap_or(Sensitivity::Normal),
        memory_refs: new.memory_refs,
        content_hash: hex(&content.hash()),
    };
    meta.validate().map_err(KnowledgeError::Input)?;
    Ok((meta, content))
}

/// Записывает опыт (§8).
///
/// # Errors
/// [`KnowledgeError::Input`]; [`KnowledgeError::Rule`] — дубликат; ошибки базы.
pub async fn add_experience(
    db: &Database,
    key: &IdentitySigningKey,
    initiator: Initiator,
    new: NewExperience,
    reason: Option<Reason>,
) -> Result<Written, KnowledgeError> {
    let (meta, content) = prepare_experience(new, initiator)?;
    let id = meta.experience_id;
    let (seq, _state) = commit(
        db,
        key,
        initiator,
        reason,
        Change::ExperienceRecorded { experience: meta },
        Some(Prepared::Experience(content)),
    )
    .await?;
    Ok(Written {
        seq,
        id: Some(id),
        conflicts: Vec::new(),
    })
}

/// Что менять.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Subject {
    Entity(Uuid),
    Claim(Uuid),
    Experience(Uuid),
}

/// Действие над записью.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Archive,
    Restore,
    /// Только владелец (§6.4).
    Erase,
}

impl Subject {
    fn id(self) -> Uuid {
        match self {
            Self::Entity(id) | Self::Claim(id) | Self::Experience(id) => id,
        }
    }
}

/// Меняет состояние записи (§6.3–6.4).
///
/// # Errors
/// Как у [`add_entity`]; [`KnowledgeError::Rule`] — переход недопустим или стирание не владельцем.
pub async fn lifecycle(
    db: &Database,
    key: &IdentitySigningKey,
    initiator: Initiator,
    subject: Subject,
    action: Action,
    reason: Reason,
) -> Result<Written, KnowledgeError> {
    let change = match (subject, action) {
        (Subject::Entity(id), Action::Archive) => Change::EntityArchived { entity_id: id },
        (Subject::Entity(id), Action::Restore) => Change::EntityRestored { entity_id: id },
        (Subject::Entity(id), Action::Erase) => Change::EntityErased { entity_id: id },
        (Subject::Claim(id), Action::Archive) => Change::ClaimArchived { claim_id: id },
        (Subject::Claim(id), Action::Restore) => Change::ClaimRestored { claim_id: id },
        (Subject::Claim(id), Action::Erase) => Change::ClaimErased { claim_id: id },
        (Subject::Experience(id), Action::Archive) => {
            Change::ExperienceArchived { experience_id: id }
        }
        (Subject::Experience(id), Action::Restore) => {
            Change::ExperienceRestored { experience_id: id }
        }
        (Subject::Experience(id), Action::Erase) => Change::ExperienceErased { experience_id: id },
    };
    let id = subject.id();
    let (seq, state) = commit(db, key, initiator, Some(reason), change, None).await?;
    Ok(Written {
        seq,
        id: None,
        conflicts: conflicts_of(&state, &[id]),
    })
}

/// Поиск сущностей (§10). Читает текущее состояние; целостность проверяется при запуске и командой `verify`.
///
/// # Errors
/// [`KnowledgeError::Identity`]; [`KnowledgeError::Integrity`] — строка не соответствует модели; ошибки базы.
pub async fn search_entities(
    db: &Database,
    query: &EntityQuery,
) -> Result<Vec<Entity>, KnowledgeError> {
    let mut tx = db.begin_consistent().await?;
    let identity = identity_in(&mut tx).await?;
    let rows = tx
        .knowledge()
        .search_entities(identity.aurora_id, query)
        .await?;
    tx.rollback().await?;
    rows.iter()
        .map(|row| {
            entity_from_row(row).map_err(|reason| IntegrityError::Row {
                table: "сущность",
                id: row.entity_id,
                reason,
            })
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(KnowledgeError::from)
}

/// Поиск утверждений.
///
/// # Errors
/// Как у [`search_entities`].
pub async fn search_claims(
    db: &Database,
    query: &ClaimQuery,
) -> Result<Vec<Claim>, KnowledgeError> {
    let mut tx = db.begin_consistent().await?;
    let identity = identity_in(&mut tx).await?;
    let rows = tx
        .knowledge()
        .search_claims(identity.aurora_id, query)
        .await?;
    tx.rollback().await?;
    rows.iter()
        .map(|row| {
            claim_from_row(row).map_err(|reason| IntegrityError::Row {
                table: "утверждение",
                id: row.claim_id,
                reason,
            })
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(KnowledgeError::from)
}

/// Поиск опыта.
///
/// # Errors
/// Как у [`search_entities`].
pub async fn search_experiences(
    db: &Database,
    query: &ExperienceQuery,
) -> Result<Vec<Experience>, KnowledgeError> {
    let mut tx = db.begin_consistent().await?;
    let identity = identity_in(&mut tx).await?;
    let rows = tx
        .knowledge()
        .search_experiences(identity.aurora_id, query)
        .await?;
    tx.rollback().await?;
    rows.iter()
        .map(|row| {
            experience_from_row(row).map_err(|reason| IntegrityError::Row {
                table: "опыт",
                id: row.experience_id,
                reason,
            })
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(KnowledgeError::from)
}

/// Сущность по идентификатору или имени вместе с её утверждениями и связями.
///
/// # Errors
/// [`KnowledgeError::Input`] — сущности нет; [`KnowledgeError::Identity`]; ошибки базы.
pub async fn entity_with_details(db: &Database, text: &str) -> Result<Entity, KnowledgeError> {
    let mut tx = db.begin_consistent().await?;
    let identity = identity_in(&mut tx).await?;
    let id = resolve_entity(&mut tx, identity.aurora_id, text).await?;
    let row = tx
        .knowledge()
        .entity(identity.aurora_id, id)
        .await?
        .ok_or_else(|| KnowledgeError::Input(format!("сущности `{text}` нет")))?;
    tx.rollback().await?;
    entity_from_row(&row).map_err(|reason| {
        KnowledgeError::Integrity(IntegrityError::Row {
            table: "сущность",
            id,
            reason,
        })
    })
}

/// Текущее состояние из таблиц, без проверки истории.
///
/// # Errors
/// [`KnowledgeError::Identity`]; [`KnowledgeError::Integrity`]; ошибки базы.
pub async fn current_state(db: &Database) -> Result<State, KnowledgeError> {
    let mut tx = db.begin_consistent().await?;
    let identity = identity_in(&mut tx).await?;
    let state = state_in(&mut tx, identity.aurora_id).await?;
    tx.rollback().await?;
    Ok(state)
}

/// Утверждение для запроса к модели: с названиями субъекта и объекта.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fact {
    pub claim: Claim,
    pub subject: String,
    pub object: Option<String>,
}

/// Действующие утверждения по словам запроса — для запроса к модели (`KNOWLEDGE_V1.md` §9).
///
/// # Errors
/// Как у [`search_entities`].
pub async fn facts(db: &Database, text: &str, limit: i64) -> Result<Vec<Fact>, KnowledgeError> {
    let query = ClaimQuery {
        text: Some(text.to_owned()),
        limit: limit.clamp(1, MAX_SEARCH_RESULTS),
        ..ClaimQuery::default()
    };
    let claims = search_claims(db, &query).await?;
    if claims.is_empty() {
        return Ok(Vec::new());
    }
    let state = current_state(db).await?;
    let title = |id: Uuid| {
        state.entity(id).map(|e| {
            e.content
                .as_ref()
                .map_or_else(|| e.meta.name.as_str().to_owned(), |c| c.title.clone())
        })
    };
    Ok(claims
        .into_iter()
        .map(|claim| Fact {
            subject: title(claim.meta.subject_id).unwrap_or_else(|| "—".into()),
            object: claim.target().and_then(|target| match target {
                crate::model::ClaimTarget::Entity(id) => title(id),
                crate::model::ClaimTarget::Value(value) => Some(value),
            }),
            claim,
        })
        .collect())
}

/// Применимый опыт по словам запроса (`KNOWLEDGE_V1.md` §8–9).
///
/// # Errors
/// Как у [`search_entities`].
pub async fn applicable_experience(
    db: &Database,
    text: &str,
    limit: i64,
) -> Result<Vec<Experience>, KnowledgeError> {
    let query = ExperienceQuery {
        text: Some(text.to_owned()),
        limit: limit.clamp(1, MAX_SEARCH_RESULTS),
        ..ExperienceQuery::default()
    };
    search_experiences(db, &query).await
}

/// Утверждения сущности из состояния.
#[must_use]
pub fn claims_of(state: &State, entity_id: Uuid) -> Vec<&Claim> {
    state.claims_of(entity_id).collect()
}

/// Связи сущности из состояния.
#[must_use]
pub fn relations_of(state: &State, entity_id: Uuid) -> Vec<&StoredRelation> {
    state.relations_of(entity_id).collect()
}
