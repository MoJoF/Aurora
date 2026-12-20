//! Database Manager: подключение, повтор при недоступности, транзакции (`STORAGE_V1.md` §4, §9).

use std::time::{Duration, Instant};

use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};
use sqlx::{PgConnection, Postgres};

use crate::conversation::Conversations;
use crate::error::StorageError;
use crate::identity::Identities;
use crate::intelligence::Requests;
use crate::knowledge::Knowledge;
use crate::memory::Memories;
use crate::personality::Personalities;
use crate::system::Instances;
use crate::web::Web;

/// Параметры подключения. Пароль передаётся отдельно и здесь не хранится.
#[derive(Debug, Clone)]
pub struct ConnectOptions {
    pub host: String,
    pub port: u16,
    pub database: String,
    pub user: String,
    /// Наибольшее число соединений пула.
    pub max_connections: u32,
    /// Наибольшее ожидание свободного соединения и установки соединения.
    pub acquire_timeout: Duration,
    /// Предел выполнения одного запроса на стороне сервера.
    pub statement_timeout: Duration,
    /// Имя приложения в `pg_stat_activity`.
    pub application_name: String,
}

impl ConnectOptions {
    fn to_pg(&self, password: &str) -> PgConnectOptions {
        // Без ~/.pgpass и с явными параметрами: источник пароля — только секрет вызывающего.
        PgConnectOptions::new_without_pgpass()
            .host(&self.host)
            .port(self.port)
            .database(&self.database)
            .username(&self.user)
            .password(password)
            .application_name(&self.application_name)
            .options([(
                "statement_timeout",
                self.statement_timeout.as_millis().to_string(),
            )])
    }
}

/// Пул соединений с базой.
#[derive(Debug, Clone)]
pub struct Database {
    pool: PgPool,
}

impl Database {
    /// Одна попытка подключения.
    ///
    /// # Errors
    /// [`StorageError::Unavailable`] — сервер недоступен; [`StorageError::Permission`] — неверный пароль
    /// или роль без права входа.
    pub async fn connect(options: &ConnectOptions, password: &str) -> Result<Self, StorageError> {
        Self::connect_pg(
            options.to_pg(password),
            options.max_connections,
            options.acquire_timeout,
        )
        .await
    }

    /// Подключение с повтором временных ошибок, пока не истечёт `deadline`.
    ///
    /// # Errors
    /// Последняя ошибка подключения; постоянные ошибки (пароль, права) возвращаются сразу.
    pub async fn connect_with_retry(
        options: &ConnectOptions,
        password: &str,
        deadline: Duration,
    ) -> Result<Self, StorageError> {
        let started = Instant::now();
        let mut delay = Duration::from_millis(250);
        loop {
            match Self::connect(options, password).await {
                Ok(db) => return Ok(db),
                Err(e) if e.is_transient() && started.elapsed() + delay < deadline => {
                    tracing::warn!(error = %e, retry_in_ms = delay.as_millis(), "база данных недоступна, повтор");
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(Duration::from_secs(5));
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Подключение по готовым параметрам sqlx (инструменты и тесты).
    ///
    /// # Errors
    /// Как [`Database::connect`].
    pub async fn connect_pg(
        options: PgConnectOptions,
        max_connections: u32,
        acquire_timeout: Duration,
    ) -> Result<Self, StorageError> {
        let pool = PgPoolOptions::new()
            .max_connections(max_connections.max(1))
            .acquire_timeout(acquire_timeout)
            .connect_with(options)
            .await?;
        Ok(Self { pool })
    }

    /// Начинает транзакцию. Без [`Transaction::commit`] изменения откатываются.
    ///
    /// # Errors
    /// [`StorageError`] — соединение недоступно.
    pub async fn begin(&self) -> Result<Transaction, StorageError> {
        Ok(Transaction {
            inner: self.pool.begin().await?,
        })
    }

    /// Начинает транзакцию с согласованным снимком (`REPEATABLE READ`): все запросы видят одно состояние базы.
    /// Нужна, когда несколько запросов читают связанные данные — историю, её вершину и таблицы состояния — и
    /// проверяют их согласованность (`CONTINUITY_V1.md` §5): иначе одновременная запись выглядит как нарушение
    /// целостности. Одновременное изменение тех же строк завершает транзакцию ошибкой
    /// [`StorageError::Concurrency`] (временная, можно повторить).
    ///
    /// # Errors
    /// [`StorageError`] — соединение недоступно.
    pub async fn begin_consistent(&self) -> Result<Transaction, StorageError> {
        let mut inner = self.pool.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
            .execute(&mut *inner)
            .await?;
        Ok(Transaction { inner })
    }

    /// Проверяет, что база отвечает.
    ///
    /// # Errors
    /// [`StorageError`] — база не отвечает.
    pub async fn ping(&self) -> Result<(), StorageError> {
        sqlx::query("SELECT 1").execute(&self.pool).await?;
        Ok(())
    }

    /// Закрывает пул, дожидаясь возврата соединений.
    pub async fn close(&self) {
        self.pool.close().await;
    }

    /// Пул для внутренних модулей крейта.
    pub(crate) fn pool(&self) -> &PgPool {
        &self.pool
    }
}

/// Транзакция. Завершается только явным [`Transaction::commit`]; иначе — откат.
#[derive(Debug)]
pub struct Transaction {
    inner: sqlx::Transaction<'static, Postgres>,
}

impl Transaction {
    /// Применяет изменения.
    ///
    /// # Errors
    /// [`StorageError`] — фиксация не удалась; изменения не применены.
    pub async fn commit(self) -> Result<(), StorageError> {
        self.inner.commit().await?;
        Ok(())
    }

    /// Явно отменяет изменения.
    ///
    /// # Errors
    /// [`StorageError`] — соединение прервано (сервер откатит транзакцию сам).
    pub async fn rollback(self) -> Result<(), StorageError> {
        self.inner.rollback().await?;
        Ok(())
    }

    /// Репозиторий экземпляров в рамках этой транзакции.
    pub fn instances(&mut self) -> Instances<'_> {
        Instances::new(self.connection())
    }

    /// Репозиторий идентичности в рамках этой транзакции.
    pub fn identity(&mut self) -> Identities<'_> {
        Identities::new(self.connection())
    }

    /// Репозиторий личности в рамках этой транзакции.
    pub fn personality(&mut self) -> Personalities<'_> {
        Personalities::new(self.connection())
    }

    /// Репозиторий памяти в рамках этой транзакции.
    pub fn memory(&mut self) -> Memories<'_> {
        Memories::new(self.connection())
    }

    /// Репозиторий знаний и опыта в рамках этой транзакции.
    pub fn knowledge(&mut self) -> Knowledge<'_> {
        Knowledge::new(self.connection())
    }

    /// Журнал обращений к моделям в рамках этой транзакции.
    pub fn intelligence(&mut self) -> Requests<'_> {
        Requests::new(self.connection())
    }

    /// Диалоги, сообщения и уведомления в рамках этой транзакции.
    pub fn conversation(&mut self) -> Conversations<'_> {
        Conversations::new(self.connection())
    }

    /// Данные адаптера веб-канала в рамках этой транзакции.
    pub fn web(&mut self) -> Web<'_> {
        Web::new(self.connection())
    }

    pub(crate) fn connection(&mut self) -> &mut PgConnection {
        &mut self.inner
    }
}
