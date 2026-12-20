//! Поддельный поставщик для тестов (`AI_GATEWAY_V1.md` §11): отвечает по сценарию и запоминает полученные
//! запросы. Доступен в тестах `aurora-ai` и, с возможностью `testing`, в тестах других пакетов.

use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use crate::provider::{
    CompletionFuture, ErrorClass, FinishReason, ModelProvider, ModelRequest, ModelResponse,
    ProviderError, Usage,
};

/// Поддельная модель.
#[derive(Debug, Default)]
pub struct FakeProvider {
    name: String,
    script: Mutex<VecDeque<Result<ModelResponse, ProviderError>>>,
    /// Ответ, когда сценарий исчерпан; `None` — ошибка `Protocol`.
    default_reply: Option<String>,
    /// Задержка ответа (проверки «занята, пока отвечает»).
    delay: Option<Duration>,
    received: Mutex<Vec<ModelRequest>>,
}

impl FakeProvider {
    /// Модель `name`, на каждый запрос отвечающая `reply`.
    #[must_use]
    pub fn replying(name: &str, reply: &str) -> Self {
        Self {
            name: name.to_owned(),
            default_reply: Some(reply.to_owned()),
            ..Self::default()
        }
    }

    /// Модель `name`, отвечающая только по сценарию.
    #[must_use]
    pub fn scripted(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            ..Self::default()
        }
    }

    /// Задерживает ответ на `delay`: нужна проверкам текущей деятельности.
    #[must_use]
    pub fn delayed(mut self, delay: Duration) -> Self {
        self.delay = Some(delay);
        self
    }

    /// Добавляет ответ в сценарий.
    #[must_use]
    pub fn then(self, result: Result<ModelResponse, ProviderError>) -> Self {
        self.script
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back(result);
        self
    }

    /// Добавляет ошибку класса `class` в сценарий.
    #[must_use]
    pub fn then_fail(self, class: ErrorClass) -> Self {
        self.then(Err(ProviderError::new(class, "поддельный сбой")))
    }

    /// Ответ с текстом `text` от модели `name`.
    #[must_use]
    pub fn response(name: &str, text: &str) -> ModelResponse {
        ModelResponse {
            text: text.to_owned(),
            finish: FinishReason::Stop,
            provider_model: name.to_owned(),
            usage: Usage {
                input_cached: 0,
                input_uncached: 10,
                output: 5,
                reasoning: 0,
            },
        }
    }

    /// Запросы, полученные моделью, по порядку.
    #[must_use]
    pub fn received(&self) -> Vec<ModelRequest> {
        self.received
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Сколько раз к модели обращались.
    #[must_use]
    pub fn calls(&self) -> usize {
        self.received
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
}

impl ModelProvider for FakeProvider {
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> CompletionFuture<'a> {
        Box::pin(async move {
            self.received
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(request.clone());
            if let Some(delay) = self.delay {
                tokio::time::sleep(delay).await;
            }
            let next = self
                .script
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .pop_front();
            match (next, &self.default_reply) {
                (Some(result), _) => result,
                (None, Some(reply)) => Ok(Self::response(&self.name, reply)),
                (None, None) => Err(ProviderError::new(
                    ErrorClass::Protocol,
                    "сценарий поддельной модели исчерпан",
                )),
            }
        })
    }
}
