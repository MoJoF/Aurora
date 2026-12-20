//! Клиент внутреннего API ядра (`COMMUNICATION_V1.md` §3).
//!
//! Адаптер не обращается к данным Авроры иначе как через этот API: он ходит к ядру во внутренней сети Docker
//! с токеном канала. Ответ (статус и тело) передаётся странице без изменений; недоступность ядра — это `503`
//! «Аврора недоступна», а не подделанный ответ.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use aurora_secret::Secret;
use axum::http::{Method, StatusCode};

/// Ответ ядра: статус и тело как есть.
#[derive(Debug, Clone)]
pub struct CoreResponse {
    pub status: StatusCode,
    pub body: Vec<u8>,
}

/// Ядро недоступно или ответ не получен.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct CoreError(pub String);

impl From<String> for CoreError {
    fn from(message: String) -> Self {
        Self(message)
    }
}

/// Будущее значение без сторонних крейтов (как в ядре).
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Внутренний API ядра. В проверках заменяется поддельной реализацией.
pub trait CoreApi: Send + Sync + 'static {
    /// Запрос к ядру; `path` начинается с `/`, `body` — готовый JSON.
    fn request<'a>(
        &'a self,
        method: Method,
        path: String,
        body: Option<Vec<u8>>,
    ) -> BoxFuture<'a, Result<CoreResponse, CoreError>>;
}

/// HTTP-клиент ядра.
pub struct CoreClient {
    http: reqwest::Client,
    base: String,
    token: Secret,
}

impl CoreClient {
    /// Клиент к ядру по адресу из конфигурации.
    ///
    /// # Errors
    /// [`CoreError`] — HTTP-клиент не создан (TLS, параметры).
    pub fn new(base: String, token: Secret, timeout: Duration) -> Result<Self, CoreError> {
        let http = reqwest::Client::builder()
            .timeout(timeout)
            .build()
            .map_err(|e| CoreError(format!("HTTP-клиент: {e}")))?;
        Ok(Self { http, base, token })
    }
}

impl CoreApi for CoreClient {
    fn request<'a>(
        &'a self,
        method: Method,
        path: String,
        body: Option<Vec<u8>>,
    ) -> BoxFuture<'a, Result<CoreResponse, CoreError>> {
        Box::pin(async move {
            let method = reqwest::Method::from_bytes(method.as_str().as_bytes())
                .map_err(|e| CoreError(format!("метод: {e}")))?;
            let mut request = self
                .http
                .request(method, format!("{}{}", self.base, path))
                .bearer_auth(self.token.expose());
            if let Some(body) = body {
                request = request
                    .header(reqwest::header::CONTENT_TYPE, "application/json")
                    .body(body);
            }
            let response = request
                .send()
                .await
                .map_err(|e| CoreError(format!("запрос не выполнен: {e}")))?;
            let status = response.status();
            let status = StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            let body = response
                .bytes()
                .await
                .map_err(|e| CoreError(format!("ответ не прочитан: {e}")))?;
            Ok(CoreResponse {
                status,
                body: body.to_vec(),
            })
        })
    }
}
