//! Операции с памятью в базе (`MEMORY_V1.md` §6–10).
//!
//! Запись выполняется в одной транзакции: идентичность проверяется, состояние памяти собирается из таблиц,
//! изменение проходит правила (`crate::rules`), затем записываются событие и его следствия. Вся история при
//! записи не перепроверяется (ADR-0020 п. 4): это делают запуск ядра, команда `verify` и проверка копии.

use aurora_identity::event::hex;
use aurora_identity::{IdentityError, IdentitySigningKey, KeyMismatch, Reason, VerifiedIdentity};
use aurora_storage::memory::{HeadRecord, SearchQuery};
use aurora_storage::{Database, StorageError, Transaction};
use uuid::Uuid;

use crate::convert::{link_from_row, memory_from_row, row_from_link, row_from_memory};
use crate::event::{self, Change, FORMAT, Initiator, Payload};
use crate::model::{
    Content, DEFAULT_IMPORTANCE, Kind, Link, LinkType, Memory, NewMemory, RecordMeta, Sensitivity,
    Source,
};
use crate::rules::{Conflict, EventContext, RuleViolation, State};
use crate::time::parse_utc;
use crate::verify::{IntegrityError, VerifiedMemory, verify};

/// Ошибка операции с памятью.
#[derive(Debug, thiserror::Error)]
pub enum MemoryError {
    #[error("идентичность: {0}")]
    Identity(#[from] IdentityError),
    #[error("нарушена целостность памяти: {0}")]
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

impl From<KeyMismatch> for MemoryError {
    fn from(error: KeyMismatch) -> Self {
        Self::Identity(IdentityError::Key(error))
    }
}

/// Проверенные идентичность и память.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loaded {
    pub identity: VerifiedIdentity,
    pub memory: VerifiedMemory,
}

/// Результат записи.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    /// Номер события.
    pub seq: i64,
    /// Записанное воспоминание (у `remember`).
    pub record_id: Option<Uuid>,
    /// Противоречия, которых касается изменение (§7).
    pub conflicts: Vec<Conflict>,
}

async fn identity_in(tx: &mut Transaction) -> Result<VerifiedIdentity, MemoryError> {
    let record = tx
        .identity()
        .load()
        .await?
        .ok_or(IdentityError::NotCreated)?;
    let events = tx.identity().events(record.aurora_id).await?;
    Ok(aurora_identity::verify(&record, &events).map_err(IdentityError::from)?)
}

/// Загружает и полностью проверяет идентичность и память (§4.2).
///
/// # Errors
/// [`MemoryError::Identity`] — идентичности нет или она не проходит проверку;
/// [`MemoryError::Integrity`]; ошибки базы.
pub async fn load(db: &Database) -> Result<Loaded, MemoryError> {
    let mut tx = db.begin_consistent().await?;
    let identity = identity_in(&mut tx).await?;
    let snapshot = tx.memory().snapshot(identity.aurora_id).await?;
    let memory = verify(&identity, &snapshot)?;
    tx.rollback().await?;
    Ok(Loaded { identity, memory })
}

/// Состояние памяти из таблиц, без проверки истории.
struct Current {
    state: State,
    head: Option<HeadRecord>,
    last_event_at_ms: Option<i64>,
}

fn row_error(record_id: Uuid) -> impl Fn(String) -> MemoryError {
    move |reason| MemoryError::Integrity(IntegrityError::Row { record_id, reason })
}

async fn state_in(tx: &mut Transaction, aurora_id: Uuid) -> Result<State, MemoryError> {
    let mut state = State::default();
    for row in tx.memory().records(aurora_id).await? {
        let memory = memory_from_row(&row).map_err(row_error(row.record_id))?;
        state
            .insert_loaded(memory)
            .map_err(|v| IntegrityError::Mismatch(v.to_string()))?;
    }
    for row in tx.memory().links(aurora_id).await? {
        let link = link_from_row(&row).map_err(|e| IntegrityError::Mismatch(e.clone()))?;
        state
            .insert_loaded_link(link)
            .map_err(|v| IntegrityError::Mismatch(v.to_string()))?;
    }
    Ok(state)
}

async fn current_in(tx: &mut Transaction, aurora_id: Uuid) -> Result<Current, MemoryError> {
    Ok(Current {
        state: state_in(tx, aurora_id).await?,
        head: tx.memory().head(aurora_id).await?,
        last_event_at_ms: tx.memory().last_event_at_ms(aurora_id).await?,
    })
}

