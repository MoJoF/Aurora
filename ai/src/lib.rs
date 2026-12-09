//! Интеллектуальный слой Авроры (`docs/04-intelligence/AI_GATEWAY_V1.md`, ADR-0022, ADR-0023).
//!
//! - [`provider`] — единый интерфейс модели: запрос, ответ, использование токенов, классы ошибок;
//! - [`openai_compat`] — адаптер OpenAI-совместимого API (DeepSeek, локальные серверы моделей);
//! - [`retry`] — повтор временных ошибок.
//!
//! Модель — заменяемый инструмент. Идентичность, личность и память принадлежат Авроре и хранятся вне
//! модели; этот крейт не может их изменить.

pub mod openai_compat;
pub mod provider;
pub mod retry;

pub use openai_compat::{AdapterError, OpenAiCompatConfig, OpenAiCompatible};
pub use provider::{
    CompletionFuture, ErrorClass, FinishReason, Message, ModelProvider, ModelRequest,
    ModelResponse, ProviderError, Role, Usage,
};
pub use retry::RetryPolicy;
