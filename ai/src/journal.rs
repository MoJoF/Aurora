//! Запись журнала обращений (`AI_GATEWAY_V1.md` §10): итог обращения к шлюзу → строка
//! `intelligence.requests`. Текст запроса и ответа в запись не попадает. Запись делает вызывающий (компонент
//! ядра `ai`) до возврата ответа; ошибка записи — отказ.

use std::time::Duration;

use aurora_storage::intelligence::{AttemptRow, RequestRow};
use uuid::Uuid;

use crate::evaluate;
use crate::gateway::{Attempt, Completion, FailureKind, GatewayError};

/// Кто инициировал обращение.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Initiator {
    Owner,
    Aurora,
}

impl Initiator {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Aurora => "aurora",
        }
    }
}

/// Сведения об обращении, не зависящие от его исхода.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Meta {
    pub request_id: Uuid,
    pub correlation_id: Uuid,
    pub initiator: Initiator,
    /// Длительность обращения целиком.
    pub duration: Duration,
}

fn millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

fn signed(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn attempts(list: &[Attempt]) -> Vec<AttemptRow> {
    list.iter()
        .map(|a| AttemptRow {
            model_id: a.model_id.clone(),
            number: i16::try_from(a.number).unwrap_or(i16::MAX),
            error: a.error.map(|class| class.as_str().to_owned()),
            duration_ms: millis(a.duration),
        })
        .collect()
}

/// Запись об успешном обращении: токены, стоимость по ценам реестра, признаки оценки.
#[must_use]
pub fn completed(meta: &Meta, done: &Completion) -> RequestRow {
    let usage = done.response.usage;
    RequestRow {
        request_id: meta.request_id,
        correlation_id: meta.correlation_id,
        initiator: meta.initiator.as_str().to_owned(),
        model_id: Some(done.model_id.clone()),
        provider_model: Some(done.response.provider_model.clone()),
        outcome: "ok".to_owned(),
        input_cached_tokens: signed(usage.input_cached),
        input_uncached_tokens: signed(usage.input_uncached),
        output_tokens: signed(usage.output),
        reasoning_tokens: signed(usage.reasoning.min(usage.output)),
        cost_micro: signed(done.model.prices.cost_micro(&usage)),
        currency: Some(done.model.prices.currency.clone()),
        duration_ms: millis(meta.duration),
        flags: evaluate::flags(&done.model.model, &done.response)
            .into_iter()
            .map(|f| f.as_str().to_owned())
            .collect(),
        excluded_personal: i32::try_from(done.sent.excluded_personal).unwrap_or(i32::MAX),
        attempts: attempts(&done.attempts),
    }
}

/// Запись о неудачном обращении. Сведений о токенах у неудачных попыток нет: стоимость записывается 0
/// (поставщик может списать за прерванный по времени ответ — тогда журнал занижает; сверка — по балансу).
#[must_use]
pub fn failed(meta: &Meta, error: &GatewayError) -> RequestRow {
    let outcome = match &error.kind {
        FailureKind::AllFailed(last) => last.class.as_str(),
        FailureKind::NoModels | FailureKind::UnknownModel(_) | FailureKind::NoneSuitable => {
            "no_model"
        }
    };
    RequestRow {
        request_id: meta.request_id,
        correlation_id: meta.correlation_id,
        initiator: meta.initiator.as_str().to_owned(),
        model_id: error.attempts.last().map(|a| a.model_id.clone()),
        provider_model: None,
        outcome: outcome.to_owned(),
        input_cached_tokens: 0,
        input_uncached_tokens: 0,
        output_tokens: 0,
        reasoning_tokens: 0,
        cost_micro: 0,
        currency: None,
        duration_ms: millis(meta.duration),
        flags: Vec::new(),
        excluded_personal: i32::try_from(error.excluded_personal).unwrap_or(i32::MAX),
        attempts: attempts(&error.attempts),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::fake::FakeProvider;
    use crate::gateway::{Gateway, Prepared, Selection};
    use crate::provider::{
        ErrorClass, FinishReason, Message, ModelRequest, ModelResponse, Role, Usage,
    };
    use crate::registry::{AiConfig, RegisteredModel};
    use crate::retry::RetryPolicy;

    fn meta() -> Meta {
        Meta {
            request_id: Uuid::now_v7(),
            correlation_id: Uuid::now_v7(),
            initiator: Initiator::Owner,
            duration: Duration::from_millis(1234),
        }
    }

    fn registry(models: Vec<Arc<FakeProvider>>) -> Gateway {
        let config: AiConfig = toml::from_str(
            r#"
enabled = true
[[models]]
id = "a"
provider = "openai-compatible"
base_url = "https://a.invalid"
model = "model-a"
api_key_secret = "A"
context_tokens = 100000
max_output_tokens = 1000
price_currency = "USD"
price_input_per_mtok = "0.30"
price_input_cached_per_mtok = "0.006"
price_output_per_mtok = "1.20"
[[models]]
id = "b"
provider = "openai-compatible"
base_url = "https://b.invalid"
model = "model-b"
api_key_secret = "B"
context_tokens = 100000
max_output_tokens = 1000
price_currency = "USD"
price_input_per_mtok = "1"
price_input_cached_per_mtok = "1"
price_output_per_mtok = "1"
"#,
        )
        .unwrap();
        let specs = config.validate().unwrap().models;
        Gateway::new(
            specs
                .into_iter()
                .zip(models)
                .map(|(spec, provider)| RegisteredModel {
                    spec,
                    provider: provider as Arc<dyn crate::provider::ModelProvider>,
                })
                .collect(),
            RetryPolicy::default(),
            Duration::from_secs(120),
        )
    }

    fn request(_: &crate::registry::ModelSpec) -> Prepared {
        Prepared {
            request: ModelRequest {
                messages: vec![Message::new(Role::User, "секретный текст запроса")],
                max_output_tokens: 0,
                temperature: None,
            },
            includes_personal: false,
            excluded_personal: 2,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn completed_request_has_cost_flags_and_attempts_without_text() {
        let answer = ModelResponse {
            text: "секретный текст ответа".into(),
            finish: FinishReason::Length,
            provider_model: "model-b".into(),
            usage: Usage {
                input_cached: 1_000,
                input_uncached: 2_000,
                output: 3_000,
                reasoning: 500,
            },
        };
        let a = Arc::new(FakeProvider::scripted("model-a").then_fail(ErrorClass::Balance));
        let b = Arc::new(FakeProvider::scripted("model-b").then(Ok(answer)));
        let gateway = registry(vec![a, b]);
        let done = gateway.complete(Selection::Any, request).await.unwrap();
        let row = completed(&meta(), &done);
        assert_eq!(row.outcome, "ok");
        assert_eq!(row.model_id.as_deref(), Some("b"));
        assert_eq!(row.provider_model.as_deref(), Some("model-b"));
        // Цены b — 1 $ за миллион токенов любого вида: 6000 токенов = 0,006 $ = 6000 миллионных.
        assert_eq!(row.cost_micro, 6_000);
        assert_eq!(row.currency.as_deref(), Some("USD"));
        assert_eq!(row.flags, ["length"]);
        assert_eq!(row.excluded_personal, 2);
        assert_eq!(row.duration_ms, 1234);
        assert_eq!(row.reasoning_tokens, 500);
        let tried: Vec<_> = row
            .attempts
            .iter()
            .map(|t| (t.model_id.as_str(), t.number, t.error.as_deref()))
            .collect();
        assert_eq!(tried, [("a", 1, Some("balance")), ("b", 1, None)]);
        let debug = format!("{row:?}");
        assert!(!debug.contains("секретный текст"), "{debug}");
    }

    #[tokio::test(start_paused = true)]
    async fn failed_request_records_last_error_and_no_cost() {
        let a = Arc::new(FakeProvider::scripted("model-a").then_fail(ErrorClass::Authentication));
        let b = Arc::new(FakeProvider::scripted("model-b").then_fail(ErrorClass::Balance));
        let gateway = registry(vec![a, b]);
        let error = gateway.complete(Selection::Any, request).await.unwrap_err();
        let row = failed(&meta(), &error);
        assert_eq!(row.outcome, "balance");
        assert_eq!(row.model_id.as_deref(), Some("b"));
        assert_eq!(row.provider_model, None);
        assert_eq!(row.cost_micro, 0);
        assert_eq!(row.attempts.len(), 2);
        assert_eq!(row.excluded_personal, 2);

        // Обе модели отключены до перезапуска: обращений нет, исход no_model.
        let error = gateway.complete(Selection::Any, request).await.unwrap_err();
        let row = failed(&meta(), &error);
        assert_eq!(row.outcome, "no_model");
        assert!(row.attempts.is_empty());
        assert_eq!(row.model_id, None);
    }
}
