//! Единый интерфейс модели (`AI_GATEWAY_V1.md` §2, `AI_SYSTEM.md` §5.3–5.4).
//!
//! Интеллектуальные подсистемы обращаются к модели только через [`ModelProvider`]; особенности конкретного
//! поставщика скрыты в адаптере.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

/// Роль сообщения в запросе.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Инструкции Авроры (собираются кодом, `AI_GATEWAY_V1.md` §5).
    System,
    /// Сообщение собеседника.
    User,
    /// Прежний ответ модели от имени Авроры.
    Assistant,
}

impl Role {
    /// Имя роли в форматах OpenAI-совместимых API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
            Self::Assistant => "assistant",
        }
    }
}

/// Сообщение запроса.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub role: Role,
    pub content: String,
}

impl Message {
    #[must_use]
    pub fn new(role: Role, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
        }
    }
}

/// Запрос к модели.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelRequest {
    pub messages: Vec<Message>,
    /// Предел длины ответа, токенов.
    pub max_output_tokens: u32,
    /// Необязательная температура генерации.
    pub temperature: Option<f32>,
}

impl ModelRequest {
    /// Общий объём текста сообщений, символов (для оценки размера контекста).
    #[must_use]
    pub fn chars(&self) -> usize {
        self.messages
            .iter()
            .map(|m| m.content.chars().count())
            .sum()
    }
}

/// Почему модель закончила ответ.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinishReason {
    /// Ответ завершён моделью.
    Stop,
    /// Достигнут предел длины ответа — ответ обрезан.
    Length,
    /// Ответ остановлен фильтром поставщика.
    ContentFilter,
    /// Иная или неизвестная причина.
    Other,
}

impl FinishReason {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stop => "stop",
            Self::Length => "length",
            Self::ContentFilter => "content_filter",
            Self::Other => "other",
        }
    }
}

/// Использование токенов по ответу поставщика.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    /// Входные токены, взятые из кеша поставщика.
    pub input_cached: u64,
    /// Входные токены без кеша.
    pub input_uncached: u64,
    /// Выходные токены (включая рассуждение, если поставщик его считает в выходе).
    pub output: u64,
    /// Из выходных — токены рассуждения (если поставщик их сообщает).
    pub reasoning: u64,
}

impl Usage {
    /// Все входные токены.
    #[must_use]
    pub fn input(&self) -> u64 {
        self.input_cached.saturating_add(self.input_uncached)
    }
}

/// Ответ модели.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelResponse {
    /// Текст ответа — сгенерированный текст, не факт и не команда (`AI_GATEWAY_V1.md` §6).
    pub text: String,
    pub finish: FinishReason,
    /// Фактическая модель по ответу поставщика (может отличаться от запрошенной).
    pub provider_model: String,
    pub usage: Usage,
}

/// Класс ошибки поставщика (`AI_GATEWAY_V1.md` §2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorClass {
    /// Временная: перегрузка, ограничение частоты, сетевой сбой, превышение времени. Повторяется.
    Transient,
    /// Ключ не принят. Модель недоступна до перезапуска.
    Authentication,
    /// Недостаточно средств у поставщика. Модель недоступна до перезапуска.
    Balance,
    /// Запрос неверен (формат, параметры, размер контекста). Не повторяется; модель исправна.
    InvalidRequest,
    /// Ответ поставщика не разобран или пуст.
    Protocol,
}

impl ErrorClass {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Transient => "transient",
            Self::Authentication => "authentication",
            Self::Balance => "balance",
            Self::InvalidRequest => "invalid_request",
            Self::Protocol => "protocol",
        }
    }

    /// Имеет ли смысл повторить тот же запрос.
    #[must_use]
    pub fn is_retriable(self) -> bool {
        matches!(self, Self::Transient)
    }
}

/// Ошибка поставщика. Сообщение не содержит ни ключа, ни тела ответа поставщика (в нём могут быть фрагменты
/// запроса), ни текста запроса.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderError {
    pub class: ErrorClass,
    /// Краткое описание для журнала и владельца.
    pub message: String,
    /// Код HTTP, если ответ был получен.
    pub status: Option<u16>,
    /// Пожелание поставщика о задержке перед повтором (`Retry-After`).
    pub retry_after: Option<Duration>,
}

impl ProviderError {
    #[must_use]
    pub fn new(class: ErrorClass, message: impl Into<String>) -> Self {
        Self {
            class,
            message: message.into(),
            status: None,
            retry_after: None,
        }
    }
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.class.as_str(), self.message)?;
        if let Some(status) = self.status {
            write!(f, " (HTTP {status})")?;
        }
        Ok(())
    }
}

impl std::error::Error for ProviderError {}

/// Будущий результат обращения к модели.
pub type CompletionFuture<'a> =
    Pin<Box<dyn Future<Output = Result<ModelResponse, ProviderError>> + Send + 'a>>;

/// Модель за единым интерфейсом. Одна попытка: повторы и выбор модели — дело шлюза.
pub trait ModelProvider: Send + Sync {
    /// Выполняет запрос одной попыткой.
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> CompletionFuture<'a>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_transient_errors_are_retried() {
        assert!(ErrorClass::Transient.is_retriable());
        for class in [
            ErrorClass::Authentication,
            ErrorClass::Balance,
            ErrorClass::InvalidRequest,
            ErrorClass::Protocol,
        ] {
            assert!(!class.is_retriable(), "{class:?}");
        }
    }

    #[test]
    fn usage_sums_input() {
        let usage = Usage {
            input_cached: 10,
            input_uncached: 5,
            output: 3,
            reasoning: 0,
        };
        assert_eq!(usage.input(), 15);
    }

    #[test]
    fn error_display_has_class_and_status() {
        let mut error = ProviderError::new(ErrorClass::Balance, "недостаточно средств");
        error.status = Some(402);
        assert_eq!(
            error.to_string(),
            "balance: недостаточно средств (HTTP 402)"
        );
    }
}
