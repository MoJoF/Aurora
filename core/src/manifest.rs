//! Манифест компонента — сведения, которые хранит Module Registry
//! (`CORE_ARCHITECTURE.md` §7.1, §7.3).
//!
//! Реализованы поля, по которым нет открытых вопросов: идентификатор, версия,
//! назначение, обязательные зависимости. Текущее состояние хранит ядро, а не манифест.
//!
//! TBD (решения нет, `CORE_ARCHITECTURE.md` §25, `MODULES.md` §21): тип компонента,
//! интерфейсы, необходимые разрешения (PHASE-03), параметры запуска, сведения о
//! совместимости и модель версионирования. Версия пока только хранится и проверяется
//! на формат `MAJOR.MINOR.PATCH`; правила совместимости по ней не применяются.

use std::fmt;
use std::str::FromStr;

use crate::component::ComponentId;

/// Максимальная длина описания назначения (в символах).
const MAX_DESCRIPTION_CHARS: usize = 256;

/// Версия компонента `MAJOR.MINOR.PATCH`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl Version {
    pub const fn new(major: u32, minor: u32, patch: u32) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

impl FromStr for Version {
    type Err = ManifestError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let invalid = || ManifestError::InvalidVersion(s.to_owned());
        let mut parts = s.split('.');
        let mut next = || -> Result<u32, ManifestError> {
            let part = parts.next().ok_or_else(invalid)?;
            // Без знаков, пробелов и ведущих нулей: у одной версии одна запись.
            if part.is_empty()
                || !part.bytes().all(|b| b.is_ascii_digit())
                || (part.len() > 1 && part.starts_with('0'))
            {
                return Err(invalid());
            }
            part.parse().map_err(|_| invalid())
        };
        let version = Self::new(next()?, next()?, next()?);
        if parts.next().is_some() {
            return Err(invalid());
        }
        Ok(version)
    }
}

/// Ошибка манифеста.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ManifestError {
    #[error("некорректная версия `{0}`: ожидается MAJOR.MINOR.PATCH")]
    InvalidVersion(String),

    #[error("описание назначения компонента `{component}`: {reason}")]
    InvalidDescription {
        component: ComponentId,
        reason: &'static str,
    },
}

/// Манифест компонента. Неизменяем после создания.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentManifest {
    id: ComponentId,
    version: Version,
    description: String,
    dependencies: Vec<ComponentId>,
}

impl ComponentManifest {
    /// Создаёт манифест без зависимостей.
    ///
    /// `description` — назначение компонента: непустая строка до 256 символов
    /// без управляющих символов (попадает в журналы).
    pub fn new(
        id: ComponentId,
        version: Version,
        description: impl Into<String>,
    ) -> Result<Self, ManifestError> {
        let description = description.into();
        let invalid = |reason| ManifestError::InvalidDescription {
            component: id.clone(),
            reason,
        };
        if description.trim().is_empty() {
            return Err(invalid("не должно быть пустым"));
        }
        if description.chars().count() > MAX_DESCRIPTION_CHARS {
            return Err(invalid("длиннее 256 символов"));
        }
        if description.chars().any(char::is_control) {
            return Err(invalid("содержит управляющие символы"));
        }
        Ok(Self {
            id,
            version,
            description,
            dependencies: Vec::new(),
        })
    }

    /// Задаёт обязательные зависимости. Повторы удаляются с сохранением порядка.
    #[must_use]
    pub fn with_dependencies(
        mut self,
        dependencies: impl IntoIterator<Item = ComponentId>,
    ) -> Self {
        for dep in dependencies {
            if !self.dependencies.contains(&dep) {
                self.dependencies.push(dep);
            }
        }
        self
    }

    pub fn id(&self) -> &ComponentId {
        &self.id
    }

    pub fn version(&self) -> Version {
        self.version
    }

    pub fn description(&self) -> &str {
        &self.description
    }

    /// Обязательные зависимости: запускаются раньше компонента и останавливаются позже.
    pub fn dependencies(&self) -> &[ComponentId] {
        &self.dependencies
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(s: &str) -> ComponentId {
        ComponentId::new(s).unwrap()
    }

    #[test]
    fn version_round_trip() {
        for s in ["0.0.1", "1.2.3", "10.0.4294967295"] {
            assert_eq!(s.parse::<Version>().unwrap().to_string(), s);
        }
    }

    #[test]
    fn invalid_versions() {
        for s in [
            "",
            "1",
            "1.2",
            "1.2.3.4",
            "1.2.x",
            "01.2.3",
            "1.2.-3",
            "+1.2.3",
            " 1.2.3",
            "1..3",
            "1.2.3-beta",
            "4294967296.0.0",
        ] {
            assert!(s.parse::<Version>().is_err(), "{s:?}");
        }
    }

    #[test]
    fn versions_are_ordered_numerically() {
        let v = |s: &str| s.parse::<Version>().unwrap();
        assert!(v("1.10.0") > v("1.9.9"));
        assert!(v("2.0.0") > v("1.99.99"));
    }

    #[test]
    fn valid_manifest() {
        let m =
            ComponentManifest::new(id("memory"), Version::new(0, 1, 0), "Долговременная память")
                .unwrap()
                .with_dependencies([id("storage"), id("events"), id("storage")]);
        assert_eq!(m.id().as_str(), "memory");
        assert_eq!(m.version().to_string(), "0.1.0");
        assert_eq!(m.dependencies(), [id("storage"), id("events")]);
    }

    #[test]
    fn invalid_descriptions() {
        let too_long = "я".repeat(257);
        for d in [
            "",
            "   ",
            "строка\nс переводом",
            "\u{1b}[31mцвет",
            too_long.as_str(),
        ] {
            assert!(
                ComponentManifest::new(id("x"), Version::new(0, 0, 1), d).is_err(),
                "{d:?}"
            );
        }
        let max = "я".repeat(256);
        assert!(ComponentManifest::new(id("x"), Version::new(0, 0, 1), max).is_ok());
    }
}
