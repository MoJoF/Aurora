//! Операции с памятью на настоящем PostgreSQL (`MEMORY_V1.md` §4–10).
//! Без `AURORA_TEST_DATABASE_URL` пропускаются (см. `aurora_storage::testing`).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Instant;

use aurora_identity::{IdentityError, IdentitySigningKey, KeyMismatch, Reason};
use aurora_memory::{
    Basis, Initiator, IntegrityError, Kind, Lifecycle, LinkType, MemoryError, NewMemory,
    RuleViolation, Source, Status,
};
use aurora_storage::memory::SearchQuery;
use aurora_storage::roles::Role;
use aurora_storage::testing::TestDatabase;

fn reason(text: &str) -> Reason {
    Reason::new(text).unwrap()
}

fn new(json: &str) -> NewMemory {
    serde_json::from_str(json).unwrap()
}

fn text_query(text: &str) -> SearchQuery {
    SearchQuery {
        text: Some(text.into()),
        limit: 20,
        ..SearchQuery::default()
    }
}

#[tokio::test]
async fn memories_are_written_found_and_survive_reconnection() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let app = db.connect_as(Role::App).await;
    let key = IdentitySigningKey::generate().unwrap();
    let jazz = new(
        r#"{"kind":"fact","summary":"Владелец любит джаз","subject":"owner","attribute":"favorite-music",
            "value":"джаз","basis":"reported","sensitivity":"personal","importance":80}"#,
    );

    // Без идентичности память не пишется.
    let error = aurora_memory::remember(&app, &key, Initiator::OwnerConsole, jazz.clone(), None)
        .await
        .unwrap_err();
    assert!(
        matches!(error, MemoryError::Identity(IdentityError::NotCreated)),
        "{error}"
    );
    aurora_identity::create(&app, &key, None).await.unwrap();

    // Пустая память верна.
    let loaded = aurora_memory::load(&app).await.unwrap();
    assert!(loaded.memory.head.is_none());

    // Подписать может только текущий ключ Авроры.
    let stranger = IdentitySigningKey::generate().unwrap();
    let error =
        aurora_memory::remember(&app, &stranger, Initiator::OwnerConsole, jazz.clone(), None)
            .await
            .unwrap_err();
    assert!(
        matches!(
            error,
            MemoryError::Identity(IdentityError::Key(KeyMismatch::Unknown { .. }))
        ),
        "{error}"
    );

    let written = aurora_memory::remember(&app, &key, Initiator::OwnerConsole, jazz.clone(), None)
        .await
        .unwrap();
    let jazz_id = written.record_id.unwrap();
    assert_eq!(written.seq, 1);
    assert!(written.conflicts.is_empty());

    // Повтор — дубликат.
    let error = aurora_memory::remember(&app, &key, Initiator::OwnerConsole, jazz.clone(), None)
        .await
        .unwrap_err();
    assert!(
        matches!(error, MemoryError::Rule(RuleViolation::Duplicate(id)) if id == jazz_id),
        "{error}"
    );

    let concert = aurora_memory::remember(
        &app,
        &key,
        Initiator::OwnerConsole,
        new(r#"{"kind":"episode","summary":"Были на джазовом концерте","details":"Играли стандарты",
               "participants":["owner","aurora"],"basis":"confirmed","occurred_at":"2026-11-20T19:00:00Z",
               "ended_at":"2026-11-20T21:30:00Z"}"#),
        Some(reason("рассказал владелец")),
    )
    .await
    .unwrap()
    .record_id
    .unwrap();

    // Противоречие обнаруживается и показывается, но не разрешается.
    let rock = aurora_memory::remember(
        &app,
        &key,
        Initiator::OwnerConsole,
        new(r#"{"kind":"fact","summary":"Владелец любит рок","subject":"owner","attribute":"favorite-music",
               "value":"рок","basis":"hypothesis","confidence":30}"#),
        None,
    )
    .await
    .unwrap();
    assert_eq!(rock.conflicts.len(), 1);
    assert!(rock.conflicts[0].involves(jazz_id));
    let rock_id = rock.record_id.unwrap();

    aurora_memory::link(
        &app,
        &key,
        Initiator::OwnerConsole,
        jazz_id,
        concert,
        LinkType::BasedOn,
        reason("вывод из концерта"),
    )
    .await
    .unwrap();

    // После переподключения всё на месте и проходит полную проверку.
    app.close().await;
    let app = db.connect_as(Role::App).await;
    let loaded = aurora_memory::load(&app).await.unwrap();
    let state = &loaded.memory.state;
    assert_eq!(loaded.memory.head.as_ref().unwrap().seq, 4);
    assert_eq!(state.get(jazz_id).unwrap().meta.source, Source::Owner);
    assert_eq!(state.get(concert).unwrap().meta.kind, Kind::Episode);
    assert_eq!(state.get(rock_id).unwrap().meta.basis, Basis::Hypothesis);
    assert_eq!(state.related(jazz_id, 1), vec![(concert, 1)]);
    assert_eq!(state.conflicts().len(), 1);

    // Поиск: морфология («джазе» — «джаз»; прилагательное «джазовый» — другое слово для стеммера).
    let found = aurora_memory::search(&app, &text_query("джазе"))
        .await
        .unwrap();
    let ids: Vec<_> = found.iter().map(|m| m.meta.record_id).collect();
    assert_eq!(ids, vec![jazz_id]);
    let found = aurora_memory::search(&app, &text_query("концертах стандарты"))
        .await
        .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].meta.record_id, concert);
    let found = aurora_memory::search(
        &app,
        &SearchQuery {
            from_ms: Some(aurora_memory::time::parse_utc("2026-11-20").unwrap()),
            to_ms: Some(aurora_memory::time::parse_utc("2026-11-21").unwrap()),
            limit: 20,
            ..SearchQuery::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].meta.record_id, concert);

    // Исправление: прежнее заменено, противоречие снято.
    let corrected = new(&format!(
        r#"{{"kind":"fact","summary":"Владелец любит джаз и блюз","subject":"owner",
             "attribute":"favorite-music","value":"джаз и блюз","basis":"reported","supersedes":"{jazz_id}"}}"#
    ));
    let corrected = aurora_memory::remember(&app, &key, Initiator::OwnerConsole, corrected, None)
        .await
        .unwrap();
    assert_eq!(
        corrected.conflicts.len(),
        1,
        "рок всё ещё противоречит новому"
    );
    let state = aurora_memory::current_state(&app).await.unwrap();
    assert_eq!(state.get(jazz_id).unwrap().status, Status::Superseded);
    let ids: Vec<_> = aurora_memory::search(&app, &text_query("блюз"))
        .await
        .unwrap()
        .iter()
        .map(|m| m.meta.record_id)
        .collect();
    assert_eq!(ids, vec![corrected.record_id.unwrap()]);
    assert!(aurora_memory::load(&app).await.is_ok());
    app.close().await;
    db.drop_database().await;
}

