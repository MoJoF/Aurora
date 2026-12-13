//! Публичный API адаптера (`COMMUNICATION_V1.md` §7–8).
//!
//! Страница открыта в интернет, поэтому здесь проверяется всё, что можно проверить до ядра: сессия владельца,
//! `Origin` и `Content-Type` изменяющих запросов, размер тела, безопасные заголовки. Диалоги и состояние адаптер
//! не хранит и не толкует: он передаёт запрос во внутренний API ядра и возвращает его ответ как есть.

use std::sync::Arc;

use aurora_storage::StorageError;
use axum::body::Bytes;
use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, FromRequestParts, Path, RawQuery, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use base64::Engine as _;
use serde::Deserialize;
use serde_json::{Value, json};
use tracing::{error, warn};
use uuid::Uuid;

use crate::auth::{Accounts, LoginError, SessionInfo};
use crate::cookie;
use crate::core_client::{CoreApi, CoreResponse};
use crate::push_worker::PushService;
use crate::settings::{AuthMode, Config};
use crate::static_ui::Ui;
use crate::time::{format_utc, now_ms};

/// Состояние публичного API.
#[derive(Clone)]
pub struct AppState {
    pub accounts: Arc<Accounts>,
    pub core: Arc<dyn CoreApi>,
    pub push: Option<Arc<PushService>>,
    pub config: Arc<Config>,
    pub ui: Option<Arc<Ui>>,
}

/// Действующая сессия владельца (извлекается из cookie).
pub struct Session {
    /// `None` — вход отключён (локальная разработка, ADR-0027): запрос считается запросом владельца.
    pub info: Option<SessionInfo>,
}

/// Ответ в формате `API_SPECIFICATION.md` §7.
fn ok(status: StatusCode, data: Value) -> Response {
    let mut response = (status, Json(json!({ "data": data, "meta": meta() }))).into_response();
    no_store(&mut response);
    response
}

/// Ошибка в формате `API_SPECIFICATION.md` §8.
fn fail(status: StatusCode, code: &str, message: &str, details: Value) -> Response {
    let mut response = (
        status,
        Json(json!({
            "error": { "code": code, "message": message, "details": details },
            "meta": meta(),
        })),
    )
        .into_response();
    no_store(&mut response);
    response
}

fn no_store(response: &mut Response) {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
}

fn meta() -> Value {
    json!({ "request_id": Uuid::now_v7().to_string(), "timestamp": format_utc(now_ms()) })
}

fn unauthorized() -> Response {
    fail(
        StatusCode::UNAUTHORIZED,
        "AUTHENTICATION_REQUIRED",
        "нужна действующая сессия: войдите заново",
        Value::Null,
    )
}

fn unavailable() -> Response {
    fail(
        StatusCode::SERVICE_UNAVAILABLE,
        "SERVICE_UNAVAILABLE",
        "Аврора недоступна",
        json!({ "reason": "core" }),
    )
}

fn storage_error(error: &StorageError) -> Response {
    match error {
        StorageError::Validation(reason) => fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "VALIDATION_ERROR",
            reason,
            Value::Null,
        ),
        other => {
            error!(%other, "уведомления: ошибка хранения");
            unavailable()
        }
    }
}

impl FromRequestParts<AppState> for Session {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        if state.config.server.auth == AuthMode::None {
            return Ok(Self { info: None });
        }
        let token = parts
            .headers
            .get(header::COOKIE)
            .and_then(|value| value.to_str().ok())
            .and_then(cookie::token_from_cookie)
            .ok_or_else(unauthorized)?;
        match state.accounts.session(&token, now_ms()).await {
            Ok(Some(info)) => Ok(Self { info: Some(info) }),
            Ok(None) => Err(unauthorized()),
            Err(error) => {
                error!(%error, "проверка сессии: ошибка хранения");
                Err(unavailable())
            }
        }
    }
}

// ------------------------------------------------------------------------------------------------------------
// Вход и сессии
// ------------------------------------------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LoginBody {
    password: String,
    code: String,
}

