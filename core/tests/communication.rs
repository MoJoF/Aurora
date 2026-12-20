//! Канал общения в ядре на настоящем PostgreSQL с поддельной моделью (`COMMUNICATION_V1.md` §3–6, §9, §12):
//! диалог и история в запросе, повторная отправка, отказ модели и уведомления, восстановление после аварии,
//! внутренний API с токеном канала, неизменность идентичности, личности и памяти. Без
//! `AURORA_TEST_DATABASE_URL` пропускаются; ни сети, ни ключа не нужно.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use aurora_ai::fake::FakeProvider;
use aurora_ai::provider::Role as MessageRole;
use aurora_ai::registry::{ModelSpec, Prices, ProviderKind, RegisteredModel};
use aurora_ai::{ErrorClass, Gateway, RetryPolicy};
use aurora_core::activity::{ActivityBoard, ActivityState};
use aurora_core::communication::{self, FailureReason, SendError, Sent, Service};
use aurora_core::continuity::{self, Verdict};
use aurora_identity::IdentitySigningKey;
use aurora_personality::InitialProfile;
use aurora_secret::Secret;
use aurora_storage::conversation::Accepted;
use aurora_storage::roles::Role;
use aurora_storage::testing::TestDatabase;
use aurora_storage::{Database, Uuid};
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use tower::ServiceExt as _;

const TOKEN: &str = "test-channel-token-0123456789abcdef";

fn activity() -> Arc<ActivityBoard> {
    Arc::new(ActivityBoard::new())
}

fn gateway(provider: Arc<FakeProvider>) -> Arc<Gateway> {
    let spec = ModelSpec {
        id: "fake".to_owned(),
        provider: ProviderKind::OpenAiCompatible,
        model: "fake".to_owned(),
        base_url: "https://example.invalid".to_owned(),
        local: false,
        api_key_secret: None,
        context_tokens: 200_000,
        max_output_tokens: 1000,
        temperature: None,
        thinking: None,
        allow_personal: false,
        prices: Prices {
            currency: "USD".to_owned(),
            input_micro_per_mtok: 300_000,
            input_cached_micro_per_mtok: 6_000,
            output_micro_per_mtok: 1_200_000,
        },
    };
    Arc::new(Gateway::new(
        vec![RegisteredModel { spec, provider }],
        RetryPolicy {
            max_attempts: 1,
            ..RetryPolicy::default()
        },
        Duration::from_secs(10),
    ))
}

/// Идентичность, личность и одно личное воспоминание.
async fn aurora(db: &TestDatabase) -> Database {
    let key = IdentitySigningKey::generate().unwrap();
    let app = db.connect_as(Role::App).await;
    aurora_identity::create(&app, &key, None).await.unwrap();
    aurora_personality::create(&app, &key, InitialProfile::builtin().unwrap(), None)
        .await
        .unwrap();
    let new: aurora_memory::NewMemory = serde_json::from_str(
        r#"{"kind":"fact","summary":"Владелец слушает джаз от бессонницы","basis":"reported","sensitivity":"personal"}"#,
    )
    .unwrap();
    aurora_memory::remember(
        &app,
        &key,
        aurora_memory::Initiator::OwnerConsole,
        new,
        None,
    )
    .await
    .unwrap();
    app
}

fn texts(request: &aurora_ai::provider::ModelRequest) -> Vec<(MessageRole, String)> {
    request
        .messages
        .iter()
        .skip(1)
        .map(|m| (m.role, m.content.clone()))
        .collect()
}

