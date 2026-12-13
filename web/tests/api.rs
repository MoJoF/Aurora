//! Публичный API адаптера на настоящем PostgreSQL: сессии, защита запросов, передача в ядро
//! (`COMMUNICATION_V1.md` §7–8, §12).
//!
//! Ядро заменено поддельной реализацией: проверяется адаптер, а не сеть. Без `AURORA_TEST_DATABASE_URL`
//! тесты пропускаются.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::missing_panics_doc)]

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aurora_secret::Secret;
use aurora_storage::roles::Role;
use aurora_storage::testing::TestDatabase;
use aurora_web::api::{self, AppState};
use aurora_web::auth::{Accounts, SessionPolicy};
use aurora_web::core_client::{BoxFuture, CoreApi, CoreError, CoreResponse};
use aurora_web::secretbox::SecretBox;
use aurora_web::settings::{Config, Environment};
use aurora_web::static_ui::Ui;
use aurora_web::time::{format_utc, now_ms};
use aurora_web::totp;
use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use serde_json::{Value, json};
use tower::ServiceExt as _;
use zeroize::Zeroizing;

const PASSWORD: &str = "правильный-пароль-2026";
const ORIGIN: &str = "https://web.test";
const COOKIE: &str = "__Host-aurora_session";
const MESSAGES: &str = "/api/v1/conversations/019a0000-0000-7000-8000-000000000001/messages";
const CONVERSATIONS: &str = "/api/v1/conversations";

/// Поддельное ядро: запоминает запросы и отвечает заданным ответом.
#[derive(Default)]
struct FakeCore {
    requests: Mutex<Vec<String>>,
    response: Mutex<Option<Result<CoreResponse, String>>>,
}

impl FakeCore {
    fn answer(status: StatusCode, body: &str) -> Arc<Self> {
        let core = Self::default();
        *core.response.lock().expect("ответ") = Some(Ok(CoreResponse {
            status,
            body: body.as_bytes().to_vec(),
        }));
        Arc::new(core)
    }

    fn failing() -> Arc<Self> {
        let core = Self::default();
        *core.response.lock().expect("ответ") = Some(Err("нет связи".into()));
        Arc::new(core)
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().expect("запросы").clone()
    }
}

impl CoreApi for FakeCore {
    fn request<'a>(
        &'a self,
        method: Method,
        path: String,
        body: Option<Vec<u8>>,
    ) -> BoxFuture<'a, Result<CoreResponse, CoreError>> {
        Box::pin(async move {
            self.requests.lock().expect("запросы").push(format!(
                "{method} {path} {} байт",
                body.map_or(0, |b| b.len())
            ));
            match self.response.lock().expect("ответ").clone() {
                Some(Ok(response)) => Ok(response),
                Some(Err(message)) => Err(CoreError(message)),
                None => Err(CoreError("нет ответа".into())),
            }
        })
    }
}

struct TestApp {
    db: TestDatabase,
    router: Router,
    core: Arc<FakeCore>,
    secret: Zeroizing<Vec<u8>>,
}

fn policy() -> SessionPolicy {
    SessionPolicy {
        idle: Duration::from_secs(7 * 86_400),
        max: Duration::from_secs(30 * 86_400),
    }
}

fn current_code(secret: &[u8]) -> String {
    let secs = u64::try_from(now_ms() / 1000).expect("время");
    totp::code(secret, totp::step_at(secs)).expect("код")
}

async fn test_app(core: Arc<FakeCore>) -> Option<TestApp> {
    let config = Config::parse(
        include_str!("../../configs/web/test.toml"),
        Environment::Test,
    )
    .expect("конфигурация");
    test_app_with(core, config).await
}

