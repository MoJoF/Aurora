//! Операции с личностью на настоящем PostgreSQL (`PERSONALITY_V1.md` §3–6).
//! Без `AURORA_TEST_DATABASE_URL` пропускаются (см. `aurora_storage::testing`).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use aurora_identity::{IdentityError, IdentitySigningKey, KeyMismatch, Reason};
use aurora_personality::model::Activity;
use aurora_personality::{
    Change, Element, ElementKey, InitialProfile, Initiator, IntegrityError, Kind, Level,
    PersonalityError, RuleViolation,
};
use aurora_storage::roles::Role;
use aurora_storage::testing::TestDatabase;

fn reason(text: &str) -> Reason {
    Reason::new(text).unwrap()
}

fn interest(level: u8) -> Element {
    Element::Interest {
        key: ElementKey::new("astronomy").unwrap(),
        name: "Астрономия".into(),
        description: String::new(),
        level: Level::new(level).unwrap(),
        status: Activity::Active,
    }
}

fn profile() -> InitialProfile {
    InitialProfile::builtin().unwrap()
}

#[tokio::test]
async fn personality_is_created_once_by_owner_and_survives_reconnection() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let app = db.connect_as(Role::App).await;
    let key = IdentitySigningKey::generate().unwrap();

    // Без идентичности личность не создаётся.
    let error = aurora_personality::create(&app, &key, profile(), None)
        .await
        .unwrap_err();
    assert!(
        matches!(error, PersonalityError::Identity(IdentityError::NotCreated)),
        "{error}"
    );
    let identity = aurora_identity::create(&app, &key, None).await.unwrap();
    let loaded = aurora_personality::load(&app).await.unwrap();
    assert_eq!(loaded.identity, identity);
    assert!(loaded.personality.is_none());

    // Подписать может только текущий ключ Авроры.
    let stranger = IdentitySigningKey::generate().unwrap();
    let error = aurora_personality::create(&app, &stranger, profile(), None)
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            PersonalityError::Identity(IdentityError::Key(KeyMismatch::Unknown { .. }))
        ),
        "{error}"
    );

    let created = aurora_personality::create(&app, &key, profile(), Some(reason("первый запуск")))
        .await
        .unwrap();
    assert_eq!(created.aurora_id, identity.aurora_id);
    assert_eq!(created.profile_version, 1);
    assert_eq!(created.profile.count(Kind::Trait), 16);
    assert_eq!(created.profile.count(Kind::Value), 9);

    let again = aurora_personality::create(&app, &key, profile(), None)
        .await
        .unwrap_err();
    assert!(matches!(again, PersonalityError::AlreadyExists), "{again}");
    app.close().await;

    let app = db.connect_as(Role::App).await;
    let loaded = aurora_personality::load(&app).await.unwrap();
    assert_eq!(loaded.personality, Some(created));
    app.close().await;
    db.drop_database().await;
}

