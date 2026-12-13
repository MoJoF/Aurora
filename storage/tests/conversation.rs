//! Испытания областей `conversation` и `web` на настоящем PostgreSQL (`COMMUNICATION_V1.md` §4–7, §9):
//! диалоги и порядок сообщений, ожидание ответа и идемпотентность, удаление, уведомления, сессии и вход,
//! разделение прав ядра (`aurora_app`) и адаптера (`aurora_web`).
#![cfg(feature = "testing")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use aurora_storage::conversation::Accepted;
use aurora_storage::intelligence::RequestRow;
use aurora_storage::roles::Role;
use aurora_storage::testing::TestDatabase;
use aurora_storage::web::{PushSubscriptionRow, SessionRow};
use aurora_storage::{Database, StorageError, Uuid};

async fn role_pool(db: &TestDatabase, role: Role) -> sqlx::PgPool {
    let password = db.role_password().await;
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(db.admin_options().username(role.name()).password(&password))
        .await
        .unwrap()
}

/// Запись журнала обращений, на которую ссылается ответ Авроры.
async fn journal(app: &Database, aurora_id: Uuid) -> Uuid {
    let row = RequestRow {
        request_id: Uuid::now_v7(),
        correlation_id: Uuid::now_v7(),
        initiator: "owner".into(),
        model_id: Some("m".into()),
        provider_model: Some("m".into()),
        outcome: "ok".into(),
        input_cached_tokens: 0,
        input_uncached_tokens: 1,
        output_tokens: 1,
        reasoning_tokens: 0,
        cost_micro: 1,
        currency: Some("USD".into()),
        duration_ms: 1,
        flags: vec![],
        excluded_personal: 0,
        attempts: vec![],
    };
    let mut tx = app.begin().await.unwrap();
    tx.intelligence().insert(aurora_id, &row).await.unwrap();
    tx.commit().await.unwrap();
    row.request_id
}

async fn accept(
    app: &Database,
    aurora_id: Uuid,
    conversation_id: Uuid,
    client: Uuid,
    text: &str,
) -> Result<Accepted, StorageError> {
    let mut tx = app.begin().await.unwrap();
    let result = tx
        .conversation()
        .accept_owner_message(aurora_id, conversation_id, Uuid::now_v7(), client, text)
        .await;
    tx.commit().await.unwrap();
    result
}

