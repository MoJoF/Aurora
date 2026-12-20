//! Ошибки адаптера и коды выхода.
//!
//! Коды (`CORE_ARCHITECTURE.md` §11): 0 — успех, 1 — проверка не пройдена, 2 — неверная команда,
//! 78 — параметры и секреты, 70 — прочие ошибки.

use aurora_secret::SecretError;
use aurora_storage::StorageError;

/// Ошибка команды адаптера.
#[derive(Debug, thiserror::Error)]
pub enum OpError {
    /// Неверная конфигурация или окружение (код 78).
    #[error("{0}")]
    Config(String),
    /// Секрет не загружен (код 78).
    #[error("секрет: {0}")]
    Secret(#[from] SecretError),
    /// Ошибка базы данных (код 70).
    #[error("база данных: {0}")]
    Storage(#[from] StorageError),
    /// Прочие ошибки выполнения (код 70).
    #[error("{0}")]
    Internal(String),
}

impl OpError {
    /// Код выхода процесса.
    #[must_use]
    pub const fn exit_code(&self) -> u8 {
        match self {
            Self::Config(_) | Self::Secret(_) => 78,
            Self::Storage(_) | Self::Internal(_) => 70,
        }
    }
}

impl From<std::io::Error> for OpError {
    fn from(error: std::io::Error) -> Self {
        Self::Internal(format!("ввод-вывод: {error}"))
    }
}
