//! Шлюз моделей: выбор модели (Single + Fallback), повторы, Circuit Breaker (`AI_GATEWAY_V1.md` §2, §4).
//!
//! Запрос собирается вызывающим для каждой модели отдельно ([`Prepared`]): модели без разрешения на личные
//! данные контекст собирается без них (§5). Шлюз дополнительно проверяет это сам — запрос с личными данными
//! такой модели не отправляется ни при каких условиях.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

use crate::health::{Admission, Breaker, HealthView, Refusal};
use crate::provider::{ErrorClass, ModelRequest, ModelResponse, ProviderError, Usage};
use crate::registry::{ModelSpec, RegisteredModel};
use crate::retry::RetryPolicy;

/// Служебных токенов на сообщение (роль, разметка) в оценке размера запроса.
const TOKENS_PER_MESSAGE: u64 = 4;

/// Запрос, собранный для конкретной модели.
#[derive(Debug, Clone, PartialEq)]
pub struct Prepared {
    /// `max_output_tokens = 0` — предел модели из реестра; `temperature = None` — значение из реестра.
    pub request: ModelRequest,
    /// Есть ли в запросе личные воспоминания.
    pub includes_personal: bool,
    /// Сколько личных воспоминаний исключено для этой модели.
    pub excluded_personal: usize,
}

/// Какие модели рассматривать.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Selection<'a> {
    /// Все по порядку реестра: основная, затем резервные.
    Any,
    /// Только указанная, без резервных (`aurora ai ask --model`).
    Only(&'a str),
}

/// Почему модель пропущена без обращения.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    Unavailable(Refusal),
    /// Запрос с личными данными, а модели они не разрешены.
    PersonalNotAllowed,
    /// Оценка запроса и ответа больше контекста модели.
    ContextTooSmall {
        estimated_tokens: u64,
    },
}

/// Модель, пропущенная без обращения.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    pub model_id: String,
    pub reason: SkipReason,
}

/// Одна попытка обращения.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attempt {
    pub model_id: String,
    /// Номер попытки к этой модели, с 1.
    pub number: u32,
    /// `None` — успех.
    pub error: Option<ErrorClass>,
    pub duration: Duration,
}

/// Успешный ответ.
#[derive(Debug, Clone, PartialEq)]
pub struct Completion {
    /// Модель реестра, давшая ответ.
    pub model_id: String,
    /// Её сведения из реестра (цены, имя у поставщика) — для журнала и стоимости.
    pub model: ModelSpec,
    pub response: ModelResponse,
    /// Запрос, фактически отправленный модели (для `--show-context`).
    pub sent: Prepared,
    /// Все попытки, включая неудачные к другим моделям.
    pub attempts: Vec<Attempt>,
    pub skipped: Vec<Skipped>,
}

impl Completion {
    #[must_use]
    pub fn usage(&self) -> Usage {
        self.response.usage
    }
}

/// Почему ответа нет.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FailureKind {
    /// Интеллектуальный слой выключен или моделей нет.
    NoModels,
    /// `--model` с неизвестным идентификатором.
    UnknownModel(String),
    /// Ни одна модель не подошла (причины — в `skipped`).
    NoneSuitable,
    /// Обращения были, все неудачны; последняя ошибка.
    AllFailed(ProviderError),
}

/// Ошибка шлюза: ответа нет. Ответ не имитируется (`AI_SYSTEM.md` §17).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{}", describe(.kind, .skipped))]
pub struct GatewayError {
    pub kind: FailureKind,
    pub attempts: Vec<Attempt>,
    pub skipped: Vec<Skipped>,
    /// Сколько личных воспоминаний было исключено в последнем собранном запросе.
    pub excluded_personal: usize,
}

