//! Компонент ядра `ai` и обращение Авроры к модели (`AI_GATEWAY_V1.md` §1, §5, §9, §10).
//!
//! При запуске ядра реестр моделей проверяется вместе с конфигурацией, ключи загружаются из секретов
//! ([`connect`]): ошибка — код 78, к поставщикам при запуске обращений нет. Компонент держит шлюз и сообщает
//! состояние моделей.
//!
//! [`ask`] — одно обращение: загрузка идентичности и личности (с проверкой историй), поиск воспоминаний по
//! сообщению, сборка запроса (`aurora_ai::context`), шлюз, запись в журнал. Запись журнала — до возврата
//! ответа; не записано — ответа нет. Модель ничего не меняет в идентичности, личности и памяти: здесь нет
//! ни одного вызова их записи (§6).

use std::str::FromStr as _;
use std::sync::Arc;
use std::time::Instant;

use aurora_ai::context::{
    self, DEFAULT_HISTORY_BUDGET, DEFAULT_KNOWLEDGE_BUDGET, DEFAULT_MEMORY_BUDGET, Sources, Turn,
};
use aurora_ai::evaluate::{self, Flag};
use aurora_ai::journal::{self, Initiator, Meta};
use aurora_ai::{
    AiConfig, Completion, Gateway, GatewayError, HealthState, RegistryError, Selection,
};
use aurora_knowledge::KnowledgeError;
use aurora_memory::{MemoryError, WorkingMemory};
use aurora_personality::PersonalityError;
use aurora_personality::model::Element;
use aurora_storage::memory::SearchQuery;
use aurora_storage::{Database, StorageError, Uuid};
use tracing::info;

use crate::component::{BoxFuture, Component, ComponentContext, ComponentId, Health};
use crate::error::{ComponentError, ErrorCategory};
use crate::manifest::{ComponentManifest, Version};
use crate::storage::DatabaseHandle;
use crate::{knowledge, memory, personality};

/// Идентификатор компонента.
pub const COMPONENT_ID: &str = "ai";
/// Сколько воспоминаний искать для запроса (затем `assemble_context` ограничивает объём).
pub const MEMORY_RESULTS: i64 = 20;
/// Сколько утверждений искать для запроса (`KNOWLEDGE_V1.md` §9).
pub const KNOWLEDGE_RESULTS: i64 = 12;
/// Сколько записей опыта искать для запроса.
pub const EXPERIENCE_RESULTS: i64 = 5;
/// Наибольшая длина сообщения, символов.
pub const MAX_MESSAGE_CHARS: usize = 32_000;
/// Наибольшее число слов сообщения в поисковом запросе к памяти.
const MAX_QUERY_WORDS: usize = 32;
/// Слова короче — не ищутся (предлоги, частицы).
const MIN_QUERY_WORD_CHARS: usize = 3;

/// Проверяет реестр и подключает модели; ключи — из секретов, `env` — источник переменных окружения.
/// `None` — слой выключен. К поставщикам не обращается.
///
/// # Errors
/// [`RegistryError`] — недопустимый реестр, нет секрета, адаптер не создан.
pub fn connect(
    config: &AiConfig,
    env: impl Fn(&str) -> Option<String>,
) -> Result<Option<Gateway>, RegistryError> {
    let registry = config.validate()?;
    if !registry.enabled {
        return Ok(None);
    }
    let models = registry.connect(env)?;
    Ok(Some(Gateway::new(models, registry.retry, registry.timeout)))
}

/// Запрос владельца или Авроры.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ask {
    pub message: String,
    /// Прежние реплики диалога по порядку; пусто — вне диалога (`aurora ai ask`).
    pub history: Vec<Turn>,
    /// `Some` — только эта модель, без резервных (`aurora ai ask --model`).
    pub model: Option<String>,
    pub initiator: Initiator,
    pub correlation_id: Uuid,
}

/// Ответ модели, записанный в журнал.
#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    pub request_id: Uuid,
    pub completion: Completion,
    /// Стоимость по ценам реестра, миллионные доли валюты модели.
    pub cost_micro: u64,
    pub flags: Vec<Flag>,
    /// Найдено воспоминаний (до исключения личных и ограничения объёма).
    pub memories_found: usize,
}

