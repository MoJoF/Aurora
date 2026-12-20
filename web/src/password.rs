//! Пароль владельца: Argon2id (`COMMUNICATION_V1.md` §7).
//!
//! Параметры — рекомендация OWASP для Argon2id: 19 МиБ памяти, 2 прохода, 1 поток. Это ровно значения
//! `Argon2::default()`, поэтому параметры задаются типом, а не числами: соль (16 случайных байт) библиотека
//! создаёт сама, хеш хранится строкой PHC (`$argon2id$v=19$m=19456,t=2,p=1$…`).

use argon2::Argon2;
use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{PasswordHasher as _, PasswordVerifier as _};

/// Наименьшая длина пароля.
pub const MIN_LEN: usize = 12;
/// Наибольшая длина пароля: защита от подложенного огромного пароля.
pub const MAX_LEN: usize = 1024;

/// Пароль не принят.
#[derive(Debug, thiserror::Error)]
pub enum PasswordError {
    #[error("пароль короче {MIN_LEN} символов")]
    TooShort,
    #[error("пароль длиннее {MAX_LEN} символов")]
    TooLong,
    #[error("пароль не удалось захешировать")]
    Hash,
}

/// Проверяет правила пароля.
///
/// # Errors
/// [`PasswordError::TooShort`] или [`PasswordError::TooLong`].
pub fn check(password: &str) -> Result<(), PasswordError> {
    if password.chars().count() < MIN_LEN {
        return Err(PasswordError::TooShort);
    }
    if password.len() > MAX_LEN {
        return Err(PasswordError::TooLong);
    }
    Ok(())
}

/// Хеш пароля в формате PHC.
///
/// # Errors
/// [`PasswordError`] — пароль не проходит правила или хеширование не удалось.
pub fn hash(password: &str) -> Result<String, PasswordError> {
    check(password)?;
    let hash = Argon2::default()
        .hash_password(password.as_bytes())
        .map_err(|_| PasswordError::Hash)?;
    Ok(hash.to_string())
}

/// Проверяет пароль по сохранённому хешу. Неверный или испорченный хеш — `false`, без ошибки.
#[must_use]
pub fn verify(password_hash: &str, password: &str) -> bool {
    if password.len() > MAX_LEN {
        return false;
    }
    PasswordHash::new(password_hash).is_ok_and(|parsed| {
        Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASSWORD: &str = "правильный-пароль-2026";

    #[test]
    fn hashes_and_verifies() {
        let hash = hash(PASSWORD).expect("хеш");
        assert!(
            hash.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"),
            "{hash}"
        );
        assert!(verify(&hash, PASSWORD));
        assert!(!verify(&hash, "другой-пароль-2026"));
        assert!(!verify("не хеш", PASSWORD));
    }

    #[test]
    fn different_salts_give_different_hashes() {
        let first = hash(PASSWORD).expect("хеш");
        let second = hash(PASSWORD).expect("хеш");
        assert_ne!(first, second);
        assert!(verify(&first, PASSWORD) && verify(&second, PASSWORD));
    }

    #[test]
    fn rejects_short_and_huge_passwords() {
        assert!(matches!(check("короткий"), Err(PasswordError::TooShort)));
        assert!(check(&"a".repeat(MAX_LEN + 1)).is_err());
        assert!(hash("короткий").is_err());
        assert!(!verify(
            &hash("длинный-пароль-123").expect("хеш"),
            &"a".repeat(MAX_LEN + 1)
        ));
    }
}