#[tokio::test]
async fn changes_follow_the_rules_and_survive_key_rotation() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let app = db.connect_as(Role::App).await;
    let first = IdentitySigningKey::generate().unwrap();
    aurora_identity::create(&app, &first, None).await.unwrap();
    aurora_personality::create(&app, &first, profile(), None)
        .await
        .unwrap();

    // Аврора добавляет интерес; владелец меняет ценность.
    let added = aurora_personality::change(
        &app,
        &first,
        Initiator::Aurora,
        Change::ElementAdded {
            element: interest(40),
        },
        reason("заинтересовалась после разговора"),
    )
    .await
    .unwrap();
    assert_eq!(added.profile_version, 2);
    let honesty = Element::Value {
        key: ElementKey::new("honesty").unwrap(),
        name: "Честность".into(),
        description: "Правдивость".into(),
    };
    aurora_personality::change(
        &app,
        &first,
        Initiator::OwnerConsole,
        Change::ElementUpdated {
            element: honesty.clone(),
        },
        reason("уточнение формулировки"),
    )
    .await
    .unwrap();

    // Аврора не может изменить ценность; отказ ничего не записывает.
    let refused = aurora_personality::change(
        &app,
        &first,
        Initiator::Aurora,
        Change::ElementRetired {
            kind: Kind::Value,
            key: ElementKey::new("honesty").unwrap(),
        },
        reason("попытка"),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(
            refused,
            PersonalityError::Rule(RuleViolation::Forbidden { .. })
        ),
        "{refused}"
    );
    let loaded = aurora_personality::load(&app)
        .await
        .unwrap()
        .personality
        .unwrap();
    assert_eq!(loaded.profile_version, 3);
    assert_eq!(
        loaded
            .profile
            .get(Kind::Value, &ElementKey::new("honesty").unwrap()),
        Some(&honesty)
    );

    // После смены ключа прежние события верны; прежний ключ больше не подписывает изменения.
    let second = IdentitySigningKey::generate().unwrap();
    aurora_identity::rotate_key(&app, &first, &second, None)
        .await
        .unwrap();
    let outdated = aurora_personality::change(
        &app,
        &first,
        Initiator::Aurora,
        Change::ElementUpdated {
            element: interest(50),
        },
        reason("рост интереса"),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(
            outdated,
            PersonalityError::Identity(IdentityError::Key(KeyMismatch::Outdated { .. }))
        ),
        "{outdated}"
    );
    let updated = aurora_personality::change(
        &app,
        &second,
        Initiator::Aurora,
        Change::ElementUpdated {
            element: interest(50),
        },
        reason("рост интереса"),
    )
    .await
    .unwrap();
    assert_eq!(updated.profile_version, 4);
    assert_eq!(updated.history[3].key_version, 2);
    app.close().await;

    let app = db.connect_as(Role::App).await;
    let loaded = aurora_personality::load(&app).await.unwrap();
    assert_eq!(loaded.personality, Some(updated));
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
    aurora_personality::create(&app, &key, profile(), None)
        .await
        .unwrap();
    aurora_personality::change(
        &app,
        &key,
        Initiator::Aurora,
        Change::ElementAdded {
            element: interest(40),
        },
        reason("интерес"),
    )
    .await
    .unwrap();

    let admin = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(db.admin_options())
        .await
        .unwrap();
    let integrity = |error: PersonalityError| match error {
        PersonalityError::Integrity(e) => e,
        other => panic!("ожидалось нарушение целостности, получено: {other}"),
    };

    // Сила черты подменена в начальном профиле.
    sqlx::query(
        "UPDATE personality.events SET payload = convert_to(replace(convert_from(payload, 'UTF8'), \
         '\"strength\":25', '\"strength\":90'), 'UTF8') WHERE seq = 1",
    )
    .execute(&admin)
    .await
    .unwrap();
    let error = integrity(aurora_personality::load(&app).await.unwrap_err());
    assert_eq!(error, IntegrityError::Hash { seq: 1 });

    // Последнее изменение удалено — вершина больше не совпадает с историей.
    let fresh = TestDatabase::migrated().await.unwrap();
    let app2 = fresh.connect_as(Role::App).await;
    aurora_identity::create(&app2, &key, None).await.unwrap();
    aurora_personality::create(&app2, &key, profile(), None)
        .await
        .unwrap();
    aurora_personality::change(
        &app2,
        &key,
        Initiator::Aurora,
        Change::ElementAdded {
            element: interest(40),
        },
        reason("интерес"),
    )
    .await
    .unwrap();
    let admin2 = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(fresh.admin_options())
        .await
        .unwrap();
    sqlx::query("DELETE FROM personality.events WHERE seq = 2")
        .execute(&admin2)
        .await
        .unwrap();
    let error = integrity(aurora_personality::load(&app2).await.unwrap_err());
    assert_eq!(error, IntegrityError::Head { field: "head_seq" });

    // Вершина удалена, история осталась.
    sqlx::query("DELETE FROM personality.head")
        .execute(&admin2)
        .await
        .unwrap();
    let error = integrity(aurora_personality::load(&app2).await.unwrap_err());
    assert_eq!(error, IntegrityError::MissingHead);

    admin.close().await;
    admin2.close().await;
    app.close().await;
    app2.close().await;
    db.drop_database().await;
    fresh.drop_database().await;
}
