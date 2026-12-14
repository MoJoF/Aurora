//! Сущности, утверждения, связи и опыт (`KNOWLEDGE_V1.md` §2–4, §8).

use aurora_memory::{Basis, Key, Sensitivity, Source};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use uuid::Uuid;

/// Длина `nonce` содержания, байт.
pub const NONCE_LEN: usize = 16;
pub const MAX_TITLE_CHARS: usize = 200;
pub const MAX_DESCRIPTION_CHARS: usize = 2000;
pub const MAX_VALUE_CHARS: usize = 500;
pub const MAX_STATEMENT_CHARS: usize = 500;
pub const MAX_SOURCE_REF_CHARS: usize = 500;
pub const MAX_EXPERIENCE_TEXT_CHARS: usize = 2000;
pub const MAX_ALIASES: usize = 10;
pub const MAX_EVIDENCE: usize = 20;
pub const MAX_APPLIES_TO: usize = 20;

const ENTITY_DOMAIN: &[u8] = b"aurora-knowledge-entity-v1\n";
const CLAIM_DOMAIN: &[u8] = b"aurora-knowledge-claim-v1\n";
const EXPERIENCE_DOMAIN: &[u8] = b"aurora-knowledge-experience-v1\n";
const CLAIM_DEDUP_DOMAIN: &[u8] = b"aurora-knowledge-claim-dedup-v1\n";
const EXPERIENCE_DEDUP_DOMAIN: &[u8] = b"aurora-knowledge-experience-dedup-v1\n";

/// Перечисление с текстовыми именами, совпадающими с ограничениями базы.
macro_rules! text_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $variant:ident => $text:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        pub enum $name {
            $($(#[$vmeta])* #[serde(rename = $text)] $variant),+
        }

        impl $name {
            /// Все значения.
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            /// Текстовое имя.
            #[must_use]
            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text),+
                }
            }

            /// Значение по текстовому имени.
            ///
            /// # Errors
            /// Текст ошибки со списком допустимых имён.
            pub fn parse(text: &str) -> Result<Self, String> {
                Self::ALL
                    .iter()
                    .copied()
                    .find(|v| v.as_str() == text)
                    .ok_or_else(|| {
                        let names: Vec<_> = Self::ALL.iter().map(|v| v.as_str()).collect();
                        format!("`{text}`: допустимо {}", names.join(", "))
                    })
            }
        }
    };
}

text_enum!(
    /// Вид сущности (`KNOWLEDGE_V1.md` §2).
    EntityKind {
        Concept => "concept",
        Person => "person",
        Place => "place",
        Organization => "organization",
        Tool => "tool",
        Project => "project",
        Event => "event",
        Other => "other",
    }
);

text_enum!(
    /// Состояние сущности (`KNOWLEDGE_V1.md` §6.3).
    EntityStatus {
        Active => "active",
        Archived => "archived",
        Erased => "erased",
    }
);

text_enum!(
    /// Состояние утверждения.
    ClaimStatus {
        Active => "active",
        Superseded => "superseded",
        Archived => "archived",
        Erased => "erased",
    }
);

text_enum!(
    /// Тип связи сущностей (`KNOWLEDGE_V1.md` §4).
    RelationType {
        RelatedTo => "related-to",
        PartOf => "part-of",
        KindOf => "kind-of",
        Uses => "uses",
        Produces => "produces",
        Causes => "causes",
        Supports => "supports",
        Contradicts => "contradicts",
        DerivedFrom => "derived-from",
    }
);

text_enum!(
    /// Состояние записи опыта.
    ExperienceStatus {
        Active => "active",
        Archived => "archived",
        Erased => "erased",
    }
);

text_enum!(
    /// Исход деятельности (`KNOWLEDGE_V1.md` §8).
    Outcome {
        Success => "success",
        Failure => "failure",
        Partial => "partial",
    }
);

fn check_text(
    field: &str,
    text: &str,
    min: usize,
    max: usize,
    newlines: bool,
) -> Result<(), String> {
    let len = text.chars().count();
    if len < min || len > max {
        return Err(format!("{field}: от {min} до {max} символов"));
    }
    if min > 0 && text.trim().is_empty() {
        return Err(format!("{field}: пусто"));
    }
    if text
        .chars()
        .any(|c| c.is_control() && !(newlines && c == '\n'))
    {
        return Err(format!("{field}: управляющие символы недопустимы"));
    }
    Ok(())
}