/// `POST /api/v1/session` — вход по паролю и коду TOTP.
async fn login(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<LoginBody>, JsonRejection>,
) -> Response {
    if state.config.server.auth == AuthMode::None {
        return fail(
            StatusCode::CONFLICT,
            "RESOURCE_CONFLICT",
            "вход отключён: адаптер запущен в режиме без пароля (локальная разработка)",
            Value::Null,
        );
    }
    let Ok(Json(body)) = body else {
        return fail(
            StatusCode::BAD_REQUEST,
            "VALIDATION_ERROR",
            "ожидается JSON: {\"password\": …, \"code\": …}",
            Value::Null,
        );
    };
    let address = client_address(&headers);
    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok());
    match state
        .accounts
        .login(
            &body.password,
            &body.code,
            now_ms(),
            address.as_deref(),
            user_agent,
        )
        .await
    {
        Ok(login) => {
            let max_age = state.accounts.policy().max.as_secs();
            let mut response = StatusCode::NO_CONTENT.into_response();
            if let Ok(value) = HeaderValue::from_str(&cookie::set_cookie(&login.token, max_age)) {
                response.headers_mut().insert(header::SET_COOKIE, value);
            }
            no_store(&mut response);
            response
        }
        Err(LoginError::InvalidCredentials) => fail(
            StatusCode::UNAUTHORIZED,
            "INVALID_CREDENTIALS",
            "неверный пароль или код",
            Value::Null,
        ),
        Err(LoginError::Locked { seconds }) => {
            let mut response = fail(
                StatusCode::TOO_MANY_REQUESTS,
                "RATE_LIMITED",
                "вход временно заблокирован: слишком много неудачных попыток",
                json!({ "retry_after_secs": seconds }),
            );
            if let Ok(value) = HeaderValue::from_str(&seconds.to_string()) {
                response.headers_mut().insert(header::RETRY_AFTER, value);
            }
            response
        }
        Err(LoginError::NotConfigured) => fail(
            StatusCode::CONFLICT,
            "RESOURCE_CONFLICT",
            "вход не настроен: владелец задаёт пароль командой aurora-web owner init",
            Value::Null,
        ),
        Err(LoginError::Storage(error)) => {
            error!(%error, "вход: ошибка хранения");
            unavailable()
        }
        Err(LoginError::Damaged(reason)) => {
            error!(%reason, "вход: учётные данные повреждены");
            unavailable()
        }
    }
}

/// `GET /api/v1/session` — действующая сессия.
async fn session_status(State(state): State<AppState>, session: Session) -> Response {
    if state.config.server.auth == AuthMode::None {
        return ok(
            StatusCode::OK,
            json!({ "authenticated": true, "mode": "none" }),
        );
    }
    match session.info {
        Some(info) => ok(
            StatusCode::OK,
            json!({
                "authenticated": true,
                "mode": "password",
                "created_at": format_utc(info.created_at_ms),
                "last_seen_at": format_utc(info.last_seen_at_ms),
                "expires_at": format_utc(info.expires_at_ms),
            }),
        ),
        None => unauthorized(),
    }
}

/// `DELETE /api/v1/session` — выход; сессия завершается сразу, cookie удаляется даже без действующей сессии.
async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if state.config.server.auth == AuthMode::None {
        let mut response = StatusCode::NO_CONTENT.into_response();
        no_store(&mut response);
        return response;
    }
    let token = headers
        .get(header::COOKIE)
        .and_then(|value| value.to_str().ok())
        .and_then(cookie::token_from_cookie);
    if let Some(token) = token {
        let user_agent = headers
            .get(header::USER_AGENT)
            .and_then(|value| value.to_str().ok());
        if let Err(error) = state
            .accounts
            .logout(&token, client_address(&headers).as_deref(), user_agent)
            .await
        {
            error!(%error, "выход: ошибка хранения");
        }
    }
    let mut response = StatusCode::NO_CONTENT.into_response();
    if let Ok(value) = HeaderValue::from_str(&cookie::clear_cookie()) {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
    no_store(&mut response);
    response
}

/// `DELETE /api/v1/sessions` — «выйти на всех устройствах».
async fn revoke_all(
    State(state): State<AppState>,
    headers: HeaderMap,
    _session: Session,
) -> Response {
    if state.config.server.auth == AuthMode::None {
        let mut response = StatusCode::NO_CONTENT.into_response();
        no_store(&mut response);
        return response;
    }
    match state
        .accounts
        .revoke_all(client_address(&headers).as_deref())
        .await
    {
        Ok(_) => {
            let mut response = StatusCode::NO_CONTENT.into_response();
            if let Ok(value) = HeaderValue::from_str(&cookie::clear_cookie()) {
                response.headers_mut().insert(header::SET_COOKIE, value);
            }
            no_store(&mut response);
            response
        }
        Err(error) => {
            error!(%error, "завершение всех сессий: ошибка хранения");
            unavailable()
        }
    }
}

