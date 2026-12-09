//! Компонент `storage` в составе ядра на настоящем PostgreSQL (`STORAGE_V1.md` §9, §11).
//! Без `AURORA_TEST_DATABASE_URL` пропускаются.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use aurora_core::secret::Secret;
use aurora_core::storage::{StorageComponent, StorageSettings};
use aurora_core::{ErrorCategory, Launcher, LauncherSettings, RestartPolicy};
use aurora_storage::ConnectOptions;
use aurora_storage::roles::Role;
use aurora_storage::system::{InstanceEnvironment, NodeName};
use aurora_storage::testing::TestDatabase;

fn launcher() -> Launcher {
    Launcher::new(LauncherSettings {
        operation_timeout: Duration::from_secs(10),
        event_bus_capacity: 64,
        health_check_interval: Duration::from_millis(200),
        restart_policy: RestartPolicy {
            max_restarts: 0,
            window: Duration::from_secs(60),
        },
    })
}

fn settings(db: &TestDatabase) -> StorageSettings {
    let admin = db.admin_options();
    StorageSettings::new(
        ConnectOptions {
            host: admin.get_host().to_owned(),
            port: admin.get_port(),
            database: db.name().to_owned(),
            user: Role::App.name().to_owned(),
            max_connections: 2,
            acquire_timeout: Duration::from_secs(5),
            statement_timeout: Duration::from_secs(5),
            application_name: "aurora-core-test".into(),
        },
        Duration::from_secs(3),
        InstanceEnvironment::Test,
        NodeName::new("test-node").unwrap(),
    )
}

async fn rows(db: &TestDatabase) -> Vec<(String, i64)> {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(db.admin_options())
        .await
        .unwrap();
    sqlx::query_as("SELECT status, version FROM system.instances")
        .fetch_all(&pool)
        .await
        .unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn instance_is_registered_kept_alive_and_stopped() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let password = db.role_password().await;
    let mut launcher = launcher();
    launcher
        .add(Box::new(
            StorageComponent::new(settings(&db), Secret::new(password)).unwrap(),
        ))
        .unwrap();
    launcher
        .run(tokio::time::sleep(Duration::from_millis(1200)))
        .await
        .unwrap();
    let rows = rows(&db).await;
    assert_eq!(rows.len(), 1);
    let (status, version) = &rows[0];
    assert_eq!(status, "stopped");
    // Регистрация, хотя бы одна отметка исправности, остановка.
    assert!(*version >= 3, "версия {version}");
    db.drop_database().await;
}

#[tokio::test(flavor = "current_thread")]
async fn outdated_schema_stops_startup_with_configuration_error() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let password = db.role_password().await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(db.admin_options())
        .await
        .unwrap();
    sqlx::query("DELETE FROM _sqlx_migrations")
        .execute(&pool)
        .await
        .unwrap();
    let mut launcher = launcher();
    launcher
        .add(Box::new(
            StorageComponent::new(settings(&db), Secret::new(password)).unwrap(),
        ))
        .unwrap();
    let error = launcher.run(std::future::pending()).await.unwrap_err();
    assert_eq!(error.category(), ErrorCategory::Configuration, "{error}");
    assert_eq!(error.exit_code(), 78);
    assert!(rows(&db).await.is_empty());
    db.drop_database().await;
}

#[tokio::test(flavor = "current_thread")]
async fn wrong_password_is_a_permission_error() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    db.role_password().await;
    let mut launcher = launcher();
    launcher
        .add(Box::new(
            StorageComponent::new(settings(&db), Secret::new("not-the-password-1234".into()))
                .unwrap(),
        ))
        .unwrap();
    let error = launcher.run(std::future::pending()).await.unwrap_err();
    assert_eq!(error.category(), ErrorCategory::Permission, "{error}");
    assert!(!error.to_string().contains("not-the-password-1234"));
    db.drop_database().await;
}
