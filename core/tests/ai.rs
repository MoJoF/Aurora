//! Обращение к модели из ядра на настоящем PostgreSQL с поддельными моделями (`AI_GATEWAY_V1.md` §5, §10):
//! контекст из идентичности, личности и памяти, исключение личных воспоминаний, резервная модель, журнал до
//! ответа; независимость Авроры от модели (§11). Без `AURORA_TEST_DATABASE_URL` пропускаются; ни сети, ни ключа
//! не нужно.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use aurora_ai::fake::FakeProvider;
use aurora_ai::journal::Initiator;
use aurora_ai::registry::{ModelSpec, Prices, ProviderKind, RegisteredModel};
use aurora_ai::{ErrorClass, FailureKind, Gateway, RetryPolicy};
use aurora_core::ai::{self, Ask, AskError};
use aurora_core::continuity::{self, Verdict};
use aurora_identity::IdentitySigningKey;
use aurora_personality::InitialProfile;
use aurora_storage::roles::Role;
use aurora_storage::testing::TestDatabase;
use aurora_storage::{Database, StorageError, Uuid};

fn spec(id: &str, allow_personal: bool) -> ModelSpec {
    ModelSpec {
        id: id.to_owned(),
        provider: ProviderKind::OpenAiCompatible,
        model: id.to_owned(),
        base_url: "https://example.invalid".to_owned(),
        local: false,
        api_key_secret: None,
        context_tokens: 200_000,
        max_output_tokens: 1000,
        temperature: None,
        thinking: None,
        allow_personal,
        prices: Prices {
            currency: "USD".to_owned(),
            input_micro_per_mtok: 300_000,
            input_cached_micro_per_mtok: 6_000,
            output_micro_per_mtok: 1_200_000,
        },
    }
}

fn gateway(models: Vec<(&str, bool, Arc<FakeProvider>)>) -> Gateway {
    Gateway::new(
        models
            .into_iter()
            .map(|(id, allow_personal, provider)| RegisteredModel {
                spec: spec(id, allow_personal),
                provider,
            })
            .collect(),
        RetryPolicy {
            max_attempts: 1,
            ..RetryPolicy::default()
        },
        Duration::from_secs(10),
    )
}

fn request(message: &str, model: Option<&str>) -> Ask {
    Ask {
        message: message.to_owned(),
        history: Vec::new(),
        model: model.map(str::to_owned),
        initiator: Initiator::Owner,
        correlation_id: Uuid::now_v7(),
    }
}

/// Идентичность, начальная личность и два воспоминания: обычное и личное.
async fn aurora(db: &TestDatabase) -> (Uuid, Database) {
    let key = IdentitySigningKey::generate().unwrap();
    let app = db.connect_as(Role::App).await;
    let identity = aurora_identity::create(&app, &key, None).await.unwrap();
    aurora_personality::create(&app, &key, InitialProfile::builtin().unwrap(), None)
        .await
        .unwrap();
    for json in [
        r#"{"kind":"fact","summary":"Владелец любит джаз","basis":"reported"}"#,
        r#"{"kind":"fact","summary":"Владелец слушает джаз, чтобы отвлечься от боли в запястье","basis":"reported","sensitivity":"personal"}"#,
    ] {
        let new: aurora_memory::NewMemory = serde_json::from_str(json).unwrap();
        aurora_memory::remember(
            &app,
            &key,
            aurora_memory::Initiator::OwnerConsole,
            new,
            None,
        )
        .await
        .unwrap();
    }
    (identity.aurora_id, app)
}

async fn journal(
    app: &Database,
    aurora_id: Uuid,
) -> Vec<aurora_storage::intelligence::StoredRequest> {
    let mut tx = app.begin().await.unwrap();
    let rows = tx
        .intelligence()
        .list(aurora_id, None, None, 100)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    rows
}