#[tokio::test]
async fn lifecycle_erasure_and_key_rotation() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let app = db.connect_as(Role::App).await;
    let key = IdentitySigningKey::generate().unwrap();
    aurora_identity::create(&app, &key, None).await.unwrap();
    let secret = aurora_memory::remember(
        &app,
        &key,
        Initiator::OwnerConsole,
        new(r#"{"kind":"fact","summary":"Пароль от почты владельца — тайна","basis":"reported","sensitivity":"personal"}"#),
        None,
    )
    .await
    .unwrap()
    .record_id
    .unwrap();

    // Аврора может архивировать и забывать, но не стирать.
    for action in [Lifecycle::Archive, Lifecycle::Forget, Lifecycle::Restore] {
        aurora_memory::lifecycle(
            &app,
            &key,
            Initiator::Aurora,
            action,
            secret,
            reason("порядок"),
        )
        .await
        .unwrap();
    }
    let error = aurora_memory::lifecycle(
        &app,
        &key,
        Initiator::Aurora,
        Lifecycle::Erase,
        secret,
        reason("сама"),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(error, MemoryError::Rule(RuleViolation::EraseForbidden)),
        "{error}"
    );

    // Владелец стирает: содержания нет ни в таблице, ни в поиске; история и хеш остаются.
    aurora_memory::lifecycle(
        &app,
        &key,
        Initiator::OwnerConsole,
        Lifecycle::Erase,
        secret,
        reason("попросил забыть"),
    )
    .await
    .unwrap();
    let admin = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(db.admin_options())
        .await
        .unwrap();
    let leftovers: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory.records WHERE summary IS NOT NULL OR search::text <> ''",
    )
    .fetch_one(&admin)
    .await
    .unwrap();
    assert_eq!(leftovers, 0, "содержание и поисковый индекс стёрты");
    let in_history: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory.events WHERE convert_from(payload, 'UTF8') LIKE '%Пароль%'",
    )
    .fetch_one(&admin)
    .await
    .unwrap();
    assert_eq!(in_history, 0, "текст не попадает в историю");
    assert!(
        aurora_memory::search(
            &app,
            &SearchQuery {
                text: Some("пароль".into()),
                include_inactive: true,
                limit: 5,
                ..SearchQuery::default()
            }
        )
        .await
        .unwrap()
        .is_empty()
    );
    let loaded = aurora_memory::load(&app).await.unwrap();
    assert_eq!(
        loaded.memory.state.get(secret).unwrap().status,
        Status::Erased
    );
    assert_eq!(loaded.memory.history.len(), 5);

    // Смена ключа: прежняя история верна, новые события подписываются новым ключом, старый отклоняется.
    let new_key = IdentitySigningKey::generate().unwrap();
    aurora_identity::rotate_key(&app, &key, &new_key, None)
        .await
        .unwrap();
    assert!(aurora_memory::load(&app).await.is_ok());
    let error = aurora_memory::remember(
        &app,
        &key,
        Initiator::OwnerConsole,
        new(r#"{"kind":"fact","summary":"Старым ключом","basis":"reported"}"#),
        None,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(error, MemoryError::Identity(IdentityError::Key(_))),
        "{error}"
    );
    aurora_memory::remember(
        &app,
        &new_key,
        Initiator::OwnerConsole,
        new(r#"{"kind":"fact","summary":"Новым ключом","basis":"reported"}"#),
        None,
    )
    .await
    .unwrap();
    let loaded = aurora_memory::load(&app).await.unwrap();
    assert_eq!(loaded.memory.history.last().unwrap().key_version, 2);
    admin.close().await;
    app.close().await;
    db.drop_database().await;
}

type Check = fn(&IntegrityError) -> bool;

#[tokio::test]
async fn tampering_by_database_administrator_is_detected() {
    let cases: [(&str, Check); 8] = [
        (
            "UPDATE memory.records SET summary = 'Владелец любит рэп' WHERE summary LIKE '%джаз%'",
            |e| matches!(e, IntegrityError::ContentHash { .. }),
        ),
        (
            "UPDATE memory.records SET status = 'archived' WHERE summary LIKE '%джаз%'",
            |e| matches!(e, IntegrityError::Mismatch(m) if m.contains("status")),
        ),
        (
            "UPDATE memory.records SET basis = 'confirmed' WHERE summary LIKE '%Москв%'",
            |e| matches!(e, IntegrityError::Mismatch(m) if m.contains("basis")),
        ),
        (
            "DELETE FROM memory.links; DELETE FROM memory.records WHERE summary LIKE '%Москв%'",
            |e| matches!(e, IntegrityError::Mismatch(_)),
        ),
        (
            "DELETE FROM memory.links",
            |e| matches!(e, IntegrityError::Mismatch(m) if m.contains("связи")),
        ),
        ("DELETE FROM memory.events WHERE seq = 3", |e| {
            matches!(e, IntegrityError::Head { .. } | IntegrityError::Mismatch(_))
        }),
        (
            "UPDATE memory.events SET payload = convert_to(replace(convert_from(payload, 'UTF8'), \
             '\"importance\":50', '\"importance\":99'), 'UTF8') WHERE seq = 1",
            |e| matches!(e, IntegrityError::Chain(_)),
        ),
        ("DELETE FROM memory.head", |e| {
            matches!(e, IntegrityError::MissingHead)
        }),
    ];
    for (sql, check) in cases {
        let Some(db) = TestDatabase::migrated().await else {
            return;
        };
        let app = db.connect_as(Role::App).await;
        let key = IdentitySigningKey::generate().unwrap();
        aurora_identity::create(&app, &key, None).await.unwrap();
        let mut ids = Vec::new();
        for summary in ["Владелец любит джаз", "Владелец живёт в Москве"]
        {
            let written = aurora_memory::remember(
                &app,
                &key,
                Initiator::OwnerConsole,
                new(&format!(
                    r#"{{"kind":"fact","summary":"{summary}","basis":"reported"}}"#
                )),
                None,
            )
            .await
            .unwrap();
            ids.push(written.record_id.unwrap());
        }
        aurora_memory::link(
            &app,
            &key,
            Initiator::OwnerConsole,
            ids[0],
            ids[1],
            LinkType::RelatedTo,
            reason("связь"),
        )
        .await
        .unwrap();
        assert!(aurora_memory::load(&app).await.is_ok());

        let admin = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect_with(db.admin_options())
            .await
            .unwrap();
        let changed = sqlx::raw_sql(sql)
            .execute(&admin)
            .await
            .unwrap()
            .rows_affected();
        assert!(changed > 0, "{sql}: подмена не выполнена");
        let error = match aurora_memory::load(&app).await.unwrap_err() {
            MemoryError::Integrity(e) => e,
            other => panic!("{sql}: ожидалось нарушение целостности, получено: {other}"),
        };
        assert!(check(&error), "{sql}: {error}");
        admin.close().await;
        app.close().await;
        db.drop_database().await;
    }
}

#[tokio::test]
async fn full_verification_time_is_measured() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let app = db.connect_as(Role::App).await;
    let key = IdentitySigningKey::generate().unwrap();
    aurora_identity::create(&app, &key, None).await.unwrap();
    let count = 300;
    let started = Instant::now();
    for i in 0..count {
        aurora_memory::remember(
            &app,
            &key,
            Initiator::OwnerConsole,
            new(&format!(
                r#"{{"kind":"fact","summary":"Сведение номер {i}","basis":"reported"}}"#
            )),
            None,
        )
        .await
        .unwrap();
    }
    let write = started.elapsed();
    let started = Instant::now();
    let loaded = aurora_memory::load(&app).await.unwrap();
    let verify = started.elapsed();
    assert_eq!(loaded.memory.history.len(), count);
    // Ориентир для ADR-0020 (контрольные точки): выводится, а не проверяется жёстко — машины разные.
    println!(
        "память: {count} записей за {write:?} ({:?} на запись), полная проверка {verify:?}",
        write / u32::try_from(count).unwrap()
    );
    app.close().await;
    db.drop_database().await;
}