fn check_keys(field: &str, keys: &[Key], max: usize) -> Result<(), String> {
    if keys.len() > max {
        return Err(format!("{field}: не больше {max}"));
    }
    let mut seen = keys.to_vec();
    seen.sort();
    seen.dedup();
    if seen.len() != keys.len() {
        return Err(format!("{field}: повторы"));
    }
    Ok(())
}

fn check_ids(field: &str, ids: &[Uuid], max: usize) -> Result<(), String> {
    if ids.len() > max {
        return Err(format!("{field}: не больше {max}"));
    }
    let mut seen = ids.to_vec();
    seen.sort_unstable();
    seen.dedup();
    if seen.len() != ids.len() {
        return Err(format!("{field}: повторы"));
    }
    Ok(())
}

/// Случайное значение `nonce`.
///
/// # Errors
/// Источник случайных чисел недоступен.
pub fn random_nonce() -> Result<[u8; NONCE_LEN], String> {
    let mut nonce = [0u8; NONCE_LEN];
    getrandom::fill(&mut nonce).map_err(|e| format!("случайные байты: {e}"))?;
    Ok(nonce)
}

fn sha256(domain: &[u8], bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update(bytes);
    hasher.finalize().into()
}

fn normalized(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Содержание сущности: то, что стирается.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityContent {
    pub nonce: [u8; NONCE_LEN],
    pub title: String,
    pub description: String,
    pub domain: Key,
    pub aliases: Vec<Key>,
    pub source_ref: Option<String>,
}

#[derive(Serialize)]
struct EntityView<'a> {
    nonce: String,
    title: &'a str,
    description: &'a str,
    domain: &'a str,
    aliases: Vec<&'a str>,
    source_ref: Option<&'a str>,
}

impl EntityContent {
    /// Проверяет поля.
    ///
    /// # Errors
    /// Текст первой найденной ошибки.
    pub fn validate(&self) -> Result<(), String> {
        check_text("title", &self.title, 1, MAX_TITLE_CHARS, false)?;
        check_text(
            "description",
            &self.description,
            0,
            MAX_DESCRIPTION_CHARS,
            true,
        )?;
        check_keys("aliases", &self.aliases, MAX_ALIASES)?;
        if let Some(source_ref) = &self.source_ref {
            check_text("source_ref", source_ref, 1, MAX_SOURCE_REF_CHARS, false)?;
        }
        Ok(())
    }

    /// Точные байты, которые хешируются.
    #[must_use]
    pub fn canonical_bytes(&self) -> Vec<u8> {
        let view = EntityView {
            nonce: aurora_identity::event::hex(&self.nonce),
            title: &self.title,
            description: &self.description,
            domain: self.domain.as_str(),
            aliases: self.aliases.iter().map(Key::as_str).collect(),
            source_ref: self.source_ref.as_deref(),
        };
        serde_json::to_vec(&view).unwrap_or_default()
    }

    /// Хеш содержания.
    #[must_use]
    pub fn hash(&self) -> [u8; 32] {
        sha256(ENTITY_DOMAIN, &self.canonical_bytes())
    }
}

/// Содержание утверждения: то, что стирается.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimContent {
    pub nonce: [u8; NONCE_LEN],
    pub object_id: Option<Uuid>,
    pub value: Option<String>,
    pub statement: Option<String>,
    pub source_ref: Option<String>,
}

#[derive(Serialize)]
struct ClaimView<'a> {
    nonce: String,
    object_id: Option<Uuid>,
    value: Option<&'a str>,
    statement: Option<&'a str>,
    source_ref: Option<&'a str>,
}

impl ClaimContent {
    /// Проверяет поля.
    ///
    /// # Errors
    /// Текст первой найденной ошибки.
    pub fn validate(&self) -> Result<(), String> {
        if (self.object_id.is_none()) == (self.value.is_none()) {
            return Err("утверждение задаёт ровно одно: сущность или значение".into());
        }
        if let Some(value) = &self.value {
            check_text("value", value, 0, MAX_VALUE_CHARS, false)?;
        }
        if let Some(statement) = &self.statement {
            check_text("statement", statement, 1, MAX_STATEMENT_CHARS, false)?;
        }
        if let Some(source_ref) = &self.source_ref {
            check_text("source_ref", source_ref, 1, MAX_SOURCE_REF_CHARS, false)?;
        }
        Ok(())
    }

