//! Воспоминания, их содержание и сведения о записи (`MEMORY_V1.md` §2–3, §5).

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use uuid::Uuid;

/// Префикс хеша содержания (`MEMORY_V1.md` §4.1).
const CONTENT_DOMAIN: &[u8] = b"aurora-memory-content-v1\n";
/// Префикс ключа дубликата (§6.1).
const DEDUP_DOMAIN: &[u8] = b"aurora-memory-dedup-v1\n";

pub const MAX_SUMMARY_CHARS: usize = 500;
pub const MAX_DETAILS_CHARS: usize = 8000;
pub const MAX_VALUE_CHARS: usize = 500;
pub const MAX_SOURCE_REF_CHARS: usize = 500;
pub const MAX_PARTICIPANTS: usize = 20;
pub const MAX_SOURCES: usize = 100;
const MAX_KEY_LEN: usize = 64;
/// Длина `nonce` содержания, байт.
pub const NONCE_LEN: usize = 16;
/// Важность по умолчанию.
pub const DEFAULT_IMPORTANCE: u8 = 50;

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
    /// Вид воспоминания (`MEMORY_V1.md` §2).
    Kind {
        /// Конкретное событие.
        Episode => "episode",
        /// Обобщённое сведение.
        Fact => "fact",
        /// Обобщение нескольких воспоминаний.
        Summary => "summary",
    }
);

text_enum!(
    /// Состояние воспоминания (§5).
    Status {
        Active => "active",
        Archived => "archived",
        Forgotten => "forgotten",
        Superseded => "superseded",
        Erased => "erased",
    }
);

text_enum!(
    /// Происхождение (§2.2).
    Source {
        Owner => "owner",
        Aurora => "aurora",
        Model => "model",
        External => "external",
        Consolidation => "consolidation",
    }
);

text_enum!(
    /// Достоверность: подтверждённое отличается от предположений (§2.2, `CLAUDE.md` §4.7).
    Basis {
        Confirmed => "confirmed",
        Reported => "reported",
        Inferred => "inferred",
        Hypothesis => "hypothesis",
        Generated => "generated",
    }
);

text_enum!(
    /// Чувствительность (§2.2).
    Sensitivity {
        Normal => "normal",
        Personal => "personal",
    }
);

text_enum!(
    /// Тип связи (§3).
    LinkType {
        RelatedTo => "related-to",
        Follows => "follows",
        Caused => "caused",
        PartOf => "part-of",
        Supports => "supports",
        Contradicts => "contradicts",
        BasedOn => "based-on",
    }
);

/// Ключ субъекта, свойства или участника: `[a-z0-9-]`, 1–64 символа, без `-` в начале и в конце.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Key(String);

impl Key {
    /// Проверяет и создаёт ключ.
    ///
    /// # Errors
    /// Текст ошибки, если ключ не соответствует формату.
    pub fn new(text: impl Into<String>) -> Result<Self, String> {
        let text = text.into();
        let valid = (1..=MAX_KEY_LEN).contains(&text.len())
            && text
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && !text.starts_with('-')
            && !text.ends_with('-');
        if valid {
            Ok(Self(text))
        } else {
            Err(format!(
                "ключ `{text}`: допустимы a–z, 0–9 и `-` (не в начале и не в конце), 1–{MAX_KEY_LEN} символов"
            ))
        }
    }

    /// Текст ключа.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Key {
    type Error = String;
    fn try_from(value: String) -> Result<Self, String> {
        Self::new(value)
    }
}

impl From<Key> for String {
    fn from(key: Key) -> String {
        key.0
    }
}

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

/// Содержание воспоминания (§2.1): то, что стирается. В хеш входит `nonce`, поэтому по хешу стёртого
/// содержания нельзя подобрать текст.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Content {
    pub nonce: [u8; NONCE_LEN],
    pub summary: String,
    pub details: String,
    pub subject: Option<Key>,
    pub attribute: Option<Key>,
    pub value: Option<String>,
    pub participants: Vec<Key>,
    pub source_ref: Option<String>,
}

/// Представление содержания для хеширования: порядок полей фиксирован.
#[derive(Serialize)]
struct ContentView<'a> {
    nonce: String,
    summary: &'a str,
    details: &'a str,
    subject: Option<&'a str>,
    attribute: Option<&'a str>,
    value: Option<&'a str>,
    participants: Vec<&'a str>,
    source_ref: Option<&'a str>,
}