/// Адрес клиента для аудита входа. Прокси (`caddy`) передаёт его в `X-Forwarded-For`; порт адаптера наружу не
/// публикуется, поэтому другого источника у адаптера нет.
fn client_address(headers: &HeaderMap) -> Option<String> {
    headers
        .get("x-forwarded-for")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(',').next())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

// ------------------------------------------------------------------------------------------------------------
// Диалоги и состояние: передача во внутренний API ядра
// ------------------------------------------------------------------------------------------------------------

/// `GET /api/v1/conversations`.
async fn list_conversations(
    State(state): State<AppState>,
    _session: Session,
    query: RawQuery,
) -> Response {
    forward(
        &state,
        Method::GET,
        path_with_query("/internal/v1/conversations", &query),
        None,
    )
    .await
}

/// `POST /api/v1/conversations`.
async fn create_conversation(
    State(state): State<AppState>,
    _session: Session,
    body: Bytes,
) -> Response {
    forward(
        &state,
        Method::POST,
        "/internal/v1/conversations".into(),
        Some(body.to_vec()),
    )
    .await
}

/// `PATCH /api/v1/conversations/{id}`.
async fn rename_conversation(
    State(state): State<AppState>,
    _session: Session,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let Some(id) = parse_id(&id) else {
        return not_found();
    };
    forward(
        &state,
        Method::PATCH,
        format!("/internal/v1/conversations/{id}"),
        Some(body.to_vec()),
    )
    .await
}

/// `DELETE /api/v1/conversations/{id}`.
async fn delete_conversation(
    State(state): State<AppState>,
    _session: Session,
    Path(id): Path<String>,
) -> Response {
    let Some(id) = parse_id(&id) else {
        return not_found();
    };
    forward(
        &state,
        Method::DELETE,
        format!("/internal/v1/conversations/{id}"),
        None,
    )
    .await
}

/// `GET /api/v1/conversations/{id}/messages`.
async fn list_messages(
    State(state): State<AppState>,
    _session: Session,
    Path(id): Path<String>,
    query: RawQuery,
) -> Response {
    let Some(id) = parse_id(&id) else {
        return not_found();
    };
    let path = path_with_query(&format!("/internal/v1/conversations/{id}/messages"), &query);
    forward(&state, Method::GET, path, None).await
}

/// `POST /api/v1/conversations/{id}/messages` — сообщение владельца и ответ Авроры.
async fn send_message(
    State(state): State<AppState>,
    _session: Session,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let Some(id) = parse_id(&id) else {
        return not_found();
    };
    forward(
        &state,
        Method::POST,
        format!("/internal/v1/conversations/{id}/messages"),
        Some(body.to_vec()),
    )
    .await
}

/// `GET /api/v1/status`.
async fn status(State(state): State<AppState>, _session: Session) -> Response {
    forward(&state, Method::GET, "/internal/v1/status".into(), None).await
}

fn parse_id(text: &str) -> Option<Uuid> {
    text.parse().ok()
}

// ------------------------------------------------------------------------------------------------------------
// Уведомления Web Push
// ------------------------------------------------------------------------------------------------------------

/// Ключи подписки браузера (base64url).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PushKeys {
    p256dh: String,
    auth: String,
}

/// Новая подписка устройства.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SubscriptionBody {
    endpoint: String,
    keys: PushKeys,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EndpointBody {
    endpoint: String,
}

fn decode_url_base64(text: &str) -> Option<Vec<u8>> {
    let trimmed = text.trim_end_matches('=');
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(trimmed.as_bytes())
        .ok()
}

/// `GET /api/v1/push` — включены ли уведомления и открытый ключ VAPID.
async fn push_state(State(state): State<AppState>, _session: Session) -> Response {
    match &state.push {
        Some(push) => ok(
            StatusCode::OK,
            json!({ "enabled": true, "public_key": push.public_key() }),
        ),
        None => ok(
            StatusCode::OK,
            json!({ "enabled": false, "public_key": null }),
        ),
    }
}

