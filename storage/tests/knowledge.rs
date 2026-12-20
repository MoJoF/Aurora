//! Испытания области `knowledge` на настоящем PostgreSQL (`KNOWLEDGE_V1.md` §10, §13).
//! Подписи, хеши содержания и правила здесь не проверяются (это делает `aurora-knowledge`): только хранение,
//! права, ограничения и поиск.
#![cfg(feature = "testing")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use aurora_storage::identity::{EventRecord, HASH_LEN, SIGNATURE_LEN};
use aurora_storage::knowledge::{
    self, ClaimContentRow, ClaimQuery, ClaimRow, EntityContentRow, EntityQuery, EntityRow,
    ExperienceContentRow, ExperienceQuery, ExperienceRow, RelationRow, Snapshot, Stored,
};
use aurora_storage::roles::Role;
use aurora_storage::testing::TestDatabase;
use aurora_storage::{StorageError, Uuid, schema};
use sqlx::Connection as _;

fn event(seq: i64, recorded_at_ms: i64, fill: u8) -> EventRecord {
    EventRecord {
        seq,
        event_id: Uuid::now_v7(),
        event_type: "knowledge.entity_added".into(),
        recorded_at_ms,
        payload: format!("{{\"seq\":{seq}}}").into_bytes(),
        hash: vec![fill; HASH_LEN],
        signature: vec![fill; SIGNATURE_LEN],
    }
}

fn entity(seq: i64, at_ms: i64, name: &str, title: &str, fill: u8) -> EntityRow {
    EntityRow {
        entity_id: Uuid::now_v7(),
        created_seq: seq,
        created_at_ms: at_ms,
        status: "active".into(),
        kind: "tool".into(),
        name: name.into(),
        source: "owner".into(),
        basis: "confirmed".into(),
        confidence: Some(90),
        sensitivity: "normal".into(),
        content_hash: vec![fill; 32],
        content: Some(EntityContentRow {
            nonce: vec![fill; 16],
            title: title.into(),
            description: "Язык программирования".into(),
            domain: "programming".into(),
            aliases: vec!["rust-lang".into()],
            source_ref: None,
        }),
    }
}

fn claim(seq: i64, at_ms: i64, subject: Uuid, value: &str, fill: u8) -> ClaimRow {
    ClaimRow {
        claim_id: Uuid::now_v7(),
        created_seq: seq,
        created_at_ms: at_ms,
        status: "active".into(),
        subject_id: subject,
        predicate: "released-in".into(),
        source: "owner".into(),
        basis: "confirmed".into(),
        confidence: Some(80),
        sensitivity: "normal".into(),
        valid_from_ms: None,
        valid_until_ms: None,
        supersedes: None,
        evidence: vec![],
        content_hash: vec![fill; 32],
        content: Some(ClaimContentRow {
            nonce: vec![fill; 16],
            object_id: None,
            value: Some(value.into()),
            statement: Some("Rust вышел в 2015 году".into()),
            source_ref: None,
        }),
        dedup_hash: Some(vec![fill; 32]),
    }
}

fn experience(seq: i64, at_ms: i64, fill: u8) -> ExperienceRow {
    ExperienceRow {
        experience_id: Uuid::now_v7(),
        created_seq: seq,
        created_at_ms: at_ms,
        status: "active".into(),
        outcome: "failure".into(),
        source: "owner".into(),
        basis: "reported".into(),
        confidence: None,
        sensitivity: "normal".into(),
        memory_refs: vec![],
        content_hash: vec![fill; 32],
        content: Some(ExperienceContentRow {
            nonce: vec![fill; 16],
            situation: "Сборка образа".into(),
            action: "docker build".into(),
            lesson: "проверять конфигурацию".into(),
            applies_to: vec!["build".into()],
            domain: None,
        }),
    }
}