    /// Точные байты, которые хешируются.
    #[must_use]
    pub fn canonical_bytes(&self) -> Vec<u8> {
        let view = ClaimView {
            nonce: aurora_identity::event::hex(&self.nonce),
            object_id: self.object_id,
            value: self.value.as_deref(),
            statement: self.statement.as_deref(),
            source_ref: self.source_ref.as_deref(),
        };
        serde_json::to_vec(&view).unwrap_or_default()
    }

    /// Хеш содержания.
    #[must_use]
    pub fn hash(&self) -> [u8; 32] {
        sha256(CLAIM_DOMAIN, &self.canonical_bytes())
    }
}

/// Содержание записи опыта: то, что стирается.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExperienceContent {
    pub nonce: [u8; NONCE_LEN],
    pub situation: String,
    pub action: String,
    pub lesson: String,
    pub applies_to: Vec<Key>,
    pub domain: Option<Key>,
}

#[derive(Serialize)]
struct ExperienceView<'a> {
    nonce: String,
    situation: &'a str,
    action: &'a str,
    lesson: &'a str,
    applies_to: Vec<&'a str>,
    domain: Option<&'a str>,
}

impl ExperienceContent {
    /// Проверяет поля.
    ///
    /// # Errors
    /// Текст первой найденной ошибки.
    pub fn validate(&self) -> Result<(), String> {
        check_text(
            "situation",
            &self.situation,
            1,
            MAX_EXPERIENCE_TEXT_CHARS,
            true,
        )?;
        check_text("action", &self.action, 1, MAX_EXPERIENCE_TEXT_CHARS, true)?;
        check_text("lesson", &self.lesson, 0, MAX_EXPERIENCE_TEXT_CHARS, true)?;
        check_keys("applies_to", &self.applies_to, MAX_APPLIES_TO)?;
        Ok(())
    }

    /// Точные байты, которые хешируются.
    #[must_use]
    pub fn canonical_bytes(&self) -> Vec<u8> {
        let view = ExperienceView {
            nonce: aurora_identity::event::hex(&self.nonce),
            situation: &self.situation,
            action: &self.action,
            lesson: &self.lesson,
            applies_to: self.applies_to.iter().map(Key::as_str).collect(),
            domain: self.domain.as_ref().map(Key::as_str),
        };
        serde_json::to_vec(&view).unwrap_or_default()
    }

    /// Хеш содержания.
    #[must_use]
    pub fn hash(&self) -> [u8; 32] {
        sha256(EXPERIENCE_DOMAIN, &self.canonical_bytes())
    }
}

/// Сведения о сущности: входят в подписанное событие и не стираются.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntityMeta {
    pub entity_id: Uuid,
    pub kind: EntityKind,
    pub name: Key,
    pub source: Source,
    pub basis: Basis,
    pub confidence: Option<u8>,
    pub sensitivity: Sensitivity,
    /// Хеш содержания (hex).
    pub content_hash: String,
}

impl EntityMeta {
    /// Проверяет сведения сами по себе.
    ///
    /// # Errors
    /// Текст первой найденной ошибки.
    pub fn validate(&self) -> Result<(), String> {
        if self.confidence.is_some_and(|c| c > 100) {
            return Err("confidence: от 0 до 100".into());
        }
        if self.source == Source::Model && self.basis == Basis::Confirmed {
            return Err("вывод модели не может быть записан как подтверждённый".into());
        }
        check_hash(&self.content_hash)
    }
}

/// Сведения об утверждении.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimMeta {
    pub claim_id: Uuid,
    pub subject_id: Uuid,
    pub predicate: Key,
    pub source: Source,
    pub basis: Basis,
    pub confidence: Option<u8>,
    pub sensitivity: Sensitivity,
    pub valid_from_ms: Option<i64>,
    pub valid_until_ms: Option<i64>,
    pub supersedes: Option<Uuid>,
    pub evidence: Vec<Uuid>,
    pub content_hash: String,
}

impl ClaimMeta {
    /// Проверяет сведения сами по себе.
    ///
    /// # Errors
    /// Текст первой найденной ошибки.
    pub fn validate(&self) -> Result<(), String> {
        if self.confidence.is_some_and(|c| c > 100) {
            return Err("confidence: от 0 до 100".into());
        }
        if let Some(until) = self.valid_until_ms {
            match self.valid_from_ms {
                Some(from) if until >= from => {}
                Some(_) => return Err("valid_until не раньше valid_from".into()),
                None => return Err("valid_until — только вместе с valid_from".into()),
            }
        }
        if self.supersedes == Some(self.claim_id) {
            return Err("утверждение не может заменять само себя".into());
        }
        check_ids("evidence", &self.evidence, MAX_EVIDENCE)?;
        if self.source == Source::Model && self.basis == Basis::Confirmed {
            return Err("вывод модели не может быть записан как подтверждённый".into());
        }
        check_hash(&self.content_hash)
    }
}