/// `POST /api/v1/push/subscriptions` — подписка этого устройства.
async fn subscribe_push(
    State(state): State<AppState>,
    _session: Session,
    headers: HeaderMap,
    body: Result<Json<SubscriptionBody>, JsonRejection>,
) -> Response {
    let Some(push) = &state.push else {
        return fail(
            StatusCode::CONFLICT,
            "RESOURCE_CONFLICT",
            "уведомления выключены в конфигурации адаптера",
            Value::Null,
        );
    };
    let Ok(Json(body)) = body else {
        return fail(
            StatusCode::BAD_REQUEST,
            "VALIDATION_ERROR",
            "ожидается JSON: {\"endpoint\": …, \"keys\": {\"p256dh\": …, \"auth\": …}}",
            Value::Null,
        );
    };
    let (Some(p256dh), Some(auth)) = (
        decode_url_base64(&body.keys.p256dh),
        decode_url_base64(&body.keys.auth),
    ) else {
        return fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "VALIDATION_ERROR",
            "ключи подписки: ожидается base64url",
            Value::Null,
        );
    };
    if p256dh.len() != crate::push::P256DH_LEN || auth.len() != crate::push::AUTH_LEN {
        return fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "VALIDATION_ERROR",
            "ключи подписки неверной длины (65 и 16 байт)",
            Value::Null,
        );
    }
    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok());
    match push
        .add_subscription(&body.endpoint, p256dh, auth, user_agent)
        .await
    {
        Ok(()) => {
            let mut response = StatusCode::NO_CONTENT.into_response();
            no_store(&mut response);
            response
        }
        Err(error) => storage_error(&error),
    }
}

/// `DELETE /api/v1/push/subscriptions` — отключить это устройство.
async fn unsubscribe_push(
    State(state): State<AppState>,
    _session: Session,
    body: Result<Json<EndpointBody>, JsonRejection>,
) -> Response {
    let Some(push) = &state.push else {
        return StatusCode::NO_CONTENT.into_response();
    };
    let Ok(Json(body)) = body else {
        return fail(
            StatusCode::BAD_REQUEST,
            "VALIDATION_ERROR",
            "ожидается JSON: {\"endpoint\": …}",
            Value::Null,
        );
    };
    match push.remove_subscription(&body.endpoint).await {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => storage_error(&error),
    }
}

/// `DELETE /api/v1/push/subscriptions/all` — отключить все устройства.
async fn unsubscribe_all(State(state): State<AppState>, _session: Session) -> Response {
    let Some(push) = &state.push else {
        return StatusCode::NO_CONTENT.into_response();
    };
    match push.remove_all().await {
        Ok(_) => {
            let mut response = StatusCode::NO_CONTENT.into_response();
            no_store(&mut response);
            response
        }
        Err(error) => storage_error(&error),
    }
}

fn path_with_query(path: &str, query: &RawQuery) -> String {
    match query.0.as_deref().filter(|value| !value.is_empty()) {
        Some(query) => format!("{path}?{query}"),
        None => path.to_owned(),
    }
}

fn not_found() -> Response {
    fail(
        StatusCode::NOT_FOUND,
        "RESOURCE_NOT_FOUND",
        "ресурс не найден",
        Value::Null,
    )
}

/// Запасной обработчик маршрута (axum принимает только обработчики-`async`).
async fn fallback() -> Response {
    not_found()
}

/// Передаёт запрос ядру и возвращает его ответ.
async fn forward(
    state: &AppState,
    method: Method,
    path: String,
    body: Option<Vec<u8>>,
) -> Response {
    match state.core.request(method, path, body).await {
        Ok(response) => {
            if matches!(
                response.status,
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
            ) {
                error!("ядро отклонило токен канала: проверьте AURORA_CHANNEL_WEB_TOKEN");
                return unavailable();
            }
            core_response(response)
        }
        Err(error) => {
            warn!(error = %error.0, "ядро недоступно: запрос страницы не выполнен");
            unavailable()
        }
    }
}

fn core_response(response: CoreResponse) -> Response {
    let mut out = Response::new(axum::body::Body::from(response.body));
    *out.status_mut() = response.status;
    out.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    no_store(&mut out);
    out
}

// ------------------------------------------------------------------------------------------------------------
// Страница
// ------------------------------------------------------------------------------------------------------------

/// `GET /` — страница чата.
async fn static_root(State(state): State<AppState>) -> Response {
    serve_ui(&state, "/")
}

/// `GET /{path}` — файлы страницы.
async fn static_path(State(state): State<AppState>, Path(path): Path<String>) -> Response {
    serve_ui(&state, &format!("/{path}"))
}

fn serve_ui(state: &AppState, path: &str) -> Response {
    let Some(ui) = &state.ui else {
        return fail(
            StatusCode::NOT_FOUND,
            "RESOURCE_NOT_FOUND",
            "страница не развёрнута",
            Value::Null,
        );
    };
    match ui.read(path) {
        Some(file) => {
            let mut response = Response::new(axum::body::Body::from(file.bytes));
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static(file.content_type),
            );
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            response
        }
        None => fail(
            StatusCode::NOT_FOUND,
            "RESOURCE_NOT_FOUND",
            "файл не найден",
            Value::Null,
        ),
    }
}

