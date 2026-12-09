//! Компоненты `storage`, `identity`, `personality` и `memory` в составе ядра на настоящем PostgreSQL
//! (`STORAGE_V1.md` §9, §11; `IDENTITY_V1.md` §6, §9; `PERSONALITY_V1.md` §5, §7; `MEMORY_V1.md` §11).
//! Без `AURORA_TEST_DATABASE_URL` пропускаются.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use aurora_core::identity::IdentityComponent;
use aurora_core::memory::MemoryComponent;
use aurora_core::personality::PersonalityComponent;
use aurora_core::secret::Secret;
use aurora_core::storage::{StorageComponent, StorageSettings};
use aurora_core::{ErrorCategory, Launcher, LauncherSettings, RestartPolicy};
use aurora_identity::IdentitySigningKey;
use aurora_personality::InitialProfile;
use aurora_storage::roles::Role;
use aurora_storage::system::{InstanceEnvironment, NodeName};
use aurora_storage::testing::TestDatabase;
use aurora_storage::{ConnectOptions, Uuid};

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

/// Ядро с компонентами `storage`, `identity`, `personality` и `memory`, как в `main.rs`.
fn system(db: &TestDatabase, password: String, key: IdentitySigningKey) -> Launcher {
    let mut launcher = launcher();
    let storage = StorageComponent::new(settings(db), Secret::new(password)).unwrap();
    let identity = IdentityComponent::new(
        key,
        storage.handle(),
        InstanceEnvironment::Test,
        NodeName::new("test-node").unwrap(),
    )
    .unwrap();
    let personality = PersonalityComponent::new(storage.handle()).unwrap();
    let memory = MemoryComponent::new(storage.handle()).unwrap();
    // Сначала зависимые: порядок запуска задают зависимости, а не порядок добавления.
    launcher.add(Box::new(memory)).unwrap();
    launcher.add(Box::new(personality)).unwrap();
    launcher.add(Box::new(identity)).unwrap();
    launcher.add(Box::new(storage)).unwrap();
    launcher
}

async fn admin_pool(db: &TestDatabase) -> sqlx::PgPool {
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(db.admin_options())
        .await
        .unwrap()
}

async fn instances(db: &TestDatabase) -> Vec<(String, i64, Option<Uuid>)> {
    sqlx::query_as("SELECT status, version, aurora_id FROM system.instances ORDER BY started_at")
        .fetch_all(&admin_pool(db).await)
        .await
        .unwrap()
}

/// Сигнал остановки для запусков, которые должны завершиться ошибкой: если ядро всё же запустилось,
/// оно штатно остановится, и тест упадёт на `unwrap_err`, а не зависнет.
fn no_start_expected() -> tokio::time::Sleep {
    tokio::time::sleep(Duration::from_secs(15))
}

/// Идентичность и начальный профиль личности, созданные «владельцем»; возвращает идентификатор и ключ.
async fn create_identity(db: &TestDatabase) -> (Uuid, IdentitySigningKey) {
    let (aurora_id, key) = create_identity_only(db).await;
    let app = db.connect_as(Role::App).await;
    aurora_personality::create(&app, &key, InitialProfile::builtin().unwrap(), None)
        .await
        .unwrap();
    app.close().await;
    (aurora_id, key)
}

/// Только идентичность, без личности.
async fn create_identity_only(db: &TestDatabase) -> (Uuid, IdentitySigningKey) {
    let key = IdentitySigningKey::generate().unwrap();
    let app = db.connect_as(Role::App).await;
    let identity = aurora_identity::create(&app, &key, None).await.unwrap();
    app.close().await;
    (identity.aurora_id, key)
}

fn same_key(key: &IdentitySigningKey) -> IdentitySigningKey {
    IdentitySigningKey::from_secret_file(&key.to_secret_file()).unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn instance_represents_identity_and_restart_keeps_it() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let password = db.role_password().await;
    let (aurora_id, key) = create_identity(&db).await;

    for _ in 0..2 {
        system(&db, password.clone(), same_key(&key))
            .run(tokio::time::sleep(Duration::from_millis(1200)))
            .await
            .unwrap();
    }
    let rows = instances(&db).await;
    assert_eq!(rows.len(), 2);
    for (status, version, instance_identity) in &rows {
        assert_eq!(status, "stopped");
        // Регистрация, хотя бы одна отметка исправности, остановка.
        assert!(*version >= 3, "версия {version}");
        assert_eq!(*instance_identity, Some(aurora_id));
    }
    // Повторный запуск не создал новую идентичность.
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM identity.aurora")
        .fetch_one(&admin_pool(&db).await)
        .await
        .unwrap();
    assert_eq!(count, 1);
    db.drop_database().await;
}