/// Сведения о записи опыта.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExperienceMeta {
    pub experience_id: Uuid,
    pub outcome: Outcome,
    pub source: Source,
    pub basis: Basis,
    pub confidence: Option<u8>,
    pub sensitivity: Sensitivity,
    pub memory_refs: Vec<Uuid>,
    pub content_hash: String,
}

impl ExperienceMeta {
    /// Проверяет сведения сами по себе.
    ///
    /// # Errors
    /// Текст первой найденной ошибки.
    pub fn validate(&self) -> Result<(), String> {
        if self.confidence.is_some_and(|c| c > 100) {
            return Err("confidence: от 0 до 100".into());
        }
        check_ids("memory_refs", &self.memory_refs, MAX_EVIDENCE)?;
        if self.source == Source::Model && self.basis == Basis::Confirmed {
            return Err("вывод модели не может быть записан как подтверждённый".into());
        }
        check_hash(&self.content_hash)
    }
}

fn check_hash(text: &str) -> Result<(), String> {
    if text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        Ok(())
    } else {
        Err("content_hash: 64 шестнадцатеричных символа".into())
    }
}

/// Контрольное значение ключа утверждения: субъект, свойство и значение или объект (для дубликатов).
#[must_use]
pub fn claim_dedup_hash(
    subject_id: Uuid,
    predicate: &Key,
    object_id: Option<Uuid>,
    value: Option<&str>,
) -> [u8; 32] {
    #[derive(Serialize)]
    struct View<'a> {
        subject: Uuid,
        predicate: &'a str,
        object: Option<Uuid>,
        value: Option<String>,
    }
    let view = View {
        subject: subject_id,
        predicate: predicate.as_str(),
        object: object_id,
        value: value.map(normalized),
    };
    sha256(
        CLAIM_DEDUP_DOMAIN,
        &serde_json::to_vec(&view).unwrap_or_default(),
    )
}

/// Контрольное значение записи опыта: ситуация, действие и исход (для дубликатов).
#[must_use]
pub fn experience_dedup_hash(content: &ExperienceContent, outcome: Outcome) -> [u8; 32] {
    #[derive(Serialize)]
    struct View<'a> {
        situation: String,
        action: String,
        outcome: &'a str,
    }
    let view = View {
        situation: normalized(&content.situation),
        action: normalized(&content.action),
        outcome: outcome.as_str(),
    };
    sha256(
        EXPERIENCE_DEDUP_DOMAIN,
        &serde_json::to_vec(&view).unwrap_or_default(),
    )
}

/// Сущность: сведения, состояние и содержание (если не стёрта).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entity {
    pub meta: EntityMeta,
    /// Номер события создания.
    pub created_seq: i64,
    pub created_at_ms: i64,
    pub status: EntityStatus,
    pub content: Option<EntityContent>,
}

/// Утверждение: сведения, состояние и содержание (если не стёрто).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claim {
    pub meta: ClaimMeta,
    pub created_seq: i64,
    pub created_at_ms: i64,
    pub status: ClaimStatus,
    pub content: Option<ClaimContent>,
}

impl Claim {
    /// Контрольное значение ключа, если содержание есть.
    #[must_use]
    pub fn dedup_hash(&self) -> Option<[u8; 32]> {
        self.content.as_ref().map(|c| {
            claim_dedup_hash(
                self.meta.subject_id,
                &self.meta.predicate,
                c.object_id,
                c.value.as_deref(),
            )
        })
    }

    /// Значение утверждения для поиска противоречий: объект или текст.
    #[must_use]
    pub fn target(&self) -> Option<ClaimTarget> {
        self.content.as_ref().and_then(|c| {
            c.object_id
                .map(ClaimTarget::Entity)
                .or_else(|| c.value.clone().map(ClaimTarget::Value))
        })
    }
}

/// Значение утверждения.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum ClaimTarget {
    Entity(Uuid),
    Value(String),
}

