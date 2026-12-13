//! Сессия владельца в cookie (`COMMUNICATION_V1.md` §7).
//!
//! Cookie `__Host-aurora_session`: `Secure`, `HttpOnly`, `SameSite=Strict`, `Path=/`. В базе — только SHA-256
//! токена: копия базы не даёт войти. Токен — 32 случайных байта, в cookie — шестнадцатеричная строка.

use sha2::{Digest as _, Sha256};

/// Имя cookie.
pub const COOKIE_NAME: &str = "__Host-aurora_session";
/// Длина токена, байт.
pub const TOKEN_LEN: usize = 32;
/// Длина токена в шестнадцатеричной записи.
const TOKEN_HEX_LEN: usize = TOKEN_LEN * 2;
/// Атрибуты cookie помимо значения.
const ATTRIBUTES: &str = "; Secure; HttpOnly; SameSite=Strict; Path=/";

/// Ошибка выпуска токена.
#[derive(Debug, thiserror::Error)]
pub enum TokenError {
    #[error("генератор случайных чисел недоступен")]
    Random,
}

/// Новый токен сессии.
///
/// # Errors
/// [`TokenError::Random`] — генератор случайных чисел недоступен.
pub fn new_token() -> Result<[u8; TOKEN_LEN], TokenError> {
    let mut token = [0u8; TOKEN_LEN];
    getrandom::fill(&mut token).map_err(|_| TokenError::Random)?;
    Ok(token)
}

/// SHA-256 токена — то, что хранится в базе.
#[must_use]
pub fn hash_token(token: &[u8]) -> [u8; 32] {
    Sha256::digest(token).into()
}

/// Шестнадцатеричная запись.
#[must_use]
pub fn to_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

/// Разбор шестнадцатеричной записи токена.
#[must_use]
pub fn from_hex(text: &str) -> Option<[u8; TOKEN_LEN]> {
    if text.len() != TOKEN_HEX_LEN {
        return None;
    }
    let mut token = [0u8; TOKEN_LEN];
    for (index, byte) in token.iter_mut().enumerate() {
        let start = index * 2;
        *byte = u8::from_str_radix(text.get(start..start + 2)?, 16).ok()?;
    }
    Some(token)
}

/// Заголовок `Set-Cookie` с выданной сессией.
#[must_use]
pub fn set_cookie(token: &[u8], max_age_secs: u64) -> String {
    format!(
        "{COOKIE_NAME}={}; Max-Age={max_age_secs}{ATTRIBUTES}",
        to_hex(token)
    )
}

/// Заголовок `Set-Cookie`, завершающий сессию.
#[must_use]
pub fn clear_cookie() -> String {
    format!("{COOKIE_NAME}=; Max-Age=0{ATTRIBUTES}")
}

/// Токен из заголовка `Cookie`.
#[must_use]
pub fn token_from_cookie(header: &str) -> Option<[u8; TOKEN_LEN]> {
    header.split(';').find_map(|part| {
        let (name, value) = part.trim().split_once('=')?;
        (name == COOKIE_NAME).then(|| from_hex(value))?
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_round_trip() {
        let token = new_token().expect("токен");
        assert_eq!(token.len(), TOKEN_LEN);
        let hex = to_hex(&token);
        assert_eq!(hex.len(), TOKEN_HEX_LEN);
        assert_eq!(from_hex(&hex), Some(token));
        assert_ne!(new_token().expect("токен"), token);
        assert_eq!(from_hex(&hex[..10]), None);
        assert_eq!(from_hex(&"zz".repeat(TOKEN_LEN)), None);
        assert_ne!(hash_token(&token), [0u8; 32]);
        assert_eq!(hash_token(&token), hash_token(&token));
    }

    #[test]
    fn cookie_headers_have_protective_attributes() {
        let token = [7u8; TOKEN_LEN];
        let header = set_cookie(&token, 2_592_000);
        assert!(header.starts_with("__Host-aurora_session="));
        for attribute in [
            "Secure",
            "HttpOnly",
            "SameSite=Strict",
            "Path=/",
            "Max-Age=2592000",
        ] {
            assert!(header.contains(attribute), "{attribute}: {header}");
        }
        assert!(clear_cookie().contains("Max-Age=0"));
    }

    #[test]
    fn parses_cookie_header() {
        let token = [9u8; TOKEN_LEN];
        let value = to_hex(&token);
        assert_eq!(
            token_from_cookie(&format!("other=1; {COOKIE_NAME}={value}; x=2")),
            Some(token)
        );
        assert_eq!(
            token_from_cookie(&format!("{COOKIE_NAME}={value}")),
            Some(token)
        );
        assert_eq!(token_from_cookie("other=1"), None);
        assert_eq!(token_from_cookie(""), None);
        assert_eq!(token_from_cookie(&format!("{COOKIE_NAME}=zz")), None);
    }
}