#[tokio::test]
async fn conversation_flow() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let aurora_id = db.stub_identity().await;
    let app = db.connect_as(Role::App).await;
    let first = Uuid::now_v7();
    let second = Uuid::now_v7();
    let mut tx = app.begin().await.unwrap();
    let created = tx
        .conversation()
        .create(aurora_id, first, "web", Some("Про джаз"))
        .await
        .unwrap();
    assert_eq!(created.title.as_deref(), Some("Про джаз"));
    tx.conversation()
        .create(aurora_id, second, "web", None)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    // Неизвестный канал и пустой заголовок отклоняются.
    let mut tx = app.begin().await.unwrap();
    assert!(matches!(
        tx.conversation()
            .create(aurora_id, Uuid::now_v7(), "telegram", None)
            .await,
        Err(StorageError::Validation(_))
    ));
    drop(tx);
    let mut tx = app.begin().await.unwrap();
    assert!(matches!(
        tx.conversation()
            .create(aurora_id, Uuid::now_v7(), "web", Some("  "))
            .await,
        Err(StorageError::Validation(_))
    ));
    drop(tx);

    // Список: новые сверху, продолжение после указанного.
    let mut tx = app.begin().await.unwrap();
    let list = tx.conversation().list(aurora_id, None, 10).await.unwrap();
    let ids: Vec<Uuid> = list.iter().map(|c| c.conversation_id).collect();
    assert_eq!(ids, [second, first]);
    let rest = tx
        .conversation()
        .list(aurora_id, Some(second), 10)
        .await
        .unwrap();
    assert_eq!(rest.len(), 1);
    drop(tx);

    // Сообщение владельца ждёт ответа; второе в тот же диалог — конфликт, в другой — можно.
    let client = Uuid::now_v7();
    let Accepted::New(owner) = accept(&app, aurora_id, first, client, "Привет")
        .await
        .unwrap()
    else {
        panic!("ожидалось новое сообщение");
    };
    assert_eq!(
        (owner.seq, owner.reply.as_deref(), owner.author.as_str()),
        (1, Some("pending"), "owner")
    );
    assert!(matches!(
        accept(&app, aurora_id, first, Uuid::now_v7(), "Ещё").await,
        Err(StorageError::Conflict(_))
    ));
    accept(&app, aurora_id, second, Uuid::now_v7(), "В другом диалоге")
        .await
        .unwrap();
    // Повтор с тем же ключом — то же сообщение, без ответа.
    assert_eq!(
        accept(&app, aurora_id, first, client, "Привет")
            .await
            .unwrap(),
        Accepted::Repeated {
            owner: owner.clone(),
            reply: None
        }
    );
    // Пустое и слишком длинное — отклоняются; несуществующий диалог — NotFound.
    assert!(matches!(
        accept(&app, aurora_id, first, Uuid::now_v7(), " ").await,
        Err(StorageError::Validation(_))
    ));
    assert!(matches!(
        accept(&app, aurora_id, first, Uuid::now_v7(), &"я".repeat(32_001)).await,
        Err(StorageError::Validation(_))
    ));
    assert!(matches!(
        accept(&app, aurora_id, Uuid::now_v7(), Uuid::now_v7(), "кому?").await,
        Err(StorageError::NotFound(_))
    ));

    // Ответ Авроры: следующий номер, ссылка на журнал; повторить ответ нельзя.
    let request_id = journal(&app, aurora_id).await;
    let mut tx = app.begin().await.unwrap();
    let reply = tx
        .conversation()
        .answer(
            aurora_id,
            owner.message_id,
            Uuid::now_v7(),
            "Привет!",
            request_id,
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        (reply.seq, reply.author.as_str(), reply.request_id),
        (2, "aurora", Some(request_id))
    );
    let mut tx = app.begin().await.unwrap();
    assert!(matches!(
        tx.conversation()
            .answer(
                aurora_id,
                owner.message_id,
                Uuid::now_v7(),
                "ещё",
                request_id
            )
            .await,
        Err(StorageError::Conflict(_))
    ));
    drop(tx);
    // Повтор после ответа возвращает и ответ.
    let Accepted::Repeated {
        owner: repeated,
        reply: Some(repeated_reply),
    } = accept(&app, aurora_id, first, client, "Привет")
        .await
        .unwrap()
    else {
        panic!("ожидался повтор с ответом");
    };
    assert_eq!(repeated.reply.as_deref(), Some("answered"));
    assert_eq!(repeated_reply, reply);

    // Отказ модели: failed со ссылкой на обращение; после этого можно писать снова.
    let Accepted::New(next) = accept(&app, aurora_id, first, Uuid::now_v7(), "Как дела?")
        .await
        .unwrap()
    else {
        panic!("ожидалось новое сообщение");
    };
    assert_eq!(next.seq, 3);
    let failed_request = journal(&app, aurora_id).await;
    let mut tx = app.begin().await.unwrap();
    tx.conversation()
        .fail(aurora_id, next.message_id, Some(failed_request))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    accept(&app, aurora_id, first, Uuid::now_v7(), "Повторю")
        .await
        .unwrap();

    // Сообщения по порядку; последние перед указанным номером.
    let mut tx = app.begin().await.unwrap();
    let messages = tx.conversation().messages(first, None, 100).await.unwrap();
    let shape: Vec<(i32, &str, Option<&str>)> = messages
        .iter()
        .map(|m| (m.seq, m.author.as_str(), m.reply.as_deref()))
        .collect();
    assert_eq!(
        shape,
        [
            (1, "owner", Some("answered")),
            (2, "aurora", None),
            (3, "owner", Some("failed")),
            (4, "owner", Some("pending")),
        ]
    );
    assert_eq!(messages[2].request_id, Some(failed_request));
    let earlier = tx.conversation().messages(first, Some(4), 2).await.unwrap();
    assert_eq!(earlier.iter().map(|m| m.seq).collect::<Vec<_>>(), [2, 3]);
    drop(tx);

    // После аварии ожидающие отмечаются failed (здесь — два диалога).
    let mut tx = app.begin().await.unwrap();
    assert_eq!(
        tx.conversation().fail_all_pending(aurora_id).await.unwrap(),
        2
    );
    tx.commit().await.unwrap();

    // Уведомления: по порядку после номера; удаление диалога оставляет уведомление без ссылки.
    let mut tx = app.begin().await.unwrap();
    assert!(matches!(
        tx.conversation()
            .notify(aurora_id, "idea", "normal", None)
            .await,
        Err(StorageError::Validation(_))
    ));
    drop(tx);
    let mut tx = app.begin().await.unwrap();
    let n1 = tx
        .conversation()
        .notify(aurora_id, "reply", "normal", Some(first))
        .await
        .unwrap();
    let n2 = tx
        .conversation()
        .notify(aurora_id, "model_balance", "important", None)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(n2 > n1);

    let mut tx = app.begin().await.unwrap();
    assert!(tx.conversation().delete(aurora_id, first).await.unwrap());
    assert!(!tx.conversation().delete(aurora_id, first).await.unwrap());
    tx.commit().await.unwrap();
    let mut tx = app.begin().await.unwrap();
    assert!(
        tx.conversation()
            .messages(first, None, 100)
            .await
            .unwrap()
            .is_empty()
    );
    let after = tx
        .conversation()
        .notifications_after(aurora_id, 0, 10)
        .await
        .unwrap();
    assert_eq!(after.len(), 2);
    assert_eq!(after[0].notification_id, n1);
    assert_eq!(after[0].conversation_id, None, "ссылка снята удалением");
    assert!(
        tx.conversation()
            .notifications_after(aurora_id, n2, 10)
            .await
            .unwrap()
            .is_empty()
    );
    drop(tx);
    app.close().await;
    db.drop_database().await;
}

