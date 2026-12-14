//! Точка входа процесса `aurora`.
//!
//! Последовательность: окружение (`AURORA_ENV`) → конфигурация → журналирование →
//! асинхронная среда → аудит и административный канал → запуск компонентов → ожидание сигнала
//! остановки → штатная остановка.
//!
//! Коды выхода: 0 — штатное завершение, 78 — ошибка конфигурации, 70 — прочие ошибки.
//!
//! `aurora identity …`, `aurora personality …`, `aurora memory …`, `aurora knowledge …`, `aurora experience …`,
//! `aurora continuity …` и `aurora ai …` — команды владельца для идентичности (`identity_admin`), личности
//! (`personality_admin`), памяти (`memory_admin`), знаний (`knowledge_admin`), опыта (`experience_admin`),
//! преемственности (`continuity_admin`) и обращений к модели (`ai_admin`), а не запуск ядра.

use std::path::PathBuf;
use std::process::ExitCode;

use aurora_core::admin::{self, AdminService};
use aurora_core::ai::{self, AiComponent};
use aurora_core::ai_admin;
use aurora_core::communication::{self, CommunicationComponent};
use aurora_core::config::{
    self, ConfigError, DEFAULT_CONFIG_DIR, ENV_VAR_CONFIG_DIR, ENV_VAR_ENVIRONMENT,
};
use aurora_core::continuity_admin;
use aurora_core::experience_admin;
use aurora_core::identity::{self, IdentityComponent};
use aurora_core::identity_admin;
use aurora_core::knowledge::{self, KnowledgeComponent};
use aurora_core::knowledge_admin;
use aurora_core::memory::{self, MemoryComponent};
use aurora_core::memory_admin;
use aurora_core::personality::{self, PersonalityComponent};
use aurora_core::personality_admin;
use aurora_core::secret;
use aurora_core::security::audit;
use aurora_core::storage::{self, StorageComponent, StorageSettings};
use aurora_core::{
    COMPONENT_NAME, CoreConfig, CoreError, Environment, Launcher, LauncherSettings,
    PermissionManager, VERSION, logging,
};
use aurora_identity::IdentitySigningKey;
use tracing::{error, info};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("identity") => return identity_command(&args[1..]),
        Some("personality") => return personality_command(&args[1..]),
        Some("memory") => return memory_command(&args[1..]),
        Some("knowledge") => return knowledge_command(&args[1..]),
        Some("experience") => return experience_command(&args[1..]),
        Some("continuity") => return continuity_command(&args[1..]),
        Some("ai") => return ai_command(&args[1..]),
        _ => {}
    }
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            // Журналирование могло не успеть инициализироваться — дублируем в stderr.
            eprintln!("{COMPONENT_NAME}: {e}");
            ExitCode::from(e.exit_code())
        }
    }
}

fn run() -> Result<(), CoreError> {
    let environment =
        Environment::from_env_value(std::env::var(ENV_VAR_ENVIRONMENT).ok().as_deref())?;
    let config_dir = std::env::var_os(ENV_VAR_CONFIG_DIR)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_CONFIG_DIR));
    let config = config::load_from_dir(&config_dir, environment)?;

    logging::init(&config.logging)?;
    info!(
        version = VERSION,
        environment = %environment,
        config = %config::config_path(&config_dir, environment).display(),
        "запуск {COMPONENT_NAME}"
    );

    // Однопоточная среда: минимум памяти для слабого VPS (ADR-0002).
    // Работа ядра — ввод-вывод и координация, а не вычисления.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(CoreError::Runtime)?;

    let result = runtime.block_on(async {
        let mut launcher = Launcher::new(LauncherSettings::from_config(&config));
        // Компоненты подсистем добавляются здесь по мере их реализации.
        add_storage(&config, &mut launcher)?;

        // Аудит и авторизация (PHASE-03): без аудита защищённые операции невозможны.
        let audit = audit::open(
            &config.audit,
            std::env::var_os(audit::ENV_AUDIT_SOCKET).map(PathBuf::from),
        )?;
        let permissions = PermissionManager::new(audit, launcher.state_view());
        if config.admin.enabled {
            start_admin(&config, permissions, &launcher).await?;
        }
        launcher.run(shutdown_signal()).await
    });

    if let Err(e) = &result {
        error!(error = %e, error_code = e.category().code(), "{COMPONENT_NAME} завершился с ошибкой");
    }
    result
}

/// Команды владельца `aurora identity …` (`IDENTITY_V1.md` §11): JSON в stdout, ошибка в stderr.
fn identity_command(args: &[String]) -> ExitCode {
    let result = identity_admin::parse(args)
        .and_then(|command| block_on(|env| Box::pin(identity_admin::execute(command, env))));
    print_result("aurora identity", result)
}

/// Команды владельца `aurora personality …` (`PERSONALITY_V1.md` §9).
fn personality_command(args: &[String]) -> ExitCode {
    let result = personality_admin::parse(args)
        .and_then(|command| block_on(|env| Box::pin(personality_admin::execute(command, env))));
    print_result("aurora personality", result)
}

