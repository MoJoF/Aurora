//! Знания и опыт на настоящем PostgreSQL (`KNOWLEDGE_V1.md` §5–10).
//! Без `AURORA_TEST_DATABASE_URL` пропускаются (см. `aurora_storage::testing`).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use aurora_identity::{IdentityError, IdentitySigningKey, KeyMismatch, Reason};
use aurora_knowledge::event::Payload;
use aurora_knowledge::{
    Action, ClaimStatus, EntityStatus, ExperienceStatus, Initiator, IntegrityError, KnowledgeError,
    NewClaim, NewEntity, NewExperience, NewRelation, Outcome, RelationType, RuleViolation, Subject,
};
use aurora_storage::Uuid;
use aurora_storage::knowledge::{ClaimQuery, EntityQuery, ExperienceQuery};
use aurora_storage::roles::Role;
use aurora_storage::testing::TestDatabase;

fn reason(text: &str) -> Reason {
    Reason::new(text).unwrap()
}

fn entity(json: &str) -> NewEntity {
    serde_json::from_str(json).unwrap()
}

fn claim(json: &str) -> NewClaim {
    serde_json::from_str(json).unwrap()
}

fn experience(json: &str) -> NewExperience {
    serde_json::from_str(json).unwrap()
}

fn rust(name: &str) -> NewEntity {
    entity(&format!(
        r#"{{"kind":"tool","name":"{name}","title":"Rust","description":"Язык программирования",
            "domain":"programming","aliases":["rust-lang"],"basis":"confirmed","confidence":90}}"#
    ))
}

