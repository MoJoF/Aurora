//! Компонент ядра `storage`: подключение к PostgreSQL (`STORAGE_V1.md` §9, `IDENTITY_V1.md` §9).
//!
//! - `initialize` — подключение с повтором и сверка схемы со встроенными миграциями; при несовпадении
//!   запуск отклоняется (миграции применяет только владелец). Подключение передаётся зависимым
//!   компонентам через [`DatabaseHandle`];
//! - `check_health` — запрос к базе; недоступность базы — сбой проверки;
//! - `stop` — закрытие соединений.
//!
//! Экземпляр ядра регистрирует компонент `identity` (ADR-0016): экземпляр представляет идентичность.

use std::str::FromStr as _;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aurora_secret::Secret;
use aurora_storage::system::{InstanceEnvironment, NodeName};
use aurora_storage::{ConnectOptions, Database, StorageError, schema};
use tracing::info;

use crate::component::{BoxFuture, Component, ComponentContext, ComponentId, Health};
use crate::config::{ConfigError, CoreConfig, Environment};
use crate::error::{ComponentError, ErrorCategory};
use crate::manifest::{ComponentManifest, Version};

/// Секрет с паролем роли ядра в базе.
pub const ENV_DB_PASSWORD: &str = "AURORA_DB_PASSWORD";
/// Идентификатор компонента.
pub const COMPONENT_ID: &str = "storage";
/// Узел, если guardian не передал `AURORA_NODE` (разработка без guardian).
pub const DEFAULT_NODE: &str = "local";

/// Параметры компонента, проверенные при запуске.
#[derive(Debug, Clone)]
pub struct StorageSettings {
    options: ConnectOptions,
    connect_timeout: Duration,
    environment: InstanceEnvironment,
    node: NodeName,
}

impl StorageSettings {
    /// Параметры подключения.
    #[must_use]
    pub fn options(&self) -> &ConnectOptions {
        &self.options
    }

    /// Срок попыток подключения.
    #[must_use]
    pub fn connect_timeout(&self) -> Duration {
        self.connect_timeout
    }

    /// Окружение экземпляра.
    #[must_use]
    pub fn environment(&self) -> InstanceEnvironment {
        self.environment
    }

    /// Узел экземпляра.
    #[must_use]
    pub fn node(&self) -> &NodeName {
        &self.node
    }

    /// Параметры, заданные напрямую (испытания и инструменты).
    #[must_use]
    pub fn new(
        options: ConnectOptions,
        connect_timeout: Duration,
        environment: InstanceEnvironment,
        node: NodeName,
    ) -> Self {
        Self {
            options,
            connect_timeout,
            environment,
            node,
        }
    }

    /// Параметры из конфигурации; `None` — база отключена (`database.enabled = false`).
    ///
    /// # Errors
    /// [`ConfigError::Invalid`] — недопустимое имя узла или неполная секция.
    pub fn from_config(config: &CoreConfig, node: &str) -> Result<Option<Self>, ConfigError> {
        let db = &config.database;
        if !db.enabled {
            return Ok(None);
        }
        let required = |field: &'static str, value: &Option<String>| {
            value.clone().ok_or(ConfigError::Invalid {
                field,
                reason: "не задан".into(),
            })
        };
        let node = NodeName::new(node).map_err(|e| ConfigError::Invalid {
            field: "AURORA_NODE",
            reason: e.to_string(),
        })?;
        Ok(Some(Self {
            options: ConnectOptions {
                host: required("database.host", &db.host)?,
                port: db.port,
                database: required("database.name", &db.name)?,
                user: required("database.user", &db.user)?,
                max_connections: db.max_connections,
                acquire_timeout: Duration::from_secs(db.statement_timeout_secs),
                statement_timeout: Duration::from_secs(db.statement_timeout_secs),
                application_name: format!("aurora-core/{}", crate::VERSION),
            },
            connect_timeout: Duration::from_secs(db.connect_timeout_secs),
            environment: match config.environment {
                Environment::Development => InstanceEnvironment::Development,
                Environment::Test => InstanceEnvironment::Test,
                Environment::Staging => InstanceEnvironment::Staging,
                Environment::Production => InstanceEnvironment::Production,
            },
            node,
        }))
    }
}

/// Подключение к базе, общее для компонента `storage` и зависящих от него компонентов.
///
/// Заполняется в `storage.initialize` и очищается в `storage.stop`. Зависимые компоненты запускаются
/// после `storage` и останавливаются раньше него (порядок зависимостей), поэтому видят подключение
/// на всём своём жизненном цикле.
#[derive(Debug, Clone, Default)]
pub struct DatabaseHandle(Arc<Mutex<Option<Database>>>);