/// Записывает одно изменение: правила, событие, следствия в таблицах.
async fn commit(
    db: &Database,
    key: &IdentitySigningKey,
    initiator: Initiator,
    reason: Option<Reason>,
    change: Change,
    content: Option<Content>,
) -> Result<(i64, State), MemoryError> {
    let mut tx = db.begin_consistent().await?;
    let identity = identity_in(&mut tx).await?;
    identity.check_key(key)?;
    let aurora_id = identity.aurora_id;
    let Current {
        mut state,
        head,
        last_event_at_ms,
    } = current_in(&mut tx, aurora_id).await?;
    // Время не раньше предыдущего события и введения текущего ключа (§4.2 требует).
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
        content.as_ref(),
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
    let sealed = event::seal(&payload, key).map_err(|e| MemoryError::Internal(e.to_string()))?;
    tx.memory()
        .append(aurora_id, head.as_ref().map(|h| h.version), &sealed)
        .await?;

    let status_of = |state: &State, id: Uuid| {
        state
            .get(id)
            .map(|m| m.status.as_str())
            .ok_or_else(|| MemoryError::Internal(format!("воспоминание {id} исчезло")))
    };
    match &payload.change {
        Change::Recorded { record } => {
            // Сначала замена: освобождает ключ дубликата заменяемого воспоминания.
            if let Some(target) = record.supersedes {
                let status = status_of(&state, target)?;
                tx.memory().set_status(aurora_id, target, status).await?;
            }
            let memory = state
                .get(record.record_id)
                .ok_or_else(|| MemoryError::Internal("записанное воспоминание исчезло".into()))?;
            let row = row_from_memory(memory).map_err(MemoryError::Internal)?;
            tx.memory().insert_record(aurora_id, &row).await?;
        }
        Change::Linked { link } => {
            let stored = state
                .links()
                .find(|l| l.link.link_id == link.link_id)
                .ok_or_else(|| MemoryError::Internal("записанная связь исчезла".into()))?;
            tx.memory()
                .insert_link(aurora_id, &row_from_link(stored))
                .await?;
        }
        Change::Archived { record_id }
        | Change::Forgotten { record_id }
        | Change::Restored { record_id } => {
            let status = status_of(&state, *record_id)?;
            tx.memory()
                .set_status(aurora_id, *record_id, status)
                .await?;
        }
        Change::Erased { record_id } => tx.memory().erase(aurora_id, *record_id).await?,
    }
    tx.commit().await?;
    Ok((seq, state))
}

fn conflicts_of(state: &State, ids: &[Uuid]) -> Vec<Conflict> {
    state
        .conflicts()
        .into_iter()
        .filter(|c| ids.iter().any(|id| c.involves(*id)))
        .collect()
}

/// Готовит содержание и сведения нового воспоминания.
///
/// # Errors
/// [`MemoryError::Input`] — неверное время или поля.
pub fn prepare(new: NewMemory, initiator: Initiator) -> Result<(RecordMeta, Content), MemoryError> {
    let time = |text: Option<String>| {
        text.map(|t| parse_utc(&t))
            .transpose()
            .map_err(MemoryError::Input)
    };
    let content = Content {
        nonce: Content::random_nonce().map_err(MemoryError::Internal)?,
        summary: new.summary,
        details: new.details,
        subject: new.subject,
        attribute: new.attribute,
        value: new.value,
        participants: new.participants,
        source_ref: new.source_ref,
    };
    content.validate().map_err(MemoryError::Input)?;
    let source = new.source.unwrap_or(match (new.kind, initiator) {
        (Kind::Summary, _) => Source::Consolidation,
        (_, Initiator::OwnerConsole) => Source::Owner,
        (_, Initiator::Aurora) => Source::Aurora,
    });
    let meta = RecordMeta {
        record_id: Uuid::now_v7(),
        kind: new.kind,
        source,
        basis: new.basis,
        confidence: new.confidence,
        importance: new.importance.unwrap_or(DEFAULT_IMPORTANCE),
        sensitivity: new.sensitivity.unwrap_or(Sensitivity::Normal),
        occurred_at_ms: time(new.occurred_at)?,
        ended_at_ms: time(new.ended_at)?,
        supersedes: new.supersedes,
        sources: new.sources,
        content_hash: hex(&content.hash()),
    };
    meta.validate().map_err(MemoryError::Input)?;
    Ok((meta, content))
}

