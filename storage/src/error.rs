//! Классификация ошибок хранения (`STORAGE_V1.md` §4).
//!
//! Сообщения содержат код и текст PostgreSQL, но не поле `detail`: в нём бывают значения данных.

use std::fmt;

/// Ошибка слоя хранения.
#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    /// База недоступна или соединение прервано. Временная: допускает повтор.
    #[error("база данных недоступна: {0}")]
    Unavailable(String),
    /// Данные нарушают правила (проверка до запроса или ограничение базы).
    #[error("недопустимые данные: {0}")]
    Validation(String),
    /// Запись изменена другим участником или нарушена уникальность.
    #[error("конфликт изменения: {0}")]
    Conflict(String),
    /// Сериализационный конфликт или взаимная блокировка транзакций. Временная: допускает повтор.
    #[error("конфликт параллельных транзакций: {0}")]
    Concurrency(String),
    /// Запись не найдена.
    #[error("не найдено: {0}")]
    NotFound(String),
    /// У роли базы нет права на операцию.
    #[error("недостаточно прав в базе данных: {0}")]
    Permission(String),
    /// Схема базы не совпадает со встроенными миграциями.
    #[error("схема базы данных: {0}")]
    Schema(#[from] SchemaError),
    /// Ошибка применения миграции.
    #[error("миграция: {0}")]
    Migration(String),
    /// Прочие ошибки запросов.
    #[error("ошибка запроса: {0}")]
    Query(String),
}

impl StorageError {
    /// Можно ли повторить операцию без изменений.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        matches!(self, Self::Unavailable(_) | Self::Concurrency(_))
    }
}

/// Несовпадение применённых миграций со встроенными.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SchemaError {
    /// Журнал миграций отсутствует: база не подготовлена.
    #[error("миграции не применялись — выполните `aurora-backup migrate`")]
    NotInitialized,
    /// Встроенные миграции, не применённые к базе.
    #[error("не применены миграции {} — выполните `aurora-backup migrate`", Versions(.0))]
    Missing(Vec<i64>),
    /// Применённые миграции, неизвестные программе: схема новее программы.
    #[error("в базе есть неизвестные миграции {} — схема новее программы", Versions(.0))]
    Unknown(Vec<i64>),
    /// Контрольная сумма применённой миграции отличается от встроенной.
    #[error("миграция {0} в базе отличается от встроенной — схема изменена в обход миграций")]
    Modified(i64),
    /// Миграция применена не полностью.
    #[error("миграция {0} применена с ошибкой")]
    Failed(i64),
}

struct Versions<'a>(&'a [i64]);

impl fmt::Display for Versions<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, v) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str(", ")?;
            }
            write!(f, "{v}")?;
        }
        Ok(())
    }
}

impl From<sqlx::Error> for StorageError {
    fn from(error: sqlx::Error) -> Self {
        match error {
            sqlx::Error::Database(db) => {
                let code = db.code().map(|c| c.into_owned()).unwrap_or_default();
                let text = match db.constraint() {
                    Some(constraint) => format!("{code}: {} ({constraint})", db.message()),
                    None => format!("{code}: {}", db.message()),
                };
                classify_sqlstate(&code, text)
            }
            sqlx::Error::RowNotFound => Self::NotFound("запись".into()),
            sqlx::Error::Io(e) => Self::Unavailable(e.to_string()),
            sqlx::Error::Tls(e) => Self::Unavailable(format!("TLS: {e}")),
            sqlx::Error::PoolTimedOut => Self::Unavailable("истекло ожидание соединения".into()),
            sqlx::Error::PoolClosed => Self::Unavailable("пул соединений закрыт".into()),
            sqlx::Error::Protocol(e) => Self::Unavailable(format!("протокол: {e}")),
            sqlx::Error::Migrate(e) => Self::Migration(e.to_string()),
            other => Self::Query(other.to_string()),
        }
    }
}

/// Класс ошибки по коду SQLSTATE (приложение A документации PostgreSQL).
fn classify_sqlstate(code: &str, text: String) -> StorageError {
    match code {
        // Нарушение ограничений целостности и недопустимые значения.
        "23502" | "23503" | "23514" | "22001" | "22003" | "22007" | "22008" | "22P02" => {
            StorageError::Validation(text)
        }
        "23505" | "23P01" => StorageError::Conflict(text),
        "40001" | "40P01" => StorageError::Concurrency(text),
        "42501" => StorageError::Permission(text),
        // Соединение, нехватка ресурсов сервера, остановка сервера.
        c if c.starts_with("08") || c.starts_with("53") || c.starts_with("57P") => {
            StorageError::Unavailable(text)
        }
        // Неверный пароль или роль без права входа.
        "28P01" | "28000" => StorageError::Permission(text),
        _ => StorageError::Query(text),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlstate_classes() {
        let c = |code: &str| classify_sqlstate(code, String::new());
        assert!(matches!(c("23514"), StorageError::Validation(_)));
        assert!(matches!(c("23505"), StorageError::Conflict(_)));
        assert!(matches!(c("42501"), StorageError::Permission(_)));
        assert!(matches!(c("28P01"), StorageError::Permission(_)));
        assert!(matches!(c("08006"), StorageError::Unavailable(_)));
        assert!(matches!(c("57P01"), StorageError::Unavailable(_)));
        assert!(matches!(c("42P01"), StorageError::Query(_)));
        assert!(c("40001").is_transient());
        assert!(c("08001").is_transient());
        assert!(!c("23514").is_transient());
    }

    #[test]
    fn schema_errors_list_versions() {
        let text = SchemaError::Missing(vec![2, 3]).to_string();
        assert!(text.contains("2, 3"), "{text}");
    }
}
