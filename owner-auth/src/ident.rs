//! Идентификаторы ключа и узла.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Ошибка идентификатора.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("некорректный идентификатор {value:?}: {reason}")]
pub struct IdError {
    value: String,
    reason: &'static str,
}

const MAX_ID_LEN: usize = 64;

/// Проверяет общие правила: 1–64 символа, `[a-z0-9]` в начале, далее `[a-z0-9._-]`.
fn validate(value: &str) -> Result<(), IdError> {
    let fail = |reason| {
        Err(IdError {
            value: value.chars().take(MAX_ID_LEN + 1).collect(),
            reason,
        })
    };
    if value.is_empty() {
        return fail("пустое значение");
    }
    if value.len() > MAX_ID_LEN {
        return fail("длиннее 64 символов");
    }
    let mut chars = value.chars();
    if !chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    {
        return fail("должен начинаться со строчной латинской буквы или цифры");
    }
    if !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
    {
        return fail("допустимы только a-z, 0-9, '.', '_', '-'");
    }
    Ok(())
}

macro_rules! identifier {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            /// Создаёт идентификатор после проверки.
            ///
            /// # Errors
            /// [`IdError`], если значение нарушает правила идентификатора.
            pub fn new(value: impl Into<String>) -> Result<Self, IdError> {
                let value = value.into();
                validate(&value)?;
                Ok(Self(value))
            }

            /// Строковое значение.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl TryFrom<String> for $name {
            type Error = IdError;
            fn try_from(value: String) -> Result<Self, IdError> {
                Self::new(value)
            }
        }

        impl From<$name> for String {
            fn from(id: $name) -> String {
                id.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

identifier!(
    /// Идентификатор ключа владельца (например, `owner-2026`).
    KeyId
);
identifier!(
    /// Идентификатор узла (сервера) Авроры (например, `aurora-vps-1`).
    NodeId
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_valid_identifiers() {
        for value in ["a", "owner-2026", "aurora-vps-1", "k.1_x", "9"] {
            assert!(KeyId::new(value).is_ok(), "{value}");
        }
    }

    #[test]
    fn rejects_invalid_identifiers() {
        let long = "a".repeat(65);
        for value in ["", "Owner", "-a", ".a", "a b", "ключ", "a/b", long.as_str()] {
            assert!(NodeId::new(value).is_err(), "{value}");
        }
    }

    #[test]
    fn deserialization_validates() {
        assert!(serde_json::from_str::<KeyId>("\"ok-1\"").is_ok());
        assert!(serde_json::from_str::<KeyId>("\"BAD\"").is_err());
    }
}