/// Записывает воспоминание (§6.1–6.2). Подписывается текущим ключом Авроры `key`.
///
/// # Errors
/// [`MemoryError::Input`]; [`MemoryError::Rule`] — дубликат, неверная замена или источники;
/// [`MemoryError::Identity`] — нет идентичности или `key` не её текущий ключ;
/// [`StorageError::Conflict`] — память изменена одновременно; ошибки базы.
pub async fn remember(
    db: &Database,
    key: &IdentitySigningKey,
    initiator: Initiator,
    new: NewMemory,
    reason: Option<Reason>,
) -> Result<Written, MemoryError> {
    let (meta, content) = prepare(new, initiator)?;
    let record_id = meta.record_id;
    let (seq, state) = commit(
        db,
        key,
        initiator,
        reason,
        Change::Recorded { record: meta },
        Some(content),
    )
    .await?;
    Ok(Written {
        seq,
        record_id: Some(record_id),
        conflicts: conflicts_of(&state, &[record_id]),
    })
}

/// Связывает два воспоминания (§3).
///
/// # Errors
/// Как у [`remember`]; [`MemoryError::Rule`] — связь недопустима.
pub async fn link(
    db: &Database,
    key: &IdentitySigningKey,
    initiator: Initiator,
    from: Uuid,
    to: Uuid,
    link_type: LinkType,
    reason: Reason,
) -> Result<Written, MemoryError> {
    let change = Change::Linked {
        link: Link {
            link_id: Uuid::now_v7(),
            from,
            to,
            link_type,
        },
    };
    let (seq, state) = commit(db, key, initiator, Some(reason), change, None).await?;
    Ok(Written {
        seq,
        record_id: None,
        conflicts: conflicts_of(&state, &[from, to]),
    })
}

/// Изменение состояния воспоминания.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lifecycle {
    Archive,
    Forget,
    Restore,
    /// Только владелец (§6.4).
    Erase,
}

/// Меняет состояние воспоминания (§6.3–6.4).
///
/// # Errors
/// Как у [`remember`]; [`MemoryError::Rule`] — переход недопустим или стирание не владельцем.
pub async fn lifecycle(
    db: &Database,
    key: &IdentitySigningKey,
    initiator: Initiator,
    action: Lifecycle,
    record_id: Uuid,
    reason: Reason,
) -> Result<Written, MemoryError> {
    let change = match action {
        Lifecycle::Archive => Change::Archived { record_id },
        Lifecycle::Forget => Change::Forgotten { record_id },
        Lifecycle::Restore => Change::Restored { record_id },
        Lifecycle::Erase => Change::Erased { record_id },
    };
    let (seq, state) = commit(db, key, initiator, Some(reason), change, None).await?;
    Ok(Written {
        seq,
        record_id: None,
        conflicts: conflicts_of(&state, &[record_id]),
    })
}

/// Поиск (§9). Читает текущее состояние таблиц; целостность проверяется при запуске и командой `verify`.
///
/// # Errors
/// [`MemoryError::Identity`]; [`MemoryError::Integrity`] — строка не соответствует модели; ошибки базы.
pub async fn search(db: &Database, query: &SearchQuery) -> Result<Vec<Memory>, MemoryError> {
    let mut tx = db.begin_consistent().await?;
    let identity = identity_in(&mut tx).await?;
    let rows = tx.memory().search(identity.aurora_id, query).await?;
    tx.rollback().await?;
    rows.iter()
        .map(|row| memory_from_row(row).map_err(row_error(row.record_id)))
        .collect()
}

/// Текущее состояние памяти из таблиц (для противоречий и связей), без проверки истории.
///
/// # Errors
/// [`MemoryError::Identity`]; [`MemoryError::Integrity`] — таблицы не соответствуют модели; ошибки базы.
pub async fn current_state(db: &Database) -> Result<State, MemoryError> {
    let mut tx = db.begin_consistent().await?;
    let identity = identity_in(&mut tx).await?;
    let state = state_in(&mut tx, identity.aurora_id).await?;
    tx.rollback().await?;
    Ok(state)
}