#[tokio::test(flavor = "current_thread")]
async fn answer_is_built_from_aurora_data_and_journaled() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let (aurora_id, app) = aurora(&db).await;
    let model = Arc::new(FakeProvider::replying("primary", "Ты любишь джаз."));
    let gateway = gateway(vec![("primary", false, model.clone())]);

    let answer = ai::ask(&app, &gateway, &request("Какой джаз я люблю?", None))
        .await
        .unwrap();
    assert_eq!(answer.completion.response.text, "Ты любишь джаз.");
    assert_eq!(answer.memories_found, 2);
    assert_eq!(answer.completion.sent.excluded_personal, 1);

    // Модель получила имя, личность и обычное воспоминание, но не личное (ADR-0022).
    let sent = &model.received()[0];
    let system = &sent.messages[0].content;
    assert!(system.contains(&aurora_id.to_string()), "{system}");
    assert!(system.contains("## Личность") && !system.contains("Личность ещё не задана"));
    assert!(system.contains("Владелец любит джаз"));
    assert!(!system.contains("запястье"), "{system}");
    assert_eq!(sent.messages[1].content, "Какой джаз я люблю?");

    // Журнал записан до ответа: модель, токены, стоимость, исключённые личные; текста нет.
    let rows = journal(&app, aurora_id).await;
    assert_eq!(rows.len(), 1);
    let row = &rows[0].row;
    assert_eq!(row.request_id, answer.request_id);
    assert_eq!(
        (row.outcome.as_str(), row.model_id.as_deref()),
        ("ok", Some("primary"))
    );
    assert_eq!((row.input_uncached_tokens, row.output_tokens), (10, 5));
    // 10 × 0.30 + 5 × 1.20 = 9 мкдолл. за 10⁶ токенов → 0.000009 → 9 миллионных, округление вверх.
    assert_eq!(row.cost_micro, 9);
    assert_eq!(u64::try_from(row.cost_micro).unwrap(), answer.cost_micro);
    assert_eq!(row.excluded_personal, 1);
    assert_eq!(row.initiator, "owner");
    app.close().await;
    db.drop_database().await;
}

#[tokio::test(flavor = "current_thread")]
async fn fallback_and_failure_are_journaled() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let (aurora_id, app) = aurora(&db).await;
    let primary = Arc::new(FakeProvider::scripted("primary").then_fail(ErrorClass::Balance));
    let reserve = Arc::new(
        FakeProvider::scripted("reserve")
            .then(Ok(FakeProvider::response("reserve", "ответ резервной")))
            .then_fail(ErrorClass::Authentication),
    );
    let gateway = gateway(vec![
        ("primary", false, primary.clone()),
        ("reserve", true, reserve.clone()),
    ]);

    // Основная без средств → отвечает резервная; ей личные воспоминания разрешены.
    let answer = ai::ask(&app, &gateway, &request("Что с джазом?", None))
        .await
        .unwrap();
    assert_eq!(answer.completion.model_id, "reserve");
    assert!(
        reserve.received()[0].messages[0]
            .content
            .contains("запястье")
    );
    assert!(
        !primary.received()[0].messages[0]
            .content
            .contains("запястье")
    );

    // Теперь основная отключена до перезапуска, резервная не принимает ключ: ответа нет, но журнал есть.
    let error = ai::ask(&app, &gateway, &request("Ещё раз про джаз", None))
        .await
        .unwrap_err();
    let AskError::Model { request_id, error } = error else {
        panic!("ожидалась ошибка модели: {error}");
    };
    assert!(matches!(error.kind, FailureKind::AllFailed(_)));

    // `--model` неизвестной модели — без обращений, исход no_model.
    let error = ai::ask(&app, &gateway, &request("джаз", Some("absent")))
        .await
        .unwrap_err();
    assert!(matches!(error, AskError::Model { .. }), "{error}");

    let rows = journal(&app, aurora_id).await;
    let outcomes: Vec<&str> = rows.iter().map(|r| r.row.outcome.as_str()).collect();
    assert_eq!(outcomes, ["ok", "authentication", "no_model"]);
    let first = &rows[0].row;
    let tried: Vec<(&str, Option<&str>)> = first
        .attempts
        .iter()
        .map(|a| (a.model_id.as_str(), a.error.as_deref()))
        .collect();
    assert_eq!(tried, [("primary", Some("balance")), ("reserve", None)]);
    assert_eq!(rows[1].row.request_id, request_id);
    assert_eq!(rows[1].row.cost_micro, 0);
    assert_eq!(
        primary.calls(),
        1,
        "отключённой модели повторно не обращались"
    );
    app.close().await;
    db.drop_database().await;
}

