//! Адаптер OpenAI-совместимого API чата (`POST {base_url}/chat/completions`), `AI_GATEWAY_V1.md` §2, ADR-0023.
//!
//! Первый поставщик — DeepSeek (`https://api.deepseek.com`). Тем же адаптером подключаются другие совместимые
//! поставщики и локальные серверы моделей (llama.cpp, Ollama, vLLM): адрес, имя модели и секрет задаёт реестр.

use std::time::Duration;

use aurora_secret::Secret;
use reqwest::StatusCode;
use reqwest::header::{AUTHORIZATION, HeaderValue, RETRY_AFTER};
use serde::{Deserialize, Serialize};

use crate::provider::{
    CompletionFuture, ErrorClass, FinishReason, ModelProvider, ModelRequest, ModelResponse,
    ProviderError, Usage,
};

/// Наибольший размер ответа поставщика.
const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
/// Наибольшая задержка, которую можно запросить заголовком `Retry-After`.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(60);
/// Срок установления соединения.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Настройки адаптера (из реестра моделей).
#[derive(Debug, Clone)]
pub struct OpenAiCompatConfig {
    /// Адрес API без завершающего `/chat/completions`, например `https://api.deepseek.com`.
    pub base_url: String,
    /// Имя модели у поставщика.
    pub model: String,
    /// Ключ API. Обязателен для внешних поставщиков.
    pub api_key: Option<Secret>,
    /// Локальный сервер модели: допускается `http://` и работа без ключа.
    pub local: bool,
    /// Режим рассуждения поставщика (`thinking` у DeepSeek). `None` — параметр не передаётся.
    pub thinking: Option<bool>,
    /// Срок одной попытки целиком.
    pub timeout: Duration,
}

/// Ошибка настройки адаптера.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AdapterError {
    #[error(
        "адрес модели должен начинаться с https:// (http:// — только у локальной модели, local = true)"
    )]
    InsecureUrl,
    #[error("адрес модели неверен: {0}")]
    InvalidUrl(String),
    #[error("у внешней модели должен быть ключ API")]
    MissingKey,
    #[error("ключ API содержит недопустимые символы")]
    InvalidKey,
    #[error("имя модели пусто")]
    EmptyModel,
    #[error("не удалось создать HTTP-клиент: {0}")]
    Client(String),
}

/// Модель за OpenAI-совместимым API.
pub struct OpenAiCompatible {
    client: reqwest::Client,
    endpoint: String,
    model: String,
    api_key: Option<Secret>,
    thinking: Option<bool>,
}

impl std::fmt::Debug for OpenAiCompatible {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenAiCompatible")
            .field("endpoint", &self.endpoint)
            .field("model", &self.model)
            .field("api_key", &self.api_key.as_ref().map(|_| "<скрыто>"))
            .finish_non_exhaustive()
    }
}

impl OpenAiCompatible {
    /// Проверяет настройки и создаёт клиент. К поставщику не обращается.
    ///
    /// # Errors
    /// [`AdapterError`] — неверный адрес, `http://` у внешней модели, нет ключа, пустое имя модели.
    pub fn new(config: OpenAiCompatConfig) -> Result<Self, AdapterError> {
        let base = config.base_url.trim().trim_end_matches('/');
        let rest = if let Some(rest) = base.strip_prefix("https://") {
            rest
        } else if let Some(rest) = base.strip_prefix("http://") {
            if !config.local {
                return Err(AdapterError::InsecureUrl);
            }
            rest
        } else {
            return Err(AdapterError::InvalidUrl(
                "ожидается https://… или http://…".into(),
            ));
        };
        if rest.is_empty() || rest.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(AdapterError::InvalidUrl("пустой адрес или пробелы".into()));
        }
        if config.model.trim().is_empty() {
            return Err(AdapterError::EmptyModel);
        }
        match &config.api_key {
            None if !config.local => return Err(AdapterError::MissingKey),
            Some(key) if bearer(key).is_err() => return Err(AdapterError::InvalidKey),
            _ => {}
        }
        let client = reqwest::Client::builder()
            .timeout(config.timeout)
            .connect_timeout(CONNECT_TIMEOUT.min(config.timeout))
            .user_agent("aurora")
            .build()
            .map_err(|e| AdapterError::Client(e.to_string()))?;
        Ok(Self {
            client,
            endpoint: format!("{base}/chat/completions"),
            model: config.model.trim().to_owned(),
            api_key: config.api_key,
            thinking: config.thinking,
        })
    }

    async fn call(&self, request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
        let body = RequestBody {
            model: &self.model,
            messages: request
                .messages
                .iter()
                .map(|m| WireMessage {
                    role: m.role.as_str(),
                    content: &m.content,
                })
                .collect(),
            max_tokens: request.max_output_tokens,
            temperature: request.temperature,
            stream: false,
            thinking: self.thinking.map(|enabled| Thinking {
                kind: if enabled { "enabled" } else { "disabled" },
            }),
        };
        let mut builder = self.client.post(&self.endpoint).json(&body);
        if let Some(key) = &self.api_key {
            let header = bearer(key).map_err(|()| {
                ProviderError::new(ErrorClass::Authentication, "ключ API недопустим")
            })?;
            builder = builder.header(AUTHORIZATION, header);
        }
        let mut response = builder.send().await.map_err(transport_error)?;
        let status = response.status();
        let retry_after = retry_after(response.headers().get(RETRY_AFTER));
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(transport_error)? {
            if bytes.len() + chunk.len() > MAX_RESPONSE_BYTES {
                return Err(ProviderError::new(
                    ErrorClass::Protocol,
                    format!("ответ поставщика больше {MAX_RESPONSE_BYTES} байт"),
                ));
            }
            bytes.extend_from_slice(&chunk);
        }
        if !status.is_success() {
            let (class, message) = classify_status(status);
            return Err(ProviderError {
                class,
                message: message.into(),
                status: Some(status.as_u16()),
                retry_after,
            });
        }
        parse_completion(&bytes)
    }
}