/// Нормализованное содержание для ключа дубликата.
#[derive(Serialize)]
struct DedupView<'a> {
    kind: &'static str,
    summary: String,
    details: &'a str,
    subject: Option<&'a str>,
    attribute: Option<&'a str>,
    value: Option<&'a str>,
    participants: Vec<&'a str>,
}

fn sha256(domain: &[u8], bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update(bytes);
    hasher.finalize().into()
}

impl Content {
    /// Случайное значение `nonce`.
    ///
    /// # Errors
    /// Источник случайных чисел недоступен.
    pub fn random_nonce() -> Result<[u8; NONCE_LEN], String> {
        let mut nonce = [0u8; NONCE_LEN];
        getrandom::fill(&mut nonce).map_err(|e| format!("случайные байты: {e}"))?;
        Ok(nonce)
    }

    /// Проверяет поля (§2.1).
    ///
    /// # Errors
    /// Текст первой найденной ошибки.
    pub fn validate(&self) -> Result<(), String> {
        check_text("summary", &self.summary, 1, MAX_SUMMARY_CHARS, false)?;
        check_text("details", &self.details, 0, MAX_DETAILS_CHARS, true)?;
        if self.subject.is_some() != self.attribute.is_some() {
            return Err("subject и attribute задаются вместе".into());
        }
        if let Some(value) = &self.value {
            if self.subject.is_none() {
                return Err("value — только вместе с subject и attribute".into());
            }
            check_text("value", value, 0, MAX_VALUE_CHARS, false)?;
        }
        if self.participants.len() > MAX_PARTICIPANTS {
            return Err(format!("participants: не больше {MAX_PARTICIPANTS}"));
        }
        let mut seen = self.participants.clone();
        seen.sort();
        seen.dedup();
        if seen.len() != self.participants.len() {
            return Err("participants: повторы".into());
        }
        if let Some(source_ref) = &self.source_ref {
            check_text("source_ref", source_ref, 1, MAX_SOURCE_REF_CHARS, false)?;
        }
        Ok(())
    }

    /// Точные байты, которые хешируются.
    #[must_use]
    pub fn canonical_bytes(&self) -> Vec<u8> {
        let view = ContentView {
            nonce: aurora_identity::event::hex(&self.nonce),
            summary: &self.summary,
            details: &self.details,
            subject: self.subject.as_ref().map(Key::as_str),
            attribute: self.attribute.as_ref().map(Key::as_str),
            value: self.value.as_deref(),
            participants: self.participants.iter().map(Key::as_str).collect(),
            source_ref: self.source_ref.as_deref(),
        };
        // Сериализация структуры из строк не завершается ошибкой.
        serde_json::to_vec(&view).unwrap_or_default()
    }

    /// Хеш содержания (§4.1).
    #[must_use]
    pub fn hash(&self) -> [u8; 32] {
        sha256(CONTENT_DOMAIN, &self.canonical_bytes())
    }

    /// Ключ дубликата для вида `kind` (§6.1): регистр и пробелы краткого описания не учитываются.
    #[must_use]
    pub fn dedup_hash(&self, kind: Kind) -> [u8; 32] {
        let summary = self
            .summary
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        let mut participants: Vec<&str> = self.participants.iter().map(Key::as_str).collect();
        participants.sort_unstable();
        let view = DedupView {
            kind: kind.as_str(),
            summary,
            details: &self.details,
            subject: self.subject.as_ref().map(Key::as_str),
            attribute: self.attribute.as_ref().map(Key::as_str),
            value: self.value.as_deref(),
            participants,
        };
        sha256(DEDUP_DOMAIN, &serde_json::to_vec(&view).unwrap_or_default())
    }
}

/// Сведения о записи (§2.2): входят в подписанное событие и не стираются.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordMeta {
    pub record_id: Uuid,
    pub kind: Kind,
    pub source: Source,
    pub basis: Basis,
    pub confidence: Option<u8>,
    pub importance: u8,
    pub sensitivity: Sensitivity,
    pub occurred_at_ms: Option<i64>,
    pub ended_at_ms: Option<i64>,
    pub supersedes: Option<Uuid>,
    pub sources: Vec<Uuid>,
    /// Хеш содержания (hex).
    pub content_hash: String,
}