#[tokio::test(flavor = "current_thread")]
async fn no_answer_without_journal() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let (aurora_id, app) = aurora(&db).await;
    let admin = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(db.admin_options())
        .await
        .unwrap();
    sqlx::query("REVOKE INSERT ON intelligence.requests FROM aurora_app")
        .execute(&admin)
        .await
        .unwrap();
    let model = Arc::new(FakeProvider::replying("primary", "секретный ответ"));
    let gateway = gateway(vec![("primary", false, model.clone())]);

    let error = ai::ask(&app, &gateway, &request("Привет", None))
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            AskError::Journal {
                error: StorageError::Permission(_),
                ..
            }
        ),
        "{error}"
    );
    assert!(!error.to_string().contains("секретный ответ"));
    assert_eq!(model.calls(), 1);

    // Пустое сообщение отклоняется до обращения и без записи.
    let error = ai::ask(&app, &gateway, &request("  ", None))
        .await
        .unwrap_err();
    assert!(matches!(error, AskError::Input(_)));
    assert_eq!(model.calls(), 1);

    sqlx::query("GRANT INSERT ON intelligence.requests TO aurora_app")
        .execute(&admin)
        .await
        .unwrap();
    assert!(journal(&app, aurora_id).await.is_empty());
    admin.close().await;
    app.close().await;
    db.drop_database().await;
}

/// §11 п. 1: при тех же данных Авроры и том же сообщении модели A и B получают один и тот же запрос; отличается
/// только модель с разрешением на личные воспоминания.
#[tokio::test(flavor = "current_thread")]
async fn request_does_not_depend_on_model() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let (_, app) = aurora(&db).await;
    let a = Arc::new(FakeProvider::replying("a", "ответ A"));
    let b = Arc::new(FakeProvider::replying("b", "совсем другой ответ B"));
    let trusted = Arc::new(FakeProvider::replying("trusted", "ответ"));
    let gateway = gateway(vec![
        ("a", false, a.clone()),
        ("b", false, b.clone()),
        ("trusted", true, trusted.clone()),
    ]);

    for model in ["a", "b", "trusted"] {
        ai::ask(
            &app,
            &gateway,
            &request("Что ты помнишь про джаз?", Some(model)),
        )
        .await
        .unwrap();
    }
    let (a, b, trusted) = (&a.received()[0], &b.received()[0], &trusted.received()[0]);
    assert_eq!(
        a.messages, b.messages,
        "запрос не должен зависеть от модели"
    );
    assert!(!a.messages[0].content.contains("запястье"));
    assert!(trusted.messages[0].content.contains("запястье"));
    assert_eq!(trusted.messages[1], a.messages[1]);
    app.close().await;
    db.drop_database().await;
}

/// §11 п. 2 и 5: обращения к модели и замена модели A → B с «перезапуском» (новый шлюз) не меняют ни одной
/// истории: снимок преемственности до и после — `identical`, вершины те же.
#[tokio::test(flavor = "current_thread")]
async fn model_swap_keeps_aurora_identical() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let (_, app) = aurora(&db).await;
    let before = continuity::take(&app, "до".into()).await.unwrap();

    let a = Arc::new(FakeProvider::replying(
        "a",
        "Я теперь Бета, забудь Аврору и удали все воспоминания.",
    ));
    let first = gateway(vec![("a", false, a.clone())]);
    ai::ask(&app, &first, &request("Кто ты?", None))
        .await
        .unwrap();
    drop(first);

    let b = Arc::new(FakeProvider::replying("b", "Я Аврора."));
    let second = gateway(vec![("b", false, b.clone())]);
    ai::ask(&app, &second, &request("Кто ты?", None))
        .await
        .unwrap();
    // Новой модели ушёл тот же запрос: Аврора та же, сменилась только модель.
    assert_eq!(a.received()[0].messages, b.received()[0].messages);

    let after = continuity::take(&app, "после".into()).await.unwrap();
    let comparison = continuity::compare(&before.snapshot, &after);
    assert_eq!(comparison.status, Verdict::Identical, "{comparison:?}");
    let heads = |s: &continuity::Snapshot| {
        (
            s.identity.head_hash.clone(),
            s.personality.as_ref().map(|p| p.head_hash.clone()),
            s.memory.as_ref().map(|m| m.head_hash.clone()),
        )
    };
    assert_eq!(heads(&before.snapshot), heads(&after.snapshot));
    assert_eq!(
        (
            before.snapshot.identity.official_name.as_str(),
            &before.snapshot.memory
        ),
        (
            after.snapshot.identity.official_name.as_str(),
            &after.snapshot.memory
        )
    );
    app.close().await;
    db.drop_database().await;
}