/// Почему ответа нет.
#[derive(Debug, thiserror::Error)]
pub enum AskError {
    /// Сообщение пустое или слишком длинное. К модели не обращались, в журнал не записано.
    #[error("{0}")]
    Input(String),
    /// Идентичность или личность не загружены или не прошли проверку.
    #[error("{0}")]
    Personality(#[from] PersonalityError),
    #[error("{0}")]
    Memory(#[from] MemoryError),
    #[error("{0}")]
    Knowledge(#[from] KnowledgeError),
    /// Ответа нет; обращение записано в журнал.
    #[error("{error} (обращение {request_id} записано в журнал)")]
    Model {
        request_id: Uuid,
        error: GatewayError,
    },
    /// Журнал не записан: ответ не выдаётся (`AI_GATEWAY_V1.md` §10).
    #[error("журнал обращений не записан, ответ не выдан: {error}")]
    Journal {
        request_id: Uuid,
        error: StorageError,
    },
}

/// Поисковый запрос к памяти из сообщения: значимые слова через `or` (синтаксис `websearch_to_tsquery`).
/// Знаки препинания и операторы поиска из сообщения не попадают в запрос.
#[must_use]
pub fn memory_query(message: &str) -> Option<String> {
    let mut words: Vec<String> = Vec::new();
    for word in message.split(|c: char| !c.is_alphanumeric()) {
        let word = word.to_lowercase();
        if word.chars().count() < MIN_QUERY_WORD_CHARS || word == "or" || words.contains(&word) {
            continue;
        }
        words.push(word);
        if words.len() == MAX_QUERY_WORDS {
            break;
        }
    }
    (!words.is_empty()).then(|| words.join(" or "))
}

fn check_message(message: &str) -> Result<(), AskError> {
    if message.trim().is_empty() {
        return Err(AskError::Input("сообщение пустое".into()));
    }
    let chars = message.chars().count();
    if chars > MAX_MESSAGE_CHARS {
        return Err(AskError::Input(format!(
            "сообщение длиннее {MAX_MESSAGE_CHARS} символов ({chars})"
        )));
    }
    Ok(())
}

/// Одно обращение к модели: контекст, шлюз, журнал.
///
/// # Errors
/// [`AskError`]; при [`AskError::Model`] обращение записано в журнал, при [`AskError::Journal`] ответ не
/// выдаётся.
pub async fn ask(db: &Database, gateway: &Gateway, request: &Ask) -> Result<Answer, AskError> {
    check_message(&request.message)?;
    // Идентичность и личность — с проверкой подписанных историй: модели не передаются непроверенные данные.
    let loaded = aurora_personality::load(db).await?;
    let elements: Option<Vec<Element>> = loaded
        .personality
        .as_ref()
        .map(|p| p.profile.elements().cloned().collect());
    let (memories, facts, experience) = match memory_query(&request.message) {
        Some(text) => {
            let query = SearchQuery {
                text: Some(text.clone()),
                limit: MEMORY_RESULTS,
                ..SearchQuery::default()
            };
            let memories = aurora_memory::search(db, &query).await?;
            let facts = aurora_knowledge::facts(db, &text, KNOWLEDGE_RESULTS).await?;
            let experience =
                aurora_knowledge::applicable_experience(db, &text, EXPERIENCE_RESULTS).await?;
            (memories, facts, experience)
        }
        None => (Vec::new(), Vec::new(), Vec::new()),
    };
    // Рабочая память пуста: разговор передаётся историей диалога, в память он не записывается (ADR-0024).
    let working = WorkingMemory::default();
    let sources = Sources {
        aurora_id: loaded.identity.aurora_id,
        name: &loaded.identity.official_name,
        personality: elements.as_deref(),
        memories: &memories,
        knowledge: &facts,
        experience: &experience,
        working: &working,
        history: &request.history,
        history_budget: DEFAULT_HISTORY_BUDGET,
        message: &request.message,
        memory_budget: DEFAULT_MEMORY_BUDGET,
        knowledge_budget: DEFAULT_KNOWLEDGE_BUDGET,
    };

    let started = Instant::now();
    let selection = request
        .model
        .as_deref()
        .map_or(Selection::Any, Selection::Only);
    let result = gateway
        .complete(selection, |model| {
            context::build(&sources, model.allow_personal)
        })
        .await;
    let meta = Meta {
        request_id: Uuid::now_v7(),
        correlation_id: request.correlation_id,
        initiator: request.initiator,
        duration: started.elapsed(),
    };
    let row = match &result {
        Ok(done) => journal::completed(&meta, done),
        Err(error) => journal::failed(&meta, error),
    };
    let journal_failure = |error| AskError::Journal {
        request_id: meta.request_id,
        error,
    };
    let mut tx = db.begin().await.map_err(journal_failure)?;
    tx.intelligence()
        .insert(loaded.identity.aurora_id, &row)
        .await
        .map_err(journal_failure)?;
    tx.commit().await.map_err(journal_failure)?;
    info!(
        request_id = %meta.request_id,
        correlation_id = %meta.correlation_id,
        model = row.model_id.as_deref().unwrap_or("-"),
        outcome = %row.outcome,
        cost_micro = row.cost_micro,
        duration_ms = row.duration_ms,
        "обращение к модели записано в журнал"
    );

    match result {
        Ok(completion) => Ok(Answer {
            request_id: meta.request_id,
            cost_micro: completion.model.prices.cost_micro(&completion.usage()),
            flags: evaluate::flags(&completion.model.model, &completion.response),
            memories_found: memories.len(),
            completion,
        }),
        Err(error) => Err(AskError::Model {
            request_id: meta.request_id,
            error,
        }),
    }
}

/// Компонент интеллектуального слоя.
pub struct AiComponent {
    manifest: ComponentManifest,
    db: DatabaseHandle,
    gateway: Arc<Gateway>,
}

impl AiComponent {
    /// Создаёт компонент с подключённым шлюзом. Зависит от `personality`, `memory` и `knowledge`: модели
    /// передаются только проверенные при запуске данные.
    ///
    /// # Errors
    /// [`ComponentError`] — манифест не создан (внутренняя ошибка).
    pub fn new(gateway: Gateway, db: DatabaseHandle) -> Result<Self, ComponentError> {
        let internal =
            |e: &dyn std::fmt::Display| ComponentError::new(ErrorCategory::Internal, e.to_string());
        let id = ComponentId::new(COMPONENT_ID).map_err(|e| internal(&e))?;
        let personality = ComponentId::new(personality::COMPONENT_ID).map_err(|e| internal(&e))?;
        let memory = ComponentId::new(memory::COMPONENT_ID).map_err(|e| internal(&e))?;
        let knowledge = ComponentId::new(knowledge::COMPONENT_ID).map_err(|e| internal(&e))?;
        let version = Version::from_str(crate::VERSION).map_err(|e| internal(&e))?;
        let manifest = ComponentManifest::new(
            id,
            version,
            "Интеллектуальный слой: реестр моделей, выбор модели, сборка запроса, журнал обращений",
        )
        .map_err(|e| internal(&e))?
        .with_dependencies([personality, memory, knowledge]);
        Ok(Self {
            manifest,
            db,
            gateway: Arc::new(gateway),
        })
    }

    /// Шлюз моделей.
    #[must_use]
    pub fn gateway(&self) -> Arc<Gateway> {
        Arc::clone(&self.gateway)
    }

    /// Обращение к модели через компонент (база — после `initialize` хранилища).
    ///
    /// # Errors
    /// [`AskError`]; база недоступна — [`AskError::Journal`].
    pub async fn ask(&self, request: &Ask) -> Result<Answer, AskError> {
        let db = self.db.require().map_err(|e| AskError::Journal {
            request_id: Uuid::nil(),
            error: StorageError::Unavailable(e.to_string()),
        })?;
        ask(&db, &self.gateway, request).await
    }
}

/// Состояние компонента по состоянию моделей: недоступны все — ограниченная работа.
fn health(gateway: &Gateway) -> Health {
    let models = gateway.models();
    let down: Vec<String> = models
        .iter()
        .filter(|(_, view)| view.state == HealthState::Unavailable)
        .map(|(spec, view)| {
            let cause = view.last_error.map_or("", |c| c.as_str());
            format!("{} ({cause})", spec.id)
        })
        .collect();
    if !models.is_empty() && down.len() == models.len() {
        Health::Degraded(format!("модели недоступны: {}", down.join(", ")))
    } else {
        Health::Healthy
    }
}

impl Component for AiComponent {
    fn manifest(&self) -> &ComponentManifest {
        &self.manifest
    }

    fn initialize(
        &mut self,
        _context: ComponentContext,
    ) -> BoxFuture<'_, Result<(), ComponentError>> {
        Box::pin(async move {
            let models: Vec<String> = self
                .gateway
                .models()
                .into_iter()
                .map(|(spec, _)| spec.id)
                .collect();
            info!(models = ?models, "интеллектуальный слой подключён (без обращений к поставщикам)");
            Ok(())
        })
    }

    fn start(&mut self) -> BoxFuture<'_, Result<(), ComponentError>> {
        Box::pin(async { Ok(()) })
    }

    fn stop(&mut self) -> BoxFuture<'_, Result<(), ComponentError>> {
        Box::pin(async { Ok(()) })
    }