impl ModelProvider for OpenAiCompatible {
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> CompletionFuture<'a> {
        Box::pin(self.call(request))
    }
}

fn bearer(key: &Secret) -> Result<HeaderValue, ()> {
    let mut value =
        HeaderValue::from_str(&format!("Bearer {}", key.expose().trim())).map_err(|_| ())?;
    // Не выводится в отладочном представлении заголовков.
    value.set_sensitive(true);
    Ok(value)
}

/// Класс ошибки по коду HTTP (коды DeepSeek: 400, 401, 402, 422, 429, 500, 503).
fn classify_status(status: StatusCode) -> (ErrorClass, &'static str) {
    match status.as_u16() {
        401 | 403 => (ErrorClass::Authentication, "ключ API не принят поставщиком"),
        402 => (
            ErrorClass::Balance,
            "недостаточно средств у поставщика — пополните баланс",
        ),
        408 | 409 | 425 | 429 => (
            ErrorClass::Transient,
            "поставщик просит повторить позже (ограничение частоты или занятость)",
        ),
        404 => (
            ErrorClass::Protocol,
            "адрес API не найден — проверьте base_url модели",
        ),
        400..=499 => (
            ErrorClass::InvalidRequest,
            "поставщик отклонил запрос (формат, параметры или размер)",
        ),
        500..=599 => (ErrorClass::Transient, "сбой или перегрузка у поставщика"),
        _ => (ErrorClass::Protocol, "неожиданный код ответа поставщика"),
    }
}

/// Ошибка передачи. Текст ошибки клиента не используется: только вид сбоя.
fn transport_error(error: reqwest::Error) -> ProviderError {
    let message = if error.is_timeout() {
        "превышено время ожидания ответа"
    } else if error.is_connect() {
        "нет соединения с поставщиком"
    } else if error.is_builder() {
        return ProviderError::new(ErrorClass::InvalidRequest, "запрос не удалось сформировать");
    } else {
        "ошибка передачи данных"
    };
    ProviderError::new(ErrorClass::Transient, message)
}

/// `Retry-After` в секундах (форма с датой не поддерживается — используется своя задержка).
fn retry_after(value: Option<&HeaderValue>) -> Option<Duration> {
    let seconds: u64 = value?.to_str().ok()?.trim().parse().ok()?;
    Some(Duration::from_secs(seconds).min(MAX_RETRY_AFTER))
}

/// Разбирает ответ. Пустые строки, которыми поставщик удерживает соединение, допустимы (пробельные символы
/// перед JSON).
fn parse_completion(bytes: &[u8]) -> Result<ModelResponse, ProviderError> {
    let completion: Completion = serde_json::from_slice(bytes)
        .map_err(|_| ProviderError::new(ErrorClass::Protocol, "ответ поставщика не разобран"))?;
    let choice = completion.choices.into_iter().next().ok_or_else(|| {
        ProviderError::new(ErrorClass::Protocol, "в ответе поставщика нет вариантов")
    })?;
    let finish = match choice.finish_reason.as_deref() {
        Some("stop") => FinishReason::Stop,
        Some("length") => FinishReason::Length,
        Some("content_filter") => FinishReason::ContentFilter,
        _ => FinishReason::Other,
    };
    let text = choice.message.and_then(|m| m.content).unwrap_or_default();
    if text.trim().is_empty() && finish != FinishReason::ContentFilter {
        return Err(ProviderError::new(
            ErrorClass::Protocol,
            "поставщик вернул пустой ответ",
        ));
    }
    let usage = completion
        .usage
        .map(RawUsage::normalize)
        .unwrap_or_default();
    Ok(ModelResponse {
        text,
        finish,
        provider_model: completion.model.unwrap_or_default(),
        usage,
    })
}

