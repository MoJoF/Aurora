//! Реестр моделей — секция `[ai]` конфигурации ядра (`AI_GATEWAY_V1.md` §3, ADR-0023).
//!
//! Порядок моделей — порядок выбора: первая основная, следующие резервные. Проверки выполняются при запуске:
//! ошибка реестра — ошибка конфигурации (код 78). Ключи API берутся из секретов (`aurora-secret`), в
//! конфигурации — только имя секрета.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;

use crate::openai_compat::{AdapterError, OpenAiCompatConfig, OpenAiCompatible};
use crate::provider::ModelProvider;
use crate::retry::RetryPolicy;

const DEFAULT_MAX_ATTEMPTS: u32 = 3;
const DEFAULT_TIMEOUT_SECS: u64 = 120;
const MAX_ATTEMPTS_LIMIT: u32 = 10;
const MAX_TIMEOUT_SECS: u64 = 600;
const MAX_ID_LEN: usize = 64;

/// Секция `[ai]`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiConfig {
    /// Включён ли интеллектуальный слой. Выключенный не требует ни моделей, ни ключей.
    pub enabled: bool,
    /// Попыток к одной модели при временных сбоях (`AI_GATEWAY_V1.md` §2).
    #[serde(default = "default_max_attempts")]
    pub max_attempts: u32,
    /// Срок обращения к одной модели, включая повторы, секунды.
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
    /// Модели в порядке выбора.
    #[serde(default)]
    pub models: Vec<ModelConfig>,
}

impl Default for AiConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_attempts: DEFAULT_MAX_ATTEMPTS,
            timeout_secs: DEFAULT_TIMEOUT_SECS,
            models: Vec::new(),
        }
    }
}

fn default_max_attempts() -> u32 {
    DEFAULT_MAX_ATTEMPTS
}

fn default_timeout_secs() -> u64 {
    DEFAULT_TIMEOUT_SECS
}

/// Адаптер поставщика.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum ProviderKind {
    /// OpenAI-совместимый API (DeepSeek; локальные серверы llama.cpp, Ollama, vLLM).
    #[serde(rename = "openai-compatible")]
    OpenAiCompatible,
}

impl ProviderKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenAiCompatible => "openai-compatible",
        }
    }
}

/// Модель в конфигурации (`[[ai.models]]`).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelConfig {
    /// Идентификатор в реестре Авроры.
    pub id: String,
    pub provider: ProviderKind,
    pub base_url: String,
    /// Имя модели у поставщика.
    pub model: String,
    /// Имя секрета с ключом API (не сам ключ). Для локальной модели необязательно.
    #[serde(default)]
    pub api_key_secret: Option<String>,
    /// Локальный сервер модели: допускается `http://`, ключ не обязателен.
    #[serde(default)]
    pub local: bool,
    /// Размер контекста модели, токенов.
    pub context_tokens: u64,
    /// Предел длины ответа по умолчанию, токенов.
    pub max_output_tokens: u32,
    /// Температура по умолчанию; не задана — значение поставщика.
    #[serde(default)]
    pub temperature: Option<f32>,
    /// Режим рассуждения поставщика; не задан — поле не передаётся.
    #[serde(default)]
    pub thinking: Option<bool>,
    /// Можно ли передавать модели личные воспоминания (ADR-0022: по умолчанию нельзя).
    #[serde(default)]
    pub allow_personal: bool,
    pub price_currency: String,
    /// Цены за миллион токенов — десятичные строки, по пиковому тарифу.
    pub price_input_per_mtok: String,
    pub price_input_cached_per_mtok: String,
    pub price_output_per_mtok: String,
}

/// Цены модели в миллионных долях единицы валюты за миллион токенов.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prices {
    pub currency: String,
    pub input_micro_per_mtok: u64,
    pub input_cached_micro_per_mtok: u64,
    pub output_micro_per_mtok: u64,
}

impl Prices {
    /// Стоимость обращения в миллионных долях единицы валюты, с округлением вверх (оценка сверху,
    /// `AI_GATEWAY_V1.md` §10). Токены рассуждения входят в выходные.
    #[must_use]
    pub fn cost_micro(&self, usage: &crate::provider::Usage) -> u64 {
        let total = u128::from(usage.input_cached) * u128::from(self.input_cached_micro_per_mtok)
            + u128::from(usage.input_uncached) * u128::from(self.input_micro_per_mtok)
            + u128::from(usage.output) * u128::from(self.output_micro_per_mtok);
        u64::try_from(total.div_ceil(1_000_000)).unwrap_or(u64::MAX)
    }
}