async fn test_app_with(core: Arc<FakeCore>, config: Config) -> Option<TestApp> {
    let db = TestDatabase::migrated().await?;
    let web = db.connect_as(Role::Web).await;
    let key = SecretBox::from_secret(&Secret::new(SecretBox::random_key().expect("ключ")))
        .expect("ключ шифрования");
    let accounts = Arc::new(Accounts::new(web, key, policy()));
    let setup = accounts.setup(PASSWORD, false).await.expect("настройка");
    // Свой каталог на каждую проверку: параллельная запись одного index.html давала бы пустое тело.
    let ui_dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("ui")
        .join(uuid::Uuid::now_v7().to_string());
    std::fs::create_dir_all(&ui_dir).expect("каталог страницы");
    std::fs::write(
        ui_dir.join("index.html"),
        "<!doctype html><title>Аврора</title>",
    )
    .expect("страница");
    let state = AppState {
        accounts,
        core: core.clone(),
        push: None,
        config: Arc::new(config),
        ui: Some(Arc::new(Ui::new(ui_dir))),
    };
    Some(TestApp {
        db,
        router: api::router(state),
        core,
        secret: setup.secret,
    })
}

async fn call(router: &Router, request: Request<Body>) -> (StatusCode, HeaderMap, Vec<u8>) {
    let response = router.clone().oneshot(request).await.expect("ответ");
    let status = response.status();
    let headers = response.headers().clone();
    let body = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("тело")
        .to_vec();
    (status, headers, body)
}

fn get(path: &str) -> Request<Body> {
    Request::builder()
        .method(Method::GET)
        .uri(path)
        .body(Body::empty())
        .expect("запрос")
}

fn get_with_cookie(path: &str, token: &str) -> Request<Body> {
    Request::builder()
        .method(Method::GET)
        .uri(path)
        .header(header::COOKIE, format!("{COOKIE}={token}"))
        .body(Body::empty())
        .expect("запрос")
}

fn delete_with_cookie(path: &str, token: &str) -> Request<Body> {
    Request::builder()
        .method(Method::DELETE)
        .uri(path)
        .header(header::COOKIE, format!("{COOKIE}={token}"))
        .header(header::ORIGIN, ORIGIN)
        .body(Body::empty())
        .expect("запрос")
}

/// Вход; возвращает статус, заголовки и тело ответа.
async fn login(app: &TestApp, password: &str) -> (StatusCode, HeaderMap, Vec<u8>) {
    let body = json!({ "password": password, "code": current_code(&app.secret) }).to_string();
    let request = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/session")
        .header(header::ORIGIN, ORIGIN)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .expect("запрос");
    call(&app.router, request).await
}

fn token_of(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::SET_COOKIE)?.to_str().ok()?;
    let (name, rest) = value.split_once('=')?;
    assert_eq!(name, COOKIE);
    Some(rest.split(';').next()?.to_owned())
}

async fn login_ok(app: &TestApp) -> String {
    let (status, headers, body) = login(app, PASSWORD).await;
    assert_eq!(
        status,
        StatusCode::NO_CONTENT,
        "вход не выполнен: {}",
        String::from_utf8_lossy(&body)
    );
    token_of(&headers).expect("cookie сессии")
}