#[tokio::test(flavor = "current_thread")]
async fn core_never_creates_identity() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let password = db.role_password().await;
    let error = system(&db, password, IdentitySigningKey::generate().unwrap())
        .run(no_start_expected())
        .await
        .unwrap_err();
    assert_eq!(error.category(), ErrorCategory::Configuration, "{error}");
    assert_eq!(error.exit_code(), 78);
    assert!(
        error.to_string().contains("aurora identity init"),
        "{error}"
    );
    assert!(instances(&db).await.is_empty());
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM identity.aurora")
        .fetch_one(&admin_pool(&db).await)
        .await
        .unwrap();
    assert_eq!(count, 0);
    db.drop_database().await;
}

#[tokio::test(flavor = "current_thread")]
async fn foreign_or_retired_key_and_tampering_stop_the_core() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let password = db.role_password().await;
    let (_, key) = create_identity(&db).await;

    // Чужой ключ.
    let error = system(
        &db,
        password.clone(),
        IdentitySigningKey::generate().unwrap(),
    )
    .run(no_start_expected())
    .await
    .unwrap_err();
    assert_eq!(error.category(), ErrorCategory::Critical, "{error}");

    // Прежний ключ после смены.
    let next = IdentitySigningKey::generate().unwrap();
    let app = db.connect_as(Role::App).await;
    aurora_identity::rotate_key(&app, &key, &next, None)
        .await
        .unwrap();
    app.close().await;
    let error = system(&db, password.clone(), same_key(&key))
        .run(no_start_expected())
        .await
        .unwrap_err();
    assert_eq!(error.category(), ErrorCategory::Critical, "{error}");
    assert!(error.to_string().contains("версии 1"), "{error}");

    // Подмена истории администратором базы.
    sqlx::query(
        "UPDATE identity.events SET signature = decode(repeat('00', 64), 'hex') WHERE seq = 2",
    )
    .execute(&admin_pool(&db).await)
    .await
    .unwrap();
    let error = system(&db, password, same_key(&next))
        .run(no_start_expected())
        .await
        .unwrap_err();
    assert_eq!(error.category(), ErrorCategory::Critical, "{error}");
    assert!(instances(&db).await.is_empty());
    db.drop_database().await;
}

#[tokio::test(flavor = "current_thread")]
async fn outdated_schema_stops_startup_with_configuration_error() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let password = db.role_password().await;
    let (_, key) = create_identity(&db).await;
    sqlx::query("DELETE FROM _sqlx_migrations")
        .execute(&admin_pool(&db).await)
        .await
        .unwrap();
    let error = system(&db, password, key)
        .run(no_start_expected())
        .await
        .unwrap_err();
    assert_eq!(error.category(), ErrorCategory::Configuration, "{error}");
    assert_eq!(error.exit_code(), 78);
    assert!(instances(&db).await.is_empty());
    db.drop_database().await;
}

#[tokio::test(flavor = "current_thread")]
async fn wrong_password_is_a_permission_error() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    db.role_password().await;
    let error = system(
        &db,
        "not-the-password-1234".into(),
        IdentitySigningKey::generate().unwrap(),
    )
    .run(no_start_expected())
    .await
    .unwrap_err();
    assert_eq!(error.category(), ErrorCategory::Permission, "{error}");
    assert!(!error.to_string().contains("not-the-password-1234"));
    db.drop_database().await;
}

#[tokio::test(flavor = "current_thread")]
async fn core_never_creates_personality() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let password = db.role_password().await;
    let (_, key) = create_identity_only(&db).await;
    let error = system(&db, password, key)
        .run(no_start_expected())
        .await
        .unwrap_err();
    assert_eq!(error.category(), ErrorCategory::Configuration, "{error}");
    assert_eq!(error.exit_code(), 78);
    assert!(
        error.to_string().contains("aurora personality init"),
        "{error}"
    );
    assert!(instances(&db).await.is_empty());
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM personality.events")
        .fetch_one(&admin_pool(&db).await)
        .await
        .unwrap();
    assert_eq!(count, 0);
    db.drop_database().await;
}

#[tokio::test(flavor = "current_thread")]
async fn tampered_personality_stops_the_core() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let password = db.role_password().await;
    let (_, key) = create_identity(&db).await;
    // Администратор базы делает Аврору «вспыльчивой»: подмена обнаруживается при запуске.
    sqlx::query(
        "UPDATE personality.events SET payload = convert_to(replace(convert_from(payload, 'UTF8'), \
         '\"strength\":25', '\"strength\":90'), 'UTF8')",
    )
    .execute(&admin_pool(&db).await)
    .await
    .unwrap();
    let error = system(&db, password, key)
        .run(no_start_expected())
        .await
        .unwrap_err();
    assert_eq!(error.category(), ErrorCategory::Critical, "{error}");
    assert_eq!(error.exit_code(), 70);
    assert!(instances(&db).await.is_empty());
    db.drop_database().await;
}

