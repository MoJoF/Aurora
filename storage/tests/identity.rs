//! Испытания области `identity` на настоящем PostgreSQL (`IDENTITY_V1.md` §10).
//! Подписи здесь не проверяются (это делает `aurora-identity`): только хранение, права и ограничения.
#![cfg(feature = "testing")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use aurora_storage::identity::{self, EventRecord, HASH_LEN, Head, SIGNATURE_LEN};
use aurora_storage::roles::Role;
use aurora_storage::testing::TestDatabase;
use aurora_storage::{StorageError, Uuid, schema};

fn event(seq: i64, recorded_at_ms: i64, fill: u8) -> EventRecord {
    EventRecord {
        seq,
        event_id: Uuid::now_v7(),
        event_type: if seq == 1 {
            "identity.created".into()
        } else {
            "key.rotated".into()
        },
        recorded_at_ms,
        payload: format!("{{\"seq\":{seq}}}").into_bytes(),
        hash: vec![fill; HASH_LEN],
        signature: vec![fill; SIGNATURE_LEN],
    }
}

fn head(version: i64) -> Head {
    Head {
        identity_version: version,
        key_version: i32::try_from(version).unwrap(),
    }
}

#[tokio::test]
async fn identity_is_created_once_and_history_only_grows() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let app = db.connect_as(Role::App).await;
    let aurora_id = Uuid::now_v7();

    let mut tx = app.begin().await.unwrap();
    let now = tx.identity().now_ms().await.unwrap();
    let genesis = event(1, now, 1);
    let created = tx
        .identity()
        .create(aurora_id, "Аврора", &genesis, &head(1))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(created.aurora_id, aurora_id);
    assert_eq!(created.official_name, "Аврора");
    assert_eq!(created.created_at_ms, now);
    assert_eq!((created.head_seq, created.version), (1, 1));
    assert_eq!(created.head_hash, genesis.hash);

    // Вторая идентичность невозможна — ни с тем же, ни с другим идентификатором.
    for other in [aurora_id, Uuid::now_v7()] {
        let mut tx = app.begin().await.unwrap();
        let error = tx
            .identity()
            .create(other, "Аврора", &event(1, now, 9), &head(1))
            .await
            .unwrap_err();
        assert!(matches!(error, StorageError::Conflict(_)), "{error}");
    }

    let second = event(2, now + 5, 2);
    let mut tx = app.begin().await.unwrap();
    let updated = tx
        .identity()
        .append(aurora_id, 1, &second, &head(2))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        (updated.head_seq, updated.version, updated.key_version),
        (2, 2, 2)
    );

    // Устаревшая версия записи и пропуск номера — конфликт; ничего не записано.
    for (expected, seq) in [(1, 3), (2, 4)] {
        let mut tx = app.begin().await.unwrap();
        let error = tx
            .identity()
            .append(aurora_id, expected, &event(seq, now + 9, 3), &head(seq))
            .await
            .unwrap_err();
        assert!(matches!(error, StorageError::Conflict(_)), "{error}");
    }
    let mut tx = app.begin().await.unwrap();
    let error = tx
        .identity()
        .append(Uuid::now_v7(), 2, &event(3, now, 3), &head(3))
        .await
        .unwrap_err();
    assert!(matches!(error, StorageError::NotFound(_)), "{error}");
    drop(tx);

    let mut tx = app.begin().await.unwrap();
    let events = tx.identity().events(aurora_id).await.unwrap();
    drop(tx);
    assert_eq!(events, vec![genesis, second]);
    app.close().await;
    db.drop_database().await;
}

