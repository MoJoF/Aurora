//! Элементы личности и профиль (`PERSONALITY_V1.md` §2).
//!
//! Временных состояний (настроение, эмоции) здесь нет и быть не может: других видов, кроме перечисленных
//! в [`Kind`], модель не принимает.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

/// Наибольшее число действующих элементов одного вида.
pub const MAX_ELEMENTS_PER_KIND: usize = 200;
/// Наибольшая длина ключа элемента, байт (`[a-z0-9-]`).
pub const MAX_KEY_LEN: usize = 64;
/// Наибольшая длина названия или предмета, символов.
pub const MAX_NAME_CHARS: usize = 100;
/// Наибольшая длина описания, формулировки или контекста, символов.
pub const MAX_TEXT_CHARS: usize = 1000;
/// Наибольшая длина оснований убеждения, символов.
pub const MAX_BASIS_CHARS: usize = 2000;
/// Единственный собеседник, с которым в версии 1 задана основа отношений.
pub const OWNER: &str = "owner";

/// Вид элемента личности.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    Trait,
    Value,
    Belief,
    Interest,
    Preference,
    Habit,
    Relationship,
}

impl Kind {
    /// Все виды в порядке вывода.
    pub const ALL: [Self; 7] = [
        Self::Trait,
        Self::Value,
        Self::Belief,
        Self::Interest,
        Self::Preference,
        Self::Habit,
        Self::Relationship,
    ];

    /// Имя вида в JSON.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Trait => "trait",
            Self::Value => "value",
            Self::Belief => "belief",
            Self::Interest => "interest",
            Self::Preference => "preference",
            Self::Habit => "habit",
            Self::Relationship => "relationship",
        }
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Ключ элемента: `[a-z0-9-]`, 1–64 символа, без `-` в начале и в конце.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ElementKey(String);

impl ElementKey {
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

impl TryFrom<String> for ElementKey {
    type Error = String;
    fn try_from(value: String) -> Result<Self, String> {
        Self::new(value)
    }
}

impl From<ElementKey> for String {
    fn from(key: ElementKey) -> String {
        key.0
    }
}

impl fmt::Display for ElementKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Значение по шкале 0–100 (сила, уровень, уверенность). 25 — низкая, 50 — умеренная, 75 — высокая,
/// 90 — очень высокая.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "u8", into = "u8")]
pub struct Level(u8);

impl Level {
    /// Наибольшее значение.
    pub const MAX: u8 = 100;

    /// Проверяет и создаёт значение.
    ///
    /// # Errors
    /// Текст ошибки, если значение больше 100.
    pub fn new(value: u8) -> Result<Self, String> {
        if value <= Self::MAX {
            Ok(Self(value))
        } else {
            Err(format!("значение {value} вне шкалы 0–{}", Self::MAX))
        }
    }

    /// Значение.
    #[must_use]
    pub fn get(self) -> u8 {
        self.0
    }
}

impl TryFrom<u8> for Level {
    type Error = String;
    fn try_from(value: u8) -> Result<Self, String> {
        Self::new(value)
    }
}

impl From<Level> for u8 {
    fn from(level: Level) -> u8 {
        level.0
    }
}

/// Устойчивость черты: насколько медленно она может меняться по решению Авроры.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Stability {
    Low,
    Medium,
    High,
}

/// Тип убеждения (`PERSONALITY.md` §7). Факты — не убеждения: они относятся к памяти и знаниям.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BeliefType {
    Opinion,
    Hypothesis,
    ValueJudgement,
}

/// Состояние интереса или привычки: действующий или временно оставленный.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Activity {
    Active,
    Dormant,
}

/// Полярность: предпочтение или антипатия.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Polarity {
    Like,
    Dislike,
}

/// Основа отношений (ADR-0017): дружба, без романтического сценария и без отношений «хозяин — подчинённый».
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RelationshipBasis {
    Friend,
}

/// Элемент личности.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Element {
    /// Черта характера.
    Trait {
        key: ElementKey,
        name: String,
        description: String,
        strength: Level,
        stability: Stability,
    },
    /// Ценность.
    Value {
        key: ElementKey,
        name: String,
        description: String,
    },
    /// Убеждение или мнение.
    Belief {
        key: ElementKey,
        statement: String,
        belief_type: BeliefType,
        confidence: Level,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        basis: Option<String>,
    },
    /// Интерес.
    Interest {
        key: ElementKey,
        name: String,
        description: String,
        level: Level,
        status: Activity,
    },
    /// Предпочтение или антипатия.
    Preference {
        key: ElementKey,
        subject: String,
        polarity: Polarity,
        strength: Level,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context: Option<String>,
    },
    /// Привычка.
    Habit {
        key: ElementKey,
        description: String,
        status: Activity,
    },
    /// Основа отношений с собеседником. В версии 1 — только с владельцем (ключ `owner`).
    Relationship {
        key: ElementKey,
        basis: RelationshipBasis,
        description: String,
    },
}

