//! Ошибки ядра и их категории.
//!
//! Категории соответствуют `CODING_STANDARDS.md` §10.2. Каждая ошибка ядра
//! относится ровно к одной категории; категория определяет код выхода процесса
//! и в дальнейшем — политику повторных попыток и реакцию Error Handler (PHASE-02).

use std::fmt;
use std::time::Duration;

use crate::component::{ComponentId, ComponentState};
use crate::config::ConfigError;
use crate::dependency::DependencyError;
use crate::lifecycle::SystemState;
use crate::logging::LoggingError;

/// Категория ошибки (`CODING_STANDARDS.md` §10.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorCategory {
    /// Ошибка входных данных.
    InvalidInput,
    /// Недостаточно полномочий.
    Permission,
    /// Нарушение правил предметной логики.
    BusinessLogic,
    /// Ошибка хранения данных.
    Storage,
    /// Сетевая ошибка.
    Network,
    /// Ошибка внешнего провайдера.
    ExternalProvider,
    /// Ошибка интеллектуальной модели (отличается от ошибок самой системы, §10.6).
    AiModel,
    /// Ошибка конфигурации.
    Configuration,
    /// Нехватка или превышение ресурсов.
    Resource,
    /// Внутренняя ошибка системы.
    Internal,
    /// Критическая ошибка: требует ограничения или остановки компонента (§10.7).
    Critical,
}

impl ErrorCategory {
    /// Стабильный машинно-читаемый код категории для журналов (`error_code`).
    pub const fn code(self) -> &'static str {
        match self {
            Self::InvalidInput => "invalid_input",
            Self::Permission => "permission",
            Self::BusinessLogic => "business_logic",
            Self::Storage => "storage",
            Self::Network => "network",
            Self::ExternalProvider => "external_provider",
            Self::AiModel => "ai_model",
            Self::Configuration => "configuration",
            Self::Resource => "resource",
            Self::Internal => "internal",
            Self::Critical => "critical",
        }
    }
}

impl fmt::Display for ErrorCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

/// Ошибка, возвращаемая реализацией компонента.
///
/// Компонент обязан указать категорию — это не даёт ошибкам терять смысл
/// при передаче через ядро.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct ComponentError {
    category: ErrorCategory,
    message: String,
}

impl ComponentError {
    /// Создаёт ошибку компонента. Сообщение не должно содержать секретов.
    pub fn new(category: ErrorCategory, message: impl Into<String>) -> Self {
        Self {
            category,
            message: message.into(),
        }
    }

    /// Категория ошибки.
    pub fn category(&self) -> ErrorCategory {
        self.category
    }
}