// ------------------------------------------------------------------------------------------------------------
// Защита запросов
// ------------------------------------------------------------------------------------------------------------

/// Изменяющие запросы: проверка `Origin` и `Content-Type: application/json` (`COMMUNICATION_V1.md` §7).
async fn protect(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let method = request.method().clone();
    if matches!(
        method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    ) {
        let origin = request
            .headers()
            .get(header::ORIGIN)
            .and_then(|value| value.to_str().ok());
        let expected = origin == Some(state.config.server.public_origin.as_str());
        let additional = origin.is_some_and(|value| {
            state
                .config
                .server
                .allowed_origins
                .iter()
                .any(|allowed| allowed == value)
        });
        if !expected && !additional {
            warn!(%method, origin = ?origin, "запрос с чужого Origin отклонён");
            return fail(
                StatusCode::FORBIDDEN,
                "PERMISSION_DENIED",
                "страница открыта по адресу, отличному от настроенного (public_origin)",
                Value::Null,
            );
        }
        if method != Method::DELETE {
            let json = request
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.split(';').next())
                .is_some_and(|value| value.trim().eq_ignore_ascii_case("application/json"));
            if !json {
                return fail(
                    StatusCode::UNSUPPORTED_MEDIA_TYPE,
                    "VALIDATION_ERROR",
                    "ожидается Content-Type: application/json",
                    Value::Null,
                );
            }
        }
    }
    next.run(request).await
}

/// Заголовки безопасности для всех ответов (`COMMUNICATION_V1.md` §7, §8.1).
async fn security_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; script-src 'self'; style-src 'self'; object-src 'none'; \
             frame-ancestors 'none'; base-uri 'none'; worker-src 'self'; manifest-src 'self'",
        ),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response
}

/// Маршруты адаптера.
pub fn router(state: AppState) -> Router {
    let body_limit = usize::try_from(state.config.server.body_limit_bytes).unwrap_or(64 * 1024);
    let api = Router::new()
        .route(
            "/api/v1/session",
            get(session_status).post(login).delete(logout),
        )
        .route("/api/v1/sessions", delete(revoke_all))
        .route("/api/v1/status", get(status))
        .route("/api/v1/push", get(push_state))
        .route(
            "/api/v1/push/subscriptions",
            post(subscribe_push).delete(unsubscribe_push),
        )
        .route("/api/v1/push/subscriptions/all", delete(unsubscribe_all))
        .route(
            "/api/v1/conversations",
            get(list_conversations).post(create_conversation),
        )
        .route(
            "/api/v1/conversations/{id}",
            patch(rename_conversation).delete(delete_conversation),
        )
        .route(
            "/api/v1/conversations/{id}/messages",
            get(list_messages).post(send_message),
        )
        .layer(DefaultBodyLimit::max(body_limit))
        .layer(middleware::from_fn_with_state(state.clone(), protect));
    Router::new()
        .merge(api)
        .route("/", get(static_root))
        .route("/{*path}", get(static_path))
        .fallback(fallback)
        .layer(middleware::from_fn(security_headers))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_paths_with_query() {
        assert_eq!(
            path_with_query(
                "/internal/v1/conversations",
                &RawQuery(Some("limit=5".into()))
            ),
            "/internal/v1/conversations?limit=5"
        );
        assert_eq!(
            path_with_query("/internal/v1/conversations", &RawQuery(None)),
            "/internal/v1/conversations"
        );
        assert_eq!(
            path_with_query("/internal/v1/conversations", &RawQuery(Some(String::new()))),
            "/internal/v1/conversations"
        );
    }

    #[test]
    fn identifies_resources_by_uuid_only() {
        assert!(parse_id("019a0000-0000-7000-8000-000000000001").is_some());
        for bad in ["", "../x", "1", "019a0000-0000-7000-8000-00000000000g"] {
            assert!(parse_id(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn client_address_comes_from_the_proxy() {
        let mut headers = HeaderMap::new();
        assert_eq!(client_address(&headers), None);
        headers.insert(
            "x-forwarded-for",
            HeaderValue::from_static("203.0.113.7, 10.0.0.2"),
        );
        assert_eq!(client_address(&headers).as_deref(), Some("203.0.113.7"));
    }
}
