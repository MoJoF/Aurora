//! Роли базы данных и назначение паролей (`STORAGE_V1.md` §2).
//!
//! Пароль не передаётся серверу открытым текстом: клиент вычисляет проверочное значение
//! SCRAM-SHA-256 (RFC 5802, RFC 7677) и передаёт только его. Поэтому пароль не может попасть в журнал
//! запросов сервера.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};
use zeroize::Zeroize as _;

use crate::database::Database;
use crate::error::StorageError;

/// Роль с ограниченными правами, создаваемая миграциями.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Ядро.
    App,
    /// Плановое резервирование (только чтение).
    Backup,
    /// Адаптер веб-канала (только схема `web`).
    Web,
}

impl Role {
    /// Имя роли в базе.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::App => "aurora_app",
            Self::Backup => "aurora_backup",
            Self::Web => "aurora_web",
        }
    }
}

/// Число итераций PBKDF2 (значение PostgreSQL по умолчанию).
const SCRAM_ITERATIONS: u32 = 4096;
/// Наименьшая длина пароля роли.
pub const MIN_PASSWORD_LEN: usize = 16;

/// Разрешает роли вход с указанным паролем.
///
/// Пароль — от 16 печатных символов ASCII: для них нормализация SASLprep на сервере ничего не меняет,
/// и вычисленное здесь значение гарантированно совпадёт с проверкой сервера.
///
/// # Errors
/// [`StorageError::Validation`] — неподходящий пароль; ошибки базы (нужна роль администратора).
pub async fn provision(db: &Database, role: Role, password: &str) -> Result<(), StorageError> {
    check_password(password)?;
    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt)
        .map_err(|e| StorageError::Query(format!("генератор случайных чисел: {e}")))?;
    let verifier = scram_verifier(password.as_bytes(), &salt, SCRAM_ITERATIONS)?;
    // Имя роли и значение экранирует сервер (format %I, %L); текст команды не содержит входных данных.
    let statement: String = sqlx::query_scalar(
        "SELECT format('ALTER ROLE %I WITH LOGIN PASSWORD %L', $1::text, $2::text)",
    )
    .bind(role.name())
    .bind(&verifier)
    .fetch_one(db.pool())
    .await?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(statement))
        .execute(db.pool())
        .await?;
    Ok(())
}

fn check_password(password: &str) -> Result<(), StorageError> {
    if password.len() < MIN_PASSWORD_LEN || !password.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(StorageError::Validation(format!(
            "пароль роли: не короче {MIN_PASSWORD_LEN} печатных символов ASCII без пробелов"
        )));
    }
    Ok(())
}

/// Проверочное значение SCRAM-SHA-256 в формате PostgreSQL:
/// `SCRAM-SHA-256$<итерации>:<соль>$<StoredKey>:<ServerKey>`.
fn scram_verifier(password: &[u8], salt: &[u8], iterations: u32) -> Result<String, StorageError> {
    let mut salted = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<Sha256>(password, salt, iterations, &mut salted);
    let client_key = hmac(&salted, b"Client Key")?;
    let server_key = hmac(&salted, b"Server Key")?;
    salted.zeroize();
    let stored_key = Sha256::digest(client_key);
    Ok(format!(
        "SCRAM-SHA-256${iterations}:{}${}:{}",
        B64.encode(salt),
        B64.encode(stored_key),
        B64.encode(server_key)
    ))
}

fn hmac(key: &[u8], message: &[u8]) -> Result<[u8; 32], StorageError> {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key)
        .map_err(|e| StorageError::Query(format!("HMAC: {e}")))?;
    mac.update(message);
    Ok(mac.finalize().into_bytes().into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifier_format() {
        let v = scram_verifier(b"correct-horse-battery", b"0123456789abcdef", 4096).unwrap();
        let parts: Vec<&str> = v.split('$').collect();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0], "SCRAM-SHA-256");
        assert!(parts[1].starts_with("4096:"));
        assert!(!v.contains("correct-horse-battery"));
        // Одинаковые входные данные — одинаковый результат; другая соль — другой.
        assert_eq!(
            v,
            scram_verifier(b"correct-horse-battery", b"0123456789abcdef", 4096).unwrap()
        );
        assert_ne!(
            v,
            scram_verifier(b"correct-horse-battery", b"fedcba9876543210", 4096).unwrap()
        );
    }

    #[test]
    fn rfc7677_keys() {
        // RFC 7677 §3: пользователь "user", пароль "pencil", соль W22ZaJ0SNY7soEsUEjb6gQ==, 4096 итераций.
        // ServerKey отсюда даёт подпись сервера из примера; проверяем через неё.
        let salt = B64.decode("W22ZaJ0SNY7soEsUEjb6gQ==").unwrap();
        let v = scram_verifier(b"pencil", &salt, 4096).unwrap();
        let server_key = B64.decode(v.rsplit(':').next().unwrap()).unwrap();
        let auth_message = "n=user,r=rOprNGfwEbeRWgbNEkqO,\
r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096,\
c=biws,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0";
        let signature = hmac(&server_key, auth_message.as_bytes()).unwrap();
        assert_eq!(
            B64.encode(signature),
            "6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4="
        );
    }

    #[test]
    fn password_rules() {
        assert!(check_password("short").is_err());
        assert!(check_password("with space inside!!").is_err());
        assert!(check_password("пароль-кириллицей-длинный").is_err());
        assert!(check_password("Abcdefghij0123456789+/=").is_ok());
    }
}