#[derive(Serialize)]
struct RequestBody<'a> {
    model: &'a str,
    messages: Vec<WireMessage<'a>>,
    max_tokens: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<Thinking>,
}

#[derive(Serialize)]
struct WireMessage<'a> {
    role: &'static str,
    content: &'a str,
}

#[derive(Serialize)]
struct Thinking {
    #[serde(rename = "type")]
    kind: &'static str,
}

#[derive(Deserialize)]
struct Completion {
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    choices: Vec<Choice>,
    #[serde(default)]
    usage: Option<RawUsage>,
}

#[derive(Deserialize)]
struct Choice {
    #[serde(default)]
    message: Option<ChoiceMessage>,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct ChoiceMessage {
    #[serde(default)]
    content: Option<String>,
}

#[derive(Deserialize)]
struct RawUsage {
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    completion_tokens: u64,
    /// DeepSeek.
    #[serde(default)]
    prompt_cache_hit_tokens: Option<u64>,
    /// OpenAI и DeepSeek.
    #[serde(default)]
    prompt_tokens_details: Option<PromptDetails>,
    #[serde(default)]
    completion_tokens_details: Option<CompletionDetails>,
}

#[derive(Deserialize)]
struct PromptDetails {
    #[serde(default)]
    cached_tokens: Option<u64>,
}

#[derive(Deserialize)]
struct CompletionDetails {
    #[serde(default)]
    reasoning_tokens: Option<u64>,
}

impl RawUsage {
    fn normalize(self) -> Usage {
        let cached = self
            .prompt_cache_hit_tokens
            .or(self.prompt_tokens_details.and_then(|d| d.cached_tokens))
            .unwrap_or(0)
            .min(self.prompt_tokens);
        Usage {
            input_cached: cached,
            input_uncached: self.prompt_tokens - cached,
            output: self.completion_tokens,
            reasoning: self
                .completion_tokens_details
                .and_then(|d| d.reasoning_tokens)
                .unwrap_or(0)
                .min(self.completion_tokens),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{Message, Role};
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    const KEY: &str = "sk-test-SECRET-1234567890";

    /// Локальный HTTP-сервер: на каждое соединение — следующий заготовленный ответ; запросы сохраняются.
    struct Server {
        url: String,
        requests: Arc<Mutex<Vec<String>>>,
    }

    enum Reply {
        Http(String),
        /// Принять запрос и не отвечать.
        Silent,
    }

    fn http(status: &str, headers: &str, body: &str) -> Reply {
        Reply::Http(format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{headers}Connection: close\r\n\r\n{body}",
            body.len()
        ))
    }

    async fn serve(replies: Vec<Reply>) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&requests);
        tokio::spawn(async move {
            for reply in replies {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let request = read_request(&mut socket).await;
                seen.lock().unwrap().push(request);
                match reply {
                    Reply::Http(text) => {
                        let _ = socket.write_all(text.as_bytes()).await;
                        let _ = socket.shutdown().await;
                    }
                    Reply::Silent => {
                        tokio::time::sleep(Duration::from_secs(30)).await;
                    }
                }
            }
        });
        Server { url, requests }
    }

