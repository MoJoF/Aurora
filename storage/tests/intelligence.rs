//! Испытания области `intelligence` (журнал обращений к моделям) на настоящем PostgreSQL
//! (`AI_GATEWAY_V1.md` §10): запись и чтение, итоги, ограничения, права ядра.
#![cfg(feature = "testing")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use aurora_storage::intelligence::{AttemptRow, RequestRow};
use aurora_storage::roles::Role;
use aurora_storage::testing::TestDatabase;
use aurora_storage::{StorageError, Uuid};

async fn role_pool(db: &TestDatabase, role: Role) -> sqlx::PgPool {
    let password = db.role_password().await;
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(db.admin_options().username(role.name()).password(&password))
        .await
        .unwrap()
}

fn attempt(model_id: &str, number: i16, error: Option<&str>) -> AttemptRow {
    AttemptRow {
        model_id: model_id.into(),
        number,
        error: error.map(Into::into),
        duration_ms: 100,
    }
}

fn ok_row(model_id: &str, cost_micro: i64) -> RequestRow {
    RequestRow {
        request_id: Uuid::now_v7(),
        correlation_id: Uuid::now_v7(),
        initiator: "owner".into(),
        model_id: Some(model_id.into()),
        provider_model: Some(model_id.into()),
        outcome: "ok".into(),
        input_cached_tokens: 10,
        input_uncached_tokens: 20,
        output_tokens: 30,
        reasoning_tokens: 5,
        cost_micro,
        currency: Some("USD".into()),
        duration_ms: 1500,
        flags: vec!["length".into()],
        excluded_personal: 1,
        attempts: vec![
            attempt("primary", 1, Some("transient")),
            attempt(model_id, 1, None),
        ],
    }
}

fn failed_row() -> RequestRow {
    RequestRow {
        model_id: None,
        provider_model: None,
        outcome: "no_model".into(),
        input_cached_tokens: 0,
        input_uncached_tokens: 0,
        output_tokens: 0,
        reasoning_tokens: 0,
        cost_micro: 0,
        currency: None,
        flags: vec![],
        attempts: vec![],
        ..ok_row("x", 0)
    }
}

#[tokio::test]
async fn journal_round_trips_and_sums_usage() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let aurora_id = db.stub_identity().await;
    let app = db.connect_as(Role::App).await;

    let first = ok_row("fallback", 1_506);
    let second = ok_row("fallback", 494);
    let third = failed_row();
    let mut tx = app.begin().await.unwrap();
    for row in [&first, &second, &third] {
        tx.intelligence().insert(aurora_id, row).await.unwrap();
    }
    tx.commit().await.unwrap();

    let mut tx = app.begin().await.unwrap();
    let stored = tx
        .intelligence()
        .list(aurora_id, None, None, 10)
        .await
        .unwrap();
    assert_eq!(stored.len(), 3);
    assert_eq!(stored[0].row, first);
    assert_eq!(stored[2].row, third);
    let now = tx.identity().now_ms().await.unwrap();
    assert!((now - stored[0].recorded_at_ms).abs() < 60_000);

    // Период: всё записанное — до `now + 1`; после — ничего.
    let later = tx
        .intelligence()
        .list(aurora_id, Some(now + 1), None, 10)
        .await
        .unwrap();
    assert!(later.is_empty());

    let usage = tx
        .intelligence()
        .usage(aurora_id, None, None)
        .await
        .unwrap();
    assert_eq!(usage.len(), 2, "{usage:?}");
    let failed = &usage[0];
    assert_eq!(
        (failed.model_id.as_deref(), failed.requests, failed.failed),
        (None, 1, 1)
    );
    let ok = &usage[1];
    assert_eq!(ok.model_id.as_deref(), Some("fallback"));
    assert_eq!(ok.currency.as_deref(), Some("USD"));
    assert_eq!((ok.requests, ok.failed), (2, 0));
    assert_eq!(ok.cost_micro, 2_000);
    assert_eq!(
        (
            ok.input_cached_tokens,
            ok.input_uncached_tokens,
            ok.output_tokens,
            ok.reasoning_tokens
        ),
        (20, 40, 60, 10)
    );
    assert_eq!(ok.day.len(), 10);

    // Повтор идентификатора — конфликт; предел выборки проверяется.
    let error = tx
        .intelligence()
        .insert(aurora_id, &first)
        .await
        .unwrap_err();
    assert!(matches!(error, StorageError::Conflict(_)), "{error}");
    drop(tx);
    let mut tx = app.begin().await.unwrap();
    let error = tx
        .intelligence()
        .list(aurora_id, None, None, 0)
        .await
        .unwrap_err();
    assert!(matches!(error, StorageError::Validation(_)), "{error}");
    drop(tx);
    app.close().await;
    db.drop_database().await;
}

