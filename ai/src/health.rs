//! Состояние модели и Circuit Breaker (`AI_GATEWAY_V1.md` §4).
//!
//! Сбоем считается каждая неудачная попытка `Transient` или `Protocol`: после 3 подряд модель `UNAVAILABLE` на
//! 60 с, затем допускается одна пробная попытка (`DEGRADED`), успех — `HEALTHY`, неудача — снова 60 с.
//! `Authentication` и `Balance` выключают модель до перезапуска. `InvalidRequest` — ошибка запроса, а не модели:
//! состояние не меняется. Состояние живёт в памяти процесса; при запуске — `UNKNOWN`, поставщику ядро не
//! обращается.

use std::time::Duration;

use tokio::time::Instant;

use crate::provider::ErrorClass;

/// Сбоев подряд до отключения модели.
pub const FAILURE_THRESHOLD: u32 = 3;
/// На сколько модель отключается после сбоев.
pub const OPEN_FOR: Duration = Duration::from_secs(60);

/// Состояние модели.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealthState {
    /// К модели ещё не обращались.
    Unknown,
    Healthy,
    /// Пробная попытка после отключения.
    Degraded,
    Unavailable,
}

impl HealthState {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "UNKNOWN",
            Self::Healthy => "HEALTHY",
            Self::Degraded => "DEGRADED",
            Self::Unavailable => "UNAVAILABLE",
        }
    }
}

/// Почему модель сейчас не принимает запросы.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// Отключена после сбоев; `retry_in` — сколько осталось.
    CoolingDown { retry_in: Duration },
    /// Идёт пробная попытка.
    ProbeInFlight,
    /// Ключ не принят или нет средств — до перезапуска.
    Disabled { cause: ErrorClass },
}

/// Допуск запроса к модели.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admission {
    Normal,
    /// Пробная попытка: одна, без повторов.
    Probe,
}

/// Снимок состояния для владельца (`aurora ai models`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HealthView {
    pub state: HealthState,
    pub consecutive_failures: u32,
    pub last_error: Option<ErrorClass>,
}

/// Circuit Breaker одной модели. Время передаётся явно.
#[derive(Debug, Clone)]
pub struct Breaker {
    state: HealthState,
    consecutive_failures: u32,
    /// До какого момента модель отключена; `None` при `Unavailable` — до перезапуска.
    open_until: Option<Instant>,
    disabled_by: Option<ErrorClass>,
    probe_in_flight: bool,
    last_error: Option<ErrorClass>,
}

impl Default for Breaker {
    fn default() -> Self {
        Self::new()
    }
}