#[tokio::test(flavor = "current_thread")]
async fn dialogue_history_repeat_and_notifications() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let app = aurora(&db).await;
    let before = continuity::take(&app, "до".into()).await.unwrap();
    let model = Arc::new(FakeProvider::replying("fake", "Слушаю."));
    let service = Service::new(app.clone(), gateway(model.clone()), activity())
        .await
        .unwrap();

    let first = service.create(Some("Про джаз")).await.unwrap();
    let other = service.create(None).await.unwrap();
    let client = Uuid::now_v7();
    let Sent::Answered { owner, reply } = service
        .send(first.conversation_id, client, "Привет, я люблю джаз")
        .await
        .unwrap()
    else {
        panic!("ожидался ответ");
    };
    assert_eq!(owner.reply.as_deref(), Some("answered"));
    assert_eq!(
        (reply.author.as_str(), reply.text.as_str()),
        ("aurora", "Слушаю.")
    );
    assert!(reply.request_id.is_some());

    // Сообщение в другом диалоге не попадает в историю первого.
    service
        .send(
            other.conversation_id,
            Uuid::now_v7(),
            "Секрет другого диалога",
        )
        .await
        .unwrap();
    service
        .send(first.conversation_id, Uuid::now_v7(), "А что ещё?")
        .await
        .unwrap();
    let received = model.received();
    assert_eq!(received.len(), 3);
    assert_eq!(
        texts(&received[0]),
        [(MessageRole::User, "Привет, я люблю джаз".into())]
    );
    assert_eq!(
        texts(&received[2]),
        [
            (MessageRole::User, "Привет, я люблю джаз".into()),
            (MessageRole::Assistant, "Слушаю.".into()),
            (MessageRole::User, "А что ещё?".into()),
        ]
    );
    // Личное воспоминание по-прежнему не передаётся (ADR-0022).
    assert!(!received[0].messages[0].content.contains("бессонниц"));

    // Повтор с тем же ключом — тот же ответ, модель второй раз не вызывается.
    let again = service
        .send(first.conversation_id, client, "Привет, я люблю джаз")
        .await
        .unwrap();
    assert_eq!(again, Sent::Answered { owner, reply });
    assert_eq!(model.calls(), 3);

    // Ошибки ввода и несуществующий диалог.
    assert!(matches!(
        service
            .send(first.conversation_id, Uuid::now_v7(), "   ")
            .await,
        Err(SendError::Invalid(_))
    ));
    assert!(matches!(
        service.send(Uuid::now_v7(), Uuid::now_v7(), "кому?").await,
        Err(SendError::NotFound)
    ));

    // История диалога сохранена по порядку.
    let messages = service
        .messages(first.conversation_id, None, 100)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(messages.len(), 4);
    assert!(
        service
            .messages(Uuid::now_v7(), None, 10)
            .await
            .unwrap()
            .is_none()
    );

    // Уведомления «Аврора ответила» — по одному на ответ, по порядку.
    let all = service.notifications(0, Duration::ZERO).await.unwrap();
    assert_eq!(all.len(), 3);
    assert!(
        all.iter()
            .all(|n| n.kind == "reply" && n.importance == "normal")
    );
    assert_eq!(all[0].conversation_id, Some(first.conversation_id));
    let last = all[2].notification_id;
    assert!(
        service
            .notifications(last, Duration::ZERO)
            .await
            .unwrap()
            .is_empty()
    );

    // Ожидание новых уведомлений прерывается ответом.
    let service = Arc::new(service);
    let waiter = {
        let service = Arc::clone(&service);
        tokio::spawn(async move {
            let started = Instant::now();
            let rows = service
                .notifications(last, Duration::from_secs(20))
                .await
                .unwrap();
            (rows, started.elapsed())
        })
    };
    tokio::task::yield_now().await;
    service
        .send(other.conversation_id, Uuid::now_v7(), "Ещё вопрос")
        .await
        .unwrap();
    let (rows, waited) = waiter.await.unwrap();
    assert_eq!(rows.len(), 1);
    assert!(
        waited < Duration::from_secs(10),
        "ожидание не прервано: {waited:?}"
    );

    // Удаление диалога.
    assert!(service.delete(other.conversation_id).await.unwrap());
    assert!(
        service
            .messages(other.conversation_id, None, 10)
            .await
            .unwrap()
            .is_none()
    );

    // Переписка не изменила идентичность, личность и память.
    let after = continuity::take(&app, "после".into()).await.unwrap();
    assert_eq!(
        continuity::compare(&before.snapshot, &after).status,
        Verdict::Identical
    );
    app.close().await;
    db.drop_database().await;
}

