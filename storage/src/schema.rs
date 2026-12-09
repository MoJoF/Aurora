//! Миграции и проверка версии схемы (`STORAGE_V1.md` §5, §8).

use sqlx::migrate::Migrator;

use crate::database::Database;
use crate::error::{SchemaError, StorageError};

/// Встроенные миграции (`storage/migrations`).
pub static MIGRATOR: Migrator = sqlx::migrate!("./migrations");

/// Версия схемы, которую ожидает программа: номер последней встроенной миграции.
#[must_use]
pub fn expected_version() -> i64 {
    MIGRATOR.iter().map(|m| m.version).max().unwrap_or(0)
}

/// Запись журнала применённых миграций.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedMigration {
    pub version: i64,
    pub checksum: Vec<u8>,
    pub success: bool,
}

/// Встроенная миграция: номер и контрольная сумма.
#[derive(Debug, Clone, Copy)]
pub struct EmbeddedMigration<'a> {
    pub version: i64,
    pub checksum: &'a [u8],
}

fn embedded() -> Vec<EmbeddedMigration<'static>> {
    MIGRATOR
        .iter()
        .map(|m| EmbeddedMigration {
            version: m.version,
            checksum: &m.checksum,
        })
        .collect()
}

/// Сравнивает применённые миграции со встроенными; при совпадении возвращает версию схемы.
///
/// # Errors
/// [`SchemaError`] — первая найденная причина несовпадения.
pub fn compare(
    embedded: &[EmbeddedMigration<'_>],
    applied: &[AppliedMigration],
) -> Result<i64, SchemaError> {
    if let Some(failed) = applied.iter().find(|a| !a.success) {
        return Err(SchemaError::Failed(failed.version));
    }
    let mut missing = Vec::new();
    for e in embedded {
        match applied.iter().find(|a| a.version == e.version) {
            None => missing.push(e.version),
            Some(a) if a.checksum != e.checksum => return Err(SchemaError::Modified(e.version)),
            Some(_) => {}
        }
    }
    let unknown: Vec<i64> = applied
        .iter()
        .filter(|a| !embedded.iter().any(|e| e.version == a.version))
        .map(|a| a.version)
        .collect();
    if !unknown.is_empty() {
        return Err(SchemaError::Unknown(unknown));
    }
    if !missing.is_empty() {
        return Err(SchemaError::Missing(missing));
    }
    Ok(embedded.iter().map(|e| e.version).max().unwrap_or(0))
}

/// Читает журнал применённых миграций.
///
/// # Errors
/// [`SchemaError::NotInitialized`] — журнала нет; иначе ошибки запроса.
pub async fn applied(db: &Database) -> Result<Vec<AppliedMigration>, StorageError> {
    let exists: bool =
        sqlx::query_scalar("SELECT to_regclass('public._sqlx_migrations') IS NOT NULL")
            .fetch_one(db.pool())
            .await?;
    if !exists {
        return Err(SchemaError::NotInitialized.into());
    }
    let rows: Vec<(i64, Vec<u8>, bool)> = sqlx::query_as(
        "SELECT version, checksum, success FROM public._sqlx_migrations ORDER BY version",
    )
    .fetch_all(db.pool())
    .await?;
    Ok(rows
        .into_iter()
        .map(|(version, checksum, success)| AppliedMigration {
            version,
            checksum,
            success,
        })
        .collect())
}

/// Проверяет, что схема базы совпадает со встроенными миграциями; возвращает версию схемы.
///
/// # Errors
/// [`StorageError::Schema`] — несовпадение; иначе ошибки запроса.
pub async fn verify(db: &Database) -> Result<i64, StorageError> {
    let applied = applied(db).await?;
    Ok(compare(&embedded(), &applied)?)
}

/// Применяет недостающие миграции (только роль администратора, `STORAGE_V1.md` §5).
/// Возвращает номера применённых сейчас миграций.
///
/// # Errors
/// [`StorageError::Migration`] — миграция не применена (в том числе при неизвестных миграциях в базе).
pub async fn migrate(db: &Database) -> Result<Vec<i64>, StorageError> {
    let before: Vec<i64> = match applied(db).await {
        Ok(list) => list.into_iter().map(|a| a.version).collect(),
        Err(StorageError::Schema(SchemaError::NotInitialized)) => Vec::new(),
        Err(e) => return Err(e),
    };
    MIGRATOR
        .run(db.pool())
        .await
        .map_err(|e| StorageError::Migration(e.to_string()))?;
    Ok(MIGRATOR
        .iter()
        .map(|m| m.version)
        .filter(|v| !before.contains(v))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &[u8] = b"a";
    const B: &[u8] = b"b";

    fn applied(version: i64, checksum: &[u8], success: bool) -> AppliedMigration {
        AppliedMigration {
            version,
            checksum: checksum.to_vec(),
            success,
        }
    }

    fn embedded_pair() -> [EmbeddedMigration<'static>; 2] {
        [
            EmbeddedMigration {
                version: 1,
                checksum: A,
            },
            EmbeddedMigration {
                version: 2,
                checksum: B,
            },
        ]
    }

    #[test]
    fn matching_schema_returns_last_version() {
        let applied = [applied(1, A, true), applied(2, B, true)];
        assert_eq!(compare(&embedded_pair(), &applied), Ok(2));
    }

    #[test]
    fn detects_missing_unknown_modified_failed() {
        let e = embedded_pair();
        assert_eq!(
            compare(&e, &[applied(1, A, true)]),
            Err(SchemaError::Missing(vec![2]))
        );
        assert_eq!(
            compare(
                &e,
                &[
                    applied(1, A, true),
                    applied(2, B, true),
                    applied(3, A, true)
                ]
            ),
            Err(SchemaError::Unknown(vec![3]))
        );
        assert_eq!(
            compare(&e, &[applied(1, B, true), applied(2, B, true)]),
            Err(SchemaError::Modified(1))
        );
        assert_eq!(
            compare(&e, &[applied(1, A, true), applied(2, B, false)]),
            Err(SchemaError::Failed(2))
        );
        assert_eq!(compare(&e, &[]), Err(SchemaError::Missing(vec![1, 2])));
    }

    #[test]
    fn embedded_migrations_are_present() {
        assert!(expected_version() >= 1);
        assert!(MIGRATOR.iter().all(|m| !m.checksum.is_empty()));
        // Контрольная сумма зависит от байтов файла: CRLF (Windows) дал бы другую сумму, чем LF (Linux).
        assert!(
            MIGRATOR.iter().all(|m| !m.sql.as_str().contains('\r')),
            "миграции должны храниться с окончаниями строк LF (.gitattributes)"
        );
    }
}
