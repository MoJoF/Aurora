//! Испытания слоя хранения на настоящем PostgreSQL (`STORAGE_V1.md` §11).
//! Без `AURORA_TEST_DATABASE_URL` пропускаются (см. `aurora_storage::testing`).
#![cfg(feature = "testing")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use aurora_storage::roles::Role;
use aurora_storage::system::{InstanceEnvironment, InstanceStatus, NewInstance, NodeName};
use aurora_storage::testing::TestDatabase;
use aurora_storage::{ConnectOptions, Database, SchemaError, StorageError, Uuid, schema};

fn new_instance(aurora_id: Uuid) -> NewInstance {
    NewInstance {
        aurora_id,
        environment: InstanceEnvironment::Test,
        node: NodeName::new("test-node").unwrap(),
        core_version: "0.0.1".into(),
    }
}

#[tokio::test]
async fn migrations_apply_once_and_schema_verifies() {
    let Some(db) = TestDatabase::create().await else {
        return;
    };
    assert!(matches!(
        schema::verify(db.admin()).await,
        Err(StorageError::Schema(SchemaError::NotInitialized))
    ));
    let applied = schema::migrate(db.admin()).await.unwrap();
    let all: Vec<i64> = schema::MIGRATOR.iter().map(|m| m.version).collect();
    assert_eq!(applied, all);
    assert_eq!(applied.last(), Some(&schema::expected_version()));
    assert_eq!(
        schema::migrate(db.admin()).await.unwrap(),
        Vec::<i64>::new()
    );
    assert_eq!(
        schema::verify(db.admin()).await.unwrap(),
        schema::expected_version()
    );
    db.drop_database().await;
}

#[tokio::test]
async fn schema_drift_is_detected() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let version = schema::expected_version();

    sqlx::query("UPDATE _sqlx_migrations SET checksum = '\\x00'::bytea WHERE version = $1")
        .bind(version)
        .execute(&admin_pool(&db).await)
        .await
        .unwrap();
    assert!(matches!(
        schema::verify(db.admin()).await,
        Err(StorageError::Schema(SchemaError::Modified(v))) if v == version
    ));

    sqlx::query(
        "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
         VALUES (999999, 'чужая', true, '\\x01'::bytea, 0)",
    )
    .execute(&admin_pool(&db).await)
    .await
    .unwrap();
    sqlx::query("DELETE FROM _sqlx_migrations WHERE version = $1")
        .bind(version)
        .execute(&admin_pool(&db).await)
        .await
        .unwrap();
    assert!(matches!(
        schema::verify(db.admin()).await,
        Err(StorageError::Schema(SchemaError::Unknown(v))) if v == vec![999999]
    ));
    // Программа отказывается применять миграции к схеме новее себя.
    assert!(matches!(
        schema::migrate(db.admin()).await,
        Err(StorageError::Migration(_))
    ));
    db.drop_database().await;
}

async fn admin_pool(db: &TestDatabase) -> sqlx::PgPool {
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(db.admin_options())
        .await
        .unwrap()
}

#[tokio::test]
async fn data_persists_and_versions_advance() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let app = db.connect_as(Role::App).await;
    let aurora_id = db.stub_identity().await;
    assert_eq!(
        schema::verify(&app).await.unwrap(),
        schema::expected_version()
    );

    let mut tx = app.begin().await.unwrap();
    let created = tx
        .instances()
        .register(&new_instance(aurora_id))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(created.status, InstanceStatus::Running);
    assert_eq!(created.version, 1);
    assert_eq!(created.id.get_version_num(), 7);
    assert_eq!(created.aurora_id, Some(aurora_id));

    let mut tx = app.begin().await.unwrap();
    let seen = tx.instances().heartbeat(created.id, 1).await.unwrap();
    let stopped = tx
        .instances()
        .mark_stopped(created.id, seen.version)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(stopped.version, 3);
    assert_eq!(stopped.status, InstanceStatus::Stopped);
    assert!(stopped.stopped_at_ms.is_some());
    app.close().await;

    // Новое подключение видит сохранённые данные.
    let other = db.connect_as(Role::App).await;
    let mut tx = other.begin().await.unwrap();
    let read = tx.instances().get(created.id).await.unwrap().unwrap();
    assert_eq!(read, stopped);
    drop(tx);
    other.close().await;
    db.drop_database().await;
}

#[tokio::test]
async fn uncommitted_transaction_is_rolled_back() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let app = db.connect_as(Role::App).await;
    let aurora_id = db.stub_identity().await;

    let mut tx = app.begin().await.unwrap();
    let dropped = tx
        .instances()
        .register(&new_instance(aurora_id))
        .await
        .unwrap();
    drop(tx);
    let mut tx = app.begin().await.unwrap();
    let explicit = tx
        .instances()
        .register(&new_instance(aurora_id))
        .await
        .unwrap();
    tx.rollback().await.unwrap();

    let mut tx = app.begin().await.unwrap();
    assert!(tx.instances().get(dropped.id).await.unwrap().is_none());
    assert!(tx.instances().get(explicit.id).await.unwrap().is_none());
    drop(tx);
    app.close().await;
    db.drop_database().await;
}

