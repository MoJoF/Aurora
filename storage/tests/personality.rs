//! Испытания области `personality` на настоящем PostgreSQL (`PERSONALITY_V1.md` §8).
//! Подписи и правила здесь не проверяются (это делает `aurora-personality`): только хранение, права и
//! ограничения.
#![cfg(feature = "testing")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use aurora_storage::identity::{EventRecord, HASH_LEN, SIGNATURE_LEN};
use aurora_storage::personality::{self, Stored};
use aurora_storage::roles::Role;
use aurora_storage::testing::TestDatabase;
use aurora_storage::{StorageError, Uuid, schema};

fn event(seq: i64, recorded_at_ms: i64, fill: u8) -> EventRecord {
    EventRecord {
        seq,
        event_id: Uuid::now_v7(),
        event_type: if seq == 1 {
            "profile.created".into()
        } else {
            "element.added".into()
        },
        recorded_at_ms,
        payload: format!("{{\"seq\":{seq}}}").into_bytes(),
        hash: vec![fill; HASH_LEN],
        signature: vec![fill; SIGNATURE_LEN],
    }
}

#[tokio::test]
async fn personality_is_created_once_and_history_only_grows() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let aurora_id = db.stub_identity().await;
    let app = db.connect_as(Role::App).await;

    let mut tx = app.begin().await.unwrap();
    let now = tx.identity().now_ms().await.unwrap();
    let genesis = event(1, now, 1);
    let head = tx.personality().create(aurora_id, &genesis).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!((head.head_seq, head.version), (1, 1));
    assert_eq!(head.head_hash, genesis.hash);

    let mut tx = app.begin().await.unwrap();
    let error = tx
        .personality()
        .create(aurora_id, &event(1, now, 9))
        .await
        .unwrap_err();
    assert!(matches!(error, StorageError::Conflict(_)), "{error}");
    drop(tx);

    // Личность без идентичности невозможна (внешний ключ).
    let mut tx = app.begin().await.unwrap();
    let error = tx
        .personality()
        .create(Uuid::now_v7(), &event(1, now, 8))
        .await
        .unwrap_err();
    assert!(!matches!(error, StorageError::Conflict(_)), "{error}");
    drop(tx);

    let second = event(2, now + 5, 2);
    let mut tx = app.begin().await.unwrap();
    let head = tx
        .personality()
        .append(aurora_id, 1, &second)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!((head.head_seq, head.version), (2, 2));

    // Устаревшая версия и пропуск номера — конфликт; чужая личность — не найдена.
    for (expected, seq) in [(1, 3), (2, 4)] {
        let mut tx = app.begin().await.unwrap();
        let error = tx
            .personality()
            .append(aurora_id, expected, &event(seq, now + 9, 3))
            .await
            .unwrap_err();
        assert!(matches!(error, StorageError::Conflict(_)), "{error}");
    }
    let mut tx = app.begin().await.unwrap();
    let error = tx
        .personality()
        .append(Uuid::now_v7(), 2, &event(3, now, 3))
        .await
        .unwrap_err();
    assert!(matches!(error, StorageError::NotFound(_)), "{error}");
    drop(tx);

    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(db.admin_options())
        .await
        .unwrap();
    let mut conn = pool.acquire().await.unwrap();
    let stored = personality::read_all(&mut conn, aurora_id).await.unwrap();
    assert_eq!(stored, Stored::Present(Some(head), vec![genesis, second]));
    assert_eq!(
        personality::read_all(&mut conn, Uuid::now_v7())
            .await
            .unwrap(),
        Stored::Empty
    );
    drop(conn);
    pool.close().await;
    app.close().await;
    db.drop_database().await;
}

#[tokio::test]
async fn core_role_cannot_rewrite_personality_history() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let aurora_id = db.stub_identity().await;
    let app = db.connect_as(Role::App).await;
    let mut tx = app.begin().await.unwrap();
    let now = tx.identity().now_ms().await.unwrap();
    tx.personality()
        .create(aurora_id, &event(1, now, 1))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    app.close().await;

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
        "UPDATE personality.events SET payload = 'x'::bytea",
        "UPDATE personality.events SET seq = seq + 1",
        "UPDATE personality.head SET aurora_id = gen_random_uuid()",
        "DELETE FROM personality.events",
        "DELETE FROM personality.head",
        "TRUNCATE personality.events",
        "DROP TABLE personality.events",
    ] {
        let error = sqlx::raw_sql(statement).execute(&pool).await.unwrap_err();
        assert!(
            matches!(StorageError::from(error), StorageError::Permission(_)),
            "{statement} должен быть запрещён ядру"
        );
    }
    // Вершину истории ядро переносит.
    sqlx::raw_sql("UPDATE personality.head SET version = version + 1")
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    db.drop_database().await;
}

#[tokio::test]
async fn database_rejects_malformed_personality_data() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let aurora_id = db.stub_identity().await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(db.admin_options())
        .await
        .unwrap();
    for (event_type, hash_len, signature_len, payload_len) in [
        ("element.added", 31, 64, 1),
        ("element.added", 32, 63, 1),
        ("Element.added", 32, 64, 1),
        ("element.added", 32, 64, 65_537),
    ] {
        let error = sqlx::query(
            "INSERT INTO personality.events (aurora_id, seq, event_id, event_type, recorded_at, \
             payload, hash, signature) VALUES ($1, 1, gen_random_uuid(), $2, now(), $3, $4, $5)",
        )
        .bind(aurora_id)
        .bind(event_type)
        .bind(vec![b'x'; payload_len])
        .bind(vec![7u8; hash_len])
        .bind(vec![7u8; signature_len])
        .execute(&pool)
        .await
        .unwrap_err();
        assert!(
            matches!(StorageError::from(error), StorageError::Validation(_)),
            "{event_type} {hash_len} {signature_len} {payload_len}"
        );
    }
    pool.close().await;
    db.drop_database().await;
}

#[tokio::test]
async fn migration_of_identity_database_keeps_identity() {
    let Some(db) = TestDatabase::migrated_to(2).await else {
        return;
    };
    let aurora_id = db.stub_identity().await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(db.admin_options())
        .await
        .unwrap();
    let mut conn = pool.acquire().await.unwrap();
    assert_eq!(
        personality::read_all(&mut conn, aurora_id).await.unwrap(),
        Stored::NoSchema
    );
    drop(conn);

    let rest: Vec<i64> = schema::MIGRATOR
        .iter()
        .map(|m| m.version)
        .filter(|v| *v > 2)
        .collect();
    assert_eq!(schema::migrate(db.admin()).await.unwrap(), rest);

    let mut conn = pool.acquire().await.unwrap();
    let (record, _) = aurora_storage::identity::read_all(&mut conn)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(record.aurora_id, aurora_id);
    assert_eq!(
        personality::read_all(&mut conn, aurora_id).await.unwrap(),
        Stored::Empty
    );
    drop(conn);
    pool.close().await;
    db.drop_database().await;
}