    async fn read_request(socket: &mut tokio::net::TcpStream) -> String {
        let mut data = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = socket.read(&mut buf).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            data.extend_from_slice(&buf[..n]);
            let text = String::from_utf8_lossy(&data).to_string();
            if let Some(end) = text.find("\r\n\r\n") {
                let length = text[..end]
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                    })
                    .unwrap_or(0);
                if data.len() >= end + 4 + length {
                    break;
                }
            }
        }
        String::from_utf8_lossy(&data).to_string()
    }

    fn adapter(url: &str, timeout: Duration) -> OpenAiCompatible {
        OpenAiCompatible::new(OpenAiCompatConfig {
            base_url: format!("{url}/"),
            model: "deepseek-flash".into(),
            api_key: Some(Secret::new(KEY.into())),
            local: true,
            thinking: Some(false),
            timeout,
        })
        .unwrap()
    }

    fn request() -> ModelRequest {
        ModelRequest {
            messages: vec![
                Message::new(Role::System, "Ты — Аврора."),
                Message::new(Role::User, "Привет!"),
            ],
            max_output_tokens: 256,
            temperature: None,
        }
    }

    const OK_DEEPSEEK: &str = r#"{"id":"1","object":"chat.completion","model":"deepseek-flash",
        "choices":[{"index":0,"message":{"role":"assistant","content":"Привет! Рада тебя слышать."},"finish_reason":"stop"}],
        "usage":{"prompt_tokens":120,"completion_tokens":12,"total_tokens":132,
                 "prompt_cache_hit_tokens":100,"prompt_cache_miss_tokens":20,
                 "prompt_tokens_details":{"cached_tokens":100}}}"#;

    #[tokio::test]
    async fn parses_answer_usage_and_sends_expected_request() {
        // Пустые строки перед JSON — так DeepSeek удерживает соединение, пока ждёт модель.
        let body = format!("\n\n\n{OK_DEEPSEEK}");
        let server = serve(vec![http("200 OK", "", &body)]).await;
        let response = adapter(&server.url, Duration::from_secs(5))
            .complete(&request())
            .await
            .unwrap();
        assert_eq!(response.text, "Привет! Рада тебя слышать.");
        assert_eq!(response.finish, FinishReason::Stop);
        assert_eq!(response.provider_model, "deepseek-flash");
        assert_eq!(
            response.usage,
            Usage {
                input_cached: 100,
                input_uncached: 20,
                output: 12,
                reasoning: 0
            }
        );

        let sent = server.requests.lock().unwrap()[0].clone();
        assert!(
            sent.starts_with("POST /chat/completions HTTP/1.1"),
            "{sent}"
        );
        assert!(sent.contains(&format!("authorization: Bearer {KEY}")));
        let json: serde_json::Value =
            serde_json::from_str(&sent[sent.find("\r\n\r\n").unwrap() + 4..]).unwrap();
        assert_eq!(json["model"], "deepseek-flash");
        assert_eq!(json["max_tokens"], 256);
        assert_eq!(json["stream"], false);
        assert_eq!(json["thinking"]["type"], "disabled");
        assert!(json.get("temperature").is_none());
        assert_eq!(json["messages"][0]["role"], "system");
        assert_eq!(json["messages"][1]["role"], "user");
        assert_eq!(json["messages"][1]["content"], "Привет!");
    }

    #[test]
    fn openai_style_usage_and_reasoning() {
        let body = r#"{"model":"m","choices":[{"message":{"content":"x"},"finish_reason":"length"}],
            "usage":{"prompt_tokens":50,"completion_tokens":30,
                     "prompt_tokens_details":{"cached_tokens":10},
                     "completion_tokens_details":{"reasoning_tokens":20}}}"#;
        let response = parse_completion(body.as_bytes()).unwrap();
        assert_eq!(response.finish, FinishReason::Length);
        assert_eq!(
            response.usage,
            Usage {
                input_cached: 10,
                input_uncached: 40,
                output: 30,
                reasoning: 20
            }
        );
        // Без usage — нули, а не ошибка.
        let bare = r#"{"choices":[{"message":{"content":"x"}}]}"#;
        let response = parse_completion(bare.as_bytes()).unwrap();
        assert_eq!(response.usage, Usage::default());
        assert_eq!(response.finish, FinishReason::Other);
    }

    #[test]
    fn malformed_or_empty_answers_are_protocol_errors() {
        for body in [
            "не json",
            r#"{"choices":[]}"#,
            r#"{"choices":[{"message":{"content":"   "},"finish_reason":"stop"}]}"#,
            r#"{"choices":[{"message":{},"finish_reason":"stop"}]}"#,
        ] {
            let error = parse_completion(body.as_bytes()).unwrap_err();
            assert_eq!(error.class, ErrorClass::Protocol, "{body}");
        }
        // Остановка фильтром поставщика с пустым текстом — не сбой протокола, а признак ответа.
        let filtered =
            r#"{"choices":[{"message":{"content":""},"finish_reason":"content_filter"}]}"#;
        let response = parse_completion(filtered.as_bytes()).unwrap();
        assert_eq!(response.finish, FinishReason::ContentFilter);
    }

    #[tokio::test]
    async fn http_errors_are_classified_without_leaking_key_or_body() {
        // Тело ответа об ошибке может повторять фрагменты запроса — в ошибку оно не попадает.
        let echo = r#"{"error":{"message":"ECHO: Привет! sk-test-SECRET-1234567890"}}"#;
        let cases = [
            ("400 Bad Request", "", ErrorClass::InvalidRequest, None),
            ("401 Unauthorized", "", ErrorClass::Authentication, None),
            ("402 Payment Required", "", ErrorClass::Balance, None),
            ("404 Not Found", "", ErrorClass::Protocol, None),
            (
                "422 Unprocessable Entity",
                "",
                ErrorClass::InvalidRequest,
                None,
            ),
            (
                "429 Too Many Requests",
                "Retry-After: 7\r\n",
                ErrorClass::Transient,
                Some(Duration::from_secs(7)),
            ),
            (
                "503 Service Unavailable",
                "Retry-After: 3600\r\n",
                ErrorClass::Transient,
                Some(MAX_RETRY_AFTER),
            ),
            ("500 Internal Server Error", "", ErrorClass::Transient, None),
        ];
        for (status, headers, class, delay) in cases {
            let server = serve(vec![http(status, headers, echo)]).await;
            let error = adapter(&server.url, Duration::from_secs(5))
                .complete(&request())
                .await
                .unwrap_err();
            assert_eq!(error.class, class, "{status}");
            assert_eq!(error.retry_after, delay, "{status}");
            assert_eq!(error.status, Some(status[..3].parse().unwrap()), "{status}");
            let shown = format!("{error} {error:?}");
            assert!(!shown.contains("SECRET"), "{shown}");
            assert!(!shown.contains("ECHO"), "{shown}");
            assert!(!shown.contains("Привет"), "{shown}");
        }
    }

    #[tokio::test]
    async fn timeout_and_refused_connection_are_transient() {
        let server = serve(vec![Reply::Silent]).await;
        let error = adapter(&server.url, Duration::from_millis(300))
            .complete(&request())
            .await
            .unwrap_err();
        assert_eq!(error.class, ErrorClass::Transient);
        assert_eq!(error.message, "превышено время ожидания ответа");

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let error = adapter(&url, Duration::from_secs(5))
            .complete(&request())
            .await
            .unwrap_err();
        assert_eq!(error.class, ErrorClass::Transient);
        assert!(!format!("{error:?}").contains("SECRET"));
    }

    #[tokio::test]
    async fn oversized_answer_is_rejected() {
        let body = format!(
            r#"{{"choices":[{{"message":{{"content":"{}"}}}}]}}"#,
            "я".repeat(MAX_RESPONSE_BYTES / 2 + 10)
        );
        let server = serve(vec![http("200 OK", "", &body)]).await;
        let error = adapter(&server.url, Duration::from_secs(20))
            .complete(&request())
            .await
            .unwrap_err();
        assert_eq!(error.class, ErrorClass::Protocol);
    }

    #[test]
    fn configuration_is_checked() {
        let base = OpenAiCompatConfig {
            base_url: "https://api.deepseek.com".into(),
            model: "deepseek-flash".into(),
            api_key: Some(Secret::new(KEY.into())),
            local: false,
            thinking: Some(false),
            timeout: Duration::from_secs(60),
        };
        let adapter = OpenAiCompatible::new(base.clone()).unwrap();
        assert_eq!(
            adapter.endpoint,
            "https://api.deepseek.com/chat/completions"
        );
        assert!(!format!("{adapter:?}").contains("SECRET"));

        let check = |change: fn(&mut OpenAiCompatConfig)| {
            let mut config = base.clone();
            change(&mut config);
            OpenAiCompatible::new(config).map(|_| ())
        };
        assert_eq!(
            check(|c| c.base_url = "http://api.deepseek.com".into()),
            Err(AdapterError::InsecureUrl)
        );
        assert!(matches!(
            check(|c| c.base_url = "ftp://x".into()),
            Err(AdapterError::InvalidUrl(_))
        ));
        assert!(matches!(
            check(|c| c.base_url = "https://".into()),
            Err(AdapterError::InvalidUrl(_))
        ));
        assert_eq!(check(|c| c.api_key = None), Err(AdapterError::MissingKey));
        assert_eq!(
            check(|c| c.api_key = Some(Secret::new("bad\nkey".into()))),
            Err(AdapterError::InvalidKey)
        );
        assert_eq!(
            check(|c| c.model = " ".into()),
            Err(AdapterError::EmptyModel)
        );
        // Локальная модель: http:// и без ключа.
        assert_eq!(
            check(|c| {
                c.local = true;
                c.api_key = None;
                c.base_url = "http://127.0.0.1:11434/v1".into();
            }),
            Ok(())
        );
    }
}