impl RecordMeta {
    /// Проверяет сведения сами по себе (без состояния памяти).
    ///
    /// # Errors
    /// Текст первой найденной ошибки.
    pub fn validate(&self) -> Result<(), String> {
        if self.confidence.is_some_and(|c| c > 100) {
            return Err("confidence: от 0 до 100".into());
        }
        if self.importance > 100 {
            return Err("importance: от 0 до 100".into());
        }
        if (self.kind == Kind::Episode) != self.occurred_at_ms.is_some() {
            return Err("occurred_at задаётся у эпизода и только у него".into());
        }
        if let Some(ended) = self.ended_at_ms
            && self.occurred_at_ms.is_none_or(|start| ended < start)
        {
            return Err("ended_at не раньше occurred_at".into());
        }
        let summary = self.kind == Kind::Summary;
        if summary != (1..=MAX_SOURCES).contains(&self.sources.len()) {
            return Err(format!(
                "sources: у обобщения от 1 до {MAX_SOURCES}, у других видов нет"
            ));
        }
        if summary != (self.source == Source::Consolidation) {
            return Err("source = consolidation у обобщения и только у него".into());
        }
        if self.source == Source::Model && self.basis == Basis::Confirmed {
            return Err("вывод модели не может быть записан как подтверждённый".into());
        }
        let mut sources = self.sources.clone();
        sources.sort_unstable();
        sources.dedup();
        if sources.len() != self.sources.len() || sources.contains(&self.record_id) {
            return Err("sources: повторы или ссылка на себя".into());
        }
        if self.supersedes == Some(self.record_id) {
            return Err("воспоминание не может заменять само себя".into());
        }
        if self.content_hash.len() != 64
            || !self
                .content_hash
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err("content_hash: 64 шестнадцатеричных символа".into());
        }
        Ok(())
    }
}

/// Воспоминание: сведения, состояние и содержание (если не стёрто).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Memory {
    pub meta: RecordMeta,
    /// Номер события записи.
    pub recorded_seq: i64,
    pub recorded_at_ms: i64,
    pub status: Status,
    pub content: Option<Content>,
}

impl Memory {
    /// Ключ дубликата, если содержание есть.
    #[must_use]
    pub fn dedup_hash(&self) -> Option<[u8; 32]> {
        self.content.as_ref().map(|c| c.dedup_hash(self.meta.kind))
    }

    /// Время для поиска и сортировки: начало эпизода или время записи.
    #[must_use]
    pub fn at_ms(&self) -> i64 {
        self.meta.occurred_at_ms.unwrap_or(self.recorded_at_ms)
    }
}

/// Связь (§3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Link {
    pub link_id: Uuid,
    pub from: Uuid,
    pub to: Uuid,
    pub link_type: LinkType,
}