#[tokio::test(flavor = "current_thread")]
async fn model_failure_is_not_imitated_and_is_notified() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let app = aurora(&db).await;
    let model = Arc::new(FakeProvider::scripted("fake").then_fail(ErrorClass::Balance));
    let service = Service::new(app.clone(), gateway(model), activity())
        .await
        .unwrap();
    let conversation = service.create(None).await.unwrap();
    let client = Uuid::now_v7();

    let Sent::Failed {
        owner,
        reason,
        request_id,
    } = service
        .send(conversation.conversation_id, client, "Ты здесь?")
        .await
        .unwrap()
    else {
        panic!("ожидался отказ");
    };
    assert_eq!(reason, FailureReason::Balance);
    assert_eq!(owner.reply.as_deref(), Some("failed"));
    assert!(request_id.is_some());
    let notes = service.notifications(0, Duration::ZERO).await.unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(
        (notes[0].kind.as_str(), notes[0].importance.as_str()),
        ("model_balance", "important")
    );

    // Повтор неотвеченного — снова отказ, без обращения к модели и без нового уведомления.
    assert!(matches!(
        service
            .send(conversation.conversation_id, client, "Ты здесь?")
            .await
            .unwrap(),
        Sent::Failed { .. }
    ));
    assert_eq!(
        service
            .notifications(0, Duration::ZERO)
            .await
            .unwrap()
            .len(),
        1
    );

    // Модель отключена до перезапуска (баланс): следующий отказ — «недоступна».
    let Sent::Failed { reason, .. } = service
        .send(conversation.conversation_id, Uuid::now_v7(), "А теперь?")
        .await
        .unwrap()
    else {
        panic!("ожидался отказ");
    };
    assert_eq!(reason, FailureReason::Unavailable);
    let messages = service
        .messages(conversation.conversation_id, None, 10)
        .await
        .unwrap()
        .unwrap();
    assert!(
        messages
            .iter()
            .all(|m| m.author == "owner" && m.reply.as_deref() == Some("failed"))
    );
    app.close().await;
    db.drop_database().await;
}

#[tokio::test(flavor = "current_thread")]
async fn pending_messages_are_failed_after_crash() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let app = aurora(&db).await;
    let service = Service::new(
        app.clone(),
        gateway(Arc::new(FakeProvider::replying("fake", "ок"))),
        activity(),
    )
    .await
    .unwrap();
    let conversation = service.create(None).await.unwrap();
    // Сообщение записано, а ответа нет: ядро «упало» во время обращения к модели.
    let mut tx = app.begin().await.unwrap();
    let accepted = tx
        .conversation()
        .accept_owner_message(
            service.aurora_id(),
            conversation.conversation_id,
            Uuid::now_v7(),
            Uuid::now_v7(),
            "Ответишь?",
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(matches!(accepted, Accepted::New(_)));
    assert!(matches!(
        service
            .send(conversation.conversation_id, Uuid::now_v7(), "Ещё")
            .await,
        Err(SendError::Busy)
    ));
    assert_eq!(service.recover().await.unwrap(), 1);
    assert!(matches!(
        service
            .send(conversation.conversation_id, Uuid::now_v7(), "Ещё")
            .await
            .unwrap(),
        Sent::Answered { .. }
    ));
    app.close().await;
    db.drop_database().await;
}

async fn call(
    app: &axum::Router,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut request = Request::builder().method(method).uri(path);
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let request = match body {
        Some(body) => request
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string())),
        None => request.body(Body::empty()),
    }
    .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, value)
}

