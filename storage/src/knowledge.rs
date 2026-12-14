//! Область `knowledge`: история знаний и опыта, её вершина, сущности, утверждения, связи, опыт и поиск
//! (`KNOWLEDGE_V1.md` §10, §13).
//!
//! Слой хранит данные и не проверяет подписи, хеши содержания и правила: это делает `aurora-knowledge`.
//! Здесь — ограничения формы, продублированные ограничениями базы.

use sqlx::PgConnection;
use uuid::Uuid;

use crate::error::StorageError;
use crate::identity::{EventRecord, validate_event_shape};
pub use crate::personality::HeadRecord;

/// Наибольший размер полезной нагрузки события знаний, байт.
pub const MAX_PAYLOAD_LEN: usize = 16 * 1024;
/// Наибольшее число результатов поиска.
pub const MAX_SEARCH_RESULTS: i64 = 100;

/// Содержание сущности (`KNOWLEDGE_V1.md` §2). У стёртой сущности его нет.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityContentRow {
    pub nonce: Vec<u8>,
    pub title: String,
    pub description: String,
    pub domain: String,
    pub aliases: Vec<String>,
    pub source_ref: Option<String>,
}

/// Строка сущности.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityRow {
    pub entity_id: Uuid,
    pub created_seq: i64,
    pub created_at_ms: i64,
    pub status: String,
    pub kind: String,
    pub name: String,
    pub source: String,
    pub basis: String,
    pub confidence: Option<i16>,
    pub sensitivity: String,
    pub content_hash: Vec<u8>,
    pub content: Option<EntityContentRow>,
}

/// Содержание утверждения (`KNOWLEDGE_V1.md` §3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimContentRow {
    pub nonce: Vec<u8>,
    pub object_id: Option<Uuid>,
    pub value: Option<String>,
    pub statement: Option<String>,
    pub source_ref: Option<String>,
}

/// Строка утверждения.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimRow {
    pub claim_id: Uuid,
    pub created_seq: i64,
    pub created_at_ms: i64,
    pub status: String,
    pub subject_id: Uuid,
    pub predicate: String,
    pub source: String,
    pub basis: String,
    pub confidence: Option<i16>,
    pub sensitivity: String,
    pub valid_from_ms: Option<i64>,
    pub valid_until_ms: Option<i64>,
    pub supersedes: Option<Uuid>,
    pub evidence: Vec<Uuid>,
    pub content_hash: Vec<u8>,
    pub content: Option<ClaimContentRow>,
    pub dedup_hash: Option<Vec<u8>>,
}

/// Строка связи сущностей.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelationRow {
    pub relation_id: Uuid,
    pub created_seq: i64,
    pub created_at_ms: i64,
    pub from_id: Uuid,
    pub to_id: Uuid,
    pub relation_type: String,
    pub source: String,
    pub basis: String,
    pub confidence: Option<i16>,
    pub evidence: Vec<Uuid>,
}

/// Содержание записи опыта (`KNOWLEDGE_V1.md` §8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExperienceContentRow {
    pub nonce: Vec<u8>,
    pub situation: String,
    pub action: String,
    pub lesson: String,
    pub applies_to: Vec<String>,
    pub domain: Option<String>,
}

/// Строка опыта.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExperienceRow {
    pub experience_id: Uuid,
    pub created_seq: i64,
    pub created_at_ms: i64,
    pub status: String,
    pub outcome: String,
    pub source: String,
    pub basis: String,
    pub confidence: Option<i16>,
    pub sensitivity: String,
    pub memory_refs: Vec<Uuid>,
    pub content_hash: Vec<u8>,
    pub content: Option<ExperienceContentRow>,
}

/// Условия поиска сущностей. Пустые условия не ограничивают.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EntityQuery {
    /// Текст запроса (синтаксис `websearch_to_tsquery`).
    pub text: Option<String>,
    pub kind: Option<String>,
    pub domain: Option<String>,
    /// Кроме действующих — архивные (стёртые — никогда).
    pub include_inactive: bool,
    /// 1..=[`MAX_SEARCH_RESULTS`].
    pub limit: i64,
}

/// Условия поиска утверждений.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClaimQuery {
    pub text: Option<String>,
    pub subject_id: Option<Uuid>,
    pub predicate: Option<String>,
    pub include_inactive: bool,
    pub limit: i64,
}

/// Условия поиска опыта.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExperienceQuery {
    pub text: Option<String>,
    pub outcome: Option<String>,
    /// Ключ применимости (`applies_to`).
    pub applies_to: Option<String>,
    pub include_inactive: bool,
    pub limit: i64,
}

#[derive(sqlx::FromRow)]
struct EntityDbRow {
    entity_id: Uuid,
    created_seq: i64,
    created_at_ms: i64,
    status: String,
    kind: String,
    name: String,
    source: String,
    basis: String,
    confidence: Option<i16>,
    sensitivity: String,
    content_hash: Vec<u8>,
    nonce: Option<Vec<u8>>,
    title: Option<String>,
    description: Option<String>,
    domain: Option<String>,
    aliases: Option<Vec<String>>,
    source_ref: Option<String>,
}