/// Проверка при запуске идёт одновременно с записью (`CONTINUITY_V1.md` §5): чтение истории, вершины и таблиц
/// должно видеть одно согласованное состояние, иначе одновременная запись выглядит как нарушение целостности.
#[tokio::test]
async fn verification_during_concurrent_writes_sees_a_consistent_state() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let app = db.connect_as(Role::App).await;
    let key = IdentitySigningKey::generate().unwrap();
    aurora_identity::create(&app, &key, None).await.unwrap();

    let writer = {
        let app = app.clone();
        tokio::spawn(async move {
            for i in 0..60 {
                let memory = new(&format!(
                    r#"{{"kind":"fact","summary":"Наблюдение номер {i}","basis":"confirmed"}}"#
                ));
                aurora_memory::remember(&app, &key, Initiator::OwnerConsole, memory, None)
                    .await
                    .unwrap();
            }
        })
    };
    let mut checks = 0;
    while !writer.is_finished() {
        if let Err(e) = aurora_memory::load(&app).await {
            panic!(
                "ложное нарушение целостности при одновременной записи (проверка {checks}): {e}"
            );
        }
        checks += 1;
    }
    writer.await.unwrap();
    assert!(checks > 0);
    let loaded = aurora_memory::load(&app).await.unwrap();
    assert_eq!(loaded.memory.history.len(), 60);
    app.close().await;
    db.drop_database().await;
}