/// Проверенные сведения о модели, нужные маршрутизации, сборке запроса и учёту расходов.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelSpec {
    pub id: String,
    pub provider: ProviderKind,
    /// Имя модели у поставщика.
    pub model: String,
    pub base_url: String,
    pub local: bool,
    pub api_key_secret: Option<String>,
    pub context_tokens: u64,
    pub max_output_tokens: u32,
    pub temperature: Option<f32>,
    pub thinking: Option<bool>,
    pub allow_personal: bool,
    pub prices: Prices,
}

/// Проверенный реестр без подключений к поставщикам.
#[derive(Debug, Clone, PartialEq)]
pub struct Registry {
    pub enabled: bool,
    pub retry: RetryPolicy,
    /// Срок обращения к одной модели, включая повторы.
    pub timeout: Duration,
    pub models: Vec<ModelSpec>,
}

/// Модель реестра с подключённым адаптером.
#[derive(Clone)]
pub struct RegisteredModel {
    pub spec: ModelSpec,
    pub provider: Arc<dyn ModelProvider>,
}

impl std::fmt::Debug for RegisteredModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegisteredModel")
            .field("spec", &self.spec)
            .finish_non_exhaustive()
    }
}

/// Ошибка реестра. Значения секретов в неё не попадают.
#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    #[error("[ai]: {0}")]
    Settings(String),
    #[error("[ai] модель {id:?}: {reason}")]
    Model { id: String, reason: String },
    #[error("[ai] модель {id:?}: {source}")]
    Secret {
        id: String,
        #[source]
        source: aurora_secret::SecretError,
    },
    #[error("[ai] модель {id:?}: {source}")]
    Adapter {
        id: String,
        #[source]
        source: AdapterError,
    },
}

fn model_error(id: &str, reason: impl Into<String>) -> RegistryError {
    RegistryError::Model {
        id: id.to_owned(),
        reason: reason.into(),
    }
}

impl AiConfig {
    /// Проверяет секцию и возвращает реестр. Ключи не загружаются.
    ///
    /// # Errors
    /// [`RegistryError`] — недопустимые значения, повтор `id`, `http://` без `local = true`, нет имени секрета у
    /// внешней модели, включённый слой без моделей.
    pub fn validate(&self) -> Result<Registry, RegistryError> {
        if !(1..=MAX_ATTEMPTS_LIMIT).contains(&self.max_attempts) {
            return Err(RegistryError::Settings(format!(
                "max_attempts должно быть от 1 до {MAX_ATTEMPTS_LIMIT}"
            )));
        }
        if !(1..=MAX_TIMEOUT_SECS).contains(&self.timeout_secs) {
            return Err(RegistryError::Settings(format!(
                "timeout_secs должно быть от 1 до {MAX_TIMEOUT_SECS}"
            )));
        }
        if self.enabled && self.models.is_empty() {
            return Err(RegistryError::Settings(
                "enabled = true, но не задано ни одной модели ([[ai.models]])".into(),
            ));
        }
        let mut seen = HashSet::new();
        let mut models = Vec::with_capacity(self.models.len());
        for model in &self.models {
            let spec = model.validate()?;
            if !seen.insert(spec.id.clone()) {
                return Err(model_error(&spec.id, "id повторяется"));
            }
            models.push(spec);
        }
        Ok(Registry {
            enabled: self.enabled,
            retry: RetryPolicy {
                max_attempts: self.max_attempts,
                ..RetryPolicy::default()
            },
            timeout: Duration::from_secs(self.timeout_secs),
            models,
        })
    }
}

