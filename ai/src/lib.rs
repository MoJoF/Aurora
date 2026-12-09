//! Интеллектуальный слой Авроры (`docs/04-intelligence/AI_GATEWAY_V1.md`, ADR-0022, ADR-0023).
//!
//! - [`provider`] — единый интерфейс модели: запрос, ответ, использование токенов, классы ошибок;
//! - [`openai_compat`] — адаптер OpenAI-совместимого API (DeepSeek, локальные серверы моделей);
//! - [`retry`] — повтор временных ошибок;
//! - [`registry`] — реестр моделей (секция `[ai]` конфигурации);
//! - [`health`] — состояние модели и Circuit Breaker;
//! - [`context`] — сборка запроса: инструкции, личность, память (без личных воспоминаний без разрешения);
//! - [`gateway`] — выбор модели (основная, затем резервные), повторы, срок обращения;
//! - [`evaluate`] — структурные признаки ответа;
//! - [`journal`] — запись журнала обращений: токены, стоимость, исход, без текста;
//! - `fake` — поддельный поставщик для тестов (возможность `testing`).
//!
//! Модель — заменяемый инструмент. Идентичность, личность и память принадлежат Авроре и хранятся вне
//! модели; этот крейт только читает их данные и не вызывает операций записи этих подсистем (§6).

pub mod context;
pub mod evaluate;
#[cfg(any(test, feature = "testing"))]
pub mod fake;
pub mod gateway;
pub mod health;
pub mod journal;
pub mod openai_compat;
pub mod provider;
pub mod registry;
pub mod retry;

pub use gateway::{
    Attempt, Completion, FailureKind, Gateway, GatewayError, Prepared, Selection, SkipReason,
    Skipped,
};
pub use health::{HealthState, HealthView};
pub use openai_compat::{AdapterError, OpenAiCompatConfig, OpenAiCompatible};
pub use provider::{
    CompletionFuture, ErrorClass, FinishReason, Message, ModelProvider, ModelRequest,
    ModelResponse, ProviderError, Role, Usage,
};
pub use registry::{AiConfig, ModelConfig, ModelSpec, Prices, Registry, RegistryError};
pub use retry::RetryPolicy;