#[tokio::test(flavor = "current_thread")]
async fn memory_is_verified_at_startup_and_tampering_stops_the_core() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let password = db.role_password().await;
    let (aurora_id, key) = create_identity(&db).await;
    let app = db.connect_as(Role::App).await;
    let new: aurora_memory::NewMemory = serde_json::from_str(
        r#"{"kind":"fact","summary":"Владелец любит джаз","basis":"reported"}"#,
    )
    .unwrap();
    aurora_memory::remember(
        &app,
        &key,
        aurora_memory::Initiator::OwnerConsole,
        new,
        None,
    )
    .await
    .unwrap();
    app.close().await;

    // Верная память не мешает запуску.
    system(&db, password.clone(), same_key(&key))
        .run(tokio::time::sleep(Duration::from_millis(1200)))
        .await
        .unwrap();
    let rows = instances(&db).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].2, Some(aurora_id));

    // Администратор базы подменяет воспоминание: ядро не запускается.
    sqlx::query("UPDATE memory.records SET summary = 'Владелец любит рэп'")
        .execute(&admin_pool(&db).await)
        .await
        .unwrap();
    let error = system(&db, password, key)
        .run(no_start_expected())
        .await
        .unwrap_err();
    assert_eq!(error.category(), ErrorCategory::Critical, "{error}");
    assert_eq!(error.exit_code(), 70);
    assert!(error.to_string().contains("целостность памяти"), "{error}");
    db.drop_database().await;
}

/// Снимок преемственности (`CONTINUITY_V1.md` §3–4): строится только из проверенного состояния, сравнение
/// различает «то же», «продолжено» и утрату; подмена в обход истории не даёт построить снимок.
#[tokio::test]
async fn continuity_snapshot_is_taken_from_verified_state_and_compared() {
    use aurora_core::continuity::{self, ContinuityError, Outcome, Verdict};

    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let app = db.connect_as(Role::App).await;
    let at = || "2026-12-09T00:00:00Z".to_owned();
    // Без идентичности снимка нет.
    assert!(matches!(
        continuity::take(&app, at()).await.unwrap_err(),
        ContinuityError::Identity(aurora_identity::IdentityError::NotCreated)
    ));
    app.close().await;

    let (aurora_id, key) = create_identity_only(&db).await;
    let app = db.connect_as(Role::App).await;
    let before_personality = continuity::take(&app, at()).await.unwrap();
    assert_eq!(before_personality.snapshot.aurora_id, aurora_id.to_string());
    assert!(before_personality.snapshot.personality.is_none());
    assert!(before_personality.snapshot.memory.is_none());

    aurora_personality::create(&app, &key, InitialProfile::builtin().unwrap(), None)
        .await
        .unwrap();
    let remember = |summary: &str| {
        let new: aurora_memory::NewMemory = serde_json::from_str(&format!(
            r#"{{"kind":"fact","summary":"{summary}","basis":"confirmed"}}"#
        ))
        .unwrap();
        aurora_memory::remember(
            &app,
            &key,
            aurora_memory::Initiator::OwnerConsole,
            new,
            None,
        )
    };
    remember("Владелец любит джаз").await.unwrap();
    let saved = continuity::take(&app, at()).await.unwrap();
    let memory = saved.snapshot.memory.clone().unwrap();
    assert_eq!((memory.events, memory.memories["active"]), (1, 1));
    assert!(continuity::validate(&saved.snapshot).is_ok());

    // То же состояние — «то же»; снимок до личности — «продолжено».
    let now = continuity::take(&app, at()).await.unwrap();
    assert_eq!(
        continuity::compare(&saved.snapshot, &now).status,
        Verdict::Identical
    );
    let result = continuity::compare(&before_personality.snapshot, &now);
    assert_eq!(result.status, Verdict::Continued);
    assert_eq!(result.personality.unwrap().result, Outcome::Continued);

    // Новое воспоминание — «продолжено».
    remember("Владелец любит звёзды").await.unwrap();
    let now = continuity::take(&app, at()).await.unwrap();
    let result = continuity::compare(&saved.snapshot, &now);
    assert_eq!(result.status, Verdict::Continued);
    assert_eq!(result.memory.unwrap().current_events, 2);
    // Обратное сравнение (снимок новее базы) — утрата.
    let result = continuity::compare(&now.snapshot, &saved);
    assert_eq!(result.status, Verdict::Broken);
    assert_eq!(result.memory.unwrap().result, Outcome::Lost);

    // Подмена воспоминания администратором базы: снимок не строится.
    sqlx::query(
        "UPDATE memory.records SET summary = 'Владелец любит рэп' WHERE summary LIKE '%джаз%'",
    )
    .execute(&admin_pool(&db).await)
    .await
    .unwrap();
    assert!(matches!(
        continuity::take(&app, at()).await.unwrap_err(),
        ContinuityError::Memory(_)
    ));
    app.close().await;
    db.drop_database().await;
}
