//! Операции с идентичностью в базе (`IDENTITY_V1.md` §3–6).
//!
//! Каждое изменение выполняется в одной транзакции и перед фиксацией проверяется полной проверкой
//! истории: в базу не попадает состояние, которое потом не пройдёт проверку при запуске.

use aurora_storage::identity::Head;
use aurora_storage::{Database, StorageError, Transaction};
use uuid::Uuid;

use crate::event::{self, Change, FORMAT, Initiator, KeyEntry, Payload, Reason};
use crate::key::IdentitySigningKey;
use crate::verify::{IntegrityError, KeyMismatch, VerifiedIdentity, verify};

/// Официальное имя (`IDENTITY.md` §6).
pub const OFFICIAL_NAME: &str = "Аврора";

/// Ошибка операции с идентичностью.
#[derive(Debug, thiserror::Error)]
pub enum IdentityError {
    #[error("идентичность не создана: владелец создаёт её командой `aurora identity init`")]
    NotCreated,
    #[error("идентичность уже существует ({0}): повторное создание запрещено")]
    AlreadyExists(Uuid),
    #[error("нарушена целостность идентичности: {0}")]
    Integrity(#[from] IntegrityError),
    #[error("{0}")]
    Key(#[from] KeyMismatch),
    #[error("новый ключ уже принадлежал идентичности (версия {0})")]
    KeyReused(i32),
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error("внутренняя ошибка: {0}")]
    Internal(String),
}

/// Загружает и проверяет идентичность. `Ok(None)` — идентичность не создана.
///
/// # Errors
/// [`IdentityError::Integrity`] — нарушение целостности; ошибки базы.
pub async fn load(db: &Database) -> Result<Option<VerifiedIdentity>, IdentityError> {
    let mut tx = db.begin_consistent().await?;
    let verified = load_in(&mut tx).await?;
    tx.rollback().await?;
    Ok(verified)
}

async fn load_in(tx: &mut Transaction) -> Result<Option<VerifiedIdentity>, IdentityError> {
    let Some(record) = tx.identity().load().await? else {
        return Ok(None);
    };
    let events = tx.identity().events(record.aurora_id).await?;
    Ok(Some(verify(&record, &events)?))
}

fn sealed(
    payload: &Payload,
    key: &IdentitySigningKey,
) -> Result<aurora_storage::identity::EventRecord, IdentityError> {
    event::seal(payload, key).map_err(|e| IdentityError::Internal(e.to_string()))
}

/// Создаёт идентичность: запись и первое событие, подписанное `key` (версия ключа 1).
///
/// # Errors
/// [`IdentityError::AlreadyExists`] — идентичность уже есть (в том числе созданная одновременно);
/// ошибки базы.
pub async fn create(
    db: &Database,
    key: &IdentitySigningKey,
    reason: Option<Reason>,
) -> Result<VerifiedIdentity, IdentityError> {
    let mut tx = db.begin_consistent().await?;
    if let Some(existing) = tx.identity().load().await? {
        return Err(IdentityError::AlreadyExists(existing.aurora_id));
    }
    let aurora_id = Uuid::now_v7();
    let payload = Payload {
        format: FORMAT,
        aurora_id,
        seq: 1,
        event_id: Uuid::now_v7(),
        prev_hash: None,
        recorded_at_ms: tx.identity().now_ms().await?,
        identity_version: 1,
        key_version: 1,
        initiator: Initiator::OwnerConsole,
        reason,
        change: Change::Created {
            official_name: OFFICIAL_NAME.to_owned(),
            key: KeyEntry {
                version: 1,
                public_key: key.public_key().to_base64(),
            },
        },
    };
    let genesis = sealed(&payload, key)?;
    let head = Head {
        identity_version: 1,
        key_version: 1,
    };
    match tx
        .identity()
        .create(aurora_id, OFFICIAL_NAME, &genesis, &head)
        .await
    {
        Ok(_) => {}
        Err(StorageError::Conflict(_)) => {
            let existing = tx
                .identity()
                .load()
                .await?
                .map_or(aurora_id, |r| r.aurora_id);
            return Err(IdentityError::AlreadyExists(existing));
        }
        Err(e) => return Err(e.into()),
    }
    let verified = load_in(&mut tx)
        .await?
        .ok_or_else(|| IdentityError::Internal("созданная идентичность не прочитана".into()))?;
    verified.check_key(key)?;
    tx.commit().await?;
    Ok(verified)
}

/// Меняет ключ: событие `key.rotated` с `new_key` подписывается текущим ключом `current`.
///
/// # Errors
/// [`IdentityError::NotCreated`], [`IdentityError::Key`] — `current` не текущий ключ,
/// [`IdentityError::KeyReused`] — новый ключ уже использовался, [`IdentityError::Integrity`],
/// [`StorageError::Conflict`] — идентичность изменена одновременно; ошибки базы.
pub async fn rotate_key(
    db: &Database,
    current: &IdentitySigningKey,
    new_key: &IdentitySigningKey,
    reason: Option<Reason>,
) -> Result<VerifiedIdentity, IdentityError> {
    let mut tx = db.begin_consistent().await?;
    let identity = load_in(&mut tx).await?.ok_or(IdentityError::NotCreated)?;
    identity.check_key(current)?;
    let new_public = new_key.public_key();
    if let Some(version) = identity.key_version_of(&new_public) {
        return Err(IdentityError::KeyReused(version));
    }
    let seq = identity.head.seq + 1;
    let signer_version = identity.key_version();
    let new_version = signer_version + 1;
    let payload = Payload {
        format: FORMAT,
        aurora_id: identity.aurora_id,
        seq,
        event_id: Uuid::now_v7(),
        prev_hash: Some(event::hex(&identity.head.hash)),
        recorded_at_ms: tx.identity().now_ms().await?,
        identity_version: seq,
        key_version: signer_version,
        initiator: Initiator::OwnerConsole,
        reason,
        change: Change::KeyRotated {
            key: KeyEntry {
                version: new_version,
                public_key: new_public.to_base64(),
            },
        },
    };
    let event = sealed(&payload, current)?;
    let head = Head {
        identity_version: seq,
        key_version: new_version,
    };
    tx.identity()
        .append(identity.aurora_id, identity.record_version, &event, &head)
        .await?;
    let verified = load_in(&mut tx)
        .await?
        .ok_or_else(|| IdentityError::Internal("идентичность исчезла при смене ключа".into()))?;
    verified.check_key(new_key)?;
    tx.commit().await?;
    Ok(verified)
}
