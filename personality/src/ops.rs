//! Операции с личностью в базе (`PERSONALITY_V1.md` §3–6).
//!
//! Каждое изменение выполняется в одной транзакции: идентичность и история личности проверяются, изменение
//! проходит правила, записывается, и перед фиксацией вся история проверяется снова. В базу не попадает
//! состояние, которое потом не пройдёт проверку при запуске.

use aurora_identity::event::hex;
use aurora_identity::{IdentityError, IdentitySigningKey, KeyMismatch, Reason, VerifiedIdentity};
use aurora_storage::{Database, StorageError, Transaction};
use uuid::Uuid;

use crate::event::{self, Change, FORMAT, Initiator, Payload};
use crate::model::InitialProfile;
use crate::rules::{self, RuleViolation};
use crate::verify::{IntegrityError, VerifiedPersonality, verify};

/// Ошибка операции с личностью.
#[derive(Debug, thiserror::Error)]
pub enum PersonalityError {
    #[error("личность не создана: владелец создаёт её командой `aurora personality init`")]
    NotCreated,
    #[error("личность уже создана: повторное создание запрещено")]
    AlreadyExists,
    #[error("идентичность: {0}")]
    Identity(#[from] IdentityError),
    #[error("нарушена целостность личности: {0}")]
    Integrity(#[from] IntegrityError),
    #[error("изменение отклонено: {0}")]
    Rule(#[from] RuleViolation),
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error("внутренняя ошибка: {0}")]
    Internal(String),
}

impl From<KeyMismatch> for PersonalityError {
    fn from(error: KeyMismatch) -> Self {
        Self::Identity(IdentityError::Key(error))
    }
}

/// Проверенные идентичность и личность.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loaded {
    pub identity: VerifiedIdentity,
    /// `None` — личность не создана.
    pub personality: Option<VerifiedPersonality>,
}

/// Загружает и проверяет идентичность и личность.
///
/// # Errors
/// [`PersonalityError::Identity`] — идентичности нет или она не проходит проверку;
/// [`PersonalityError::Integrity`] — нарушение целостности личности; ошибки базы.
pub async fn load(db: &Database) -> Result<Loaded, PersonalityError> {
    let mut tx = db.begin_consistent().await?;
    let loaded = load_in(&mut tx).await?;
    tx.rollback().await?;
    Ok(loaded)
}

async fn load_in(tx: &mut Transaction) -> Result<Loaded, PersonalityError> {
    let record = tx
        .identity()
        .load()
        .await?
        .ok_or(IdentityError::NotCreated)?;
    let events = tx.identity().events(record.aurora_id).await?;
    let identity = aurora_identity::verify(&record, &events).map_err(IdentityError::from)?;
    let head = tx.personality().head(identity.aurora_id).await?;
    let events = tx.personality().events(identity.aurora_id).await?;
    let personality = verify(&identity, head.as_ref(), &events)?;
    Ok(Loaded {
        identity,
        personality,
    })
}

fn sealed(
    payload: &Payload,
    key: &IdentitySigningKey,
) -> Result<aurora_storage::identity::EventRecord, PersonalityError> {
    event::seal(payload, key).map_err(|e| PersonalityError::Internal(e.to_string()))
}

/// Создаёт личность из начального профиля. Подписывается текущим ключом Авроры `key`; инициатор — владелец.
///
/// # Errors
/// [`PersonalityError::AlreadyExists`]; [`PersonalityError::Rule`] — профиль нарушает правила (повторы,
/// пределы, тексты); [`PersonalityError::Identity`] — нет идентичности или `key` не её текущий ключ;
/// ошибки базы.
pub async fn create(
    db: &Database,
    key: &IdentitySigningKey,
    profile: InitialProfile,
    reason: Option<Reason>,
) -> Result<VerifiedPersonality, PersonalityError> {
    let mut tx = db.begin_consistent().await?;
    let loaded = load_in(&mut tx).await?;
    if loaded.personality.is_some() {
        return Err(PersonalityError::AlreadyExists);
    }
    let identity = loaded.identity;
    identity.check_key(key)?;
    let change = Change::ProfileCreated {
        elements: profile.elements,
    };
    let initiator = Initiator::OwnerConsole;
    let recorded_at_ms = tx.identity().now_ms().await?.max(
        identity
            .key_introduced_at_ms(identity.key_version())
            .unwrap_or(i64::MIN),
    );
    rules::apply(
        &mut crate::model::Profile::default(),
        true,
        initiator,
        reason.as_ref(),
        &change,
        recorded_at_ms,
    )?;
    let payload = Payload {
        format: FORMAT,
        aurora_id: identity.aurora_id,
        seq: 1,
        event_id: Uuid::now_v7(),
        prev_hash: None,
        recorded_at_ms,
        profile_version: 1,
        key_version: identity.key_version(),
        initiator,
        reason,
        change,
    };
    let genesis = sealed(&payload, key)?;
    match tx.personality().create(identity.aurora_id, &genesis).await {
        Ok(_) => {}
        Err(StorageError::Conflict(_)) => return Err(PersonalityError::AlreadyExists),
        Err(e) => return Err(e.into()),
    }
    let created = load_in(&mut tx)
        .await?
        .personality
        .ok_or_else(|| PersonalityError::Internal("созданная личность не прочитана".into()))?;
    tx.commit().await?;
    Ok(created)
}

/// Вносит изменение `change` от имени `initiator`. Подписывается текущим ключом Авроры `key`.
///
/// # Errors
/// [`PersonalityError::NotCreated`]; [`PersonalityError::Rule`] — изменение нарушает правила;
/// [`PersonalityError::Identity`] — `key` не текущий ключ; [`PersonalityError::Integrity`];
/// [`StorageError::Conflict`] — личность изменена одновременно; ошибки базы.
pub async fn change(
    db: &Database,
    key: &IdentitySigningKey,
    initiator: Initiator,
    change: Change,
    reason: Reason,
) -> Result<VerifiedPersonality, PersonalityError> {
    let mut tx = db.begin_consistent().await?;
    let loaded = load_in(&mut tx).await?;
    let identity = loaded.identity;
    let current = loaded.personality.ok_or(PersonalityError::NotCreated)?;
    identity.check_key(key)?;
    // Время не раньше предыдущего события и введения текущего ключа, даже если часы базы отступили назад
    // (проверка §5 это требует).
    let recorded_at_ms = tx
        .identity()
        .now_ms()
        .await?
        .max(current.last_event_at_ms)
        .max(
            identity
                .key_introduced_at_ms(identity.key_version())
                .unwrap_or(i64::MIN),
        );
    let reason = Some(reason);
    rules::apply(
        &mut current.profile.clone(),
        false,
        initiator,
        reason.as_ref(),
        &change,
        recorded_at_ms,
    )?;
    let seq = current.head.seq + 1;
    let payload = Payload {
        format: FORMAT,
        aurora_id: identity.aurora_id,
        seq,
        event_id: Uuid::now_v7(),
        prev_hash: Some(hex(&current.head.hash)),
        recorded_at_ms,
        profile_version: seq,
        key_version: identity.key_version(),
        initiator,
        reason,
        change,
    };
    let event = sealed(&payload, key)?;
    tx.personality()
        .append(identity.aurora_id, current.record_version, &event)
        .await?;
    let updated = load_in(&mut tx)
        .await?
        .personality
        .ok_or_else(|| PersonalityError::Internal("личность исчезла при изменении".into()))?;
    tx.commit().await?;
    Ok(updated)
}
