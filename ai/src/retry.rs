//! Повтор временных ошибок (`AI_GATEWAY_V1.md` §2): экспоненциальная задержка со случайным разбросом,
//! пожелание поставщика (`Retry-After`) учитывается.

use std::time::Duration;

use crate::provider::ProviderError;

/// Политика повторов одной модели.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Всего попыток к одной модели, не меньше 1.
    pub max_attempts: u32,
    /// Задержка перед второй попыткой; дальше удваивается.
    pub base_delay: Duration,
    /// Наибольшая задержка.
    pub max_delay: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            base_delay: Duration::from_millis(500),
            max_delay: Duration::from_secs(30),
        }
    }
}

impl RetryPolicy {
    /// Нужно ли повторять после неудачной попытки `attempt` (с 1), и с какой задержкой.
    #[must_use]
    pub fn next_delay(&self, attempt: u32, error: &ProviderError) -> Option<Duration> {
        if !error.class.is_retriable() || attempt >= self.max_attempts.max(1) {
            return None;
        }
        let exponent = attempt.saturating_sub(1).min(16);
        let backoff = self
            .base_delay
            .saturating_mul(1u32 << exponent)
            .min(self.max_delay);
        // Разброс 50–100 %: одновременные повторы не совпадают.
        let jittered = backoff.mul_f64(0.5 + 0.5 * unit_random());
        Some(match error.retry_after {
            Some(wanted) => jittered.max(wanted.min(self.max_delay)),
            None => jittered,
        })
    }
}

/// Случайное число в [0, 1). Без источника случайности — середина диапазона.
fn unit_random() -> f64 {
    let mut bytes = [0u8; 4];
    if getrandom::fill(&mut bytes).is_err() {
        return 0.5;
    }
    f64::from(u32::from_le_bytes(bytes)) / (f64::from(u32::MAX) + 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::ErrorClass;

    fn transient() -> ProviderError {
        ProviderError::new(ErrorClass::Transient, "сбой")
    }

    #[test]
    fn delays_grow_and_stop_after_limit() {
        let policy = RetryPolicy::default();
        let first = policy.next_delay(1, &transient()).unwrap();
        assert!(first >= Duration::from_millis(250) && first <= Duration::from_millis(500));
        let second = policy.next_delay(2, &transient()).unwrap();
        assert!(second >= Duration::from_millis(500) && second <= Duration::from_secs(1));
        assert_eq!(policy.next_delay(3, &transient()), None);
    }

    #[test]
    fn non_transient_errors_are_not_retried() {
        let policy = RetryPolicy::default();
        for class in [
            ErrorClass::Authentication,
            ErrorClass::Balance,
            ErrorClass::InvalidRequest,
            ErrorClass::Protocol,
        ] {
            assert_eq!(policy.next_delay(1, &ProviderError::new(class, "x")), None);
        }
    }

    #[test]
    fn retry_after_is_respected_within_max_delay() {
        let policy = RetryPolicy {
            max_attempts: 5,
            base_delay: Duration::from_millis(100),
            max_delay: Duration::from_secs(10),
        };
        let mut error = transient();
        error.retry_after = Some(Duration::from_secs(4));
        assert_eq!(policy.next_delay(1, &error), Some(Duration::from_secs(4)));
        error.retry_after = Some(Duration::from_secs(60));
        assert_eq!(policy.next_delay(1, &error), Some(Duration::from_secs(10)));
        let large = policy.next_delay(4, &transient()).unwrap();
        assert!(large <= Duration::from_secs(10));
    }

    #[test]
    fn single_attempt_policy_never_retries() {
        let policy = RetryPolicy {
            max_attempts: 0,
            ..RetryPolicy::default()
        };
        assert_eq!(policy.next_delay(1, &transient()), None);
    }
}