async fn app_pool(db: &TestDatabase) -> sqlx::PgPool {
    let password = db.role_password().await;
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(
            db.admin_options()
                .username(Role::App.name())
                .password(&password),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn knowledge_rows_round_trip_and_snapshot_matches() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let aurora_id = db.stub_identity().await;
    let app = db.connect_as(Role::App).await;

    let mut tx = app.begin().await.unwrap();
    assert!(tx.knowledge().snapshot(aurora_id).await.unwrap().is_empty());
    let now = tx.identity().now_ms().await.unwrap();
    tx.knowledge()
        .append(aurora_id, None, &event(1, now, 1))
        .await
        .unwrap();
    let rust = entity(1, now, "rust", "Rust", 1);
    let rust_id = rust.entity_id;
    tx.knowledge()
        .insert_entity(aurora_id, &rust)
        .await
        .unwrap();
    let first_claim = claim(2, now + 1, rust_id, "2015", 2);
    tx.knowledge()
        .insert_claim(aurora_id, &first_claim)
        .await
        .unwrap();
    let second_entity = entity(3, now + 2, "mozilla", "Mozilla", 3);
    let second_id = second_entity.entity_id;
    tx.knowledge()
        .insert_entity(aurora_id, &second_entity)
        .await
        .unwrap();
    tx.knowledge()
        .insert_relation(
            aurora_id,
            &RelationRow {
                relation_id: Uuid::now_v7(),
                created_seq: 4,
                created_at_ms: now + 3,
                from_id: rust_id,
                to_id: second_id,
                relation_type: "produces".into(),
                source: "owner".into(),
                basis: "reported".into(),
                confidence: None,
                evidence: vec![],
            },
        )
        .await
        .unwrap();
    let recorded = experience(5, now + 4, 5);
    tx.knowledge()
        .insert_experience(aurora_id, &recorded)
        .await
        .unwrap();
    tx.knowledge()
        .append(aurora_id, Some(1), &event(2, now + 5, 2))
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let mut tx = app.begin().await.unwrap();
    let snapshot = tx.knowledge().snapshot(aurora_id).await.unwrap();
    assert_eq!(snapshot.events.len(), 2);
    assert_eq!(snapshot.head.as_ref().map(|h| h.head_seq), Some(2));
    assert_eq!(snapshot.entities.len(), 2);
    assert_eq!(snapshot.claims.len(), 1);
    assert_eq!(snapshot.relations.len(), 1);
    assert_eq!(snapshot.experiences.len(), 1);
    let loaded = snapshot
        .entities
        .iter()
        .find(|e| e.entity_id == rust_id)
        .unwrap();
    assert_eq!(loaded.name, "rust");
    assert_eq!(
        loaded.content.as_ref().map(|c| c.domain.as_str()),
        Some("programming")
    );
    assert_eq!(
        snapshot.claims[0]
            .content
            .as_ref()
            .and_then(|c| c.value.as_deref()),
        Some("2015")
    );
    assert_eq!(
        snapshot.relations[0].relation_type, "produces",
        "связь сохранена"
    );
    assert_eq!(
        snapshot.experiences[0]
            .content
            .as_ref()
            .map(|c| c.applies_to.clone()),
        Some(vec!["build".to_string()])
    );

    // Состояние и содержание меняются (архив и стирание); структура остаётся.
    tx.knowledge()
        .set_entity_status(aurora_id, rust_id, "archived")
        .await
        .unwrap();
    tx.knowledge()
        .erase_entity(aurora_id, rust_id)
        .await
        .unwrap();
    let erased = tx.knowledge().entity(aurora_id, rust_id).await.unwrap();
    assert!(erased.is_some_and(|e| e.status == "erased" && e.content.is_none()));
    tx.rollback().await.unwrap();

    app.close().await;
    db.drop_database().await;
}

#[tokio::test]
async fn core_role_cannot_rewrite_knowledge_history() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let aurora_id = db.stub_identity().await;
    let app = db.connect_as(Role::App).await;
    let mut tx = app.begin().await.unwrap();
    let now = tx.identity().now_ms().await.unwrap();
    tx.knowledge()
        .append(aurora_id, None, &event(1, now, 1))
        .await
        .unwrap();
    let tool = entity(1, now, "rust", "Rust", 1);
    tx.knowledge()
        .insert_entity(aurora_id, &tool)
        .await
        .unwrap();
    tx.knowledge()
        .insert_claim(aurora_id, &claim(2, now, tool.entity_id, "2015", 2))
        .await
        .unwrap();
    tx.knowledge()
        .insert_experience(aurora_id, &experience(3, now, 3))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    app.close().await;

    let pool = app_pool(&db).await;
    for statement in [
        "UPDATE knowledge.events SET payload = 'x'::bytea",
        "UPDATE knowledge.head SET aurora_id = gen_random_uuid()",
        "UPDATE knowledge.entities SET name = 'other'",
        "UPDATE knowledge.entities SET kind = 'person'",
        "UPDATE knowledge.entities SET source = 'model'",
        "UPDATE knowledge.entities SET content_hash = content_hash",
        "UPDATE knowledge.claims SET subject_id = gen_random_uuid()",
        "UPDATE knowledge.claims SET predicate = 'other'",
        "UPDATE knowledge.claims SET basis = 'confirmed'",
        "UPDATE knowledge.claims SET evidence = '{}'",
        "UPDATE knowledge.claims SET content_hash = content_hash",
        "UPDATE knowledge.relations SET relation_type = 'uses'",
        "UPDATE knowledge.experiences SET outcome = 'success'",
        "UPDATE knowledge.experiences SET memory_refs = '{}'",
        "DELETE FROM knowledge.events",
        "DELETE FROM knowledge.entities",
        "DELETE FROM knowledge.claims",
        "DELETE FROM knowledge.relations",
        "DELETE FROM knowledge.experiences",
        "DELETE FROM knowledge.head",
        "TRUNCATE knowledge.claims",
        "DROP TABLE knowledge.entities",
    ] {
        let error = sqlx::raw_sql(statement).execute(&pool).await.unwrap_err();
        assert!(
            matches!(StorageError::from(error), StorageError::Permission(_)),
            "{statement} должен быть запрещён ядру"
        );
    }
    // Состояние и содержание (для стирания) ядро меняет; подмена обнаруживается проверкой aurora-knowledge.
    for statement in [
        "UPDATE knowledge.entities SET status = 'archived', version = version + 1",
        "UPDATE knowledge.claims SET value = NULL, statement = NULL, source_ref = NULL, nonce = NULL, \
         dedup_hash = NULL, status = 'erased'",
        "UPDATE knowledge.experiences SET status = 'archived', version = version + 1",
    ] {
        sqlx::raw_sql(statement).execute(&pool).await.unwrap();
    }
    pool.close().await;
    db.drop_database().await;
}