fn check_text(field: &str, text: &str, min: usize, max: usize) -> Result<(), String> {
    let chars = text.chars().count();
    if chars < min || chars > max {
        return Err(if min == 0 {
            format!("`{field}` длиннее {max} символов")
        } else {
            format!("`{field}`: {min}–{max} символов")
        });
    }
    if min > 0 && text.trim().is_empty() {
        return Err(format!("`{field}` пусто"));
    }
    if text.chars().any(char::is_control) {
        return Err(format!("`{field}` содержит управляющие символы"));
    }
    Ok(())
}

fn check_optional(field: &str, text: Option<&String>, max: usize) -> Result<(), String> {
    text.map_or(Ok(()), |t| check_text(field, t, 1, max))
}

impl Element {
    /// Вид элемента.
    #[must_use]
    pub fn kind(&self) -> Kind {
        match self {
            Self::Trait { .. } => Kind::Trait,
            Self::Value { .. } => Kind::Value,
            Self::Belief { .. } => Kind::Belief,
            Self::Interest { .. } => Kind::Interest,
            Self::Preference { .. } => Kind::Preference,
            Self::Habit { .. } => Kind::Habit,
            Self::Relationship { .. } => Kind::Relationship,
        }
    }

    /// Ключ элемента.
    #[must_use]
    pub fn key(&self) -> &ElementKey {
        match self {
            Self::Trait { key, .. }
            | Self::Value { key, .. }
            | Self::Belief { key, .. }
            | Self::Interest { key, .. }
            | Self::Preference { key, .. }
            | Self::Habit { key, .. }
            | Self::Relationship { key, .. } => key,
        }
    }

    /// Проверяет длины текстов и ограничения версии 1. Ключ и шкала проверяются при разборе.
    ///
    /// # Errors
    /// Текст нарушения.
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::Trait {
                name, description, ..
            }
            | Self::Value {
                name, description, ..
            }
            | Self::Interest {
                name, description, ..
            } => {
                check_text("name", name, 1, MAX_NAME_CHARS)?;
                check_text("description", description, 0, MAX_TEXT_CHARS)
            }
            Self::Belief {
                statement, basis, ..
            } => {
                check_text("statement", statement, 1, MAX_TEXT_CHARS)?;
                check_optional("basis", basis.as_ref(), MAX_BASIS_CHARS)
            }
            Self::Preference {
                subject, context, ..
            } => {
                check_text("subject", subject, 1, MAX_NAME_CHARS)?;
                check_optional("context", context.as_ref(), MAX_TEXT_CHARS)
            }
            Self::Habit { description, .. } => {
                check_text("description", description, 1, MAX_TEXT_CHARS)
            }
            Self::Relationship {
                key, description, ..
            } => {
                if key.as_str() != OWNER {
                    return Err(format!(
                        "в версии 1 основа отношений задаётся только с владельцем (ключ `{OWNER}`)"
                    ));
                }
                check_text("description", description, 0, MAX_TEXT_CHARS)
            }
        }
    }
}

/// Текущий профиль личности: действующие элементы. Собирается из истории (`crate::verify`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Profile {
    elements: BTreeMap<(Kind, ElementKey), Element>,
    /// Время последнего изменения силы черты по решению Авроры, мс Unix (правило постепенности).
    aurora_trait_changes: BTreeMap<ElementKey, i64>,
}

impl Profile {
    /// Действующий элемент.
    #[must_use]
    pub fn get(&self, kind: Kind, key: &ElementKey) -> Option<&Element> {
        self.elements.get(&(kind, key.clone()))
    }

    /// Действующие элементы: по видам в порядке [`Kind::ALL`], внутри вида — по ключу.
    pub fn elements(&self) -> impl Iterator<Item = &Element> {
        self.elements.values()
    }

    /// Число действующих элементов вида.
    #[must_use]
    pub fn count(&self, kind: Kind) -> usize {
        self.elements.keys().filter(|(k, _)| *k == kind).count()
    }

    /// Профиль пуст.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.elements.is_empty()
    }

    pub(crate) fn insert(&mut self, element: Element) {
        self.elements
            .insert((element.kind(), element.key().clone()), element);
    }

    pub(crate) fn remove(&mut self, kind: Kind, key: &ElementKey) {
        self.elements.remove(&(kind, key.clone()));
    }

    pub(crate) fn last_aurora_trait_change(&self, key: &ElementKey) -> Option<i64> {
        self.aurora_trait_changes.get(key).copied()
    }

    pub(crate) fn note_aurora_trait_change(&mut self, key: &ElementKey, at_ms: i64) {
        self.aurora_trait_changes.insert(key.clone(), at_ms);
    }
}