#[tokio::test]
async fn knowledge_is_written_verified_and_survives_reconnection() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let app = db.connect_as(Role::App).await;
    let key = IdentitySigningKey::generate().unwrap();

    // Без идентичности знания не пишутся.
    let error =
        aurora_knowledge::add_entity(&app, &key, Initiator::OwnerConsole, rust("rust"), None)
            .await
            .unwrap_err();
    assert!(
        matches!(error, KnowledgeError::Identity(IdentityError::NotCreated)),
        "{error}"
    );
    aurora_identity::create(&app, &key, None).await.unwrap();

    let loaded = aurora_knowledge::load(&app).await.unwrap();
    assert!(loaded.knowledge.head.is_none());

    // Чужой ключ не подписывает историю знаний.
    let stranger = IdentitySigningKey::generate().unwrap();
    let error =
        aurora_knowledge::add_entity(&app, &stranger, Initiator::OwnerConsole, rust("rust"), None)
            .await
            .unwrap_err();
    assert!(
        matches!(
            error,
            KnowledgeError::Identity(IdentityError::Key(KeyMismatch::Unknown { .. }))
        ),
        "{error}"
    );

    let rust_id =
        aurora_knowledge::add_entity(&app, &key, Initiator::OwnerConsole, rust("rust"), None)
            .await
            .unwrap()
            .id
            .unwrap();
    // Повтор имени — отказ.
    let error =
        aurora_knowledge::add_entity(&app, &key, Initiator::OwnerConsole, rust("rust"), None)
            .await
            .unwrap_err();
    assert!(
        matches!(error, KnowledgeError::Rule(RuleViolation::DuplicateName(_))),
        "{error}"
    );

    let _mozilla_id = aurora_knowledge::add_entity(
        &app,
        &key,
        Initiator::OwnerConsole,
        entity(
            r#"{"kind":"organization","name":"mozilla","title":"Mozilla","domain":"programming",
                "basis":"confirmed"}"#,
        ),
        Some(reason("известная организация")),
    )
    .await
    .unwrap()
    .id
    .unwrap();

    // Утверждение по имени субъекта.
    let first = aurora_knowledge::add_claim(
        &app,
        &key,
        Initiator::OwnerConsole,
        claim(
            r#"{"subject":"rust","predicate":"released-in","value":"2015","basis":"confirmed",
                "confidence":90}"#,
        ),
        None,
    )
    .await
    .unwrap();
    let first_id = first.id.unwrap();
    assert!(first.conflicts.is_empty());

    // Противоречие обнаруживается, но не разрешается автоматически.
    let second = aurora_knowledge::add_claim(
        &app,
        &key,
        Initiator::OwnerConsole,
        claim(
            r#"{"subject":"rust","predicate":"released-in","value":"2020","basis":"hypothesis",
                "confidence":30}"#,
        ),
        None,
    )
    .await
    .unwrap();
    let second_id = second.id.unwrap();
    assert_eq!(second.conflicts.len(), 1, "{:?}", second.conflicts);
    assert!(second.conflicts[0].involves(first_id));

    // Архивирование снимает противоречие и оставляет утверждение в истории.
    aurora_knowledge::lifecycle(
        &app,
        &key,
        Initiator::OwnerConsole,
        Subject::Claim(second_id),
        Action::Archive,
        reason("не подтвердилось"),
    )
    .await
    .unwrap();
    let state = aurora_knowledge::current_state(&app).await.unwrap();
    assert_eq!(
        state.claim(second_id).map(|c| c.status),
        Some(ClaimStatus::Archived)
    );
    assert!(
        state.conflicts().is_empty(),
        "противоречий среди действующих нет"
    );

    // Замена оставляет прежнее утверждение в истории.
    let third = aurora_knowledge::add_claim(
        &app,
        &key,
        Initiator::OwnerConsole,
        claim(&format!(
            r#"{{"subject":"{rust_id}","predicate":"released-in","value":"2017","basis":"confirmed",
                "supersedes":"{first_id}"}}"#
        )),
        None,
    )
    .await
    .unwrap();
    assert!(third.conflicts.is_empty(), "{:?}", third.conflicts);
    let state = aurora_knowledge::current_state(&app).await.unwrap();
    assert_eq!(
        state.claim(first_id).map(|c| c.status),
        Some(ClaimStatus::Superseded)
    );

    // Связь сущностей и опыт.
    aurora_knowledge::add_relation(
        &app,
        &key,
        Initiator::OwnerConsole,
        NewRelation {
            from: "rust".into(),
            to: "mozilla".into(),
            relation_type: RelationType::Produces,
            source: None,
            basis: aurora_knowledge::Basis::Confirmed,
            confidence: None,
            evidence: Vec::new(),
        },
        reason("создала Mozilla"),
    )
    .await
    .unwrap();
    let experience_id = aurora_knowledge::add_experience(
        &app,
        &key,
        Initiator::OwnerConsole,
        experience(
            r#"{"situation":"Сборка образа","action":"docker build","outcome":"failure",
                "lesson":"проверять конфигурацию","applies_to":["build"],"basis":"reported"}"#,
        ),
        None,
    )
    .await
    .unwrap()
    .id
    .unwrap();

    // Поиск и данные для модели.
    let entities = aurora_knowledge::search_entities(
        &app,
        &EntityQuery {
            text: Some("программирования".into()),
            limit: 10,
            ..EntityQuery::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(entities.len(), 1, "{entities:?}");
    // Запрос к знаниям — те же слова, что и к памяти: `or` между значимыми словами (ядро строит его так).
    let facts = aurora_knowledge::facts(&app, "rust or 2017", 10)
        .await
        .unwrap();
    assert!(!facts.is_empty());
    assert!(facts.iter().any(|f| f.subject == "Rust"));
    let applicable = aurora_knowledge::applicable_experience(&app, "сборка образа", 5)
        .await
        .unwrap();
    assert_eq!(applicable.len(), 1);
    assert_eq!(applicable[0].meta.outcome, Outcome::Failure);
    let experiences = aurora_knowledge::search_experiences(
        &app,
        &ExperienceQuery {
            applies_to: Some("build".into()),
            limit: 10,
            ..ExperienceQuery::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(experiences.len(), 1);

    // Ни один шаг не нарушил историю.
    let loaded = aurora_knowledge::load(&app).await.unwrap();
    assert_eq!(loaded.knowledge.history.len(), 8);
    assert_eq!(loaded.knowledge.state.entities().count(), 2);
    assert_eq!(loaded.knowledge.state.claims().count(), 3);
    assert_eq!(loaded.knowledge.state.relations().count(), 1);
    assert_eq!(loaded.knowledge.state.experiences().count(), 1);

    // Дата сохраняется после переподключения.
    app.close().await;
    let app = db.connect_as(Role::App).await;
    let state = aurora_knowledge::current_state(&app).await.unwrap();
    assert_eq!(
        state.entity(rust_id).map(|e| e.status),
        Some(EntityStatus::Active)
    );
    let loaded = aurora_knowledge::load(&app).await.unwrap();
    assert_eq!(loaded.knowledge.head.as_ref().map(|h| h.seq), Some(8));

    // Аврора не стирает содержание; владелец — стирает (KNOWLEDGE_V1.md §6).
    let error = aurora_knowledge::lifecycle(
        &app,
        &key,
        Initiator::Aurora,
        Subject::Entity(rust_id),
        Action::Erase,
        reason("не нужно"),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(error, KnowledgeError::Rule(RuleViolation::EraseForbidden)),
        "{error}"
    );
    aurora_knowledge::lifecycle(
        &app,
        &key,
        Initiator::OwnerConsole,
        Subject::Claim(third.id.unwrap()),
        Action::Archive,
        reason("устарело"),
    )
    .await
    .unwrap();
    aurora_knowledge::lifecycle(
        &app,
        &key,
        Initiator::OwnerConsole,
        Subject::Entity(rust_id),
        Action::Erase,
        reason("просьба владельца"),
    )
    .await
    .unwrap();
    let state = aurora_knowledge::current_state(&app).await.unwrap();
    let erased = state.entity(rust_id).unwrap();
    assert_eq!(erased.status, EntityStatus::Erased);
    assert!(erased.content.is_none());
    assert_eq!(
        state.claim(third.id.unwrap()).map(|c| c.status),
        Some(ClaimStatus::Archived)
    );
    let loaded = aurora_knowledge::load(&app).await.unwrap();
    assert_eq!(
        loaded.knowledge.history.len(),
        10,
        "история не потеряла события"
    );

    let experience = state.experience(experience_id).unwrap();
    assert_eq!(experience.status, ExperienceStatus::Active);
    assert_eq!(
        experience.content.as_ref().map(|c| c.applies_to.clone()),
        Some(vec![aurora_knowledge::Key::new("build").unwrap()])
    );
    let claims = aurora_knowledge::search_claims(
        &app,
        &ClaimQuery {
            text: Some("2017".into()),
            limit: 10,
            ..ClaimQuery::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(claims.len(), 0, "архивное не находится обычным поиском");

    app.close().await;
    db.drop_database().await;
}

#[tokio::test]
async fn knowledge_requires_live_entities_and_known_memories() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let app = db.connect_as(Role::App).await;
    let key = IdentitySigningKey::generate().unwrap();
    aurora_identity::create(&app, &key, None).await.unwrap();
    let _rust_id =
        aurora_knowledge::add_entity(&app, &key, Initiator::OwnerConsole, rust("rust"), None)
            .await
            .unwrap()
            .id
            .unwrap();

    // Ссылка на несуществующее воспоминание отклоняется.
    let missing = Uuid::now_v7();
    let error = aurora_knowledge::add_claim(
        &app,
        &key,
        Initiator::OwnerConsole,
        claim(&format!(
            r#"{{"subject":"rust","predicate":"released-in","value":"2015","basis":"reported",
                "evidence":["{missing}"]}}"#
        )),
        None,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(error, KnowledgeError::Input(ref text) if text.contains(&missing.to_string())),
        "{error}"
    );

    // Сущности нет — утверждение не принимается.
    let error = aurora_knowledge::add_claim(
        &app,
        &key,
        Initiator::OwnerConsole,
        claim(r#"{"subject":"go","predicate":"released-in","value":"2009","basis":"reported"}"#),
        None,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(error, KnowledgeError::Input(ref text) if text.contains("go")),
        "{error}"
    );

    // Ссылка на самого себя в связи отклоняется.
    let error = aurora_knowledge::add_relation(
        &app,
        &key,
        Initiator::OwnerConsole,
        NewRelation {
            from: "rust".into(),
            to: "rust".into(),
            relation_type: RelationType::RelatedTo,
            source: None,
            basis: aurora_knowledge::Basis::Reported,
            confidence: None,
            evidence: Vec::new(),
        },
        reason("ошибка"),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(error, KnowledgeError::Input(ref text) if text.contains("самой собой")),
        "{error}"
    );

    // Вывод модели не записывается как подтверждённый.
    let error = aurora_knowledge::add_experience(
        &app,
        &key,
        Initiator::Aurora,
        experience(
            r#"{"situation":"Разговор","action":"ответ модели","outcome":"partial",
                "source":"model","basis":"confirmed"}"#,
        ),
        None,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(error, KnowledgeError::Input(ref text) if text.contains("подтверждённый")),
        "{error}"
    );

    let loaded = aurora_knowledge::load(&app).await.unwrap();
    assert_eq!(loaded.knowledge.state.entities().count(), 1);
    assert_eq!(loaded.knowledge.state.claims().count(), 0);
    assert_eq!(loaded.knowledge.state.relations().count(), 0);
    assert_eq!(loaded.knowledge.state.experiences().count(), 0);

    app.close().await;
    db.drop_database().await;
}

#[tokio::test]
async fn tampering_with_knowledge_is_detected() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let app = db.connect_as(Role::App).await;
    let key = IdentitySigningKey::generate().unwrap();
    aurora_identity::create(&app, &key, None).await.unwrap();
    let _rust_id =
        aurora_knowledge::add_entity(&app, &key, Initiator::OwnerConsole, rust("rust"), None)
            .await
            .unwrap()
            .id
            .unwrap();
    aurora_knowledge::add_claim(
        &app,
        &key,
        Initiator::OwnerConsole,
        claim(r#"{"subject":"rust","predicate":"released-in","value":"2015","basis":"reported"}"#),
        None,
    )
    .await
    .unwrap();
    app.close().await;

    // Администратор базы подменяет содержание утверждения, не трогая подписанную историю.
    db.execute_as_admin("UPDATE knowledge.claims SET value = '1999'")
        .await
        .unwrap();

    let app = db.connect_as(Role::App).await;
    let error = aurora_knowledge::load(&app).await.unwrap_err();
    assert!(
        matches!(
            error,
            KnowledgeError::Integrity(IntegrityError::ContentHash { .. })
        ),
        "{error}"
    );

    // Подмена названия сущности.
    db.execute_as_admin("UPDATE knowledge.claims SET value = '2015'")
        .await
        .unwrap();
    db.execute_as_admin("UPDATE knowledge.entities SET title = 'Другое'")
        .await
        .unwrap();
    let error = aurora_knowledge::load(&app).await.unwrap_err();
    assert!(
        matches!(
            error,
            KnowledgeError::Integrity(IntegrityError::ContentHash { .. })
        ),
        "{error}"
    );
    app.close().await;

    // Подмена истории: испорченная подпись/цепочка.
    db.execute_as_admin("UPDATE knowledge.entities SET title = 'Rust'")
        .await
        .unwrap();
    db.execute_as_admin("UPDATE knowledge.events SET payload = payload || '\\x20'::bytea")
        .await
        .unwrap();
    let app = db.connect_as(Role::App).await;
    let error = aurora_knowledge::load(&app).await.unwrap_err();
    assert!(
        matches!(error, KnowledgeError::Integrity(IntegrityError::Chain(_))),
        "{error}"
    );
    app.close().await;

    // Удалённая вершина истории.
    db.execute_as_admin("DELETE FROM knowledge.head")
        .await
        .unwrap();
    let app = db.connect_as(Role::App).await;
    let error = aurora_knowledge::load(&app).await.unwrap_err();
    assert!(
        matches!(
            error,
            KnowledgeError::Integrity(IntegrityError::MissingHead)
        ),
        "{error}"
    );

    app.close().await;
    db.drop_database().await;
}

#[tokio::test]
async fn history_payload_round_trips_through_database() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let app = db.connect_as(Role::App).await;
    let key = IdentitySigningKey::generate().unwrap();
    aurora_identity::create(&app, &key, None).await.unwrap();
    aurora_knowledge::add_entity(
        &app,
        &key,
        Initiator::Aurora,
        entity(
            r#"{"kind":"concept","name":"deploy","title":"Развёртывание","domain":"infrastructure",
                "source":"aurora","basis":"inferred","confidence":60}"#,
        ),
        None,
    )
    .await
    .unwrap();
    let loaded = aurora_knowledge::load(&app).await.unwrap();
    let payload: &Payload = &loaded.knowledge.history[0];
    assert_eq!(payload.format, 1);
    assert_eq!(payload.initiator, Initiator::Aurora);
    assert_eq!(payload.change.event_type(), "knowledge.entity_added");

    app.close().await;
    db.drop_database().await;
}