    fn check_health(&mut self) -> BoxFuture<'_, Result<Health, ComponentError>> {
        Box::pin(async move { Ok(health(&self.gateway)) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_query_keeps_only_words() {
        assert_eq!(
            memory_query("Что ты знаешь о моей любимой музыке? Музыке!").as_deref(),
            Some("что or знаешь or моей or любимой or музыке")
        );
        // Операторы поиска из сообщения не действуют: кавычки, минус и `or` отброшены.
        assert_eq!(
            memory_query("\"джаз\" -рок OR блюз").as_deref(),
            Some("джаз or рок or блюз")
        );
        assert_eq!(memory_query("?! да, но"), None);
        let long: String = (0..100).map(|i| format!("слово{i} ")).collect();
        assert_eq!(
            memory_query(&long).unwrap().split(" or ").count(),
            MAX_QUERY_WORDS
        );
    }

    #[test]
    fn message_is_checked_before_any_work() {
        assert!(matches!(check_message("  \n"), Err(AskError::Input(_))));
        assert!(matches!(
            check_message(&"я".repeat(MAX_MESSAGE_CHARS + 1)),
            Err(AskError::Input(_))
        ));
        assert!(check_message(&"я".repeat(MAX_MESSAGE_CHARS)).is_ok());
    }

    #[test]
    fn disabled_layer_needs_no_secrets() {
        let no_env = |_: &str| None;
        assert!(connect(&AiConfig::default(), no_env).unwrap().is_none());
    }
}
