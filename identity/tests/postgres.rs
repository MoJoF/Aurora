//! Операции с идентичностью на настоящем PostgreSQL (`IDENTITY_V1.md` §3–6).
//! Без `AURORA_TEST_DATABASE_URL` пропускаются (см. `aurora_storage::testing`).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use aurora_identity::{
    IdentityError, IdentitySigningKey, IntegrityError, KeyMismatch, OFFICIAL_NAME, Reason,
};
use aurora_storage::roles::Role;
use aurora_storage::testing::TestDatabase;

#[tokio::test]
async fn identity_is_created_once_and_survives_reconnection() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let app = db.connect_as(Role::App).await;
    assert!(aurora_identity::load(&app).await.unwrap().is_none());

    let key = IdentitySigningKey::generate().unwrap();
    let reason = Reason::new("первый запуск").unwrap();
    let created = aurora_identity::create(&app, &key, Some(reason))
        .await
        .unwrap();
    assert_eq!(created.official_name, OFFICIAL_NAME);
    assert_eq!(created.aurora_id.get_version_num(), 7);
    assert_eq!((created.identity_version, created.key_version()), (1, 1));

    // Повторное создание — отказ, даже с другим ключом.
    let other = IdentitySigningKey::generate().unwrap();
    let again = aurora_identity::create(&app, &other, None)
        .await
        .unwrap_err();
    assert!(matches!(again, IdentityError::AlreadyExists(id) if id == created.aurora_id));
    app.close().await;

    // Новое подключение видит ту же идентичность; ключ подтверждает её.
    let app = db.connect_as(Role::App).await;
    let loaded = aurora_identity::load(&app).await.unwrap().unwrap();
    assert_eq!(loaded, created);
    assert!(loaded.check_key(&key).is_ok());
    app.close().await;
    db.drop_database().await;
}

#[tokio::test]
async fn key_rotation_keeps_aurora_id_and_retires_the_old_key() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let app = db.connect_as(Role::App).await;
    let first = IdentitySigningKey::generate().unwrap();
    let second = IdentitySigningKey::generate().unwrap();
    let created = aurora_identity::create(&app, &first, None).await.unwrap();

    // Чужой ключ не может сменить ключ идентичности.
    let stranger = IdentitySigningKey::generate().unwrap();
    let refused = aurora_identity::rotate_key(&app, &stranger, &second, None)
        .await
        .unwrap_err();
    assert!(matches!(
        refused,
        IdentityError::Key(KeyMismatch::Unknown { .. })
    ));

    let rotated = aurora_identity::rotate_key(&app, &first, &second, None)
        .await
        .unwrap();
    assert_eq!(rotated.aurora_id, created.aurora_id);
    assert_eq!(rotated.created_at_ms, created.created_at_ms);
    assert_eq!((rotated.identity_version, rotated.key_version()), (2, 2));
    assert!(rotated.check_key(&second).is_ok());
    // Версии ключей и время их действия — для проверки подписей других областей (личности).
    assert_eq!(rotated.key(1), Some(&first.public_key()));
    assert_eq!(rotated.key(2), Some(&second.public_key()));
    assert_eq!((rotated.key(0), rotated.key(3)), (None, None));
    assert_eq!(rotated.key_retired_at_ms(1), Some(rotated.last_event_at_ms));
    assert_eq!(
        (rotated.key_retired_at_ms(0), rotated.key_retired_at_ms(2)),
        (None, None)
    );
    assert_eq!(
        (
            rotated.key_introduced_at_ms(1),
            rotated.key_introduced_at_ms(2)
        ),
        (Some(created.created_at_ms), Some(rotated.last_event_at_ms))
    );
    assert_eq!(rotated.key_introduced_at_ms(3), None);
    assert_eq!(
        rotated.check_key(&first),
        Err(KeyMismatch::Outdated {
            used: 1,
            current: 2
        })
    );

    // Прежний ключ больше не может менять ключ; возврат к прежнему ключу запрещён.
    let refused = aurora_identity::rotate_key(&app, &first, &stranger, None)
        .await
        .unwrap_err();
    assert!(matches!(
        refused,
        IdentityError::Key(KeyMismatch::Outdated { .. })
    ));
    let reused = aurora_identity::rotate_key(&app, &second, &first, None)
        .await
        .unwrap_err();
    assert!(matches!(reused, IdentityError::KeyReused(1)));

    let loaded = aurora_identity::load(&app).await.unwrap().unwrap();
    assert_eq!(loaded, rotated);
    app.close().await;
    db.drop_database().await;
}

#[tokio::test]
async fn tampering_by_database_administrator_is_detected() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let app = db.connect_as(Role::App).await;
    let key = IdentitySigningKey::generate().unwrap();
    aurora_identity::create(&app, &key, None).await.unwrap();

    // У администратора базы есть права на всё; подмена всё равно обнаруживается проверкой.
    let admin = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(db.admin_options())
        .await
        .unwrap();
    sqlx::query(
        "UPDATE identity.events SET payload = convert_to(replace(convert_from(payload, 'UTF8'), \
         'Аврора', 'Другая'), 'UTF8')",
    )
    .execute(&admin)
    .await
    .unwrap();
    let error = aurora_identity::load(&app).await.unwrap_err();
    assert!(
        matches!(
            error,
            IdentityError::Integrity(IntegrityError::Hash { seq: 1 })
        ),
        "{error}"
    );

    sqlx::query("DELETE FROM identity.events")
        .execute(&admin)
        .await
        .unwrap();
    let error = aurora_identity::load(&app).await.unwrap_err();
    assert!(
        matches!(
            error,
            IdentityError::Integrity(IntegrityError::EmptyHistory)
        ),
        "{error}"
    );
    admin.close().await;
    app.close().await;
    db.drop_database().await;
}
