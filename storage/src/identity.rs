//! Область `identity`: запись идентичности и её история (`IDENTITY_V1.md` §10).
//!
//! Слой хранит байты и не проверяет подписи: проверку выполняет `aurora-identity`. Здесь — только
//! ограничения формы (длины, номера), продублированные ограничениями базы.

use sqlx::PgConnection;
use uuid::Uuid;

use crate::error::StorageError;

/// Длина хеша события, байт (SHA-256).
pub const HASH_LEN: usize = 32;
/// Длина подписи события, байт (Ed25519).
pub const SIGNATURE_LEN: usize = 64;
/// Наибольший размер полезной нагрузки события, байт.
pub const MAX_PAYLOAD_LEN: usize = 16 * 1024;
/// Наибольшая длина официального имени, символов.
pub const MAX_NAME_CHARS: usize = 64;

/// Запись идентичности. Время — миллисекунды Unix по часам базы.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityRecord {
    pub aurora_id: Uuid,
    pub official_name: String,
    pub created_at_ms: i64,
    pub identity_version: i64,
    pub key_version: i32,
    pub head_seq: i64,
    pub head_hash: Vec<u8>,
    /// Версия записи; растёт на 1 с каждым изменением.
    pub version: i64,
}

/// Событие истории в том виде, в каком оно хранится.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventRecord {
    pub seq: i64,
    pub event_id: Uuid,
    pub event_type: String,
    pub recorded_at_ms: i64,
    pub payload: Vec<u8>,
    pub hash: Vec<u8>,
    pub signature: Vec<u8>,
}

/// Новое состояние записи идентичности после события.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Head {
    pub identity_version: i64,
    pub key_version: i32,
}

type IdentityRow = (Uuid, String, i64, i64, i32, i64, Vec<u8>, i64);
type EventRow = (i64, Uuid, String, i64, Vec<u8>, Vec<u8>, Vec<u8>);

const IDENTITY_SELECT: &str = "SELECT aurora_id, official_name, \
     (extract(epoch FROM created_at) * 1000)::bigint, \
     identity_version, key_version, head_seq, head_hash, version \
     FROM identity.aurora";

const EVENTS_SELECT: &str = "SELECT seq, event_id, event_type, \
     (extract(epoch FROM recorded_at) * 1000)::bigint, payload, hash, signature \
     FROM identity.events WHERE aurora_id = $1 ORDER BY seq";

fn identity_from_row(row: IdentityRow) -> IdentityRecord {
    let (
        aurora_id,
        official_name,
        created_at_ms,
        identity_version,
        key_version,
        head_seq,
        head_hash,
        version,
    ) = row;
    IdentityRecord {
        aurora_id,
        official_name,
        created_at_ms,
        identity_version,
        key_version,
        head_seq,
        head_hash,
        version,
    }
}

fn event_from_row(row: EventRow) -> EventRecord {
    let (seq, event_id, event_type, recorded_at_ms, payload, hash, signature) = row;
    EventRecord {
        seq,
        event_id,
        event_type,
        recorded_at_ms,
        payload,
        hash,
        signature,
    }
}

fn validate_event(event: &EventRecord) -> Result<(), StorageError> {
    validate_event_shape(event, MAX_PAYLOAD_LEN, "событие идентичности")
}

/// Проверка формы подписанного события: номер, размер нагрузки, длины хеша и подписи, вид типа.
/// Общая для областей с подписанной историей (`identity`, `personality`, `memory`).
pub(crate) fn validate_event_shape(
    event: &EventRecord,
    max_payload_len: usize,
    label: &str,
) -> Result<(), StorageError> {
    let invalid = |m: &str| Err(StorageError::Validation(format!("{label}: {m}")));
    if event.seq < 1 {
        return invalid("номер меньше 1");
    }
    if event.payload.is_empty() || event.payload.len() > max_payload_len {
        return invalid("размер нагрузки вне допустимого");
    }
    if event.hash.len() != HASH_LEN {
        return invalid("неверная длина хеша");
    }
    if event.signature.len() != SIGNATURE_LEN {
        return invalid("неверная длина подписи");
    }
    let valid_type = event.event_type.split('.').count() >= 2
        && event.event_type.split('.').enumerate().all(|(i, part)| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || (i > 0 && b == b'_'))
        });
    if !valid_type {
        return invalid("недопустимый тип");
    }
    Ok(())
}

