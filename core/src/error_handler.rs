//! Error Handler — единая регистрация ошибок компонентов и выбор реакции
//! (`CORE_ARCHITECTURE.md` §14.2, §15).
//!
//! Для каждой ошибки фиксируются источник, категория, серьёзность, время,
//! идентификатор корреляции и выбранное действие (§15.2). Реакция:
//! - [`Recovery::Restart`] — для временных и повторяемых ошибок, не чаще
//!   `max_restarts` раз за окно `window` (§14.2: перезапуск не бесконечен);
//! - [`Recovery::Isolate`] — компонент остаётся в `Failed`, остальные продолжают
//!   работу (§15.3). Возобновить его может только явная команда.
//!
//! Ошибки конфигурации, полномочий, входных данных, предметной логики и
//! критические перезапуском не исправляются и сразу ведут к изоляции.
//!
//! TBD: постоянный журнал ошибок (PHASE-04), связь с аудитом (PHASE-03),
//! эскалация владельцу.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use tracing::{error, warn};

use crate::component::ComponentId;
use crate::error::{CoreError, ErrorCategory};
use crate::event::CorrelationId;

/// Реакция на ошибку компонента.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recovery {
    /// Перезапустить компонент (вместе с зависящими от него).
    Restart,
    /// Оставить компонент в `Failed` и остановить зависящие от него.
    Isolate,
}

impl Recovery {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Restart => "restart",
            Self::Isolate => "isolate",
        }
    }
}

/// Ограничение автоматических перезапусков одного компонента.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RestartPolicy {
    /// Сколько перезапусков допустимо за окно. `0` — без автоматических перезапусков.
    pub max_restarts: u32,
    pub window: Duration,
}

/// Можно ли рассчитывать, что перезапуск устранит ошибку этой категории.
pub const fn is_retriable(category: ErrorCategory) -> bool {
    matches!(
        category,
        ErrorCategory::Storage
            | ErrorCategory::Network
            | ErrorCategory::ExternalProvider
            | ErrorCategory::AiModel
            | ErrorCategory::Resource
            | ErrorCategory::Internal
    )
}

/// Регистрирует ошибки и выбирает реакцию. Принадлежит ядру.
#[derive(Debug)]
pub(crate) struct ErrorHandler {
    policy: RestartPolicy,
    restarts: HashMap<ComponentId, VecDeque<Instant>>,
    errors: HashMap<ComponentId, u64>,
}

impl ErrorHandler {
    pub(crate) fn new(policy: RestartPolicy) -> Self {
        Self {
            policy,
            restarts: HashMap::new(),
            errors: HashMap::new(),
        }
    }

    /// Регистрирует ошибку компонента и возвращает реакцию.
    pub(crate) fn handle(
        &mut self,
        component: &ComponentId,
        cause: &CoreError,
        correlation_id: CorrelationId,
        now: Instant,
    ) -> Recovery {
        *self.errors.entry(component.clone()).or_default() += 1;
        let category = cause.category();

        let recovery = if is_retriable(category) && self.try_reserve_restart(component, now) {
            Recovery::Restart
        } else {
            Recovery::Isolate
        };

        let recent = self.restarts.get(component).map_or(0, VecDeque::len);
        match recovery {
            Recovery::Restart => warn!(
                component = %component,
                error = %cause,
                error_code = category.code(),
                %correlation_id,
                action = recovery.name(),
                restarts_in_window = recent,
                "ошибка компонента: перезапуск"
            ),
            Recovery::Isolate => error!(
                component = %component,
                error = %cause,
                error_code = category.code(),
                %correlation_id,
                action = recovery.name(),
                retriable = is_retriable(category),
                restarts_in_window = recent,
                "ошибка компонента: компонент изолирован"
            ),
        }
        recovery
    }

    /// Сколько ошибок компонента зарегистрировано за время работы процесса.
    pub(crate) fn error_count(&self, component: &ComponentId) -> u64 {
        self.errors.get(component).copied().unwrap_or(0)
    }

    /// Разрешает перезапуск, если лимит окна не исчерпан, и учитывает его.
    fn try_reserve_restart(&mut self, component: &ComponentId, now: Instant) -> bool {
        let history = self.restarts.entry(component.clone()).or_default();
        while history
            .front()
            .is_some_and(|&t| now.saturating_duration_since(t) >= self.policy.window)
        {
            history.pop_front();
        }
        if history.len() >= self.policy.max_restarts as usize {
            return false;
        }
        history.push_back(now);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ComponentError;

    fn id(s: &str) -> ComponentId {
        ComponentId::new(s).unwrap()
    }

    fn failure(category: ErrorCategory) -> CoreError {
        CoreError::Component {
            component: id("memory"),
            operation: "health",
            source: ComponentError::new(category, "сбой"),
        }
    }

    fn handler(max_restarts: u32) -> ErrorHandler {
        ErrorHandler::new(RestartPolicy {
            max_restarts,
            window: Duration::from_secs(60),
        })
    }

    #[test]
    fn transient_errors_are_restarted_within_limit() {
        let mut h = handler(2);
        let t0 = Instant::now();
        let c = CorrelationId::new();
        let err = failure(ErrorCategory::Network);
        assert_eq!(h.handle(&id("memory"), &err, c, t0), Recovery::Restart);
        assert_eq!(h.handle(&id("memory"), &err, c, t0), Recovery::Restart);
        assert_eq!(h.handle(&id("memory"), &err, c, t0), Recovery::Isolate);
        assert_eq!(h.error_count(&id("memory")), 3);
    }

    #[test]
    fn restart_budget_recovers_after_window() {
        let mut h = handler(1);
        let t0 = Instant::now();
        let c = CorrelationId::new();
        let err = failure(ErrorCategory::Resource);
        assert_eq!(h.handle(&id("memory"), &err, c, t0), Recovery::Restart);
        assert_eq!(
            h.handle(&id("memory"), &err, c, t0 + Duration::from_secs(59)),
            Recovery::Isolate
        );
        assert_eq!(
            h.handle(&id("memory"), &err, c, t0 + Duration::from_secs(60)),
            Recovery::Restart
        );
    }

    #[test]
    fn limits_are_per_component() {
        let mut h = handler(1);
        let t0 = Instant::now();
        let c = CorrelationId::new();
        let err = failure(ErrorCategory::Storage);
        assert_eq!(h.handle(&id("a"), &err, c, t0), Recovery::Restart);
        assert_eq!(h.handle(&id("b"), &err, c, t0), Recovery::Restart);
        assert_eq!(h.error_count(&id("c")), 0);
    }

    #[test]
    fn non_retriable_errors_are_isolated_immediately() {
        let mut h = handler(10);
        let t0 = Instant::now();
        for category in [
            ErrorCategory::Configuration,
            ErrorCategory::Permission,
            ErrorCategory::InvalidInput,
            ErrorCategory::BusinessLogic,
            ErrorCategory::Critical,
        ] {
            assert_eq!(
                h.handle(&id("x"), &failure(category), CorrelationId::new(), t0),
                Recovery::Isolate,
                "{category}"
            );
        }
    }

    #[test]
    fn zero_restarts_disables_automatic_restart() {
        let mut h = handler(0);
        let err = failure(ErrorCategory::Network);
        assert_eq!(
            h.handle(&id("x"), &err, CorrelationId::new(), Instant::now()),
            Recovery::Isolate
        );
    }

    #[test]
    fn timeouts_are_retriable() {
        let err = CoreError::Timeout {
            component: id("x"),
            operation: "health",
            timeout: Duration::from_secs(1),
        };
        assert!(is_retriable(err.category()));
    }
}