impl From<EntityDbRow> for EntityRow {
    fn from(row: EntityDbRow) -> Self {
        let content = match (
            row.nonce,
            row.title,
            row.description,
            row.domain,
            row.aliases,
        ) {
            (Some(nonce), Some(title), Some(description), Some(domain), Some(aliases)) => {
                Some(EntityContentRow {
                    nonce,
                    title,
                    description,
                    domain,
                    aliases,
                    source_ref: row.source_ref,
                })
            }
            // Ограничение базы `entities_content_check` не допускает частичного содержания.
            _ => None,
        };
        Self {
            entity_id: row.entity_id,
            created_seq: row.created_seq,
            created_at_ms: row.created_at_ms,
            status: row.status,
            kind: row.kind,
            name: row.name,
            source: row.source,
            basis: row.basis,
            confidence: row.confidence,
            sensitivity: row.sensitivity,
            content_hash: row.content_hash,
            content,
        }
    }
}

#[derive(sqlx::FromRow)]
struct ClaimDbRow {
    claim_id: Uuid,
    created_seq: i64,
    created_at_ms: i64,
    status: String,
    subject_id: Uuid,
    predicate: String,
    source: String,
    basis: String,
    confidence: Option<i16>,
    sensitivity: String,
    valid_from_ms: Option<i64>,
    valid_until_ms: Option<i64>,
    supersedes: Option<Uuid>,
    evidence: Vec<Uuid>,
    content_hash: Vec<u8>,
    nonce: Option<Vec<u8>>,
    object_id: Option<Uuid>,
    value: Option<String>,
    statement: Option<String>,
    source_ref: Option<String>,
    dedup_hash: Option<Vec<u8>>,
}

impl From<ClaimDbRow> for ClaimRow {
    fn from(row: ClaimDbRow) -> Self {
        let content = match row.nonce {
            Some(nonce) if row.object_id.is_some() || row.value.is_some() => {
                Some(ClaimContentRow {
                    nonce,
                    object_id: row.object_id,
                    value: row.value,
                    statement: row.statement,
                    source_ref: row.source_ref,
                })
            }
            // Ограничение базы `claims_content_check` не допускает частичного содержания.
            _ => None,
        };
        Self {
            claim_id: row.claim_id,
            created_seq: row.created_seq,
            created_at_ms: row.created_at_ms,
            status: row.status,
            subject_id: row.subject_id,
            predicate: row.predicate,
            source: row.source,
            basis: row.basis,
            confidence: row.confidence,
            sensitivity: row.sensitivity,
            valid_from_ms: row.valid_from_ms,
            valid_until_ms: row.valid_until_ms,
            supersedes: row.supersedes,
            evidence: row.evidence,
            content_hash: row.content_hash,
            content,
            dedup_hash: row.dedup_hash,
        }
    }
}

#[derive(sqlx::FromRow)]
struct ExperienceDbRow {
    experience_id: Uuid,
    created_seq: i64,
    created_at_ms: i64,
    status: String,
    outcome: String,
    source: String,
    basis: String,
    confidence: Option<i16>,
    sensitivity: String,
    memory_refs: Vec<Uuid>,
    content_hash: Vec<u8>,
    nonce: Option<Vec<u8>>,
    situation: Option<String>,
    action: Option<String>,
    lesson: Option<String>,
    applies_to: Option<Vec<String>>,
    domain: Option<String>,
}

impl From<ExperienceDbRow> for ExperienceRow {
    fn from(row: ExperienceDbRow) -> Self {
        let content = match (
            row.nonce,
            row.situation,
            row.action,
            row.lesson,
            row.applies_to,
        ) {
            (Some(nonce), Some(situation), Some(action), Some(lesson), Some(applies_to)) => {
                Some(ExperienceContentRow {
                    nonce,
                    situation,
                    action,
                    lesson,
                    applies_to,
                    domain: row.domain,
                })
            }
            _ => None,
        };
        Self {
            experience_id: row.experience_id,
            created_seq: row.created_seq,
            created_at_ms: row.created_at_ms,
            status: row.status,
            outcome: row.outcome,
            source: row.source,
            basis: row.basis,
            confidence: row.confidence,
            sensitivity: row.sensitivity,
            memory_refs: row.memory_refs,
            content_hash: row.content_hash,
            content,
        }
    }
}

/// Столбцы сущности; время — в мс Unix.
macro_rules! entity_columns {
    () => {
        "entity_id, created_seq, (extract(epoch FROM created_at) * 1000)::bigint AS created_at_ms, status, \
         kind, name, source, basis, confidence, sensitivity, content_hash, nonce, title, description, \
         domain, aliases, source_ref"
    };
}

/// Столбцы утверждения; время — в мс Unix.
macro_rules! claim_columns {
    () => {
        "claim_id, created_seq, (extract(epoch FROM created_at) * 1000)::bigint AS created_at_ms, status, \
         subject_id, predicate, source, basis, confidence, sensitivity, \
         (extract(epoch FROM valid_from) * 1000)::bigint AS valid_from_ms, \
         (extract(epoch FROM valid_until) * 1000)::bigint AS valid_until_ms, supersedes, evidence, \
         content_hash, nonce, object_id, value, statement, source_ref, dedup_hash"
    };
}

/// Столбцы записи опыта; время — в мс Unix.
macro_rules! experience_columns {
    () => {
        "experience_id, created_seq, (extract(epoch FROM created_at) * 1000)::bigint AS created_at_ms, \
         status, outcome, source, basis, confidence, sensitivity, memory_refs, content_hash, nonce, \
         situation, action, lesson, applies_to, domain"
    };
}