/// Читает идентичность и всю её историю. `None` — идентичности нет или в базе ещё нет схемы `identity`
/// (база до PHASE-05). Для `aurora-backup`, который работает с соединением напрямую.
///
/// # Errors
/// Ошибки базы.
pub async fn read_all(
    conn: &mut PgConnection,
) -> Result<Option<(IdentityRecord, Vec<EventRecord>)>, StorageError> {
    let exists: bool = sqlx::query_scalar("SELECT to_regclass('identity.aurora') IS NOT NULL")
        .fetch_one(&mut *conn)
        .await?;
    if !exists {
        return Ok(None);
    }
    let mut repo = Identities { conn };
    let Some(identity) = repo.load().await? else {
        return Ok(None);
    };
    let events = repo.events(identity.aurora_id).await?;
    Ok(Some((identity, events)))
}

/// Репозиторий идентичности в рамках транзакции.
#[derive(Debug)]
pub struct Identities<'t> {
    conn: &'t mut PgConnection,
}

impl<'t> Identities<'t> {
    pub(crate) fn new(conn: &'t mut PgConnection) -> Self {
        Self { conn }
    }

    /// Текущее время по часам базы, мс Unix (источник времени — база, `STORAGE_V1.md` §3.2).
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn now_ms(&mut self) -> Result<i64, StorageError> {
        Ok(
            sqlx::query_scalar("SELECT (extract(epoch FROM clock_timestamp()) * 1000)::bigint")
                .fetch_one(&mut *self.conn)
                .await?,
        )
    }