#[tokio::test]
async fn core_role_cannot_rewrite_identity_or_history() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    db.stub_identity().await;
    let password = db.role_password().await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(
            db.admin_options()
                .username(Role::App.name())
                .password(&password),
        )
        .await
        .unwrap();
    for statement in [
        "UPDATE identity.aurora SET aurora_id = gen_random_uuid()",
        "UPDATE identity.aurora SET official_name = 'Другая'",
        "UPDATE identity.aurora SET created_at = now()",
        "UPDATE identity.events SET payload = 'x'::bytea",
        "DELETE FROM identity.events",
        "DELETE FROM identity.aurora",
        "TRUNCATE identity.events",
        "DROP TABLE identity.events",
    ] {
        let error = sqlx::raw_sql(statement).execute(&pool).await.unwrap_err();
        assert!(
            matches!(StorageError::from(error), StorageError::Permission(_)),
            "{statement} должен быть запрещён ядру"
        );
    }
    // Разрешённые столбцы вершины истории ядро изменять может.
    sqlx::raw_sql("UPDATE identity.aurora SET version = version + 1")
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    db.drop_database().await;
}

#[tokio::test]
async fn database_rejects_malformed_identity_data() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let aurora_id = db.stub_identity().await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(db.admin_options())
        .await
        .unwrap();
    // Даже администратор не создаст вторую строку идентичности и событие с неверной формой.
    let second = sqlx::query(
        "INSERT INTO identity.aurora (aurora_id, official_name, created_at, identity_version, \
         key_version, head_seq, head_hash) VALUES (gen_random_uuid(), 'X', now(), 1, 1, 1, $1)",
    )
    .bind(vec![0u8; 32])
    .execute(&pool)
    .await
    .unwrap_err();
    assert!(matches!(
        StorageError::from(second),
        StorageError::Conflict(_)
    ));
    for (hash_len, signature_len) in [(31, 64), (32, 63)] {
        let error = sqlx::query(
            "INSERT INTO identity.events (aurora_id, seq, event_id, event_type, recorded_at, payload, \
             hash, signature) VALUES ($1, 2, gen_random_uuid(), 'key.rotated', now(), 'x', $2, $3)",
        )
        .bind(aurora_id)
        .bind(vec![7u8; hash_len])
        .bind(vec![7u8; signature_len])
        .execute(&pool)
        .await
        .unwrap_err();
        assert!(matches!(
            StorageError::from(error),
            StorageError::Validation(_)
        ));
    }
    pool.close().await;
    db.drop_database().await;
}

#[tokio::test]
async fn migration_of_non_empty_database_keeps_data() {
    let Some(db) = TestDatabase::migrated_to(1).await else {
        return;
    };
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(db.admin_options())
        .await
        .unwrap();
    let old_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO system.instances (id, environment, node, core_version, status) \
         VALUES ($1, 'test', 'old-node', '0.0.1', 'running')",
    )
    .bind(old_id)
    .execute(&pool)
    .await
    .unwrap();
    let mut conn = pool.acquire().await.unwrap();
    assert!(identity::read_all(&mut conn).await.unwrap().is_none());
    drop(conn);

    let rest: Vec<i64> = schema::MIGRATOR
        .iter()
        .map(|m| m.version)
        .filter(|v| *v > 1)
        .collect();
    assert_eq!(schema::migrate(db.admin()).await.unwrap(), rest);
    assert_eq!(
        schema::verify(db.admin()).await.unwrap(),
        schema::expected_version()
    );

    let mut tx = db.admin().begin().await.unwrap();
    let kept = tx.instances().get(old_id).await.unwrap().unwrap();
    drop(tx);
    assert_eq!(kept.node, "old-node");
    assert_eq!(kept.aurora_id, None);
    let mut conn = pool.acquire().await.unwrap();
    assert!(identity::read_all(&mut conn).await.unwrap().is_none());
    drop(conn);

    let aurora_id = db.stub_identity().await;
    let mut conn = pool.acquire().await.unwrap();
    let (record, events) = identity::read_all(&mut conn).await.unwrap().unwrap();
    drop(conn);
    assert_eq!(record.aurora_id, aurora_id);
    assert_eq!(events.len(), 1);
    pool.close().await;
    db.drop_database().await;
}