/// Ошибка ядра.
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    /// Ошибка загрузки или проверки конфигурации.
    #[error(transparent)]
    Config(#[from] ConfigError),

    /// Не удалось инициализировать журналирование.
    #[error(transparent)]
    Logging(#[from] LoggingError),

    /// Компонент вернул ошибку при выполнении операции.
    #[error("компонент `{component}`, операция `{operation}`: {source}")]
    Component {
        component: ComponentId,
        operation: &'static str,
        #[source]
        source: ComponentError,
    },

    /// Нарушены зависимости между компонентами (отсутствие или цикл).
    #[error(transparent)]
    Dependency(#[from] DependencyError),

    /// Компонент нельзя запустить: его зависимость не работает.
    #[error("компонент `{component}` не запущен: не работает зависимость `{dependency}`")]
    DependencyNotRunning {
        component: ComponentId,
        dependency: ComponentId,
    },

    /// Идентификатор зарезервирован ядром.
    #[error("идентификатор `{0}` зарезервирован ядром")]
    ReservedComponentId(ComponentId),

    /// Компонент с таким идентификатором уже добавлен.
    #[error("компонент `{0}` уже добавлен")]
    DuplicateComponent(ComponentId),

    /// Попытка недопустимого перехода состояния компонента.
    #[error("недопустимый переход состояния компонента `{component}`: {from:?} -> {to:?}")]
    InvalidComponentTransition {
        component: ComponentId,
        from: ComponentState,
        to: ComponentState,
    },

    /// Попытка недопустимого перехода состояния системы.
    #[error("недопустимый переход состояния системы: {from:?} -> {to:?}")]
    InvalidSystemTransition { from: SystemState, to: SystemState },

    /// Компонент не завершил операцию за отведённое время.
    #[error("компонент `{component}` не выполнил `{operation}` за {timeout:?}")]
    Timeout {
        component: ComponentId,
        operation: &'static str,
        timeout: Duration,
    },

    /// Штатная остановка завершилась с ошибками у части компонентов.
    #[error("штатная остановка не завершена для компонентов: {}", join_ids(.0))]
    ShutdownIncomplete(Vec<ComponentId>),

    /// Не удалось создать асинхронную среду выполнения.
    #[error("не удалось создать среду выполнения: {0}")]
    Runtime(#[source] std::io::Error),

    /// Хранилище аудита недоступно при запуске: без аудита защищённые операции невозможны.
    #[error(transparent)]
    Audit(#[from] crate::security::audit::AuditError),

    /// Секрет не задан или не читается (значение в сообщение не попадает).
    #[error(transparent)]
    Secret(#[from] aurora_secret::SecretError),

    /// Не удалось открыть административный канал.
    #[error("административный канал {address}: {source}")]
    AdminListen {
        address: std::net::SocketAddr,
        #[source]
        source: std::io::Error,
    },
}

impl CoreError {
    /// Категория ошибки.
    pub fn category(&self) -> ErrorCategory {
        match self {
            Self::Config(_) => ErrorCategory::Configuration,
            Self::Logging(_) => ErrorCategory::Configuration,
            // Состав системы задан неверно: перезапуск без исправления бесполезен.
            Self::Dependency(_) => ErrorCategory::Configuration,
            Self::Component { source, .. } => source.category(),
            Self::DuplicateComponent(_)
            | Self::ReservedComponentId(_)
            | Self::DependencyNotRunning { .. }
            | Self::InvalidComponentTransition { .. }
            | Self::InvalidSystemTransition { .. } => ErrorCategory::Internal,
            Self::Timeout { .. } => ErrorCategory::Resource,
            Self::ShutdownIncomplete(_) => ErrorCategory::Critical,
            Self::Runtime(_) => ErrorCategory::Resource,
            Self::Audit(_) => ErrorCategory::Storage,
            // Секрет задаёт владелец: без исправления перезапуск бесполезен.
            Self::Secret(_) => ErrorCategory::Configuration,
            Self::AdminListen { .. } => ErrorCategory::Network,
        }
    }

    /// Код завершения процесса.
    ///
    /// `78` (EX_CONFIG) — ошибка конфигурации: перезапуск без исправления бесполезен.
    /// `70` (EX_SOFTWARE) — остальные ошибки.
    pub fn exit_code(&self) -> u8 {
        match self.category() {
            ErrorCategory::Configuration => 78,
            _ => 70,
        }
    }
}

fn join_ids(ids: &[ComponentId]) -> String {
    ids.iter()
        .map(ComponentId::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn component_error_keeps_category() {
        let err = CoreError::Component {
            component: ComponentId::new("memory").unwrap_or_else(|e| panic!("{e}")),
            operation: "start",
            source: ComponentError::new(ErrorCategory::Storage, "диск недоступен"),
        };
        assert_eq!(err.category(), ErrorCategory::Storage);
        assert_eq!(err.exit_code(), 70);
        assert!(err.to_string().contains("memory"));
    }

    #[test]
    fn configuration_errors_use_ex_config() {
        let err = CoreError::Config(ConfigError::MissingEnvironment);
        assert_eq!(err.category(), ErrorCategory::Configuration);
        assert_eq!(err.exit_code(), 78);
    }

    #[test]
    fn category_codes_are_unique() {
        use std::collections::HashSet;
        let all = [
            ErrorCategory::InvalidInput,
            ErrorCategory::Permission,
            ErrorCategory::BusinessLogic,
            ErrorCategory::Storage,
            ErrorCategory::Network,
            ErrorCategory::ExternalProvider,
            ErrorCategory::AiModel,
            ErrorCategory::Configuration,
            ErrorCategory::Resource,
            ErrorCategory::Internal,
            ErrorCategory::Critical,
        ];
        let codes: HashSet<_> = all.iter().map(|c| c.code()).collect();
        assert_eq!(codes.len(), all.len());
    }
}