fn describe(kind: &FailureKind, skipped: &[Skipped]) -> String {
    let mut text = match kind {
        FailureKind::NoModels => {
            "модель недоступна: интеллектуальный слой выключен или моделей нет".to_owned()
        }
        FailureKind::UnknownModel(id) => format!("модели {id:?} нет в реестре"),
        FailureKind::NoneSuitable => "модель недоступна: ни одна модель не подошла".to_owned(),
        FailureKind::AllFailed(last) => format!("модель недоступна: {last}"),
    };
    for skip in skipped {
        let reason = match skip.reason {
            SkipReason::Unavailable(Refusal::CoolingDown { retry_in }) => {
                format!("отключена после сбоев, ещё {} с", retry_in.as_secs().max(1))
            }
            SkipReason::Unavailable(Refusal::ProbeInFlight) => "идёт пробная попытка".to_owned(),
            SkipReason::Unavailable(Refusal::Disabled { cause }) => {
                format!("отключена до перезапуска ({})", cause.as_str())
            }
            SkipReason::PersonalNotAllowed => "личные данные этой модели не разрешены".to_owned(),
            SkipReason::ContextTooSmall { estimated_tokens } => {
                format!("запрос (~{estimated_tokens} токенов) больше контекста модели")
            }
        };
        text.push_str(&format!("; {}: {reason}", skip.model_id));
    }
    text
}

struct Slot {
    model: RegisteredModel,
    breaker: Mutex<Breaker>,
}