#[tokio::test]
async fn concurrent_change_is_a_conflict() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let app = db.connect_as(Role::App).await;
    let aurora_id = db.stub_identity().await;
    let mut tx = app.begin().await.unwrap();
    let created = tx
        .instances()
        .register(&new_instance(aurora_id))
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let mut tx = app.begin().await.unwrap();
    tx.instances().heartbeat(created.id, 1).await.unwrap();
    tx.commit().await.unwrap();
    // Устаревшая версия.
    let mut tx = app.begin().await.unwrap();
    assert!(matches!(
        tx.instances().heartbeat(created.id, 1).await,
        Err(StorageError::Conflict(_))
    ));
    drop(tx);
    let mut tx = app.begin().await.unwrap();
    assert!(matches!(
        tx.instances()
            .heartbeat(aurora_storage::Uuid::now_v7(), 1)
            .await,
        Err(StorageError::NotFound(_))
    ));
    drop(tx);
    app.close().await;
    db.drop_database().await;
}

#[tokio::test]
async fn invalid_data_is_rejected_by_code_and_by_database() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let app = db.connect_as(Role::App).await;
    let aurora_id = db.stub_identity().await;
    let mut tx = app.begin().await.unwrap();
    let mut bad = new_instance(aurora_id);
    bad.core_version = String::new();
    assert!(matches!(
        tx.instances().register(&bad).await,
        Err(StorageError::Validation(_))
    ));
    drop(tx);

    // В обход проверок кода: ограничения базы.
    let pool = admin_pool(&db).await;
    let error = sqlx::query(
        "INSERT INTO system.instances (id, environment, node, core_version, status) \
         VALUES (gen_random_uuid(), 'test', 'bad node', '1', 'running')",
    )
    .execute(&pool)
    .await
    .unwrap_err();
    assert!(
        matches!(StorageError::from(error), StorageError::Validation(m) if m.contains("instances_node_check"))
    );
    let error = sqlx::query(
        "INSERT INTO system.instances (id, environment, node, core_version, status, stopped_at) \
         VALUES (gen_random_uuid(), 'test', 'n', '1', 'running', now())",
    )
    .execute(&pool)
    .await
    .unwrap_err();
    assert!(matches!(
        StorageError::from(error),
        StorageError::Validation(_)
    ));
    app.close().await;
    db.drop_database().await;
}

#[tokio::test]
async fn roles_have_least_privilege() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let app = db.connect_as(Role::App).await;
    let aurora_id = db.stub_identity().await;
    let mut tx = app.begin().await.unwrap();
    tx.instances()
        .register(&new_instance(aurora_id))
        .await
        .unwrap();
    tx.commit().await.unwrap();

    for statement in [
        "DELETE FROM system.instances",
        "CREATE TABLE system.evil (x int)",
        "CREATE TABLE public.evil (x int)",
        "DROP TABLE system.instances",
        "DELETE FROM _sqlx_migrations",
    ] {
        let error = sqlx::raw_sql(statement)
            .execute(&app_pool(&db, Role::App).await)
            .await
            .unwrap_err();
        assert!(
            matches!(StorageError::from(error), StorageError::Permission(_)),
            "{statement} должен быть запрещён ядру"
        );
    }

    let backup = app_pool(&db, Role::Backup).await;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM system.instances")
        .fetch_one(&backup)
        .await
        .unwrap();
    assert_eq!(count, 1);
    let error = sqlx::raw_sql("UPDATE system.instances SET node = 'x'")
        .execute(&backup)
        .await
        .unwrap_err();
    assert!(matches!(
        StorageError::from(error),
        StorageError::Permission(_)
    ));
    app.close().await;
    db.drop_database().await;
}

async fn app_pool(db: &TestDatabase, role: Role) -> sqlx::PgPool {
    let password = db.role_password().await;
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(db.admin_options().username(role.name()).password(&password))
        .await
        .unwrap()
}

#[tokio::test]
async fn wrong_password_and_unreachable_server() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    db.role_password().await;
    let wrong = Database::connect_pg(
        db.admin_options()
            .username(Role::App.name())
            .password("wrong-password-123456"),
        1,
        Duration::from_secs(5),
    )
    .await
    .unwrap_err();
    assert!(matches!(wrong, StorageError::Permission(_)), "{wrong}");
    assert!(!wrong.is_transient());

    // Порт, на котором никто не слушает: временная ошибка, повтор ограничен сроком.
    let options = ConnectOptions {
        host: "127.0.0.1".into(),
        port: 1,
        database: "x".into(),
        user: "x".into(),
        max_connections: 1,
        acquire_timeout: Duration::from_secs(1),
        statement_timeout: Duration::from_secs(1),
        application_name: "test".into(),
    };
    let started = std::time::Instant::now();
    let error = Database::connect_with_retry(&options, "x", Duration::from_secs(2))
        .await
        .unwrap_err();
    assert!(error.is_transient(), "{error}");
    assert!(started.elapsed() < Duration::from_secs(10));
    db.drop_database().await;
}
