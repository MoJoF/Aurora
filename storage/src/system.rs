//! Область `system`: экземпляры ядра (`STORAGE_V1.md` §3.1, `DATA_MODELS.md` §5.4).

use std::fmt;

use sqlx::PgConnection;
use uuid::Uuid;

use crate::error::StorageError;

/// Окружение экземпляра.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstanceEnvironment {
    Development,
    Test,
    Staging,
    Production,
}

impl InstanceEnvironment {
    /// Значение в базе.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Development => "development",
            Self::Test => "test",
            Self::Staging => "staging",
            Self::Production => "production",
        }
    }

    fn parse(value: &str) -> Result<Self, StorageError> {
        match value {
            "development" => Ok(Self::Development),
            "test" => Ok(Self::Test),
            "staging" => Ok(Self::Staging),
            "production" => Ok(Self::Production),
            other => Err(StorageError::Query(format!(
                "неизвестное окружение в базе: {other}"
            ))),
        }
    }
}

/// Состояние экземпляра.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstanceStatus {
    Running,
    Stopped,
}

impl InstanceStatus {
    fn parse(value: &str) -> Result<Self, StorageError> {
        match value {
            "running" => Ok(Self::Running),
            "stopped" => Ok(Self::Stopped),
            other => Err(StorageError::Query(format!(
                "неизвестное состояние в базе: {other}"
            ))),
        }
    }
}

/// Идентификатор узла: 1–64 символа из `A–Z a–z 0–9 . _ -`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeName(String);

impl NodeName {
    /// Проверяет и создаёт имя узла.
    ///
    /// # Errors
    /// [`StorageError::Validation`] — недопустимое имя.
    pub fn new(value: &str) -> Result<Self, StorageError> {
        let valid = (1..=64).contains(&value.len())
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
        if valid {
            Ok(Self(value.to_owned()))
        } else {
            Err(StorageError::Validation(
                "имя узла: 1–64 символа из A–Z, a–z, 0–9, '.', '_', '-'".into(),
            ))
        }
    }
}

impl fmt::Display for NodeName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Данные нового экземпляра.
#[derive(Debug, Clone)]
pub struct NewInstance {
    /// Идентичность, которую представляет экземпляр (`IDENTITY_V1.md` §8).
    pub aurora_id: Uuid,
    pub environment: InstanceEnvironment,
    pub node: NodeName,
    pub core_version: String,
}

/// Экземпляр ядра. Время — миллисекунды Unix по часам базы.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instance {
    pub id: Uuid,
    /// Пусто у записей, созданных до PHASE-05.
    pub aurora_id: Option<Uuid>,
    pub environment: InstanceEnvironment,
    pub node: String,
    pub core_version: String,
    pub status: InstanceStatus,
    pub started_at_ms: i64,
    pub last_seen_at_ms: i64,
    pub stopped_at_ms: Option<i64>,
    pub version: i64,
}

type Row = (
    Uuid,
    Option<Uuid>,
    String,
    String,
    String,
    String,
    i64,
    i64,
    Option<i64>,
    i64,
);

/// Столбцы результата в порядке [`Row`]; тест сверяет с ними тексты запросов.
#[cfg(test)]
const COLUMNS: &str = "id, aurora_id, environment, node, core_version, status, \
     (extract(epoch FROM started_at) * 1000)::bigint, \
     (extract(epoch FROM last_seen_at) * 1000)::bigint, \
     (extract(epoch FROM stopped_at) * 1000)::bigint, \
     version";

fn from_row(row: Row) -> Result<Instance, StorageError> {
    let (id, aurora_id, environment, node, core_version, status, started, seen, stopped, version) =
        row;
    Ok(Instance {
        id,
        aurora_id,
        environment: InstanceEnvironment::parse(&environment)?,
        node,
        core_version,
        status: InstanceStatus::parse(&status)?,
        started_at_ms: started,
        last_seen_at_ms: seen,
        stopped_at_ms: stopped,
        version,
    })
}

/// Репозиторий экземпляров в рамках транзакции.
#[derive(Debug)]
pub struct Instances<'t> {
    conn: &'t mut PgConnection,
}

// Тексты запросов собираются из констант при компиляции: входные данные передаются только параметрами.
macro_rules! select_sql {
    ($tail:literal) => {
        concat!(
            "SELECT id, aurora_id, environment, node, core_version, status, ",
            "(extract(epoch FROM started_at) * 1000)::bigint, ",
            "(extract(epoch FROM last_seen_at) * 1000)::bigint, ",
            "(extract(epoch FROM stopped_at) * 1000)::bigint, version ",
            $tail
        )
    };
}