impl DatabaseHandle {
    /// Текущее подключение; `None` — `storage` не инициализирован или остановлен.
    #[must_use]
    pub fn get(&self) -> Option<Database> {
        self.0.lock().ok().and_then(|slot| slot.clone())
    }

    fn set(&self, db: Option<Database>) -> Option<Database> {
        match self.0.lock() {
            Ok(mut slot) => std::mem::replace(&mut *slot, db),
            // Отравление возможно только при панике другого владельца; подключение тогда не передаётся.
            Err(_) => db,
        }
    }

    /// Подключение для зависимого компонента.
    ///
    /// # Errors
    /// [`ComponentError`] категории `Internal` — подключения нет (нарушен порядок запуска).
    pub fn require(&self) -> Result<Database, ComponentError> {
        self.get().ok_or_else(|| {
            ComponentError::new(ErrorCategory::Internal, "база данных не подключена")
        })
    }
}

/// Компонент хранения.
pub struct StorageComponent {
    manifest: ComponentManifest,
    settings: StorageSettings,
    password: Secret,
    handle: DatabaseHandle,
}

impl StorageComponent {
    /// Создаёт компонент.
    ///
    /// # Errors
    /// [`ComponentError`] — манифест не создан (внутренняя ошибка).
    pub fn new(settings: StorageSettings, password: Secret) -> Result<Self, ComponentError> {
        let internal =
            |e: &dyn std::fmt::Display| ComponentError::new(ErrorCategory::Internal, e.to_string());
        let id = ComponentId::new(COMPONENT_ID).map_err(|e| internal(&e))?;
        let version = Version::from_str(crate::VERSION).map_err(|e| internal(&e))?;
        let manifest = ComponentManifest::new(
            id,
            version,
            "Подключение к PostgreSQL и учёт экземпляра ядра",
        )
        .map_err(|e| internal(&e))?;
        Ok(Self {
            manifest,
            settings,
            password,
            handle: DatabaseHandle::default(),
        })
    }

    /// Подключение для зависимых компонентов.
    #[must_use]
    pub fn handle(&self) -> DatabaseHandle {
        self.handle.clone()
    }
}

/// Категория ошибки ядра для ошибки хранения: определяет реакцию Error Handler (ADR-0010).
pub(crate) fn component_error(error: &StorageError) -> ComponentError {
    let category = match error {
        e if e.is_transient() => ErrorCategory::Storage,
        // Схему исправляет владелец (`aurora-backup migrate`): перезапуск бесполезен.
        StorageError::Schema(_) => ErrorCategory::Configuration,
        StorageError::Permission(_) => ErrorCategory::Permission,
        StorageError::Validation(_) => ErrorCategory::InvalidInput,
        _ => ErrorCategory::Internal,
    };
    ComponentError::new(category, error.to_string())
}

impl Component for StorageComponent {
    fn manifest(&self) -> &ComponentManifest {
        &self.manifest
    }

    fn initialize(
        &mut self,
        _context: ComponentContext,
    ) -> BoxFuture<'_, Result<(), ComponentError>> {
        Box::pin(async move {
            let db = Database::connect_with_retry(
                &self.settings.options,
                self.password.expose(),
                self.settings.connect_timeout,
            )
            .await
            .map_err(|e| component_error(&e))?;
            match schema::verify(&db).await {
                Ok(version) => {
                    info!(schema_version = version, host = %self.settings.options.host, "база данных подключена");
                    if let Some(previous) = self.handle.set(Some(db)) {
                        previous.close().await;
                    }
                    Ok(())
                }
                Err(e) => {
                    db.close().await;
                    Err(component_error(&e))
                }
            }
        })
    }

    fn start(&mut self) -> BoxFuture<'_, Result<(), ComponentError>> {
        Box::pin(async { Ok(()) })
    }

    fn stop(&mut self) -> BoxFuture<'_, Result<(), ComponentError>> {
        Box::pin(async move {
            if let Some(db) = self.handle.set(None) {
                db.close().await;
            }
            Ok(())
        })
    }

    fn check_health(&mut self) -> BoxFuture<'_, Result<Health, ComponentError>> {
        Box::pin(async move {
            self.handle
                .require()?
                .ping()
                .await
                .map_err(|e| component_error(&e))?;
            Ok(Health::Healthy)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_categories_drive_recovery() {
        let c = |e: StorageError| component_error(&e).category();
        assert_eq!(
            c(StorageError::Unavailable(String::new())),
            ErrorCategory::Storage
        );
        assert_eq!(
            c(StorageError::Schema(
                aurora_storage::SchemaError::NotInitialized
            )),
            ErrorCategory::Configuration
        );
        assert_eq!(
            c(StorageError::Permission(String::new())),
            ErrorCategory::Permission
        );
        assert_eq!(
            c(StorageError::Conflict(String::new())),
            ErrorCategory::Internal
        );
    }
}