fn error_code(body: &[u8]) -> String {
    let value: Value = serde_json::from_slice(body).expect("тело ошибки — JSON");
    value["error"]["code"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

#[tokio::test]
async fn login_session_and_logout_flow() {
    let Some(app) = test_app(FakeCore::answer(
        StatusCode::OK,
        "{\"data\":{\"aurora\":\"running\"}}",
    ))
    .await
    else {
        return;
    };
    let (status, _, body) = call(&app.router, get("/api/v1/status")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(error_code(&body), "AUTHENTICATION_REQUIRED");

    let (status, _, body) = login(&app, "неверный-пароль").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(error_code(&body), "INVALID_CREDENTIALS");

    let (status, headers, _) = login(&app, PASSWORD).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let cookie_header = headers
        .get(header::SET_COOKIE)
        .and_then(|value| value.to_str().ok())
        .expect("Set-Cookie");
    for attribute in ["Secure", "HttpOnly", "SameSite=Strict", "Path=/"] {
        assert!(
            cookie_header.contains(attribute),
            "{attribute}: {cookie_header}"
        );
    }
    let token = token_of(&headers).expect("значение cookie");

    let (status, headers, body) =
        call(&app.router, get_with_cookie("/api/v1/status", &token)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers.get(header::CONTENT_SECURITY_POLICY).is_some());
    assert!(
        String::from_utf8_lossy(&body).contains("\"running\""),
        "ответ ядра передан"
    );
    assert_eq!(app.core.requests(), vec!["GET /internal/v1/status 0 байт"]);

    let (status, _, body) = call(&app.router, get_with_cookie("/api/v1/session", &token)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8_lossy(&body).contains("\"authenticated\":true"));

    // Выход: та же cookie больше не действует.
    let (status, _, _) = call(&app.router, delete_with_cookie("/api/v1/session", &token)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _, _) = call(&app.router, get_with_cookie("/api/v1/status", &token)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    app.db.drop_database().await;
}

#[tokio::test]
async fn mutating_requests_need_origin_and_json() {
    let Some(app) = test_app(FakeCore::answer(StatusCode::CREATED, "{\"data\":{}}")).await else {
        return;
    };
    let token = login_ok(&app).await;
    let cookie = format!("{COOKIE}={token}");

    let post = |origin: Option<&str>, content_type: Option<&str>| {
        let mut builder = Request::builder()
            .method(Method::POST)
            .uri(CONVERSATIONS)
            .header(header::COOKIE, cookie.clone());
        if let Some(origin) = origin {
            builder = builder.header(header::ORIGIN, origin);
        }
        if let Some(content_type) = content_type {
            builder = builder.header(header::CONTENT_TYPE, content_type);
        }
        builder.body(Body::from("{}")).expect("запрос")
    };

    let (status, _, _) = call(
        &app.router,
        post(Some("https://evil.example"), Some("application/json")),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "чужой Origin");
    let (status, _, _) = call(&app.router, post(None, Some("application/json"))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "Origin не передан");
    let (status, _, _) = call(&app.router, post(Some(ORIGIN), Some("text/plain"))).await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "не JSON");
    let (status, _, _) = call(&app.router, post(Some(ORIGIN), Some("application/json"))).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(app.core.requests().len(), 1);
    assert!(app.core.requests()[0].starts_with("POST /internal/v1/conversations"));

    // DELETE без тела: достаточно верного Origin.
    let (status, _, _) = call(
        &app.router,
        delete_with_cookie(
            "/api/v1/conversations/019a0000-0000-7000-8000-000000000001",
            &token,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "ответ поддельного ядра");

    app.db.drop_database().await;
}

#[tokio::test]
async fn core_unavailable_and_invalid_ids() {
    let Some(app) = test_app(FakeCore::failing()).await else {
        return;
    };
    let token = login_ok(&app).await;
    let (status, headers, body) = call(&app.router, get_with_cookie(CONVERSATIONS, &token)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(error_code(&body), "SERVICE_UNAVAILABLE");
    assert!(String::from_utf8_lossy(&body).contains("\"core\""));
    assert!(headers.get(header::CACHE_CONTROL).is_some());

    // Недопустимый идентификатор до ядра не доходит.
    let before = app.core.requests().len();
    let (status, _, _) = call(
        &app.router,
        get_with_cookie("/api/v1/conversations/not-a-uuid/messages", &token),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(app.core.requests().len(), before);

    app.db.drop_database().await;
}

#[tokio::test]
async fn body_size_is_limited() {
    let Some(app) = test_app(FakeCore::answer(StatusCode::OK, "{\"data\":{}}")).await else {
        return;
    };
    let token = login_ok(&app).await;
    let big = json!({
        "text": "а".repeat(70 * 1024),
        "client_message_id": "019a0000-0000-7000-8000-000000000002",
    })
    .to_string();
    let request = Request::builder()
        .method(Method::POST)
        .uri(MESSAGES)
        .header(header::COOKIE, format!("{COOKIE}={token}"))
        .header(header::ORIGIN, ORIGIN)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(big))
        .expect("запрос");
    let (status, _, _) = call(&app.router, request).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);

    app.db.drop_database().await;
}

#[tokio::test]
async fn static_page_and_security_headers() {
    let Some(app) = test_app(FakeCore::answer(StatusCode::OK, "{}")).await else {
        return;
    };
    let (status, headers, body) = call(&app.router, get("/")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8_lossy(&body).contains("Аврора"));
    assert_eq!(
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("text/html; charset=utf-8")
    );
    let csp = headers
        .get(header::CONTENT_SECURITY_POLICY)
        .and_then(|value| value.to_str().ok())
        .expect("CSP");
    assert!(csp.contains("default-src 'self'"));
    assert!(csp.contains("worker-src 'self'"));
    assert_eq!(
        headers
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|value| value.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        headers
            .get(header::REFERRER_POLICY)
            .and_then(|value| value.to_str().ok()),
        Some("no-referrer")
    );

    for path in ["/../Cargo.toml", "/.env"] {
        let (status, _, _) = call(&app.router, get(path)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
    }
    let (status, _, body) = call(&app.router, get("/api/v1/nothing")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error_code(&body), "RESOURCE_NOT_FOUND");

    app.db.drop_database().await;
}

#[tokio::test]
async fn all_devices_logout_revokes_sessions() {
    let Some(app) = test_app(FakeCore::answer(StatusCode::OK, "{}")).await else {
        return;
    };
    let token = login_ok(&app).await;
    let (status, _, _) = call(&app.router, delete_with_cookie("/api/v1/sessions", &token)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _, _) = call(&app.router, get_with_cookie("/api/v1/session", &token)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    app.db.drop_database().await;
}

#[tokio::test]
async fn session_status_reports_expiry() {
    let Some(app) = test_app(FakeCore::answer(StatusCode::OK, "{}")).await else {
        return;
    };
    let token = login_ok(&app).await;
    let (status, _, body) = call(&app.router, get_with_cookie("/api/v1/session", &token)).await;
    assert_eq!(status, StatusCode::OK);
    let value: Value = serde_json::from_slice(&body).expect("JSON");
    assert_eq!(value["data"]["authenticated"], Value::Bool(true));
    let expires = value["data"]["expires_at"].as_str().expect("срок");
    assert_eq!(expires.len(), 24, "{expires}");
    assert!(expires.ends_with('Z') && expires.contains('T'), "{expires}");
    // Срок ещё не наступил: строки одного формата сравниваются по порядку.
    assert!(expires >= format_utc(now_ms()).as_str(), "{expires}");

    app.db.drop_database().await;
}

#[tokio::test]
async fn no_auth_mode_is_local_and_keeps_csrf_protection() {
    let config = Config::parse(
        include_str!("../../configs/web/development.toml"),
        Environment::Development,
    )
    .expect("конфигурация разработки");
    let Some(app) = test_app_with(FakeCore::answer(StatusCode::OK, "{\"data\":[]}"), config).await
    else {
        return;
    };

    // Сессия не нужна: запрос считается запросом владельца.
    let (status, _, _) = call(&app.router, get(CONVERSATIONS)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(app.core.requests().len(), 1);

    // Страница узнаёт режим.
    let (status, _, body) = call(&app.router, get("/api/v1/session")).await;
    assert_eq!(status, StatusCode::OK);
    let value: Value = serde_json::from_slice(&body).expect("JSON");
    assert_eq!(value["data"]["mode"], "none");

    // Вход отключён.
    let login = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/session")
        .header(header::ORIGIN, "http://127.0.0.1:8080")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("{}"))
        .expect("запрос");
    let (status, _, body) = call(&app.router, login).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error_code(&body), "RESOURCE_CONFLICT");

    // Защита изменяющих запросов остаётся: без Origin — отказ.
    let post = Request::builder()
        .method(Method::POST)
        .uri(CONVERSATIONS)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("{}"))
        .expect("запрос");
    let (status, _, _) = call(&app.router, post).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Адрес localhost при разработке разрешён: страницу открывают и так, и по 127.0.0.1.
    let localhost = Request::builder()
        .method(Method::POST)
        .uri(CONVERSATIONS)
        .header(header::ORIGIN, "http://localhost:8080")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("{}"))
        .expect("запрос");
    let (status, _, _) = call(&app.router, localhost).await;
    assert_eq!(status, StatusCode::OK, "ответ поддельного ядра");

    app.db.drop_database().await;
}