/// Связь сущностей (§4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Relation {
    pub relation_id: Uuid,
    pub from: Uuid,
    pub to: Uuid,
    pub relation_type: RelationType,
    pub source: Source,
    pub basis: Basis,
    pub confidence: Option<u8>,
    pub evidence: Vec<Uuid>,
}

impl Relation {
    /// Проверяет сведения сами по себе.
    ///
    /// # Errors
    /// Текст первой найденной ошибки.
    pub fn validate(&self) -> Result<(), String> {
        if self.confidence.is_some_and(|c| c > 100) {
            return Err("confidence: от 0 до 100".into());
        }
        if self.from == self.to {
            return Err("связь сущности с самой собой недопустима".into());
        }
        check_ids("evidence", &self.evidence, MAX_EVIDENCE)?;
        if self.source == Source::Model && self.basis == Basis::Confirmed {
            return Err("вывод модели не может быть записан как подтверждённый".into());
        }
        Ok(())
    }
}

/// Запись опыта: сведения, состояние и содержание (если не стёрта).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Experience {
    pub meta: ExperienceMeta,
    pub created_seq: i64,
    pub created_at_ms: i64,
    pub status: ExperienceStatus,
    pub content: Option<ExperienceContent>,
}

impl Experience {
    /// Контрольное значение для дубликатов, если содержание есть.
    #[must_use]
    pub fn dedup_hash(&self) -> Option<[u8; 32]> {
        self.content
            .as_ref()
            .map(|c| experience_dedup_hash(c, self.meta.outcome))
    }
}

/// Новая сущность от владельца или Авроры (JSON команды `entity add`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewEntity {
    pub kind: EntityKind,
    pub name: Key,
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub domain: Key,
    #[serde(default)]
    pub aliases: Vec<Key>,
    pub source_ref: Option<String>,
    pub source: Option<Source>,
    pub basis: Basis,
    pub confidence: Option<u8>,
    pub sensitivity: Option<Sensitivity>,
}

/// Новое утверждение (JSON команды `claim add`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewClaim {
    /// Субъект: идентификатор или имя сущности (разрешается командой).
    pub subject: String,
    pub predicate: Key,
    /// Объект-сущность: идентификатор или имя.
    pub object: Option<String>,
    pub value: Option<String>,
    pub statement: Option<String>,
    pub source_ref: Option<String>,
    pub source: Option<Source>,
    pub basis: Basis,
    pub confidence: Option<u8>,
    pub sensitivity: Option<Sensitivity>,
    pub valid_from: Option<String>,
    pub valid_until: Option<String>,
    pub supersedes: Option<Uuid>,
    #[serde(default)]
    pub evidence: Vec<Uuid>,
}

/// Новая связь сущностей (JSON команды `relate` не используется: связь задаётся аргументами).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewRelation {
    pub from: String,
    pub to: String,
    pub relation_type: RelationType,
    pub source: Option<Source>,
    pub basis: Basis,
    pub confidence: Option<u8>,
    #[serde(default)]
    pub evidence: Vec<Uuid>,
}