impl Breaker {
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: HealthState::Unknown,
            consecutive_failures: 0,
            open_until: None,
            disabled_by: None,
            probe_in_flight: false,
            last_error: None,
        }
    }

    /// Состояние для просмотра; истёкшее отключение показывается как `DEGRADED` (следующий запрос — пробный).
    #[must_use]
    pub fn view(&self, now: Instant) -> HealthView {
        let state = match (self.state, self.open_until) {
            (HealthState::Unavailable, Some(until)) if now >= until => HealthState::Degraded,
            (state, _) => state,
        };
        HealthView {
            state,
            consecutive_failures: self.consecutive_failures,
            last_error: self.last_error,
        }
    }

    /// Можно ли сейчас обратиться к модели.
    ///
    /// # Errors
    /// [`Refusal`] — модель отключена или идёт пробная попытка.
    pub fn admit(&mut self, now: Instant) -> Result<Admission, Refusal> {
        match self.state {
            HealthState::Unavailable => {
                if let Some(cause) = self.disabled_by {
                    return Err(Refusal::Disabled { cause });
                }
                match self.open_until {
                    Some(until) if now < until => Err(Refusal::CoolingDown {
                        retry_in: until - now,
                    }),
                    _ => {
                        self.state = HealthState::Degraded;
                        self.probe_in_flight = true;
                        Ok(Admission::Probe)
                    }
                }
            }
            HealthState::Degraded if self.probe_in_flight => Err(Refusal::ProbeInFlight),
            HealthState::Degraded => {
                self.probe_in_flight = true;
                Ok(Admission::Probe)
            }
            HealthState::Unknown | HealthState::Healthy => Ok(Admission::Normal),
        }
    }

    /// Попытка удалась.
    pub fn record_success(&mut self) {
        self.state = HealthState::Healthy;
        self.consecutive_failures = 0;
        self.open_until = None;
        self.probe_in_flight = false;
    }

    /// Попытка не удалась.
    pub fn record_failure(&mut self, class: ErrorClass, now: Instant) {
        self.last_error = Some(class);
        let was_probe = std::mem::take(&mut self.probe_in_flight);
        match class {
            ErrorClass::Authentication | ErrorClass::Balance => {
                self.state = HealthState::Unavailable;
                self.open_until = None;
                self.disabled_by = Some(class);
            }
            ErrorClass::InvalidRequest => {}
            ErrorClass::Transient | ErrorClass::Protocol => {
                self.consecutive_failures = self.consecutive_failures.saturating_add(1);
                if was_probe || self.consecutive_failures >= FAILURE_THRESHOLD {
                    self.state = HealthState::Unavailable;
                    self.open_until = Some(now + OPEN_FOR);
                }
            }
        }
    }

    /// Пробная попытка не состоялась (запрос не отправлен): допуск возвращается.
    pub fn release_probe(&mut self) {
        self.probe_in_flight = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_unknown_and_admits() {
        let mut breaker = Breaker::new();
        let now = Instant::now();
        assert_eq!(breaker.view(now).state, HealthState::Unknown);
        assert_eq!(breaker.admit(now), Ok(Admission::Normal));
        breaker.record_success();
        assert_eq!(breaker.view(now).state, HealthState::Healthy);
    }

    #[test]
    fn opens_after_three_failures_then_probes() {
        let mut breaker = Breaker::new();
        let now = Instant::now();
        for _ in 0..2 {
            breaker.record_failure(ErrorClass::Transient, now);
            assert_eq!(breaker.admit(now), Ok(Admission::Normal));
        }
        breaker.record_failure(ErrorClass::Protocol, now);
        assert_eq!(breaker.view(now).state, HealthState::Unavailable);
        assert_eq!(
            breaker.admit(now + Duration::from_secs(10)),
            Err(Refusal::CoolingDown {
                retry_in: Duration::from_secs(50)
            })
        );
        let later = now + OPEN_FOR;
        assert_eq!(breaker.view(later).state, HealthState::Degraded);
        assert_eq!(breaker.admit(later), Ok(Admission::Probe));
        // Пока идёт проба, другие запросы к модели не допускаются.
        assert_eq!(breaker.admit(later), Err(Refusal::ProbeInFlight));
        breaker.record_success();
        assert_eq!(breaker.view(later).state, HealthState::Healthy);
        assert_eq!(breaker.view(later).consecutive_failures, 0);
    }

    #[test]
    fn failed_probe_reopens() {
        let mut breaker = Breaker::new();
        let now = Instant::now();
        for _ in 0..FAILURE_THRESHOLD {
            breaker.record_failure(ErrorClass::Transient, now);
        }
        let later = now + OPEN_FOR;
        assert_eq!(breaker.admit(later), Ok(Admission::Probe));
        breaker.record_failure(ErrorClass::Transient, later);
        assert_eq!(breaker.view(later).state, HealthState::Unavailable);
        assert!(matches!(
            breaker.admit(later + Duration::from_secs(1)),
            Err(Refusal::CoolingDown { .. })
        ));
    }

    #[test]
    fn released_probe_can_be_taken_again() {
        let mut breaker = Breaker::new();
        let now = Instant::now();
        for _ in 0..FAILURE_THRESHOLD {
            breaker.record_failure(ErrorClass::Transient, now);
        }
        let later = now + OPEN_FOR;
        assert_eq!(breaker.admit(later), Ok(Admission::Probe));
        breaker.release_probe();
        assert_eq!(breaker.admit(later), Ok(Admission::Probe));
    }

    #[test]
    fn authentication_and_balance_disable_until_restart() {
        for class in [ErrorClass::Authentication, ErrorClass::Balance] {
            let mut breaker = Breaker::new();
            let now = Instant::now();
            breaker.record_failure(class, now);
            let much_later = now + Duration::from_secs(24 * 3600);
            assert_eq!(
                breaker.admit(much_later),
                Err(Refusal::Disabled { cause: class })
            );
            assert_eq!(breaker.view(much_later).state, HealthState::Unavailable);
        }
    }

    #[test]
    fn invalid_request_does_not_change_state() {
        let mut breaker = Breaker::new();
        let now = Instant::now();
        breaker.record_success();
        for _ in 0..5 {
            breaker.record_failure(ErrorClass::InvalidRequest, now);
        }
        let view = breaker.view(now);
        assert_eq!(view.state, HealthState::Healthy);
        assert_eq!(view.consecutive_failures, 0);
        assert_eq!(view.last_error, Some(ErrorClass::InvalidRequest));
    }

    #[test]
    fn success_resets_failure_count() {
        let mut breaker = Breaker::new();
        let now = Instant::now();
        breaker.record_failure(ErrorClass::Transient, now);
        breaker.record_failure(ErrorClass::Transient, now);
        breaker.record_success();
        breaker.record_failure(ErrorClass::Transient, now);
        assert_eq!(breaker.admit(now), Ok(Admission::Normal));
    }
}