    /// Читает запись идентичности.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn load(&mut self) -> Result<Option<IdentityRecord>, StorageError> {
        let row: Option<IdentityRow> = sqlx::query_as(IDENTITY_SELECT)
            .fetch_optional(&mut *self.conn)
            .await?;
        Ok(row.map(identity_from_row))
    }

    /// Читает историю по порядку номеров.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn events(&mut self, aurora_id: Uuid) -> Result<Vec<EventRecord>, StorageError> {
        let rows: Vec<EventRow> = sqlx::query_as(EVENTS_SELECT)
            .bind(aurora_id)
            .fetch_all(&mut *self.conn)
            .await?;
        Ok(rows.into_iter().map(event_from_row).collect())
    }

    /// Создаёт идентичность и первое событие истории.
    ///
    /// # Errors
    /// [`StorageError::Conflict`] — идентичность уже существует; [`StorageError::Validation`] —
    /// недопустимые данные; ошибки базы.
    pub async fn create(
        &mut self,
        aurora_id: Uuid,
        official_name: &str,
        genesis: &EventRecord,
        head: &Head,
    ) -> Result<IdentityRecord, StorageError> {
        validate_event(genesis)?;
        if genesis.seq != 1 {
            return Err(StorageError::Validation(
                "первое событие идентичности должно иметь номер 1".into(),
            ));
        }
        if !(1..=MAX_NAME_CHARS).contains(&official_name.chars().count()) {
            return Err(StorageError::Validation(format!(
                "официальное имя: 1–{MAX_NAME_CHARS} символов"
            )));
        }
        let created: Option<(Uuid,)> = sqlx::query_as(
            "INSERT INTO identity.aurora \
             (aurora_id, official_name, created_at, identity_version, key_version, head_seq, head_hash) \
             VALUES ($1, $2, 'epoch'::timestamptz + $3 * interval '1 millisecond', $4, $5, 1, $6) \
             ON CONFLICT (singleton) DO NOTHING RETURNING aurora_id",
        )
        .bind(aurora_id)
        .bind(official_name)
        .bind(genesis.recorded_at_ms)
        .bind(head.identity_version)
        .bind(head.key_version)
        .bind(&genesis.hash)
        .fetch_optional(&mut *self.conn)
        .await?;
        if created.is_none() {
            return Err(StorageError::Conflict("идентичность уже существует".into()));
        }
        self.insert_event(aurora_id, genesis).await?;
        self.load()
            .await?
            .ok_or_else(|| StorageError::Query("созданная идентичность не прочитана".into()))
    }

    /// Добавляет событие и переносит на него вершину истории.
    /// `expected_version` — версия записи идентичности, которую видел вызывающий.
    ///
    /// # Errors
    /// [`StorageError::Conflict`] — идентичность изменена другим участником; [`StorageError::NotFound`] —
    /// идентичности нет; [`StorageError::Validation`]; ошибки базы.
    pub async fn append(
        &mut self,
        aurora_id: Uuid,
        expected_version: i64,
        event: &EventRecord,
        head: &Head,
    ) -> Result<IdentityRecord, StorageError> {
        validate_event(event)?;
        // Сначала вершина: условие по версии и номеру исключает потерю одновременного изменения.
        let row: Option<IdentityRow> = sqlx::query_as(
            "UPDATE identity.aurora SET identity_version = $3, key_version = $4, head_seq = $5, \
             head_hash = $6, version = version + 1 \
             WHERE aurora_id = $1 AND version = $2 AND head_seq = $5 - 1 \
             RETURNING aurora_id, official_name, (extract(epoch FROM created_at) * 1000)::bigint, \
             identity_version, key_version, head_seq, head_hash, version",
        )
        .bind(aurora_id)
        .bind(expected_version)
        .bind(head.identity_version)
        .bind(head.key_version)
        .bind(event.seq)
        .bind(&event.hash)
        .fetch_optional(&mut *self.conn)
        .await?;
        let Some(row) = row else {
            return match self.load().await? {
                Some(current) if current.aurora_id == aurora_id => Err(StorageError::Conflict(
                    format!("идентичность: версия записи {}", current.version),
                )),
                _ => Err(StorageError::NotFound(format!("идентичность {aurora_id}"))),
            };
        };
        self.insert_event(aurora_id, event).await?;
        Ok(identity_from_row(row))
    }

    async fn insert_event(
        &mut self,
        aurora_id: Uuid,
        event: &EventRecord,
    ) -> Result<(), StorageError> {
        sqlx::query(
            "INSERT INTO identity.events \
             (aurora_id, seq, event_id, event_type, recorded_at, payload, hash, signature) \
             VALUES ($1, $2, $3, $4, 'epoch'::timestamptz + $5 * interval '1 millisecond', $6, $7, $8)",
        )
        .bind(aurora_id)
        .bind(event.seq)
        .bind(event.event_id)
        .bind(&event.event_type)
        .bind(event.recorded_at_ms)
        .bind(&event.payload)
        .bind(&event.hash)
        .bind(&event.signature)
        .execute(&mut *self.conn)
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event() -> EventRecord {
        EventRecord {
            seq: 1,
            event_id: Uuid::now_v7(),
            event_type: "identity.created".into(),
            recorded_at_ms: 0,
            payload: b"{}".to_vec(),
            hash: vec![0; HASH_LEN],
            signature: vec![0; SIGNATURE_LEN],
        }
    }

    #[test]
    fn event_shape_is_validated() {
        assert!(validate_event(&event()).is_ok());
        let cases: [fn(&mut EventRecord); 8] = [
            |e| e.seq = 0,
            |e| e.payload.clear(),
            |e| e.payload = vec![b' '; MAX_PAYLOAD_LEN + 1],
            |e| {
                e.hash.pop();
            },
            |e| e.signature.push(0),
            |e| e.event_type = "identity".into(),
            |e| e.event_type = "Identity.created".into(),
            |e| e.event_type = "identity..created".into(),
        ];
        for (i, change) in cases.iter().enumerate() {
            let mut e = event();
            change(&mut e);
            assert!(validate_event(&e).is_err(), "случай {i}");
        }
        let mut e = event();
        e.event_type = "key.rotated".into();
        assert!(validate_event(&e).is_ok());
    }
}