impl ModelConfig {
    fn validate(&self) -> Result<ModelSpec, RegistryError> {
        let id = self.id.as_str();
        if id.is_empty()
            || id.len() > MAX_ID_LEN
            || !id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
        {
            return Err(model_error(
                id,
                format!(
                    "id — от 1 до {MAX_ID_LEN} символов: строчные латинские буквы, цифры, '.', '_', '-'"
                ),
            ));
        }
        let url = self.base_url.trim();
        if url.starts_with("http://") {
            if !self.local {
                return Err(model_error(
                    id,
                    "http:// без TLS допускается только у локальной модели (local = true)",
                ));
            }
        } else if !url.starts_with("https://") {
            return Err(model_error(id, "base_url должен начинаться с https://"));
        }
        if self.model.trim().is_empty() {
            return Err(model_error(id, "model пуст"));
        }
        match &self.api_key_secret {
            Some(name) if !is_secret_name(name) => {
                return Err(model_error(
                    id,
                    "api_key_secret — имя секрета: прописные латинские буквы, цифры и '_' (не сам ключ)",
                ));
            }
            None if !self.local => {
                return Err(model_error(id, "не задан api_key_secret"));
            }
            _ => {}
        }
        if self.context_tokens == 0 {
            return Err(model_error(id, "context_tokens должно быть больше 0"));
        }
        if self.max_output_tokens == 0 || u64::from(self.max_output_tokens) >= self.context_tokens {
            return Err(model_error(
                id,
                "max_output_tokens должно быть больше 0 и меньше context_tokens",
            ));
        }
        if let Some(t) = self.temperature
            && !(t.is_finite() && (0.0..=2.0).contains(&t))
        {
            return Err(model_error(id, "temperature должна быть от 0 до 2"));
        }
        let currency = self.price_currency.as_str();
        if currency.len() != 3 || !currency.bytes().all(|b| b.is_ascii_uppercase()) {
            return Err(model_error(
                id,
                "price_currency — код валюты из трёх прописных букв (USD)",
            ));
        }
        let price = |field: &str, value: &str| {
            parse_micro(value).ok_or_else(|| {
                model_error(
                    id,
                    format!("{field} — десятичное число не больше 6 знаков после точки, например \"0.30\""),
                )
            })
        };
        Ok(ModelSpec {
            id: id.to_owned(),
            provider: self.provider,
            model: self.model.trim().to_owned(),
            base_url: url.to_owned(),
            local: self.local,
            api_key_secret: self.api_key_secret.clone(),
            context_tokens: self.context_tokens,
            max_output_tokens: self.max_output_tokens,
            temperature: self.temperature,
            thinking: self.thinking,
            allow_personal: self.allow_personal,
            prices: Prices {
                currency: currency.to_owned(),
                input_micro_per_mtok: price("price_input_per_mtok", &self.price_input_per_mtok)?,
                input_cached_micro_per_mtok: price(
                    "price_input_cached_per_mtok",
                    &self.price_input_cached_per_mtok,
                )?,
                output_micro_per_mtok: price("price_output_per_mtok", &self.price_output_per_mtok)?,
            },
        })
    }
}