/// Команды владельца `aurora memory …` (`MEMORY_V1.md` §10).
fn memory_command(args: &[String]) -> ExitCode {
    let result = memory_admin::parse(args)
        .and_then(|command| block_on(|env| Box::pin(memory_admin::execute(command, env))));
    print_result("aurora memory", result)
}

/// Команды владельца `aurora knowledge …` (`KNOWLEDGE_V1.md` §11.1).
fn knowledge_command(args: &[String]) -> ExitCode {
    let result = knowledge_admin::parse(args)
        .and_then(|command| block_on(|env| Box::pin(knowledge_admin::execute(command, env))));
    print_result("aurora knowledge", result)
}

/// Команды владельца `aurora experience …` (`KNOWLEDGE_V1.md` §11.2).
fn experience_command(args: &[String]) -> ExitCode {
    let result = experience_admin::parse(args)
        .and_then(|command| block_on(|env| Box::pin(experience_admin::execute(command, env))));
    print_result("aurora experience", result)
}

/// Команды владельца `aurora ai …` (`AI_GATEWAY_V1.md` §9).
fn ai_command(args: &[String]) -> ExitCode {
    let result = ai_admin::parse(args)
        .and_then(|command| block_on(|env| Box::pin(ai_admin::execute(command, env))));
    print_result("aurora ai", result)
}

/// Команды владельца `aurora continuity …` (`CONTINUITY_V1.md` §6). Нарушенная преемственность — результат
/// сравнения в stdout и код 1.
fn continuity_command(args: &[String]) -> ExitCode {
    let runtime = || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| identity_admin::CliError::Other(e.to_string()))
    };
    let env = |name: &str| std::env::var(name).ok();
    let result = continuity_admin::parse(args)
        .and_then(|command| runtime()?.block_on(continuity_admin::execute(command, &env)));
    match result {
        Ok(continuity_admin::Outcome::Done(output)) => {
            print_result("aurora continuity", Ok(output))
        }
        Ok(continuity_admin::Outcome::Broken(output)) => {
            let _ = print_result("aurora continuity", Ok(output));
            eprintln!("aurora continuity: преемственность нарушена");
            ExitCode::from(1)
        }
        Err(e) => print_result("aurora continuity", Err(e)),
    }
}

type CliResult = Result<serde_json::Value, identity_admin::CliError>;

/// Выполняет команду владельца в однопоточной среде с переменными окружения процесса.
fn block_on(
    command: impl for<'e> FnOnce(
        &'e dyn Fn(&str) -> Option<String>,
    ) -> std::pin::Pin<Box<dyn Future<Output = CliResult> + 'e>>,
) -> CliResult {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| identity_admin::CliError::Other(e.to_string()))?;
    let env = |name: &str| std::env::var(name).ok();
    runtime.block_on(command(&env))
}

/// Печатает результат команды владельца: JSON в stdout или ошибку в stderr с кодом выхода.
fn print_result(name: &str, result: CliResult) -> ExitCode {
    match result {
        Ok(output) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&output).unwrap_or_else(|_| output.to_string())
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{name}: {e}");
            ExitCode::from(e.exit_code())
        }
    }
}

fn component_id(id: &'static str) -> aurora_core::ComponentId {
    aurora_core::ComponentId::new(id)
        .unwrap_or_else(|_| unreachable!("идентификатор-константа корректен"))
}

/// Добавляет компоненты хранения, идентичности, личности и памяти, если база включена. Пароль и ключ Авроры — только из
/// секретов (`STORAGE_V1.md` §9, `IDENTITY_V1.md` §4).
fn add_storage(config: &CoreConfig, launcher: &mut Launcher) -> Result<(), CoreError> {
    let node = std::env::var(admin::ENV_NODE).unwrap_or_else(|_| storage::DEFAULT_NODE.to_owned());
    let Some(settings) = StorageSettings::from_config(config, &node)? else {
        info!("база данных отключена (database.enabled = false): идентичность не проверяется");
        return Ok(());
    };
    let env = |name: &str| std::env::var(name).ok();
    let password = secret::load(storage::ENV_DB_PASSWORD, env)?;
    let key_secret = secret::load(identity::ENV_IDENTITY_KEY, env)?;
    let key = IdentitySigningKey::from_secret_file(key_secret.expose()).map_err(|e| {
        CoreError::Config(ConfigError::Invalid {
            field: identity::ENV_IDENTITY_KEY,
            reason: e.to_string(),
        })
    })?;
    let (environment, node) = (settings.environment(), settings.node().clone());
    let storage =
        StorageComponent::new(settings, password).map_err(|source| CoreError::Component {
            component: component_id(storage::COMPONENT_ID),
            operation: "create",
            source,
        })?;
    let identity =
        IdentityComponent::new(key, storage.handle(), environment, node).map_err(|source| {
            CoreError::Component {
                component: component_id(identity::COMPONENT_ID),
                operation: "create",
                source,
            }
        })?;
    let personality =
        PersonalityComponent::new(storage.handle()).map_err(|source| CoreError::Component {
            component: component_id(personality::COMPONENT_ID),
            operation: "create",
            source,
        })?;
    let memory = MemoryComponent::new(storage.handle()).map_err(|source| CoreError::Component {
        component: component_id(memory::COMPONENT_ID),
        operation: "create",
        source,
    })?;
    let knowledge =
        KnowledgeComponent::new(storage.handle()).map_err(|source| CoreError::Component {
            component: component_id(knowledge::COMPONENT_ID),
            operation: "create",
            source,
        })?;
    let ai = add_ai(config, &storage)?;
    // Доска текущей деятельности одна на процесс: панель показывает, чем Аврора занята сейчас.
    let activity = std::sync::Arc::new(aurora_core::activity::ActivityBoard::new());
    let communication = match &ai {
        Some(ai) => add_communication(config, ai, &storage, &activity)?,
        None => None,
    };
    launcher.add(Box::new(storage))?;
    launcher.add(Box::new(identity))?;
    launcher.add(Box::new(personality))?;
    launcher.add(Box::new(memory))?;
    launcher.add(Box::new(knowledge))?;
    if let Some(ai) = ai {
        launcher.add(Box::new(ai))?;
    }
    match communication {
        Some(communication) => launcher.add(Box::new(communication)),
        None => Ok(()),
    }
}