#[tokio::test]
async fn web_credentials_sessions_and_subscriptions() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let web = db.connect_as(Role::Web).await;
    let hash = "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHQ$aGFzaGhhc2hoYXNoaGFzaA";
    let secret = vec![7u8; 60];

    let mut tx = web.begin().await.unwrap();
    assert!(tx.web().owner().await.unwrap().is_none());
    tx.web().set_owner(hash, &secret).await.unwrap();
    // Не Argon2id — отклоняется базой.
    assert!(matches!(
        tx.web().set_owner("plain", &secret).await,
        Err(StorageError::Validation(_))
    ));
    drop(tx);
    let mut tx = web.begin().await.unwrap();
    tx.web().set_owner(hash, &secret).await.unwrap();
    // Шаг TOTP принимается один раз и только растущий.
    assert!(tx.web().accept_totp_step(100).await.unwrap());
    assert!(!tx.web().accept_totp_step(100).await.unwrap());
    assert!(!tx.web().accept_totp_step(99).await.unwrap());
    assert!(tx.web().accept_totp_step(101).await.unwrap());
    tx.web()
        .set_failures(5, Some(1_800_000_000_000))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut tx = web.begin().await.unwrap();
    let owner = tx.web().owner().await.unwrap().unwrap();
    assert!(owner.totp_confirmed);
    assert_eq!(
        (owner.totp_last_step, owner.failures, owner.locked_until_ms),
        (101, 5, Some(1_800_000_000_000))
    );
    // Новые учётные данные: TOTP снова не подтверждён, неудачи сброшены.
    tx.web().set_owner(hash, &secret).await.unwrap();
    let owner = tx.web().owner().await.unwrap().unwrap();
    assert_eq!(
        (
            owner.totp_confirmed,
            owner.totp_last_step,
            owner.failures,
            owner.locked_until_ms
        ),
        (false, 0, 0, None)
    );
    tx.commit().await.unwrap();

    // Сессии.
    let session = |byte: u8, created: i64| SessionRow {
        token_hash: vec![byte; 32],
        created_at_ms: created,
        last_seen_at_ms: created,
        expires_at_ms: created + 1000,
        user_agent: Some("тест".into()),
    };
    let mut tx = web.begin().await.unwrap();
    tx.web().create_session(&session(1, 1_000)).await.unwrap();
    tx.web().create_session(&session(2, 5_000)).await.unwrap();
    assert!(matches!(
        tx.web().create_session(&session(1, 1_000)).await,
        Err(StorageError::Conflict(_))
    ));
    drop(tx);
    let mut tx = web.begin().await.unwrap();
    tx.web().create_session(&session(1, 1_000)).await.unwrap();
    tx.web().create_session(&session(2, 5_000)).await.unwrap();
    assert!(matches!(
        tx.web()
            .create_session(&SessionRow {
                token_hash: vec![3; 31],
                ..session(3, 1)
            })
            .await,
        Err(StorageError::Validation(_))
    ));
    drop(tx);
    let mut tx = web.begin().await.unwrap();
    tx.web().create_session(&session(1, 1_000)).await.unwrap();
    tx.web().create_session(&session(2, 5_000)).await.unwrap();
    assert_eq!(
        tx.web().session(&[1; 32]).await.unwrap().unwrap(),
        session(1, 1_000)
    );
    assert!(
        tx.web()
            .touch_session(&[1; 32], 1_500, 2_500)
            .await
            .unwrap()
    );
    assert_eq!(
        tx.web()
            .session(&[1; 32])
            .await
            .unwrap()
            .unwrap()
            .expires_at_ms,
        2_500
    );
    // Истекла к 3000 только первая (до 2500).
    assert_eq!(tx.web().delete_expired_sessions(3_000).await.unwrap(), 1);
    assert_eq!(tx.web().sessions(10).await.unwrap().len(), 1);
    assert!(tx.web().delete_session(&[2; 32]).await.unwrap());
    assert!(!tx.web().delete_session(&[2; 32]).await.unwrap());
    tx.web().create_session(&session(4, 1)).await.unwrap();
    assert_eq!(tx.web().delete_all_sessions().await.unwrap(), 1);
    tx.commit().await.unwrap();

    // Аудит входа: только известные события.
    let mut tx = web.begin().await.unwrap();
    tx.web()
        .record_auth_event("login_failed", Some("203.0.113.7"), Some("тест"))
        .await
        .unwrap();
    tx.web()
        .record_auth_event("login_ok", None, None)
        .await
        .unwrap();
    let events = tx.web().auth_events(10).await.unwrap();
    assert_eq!(events[0].event, "login_ok");
    assert_eq!(events[1].address.as_deref(), Some("203.0.113.7"));
    assert!(matches!(
        tx.web()
            .record_auth_event("password=secret", None, None)
            .await,
        Err(StorageError::Validation(_))
    ));
    drop(tx);

    // Подписки: та же служба доставки заменяет ключи; только https.
    let subscription = |endpoint: &str, key: u8| PushSubscriptionRow {
        subscription_id: Uuid::now_v7(),
        endpoint: endpoint.into(),
        p256dh: vec![key; 65],
        auth: vec![key; 16],
        user_agent: None,
    };
    let mut tx = web.begin().await.unwrap();
    tx.web()
        .save_subscription(&subscription("https://push.example/a", 1))
        .await
        .unwrap();
    tx.web()
        .save_subscription(&subscription("https://push.example/a", 2))
        .await
        .unwrap();
    tx.web()
        .save_subscription(&subscription("https://push.example/b", 3))
        .await
        .unwrap();
    let all = tx.web().subscriptions().await.unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].p256dh, vec![2; 65]);
    assert!(
        tx.web()
            .delete_subscription("https://push.example/b")
            .await
            .unwrap()
    );
    assert_eq!(tx.web().delete_all_subscriptions().await.unwrap(), 1);
    tx.commit().await.unwrap();
    let mut tx = web.begin().await.unwrap();
    assert!(matches!(
        tx.web()
            .save_subscription(&subscription("http://push.example/c", 1))
            .await,
        Err(StorageError::Validation(_))
    ));
    drop(tx);

    // Номер доставленного уведомления не уменьшается.
    let mut tx = web.begin().await.unwrap();
    assert_eq!(tx.web().last_delivered().await.unwrap(), 0);
    tx.web().set_last_delivered(7).await.unwrap();
    tx.web().set_last_delivered(3).await.unwrap();
    assert_eq!(tx.web().last_delivered().await.unwrap(), 7);
    tx.commit().await.unwrap();
    web.close().await;
    db.drop_database().await;
}