impl Registry {
    /// Подключает адаптеры; ключи — из секретов, `env` — источник переменных окружения.
    /// К поставщикам не обращается (запуск не стоит денег и не зависит от сети, `AI_GATEWAY_V1.md` §4).
    ///
    /// # Errors
    /// [`RegistryError`] — секрет не загружен или адаптер не создан.
    pub fn connect(
        &self,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Vec<RegisteredModel>, RegistryError> {
        self.models
            .iter()
            .map(|spec| {
                let api_key = match &spec.api_key_secret {
                    Some(name) => Some(aurora_secret::load(name, &env).map_err(|source| {
                        RegistryError::Secret {
                            id: spec.id.clone(),
                            source,
                        }
                    })?),
                    None => None,
                };
                let provider: Arc<dyn ModelProvider> = match spec.provider {
                    ProviderKind::OpenAiCompatible => Arc::new(
                        OpenAiCompatible::new(OpenAiCompatConfig {
                            base_url: spec.base_url.clone(),
                            model: spec.model.clone(),
                            api_key,
                            local: spec.local,
                            thinking: spec.thinking,
                            timeout: self.timeout,
                        })
                        .map_err(|source| RegistryError::Adapter {
                            id: spec.id.clone(),
                            source,
                        })?,
                    ),
                };
                Ok(RegisteredModel {
                    spec: spec.clone(),
                    provider,
                })
            })
            .collect()
    }
}

fn is_secret_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

/// Десятичная строка → миллионные доли (`"0.30"` → `300_000`). Без знака, экспоненты и более 6 знаков после точки.
#[must_use]
pub fn parse_micro(value: &str) -> Option<u64> {
    let (whole, fraction) = match value.split_once('.') {
        Some((whole, fraction)) => (whole, fraction),
        None => (value, ""),
    };
    if whole.is_empty()
        || fraction.len() > 6
        || (value.contains('.') && fraction.is_empty())
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || !fraction.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let whole: u64 = whole.parse().ok()?;
    let mut micro: u64 = 0;
    for (position, digit) in fraction.bytes().enumerate() {
        let exponent = 5u32.checked_sub(u32::try_from(position).ok()?)?;
        micro += u64::from(digit - b'0') * 10u64.pow(exponent);
    }
    whole.checked_mul(1_000_000)?.checked_add(micro)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEEPSEEK: &str = r#"
enabled = true

[[models]]
id = "deepseek-flash"
provider = "openai-compatible"
base_url = "https://api.deepseek.com"
model = "deepseek-flash"
api_key_secret = "AURORA_DEEPSEEK_API_KEY"
context_tokens = 1_000_000
max_output_tokens = 4096
thinking = false
allow_personal = false
price_currency = "USD"
price_input_per_mtok = "0.30"
price_input_cached_per_mtok = "0.006"
price_output_per_mtok = "1.20"
"#;

    const LOCAL: &str = r#"
[[models]]
id = "local-qwen"
provider = "openai-compatible"
base_url = "http://ollama:11434/v1"
model = "qwen3:8b"
local = true
context_tokens = 32768
max_output_tokens = 2048
price_currency = "USD"
price_input_per_mtok = "0"
price_input_cached_per_mtok = "0"
price_output_per_mtok = "0"
"#;

    fn parse(text: &str) -> AiConfig {
        toml::from_str(text).unwrap()
    }

    fn reason(text: &str) -> String {
        parse(text).validate().unwrap_err().to_string()
    }

    #[test]
    fn spec_example_is_valid() {
        let registry = parse(DEEPSEEK).validate().unwrap();
        assert!(registry.enabled);
        assert_eq!(registry.retry.max_attempts, 3);
        assert_eq!(registry.timeout, Duration::from_secs(120));
        let spec = &registry.models[0];
        assert_eq!(spec.id, "deepseek-flash");
        assert_eq!(spec.thinking, Some(false));
        assert!(!spec.allow_personal);
        assert_eq!(
            spec.prices,
            Prices {
                currency: "USD".into(),
                input_micro_per_mtok: 300_000,
                input_cached_micro_per_mtok: 6_000,
                output_micro_per_mtok: 1_200_000,
            }
        );
    }

    #[test]
    fn order_is_preserved_and_local_needs_no_key() {
        let registry = parse(&format!("{DEEPSEEK}{LOCAL}")).validate().unwrap();
        let ids: Vec<_> = registry.models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["deepseek-flash", "local-qwen"]);
        assert_eq!(registry.models[1].api_key_secret, None);
    }

    #[test]
    fn disabled_without_models_is_valid() {
        let registry = parse("enabled = false").validate().unwrap();
        assert!(!registry.enabled);
        assert!(registry.models.is_empty());
        assert!(reason("enabled = true").contains("ни одной модели"));
    }

    #[test]
    fn unknown_fields_are_rejected() {
        assert!(toml::from_str::<AiConfig>("enabled = false\nlimit = 5").is_err());
        let text = DEEPSEEK.replace("thinking = false", "api_key = \"sk-x\"");
        assert!(toml::from_str::<AiConfig>(&text).is_err());
    }