#[tokio::test]
async fn database_rejects_malformed_knowledge_rows() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let aurora_id = db.stub_identity().await;
    let app = db.connect_as(Role::App).await;
    let mut tx = app.begin().await.unwrap();
    let now = tx.identity().now_ms().await.unwrap();
    tx.knowledge()
        .append(aurora_id, None, &event(1, now, 1))
        .await
        .unwrap();

    type Spoil = fn(&mut EntityRow);
    let cases: Vec<(&str, Spoil)> = vec![
        ("стёртая с содержанием", |r| {
            r.status = "erased".into()
        }),
        ("действующая без содержания", |r| {
            r.content = None
        }),
        ("неизвестный вид", |r| {
            r.kind = "unicorn".into()
        }),
        ("неизвестное состояние", |r| {
            r.status = "gone".into()
        }),
        ("ключ имени", |r| r.name = "Rust Lang".into()),
        ("пустое название", |r| {
            r.content.as_mut().unwrap().title = String::new()
        }),
        ("неверный nonce", |r| {
            r.content.as_mut().unwrap().nonce = vec![1; 15]
        }),
        ("лишние другие имена", |r| {
            r.content.as_mut().unwrap().aliases = vec!["a".into(); 11]
        }),
        ("неизвестная достоверность", |r| {
            r.basis = "certain".into()
        }),
    ];
    // Нарушение ограничения прерывает транзакцию, поэтому каждый случай — своя транзакция.
    for (label, spoil) in cases {
        let mut case = app.begin().await.unwrap();
        let mut row = entity(1, now, "rust", "Rust", 1);
        spoil(&mut row);
        let error = case
            .knowledge()
            .insert_entity(aurora_id, &row)
            .await
            .unwrap_err();
        assert!(
            matches!(error, StorageError::Validation(_)),
            "{label}: {error}"
        );
        case.rollback().await.unwrap();
    }

    let tool = entity(2, now, "rust", "Rust", 2);
    let entity_id = tool.entity_id;
    tx.knowledge()
        .insert_entity(aurora_id, &tool)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    // Повтор действующего имени.
    let mut tx = app.begin().await.unwrap();
    let mut duplicate = entity(3, now, "rust", "Rust 2", 3);
    duplicate.name = "rust".into();
    let error = tx
        .knowledge()
        .insert_entity(aurora_id, &duplicate)
        .await
        .unwrap_err();
    assert!(matches!(error, StorageError::Conflict(_)), "{error}");
    tx.rollback().await.unwrap();

    type SpoilClaim = fn(&mut ClaimRow);
    let claim_cases: Vec<(&str, SpoilClaim)> = vec![
        ("ни значения, ни объекта", |r| {
            r.content.as_mut().unwrap().value = None
        }),
        ("и значение, и объект", |r| {
            r.content.as_mut().unwrap().object_id = Some(Uuid::nil())
        }),
        ("стёртое с содержанием", |r| {
            r.status = "erased".into()
        }),
        ("неизвестный тип связи", |r| {
            r.predicate = "Released In".into()
        }),
    ];
    for (label, spoil) in claim_cases {
        let mut case = app.begin().await.unwrap();
        let mut row = claim(4, now, entity_id, "2015", 4);
        row.subject_id = entity_id;
        spoil(&mut row);
        let error = case
            .knowledge()
            .insert_claim(aurora_id, &row)
            .await
            .unwrap_err();
        assert!(
            matches!(error, StorageError::Validation(_)),
            "{label}: {error}"
        );
        case.rollback().await.unwrap();
    }

    let mut relation = RelationRow {
        relation_id: Uuid::now_v7(),
        created_seq: 5,
        created_at_ms: now,
        from_id: entity_id,
        to_id: entity_id,
        relation_type: "uses".into(),
        source: "owner".into(),
        basis: "reported".into(),
        confidence: None,
        evidence: vec![],
    };
    let mut case = app.begin().await.unwrap();
    let error = case
        .knowledge()
        .insert_relation(aurora_id, &relation)
        .await
        .unwrap_err();
    assert!(matches!(error, StorageError::Validation(_)), "{error}");
    case.rollback().await.unwrap();

    relation.to_id = Uuid::now_v7();
    let mut case = app.begin().await.unwrap();
    let error = case
        .knowledge()
        .insert_relation(aurora_id, &relation)
        .await
        .unwrap_err();
    assert!(matches!(error, StorageError::Validation(_)), "{error}");
    case.rollback().await.unwrap();

    let mut case = app.begin().await.unwrap();
    let mut spoiled = experience(6, now, 6);
    spoiled.outcome = "maybe".into();
    let error = case
        .knowledge()
        .insert_experience(aurora_id, &spoiled)
        .await
        .unwrap_err();
    assert!(matches!(error, StorageError::Validation(_)), "{error}");
    case.rollback().await.unwrap();

    app.close().await;
    db.drop_database().await;
}