#[tokio::test]
async fn database_rejects_malformed_journal_rows() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let aurora_id = db.stub_identity().await;
    let app = db.connect_as(Role::App).await;
    let cases: Vec<(&str, RequestRow)> = vec![
        (
            "неизвестный инициатор",
            RequestRow {
                initiator: "model".into(),
                ..ok_row("a", 1)
            },
        ),
        (
            "неизвестный исход",
            RequestRow {
                outcome: "maybe".into(),
                ..ok_row("a", 1)
            },
        ),
        (
            "успех без модели поставщика",
            RequestRow {
                provider_model: None,
                ..ok_row("a", 1)
            },
        ),
        (
            "ошибка с моделью поставщика",
            RequestRow {
                outcome: "transient".into(),
                ..ok_row("a", 1)
            },
        ),
        (
            "неизвестный признак",
            RequestRow {
                flags: vec!["great".into()],
                ..ok_row("a", 1)
            },
        ),
        (
            "стоимость без валюты",
            RequestRow {
                currency: None,
                ..ok_row("a", 1)
            },
        ),
        (
            "валюта не код",
            RequestRow {
                currency: Some("usd".into()),
                ..ok_row("a", 1)
            },
        ),
        (
            "рассуждение больше выхода",
            RequestRow {
                reasoning_tokens: 31,
                ..ok_row("a", 1)
            },
        ),
        (
            "недопустимый id модели",
            RequestRow {
                model_id: Some("Model A".into()),
                ..ok_row("a", 1)
            },
        ),
        (
            "неизвестный класс ошибки попытки",
            RequestRow {
                attempts: vec![attempt("a", 1, Some("weird"))],
                ..ok_row("a", 1)
            },
        ),
        (
            "номер попытки 0",
            RequestRow {
                attempts: vec![attempt("a", 0, None)],
                ..ok_row("a", 1)
            },
        ),
        (
            "отрицательная стоимость",
            RequestRow {
                cost_micro: -1,
                ..ok_row("a", 1)
            },
        ),
    ];
    for (name, row) in cases {
        let mut tx = app.begin().await.unwrap();
        let error = tx.intelligence().insert(aurora_id, &row).await.unwrap_err();
        assert!(
            matches!(error, StorageError::Validation(_)),
            "{name}: {error}"
        );
        drop(tx);
    }
    // Запись о несуществующей идентичности не принимается.
    let mut tx = app.begin().await.unwrap();
    assert!(
        tx.intelligence()
            .insert(Uuid::now_v7(), &ok_row("a", 1))
            .await
            .is_err()
    );
    drop(tx);
    app.close().await;
    db.drop_database().await;
}

#[tokio::test]
async fn core_can_only_append_and_read_journal() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let aurora_id = db.stub_identity().await;
    let app = db.connect_as(Role::App).await;
    let mut tx = app.begin().await.unwrap();
    tx.intelligence()
        .insert(aurora_id, &ok_row("a", 1))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let pool = role_pool(&db, Role::App).await;

    for statement in [
        "UPDATE intelligence.requests SET cost_micro = 0",
        "UPDATE intelligence.requests SET outcome = 'ok'",
        "UPDATE intelligence.attempts SET error = NULL",
        "DELETE FROM intelligence.requests",
        "DELETE FROM intelligence.attempts",
        "TRUNCATE intelligence.requests CASCADE",
        "DROP TABLE intelligence.attempts",
    ] {
        let error = sqlx::raw_sql(statement).execute(&pool).await.unwrap_err();
        assert!(
            matches!(StorageError::from(error), StorageError::Permission(_)),
            "{statement} должен быть запрещён ядру"
        );
    }
    let mut tx = app.begin().await.unwrap();
    assert_eq!(
        tx.intelligence()
            .list(aurora_id, None, None, 10)
            .await
            .unwrap()
            .len(),
        1
    );
    drop(tx);

    pool.close().await;

    // Резервирование журнал читает (входит в копии), но не меняет.
    let backup = role_pool(&db, Role::Backup).await;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM intelligence.requests")
        .fetch_one(&backup)
        .await
        .unwrap();
    assert_eq!(count, 1);
    let error = sqlx::raw_sql("DELETE FROM intelligence.requests")
        .execute(&backup)
        .await
        .unwrap_err();
    assert!(matches!(
        StorageError::from(error),
        StorageError::Permission(_)
    ));
    backup.close().await;
    app.close().await;
    db.drop_database().await;
}
