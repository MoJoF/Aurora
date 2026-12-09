//! Испытания области `memory` на настоящем PostgreSQL (`MEMORY_V1.md` §9, §12).
//! Подписи, хеши содержания и правила здесь не проверяются (это делает `aurora-memory`): только хранение,
//! права, ограничения и поиск.
#![cfg(feature = "testing")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use aurora_storage::identity::{EventRecord, HASH_LEN, SIGNATURE_LEN};
use aurora_storage::memory::{self, ContentRow, LinkRow, MemoryRow, SearchQuery, Snapshot, Stored};
use aurora_storage::roles::Role;
use aurora_storage::testing::TestDatabase;
use aurora_storage::{StorageError, Uuid, personality, schema};

fn event(seq: i64, recorded_at_ms: i64, fill: u8) -> EventRecord {
    EventRecord {
        seq,
        event_id: Uuid::now_v7(),
        event_type: "memory.recorded".into(),
        recorded_at_ms,
        payload: format!("{{\"seq\":{seq}}}").into_bytes(),
        hash: vec![fill; HASH_LEN],
        signature: vec![fill; SIGNATURE_LEN],
    }
}

fn row(seq: i64, at_ms: i64, summary: &str, details: &str, fill: u8) -> MemoryRow {
    MemoryRow {
        record_id: Uuid::now_v7(),
        recorded_seq: seq,
        recorded_at_ms: at_ms,
        kind: "fact".into(),
        status: "active".into(),
        source: "owner".into(),
        basis: "reported".into(),
        confidence: None,
        importance: 50,
        sensitivity: "personal".into(),
        occurred_at_ms: None,
        ended_at_ms: None,
        supersedes: None,
        sources: vec![],
        content_hash: vec![fill; 32],
        content: Some(ContentRow {
            nonce: vec![fill; 16],
            summary: summary.into(),
            details: details.into(),
            subject: None,
            attribute: None,
            value: None,
            participants: vec!["owner".into()],
            source_ref: None,
        }),
        dedup_hash: Some(vec![fill; 32]),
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
async fn history_grows_with_optimistic_locking_and_rows_round_trip() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let aurora_id = db.stub_identity().await;
    let app = db.connect_as(Role::App).await;

    let mut tx = app.begin().await.unwrap();
    assert!(tx.memory().snapshot(aurora_id).await.unwrap().is_empty());
    let now = tx.identity().now_ms().await.unwrap();
    let head = tx
        .memory()
        .append(aurora_id, None, &event(1, now, 1))
        .await
        .unwrap();
    assert_eq!((head.head_seq, head.version), (1, 1));
    let mut episode = row(1, now, "Разговор о музыке", "Владелец рассказал о джазе", 1);
    episode.kind = "episode".into();
    episode.occurred_at_ms = Some(now - 60_000);
    episode.ended_at_ms = Some(now - 1);
    episode.confidence = Some(80);
    tx.memory()
        .insert_record(aurora_id, &episode)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    // Повторное первое событие и устаревшая версия — конфликт.
    let mut tx = app.begin().await.unwrap();
    let error = tx
        .memory()
        .append(aurora_id, None, &event(1, now, 2))
        .await
        .unwrap_err();
    assert!(matches!(error, StorageError::Conflict(_)), "{error}");
    drop(tx);
    let mut tx = app.begin().await.unwrap();
    let error = tx
        .memory()
        .append(aurora_id, Some(7), &event(2, now, 2))
        .await
        .unwrap_err();
    assert!(matches!(error, StorageError::Conflict(_)), "{error}");
    drop(tx);

    let mut tx = app.begin().await.unwrap();
    tx.memory()
        .append(aurora_id, Some(1), &event(2, now + 1, 2))
        .await
        .unwrap();
    let fact = row(2, now + 1, "Владелец любит джаз", "", 2);
    tx.memory().insert_record(aurora_id, &fact).await.unwrap();
    tx.memory()
        .insert_link(
            aurora_id,
            &LinkRow {
                link_id: Uuid::now_v7(),
                from_id: fact.record_id,
                to_id: episode.record_id,
                link_type: "based-on".into(),
                created_seq: 2,
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let mut tx = app.begin().await.unwrap();
    let snapshot = tx.memory().snapshot(aurora_id).await.unwrap();
    assert_eq!(snapshot.events.len(), 2);
    assert_eq!(
        snapshot.records,
        vec![episode.clone(), fact.clone()],
        "строки читаются как записаны"
    );
    assert_eq!(snapshot.links.len(), 1);
    assert_eq!(
        tx.memory().last_event_at_ms(aurora_id).await.unwrap(),
        Some(now + 1)
    );

    // Дубликат среди действующих запрещён базой; после архивирования — допустим.
    let mut copy = row(3, now + 2, "Другое", "", 2);
    copy.dedup_hash = fact.dedup_hash.clone();
    let error = tx
        .memory()
        .insert_record(aurora_id, &copy)
        .await
        .unwrap_err();
    assert!(matches!(error, StorageError::Conflict(_)), "{error}");
    drop(tx);
    let mut tx = app.begin().await.unwrap();
    tx.memory()
        .set_status(aurora_id, fact.record_id, "archived")
        .await
        .unwrap();
    tx.memory().insert_record(aurora_id, &copy).await.unwrap();
    let error = tx
        .memory()
        .set_status(aurora_id, fact.record_id, "active")
        .await
        .unwrap_err();
    assert!(
        matches!(error, StorageError::Conflict(_)),
        "возврат дубликата: {error}"
    );
    drop(tx);

    // Стирание удаляет содержание.
    let mut tx = app.begin().await.unwrap();
    tx.memory().erase(aurora_id, fact.record_id).await.unwrap();
    let erased = tx
        .memory()
        .record(aurora_id, fact.record_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(erased.status, "erased");
    assert!(erased.content.is_none() && erased.dedup_hash.is_none());
    assert_eq!(erased.content_hash, fact.content_hash, "хеш остаётся");
    assert!(matches!(
        tx.memory()
            .erase(aurora_id, fact.record_id)
            .await
            .unwrap_err(),
        StorageError::NotFound(_)
    ));
    assert!(matches!(
        tx.memory()
            .set_status(aurora_id, fact.record_id, "active")
            .await
            .unwrap_err(),
        StorageError::NotFound(_)
    ));
    tx.commit().await.unwrap();
    app.close().await;
    db.drop_database().await;
}

#[tokio::test]
async fn core_role_cannot_rewrite_memory_history() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let aurora_id = db.stub_identity().await;
    let app = db.connect_as(Role::App).await;
    let mut tx = app.begin().await.unwrap();
    let now = tx.identity().now_ms().await.unwrap();
    tx.memory()
        .append(aurora_id, None, &event(1, now, 1))
        .await
        .unwrap();
    tx.memory()
        .insert_record(aurora_id, &row(1, now, "Сведение", "", 1))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    app.close().await;

    let pool = app_pool(&db).await;
    for statement in [
        "UPDATE memory.events SET payload = 'x'::bytea",
        "UPDATE memory.head SET aurora_id = gen_random_uuid()",
        "UPDATE memory.records SET content_hash = content_hash",
        "UPDATE memory.records SET kind = 'episode'",
        "UPDATE memory.records SET basis = 'confirmed'",
        "UPDATE memory.records SET importance = 100",
        "UPDATE memory.records SET recorded_seq = 2",
        "UPDATE memory.links SET link_type = 'caused'",
        "DELETE FROM memory.events",
        "DELETE FROM memory.records",
        "DELETE FROM memory.links",
        "DELETE FROM memory.head",
        "TRUNCATE memory.records",
        "DROP TABLE memory.records",
    ] {
        let error = sqlx::raw_sql(statement).execute(&pool).await.unwrap_err();
        assert!(
            matches!(StorageError::from(error), StorageError::Permission(_)),
            "{statement} должен быть запрещён ядру"
        );
    }
    // Состояние и содержание (для стирания) ядро меняет; подмена обнаруживается проверкой aurora-memory.
    sqlx::raw_sql("UPDATE memory.records SET status = 'archived', version = version + 1")
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    db.drop_database().await;
}

#[tokio::test]
async fn database_rejects_malformed_memory_rows() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let aurora_id = db.stub_identity().await;
    let app = db.connect_as(Role::App).await;
    let mut tx = app.begin().await.unwrap();
    let now = tx.identity().now_ms().await.unwrap();
    tx.memory()
        .append(aurora_id, None, &event(1, now, 1))
        .await
        .unwrap();
    tx.commit().await.unwrap();

    type Spoil = fn(&mut MemoryRow);
    let cases: Vec<(&str, Spoil)> = vec![
        ("стёртое с содержанием", |r| {
            r.status = "erased".into()
        }),
        ("действующее без содержания", |r| {
            r.content = None;
            r.dedup_hash = None;
        }),
        ("эпизод без времени", |r| {
            r.kind = "episode".into()
        }),
        ("знание со временем", |r| {
            r.occurred_at_ms = Some(1)
        }),
        ("конец без начала", |r| {
            r.ended_at_ms = Some(1)
        }),
        ("обобщение без источников", |r| {
            r.kind = "summary".into();
            r.source = "consolidation".into();
        }),
        ("источники у знания", |r| {
            r.sources = vec![Uuid::now_v7()]
        }),
        ("свойство без атрибута", |r| {
            r.content.as_mut().unwrap().subject = Some("owner".into());
        }),
        ("значение без свойства", |r| {
            r.content.as_mut().unwrap().value = Some("x".into());
        }),
        ("пустое описание", |r| {
            r.content.as_mut().unwrap().summary = String::new()
        }),
        ("неверный nonce", |r| {
            r.content.as_mut().unwrap().nonce = vec![1; 15]
        }),
        ("неизвестный вид", |r| r.kind = "dream".into()),
        ("неизвестная достоверность", |r| {
            r.basis = "certain".into()
        }),
        ("важность больше 100", |r| r.importance = 101),
        ("ключ субъекта", |r| {
            let c = r.content.as_mut().unwrap();
            c.subject = Some("Owner".into());
            c.attribute = Some("x".into());
        }),
        ("замена несуществующего", |r| {
            r.supersedes = Some(Uuid::now_v7())
        }),
    ];
    for (name, spoil) in cases {
        let mut bad = row(1, now, "Сведение", "", 3);
        spoil(&mut bad);
        let mut tx = app.begin().await.unwrap();
        assert!(
            tx.memory().insert_record(aurora_id, &bad).await.is_err(),
            "{name} должно отклоняться базой"
        );
    }
    let mut tx = app.begin().await.unwrap();
    let a = row(1, now, "Первое", "", 4);
    tx.memory().insert_record(aurora_id, &a).await.unwrap();
    let link = LinkRow {
        link_id: Uuid::now_v7(),
        from_id: a.record_id,
        to_id: a.record_id,
        link_type: "related-to".into(),
        created_seq: 1,
    };
    assert!(
        tx.memory().insert_link(aurora_id, &link).await.is_err(),
        "связь с собой"
    );
    drop(tx);
    app.close().await;
    db.drop_database().await;
}

#[tokio::test]
async fn full_text_search_understands_russian_and_filters() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let aurora_id = db.stub_identity().await;
    let app = db.connect_as(Role::App).await;
    let mut tx = app.begin().await.unwrap();
    let now = tx.identity().now_ms().await.unwrap();
    tx.memory()
        .append(aurora_id, None, &event(1, now, 1))
        .await
        .unwrap();
    let mut jazz = row(1, now, "Владелец любит джаз", "Особенно старые записи", 1);
    jazz.importance = 90;
    let mut concert = row(
        1,
        now,
        "Сходили на концерт",
        "Играли джазовые стандарты и джаз",
        2,
    );
    concert.kind = "episode".into();
    concert.occurred_at_ms = Some(now - 86_400_000 * 30);
    let mut city = row(1, now, "Владелец живёт в Москве", "", 3);
    let city_content = city.content.as_mut().unwrap();
    city_content.subject = Some("owner".into());
    city_content.attribute = Some("city".into());
    city_content.value = Some("Москва".into());
    let old = row(1, now, "Старые джазовые пластинки", "", 4);
    for r in [&jazz, &concert, &city, &old] {
        tx.memory().insert_record(aurora_id, r).await.unwrap();
    }
    tx.memory()
        .set_status(aurora_id, old.record_id, "archived")
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let search = |query: SearchQuery| {
        let app = app.clone();
        async move {
            let mut tx = app.begin().await.unwrap();
            let found = tx.memory().search(aurora_id, &query).await.unwrap();
            found.into_iter().map(|r| r.record_id).collect::<Vec<_>>()
        }
    };
    let query = |text: &str| SearchQuery {
        text: Some(text.into()),
        limit: 10,
        ..SearchQuery::default()
    };

    // Морфология: «джазом» находит «джаз»; важное — выше.
    let found = search(query("джазом")).await;
    assert_eq!(found, vec![jazz.record_id, concert.record_id]);
    // Падежи: «Москва» находит «в Москве».
    assert_eq!(search(query("Москва")).await, vec![city.record_id]);
    // Архивное — только с `include_inactive`.
    let all = search(SearchQuery {
        include_inactive: true,
        ..query("джазовый")
    })
    .await;
    assert!(all.contains(&old.record_id));
    assert!(!search(query("джазовый")).await.contains(&old.record_id));
    // Фильтры: вид, период, свойство.
    let episodes = search(SearchQuery {
        kind: Some("episode".into()),
        limit: 10,
        ..SearchQuery::default()
    })
    .await;
    assert_eq!(episodes, vec![concert.record_id]);
    let recent = search(SearchQuery {
        from_ms: Some(now - 86_400_000),
        limit: 10,
        ..SearchQuery::default()
    })
    .await;
    assert!(!recent.contains(&concert.record_id) && recent.contains(&jazz.record_id));
    let property = search(SearchQuery {
        subject: Some("owner".into()),
        attribute: Some("city".into()),
        limit: 10,
        ..SearchQuery::default()
    })
    .await;
    assert_eq!(property, vec![city.record_id]);
    // Синтаксис запроса не ломает поиск: это параметр, а не текст запроса SQL.
    assert!(
        search(query("'); DROP TABLE memory.records; --"))
            .await
            .is_empty()
    );
    assert!(
        search(query("   ")).await.len() >= 3,
        "пустой текст — без условия"
    );

    // Стёртое не находится никогда.
    let mut tx = app.begin().await.unwrap();
    tx.memory().erase(aurora_id, jazz.record_id).await.unwrap();
    tx.commit().await.unwrap();
    let after = search(SearchQuery {
        include_inactive: true,
        ..query("джаз")
    })
    .await;
    assert!(!after.contains(&jazz.record_id));

    let mut tx = app.begin().await.unwrap();
    for limit in [0, memory::MAX_SEARCH_RESULTS + 1] {
        let error = tx
            .memory()
            .search(
                aurora_id,
                &SearchQuery {
                    limit,
                    ..SearchQuery::default()
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(error, StorageError::Validation(_)));
    }
    drop(tx);
    app.close().await;
    db.drop_database().await;
}

#[tokio::test]
async fn migration_of_personality_database_keeps_identity_and_personality() {
    let Some(db) = TestDatabase::migrated_to(3).await else {
        return;
    };
    let aurora_id = db.stub_identity().await;
    let app = db.connect_as(Role::App).await;
    let mut tx = app.begin().await.unwrap();
    let now = tx.identity().now_ms().await.unwrap();
    let mut genesis = event(1, now, 1);
    genesis.event_type = "profile.created".into();
    tx.personality().create(aurora_id, &genesis).await.unwrap();
    tx.commit().await.unwrap();
    app.close().await;

    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(db.admin_options())
        .await
        .unwrap();
    let mut conn = pool.acquire().await.unwrap();
    assert_eq!(
        memory::read_all(&mut conn, aurora_id).await.unwrap(),
        Stored::NoSchema
    );
    drop(conn);

    let rest: Vec<i64> = schema::MIGRATOR
        .iter()
        .map(|m| m.version)
        .filter(|v| *v > 3)
        .collect();
    assert_eq!(schema::migrate(db.admin()).await.unwrap(), rest);

    let mut conn = pool.acquire().await.unwrap();
    let (record, _) = aurora_storage::identity::read_all(&mut conn)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(record.aurora_id, aurora_id);
    let personality::Stored::Present(head, events) =
        personality::read_all(&mut conn, aurora_id).await.unwrap()
    else {
        panic!("личность должна сохраниться");
    };
    assert_eq!((head.unwrap().head_seq, events.len()), (1, 1));
    assert_eq!(
        memory::read_all(&mut conn, aurora_id).await.unwrap(),
        Stored::Present(Snapshot::default())
    );
    drop(conn);
    pool.close().await;
    db.drop_database().await;
}