    #[test]
    fn invalid_models_are_rejected() {
        let cases = [
            (format!("{DEEPSEEK}{}", &DEEPSEEK[16..]), "повторяется"),
            (
                DEEPSEEK.replace("https://api.deepseek.com", "http://api.deepseek.com"),
                "local = true",
            ),
            (
                DEEPSEEK.replace("https://api.deepseek.com", "ftp://x"),
                "https://",
            ),
            (
                DEEPSEEK.replace("api_key_secret = \"AURORA_DEEPSEEK_API_KEY\"\n", ""),
                "api_key_secret",
            ),
            (
                DEEPSEEK.replace("AURORA_DEEPSEEK_API_KEY", "sk-123abc"),
                "имя секрета",
            ),
            (
                DEEPSEEK.replace("id = \"deepseek-flash\"", "id = \"Deep Seek\""),
                "id",
            ),
            (
                DEEPSEEK.replace("max_output_tokens = 4096", "max_output_tokens = 0"),
                "max_output_tokens",
            ),
            (
                DEEPSEEK.replace("context_tokens = 1_000_000", "context_tokens = 1000"),
                "max_output_tokens",
            ),
            (DEEPSEEK.replace("\"USD\"", "\"usd\""), "price_currency"),
            (
                DEEPSEEK.replace("\"0.30\"", "\"-1\""),
                "price_input_per_mtok",
            ),
            (
                DEEPSEEK.replace("\"1.20\"", "\"1.2345678\""),
                "price_output_per_mtok",
            ),
            (
                DEEPSEEK.replace("thinking = false", "temperature = 3.0"),
                "temperature",
            ),
        ];
        for (text, expected) in cases {
            let message = reason(&text);
            assert!(message.contains(expected), "{expected}: {message}");
        }
    }

    #[test]
    fn invalid_settings_are_rejected() {
        assert!(reason(&format!("max_attempts = 0\n{DEEPSEEK}")).contains("max_attempts"));
        assert!(reason(&format!("timeout_secs = 0\n{DEEPSEEK}")).contains("timeout_secs"));
    }

    #[test]
    fn decimal_prices_parse_exactly() {
        assert_eq!(parse_micro("0"), Some(0));
        assert_eq!(parse_micro("0.30"), Some(300_000));
        assert_eq!(parse_micro("0.006"), Some(6_000));
        assert_eq!(parse_micro("1.2"), Some(1_200_000));
        assert_eq!(parse_micro("15"), Some(15_000_000));
        assert_eq!(parse_micro("0.000001"), Some(1));
        for bad in [
            "",
            ".5",
            "5.",
            "1.0000001",
            "-1",
            "+1",
            "1e3",
            "1,5",
            " 1",
            "0x10",
        ] {
            assert_eq!(parse_micro(bad), None, "{bad:?}");
        }
        assert_eq!(parse_micro("99999999999999999999"), None);
    }

    #[test]
    fn connect_loads_secret_without_network() {
        let registry = parse(&format!("{DEEPSEEK}{LOCAL}")).validate().unwrap();
        let models = registry
            .connect(|name| (name == "AURORA_DEEPSEEK_API_KEY").then(|| "test-key".to_owned()))
            .unwrap();
        assert_eq!(models.len(), 2);
        let debug = format!("{models:?}");
        assert!(!debug.contains("test-key"), "{debug}");
    }

    #[test]
    fn connect_fails_without_secret() {
        let registry = parse(DEEPSEEK).validate().unwrap();
        let error = registry.connect(|_| None).unwrap_err().to_string();
        assert!(error.contains("deepseek-flash"), "{error}");
        assert!(error.contains("AURORA_DEEPSEEK_API_KEY"), "{error}");
    }
}

#[cfg(test)]
mod cost_tests {
    use super::*;
    use crate::provider::Usage;

    fn deepseek() -> Prices {
        Prices {
            currency: "USD".into(),
            input_micro_per_mtok: 300_000,
            input_cached_micro_per_mtok: 6_000,
            output_micro_per_mtok: 1_200_000,
        }
    }

    #[test]
    fn cost_is_exact_and_rounded_up() {
        let usage = Usage {
            input_cached: 1_000_000,
            input_uncached: 1_000_000,
            output: 1_000_000,
            reasoning: 0,
        };
        // 0,006 + 0,30 + 1,20 = 1,506 $.
        assert_eq!(deepseek().cost_micro(&usage), 1_506_000);
        let small = Usage {
            input_cached: 0,
            input_uncached: 1,
            output: 0,
            reasoning: 0,
        };
        // 0,3 миллионной — округляется вверх до 1.
        assert_eq!(deepseek().cost_micro(&small), 1);
        assert_eq!(deepseek().cost_micro(&Usage::default()), 0);
        let huge = Usage {
            input_cached: u64::MAX,
            input_uncached: u64::MAX,
            output: u64::MAX,
            reasoning: 0,
        };
        assert_eq!(deepseek().cost_micro(&huge), u64::MAX);
    }
}