/// Новое воспоминание от владельца или Авроры (JSON команды `remember`, §10).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewMemory {
    pub kind: Kind,
    pub summary: String,
    #[serde(default)]
    pub details: String,
    pub subject: Option<Key>,
    pub attribute: Option<Key>,
    pub value: Option<String>,
    #[serde(default)]
    pub participants: Vec<Key>,
    pub source_ref: Option<String>,
    /// По умолчанию: `consolidation` у обобщения, иначе — по инициатору (`owner` или `aurora`).
    pub source: Option<Source>,
    pub basis: Basis,
    pub confidence: Option<u8>,
    pub importance: Option<u8>,
    pub sensitivity: Option<Sensitivity>,
    /// `ГГГГ-ММ-ДД` или `ГГГГ-ММ-ДДTЧЧ:ММ:ССZ`.
    pub occurred_at: Option<String>,
    pub ended_at: Option<String>,
    pub supersedes: Option<Uuid>,
    #[serde(default)]
    pub sources: Vec<Uuid>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn content() -> Content {
        Content {
            nonce: [7; NONCE_LEN],
            summary: "Владелец любит  джаз".into(),
            details: String::new(),
            subject: Some(Key::new("owner").unwrap()),
            attribute: Some(Key::new("favorite-music").unwrap()),
            value: Some("джаз".into()),
            participants: vec![Key::new("owner").unwrap()],
            source_ref: None,
        }
    }

    #[test]
    fn content_hash_depends_on_nonce_dedup_does_not() {
        let a = content();
        let mut b = a.clone();
        b.nonce = [8; NONCE_LEN];
        assert_ne!(a.hash(), b.hash());
        assert_eq!(a.dedup_hash(Kind::Fact), b.dedup_hash(Kind::Fact));
        b.summary = "владелец   ЛЮБИТ джаз ".into();
        assert_eq!(a.dedup_hash(Kind::Fact), b.dedup_hash(Kind::Fact));
        assert_ne!(a.dedup_hash(Kind::Fact), a.dedup_hash(Kind::Episode));
        b.value = Some("рок".into());
        assert_ne!(a.dedup_hash(Kind::Fact), b.dedup_hash(Kind::Fact));
    }

    #[test]
    fn canonical_bytes_are_stable() {
        let text = String::from_utf8(content().canonical_bytes()).unwrap();
        assert_eq!(
            text,
            "{\"nonce\":\"07070707070707070707070707070707\",\"summary\":\"Владелец любит  джаз\",\
             \"details\":\"\",\"subject\":\"owner\",\"attribute\":\"favorite-music\",\"value\":\"джаз\",\
             \"participants\":[\"owner\"],\"source_ref\":null}"
        );
    }

    #[test]
    fn content_is_validated() {
        assert!(content().validate().is_ok());
        let mut c = content();
        c.attribute = None;
        assert!(c.validate().is_err());
        let mut c = content();
        c.subject = None;
        c.attribute = None;
        assert!(c.validate().is_err(), "value без свойства");
        let mut c = content();
        c.summary = " ".into();
        assert!(c.validate().is_err());
        let mut c = content();
        c.summary = "а\nб".into();
        assert!(c.validate().is_err());
        let mut c = content();
        c.details = "строка\nстрока".into();
        assert!(c.validate().is_ok());
        c.details = "x".repeat(MAX_DETAILS_CHARS + 1);
        assert!(c.validate().is_err());
        let mut c = content();
        c.participants.push(Key::new("owner").unwrap());
        assert!(c.validate().is_err());
        assert!(Key::new("Owner").is_err());
        assert!(Key::new("-owner").is_err());
    }

    fn meta() -> RecordMeta {
        RecordMeta {
            record_id: Uuid::now_v7(),
            kind: Kind::Fact,
            source: Source::Owner,
            basis: Basis::Reported,
            confidence: None,
            importance: 50,
            sensitivity: Sensitivity::Personal,
            occurred_at_ms: None,
            ended_at_ms: None,
            supersedes: None,
            sources: vec![],
            content_hash: "0".repeat(64),
        }
    }

    #[test]
    fn meta_is_validated() {
        assert!(meta().validate().is_ok());
        let mut m = meta();
        m.kind = Kind::Episode;
        assert!(m.validate().is_err(), "эпизод без времени");
        m.occurred_at_ms = Some(10);
        assert!(m.validate().is_ok());
        m.ended_at_ms = Some(9);
        assert!(m.validate().is_err());
        let mut m = meta();
        m.occurred_at_ms = Some(10);
        assert!(m.validate().is_err(), "время у знания");
        let mut m = meta();
        m.source = Source::Model;
        m.basis = Basis::Confirmed;
        assert!(m.validate().is_err());
        let mut m = meta();
        m.kind = Kind::Summary;
        assert!(m.validate().is_err(), "обобщение без источников");
        m.sources = vec![Uuid::now_v7()];
        assert!(m.validate().is_err(), "обобщение не из консолидации");
        m.source = Source::Consolidation;
        assert!(m.validate().is_ok());
        m.sources.push(m.record_id);
        assert!(m.validate().is_err());
        let mut m = meta();
        m.source = Source::Consolidation;
        assert!(m.validate().is_err());
        let mut m = meta();
        m.importance = 101;
        assert!(m.validate().is_err());
        let mut m = meta();
        m.supersedes = Some(m.record_id);
        assert!(m.validate().is_err());
        let mut m = meta();
        m.content_hash = "A".repeat(64);
        assert!(m.validate().is_err());
    }

    #[test]
    fn enum_names_match_database() {
        assert_eq!(LinkType::parse("part-of"), Ok(LinkType::PartOf));
        assert!(Status::parse("deleted").is_err());
        assert_eq!(
            serde_json::to_string(&Basis::Hypothesis).unwrap(),
            "\"hypothesis\""
        );
    }
}