/// Новая запись опыта (JSON команды `experience add`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewExperience {
    pub situation: String,
    pub action: String,
    pub outcome: Outcome,
    #[serde(default)]
    pub lesson: String,
    #[serde(default)]
    pub applies_to: Vec<Key>,
    pub domain: Option<Key>,
    pub source: Option<Source>,
    pub basis: Basis,
    pub confidence: Option<u8>,
    pub sensitivity: Option<Sensitivity>,
    #[serde(default)]
    pub memory_refs: Vec<Uuid>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entity_content() -> EntityContent {
        EntityContent {
            nonce: [3; NONCE_LEN],
            title: "Rust".into(),
            description: "Язык программирования".into(),
            domain: Key::new("programming").unwrap(),
            aliases: vec![Key::new("rust-lang").unwrap()],
            source_ref: Some("https://www.rust-lang.org".into()),
        }
    }

    #[test]
    fn entity_hash_depends_on_nonce() {
        let a = entity_content();
        let mut b = a.clone();
        b.nonce = [4; NONCE_LEN];
        assert_ne!(a.hash(), b.hash());
        assert_eq!(a.canonical_bytes(), entity_content().canonical_bytes());
    }

    #[test]
    fn entity_content_is_validated() {
        assert!(entity_content().validate().is_ok());
        let mut c = entity_content();
        c.title = " ".into();
        assert!(c.validate().is_err());
        let mut c = entity_content();
        c.title = "а\nб".into();
        assert!(c.validate().is_err());
        let mut c = entity_content();
        c.aliases = vec![Key::new("a").unwrap(); MAX_ALIASES + 1];
        assert!(c.validate().is_err());
        let mut c = entity_content();
        c.description = "x".repeat(MAX_DESCRIPTION_CHARS + 1);
        assert!(c.validate().is_err());
    }

    #[test]
    fn claim_requires_exactly_one_target() {
        let mut content = ClaimContent {
            nonce: [1; NONCE_LEN],
            object_id: None,
            value: Some("1969".into()),
            statement: None,
            source_ref: None,
        };
        assert!(content.validate().is_ok());
        assert!(content.hash() != [0; 32]);
        content.object_id = Some(Uuid::now_v7());
        assert!(content.validate().is_err(), "оба значения");
        content.value = None;
        assert!(content.validate().is_ok(), "только объект");
        content.object_id = None;
        assert!(content.validate().is_err(), "ни одного");
    }

    #[test]
    fn claim_dedup_is_case_and_space_insensitive() {
        let subject = Uuid::now_v7();
        let predicate = Key::new("discovered-in").unwrap();
        let a = claim_dedup_hash(subject, &predicate, None, Some("  В  1969 "));
        let b = claim_dedup_hash(subject, &predicate, None, Some("в 1969"));
        assert_eq!(a, b);
        let other = claim_dedup_hash(subject, &predicate, None, Some("в 1970"));
        assert_ne!(a, other);
    }

    #[test]
    fn experience_hash_and_validation() {
        let content = ExperienceContent {
            nonce: [9; NONCE_LEN],
            situation: "развёртывание\nвеб-чата".into(),
            action: "docker compose up".into(),
            lesson: "проверять конфигурацию".into(),
            applies_to: vec![Key::new("deployment").unwrap()],
            domain: Some(Key::new("infrastructure").unwrap()),
        };
        assert!(content.validate().is_ok());
        assert_eq!(content.hash(), content.clone().hash());
        let mut c = content.clone();
        c.situation = " ".into();
        assert!(c.validate().is_err());
        let mut c = content;
        c.applies_to = vec![Key::new("deployment").unwrap(); MAX_APPLIES_TO + 1];
        assert!(c.validate().is_err());
    }

    #[test]
    fn claim_meta_is_validated() {
        let predicate = Key::new("capital").unwrap();
        let mut meta = ClaimMeta {
            claim_id: Uuid::now_v7(),
            subject_id: Uuid::now_v7(),
            predicate,
            source: Source::Model,
            basis: Basis::Generated,
            confidence: Some(40),
            sensitivity: Sensitivity::Normal,
            valid_from_ms: None,
            valid_until_ms: None,
            supersedes: None,
            evidence: vec![],
            content_hash: "0".repeat(64),
        };
        assert!(meta.validate().is_ok());
        meta.basis = Basis::Confirmed;
        assert!(meta.validate().is_err(), "вывод модели подтверждён");
        meta.basis = Basis::Hypothesis;
        meta.valid_until_ms = Some(10);
        assert!(meta.validate().is_err(), "срок окончания без начала");
        meta.valid_from_ms = Some(20);
        assert!(meta.validate().is_err(), "окончание раньше начала");
        meta.valid_from_ms = Some(10);
        assert!(meta.validate().is_ok());
        meta.confidence = Some(101);
        assert!(meta.validate().is_err());
        meta.confidence = None;
        meta.evidence = vec![Uuid::now_v7(); MAX_EVIDENCE + 1];
        assert!(meta.validate().is_err());
        meta.evidence = vec![Uuid::now_v7(), Uuid::now_v7()];
        let repeated = meta.evidence[0];
        meta.evidence = vec![repeated, repeated];
        assert!(meta.validate().is_err(), "повторы");
    }

    #[test]
    fn relation_is_validated() {
        let entity = Uuid::now_v7();
        let mut relation = Relation {
            relation_id: Uuid::now_v7(),
            from: entity,
            to: Uuid::now_v7(),
            relation_type: RelationType::Uses,
            source: Source::Owner,
            basis: Basis::Confirmed,
            confidence: None,
            evidence: vec![],
        };
        assert!(relation.validate().is_ok());
        relation.to = entity;
        assert!(relation.validate().is_err());
        assert_eq!(RelationType::parse("part-of"), Ok(RelationType::PartOf));
        assert!(RelationType::parse("kills").is_err());
    }
}