const ENTITIES_SELECT: &str = concat!(
    "SELECT ",
    entity_columns!(),
    " FROM knowledge.entities WHERE aurora_id = $1 ORDER BY created_seq, entity_id"
);

const ENTITY_SELECT: &str = concat!(
    "SELECT ",
    entity_columns!(),
    " FROM knowledge.entities WHERE aurora_id = $1 AND entity_id = $2"
);

const ENTITY_BY_NAME_SELECT: &str = concat!(
    "SELECT ",
    entity_columns!(),
    " FROM knowledge.entities WHERE aurora_id = $1 AND name = $2 AND status <> 'erased' \
     ORDER BY (status = 'active') DESC, created_seq DESC LIMIT 1"
);

const ENTITY_SEARCH_SELECT: &str = concat!(
    "SELECT ",
    entity_columns!(),
    " FROM knowledge.entities \
     WHERE aurora_id = $1 \
       AND ($2::text IS NULL OR search @@ websearch_to_tsquery('russian'::regconfig, $2)) \
       AND ($3::text IS NULL OR kind = $3) \
       AND ($4::text IS NULL OR domain = $4) \
       AND (status = 'active' OR ($5 AND status <> 'erased')) \
     ORDER BY \
       CASE WHEN $2::text IS NULL THEN 0 \
            ELSE ts_rank_cd(search, websearch_to_tsquery('russian'::regconfig, $2)) \
       END DESC, \
       created_at DESC, entity_id \
     LIMIT $6"
);

const CLAIMS_SELECT: &str = concat!(
    "SELECT ",
    claim_columns!(),
    " FROM knowledge.claims WHERE aurora_id = $1 ORDER BY created_seq, claim_id"
);

const CLAIM_SELECT: &str = concat!(
    "SELECT ",
    claim_columns!(),
    " FROM knowledge.claims WHERE aurora_id = $1 AND claim_id = $2"
);

const CLAIM_SEARCH_SELECT: &str = concat!(
    "SELECT ",
    claim_columns!(),
    " FROM knowledge.claims \
     WHERE aurora_id = $1 \
       AND ($2::text IS NULL OR search @@ websearch_to_tsquery('russian'::regconfig, $2)) \
       AND ($3::uuid IS NULL OR subject_id = $3) \
       AND ($4::text IS NULL OR predicate = $4) \
       AND (status = 'active' OR ($5 AND status <> 'erased')) \
     ORDER BY \
       CASE WHEN $2::text IS NULL THEN 0 \
            ELSE ts_rank_cd(search, websearch_to_tsquery('russian'::regconfig, $2)) \
       END DESC, \
       created_at DESC, claim_id \
     LIMIT $6"
);

const EXPERIENCES_SELECT: &str = concat!(
    "SELECT ",
    experience_columns!(),
    " FROM knowledge.experiences WHERE aurora_id = $1 ORDER BY created_seq, experience_id"
);

const EXPERIENCE_SELECT: &str = concat!(
    "SELECT ",
    experience_columns!(),
    " FROM knowledge.experiences WHERE aurora_id = $1 AND experience_id = $2"
);

const EXPERIENCE_SEARCH_SELECT: &str = concat!(
    "SELECT ",
    experience_columns!(),
    " FROM knowledge.experiences \
     WHERE aurora_id = $1 \
       AND ($2::text IS NULL OR search @@ websearch_to_tsquery('russian'::regconfig, $2)) \
       AND ($3::text IS NULL OR outcome = $3) \
       AND ($4::text IS NULL OR applies_to @> ARRAY[$4]::text[]) \
       AND (status = 'active' OR ($5 AND status <> 'erased')) \
     ORDER BY \
       CASE WHEN $2::text IS NULL THEN 0 \
            ELSE ts_rank_cd(search, websearch_to_tsquery('russian'::regconfig, $2)) \
       END DESC, \
       created_at DESC, experience_id \
     LIMIT $6"
);

const EVENTS_SELECT: &str = "SELECT seq, event_id, event_type, \
     (extract(epoch FROM recorded_at) * 1000)::bigint, payload, hash, signature \
     FROM knowledge.events WHERE aurora_id = $1 ORDER BY seq";

type HeadRow = (Uuid, i64, Vec<u8>, i64);
type EventRow = (i64, Uuid, String, i64, Vec<u8>, Vec<u8>, Vec<u8>);
type RelationsTuple = (
    Uuid,
    i64,
    i64,
    Uuid,
    Uuid,
    String,
    String,
    String,
    Option<i16>,
    Vec<Uuid>,
);

fn head_from_row((aurora_id, head_seq, head_hash, version): HeadRow) -> HeadRecord {
    HeadRecord {
        aurora_id,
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

fn relation_from_row(row: RelationsTuple) -> RelationRow {
    let (
        relation_id,
        created_seq,
        created_at_ms,
        from_id,
        to_id,
        relation_type,
        source,
        basis,
        confidence,
        evidence,
    ) = row;
    RelationRow {
        relation_id,
        created_seq,
        created_at_ms,
        from_id,
        to_id,
        relation_type,
        source,
        basis,
        confidence,
        evidence,
    }
}

fn validate_event(event: &EventRecord) -> Result<(), StorageError> {
    validate_event_shape(event, MAX_PAYLOAD_LEN, "событие знаний")
}

fn check_limit(limit: i64) -> Result<(), StorageError> {
    if (1..=MAX_SEARCH_RESULTS).contains(&limit) {
        Ok(())
    } else {
        Err(StorageError::Validation(format!(
            "число результатов поиска: от 1 до {MAX_SEARCH_RESULTS}"
        )))
    }
}

fn query_text(text: Option<&str>) -> Option<&str> {
    text.map(str::trim).filter(|t| !t.is_empty())
}

/// Знания и опыт в базе, прочитанные целиком (для `aurora-knowledge` и `aurora-backup`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub head: Option<HeadRecord>,
    pub events: Vec<EventRecord>,
    pub entities: Vec<EntityRow>,
    pub claims: Vec<ClaimRow>,
    pub relations: Vec<RelationRow>,
    pub experiences: Vec<ExperienceRow>,
}

impl Snapshot {
    /// Нет ни вершины, ни событий, ни записей.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.head.is_none()
            && self.events.is_empty()
            && self.entities.is_empty()
            && self.claims.is_empty()
            && self.relations.is_empty()
            && self.experiences.is_empty()
    }
}