impl Slot {
    fn breaker(&self) -> MutexGuard<'_, Breaker> {
        // Состояние не может стать несогласованным посреди операции: продолжаем после паники другого потока.
        self.breaker.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Шлюз моделей.
pub struct Gateway {
    slots: Vec<Slot>,
    retry: RetryPolicy,
    timeout: Duration,
}

impl std::fmt::Debug for Gateway {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gateway")
            .field(
                "models",
                &self
                    .slots
                    .iter()
                    .map(|s| &s.model.spec.id)
                    .collect::<Vec<_>>(),
            )
            .field("retry", &self.retry)
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl Gateway {
    /// `timeout` — срок обращения к одной модели, включая повторы.
    #[must_use]
    pub fn new(models: Vec<RegisteredModel>, retry: RetryPolicy, timeout: Duration) -> Self {
        Self {
            slots: models
                .into_iter()
                .map(|model| Slot {
                    model,
                    breaker: Mutex::new(Breaker::new()),
                })
                .collect(),
            retry,
            timeout,
        }
    }

    /// Модели в порядке выбора с текущим состоянием.
    #[must_use]
    pub fn models(&self) -> Vec<(ModelSpec, HealthView)> {
        let now = Instant::now();
        self.slots
            .iter()
            .map(|slot| (slot.model.spec.clone(), slot.breaker().view(now)))
            .collect()
    }

    /// Обращается к первой подходящей модели; при неудаче — к следующей. `prepare` собирает запрос для
    /// модели с учётом её разрешений.
    ///
    /// # Errors
    /// [`GatewayError`] — моделей нет, ни одна не подошла или все обращения неудачны.
    pub async fn complete(
        &self,
        selection: Selection<'_>,
        mut prepare: impl FnMut(&ModelSpec) -> Prepared,
    ) -> Result<Completion, GatewayError> {
        let mut attempts = Vec::new();
        let mut skipped = Vec::new();
        let candidates: Vec<&Slot> = match selection {
            Selection::Any => self.slots.iter().collect(),
            Selection::Only(id) => self
                .slots
                .iter()
                .filter(|s| s.model.spec.id == id)
                .collect(),
        };
        if candidates.is_empty() {
            let kind = match selection {
                Selection::Only(id) => FailureKind::UnknownModel(id.to_owned()),
                Selection::Any => FailureKind::NoModels,
            };
            return Err(GatewayError {
                kind,
                attempts,
                skipped,
                excluded_personal: 0,
            });
        }
        let mut last_error = None;
        let mut excluded_personal = 0;
        for slot in candidates {
            let spec = &slot.model.spec;
            let mut prepared = prepare(spec);
            excluded_personal = prepared.excluded_personal;
            apply_defaults(&mut prepared.request, spec);
            if let Some(reason) = unsuitable(&prepared, spec) {
                tracing::info!(model = %spec.id, ?reason, "модель пропущена");
                skipped.push(Skipped {
                    model_id: spec.id.clone(),
                    reason,
                });
                continue;
            }
            let admission = match slot.breaker().admit(Instant::now()) {
                Ok(admission) => admission,
                Err(refusal) => {
                    tracing::info!(model = %spec.id, ?refusal, "модель недоступна");
                    skipped.push(Skipped {
                        model_id: spec.id.clone(),
                        reason: SkipReason::Unavailable(refusal),
                    });
                    continue;
                }
            };
            match self
                .call_model(slot, &prepared.request, admission, &mut attempts)
                .await
            {
                Ok(response) => {
                    return Ok(Completion {
                        model_id: spec.id.clone(),
                        model: spec.clone(),
                        response,
                        sent: prepared,
                        attempts,
                        skipped,
                    });
                }
                Err(error) => {
                    tracing::warn!(model = %spec.id, error = %error, "модель не ответила, следующая по порядку");
                    last_error = Some(error);
                }
            }
        }
        let kind = match last_error {
            Some(error) => FailureKind::AllFailed(error),
            None => FailureKind::NoneSuitable,
        };
        Err(GatewayError {
            kind,
            attempts,
            skipped,
            excluded_personal,
        })
    }

    /// Обращение к одной модели с повторами в пределах срока.
    async fn call_model(
        &self,
        slot: &Slot,
        request: &ModelRequest,
        admission: Admission,
        attempts: &mut Vec<Attempt>,
    ) -> Result<ModelResponse, ProviderError> {
        let id = &slot.model.spec.id;
        let deadline = Instant::now() + self.timeout;
        let max_attempts = match admission {
            Admission::Probe => 1,
            Admission::Normal => self.retry.max_attempts.max(1),
        };
        let mut number = 0;
        loop {
            number += 1;
            if number > 1 {
                // Каждая повторная попытка снова проходит Circuit Breaker: модель могла отключиться.
                if let Err(refusal) = slot.breaker().admit(Instant::now()) {
                    return Err(ProviderError::new(
                        ErrorClass::Transient,
                        format!("модель отключена во время повторов: {refusal:?}"),
                    ));
                }
            }
            let started = Instant::now();
            let remaining = deadline.saturating_duration_since(started);
            let result = match tokio::time::timeout(
                remaining,
                slot.model.provider.complete(request),
            )
            .await
            {
                Ok(result) => result,
                Err(_) => Err(ProviderError::new(
                    ErrorClass::Transient,
                    "истёк срок обращения к модели",
                )),
            };
            let finished = Instant::now();
            attempts.push(Attempt {
                model_id: id.clone(),
                number,
                error: result.as_ref().err().map(|e| e.class),
                duration: finished - started,
            });
            let error = match result {
                Ok(response) => {
                    slot.breaker().record_success();
                    return Ok(response);
                }
                Err(error) => error,
            };
            slot.breaker().record_failure(error.class, finished);
            let policy = RetryPolicy {
                max_attempts,
                ..self.retry
            };
            let Some(delay) = policy.next_delay(number, &error) else {
                return Err(error);
            };
            if finished + delay >= deadline {
                return Err(error);
            }
            tracing::debug!(model = %id, attempt = number, ?delay, "повтор после временного сбоя");
            tokio::time::sleep(delay).await;
        }
    }
}

fn apply_defaults(request: &mut ModelRequest, spec: &ModelSpec) {
    if request.max_output_tokens == 0 || request.max_output_tokens > spec.max_output_tokens {
        request.max_output_tokens = spec.max_output_tokens;
    }
    if request.temperature.is_none() {
        request.temperature = spec.temperature;
    }
}

fn unsuitable(prepared: &Prepared, spec: &ModelSpec) -> Option<SkipReason> {
    if prepared.includes_personal && !spec.allow_personal {
        return Some(SkipReason::PersonalNotAllowed);
    }
    let estimated_tokens = estimate_tokens(&prepared.request);
    if estimated_tokens.saturating_add(u64::from(prepared.request.max_output_tokens))
        > spec.context_tokens
    {
        return Some(SkipReason::ContextTooSmall { estimated_tokens });
    }
    None
}

/// Приблизительная оценка размера запроса в токенах, с запасом: два символа на токен (у распространённых
/// токенизаторов для русского текста 2–3 символа на токен, для английского — около 4). Точный подсчёт
/// токенизатором модели — TBD.
#[must_use]
pub fn estimate_tokens(request: &ModelRequest) -> u64 {
    request
        .messages
        .iter()
        .map(|m| {
            let chars = u64::try_from(m.content.chars().count()).unwrap_or(u64::MAX);
            chars.div_ceil(2).saturating_add(TOKENS_PER_MESSAGE)
        })
        .fold(0u64, u64::saturating_add)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::fake::FakeProvider;
    use crate::health::{FAILURE_THRESHOLD, HealthState, OPEN_FOR};
    use crate::provider::{CompletionFuture, Message, ModelProvider, Role};
    use crate::registry::{Prices, ProviderKind};

    fn spec(id: &str, allow_personal: bool, context_tokens: u64) -> ModelSpec {
        ModelSpec {
            id: id.to_owned(),
            provider: ProviderKind::OpenAiCompatible,
            model: id.to_owned(),
            base_url: "https://example.invalid".to_owned(),
            local: false,
            api_key_secret: None,
            context_tokens,
            max_output_tokens: 100,
            temperature: Some(0.7),
            thinking: None,
            allow_personal,
            prices: Prices {
                currency: "USD".to_owned(),
                input_micro_per_mtok: 0,
                input_cached_micro_per_mtok: 0,
                output_micro_per_mtok: 0,
            },
        }
    }

    fn model(spec: ModelSpec, provider: &Arc<FakeProvider>) -> RegisteredModel {
        RegisteredModel {
            spec,
            provider: provider.clone(),
        }
    }

    fn gateway(models: Vec<RegisteredModel>) -> Gateway {
        Gateway::new(models, RetryPolicy::default(), Duration::from_secs(120))
    }

    fn plain(text: &str) -> Prepared {
        Prepared {
            request: ModelRequest {
                messages: vec![Message::new(Role::User, text)],
                max_output_tokens: 0,
                temperature: None,
            },
            includes_personal: false,
            excluded_personal: 0,
        }
    }

    /// Запрос с личными данными — только моделям с разрешением; остальным — без них.
    fn personal_aware(spec: &ModelSpec) -> Prepared {
        if spec.allow_personal {
            Prepared {
                includes_personal: true,
                ..plain("привет; личное: секрет владельца")
            }
        } else {
            Prepared {
                excluded_personal: 1,
                ..plain("привет")
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn primary_answers_and_defaults_are_applied() {
        let a = Arc::new(FakeProvider::replying("a", "ответ A"));
        let b = Arc::new(FakeProvider::replying("b", "ответ B"));
        let gw = gateway(vec![
            model(spec("a", false, 1000), &a),
            model(spec("b", false, 1000), &b),
        ]);
        let done = gw
            .complete(Selection::Any, |_| plain("привет"))
            .await
            .unwrap();
        assert_eq!(done.model_id, "a");
        assert_eq!(done.response.text, "ответ A");
        assert_eq!(done.attempts.len(), 1);
        assert_eq!(b.calls(), 0);
        let sent = &a.received()[0];
        assert_eq!(sent.max_output_tokens, 100);
        assert_eq!(sent.temperature, Some(0.7));
    }

    #[tokio::test(start_paused = true)]
    async fn fallback_after_primary_fails_with_all_attempts_recorded() {
        let a = Arc::new(
            FakeProvider::scripted("a")
                .then_fail(ErrorClass::Transient)
                .then_fail(ErrorClass::Transient)
                .then_fail(ErrorClass::Transient),
        );
        let b = Arc::new(FakeProvider::replying("b", "ответ B"));
        let gw = gateway(vec![
            model(spec("a", false, 1000), &a),
            model(spec("b", false, 1000), &b),
        ]);
        let done = gw
            .complete(Selection::Any, |_| plain("привет"))
            .await
            .unwrap();
        assert_eq!(done.model_id, "b");
        let summary: Vec<_> = done
            .attempts
            .iter()
            .map(|t| (t.model_id.as_str(), t.number, t.error))
            .collect();
        assert_eq!(
            summary,
            [
                ("a", 1, Some(ErrorClass::Transient)),
                ("a", 2, Some(ErrorClass::Transient)),
                ("a", 3, Some(ErrorClass::Transient)),
                ("b", 1, None),
            ]
        );
        // Три сбоя подряд: основная отключена, следующий запрос сразу идёт к резервной.
        let views = gw.models();
        assert_eq!(views[0].1.state, HealthState::Unavailable);
        let again = gw.complete(Selection::Any, |_| plain("ещё")).await.unwrap();
        assert_eq!(again.model_id, "b");
        assert_eq!(a.calls(), 3);
        assert!(matches!(
            again.skipped[0].reason,
            SkipReason::Unavailable(Refusal::CoolingDown { .. })
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn transient_error_is_retried_on_same_model() {
        let a = Arc::new(
            FakeProvider::replying("a", "со второй попытки").then_fail(ErrorClass::Transient),
        );
        let gw = gateway(vec![model(spec("a", false, 1000), &a)]);
        let done = gw
            .complete(Selection::Any, |_| plain("привет"))
            .await
            .unwrap();
        assert_eq!(done.response.text, "со второй попытки");
        assert_eq!(done.attempts.len(), 2);
        assert_eq!(gw.models()[0].1.state, HealthState::Healthy);
    }

    #[tokio::test(start_paused = true)]
    async fn balance_error_disables_model_and_is_not_retried() {
        let a = Arc::new(FakeProvider::scripted("a").then_fail(ErrorClass::Balance));
        let gw = gateway(vec![model(spec("a", false, 1000), &a)]);
        let error = gw
            .complete(Selection::Any, |_| plain("привет"))
            .await
            .unwrap_err();
        assert!(matches!(&error.kind, FailureKind::AllFailed(e) if e.class == ErrorClass::Balance));
        assert_eq!(a.calls(), 1);
        let error = gw
            .complete(Selection::Any, |_| plain("привет"))
            .await
            .unwrap_err();
        assert_eq!(error.kind, FailureKind::NoneSuitable);
        assert!(
            error.to_string().contains("до перезапуска (balance)"),
            "{error}"
        );
        assert_eq!(a.calls(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn all_models_failing_is_explicit_error() {
        let a = Arc::new(FakeProvider::scripted("a").then_fail(ErrorClass::Protocol));
        let b = Arc::new(FakeProvider::scripted("b").then_fail(ErrorClass::InvalidRequest));
        let gw = gateway(vec![
            model(spec("a", false, 1000), &a),
            model(spec("b", false, 1000), &b),
        ]);
        let error = gw
            .complete(Selection::Any, |_| plain("привет"))
            .await
            .unwrap_err();
        assert!(
            matches!(&error.kind, FailureKind::AllFailed(e) if e.class == ErrorClass::InvalidRequest)
        );
        assert_eq!(error.attempts.len(), 2);
        assert!(
            error.to_string().starts_with("модель недоступна"),
            "{error}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn personal_data_never_reaches_model_without_permission() {
        let a = Arc::new(FakeProvider::replying("a", "ок"));
        let b = Arc::new(FakeProvider::replying("b", "ок"));
        let gw = gateway(vec![
            model(spec("a", false, 1000), &a),
            model(spec("b", true, 1000), &b),
        ]);
        let done = gw.complete(Selection::Any, personal_aware).await.unwrap();
        assert_eq!(done.model_id, "a");
        assert_eq!(done.sent.excluded_personal, 1);
        assert!(!a.received()[0].messages[0].content.contains("секрет"));

        // Ошибка сборки (личное для модели без разрешения) не отправляется — шлюз проверяет сам.
        let leaky = |_: &ModelSpec| Prepared {
            includes_personal: true,
            ..plain("личное: секрет владельца")
        };
        let done = gw.complete(Selection::Any, leaky).await.unwrap();
        assert_eq!(done.model_id, "b");
        assert_eq!(done.skipped[0].reason, SkipReason::PersonalNotAllowed);
        assert_eq!(a.calls(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn model_with_too_small_context_is_skipped() {
        let small = Arc::new(FakeProvider::replying("small", "ок"));
        let large = Arc::new(FakeProvider::replying("large", "ок"));
        let gw = gateway(vec![
            model(spec("small", false, 150), &small),
            model(spec("large", false, 10_000), &large),
        ]);
        let long = "а".repeat(400);
        let done = gw.complete(Selection::Any, |_| plain(&long)).await.unwrap();
        assert_eq!(done.model_id, "large");
        assert!(matches!(
            done.skipped[0].reason,
            SkipReason::ContextTooSmall {
                estimated_tokens: 204
            }
        ));
        assert_eq!(small.calls(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn only_selection_uses_single_model() {
        let a = Arc::new(FakeProvider::scripted("a").then_fail(ErrorClass::Authentication));
        let b = Arc::new(FakeProvider::replying("b", "ок"));
        let gw = gateway(vec![
            model(spec("a", false, 1000), &a),
            model(spec("b", false, 1000), &b),
        ]);
        let error = gw
            .complete(Selection::Only("a"), |_| plain("привет"))
            .await
            .unwrap_err();
        assert!(matches!(error.kind, FailureKind::AllFailed(_)));
        assert_eq!(b.calls(), 0);
        let done = gw
            .complete(Selection::Only("b"), |_| plain("привет"))
            .await
            .unwrap();
        assert_eq!(done.model_id, "b");
        let error = gw
            .complete(Selection::Only("c"), |_| plain("привет"))
            .await
            .unwrap_err();
        assert_eq!(error.kind, FailureKind::UnknownModel("c".into()));
        let empty = gateway(Vec::new());
        let error = empty
            .complete(Selection::Any, |_| plain("привет"))
            .await
            .unwrap_err();
        assert_eq!(error.kind, FailureKind::NoModels);
    }

    #[tokio::test(start_paused = true)]
    async fn after_cooldown_one_probe_then_healthy() {
        // Три сбоя подряд по сценарию, затем исправная работа.
        let a_failing = Arc::new(
            FakeProvider::replying("a", "снова работает")
                .then_fail(ErrorClass::Protocol)
                .then_fail(ErrorClass::Protocol)
                .then_fail(ErrorClass::Protocol),
        );
        let gw = gateway(vec![model(spec("a", false, 1000), &a_failing)]);
        for _ in 0..FAILURE_THRESHOLD {
            assert!(gw.complete(Selection::Any, |_| plain("x")).await.is_err());
        }
        assert_eq!(gw.models()[0].1.state, HealthState::Unavailable);
        assert!(gw.complete(Selection::Any, |_| plain("x")).await.is_err());
        assert_eq!(a_failing.calls(), 3);
        tokio::time::advance(OPEN_FOR).await;
        let done = gw.complete(Selection::Any, |_| plain("x")).await.unwrap();
        assert_eq!(done.response.text, "снова работает");
        assert_eq!(gw.models()[0].1.state, HealthState::Healthy);
    }

    /// Модель, которая не отвечает.
    struct Hanging;

    impl ModelProvider for Hanging {
        fn complete<'a>(&'a self, _request: &'a ModelRequest) -> CompletionFuture<'a> {
            Box::pin(std::future::pending())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn call_is_bounded_by_timeout() {
        let gw = Gateway::new(
            vec![RegisteredModel {
                spec: spec("slow", false, 1000),
                provider: Arc::new(Hanging),
            }],
            RetryPolicy::default(),
            Duration::from_secs(5),
        );
        let started = Instant::now();
        let error = gw
            .complete(Selection::Any, |_| plain("x"))
            .await
            .unwrap_err();
        assert!(
            matches!(&error.kind, FailureKind::AllFailed(e) if e.class == ErrorClass::Transient)
        );
        assert_eq!(error.attempts.len(), 1);
        assert!(Instant::now() - started <= Duration::from_secs(6));
    }

    #[test]
    fn token_estimate_is_conservative() {
        let request = ModelRequest {
            messages: vec![
                Message::new(Role::System, "abcd"),
                Message::new(Role::User, "абв"),
            ],
            max_output_tokens: 0,
            temperature: None,
        };
        assert_eq!(estimate_tokens(&request), 2 + 4 + 2 + 4);
    }
}
