//! Помощник интеграционных тестов на настоящем PostgreSQL (`STORAGE_V1.md` §11). Только для тестов.
//!
//! `AURORA_TEST_DATABASE_URL` — адрес сервера с правами администратора, например
//! `postgres://aurora:пароль@127.0.0.1:5432/postgres`. Каждый тест получает свою временную базу.
//! Без переменной тесты пропускаются; при `AURORA_REQUIRE_DB_TESTS=1` пропуск — ошибка.
#![allow(clippy::expect_used, clippy::missing_panics_doc)]

use std::time::Duration;

use sqlx::AssertSqlSafe;
use sqlx::postgres::PgConnectOptions;
use tokio::sync::{Mutex, OnceCell};
use uuid::Uuid;

use crate::database::Database;
use crate::roles::{self, Role};
use crate::schema;

/// Адрес тестового сервера.
pub const ENV_URL: &str = "AURORA_TEST_DATABASE_URL";
/// Требовать наличия тестового сервера.
pub const ENV_REQUIRE: &str = "AURORA_REQUIRE_DB_TESTS";

const TIMEOUT: Duration = Duration::from_secs(10);

/// Роли общие для сервера: миграции и назначение паролей из параллельных тестов выполняются по одному.
static CLUSTER_LOCK: Mutex<()> = Mutex::const_new(());
static ROLE_PASSWORD: OnceCell<String> = OnceCell::const_new();

/// Временная база для одного теста.
#[derive(Debug)]
pub struct TestDatabase {
    server: PgConnectOptions,
    name: String,
    admin: Database,
}

impl TestDatabase {
    /// Создаёт пустую временную базу. `None` — тестовый сервер не задан.
    pub async fn create() -> Option<Self> {
        let Ok(url) = std::env::var(ENV_URL) else {
            assert!(
                std::env::var(ENV_REQUIRE).as_deref() != Ok("1"),
                "{ENV_URL} не задана, а {ENV_REQUIRE}=1"
            );
            eprintln!("пропуск: {ENV_URL} не задана — тест на PostgreSQL не выполнялся");
            return None;
        };
        let server: PgConnectOptions = url
            .parse()
            .expect("AURORA_TEST_DATABASE_URL: неверный адрес");
        let name = format!("aurora_test_{}", Uuid::now_v7().simple());
        let maintenance = Database::connect_pg(server.clone(), 1, TIMEOUT)
            .await
            .expect("тестовый сервер недоступен");
        // Имя состоит из букв и цифр, созданных здесь же.
        sqlx::raw_sql(AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .execute(maintenance.pool())
            .await
            .expect("CREATE DATABASE");
        maintenance.close().await;
        let admin = Database::connect_pg(server.clone().database(&name), 4, TIMEOUT)
            .await
            .expect("подключение к временной базе");
        Some(Self {
            server,
            name,
            admin,
        })
    }

    /// Временная база с применёнными миграциями.
    pub async fn migrated() -> Option<Self> {
        let db = Self::create().await?;
        {
            let _guard = CLUSTER_LOCK.lock().await;
            schema::migrate(&db.admin).await.expect("миграции");
        }
        Some(db)
    }

    /// Временная база с миграциями до `version` включительно (испытание миграции непустой базы).
    pub async fn migrated_to(version: i64) -> Option<Self> {
        let db = Self::create().await?;
        {
            let _guard = CLUSTER_LOCK.lock().await;
            schema::MIGRATOR
                .run_to(version, db.admin.pool())
                .await
                .expect("миграции");
        }
        Some(db)
    }

    /// Создаёт идентичность-заглушку от имени администратора: только форма данных, без подписей
    /// (подписи проверяет `aurora-identity`). Нужна, чтобы регистрировать экземпляры.
    pub async fn stub_identity(&self) -> Uuid {
        let aurora_id = Uuid::now_v7();
        let mut tx = self.admin.begin().await.expect("транзакция");
        let now = tx.identity().now_ms().await.expect("время базы");
        let genesis = crate::identity::EventRecord {
            seq: 1,
            event_id: Uuid::now_v7(),
            event_type: "identity.created".into(),
            recorded_at_ms: now,
            payload: b"{}".to_vec(),
            hash: aurora_id.as_bytes().repeat(2),
            signature: vec![0; crate::identity::SIGNATURE_LEN],
        };
        let head = crate::identity::Head {
            identity_version: 1,
            key_version: 1,
        };
        tx.identity()
            .create(aurora_id, "Аврора", &genesis, &head)
            .await
            .expect("идентичность-заглушка");
        tx.commit().await.expect("фиксация");
        aurora_id
    }

    /// Подключение администратора к временной базе.
    #[must_use]
    pub fn admin(&self) -> &Database {
        &self.admin
    }

    /// Имя временной базы.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Параметры подключения администратора к временной базе.
    #[must_use]
    pub fn admin_options(&self) -> PgConnectOptions {
        self.server.clone().database(&self.name)
    }

    /// Пароль, назначенный ролям `aurora_app`, `aurora_backup` и `aurora_web` на тестовом сервере.
    pub async fn role_password(&self) -> String {
        ROLE_PASSWORD
            .get_or_init(|| async {
                let mut bytes = [0u8; 24];
                getrandom::fill(&mut bytes).expect("случайные байты");
                let password: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
                let _guard = CLUSTER_LOCK.lock().await;
                for role in [Role::App, Role::Backup, Role::Web] {
                    roles::provision(&self.admin, role, &password)
                        .await
                        .expect("назначение пароля роли");
                }
                password
            })
            .await
            .clone()
    }

    /// Подключение к временной базе от имени роли с ограниченными правами.
    pub async fn connect_as(&self, role: Role) -> Database {
        let password = self.role_password().await;
        let options = self
            .admin_options()
            .username(role.name())
            .password(&password);
        Database::connect_pg(options, 2, TIMEOUT)
            .await
            .expect("подключение роли")
    }

    /// Удаляет временную базу.
    pub async fn drop_database(self) {
        self.admin.close().await;
        let maintenance = Database::connect_pg(self.server.clone(), 1, TIMEOUT)
            .await
            .expect("тестовый сервер недоступен");
        sqlx::raw_sql(AssertSqlSafe(format!(
            "DROP DATABASE IF EXISTS {} WITH (FORCE)",
            self.name
        )))
        .execute(maintenance.pool())
        .await
        .expect("DROP DATABASE");
        maintenance.close().await;
    }

    /// Выполняет SQL от имени администратора базы (для испытаний подмены данных).
    ///
    /// # Errors
    /// Ошибка базы.
    pub async fn execute_as_admin(&self, sql: &str) -> Result<u64, sqlx::Error> {
        Ok(sqlx::raw_sql(AssertSqlSafe(sql.to_owned()))
            .execute(self.admin.pool())
            .await?
            .rows_affected())
    }
}