/// Сведения о знаниях в базе, прочитанные напрямую (для `aurora-backup`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stored {
    /// В базе нет схемы `knowledge` (база до PHASE-11).
    NoSchema,
    /// Схема есть.
    Present(Snapshot),
}

/// Читает все знания идентичности `aurora_id`, если схема `knowledge` есть.
///
/// # Errors
/// Ошибки базы.
pub async fn read_all(conn: &mut PgConnection, aurora_id: Uuid) -> Result<Stored, StorageError> {
    let exists: bool = sqlx::query_scalar("SELECT to_regclass('knowledge.head') IS NOT NULL")
        .fetch_one(&mut *conn)
        .await?;
    if !exists {
        return Ok(Stored::NoSchema);
    }
    Ok(Stored::Present(
        Knowledge { conn }.snapshot(aurora_id).await?,
    ))
}

/// Репозиторий знаний и опыта в рамках транзакции.
#[derive(Debug)]
pub struct Knowledge<'t> {
    conn: &'t mut PgConnection,
}

impl<'t> Knowledge<'t> {
    pub(crate) fn new(conn: &'t mut PgConnection) -> Self {
        Self { conn }
    }

    /// Всё состояние идентичности: вершина, история, сущности, утверждения, связи, опыт.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn snapshot(&mut self, aurora_id: Uuid) -> Result<Snapshot, StorageError> {
        Ok(Snapshot {
            head: self.head(aurora_id).await?,
            events: self.events(aurora_id).await?,
            entities: self.entities(aurora_id).await?,
            claims: self.claims(aurora_id).await?,
            relations: self.relations(aurora_id).await?,
            experiences: self.experiences(aurora_id).await?,
        })
    }

    /// Вершина истории знаний.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn head(&mut self, aurora_id: Uuid) -> Result<Option<HeadRecord>, StorageError> {
        let row: Option<HeadRow> = sqlx::query_as(
            "SELECT aurora_id, head_seq, head_hash, version FROM knowledge.head WHERE aurora_id = $1",
        )
        .bind(aurora_id)
        .fetch_optional(&mut *self.conn)
        .await?;
        Ok(row.map(head_from_row))
    }

    /// Время последнего события, мс Unix.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn last_event_at_ms(&mut self, aurora_id: Uuid) -> Result<Option<i64>, StorageError> {
        Ok(sqlx::query_scalar(
            "SELECT (extract(epoch FROM max(recorded_at)) * 1000)::bigint FROM knowledge.events \
             WHERE aurora_id = $1",
        )
        .bind(aurora_id)
        .fetch_one(&mut *self.conn)
        .await?)
    }

    /// История по порядку номеров.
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

    /// Все сущности по порядку создания.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn entities(&mut self, aurora_id: Uuid) -> Result<Vec<EntityRow>, StorageError> {
        let rows: Vec<EntityDbRow> = sqlx::query_as(ENTITIES_SELECT)
            .bind(aurora_id)
            .fetch_all(&mut *self.conn)
            .await?;
        Ok(rows.into_iter().map(EntityRow::from).collect())
    }

    /// Сущность по идентификатору.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn entity(
        &mut self,
        aurora_id: Uuid,
        entity_id: Uuid,
    ) -> Result<Option<EntityRow>, StorageError> {
        let row: Option<EntityDbRow> = sqlx::query_as(ENTITY_SELECT)
            .bind(aurora_id)
            .bind(entity_id)
            .fetch_optional(&mut *self.conn)
            .await?;
        Ok(row.map(EntityRow::from))
    }

    /// Действующая или архивная сущность по имени.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn entity_by_name(
        &mut self,
        aurora_id: Uuid,
        name: &str,
    ) -> Result<Option<EntityRow>, StorageError> {
        let row: Option<EntityDbRow> = sqlx::query_as(ENTITY_BY_NAME_SELECT)
            .bind(aurora_id)
            .bind(name)
            .fetch_optional(&mut *self.conn)
            .await?;
        Ok(row.map(EntityRow::from))
    }

    /// Поиск сущностей.
    ///
    /// # Errors
    /// [`StorageError::Validation`] — число результатов вне 1..=[`MAX_SEARCH_RESULTS`]; ошибки базы.
    pub async fn search_entities(
        &mut self,
        aurora_id: Uuid,
        query: &EntityQuery,
    ) -> Result<Vec<EntityRow>, StorageError> {
        check_limit(query.limit)?;
        let rows: Vec<EntityDbRow> = sqlx::query_as(ENTITY_SEARCH_SELECT)
            .bind(aurora_id)
            .bind(query_text(query.text.as_deref()))
            .bind(query.kind.as_deref())
            .bind(query.domain.as_deref())
            .bind(query.include_inactive)
            .bind(query.limit)
            .fetch_all(&mut *self.conn)
            .await?;
        Ok(rows.into_iter().map(EntityRow::from).collect())
    }

    /// Все утверждения по порядку создания.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn claims(&mut self, aurora_id: Uuid) -> Result<Vec<ClaimRow>, StorageError> {
        let rows: Vec<ClaimDbRow> = sqlx::query_as(CLAIMS_SELECT)
            .bind(aurora_id)
            .fetch_all(&mut *self.conn)
            .await?;
        Ok(rows.into_iter().map(ClaimRow::from).collect())
    }

    /// Утверждение по идентификатору.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn claim(
        &mut self,
        aurora_id: Uuid,
        claim_id: Uuid,
    ) -> Result<Option<ClaimRow>, StorageError> {
        let row: Option<ClaimDbRow> = sqlx::query_as(CLAIM_SELECT)
            .bind(aurora_id)
            .bind(claim_id)
            .fetch_optional(&mut *self.conn)
            .await?;
        Ok(row.map(ClaimRow::from))
    }

    /// Поиск утверждений.
    ///
    /// # Errors
    /// [`StorageError::Validation`] — число результатов вне 1..=[`MAX_SEARCH_RESULTS`]; ошибки базы.
    pub async fn search_claims(
        &mut self,
        aurora_id: Uuid,
        query: &ClaimQuery,
    ) -> Result<Vec<ClaimRow>, StorageError> {
        check_limit(query.limit)?;
        let rows: Vec<ClaimDbRow> = sqlx::query_as(CLAIM_SEARCH_SELECT)
            .bind(aurora_id)
            .bind(query_text(query.text.as_deref()))
            .bind(query.subject_id)
            .bind(query.predicate.as_deref())
            .bind(query.include_inactive)
            .bind(query.limit)
            .fetch_all(&mut *self.conn)
            .await?;
        Ok(rows.into_iter().map(ClaimRow::from).collect())
    }

    /// Все связи по порядку создания.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn relations(&mut self, aurora_id: Uuid) -> Result<Vec<RelationRow>, StorageError> {
        let rows: Vec<RelationsTuple> = sqlx::query_as(
            "SELECT relation_id, created_seq, \
             (extract(epoch FROM created_at) * 1000)::bigint, from_id, to_id, relation_type, source, \
             basis, confidence, evidence \
             FROM knowledge.relations WHERE aurora_id = $1 ORDER BY created_seq, relation_id",
        )
        .bind(aurora_id)
        .fetch_all(&mut *self.conn)
        .await?;
        Ok(rows.into_iter().map(relation_from_row).collect())
    }

    /// Все записи опыта по порядку создания.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn experiences(
        &mut self,
        aurora_id: Uuid,
    ) -> Result<Vec<ExperienceRow>, StorageError> {
        let rows: Vec<ExperienceDbRow> = sqlx::query_as(EXPERIENCES_SELECT)
            .bind(aurora_id)
            .fetch_all(&mut *self.conn)
            .await?;
        Ok(rows.into_iter().map(ExperienceRow::from).collect())
    }

    /// Запись опыта по идентификатору.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn experience(
        &mut self,
        aurora_id: Uuid,
        experience_id: Uuid,
    ) -> Result<Option<ExperienceRow>, StorageError> {
        let row: Option<ExperienceDbRow> = sqlx::query_as(EXPERIENCE_SELECT)
            .bind(aurora_id)
            .bind(experience_id)
            .fetch_optional(&mut *self.conn)
            .await?;
        Ok(row.map(ExperienceRow::from))
    }

    /// Поиск опыта.
    ///
    /// # Errors
    /// [`StorageError::Validation`] — число результатов вне 1..=[`MAX_SEARCH_RESULTS`]; ошибки базы.
    pub async fn search_experiences(
        &mut self,
        aurora_id: Uuid,
        query: &ExperienceQuery,
    ) -> Result<Vec<ExperienceRow>, StorageError> {
        check_limit(query.limit)?;
        let rows: Vec<ExperienceDbRow> = sqlx::query_as(EXPERIENCE_SEARCH_SELECT)
            .bind(aurora_id)
            .bind(query_text(query.text.as_deref()))
            .bind(query.outcome.as_deref())
            .bind(query.applies_to.as_deref())
            .bind(query.include_inactive)
            .bind(query.limit)
            .fetch_all(&mut *self.conn)
            .await?;
        Ok(rows.into_iter().map(ExperienceRow::from).collect())
    }

    /// Какие из воспоминаний существуют у идентичности (проверка ссылок `evidence`/`memory_refs`).
    ///
    /// # Errors
    /// [`StorageError::Validation`] — схема `memory` отсутствует; ошибки базы.
    pub async fn memories_present(
        &mut self,
        aurora_id: Uuid,
        ids: &[Uuid],
    ) -> Result<Vec<Uuid>, StorageError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let exists: bool = sqlx::query_scalar("SELECT to_regclass('memory.records') IS NOT NULL")
            .fetch_one(&mut *self.conn)
            .await?;
        if !exists {
            return Err(StorageError::Validation(
                "ссылки на воспоминания невозможны: схемы памяти нет".into(),
            ));
        }
        Ok(sqlx::query_scalar(
            "SELECT record_id FROM memory.records WHERE aurora_id = $1 AND record_id = ANY($2)",
        )
        .bind(aurora_id)
        .bind(ids)
        .fetch_all(&mut *self.conn)
        .await?)
    }

    /// Добавляет событие и переносит на него вершину. `expected_version` — версия вершины, которую видел
    /// вызывающий; `None` — истории ещё нет (первое событие).
    ///
    /// # Errors
    /// [`StorageError::Conflict`] — история изменена другим участником; [`StorageError::Validation`];
    /// ошибки базы (в том числе нарушение внешнего ключа — идентичности нет).
    pub async fn append(
        &mut self,
        aurora_id: Uuid,
        expected_version: Option<i64>,
        event: &EventRecord,
    ) -> Result<HeadRecord, StorageError> {
        validate_event(event)?;
        let row: Option<HeadRow> = match expected_version {
            None => {
                if event.seq != 1 {
                    return Err(StorageError::Validation(
                        "первое событие знаний должно иметь номер 1".into(),
                    ));
                }
                sqlx::query_as(
                    "INSERT INTO knowledge.head (aurora_id, head_seq, head_hash) VALUES ($1, 1, $2) \
                     ON CONFLICT (aurora_id) DO NOTHING RETURNING aurora_id, head_seq, head_hash, version",
                )
                .bind(aurora_id)
                .bind(&event.hash)
                .fetch_optional(&mut *self.conn)
                .await?
            }
            Some(version) => sqlx::query_as(
                "UPDATE knowledge.head SET head_seq = $3, head_hash = $4, version = version + 1 \
                 WHERE aurora_id = $1 AND version = $2 AND head_seq = $3 - 1 \
                 RETURNING aurora_id, head_seq, head_hash, version",
            )
            .bind(aurora_id)
            .bind(version)
            .bind(event.seq)
            .bind(&event.hash)
            .fetch_optional(&mut *self.conn)
            .await?,
        };
        let Some(row) = row else {
            return Err(StorageError::Conflict(
                "знания изменены одновременно другим участником".into(),
            ));
        };
        sqlx::query(
            "INSERT INTO knowledge.events \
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
        Ok(head_from_row(row))
    }

    /// Добавляет сущность.
    ///
    /// # Errors
    /// [`StorageError::Conflict`] — действующая сущность с тем же именем уже есть; ошибки базы.
    pub async fn insert_entity(
        &mut self,
        aurora_id: Uuid,
        row: &EntityRow,
    ) -> Result<(), StorageError> {
        let content = row.content.as_ref();
        let result = sqlx::query(
            "INSERT INTO knowledge.entities (entity_id, aurora_id, created_seq, created_at, status, kind, \
             name, source, basis, confidence, sensitivity, content_hash, nonce, title, description, domain, \
             aliases, source_ref) \
             VALUES ($1, $2, $3, 'epoch'::timestamptz + $4 * interval '1 millisecond', $5, $6, $7, $8, $9, \
             $10, $11, $12, $13, $14, $15, $16, $17, $18)",
        )
        .bind(row.entity_id)
        .bind(aurora_id)
        .bind(row.created_seq)
        .bind(row.created_at_ms)
        .bind(&row.status)
        .bind(&row.kind)
        .bind(&row.name)
        .bind(&row.source)
        .bind(&row.basis)
        .bind(row.confidence)
        .bind(&row.sensitivity)
        .bind(&row.content_hash)
        .bind(content.map(|c| &c.nonce))
        .bind(content.map(|c| &c.title))
        .bind(content.map(|c| &c.description))
        .bind(content.map(|c| &c.domain))
        .bind(content.map(|c| &c.aliases))
        .bind(content.and_then(|c| c.source_ref.as_ref()))
        .execute(&mut *self.conn)
        .await;
        unique_conflict(result, "действующая сущность с таким именем уже есть").map(|_| ())
    }

    /// Добавляет утверждение.
    ///
    /// # Errors
    /// [`StorageError::Conflict`] — действующее утверждение с тем же ключом уже есть; ошибки базы.
    pub async fn insert_claim(
        &mut self,
        aurora_id: Uuid,
        row: &ClaimRow,
    ) -> Result<(), StorageError> {
        let content = row.content.as_ref();
        let result = sqlx::query(
            "INSERT INTO knowledge.claims (claim_id, aurora_id, created_seq, created_at, status, subject_id, \
             predicate, source, basis, confidence, sensitivity, valid_from, valid_until, supersedes, evidence, \
             content_hash, nonce, object_id, value, statement, source_ref, dedup_hash) \
             VALUES ($1, $2, $3, 'epoch'::timestamptz + $4 * interval '1 millisecond', $5, $6, $7, $8, $9, \
             $10, $11, 'epoch'::timestamptz + $12 * interval '1 millisecond', \
             'epoch'::timestamptz + $13 * interval '1 millisecond', $14, $15, $16, $17, $18, $19, $20, $21, $22)",
        )
        .bind(row.claim_id)
        .bind(aurora_id)
        .bind(row.created_seq)
        .bind(row.created_at_ms)
        .bind(&row.status)
        .bind(row.subject_id)
        .bind(&row.predicate)
        .bind(&row.source)
        .bind(&row.basis)
        .bind(row.confidence)
        .bind(&row.sensitivity)
        .bind(row.valid_from_ms)
        .bind(row.valid_until_ms)
        .bind(row.supersedes)
        .bind(&row.evidence)
        .bind(&row.content_hash)
        .bind(content.map(|c| &c.nonce))
        .bind(content.and_then(|c| c.object_id))
        .bind(content.and_then(|c| c.value.as_ref()))
        .bind(content.and_then(|c| c.statement.as_ref()))
        .bind(content.and_then(|c| c.source_ref.as_ref()))
        .bind(row.dedup_hash.as_ref())
        .execute(&mut *self.conn)
        .await;
        unique_conflict(result, "такое утверждение уже есть среди действующих").map(|_| ())
    }

    /// Добавляет связь сущностей.
    ///
    /// # Errors
    /// [`StorageError::Conflict`] — такая связь уже есть; ошибки базы.
    pub async fn insert_relation(
        &mut self,
        aurora_id: Uuid,
        row: &RelationRow,
    ) -> Result<(), StorageError> {
        let result = sqlx::query(
            "INSERT INTO knowledge.relations (relation_id, aurora_id, created_seq, created_at, from_id, to_id, \
             relation_type, source, basis, confidence, evidence) \
             VALUES ($1, $2, $3, 'epoch'::timestamptz + $4 * interval '1 millisecond', $5, $6, $7, $8, $9, \
             $10, $11)",
        )
        .bind(row.relation_id)
        .bind(aurora_id)
        .bind(row.created_seq)
        .bind(row.created_at_ms)
        .bind(row.from_id)
        .bind(row.to_id)
        .bind(&row.relation_type)
        .bind(&row.source)
        .bind(&row.basis)
        .bind(row.confidence)
        .bind(&row.evidence)
        .execute(&mut *self.conn)
        .await;
        unique_conflict(result, "такая связь уже есть").map(|_| ())
    }

    /// Добавляет запись опыта.
    ///
    /// # Errors
    /// Ошибки базы (в том числе нарушение ограничений).
    pub async fn insert_experience(
        &mut self,
        aurora_id: Uuid,
        row: &ExperienceRow,
    ) -> Result<(), StorageError> {
        let content = row.content.as_ref();
        let result = sqlx::query(
            "INSERT INTO knowledge.experiences (experience_id, aurora_id, created_seq, created_at, status, \
             outcome, source, basis, confidence, sensitivity, memory_refs, content_hash, nonce, situation, \
             action, lesson, applies_to, domain) \
             VALUES ($1, $2, $3, 'epoch'::timestamptz + $4 * interval '1 millisecond', $5, $6, $7, $8, $9, \
             $10, $11, $12, $13, $14, $15, $16, $17, $18)",
        )
        .bind(row.experience_id)
        .bind(aurora_id)
        .bind(row.created_seq)
        .bind(row.created_at_ms)
        .bind(&row.status)
        .bind(&row.outcome)
        .bind(&row.source)
        .bind(&row.basis)
        .bind(row.confidence)
        .bind(&row.sensitivity)
        .bind(&row.memory_refs)
        .bind(&row.content_hash)
        .bind(content.map(|c| &c.nonce))
        .bind(content.map(|c| &c.situation))
        .bind(content.map(|c| &c.action))
        .bind(content.map(|c| &c.lesson))
        .bind(content.map(|c| &c.applies_to))
        .bind(content.and_then(|c| c.domain.as_ref()))
        .execute(&mut *self.conn)
        .await;
        unique_conflict(result, "такая запись опыта уже есть").map(|_| ())
    }

    /// Меняет состояние сущности (не стирание).
    ///
    /// # Errors
    /// [`StorageError::NotFound`]; [`StorageError::Conflict`] — возврат занял бы имя действующей сущности;
    /// [`StorageError::Validation`] — `erased` (для стирания — [`Self::erase_entity`]); ошибки базы.
    pub async fn set_entity_status(
        &mut self,
        aurora_id: Uuid,
        entity_id: Uuid,
        status: &str,
    ) -> Result<(), StorageError> {
        if status == "erased" {
            return Err(StorageError::Validation(
                "стирание выполняется отдельной операцией".into(),
            ));
        }
        let result = sqlx::query(
            "UPDATE knowledge.entities SET status = $3, version = version + 1 \
             WHERE aurora_id = $1 AND entity_id = $2 AND status <> 'erased'",
        )
        .bind(aurora_id)
        .bind(entity_id)
        .bind(status)
        .execute(&mut *self.conn)
        .await;
        let done = unique_conflict(
            result.map(|r| r.rows_affected()),
            "действующая сущность с таким именем уже есть",
        )?;
        if done == 0 {
            return Err(StorageError::NotFound(format!("сущность {entity_id}")));
        }
        Ok(())
    }

    /// Меняет состояние утверждения (не стирание).
    ///
    /// # Errors
    /// [`StorageError::NotFound`]; [`StorageError::Conflict`] — возврат создал бы дубликат действующего;
    /// [`StorageError::Validation`] — `erased`; ошибки базы.
    pub async fn set_claim_status(
        &mut self,
        aurora_id: Uuid,
        claim_id: Uuid,
        status: &str,
    ) -> Result<(), StorageError> {
        if status == "erased" {
            return Err(StorageError::Validation(
                "стирание выполняется отдельной операцией".into(),
            ));
        }
        let result = sqlx::query(
            "UPDATE knowledge.claims SET status = $3, version = version + 1 \
             WHERE aurora_id = $1 AND claim_id = $2 AND status <> 'erased'",
        )
        .bind(aurora_id)
        .bind(claim_id)
        .bind(status)
        .execute(&mut *self.conn)
        .await;
        let done = unique_conflict(
            result.map(|r| r.rows_affected()),
            "такое утверждение уже есть среди действующих",
        )?;
        if done == 0 {
            return Err(StorageError::NotFound(format!("утверждение {claim_id}")));
        }
        Ok(())
    }

    /// Меняет состояние записи опыта (не стирание).
    ///
    /// # Errors
    /// [`StorageError::NotFound`]; [`StorageError::Validation`] — `erased`; ошибки базы.
    pub async fn set_experience_status(
        &mut self,
        aurora_id: Uuid,
        experience_id: Uuid,
        status: &str,
    ) -> Result<(), StorageError> {
        if status == "erased" {
            return Err(StorageError::Validation(
                "стирание выполняется отдельной операцией".into(),
            ));
        }
        let done = sqlx::query(
            "UPDATE knowledge.experiences SET status = $3, version = version + 1 \
             WHERE aurora_id = $1 AND experience_id = $2 AND status <> 'erased'",
        )
        .bind(aurora_id)
        .bind(experience_id)
        .bind(status)
        .execute(&mut *self.conn)
        .await?
        .rows_affected();
        if done == 0 {
            return Err(StorageError::NotFound(format!("опыт {experience_id}")));
        }
        Ok(())
    }

    /// Стирает содержание сущности (`KNOWLEDGE_V1.md` §6.4).
    ///
    /// # Errors
    /// [`StorageError::NotFound`] — нет такой нестёртой сущности; ошибки базы.
    pub async fn erase_entity(
        &mut self,
        aurora_id: Uuid,
        entity_id: Uuid,
    ) -> Result<(), StorageError> {
        let done = sqlx::query(
            "UPDATE knowledge.entities SET status = 'erased', nonce = NULL, title = NULL, \
             description = NULL, domain = NULL, aliases = NULL, source_ref = NULL, version = version + 1 \
             WHERE aurora_id = $1 AND entity_id = $2 AND status <> 'erased'",
        )
        .bind(aurora_id)
        .bind(entity_id)
        .execute(&mut *self.conn)
        .await?
        .rows_affected();
        if done == 0 {
            return Err(StorageError::NotFound(format!("сущность {entity_id}")));
        }
        Ok(())
    }

    /// Стирает содержание утверждения.
    ///
    /// # Errors
    /// [`StorageError::NotFound`]; ошибки базы.
    pub async fn erase_claim(
        &mut self,
        aurora_id: Uuid,
        claim_id: Uuid,
    ) -> Result<(), StorageError> {
        let done = sqlx::query(
            "UPDATE knowledge.claims SET status = 'erased', nonce = NULL, value = NULL, statement = NULL, \
             source_ref = NULL, dedup_hash = NULL, version = version + 1 \
             WHERE aurora_id = $1 AND claim_id = $2 AND status <> 'erased'",
        )
        .bind(aurora_id)
        .bind(claim_id)
        .execute(&mut *self.conn)
        .await?
        .rows_affected();
        if done == 0 {
            return Err(StorageError::NotFound(format!("утверждение {claim_id}")));
        }
        Ok(())
    }

    /// Стирает содержание записи опыта.
    ///
    /// # Errors
    /// [`StorageError::NotFound`]; ошибки базы.
    pub async fn erase_experience(
        &mut self,
        aurora_id: Uuid,
        experience_id: Uuid,
    ) -> Result<(), StorageError> {
        let done = sqlx::query(
            "UPDATE knowledge.experiences SET status = 'erased', nonce = NULL, situation = NULL, \
             action = NULL, lesson = NULL, applies_to = NULL, domain = NULL, version = version + 1 \
             WHERE aurora_id = $1 AND experience_id = $2 AND status <> 'erased'",
        )
        .bind(aurora_id)
        .bind(experience_id)
        .execute(&mut *self.conn)
        .await?
        .rows_affected();
        if done == 0 {
            return Err(StorageError::NotFound(format!("опыт {experience_id}")));
        }
        Ok(())
    }
}

/// Нарушение уникальности — [`StorageError::Conflict`] с сообщением `message`.
fn unique_conflict<T>(result: Result<T, sqlx::Error>, message: &str) -> Result<T, StorageError> {
    match result {
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {
            Err(StorageError::Conflict(message.into()))
        }
        other => Ok(other?),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::{HASH_LEN, SIGNATURE_LEN};

    #[test]
    fn payload_limit() {
        let mut event = EventRecord {
            seq: 1,
            event_id: Uuid::now_v7(),
            event_type: "knowledge.entity_added".into(),
            recorded_at_ms: 0,
            payload: vec![b' '; MAX_PAYLOAD_LEN],
            hash: vec![0; HASH_LEN],
            signature: vec![0; SIGNATURE_LEN],
        };
        assert!(validate_event(&event).is_ok());
        event.payload.push(b' ');
        assert!(validate_event(&event).is_err());
    }

    #[test]
    fn search_limits() {
        assert!(check_limit(1).is_ok());
        assert!(check_limit(0).is_err());
        assert!(check_limit(MAX_SEARCH_RESULTS + 1).is_err());
        assert_eq!(query_text(Some("  ")), None);
        assert_eq!(query_text(Some(" джаз ")), Some("джаз"));
    }
}