#[tokio::test(flavor = "current_thread")]
async fn internal_api_requires_channel_token() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let app_db = aurora(&db).await;
    let service = Service::new(
        app_db.clone(),
        gateway(Arc::new(FakeProvider::replying("fake", "Здравствуй."))),
        activity(),
    )
    .await
    .unwrap();
    let app = communication::router(Arc::new(service), &Secret::new(TOKEN.to_owned()));

    // Без токена, с чужим токеном, на неизвестный путь — 401: путь не раскрывается.
    for (path, token) in [
        ("/internal/v1/conversations", None),
        (
            "/internal/v1/conversations",
            Some("wrong-token-wrong-token-wrong-token"),
        ),
        ("/internal/v1/status", Some("")),
        ("/internal/v1/anything", None),
    ] {
        let (status, body) = call(&app, "GET", path, token, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");
        assert_eq!(body["error"]["code"], "AUTHENTICATION_REQUIRED");
    }

    let t = Some(TOKEN);
    let (status, created) = call(
        &app,
        "POST",
        "/internal/v1/conversations",
        t,
        Some(json!({ "title": "Первый" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let id = created["data"]["id"].as_str().unwrap().to_owned();
    assert_eq!(created["data"]["title"], "Первый");
    assert!(created["meta"]["request_id"].is_string());

    let path = format!("/internal/v1/conversations/{id}/messages");
    let (status, sent) = call(
        &app,
        "POST",
        &path,
        t,
        Some(json!({ "text": "Привет", "client_message_id": Uuid::now_v7() })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{sent}");
    assert_eq!(sent["data"]["reply"]["text"], "Здравствуй.");
    assert_eq!(sent["data"]["owner_message"]["reply"], "answered");

    let (status, empty) = call(
        &app,
        "POST",
        &path,
        t,
        Some(json!({ "text": " ", "client_message_id": Uuid::now_v7() })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(empty["error"]["code"], "VALIDATION_ERROR");

    let (status, list) = call(&app, "GET", &path, t, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["data"].as_array().unwrap().len(), 2);

    let (status, _) = call(
        &app,
        "PATCH",
        &format!("/internal/v1/conversations/{id}"),
        t,
        Some(json!({ "title": "Переименован" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, all) = call(&app, "GET", "/internal/v1/conversations", t, None).await;
    assert_eq!(all["data"][0]["title"], "Переименован");

    let (status, notes) = call(
        &app,
        "GET",
        "/internal/v1/notifications?after=0&wait=1",
        t,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(notes["data"][0]["kind"], "reply");

    let (status, state) = call(&app, "GET", "/internal/v1/status", t, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(state["data"]["models"][0]["id"], "fake");
    assert_eq!(state["data"]["usage"]["today"][0]["requests"], 1);

    let unknown = format!("/internal/v1/conversations/{}/messages", Uuid::now_v7());
    let (status, _) = call(&app, "GET", &unknown, t, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(&app, "GET", "/internal/v1/anything", t, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // Лишние поля и неверный JSON отклоняются.
    let (status, _) = call(
        &app,
        "POST",
        &path,
        t,
        Some(json!({ "text": "x", "client_message_id": Uuid::now_v7(), "author": "aurora" })),
    )
    .await;
    assert!(status.is_client_error(), "{status}");

    let (status, _) = call(
        &app,
        "DELETE",
        &format!("/internal/v1/conversations/{id}"),
        t,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = call(
        &app,
        "DELETE",
        &format!("/internal/v1/conversations/{id}"),
        t,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    app_db.close().await;
    db.drop_database().await;
}

#[tokio::test]
async fn activity_is_busy_while_answering_and_idle_after() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let app = aurora(&db).await;
    let activity = activity();
    let model = Arc::new(FakeProvider::replying("fake", "Да.").delayed(Duration::from_millis(500)));
    let service = Arc::new(
        Service::new(app.clone(), gateway(model), Arc::clone(&activity))
            .await
            .unwrap(),
    );
    let conversation = service.create(None).await.unwrap();
    assert_eq!(
        activity.snapshot().state,
        ActivityState::Idle,
        "до отправки Аврора свободна"
    );

    let conversation_id = conversation.conversation_id;
    let sender = {
        let service = Arc::clone(&service);
        tokio::spawn(async move {
            service
                .send(conversation_id, Uuid::now_v7(), "Привет")
                .await
        })
    };
    // Ждём начала работы: на загруженной машине обращение к модели может начаться не сразу.
    let mut busy = activity.snapshot();
    for _ in 0..200 {
        if busy.state == ActivityState::Busy {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        busy = activity.snapshot();
    }
    assert_eq!(busy.state, ActivityState::Busy, "пока модель отвечает");
    assert_eq!(busy.title, "Готовит ответ");

    let result = sender.await.unwrap();
    assert!(matches!(result, Ok(Sent::Answered { .. })), "{result:?}");
    assert_eq!(
        activity.snapshot().state,
        ActivityState::Idle,
        "после ответа Аврора свободна"
    );
    app.close().await;
    db.drop_database().await;
}