#[tokio::test]
async fn search_understands_russian_and_filters() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let aurora_id = db.stub_identity().await;
    let app = db.connect_as(Role::App).await;
    let mut tx = app.begin().await.unwrap();
    let now = tx.identity().now_ms().await.unwrap();
    tx.knowledge()
        .append(aurora_id, None, &event(1, now, 1))
        .await
        .unwrap();
    let rust = entity(1, now, "rust", "Язык программирования", 1);
    let rust_id = rust.entity_id;
    tx.knowledge()
        .insert_entity(aurora_id, &rust)
        .await
        .unwrap();
    let mut database = entity(2, now, "postgresql", "База данных", 2);
    if let Some(content) = database.content.as_mut() {
        content.description = "Реляционная система управления базами данных".into();
    }
    tx.knowledge()
        .insert_entity(aurora_id, &database)
        .await
        .unwrap();
    tx.knowledge()
        .insert_claim(aurora_id, &claim(3, now, rust_id, "2015", 3))
        .await
        .unwrap();
    tx.knowledge()
        .insert_experience(aurora_id, &experience(4, now, 4))
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let mut tx = app.begin().await.unwrap();
    let entities = tx
        .knowledge()
        .search_entities(
            aurora_id,
            &EntityQuery {
                text: Some("программирование".into()),
                limit: 10,
                ..EntityQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(entities.len(), 1);
    assert_eq!(entities[0].name, "rust");
    let by_kind = tx
        .knowledge()
        .search_entities(
            aurora_id,
            &EntityQuery {
                kind: Some("tool".into()),
                limit: 10,
                ..EntityQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(by_kind.len(), 2);

    let claims = tx
        .knowledge()
        .search_claims(
            aurora_id,
            &ClaimQuery {
                text: Some("2015".into()),
                limit: 10,
                ..ClaimQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(claims.len(), 1);
    let by_subject = tx
        .knowledge()
        .search_claims(
            aurora_id,
            &ClaimQuery {
                subject_id: Some(rust_id),
                limit: 10,
                ..ClaimQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(by_subject.len(), 1);

    let experiences = tx
        .knowledge()
        .search_experiences(
            aurora_id,
            &ExperienceQuery {
                text: Some("сборка".into()),
                limit: 10,
                ..ExperienceQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(experiences.len(), 1);
    let by_outcome = tx
        .knowledge()
        .search_experiences(
            aurora_id,
            &ExperienceQuery {
                outcome: Some("success".into()),
                limit: 10,
                ..ExperienceQuery::default()
            },
        )
        .await
        .unwrap();
    assert!(by_outcome.is_empty());
    let by_applies = tx
        .knowledge()
        .search_experiences(
            aurora_id,
            &ExperienceQuery {
                applies_to: Some("build".into()),
                limit: 10,
                ..ExperienceQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(by_applies.len(), 1);
    tx.rollback().await.unwrap();

    app.close().await;
    db.drop_database().await;
}

#[tokio::test]
async fn reading_knowledge_of_old_database_reports_no_schema() {
    let Some(db) = TestDatabase::migrated_to(6).await else {
        return;
    };
    let aurora_id = db.stub_identity().await;
    let mut conn = sqlx::PgConnection::connect_with(&db.admin_options())
        .await
        .unwrap();
    assert_eq!(
        knowledge::read_all(&mut conn, aurora_id).await.unwrap(),
        Stored::NoSchema
    );
    conn.close().await.unwrap();

    schema::migrate(db.admin()).await.unwrap();
    let mut conn = sqlx::PgConnection::connect_with(&db.admin_options())
        .await
        .unwrap();
    assert_eq!(
        knowledge::read_all(&mut conn, aurora_id).await.unwrap(),
        Stored::Present(Snapshot::default())
    );
    conn.close().await.unwrap();
    db.drop_database().await;
}