/// Компонент канала общения, если он включён (`COMMUNICATION_V1.md` §3, §10): токен веб-канала — из секрета;
/// нет секрета — ошибка конфигурации (код 78).
fn add_communication(
    config: &CoreConfig,
    ai: &AiComponent,
    storage: &StorageComponent,
    activity: &std::sync::Arc<aurora_core::activity::ActivityBoard>,
) -> Result<Option<CommunicationComponent>, CoreError> {
    let (true, Some(listen)) = (config.communication.enabled, config.communication.listen) else {
        info!("канал общения выключен (communication.enabled = false)");
        return Ok(None);
    };
    let env = |name: &str| std::env::var(name).ok();
    let token = secret::load(communication::ENV_CHANNEL_WEB_TOKEN, env)?;
    CommunicationComponent::new(
        ai.gateway(),
        storage.handle(),
        std::sync::Arc::clone(activity),
        listen,
        token,
    )
    .map(Some)
    .map_err(|source| CoreError::Component {
        component: component_id(communication::COMPONENT_ID),
        operation: "create",
        source,
    })
}

/// Компонент интеллектуального слоя, если он включён: реестр уже проверен с конфигурацией, здесь загружаются
/// ключи моделей из секретов (`AI_GATEWAY_V1.md` §3, §8). Нет ключа — ошибка конфигурации (код 78).
fn add_ai(
    config: &CoreConfig,
    storage: &StorageComponent,
) -> Result<Option<AiComponent>, CoreError> {
    let env = |name: &str| std::env::var(name).ok();
    let gateway = ai::connect(&config.ai, env).map_err(|e| {
        CoreError::Config(ConfigError::Invalid {
            field: "ai",
            reason: e.to_string(),
        })
    })?;
    let Some(gateway) = gateway else {
        info!("интеллектуальный слой выключен (ai.enabled = false)");
        return Ok(None);
    };
    AiComponent::new(gateway, storage.handle())
        .map(Some)
        .map_err(|source| CoreError::Component {
            component: component_id(ai::COMPONENT_ID),
            operation: "create",
            source,
        })
}

/// Открывает административный канал подписанных команд владельца.
async fn start_admin(
    config: &CoreConfig,
    permissions: PermissionManager,
    launcher: &Launcher,
) -> Result<(), CoreError> {
    let verifier = admin::verifier_from_env(
        std::env::var(admin::ENV_NODE).ok(),
        std::env::var(admin::ENV_OWNER_KEYS).ok(),
    )?;
    let address = config
        .admin
        .listen
        .ok_or(CoreError::Config(ConfigError::Invalid {
            field: "admin.listen",
            reason: "не задан".into(),
        }))?;
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .map_err(|source| CoreError::AdminListen { address, source })?;
    info!(%address, node = %verifier.node(), "административный канал открыт");
    let service = AdminService::new(
        verifier,
        permissions,
        launcher.control(),
        launcher.state_view(),
    );
    tokio::spawn(admin::serve(listener, std::sync::Arc::new(service)));
    Ok(())
}

/// Ожидает запроса штатной остановки: Ctrl+C, а на Unix также SIGTERM (`docker stop`, systemd).
///
/// Если обработчик сигнала установить не удалось, процесс нельзя будет штатно
/// остановить — поэтому такая ошибка трактуется как запрос остановки.
async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(e) = tokio::signal::ctrl_c().await {
            error!(error = %e, "не удалось ожидать Ctrl+C, выполняю остановку");
        }
    };

    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut stream) => {
                stream.recv().await;
            }
            Err(e) => error!(error = %e, "не удалось ожидать SIGTERM, выполняю остановку"),
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => info!("получен Ctrl+C"),
        () = terminate => info!("получен SIGTERM"),
    }
}