/// Начальный профиль из файла (`personality/profiles/initial.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InitialProfile {
    pub elements: Vec<Element>,
}

/// Начальный профиль, утверждённый владельцем (ADR-0017), встроенный в программу.
pub const INITIAL_PROFILE: &str = include_str!("../profiles/initial.json");

impl InitialProfile {
    /// Разбирает файл профиля. Правила (уникальность, пределы) проверяются при создании профиля.
    ///
    /// # Errors
    /// Ошибка разбора JSON.
    pub fn parse(text: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(text)
    }

    /// Встроенный начальный профиль.
    ///
    /// # Errors
    /// Ошибка разбора (проверяется тестом, на практике не возникает).
    pub fn builtin() -> Result<Self, serde_json::Error> {
        Self::parse(INITIAL_PROFILE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_validated() {
        for good in ["a", "curiosity", "self-confidence", "x1"] {
            assert!(ElementKey::new(good).is_ok(), "{good}");
        }
        for bad in ["", "-a", "a-", "A", "a_b", "а", &"a".repeat(65)] {
            assert!(ElementKey::new(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn levels_are_on_scale() {
        assert!(Level::new(100).is_ok());
        assert!(Level::new(101).is_err());
        assert!(serde_json::from_str::<Level>("101").is_err());
        assert!(serde_json::from_str::<Level>("-1").is_err());
    }

    #[test]
    fn elements_reject_unknown_kinds_and_fields() {
        let ok =
            r#"{"kind":"habit","key":"notes","description":"Вести заметки","status":"active"}"#;
        assert!(serde_json::from_str::<Element>(ok).is_ok());
        let extra = ok.replace(r#""status""#, r#""mood":"x","status""#);
        assert!(serde_json::from_str::<Element>(&extra).is_err());
        // Временное состояние не может стать элементом личности.
        let mood = r#"{"kind":"mood","key":"calm","description":"x","status":"active"}"#;
        assert!(serde_json::from_str::<Element>(mood).is_err());
    }

    #[test]
    fn texts_are_validated() {
        let habit = |d: &str| Element::Habit {
            key: ElementKey::new("h").unwrap(),
            description: d.into(),
            status: Activity::Active,
        };
        assert!(habit("Читать").validate().is_ok());
        for bad in ["", " ", "a\nb"] {
            assert!(habit(bad).validate().is_err(), "{bad:?}");
        }
        assert!(habit(&"я".repeat(MAX_TEXT_CHARS)).validate().is_ok());
        assert!(habit(&"я".repeat(MAX_TEXT_CHARS + 1)).validate().is_err());
        let relationship = |key: &str| Element::Relationship {
            key: ElementKey::new(key).unwrap(),
            basis: RelationshipBasis::Friend,
            description: String::new(),
        };
        assert!(relationship(OWNER).validate().is_ok());
        assert!(relationship("someone").validate().is_err());
    }

    #[test]
    fn builtin_profile_matches_owner_decision() {
        let profile = InitialProfile::builtin().unwrap();
        for element in &profile.elements {
            element.validate().unwrap();
        }
        let count = |kind| profile.elements.iter().filter(|e| e.kind() == kind).count();
        assert_eq!(count(Kind::Trait), 16);
        assert_eq!(count(Kind::Value), 9);
        assert_eq!(count(Kind::Relationship), 1);
        // Увлечения выбирает сама Аврора (ADR-0017): начальных интересов, предпочтений, убеждений,
        // привычек нет.
        for kind in [Kind::Interest, Kind::Preference, Kind::Belief, Kind::Habit] {
            assert_eq!(count(kind), 0, "{kind}");
        }
        let strength = |key: &str| {
            profile
                .elements
                .iter()
                .find_map(|e| match e {
                    Element::Trait {
                        key: k, strength, ..
                    } if k.as_str() == key => Some(strength.get()),
                    _ => None,
                })
                .unwrap()
        };
        // Выбор владельца (PERSONALITY_V1.md §3.1).
        for (key, value) in [
            ("independence", 75),
            ("initiative", 75),
            ("curiosity", 75),
            ("emotional-expressiveness", 25),
            ("humor", 50),
            ("candor", 75),
        ] {
            assert_eq!(strength(key), value, "{key}");
        }
        assert!(profile.elements.iter().any(|e| matches!(
            e,
            Element::Relationship { key, basis: RelationshipBasis::Friend, .. } if key.as_str() == OWNER
        )));
    }
}