/// Адаптер (`aurora_web`) не видит данных Авроры; ядро (`aurora_app`) не видит данных адаптера и не может
/// удалять сообщения напрямую или менять уведомления.
#[tokio::test]
async fn roles_are_separated() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let aurora_id = db.stub_identity().await;
    let app = db.connect_as(Role::App).await;
    let mut tx = app.begin().await.unwrap();
    tx.conversation()
        .create(aurora_id, Uuid::now_v7(), "web", None)
        .await
        .unwrap();
    tx.conversation()
        .notify(aurora_id, "reply", "normal", None)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    app.close().await;

    let web = role_pool(&db, Role::Web).await;
    for statement in [
        "SELECT * FROM identity.aurora",
        "SELECT * FROM identity.events",
        "SELECT * FROM personality.events",
        "SELECT * FROM memory.memories",
        "SELECT * FROM memory.events",
        "SELECT * FROM intelligence.requests",
        "SELECT * FROM conversation.conversations",
        "SELECT * FROM conversation.messages",
        "SELECT * FROM conversation.notifications",
        "SELECT * FROM system.instances",
        "DELETE FROM web.auth_events",
        "UPDATE web.auth_events SET event = 'login_ok'",
        "DELETE FROM web.delivery",
        "CREATE TABLE web.extra (x int)",
    ] {
        let error = sqlx::raw_sql(statement).execute(&web).await.unwrap_err();
        assert!(
            matches!(StorageError::from(error), StorageError::Permission(_)),
            "{statement} должен быть запрещён адаптеру"
        );
    }
    web.close().await;

    let core = role_pool(&db, Role::App).await;
    for statement in [
        "SELECT * FROM web.owner",
        "SELECT * FROM web.sessions",
        "SELECT * FROM web.push_subscriptions",
        "DELETE FROM conversation.messages",
        "UPDATE conversation.notifications SET kind = 'reply'",
        "DELETE FROM conversation.notifications",
    ] {
        let error = sqlx::raw_sql(statement).execute(&core).await.unwrap_err();
        assert!(
            matches!(StorageError::from(error), StorageError::Permission(_)),
            "{statement} должен быть запрещён ядру"
        );
    }
    core.close().await;

    // Резервирование читает обе схемы (они входят в копии).
    let backup = role_pool(&db, Role::Backup).await;
    for table in ["conversation.notifications", "web.delivery"] {
        let sql = format!("SELECT count(*) FROM {table}");
        let count: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .fetch_one(&backup)
            .await
            .unwrap();
        assert_eq!(count, 1, "{table}");
    }
    backup.close().await;
    db.drop_database().await;
}