macro_rules! returning_sql {
    ($head:literal) => {
        concat!(
            $head,
            " RETURNING id, aurora_id, environment, node, core_version, status, ",
            "(extract(epoch FROM started_at) * 1000)::bigint, ",
            "(extract(epoch FROM last_seen_at) * 1000)::bigint, ",
            "(extract(epoch FROM stopped_at) * 1000)::bigint, version"
        )
    };
}

impl<'t> Instances<'t> {
    pub(crate) fn new(conn: &'t mut PgConnection) -> Self {
        Self { conn }
    }

    /// Регистрирует запущенный экземпляр с новым идентификатором UUIDv7.
    ///
    /// # Errors
    /// [`StorageError::Validation`] — недопустимая версия ядра; ошибки базы.
    pub async fn register(&mut self, new: &NewInstance) -> Result<Instance, StorageError> {
        if !(1..=64).contains(&new.core_version.chars().count()) {
            return Err(StorageError::Validation("версия ядра: 1–64 символа".into()));
        }
        let row: Row = sqlx::query_as(returning_sql!(
            "INSERT INTO system.instances (id, aurora_id, environment, node, core_version, status) \
             VALUES ($1, $2, $3, $4, $5, 'running')"
        ))
        .bind(Uuid::now_v7())
        .bind(new.aurora_id)
        .bind(new.environment.as_str())
        .bind(&new.node.0)
        .bind(&new.core_version)
        .fetch_one(&mut *self.conn)
        .await?;
        from_row(row)
    }

    /// Читает экземпляр.
    ///
    /// # Errors
    /// Ошибки базы.
    pub async fn get(&mut self, id: Uuid) -> Result<Option<Instance>, StorageError> {
        let row: Option<Row> = sqlx::query_as(select_sql!("FROM system.instances WHERE id = $1"))
            .bind(id)
            .fetch_optional(&mut *self.conn)
            .await?;
        row.map(from_row).transpose()
    }

    /// Отмечает, что работающий экземпляр жив. `expected_version` — версия, которую видел вызывающий.
    ///
    /// # Errors
    /// [`StorageError::Conflict`] — запись изменена другим участником или экземпляр остановлен;
    /// [`StorageError::NotFound`] — записи нет.
    pub async fn heartbeat(
        &mut self,
        id: Uuid,
        expected_version: i64,
    ) -> Result<Instance, StorageError> {
        let row: Option<Row> = sqlx::query_as(returning_sql!(
            "UPDATE system.instances SET last_seen_at = now(), version = version + 1 \
             WHERE id = $1 AND version = $2 AND status = 'running'"
        ))
        .bind(id)
        .bind(expected_version)
        .fetch_optional(&mut *self.conn)
        .await?;
        self.updated(id, row).await
    }

    /// Отмечает штатную остановку экземпляра.
    ///
    /// # Errors
    /// Как [`Instances::heartbeat`].
    pub async fn mark_stopped(
        &mut self,
        id: Uuid,
        expected_version: i64,
    ) -> Result<Instance, StorageError> {
        let row: Option<Row> = sqlx::query_as(returning_sql!(
            "UPDATE system.instances \
             SET status = 'stopped', stopped_at = now(), last_seen_at = now(), version = version + 1 \
             WHERE id = $1 AND version = $2 AND status = 'running'"
        ))
        .bind(id)
        .bind(expected_version)
        .fetch_optional(&mut *self.conn)
        .await?;
        self.updated(id, row).await
    }

    async fn updated(&mut self, id: Uuid, row: Option<Row>) -> Result<Instance, StorageError> {
        match row {
            Some(row) => from_row(row),
            None => match self.get(id).await? {
                None => Err(StorageError::NotFound(format!("экземпляр {id}"))),
                Some(current) => Err(StorageError::Conflict(format!(
                    "экземпляр {id}: версия {}, состояние {:?}",
                    current.version, current.status
                ))),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_name_rules() {
        assert!(NodeName::new("vps-1.main_node").is_ok());
        assert!(NodeName::new("").is_err());
        assert!(NodeName::new(&"a".repeat(65)).is_err());
        assert!(NodeName::new("узел").is_err());
        assert!(NodeName::new("a b").is_err());
        assert!(NodeName::new("a'; DROP TABLE x;--").is_err());
    }

    #[test]
    fn column_list_matches_queries() {
        let select = select_sql!("FROM t");
        assert!(select.starts_with(&format!("SELECT {COLUMNS}")));
        let returning = returning_sql!("UPDATE t SET a = 1");
        assert!(returning.ends_with(&format!("RETURNING {COLUMNS}")));
    }
}
