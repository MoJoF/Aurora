//! Операции: копия, проверка, политика хранения, восстановление, миграции, роли, проверка целостности
//! (`STORAGE_V1.md` §5–§8).

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use aurora_secret::{Secret, SecretError};
use aurora_storage::knowledge::Stored as KnowledgeStored;
use aurora_storage::memory::Stored as MemoryStored;
use aurora_storage::personality::Stored;
use aurora_storage::roles::{self, Role};
use aurora_storage::{Database, StorageError, schema};
use sha2::{Digest as _, Sha256};
use sqlx::{AssertSqlSafe, Connection as _, PgConnection};
use tracing::{error, info, warn};
use uuid::Uuid;

use crate::catalog::{
    self, BackupKind, COPIES_DIR, Catalog, CatalogLock, Event, IdentityMark, KnowledgeMark,
    MemoryMark, PersonalityMark, Verification,
};
use crate::pg::{self, Endpoint, IsolatedInstance, PgError, Tools};
use crate::settings::{self, Settings};

/// Каталог незавершённых файлов и временных экземпляров (очищается под блокировкой).
const TMP_DIR: &str = "tmp";
/// Наибольшее ожидание блокировки каталога.
const LOCK_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// Роль ядра: её подключения запрещают восстановление.
const APP_ROLE: &str = "aurora_app";

/// Ошибка операции.
#[derive(Debug, thiserror::Error)]
pub enum OpError {
    #[error("параметры: {0}")]
    Settings(#[from] settings::SettingsError),
    #[error(transparent)]
    Secret(#[from] SecretError),
    #[error("{0} не задан — команда требует прав администратора базы")]
    AdminNotConfigured(&'static str),
    /// Операция отклонена правилами (проверенная копия, подключения ядра и т. п.).
    #[error("отказано: {0}")]
    Refused(String),
    /// Проверка копии или целостности не пройдена.
    #[error("проверка не пройдена: {0}")]
    CheckFailed(String),
    #[error(transparent)]
    Pg(#[from] PgError),
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error("база данных: {0}")]
    Sql(#[from] sqlx::Error),
    #[error("ввод-вывод: {0}")]
    Io(#[from] io::Error),
}

impl OpError {
    /// Код завершения: 78 — параметры и секреты, 1 — отказ или непройденная проверка, 70 — прочее.
    #[must_use]
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Settings(_) | Self::Secret(_) | Self::AdminNotConfigured(_) => 78,
            Self::Refused(_) | Self::CheckFailed(_) => 1,
            _ => 70,
        }
    }
}

/// От чьего имени подключаться.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum As {
    /// Роль `aurora_backup`: только чтение.
    Backup,
    /// Администратор: миграции, восстановление, назначение паролей.
    Admin,
}

/// Учётные данные подключения.
struct Credentials {
    user: String,
    password: Secret,
}

/// Исполнитель операций.
#[derive(Debug)]
pub struct Backup {
    settings: Settings,
    tools: Tools,
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// SHA-256 файла в шестнадцатеричной записи.
///
/// # Errors
/// Ошибки чтения.
pub fn sha256_file(path: &Path) -> io::Result<String> {
    use std::fmt::Write as _;
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let mut out = String::with_capacity(64);
    for byte in hasher.finalize().iter() {
        let _ = write!(out, "{byte:02x}");
    }
    Ok(out)
}

fn private_dir(path: &Path) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(path)
}

fn make_private(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        File::open(dir)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

impl Backup {
    #[must_use]
    pub fn new(settings: Settings) -> Self {
        let tools = Tools::new(settings.pg_bin.clone());
        Self { settings, tools }
    }

    fn credentials(&self, who: As) -> Result<Credentials, OpError> {
        let env = |name: &str| std::env::var(name).ok();
        match who {
            As::Backup => Ok(Credentials {
                user: Role::Backup.name().to_owned(),
                password: aurora_secret::load(settings::SECRET_BACKUP, env)?,
            }),
            As::Admin => Ok(Credentials {
                user: self
                    .settings
                    .admin_user
                    .clone()
                    .ok_or(OpError::AdminNotConfigured(settings::ENV_ADMIN_USER))?,
                password: aurora_secret::load(settings::SECRET_ADMIN, env)?,
            }),
        }
    }

    fn endpoint<'a>(&'a self, credentials: &'a Credentials) -> Endpoint<'a> {
        Endpoint {
            host: &self.settings.host,
            port: self.settings.port,
            database: &self.settings.database,
            user: &credentials.user,
            password: &credentials.password,
        }
    }

    fn copies_dir(&self) -> PathBuf {
        self.settings.dir.join(COPIES_DIR)
    }

    fn tmp_dir(&self) -> PathBuf {
        self.settings.dir.join(TMP_DIR)
    }

    /// Захватывает каталог, создаёт каталоги и очищает остатки прерванных операций.
    async fn lock(&self) -> Result<(CatalogLock, Catalog), OpError> {
        private_dir(&self.settings.dir)?;
        let lock = CatalogLock::acquire(&self.settings.dir, LOCK_TIMEOUT).await?;
        private_dir(&self.copies_dir())?;
        let tmp = self.tmp_dir();
        if tmp.exists()
            && let Err(e) = std::fs::remove_dir_all(&tmp)
        {
            warn!(error = %e, "не удалось очистить временный каталог");
        }
        private_dir(&tmp)?;
        let catalog = Catalog::open(&self.settings.dir, &lock, now_unix())?;
        Ok((lock, catalog))
    }

    /// Создаёт копию и сразу проверяет её. Возвращает идентификатор и результат проверки.
    ///
    /// # Errors
    /// [`OpError`] — копия не создана или проверка не выполнена из-за окружения.
    pub async fn create(&self, kind: BackupKind) -> Result<(String, Verification), OpError> {
        let credentials = self.credentials(As::Backup)?;
        let (_lock, mut catalog) = self.lock().await?;
        let id = self.create_locked(&mut catalog, kind, &credentials).await?;
        let verification = self.verify_locked(&mut catalog, &id).await?;
        if verification == Verification::Verified && kind == BackupKind::Scheduled {
            self.apply_retention(&mut catalog)?;
        }
        Ok((id, verification))
    }

    async fn create_locked(
        &self,
        catalog: &mut Catalog,
        kind: BackupKind,
        credentials: &Credentials,
    ) -> Result<String, OpError> {
        let endpoint = self.endpoint(credentials);
        let id = Uuid::now_v7().hyphenated().to_string();
        let name = catalog::file_name(&id)
            .ok_or_else(|| OpError::Refused("идентификатор копии".into()))?;
        let partial = self.tmp_dir().join(format!("{name}.partial"));
        let target = self.copies_dir().join(&name);

        // Снимок: подсчёт строк и pg_dump видят одно и то же состояние базы.
        let mut conn = PgConnection::connect_with(&endpoint.options()).await?;
        let mut tx = conn.begin().await?;
        sqlx::raw_sql("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
            .execute(&mut *tx)
            .await?;
        let snapshot: String = sqlx::query_scalar("SELECT pg_export_snapshot()")
            .fetch_one(&mut *tx)
            .await?;
        let row_counts = pg::table_counts(&mut tx).await?;
        let schema_version = pg::schema_version(&mut tx).await?;
        let identity = identity_mark(&mut tx).await?;
        let personality = personality_mark(&mut tx, identity.as_ref()).await?;
        let memory = memory_mark(&mut tx, identity.as_ref()).await?;
        let knowledge = knowledge_mark(&mut tx, identity.as_ref()).await?;
        let dumped = self.tools.dump(&endpoint, &snapshot, &partial).await;
        tx.commit().await?;
        conn.close().await?;
        dumped?;

        make_private(&partial)?;
        File::open(&partial)?.sync_all()?;
        let size_bytes = std::fs::metadata(&partial)?.len();
        let sha256 = sha256_file(&partial)?;
        std::fs::rename(&partial, &target)?;
        sync_dir(&self.copies_dir())?;

        catalog.append(Event::BackupCreated {
            backup_id: id.clone(),
            kind,
            file: name,
            size_bytes,
            sha256,
            schema_version,
            program_version: env!("CARGO_PKG_VERSION").to_owned(),
            row_counts,
            identity: identity.clone(),
            personality: personality.clone(),
            memory: memory.clone(),
            knowledge: knowledge.clone(),
            at_unix: now_unix(),
        })?;
        info!(
            backup_id = %id,
            ?kind,
            size_bytes,
            schema_version,
            aurora_id = ?identity.as_ref().map(|m| m.aurora_id),
            profile_version = ?personality.as_ref().map(|m| m.head_seq),
            memory_events = ?memory.as_ref().map(|m| m.head_seq),
            knowledge_events = ?knowledge.as_ref().map(|m| m.head_seq),
            "копия создана"
        );
        Ok(id)
    }

    /// Проверяет копию восстановлением в отдельный временный экземпляр (`STORAGE_V1.md` §6.3).
    ///
    /// # Errors
    /// [`OpError`] — копия не найдена или проверку нельзя выполнить (окружение).
    pub async fn verify(&self, id: &str) -> Result<Verification, OpError> {
        let (_lock, mut catalog) = self.lock().await?;
        self.verify_locked(&mut catalog, id).await
    }

    async fn verify_locked(
        &self,
        catalog: &mut Catalog,
        id: &str,
    ) -> Result<Verification, OpError> {
        let copy = catalog
            .copies()
            .remove(id)
            .filter(|c| !c.deleted)
            .ok_or_else(|| OpError::Refused(format!("копии {id} нет в каталоге")))?;
        let outcome = match self.check_copy_file(&copy) {
            Err(reason) => Err(reason),
            Ok(path) => self.restore_isolated(&copy, &path).await?,
        };
        let verification = match outcome {
            Ok(()) => {
                catalog.append(Event::BackupVerified {
                    backup_id: id.to_owned(),
                    at_unix: now_unix(),
                })?;
                info!(backup_id = %id, "копия проверена восстановлением");
                Verification::Verified
            }
            Err(reason) => {
                catalog.append(Event::BackupVerificationFailed {
                    backup_id: id.to_owned(),
                    reason: reason.clone(),
                    at_unix: now_unix(),
                })?;
                error!(backup_id = %id, %reason, "копия не прошла проверку и не считается надёжной");
                Verification::Failed(reason)
            }
        };
        Ok(verification)
    }

    /// Путь к файлу копии, если его контрольная сумма совпадает с каталогом.
    fn check_copy_file(&self, copy: &catalog::Copy) -> Result<PathBuf, String> {
        let name = catalog::file_name(&copy.id)
            .filter(|n| *n == copy.file)
            .ok_or("имя файла в каталоге не соответствует идентификатору")?;
        let path = self.copies_dir().join(name);
        match sha256_file(&path) {
            Ok(sum) if sum == copy.sha256 => Ok(path),
            Ok(_) => Err("контрольная сумма файла не совпадает с каталогом".into()),
            Err(e) => Err(format!("файл копии не читается: {e}")),
        }
    }

    /// Внешний `Result` — ошибка окружения (проверка не выполнена), внутренний — результат проверки копии.
    async fn restore_isolated(
        &self,
        copy: &catalog::Copy,
        file: &Path,
    ) -> Result<Result<(), String>, OpError> {
        let root = self
            .tmp_dir()
            .join(format!("verify-{}", Uuid::now_v7().simple()));
        let instance = IsolatedInstance::start(&self.tools, root).await?;
        let result = async {
            if let Err(e) = instance.restore(file).await {
                return Ok(Err(format!("восстановление не удалось: {e}")));
            }
            let mut conn = instance.connect().await?;
            let outcome = compare_restored(&mut conn, copy).await?;
            conn.close().await?;
            Ok(outcome)
        }
        .await;
        instance.stop().await;
        result
    }

    fn apply_retention(&self, catalog: &mut Catalog) -> Result<(), OpError> {
        let keep = self.settings.keep_scheduled;
        for id in catalog::retention(&catalog.copies(), keep) {
            if let Some(name) = catalog::file_name(&id) {
                match std::fs::remove_file(self.copies_dir().join(name)) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
            }
            catalog.append(Event::BackupDeleted {
                backup_id: id.clone(),
                reason: format!("политика хранения: остаются {keep} последних плановых копий"),
                at_unix: now_unix(),
            })?;
            info!(backup_id = %id, "плановая копия удалена по политике хранения");
        }
        sync_dir(&self.copies_dir())?;
        Ok(())
    }

    /// Состояние копий по каталогу.
    ///
    /// # Errors
    /// Ошибки каталога.
    pub async fn list(&self) -> Result<Vec<catalog::Copy>, OpError> {
        let (_lock, catalog) = self.lock().await?;
        Ok(catalog.copies().into_values().collect())
    }

    /// Восстанавливает рабочую базу из проверенной копии (только владелец, `STORAGE_V1.md` §7).
    /// Возвращает имя сохранённой прежней базы.
    ///
    /// # Errors
    /// [`OpError::Refused`] — копия не проверена, ядро подключено и т. п.; ошибки восстановления.
    pub async fn restore(&self, id: &str) -> Result<String, OpError> {
        let credentials = self.credentials(As::Admin)?;
        let (_lock, mut catalog) = self.lock().await?;
        let result = self.restore_locked(&mut catalog, id, &credentials).await;
        if let Err(e) = &result {
            catalog.append(Event::RestoreFailed {
                backup_id: id.to_owned(),
                reason: e.to_string(),
                at_unix: now_unix(),
            })?;
            error!(backup_id = %id, error = %e, "восстановление не выполнено; рабочая база не изменена");
        }
        result
    }

    async fn restore_locked(
        &self,
        catalog: &mut Catalog,
        id: &str,
        credentials: &Credentials,
    ) -> Result<String, OpError> {
        let copy = catalog
            .copies()
            .remove(id)
            .filter(|c| !c.deleted)
            .ok_or_else(|| OpError::Refused(format!("копии {id} нет в каталоге")))?;
        if copy.verification != Verification::Verified {
            return Err(OpError::Refused(format!(
                "копия {id} не проверена ({:?}) — восстанавливается только проверенная копия",
                copy.verification
            )));
        }
        let file = match self.check_copy_file(&copy) {
            Ok(file) => file,
            Err(reason) => {
                catalog.append(Event::BackupVerificationFailed {
                    backup_id: id.to_owned(),
                    reason: reason.clone(),
                    at_unix: now_unix(),
                })?;
                return Err(OpError::Refused(reason));
            }
        };

        let endpoint = self.endpoint(credentials);
        // Данные с другим идентификатором не смешиваются (IDENTITY_V1.md §7, IDENTITY.md §16).
        let mut working = PgConnection::connect_with(&endpoint.options()).await?;
        let current = identity_mark(&mut working).await?;
        let current_personality = personality_mark(&mut working, current.as_ref()).await?;
        let current_memory = memory_mark(&mut working, current.as_ref()).await?;
        let current_knowledge = knowledge_mark(&mut working, current.as_ref()).await?;
        working.close().await?;
        check_restore_identity(current.as_ref(), copy.identity.as_ref())?;
        warn_personality_rollback(current_personality.as_ref(), copy.personality.as_ref());
        warn_memory_rollback(current_memory.as_ref(), copy.memory.as_ref());
        warn_knowledge_rollback(current_knowledge.as_ref(), copy.knowledge.as_ref());

        let maintenance = endpoint.with_database("postgres");
        let mut admin = PgConnection::connect_with(&maintenance.options()).await?;
        let sessions: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity WHERE usename = $1 AND datname = $2",
        )
        .bind(APP_ROLE)
        .bind(&self.settings.database)
        .fetch_one(&mut admin)
        .await?;
        if sessions > 0 {
            return Err(OpError::Refused(format!(
                "ядро подключено к базе ({sessions} соединений): остановите его перед восстановлением"
            )));
        }

        // Имена строятся из проверенного имени базы (settings) и числа: экранирование не требуется.
        let stamp = now_unix();
        let database = self.settings.database.clone();
        let restored = format!("{database}_restore_{stamp}");
        let previous = format!("{database}_before_restore_{stamp}");
        let ddl = |sql: String| sqlx::raw_sql(AssertSqlSafe(sql));

        ddl(format!("CREATE DATABASE {restored}"))
            .execute(&mut admin)
            .await?;
        let checked = async {
            self.tools
                .restore(&endpoint.with_database(&restored), &file)
                .await?;
            let mut conn =
                PgConnection::connect_with(&endpoint.with_database(&restored).options()).await?;
            let outcome = compare_restored(&mut conn, &copy).await?;
            conn.close().await?;
            outcome.map_err(OpError::CheckFailed)
        }
        .await;
        if let Err(e) = checked {
            let _ = ddl(format!("DROP DATABASE IF EXISTS {restored}"))
                .execute(&mut admin)
                .await;
            return Err(e);
        }

        if let Err(e) = ddl(format!("ALTER DATABASE {database} RENAME TO {previous}"))
            .execute(&mut admin)
            .await
        {
            let _ = ddl(format!("DROP DATABASE IF EXISTS {restored}"))
                .execute(&mut admin)
                .await;
            return Err(OpError::Refused(format!(
                "рабочая база занята, замена не выполнена: {e}"
            )));
        }
        if let Err(e) = ddl(format!("ALTER DATABASE {restored} RENAME TO {database}"))
            .execute(&mut admin)
            .await
        {
            // Возвращаем прежнюю базу на место.
            let _ = ddl(format!("ALTER DATABASE {previous} RENAME TO {database}"))
                .execute(&mut admin)
                .await;
            return Err(e.into());
        }
        admin.close().await?;

        catalog.append(Event::RestoreCompleted {
            backup_id: id.to_owned(),
            database: database.clone(),
            previous_kept_as: previous.clone(),
            at_unix: now_unix(),
        })?;
        info!(backup_id = %id, %database, previous_kept_as = %previous, "база восстановлена из копии");
        Ok(previous)
    }

    /// Применяет недостающие миграции. Перед изменением непустой базы создаётся и проверяется копия;
    /// без неё миграция не выполняется (`STORAGE_V1.md` §5). Возвращает применённые версии.
    ///
    /// # Errors
    /// [`OpError`] — копия не создана или не проверена, миграция не применена.
    pub async fn migrate(&self) -> Result<Vec<i64>, OpError> {
        let credentials = self.credentials(As::Admin)?;
        let (_lock, mut catalog) = self.lock().await?;
        let result = self.migrate_locked(&mut catalog, &credentials).await;
        if let Err(e) = &result {
            catalog.append(Event::MigrationFailed {
                reason: e.to_string(),
                at_unix: now_unix(),
            })?;
            error!(error = %e, "миграция не выполнена");
        }
        result
    }

    async fn migrate_locked(
        &self,
        catalog: &mut Catalog,
        credentials: &Credentials,
    ) -> Result<Vec<i64>, OpError> {
        let endpoint = self.endpoint(credentials);
        let db = Database::connect_pg(endpoint.options(), 1, Duration::from_secs(30)).await?;
        let applied: Vec<i64> = match schema::applied(&db).await {
            Ok(list) => list.into_iter().map(|a| a.version).collect(),
            Err(StorageError::Schema(aurora_storage::SchemaError::NotInitialized)) => Vec::new(),
            Err(e) => return Err(e.into()),
        };
        let pending: Vec<i64> = schema::MIGRATOR
            .iter()
            .map(|m| m.version)
            .filter(|v| !applied.contains(v))
            .collect();
        if pending.is_empty() {
            info!(
                schema_version = schema::expected_version(),
                "схема актуальна, миграции не нужны"
            );
            db.close().await;
            return Ok(Vec::new());
        }
        let pre_migration_backup = if applied.is_empty() {
            None
        } else {
            let id = self
                .create_locked(catalog, BackupKind::PreMigration, credentials)
                .await?;
            match self.verify_locked(catalog, &id).await? {
                Verification::Verified => Some(id),
                other => {
                    db.close().await;
                    return Err(OpError::Refused(format!(
                        "копия перед миграцией {id} не прошла проверку ({other:?})"
                    )));
                }
            }
        };
        let versions = schema::migrate(&db).await;
        db.close().await;
        let versions = versions?;
        catalog.append(Event::MigrationApplied {
            versions: versions.clone(),
            pre_migration_backup,
            at_unix: now_unix(),
        })?;
        info!(?versions, "миграции применены");
        Ok(versions)
    }

    /// Разрешает вход ролям `aurora_app` и `aurora_backup` (и `aurora_web`, если задан её секрет) с паролями из
    /// секретов.
    ///
    /// # Errors
    /// [`OpError`] — секреты не заданы, миграции не применены (ролей нет), ошибки базы.
    pub async fn provision_roles(&self) -> Result<(), OpError> {
        let credentials = self.credentials(As::Admin)?;
        let env = |name: &str| std::env::var(name).ok();
        let app = aurora_secret::load(settings::SECRET_APP, env)?;
        let backup = aurora_secret::load(settings::SECRET_BACKUP, env)?;
        // Роль адаптера веб-канала — только если канал развёрнут (COMMUNICATION_V1.md §10).
        let web = match aurora_secret::load(settings::SECRET_WEB, env) {
            Ok(secret) => Some(secret),
            Err(aurora_secret::SecretError::Missing { .. }) => None,
            Err(other) => return Err(other.into()),
        };
        let endpoint = self.endpoint(&credentials);
        let db = Database::connect_pg(endpoint.options(), 1, Duration::from_secs(30)).await?;
        let result = async {
            schema::verify(&db).await?;
            roles::provision(&db, Role::App, app.expose()).await?;
            roles::provision(&db, Role::Backup, backup.expose()).await?;
            if let Some(web) = &web {
                roles::provision(&db, Role::Web, web.expose()).await?;
            }
            Ok::<(), aurora_storage::StorageError>(())
        }
        .await;
        db.close().await;
        result?;
        if web.is_some() {
            info!("пароли ролей aurora_app, aurora_backup и aurora_web назначены");
        } else {
            info!(
                "пароли ролей aurora_app и aurora_backup назначены; AURORA_WEB_DB_PASSWORD не задан — роли aurora_web вход не разрешён"
            );
        }
        Ok(())
    }

    /// Проверка целостности: цепочка каталога, файлы копий, схема рабочей базы (`STORAGE_V1.md` §8).
    /// Копия с неверной контрольной суммой отмечается в каталоге ненадёжной.
    ///
    /// # Errors
    /// [`OpError::CheckFailed`] — перечень найденных нарушений.
    pub async fn check(&self) -> Result<(), OpError> {
        let credentials = self.credentials(As::Backup)?;
        let (_lock, mut catalog) = self.lock().await?;
        let mut problems = Vec::new();
        if let Some(Event::CatalogBrokenPreserved { reason, .. }) = catalog.events().first() {
            problems.push(format!("каталог: цепочка была нарушена ({reason})"));
        }
        for copy in catalog.copies().values().filter(|c| !c.deleted) {
            if let Err(reason) = self.check_copy_file(copy) {
                if copy.verification != Verification::Failed(reason.clone()) {
                    catalog.append(Event::BackupVerificationFailed {
                        backup_id: copy.id.clone(),
                        reason: reason.clone(),
                        at_unix: now_unix(),
                    })?;
                }
                problems.push(format!("копия {}: {reason}", copy.id));
            }
        }
        if !catalog
            .copies()
            .values()
            .any(|c| !c.deleted && c.verification == Verification::Verified)
        {
            problems.push("нет ни одной проверенной копии".into());
        }
        let endpoint = self.endpoint(&credentials);
        let db = Database::connect_pg(endpoint.options(), 1, Duration::from_secs(30)).await?;
        let schema = schema::verify(&db).await;
        db.close().await;
        if let Err(e) = schema {
            problems.push(format!("рабочая база: {e}"));
        }
        if problems.is_empty() {
            info!(catalog = %catalog.path().display(), "целостность подтверждена");
            Ok(())
        } else {
            Err(OpError::CheckFailed(problems.join("; ")))
        }
    }

    /// Плановое резервирование до сигнала остановки (`STORAGE_V1.md` §6.4).
    ///
    /// # Errors
    /// [`OpError`] — только ошибки параметров; сбои отдельных копий записываются и не прерывают работу.
    pub async fn serve(
        &self,
        shutdown: impl std::future::Future<Output = ()>,
    ) -> Result<(), OpError> {
        // Секрет проверяется сразу: без него работа бесполезна.
        self.credentials(As::Backup)?;
        tokio::pin!(shutdown);
        loop {
            let wait = self.until_next_scheduled().await;
            info!(wait_secs = wait.as_secs(), "следующая плановая копия");
            tokio::select! {
                () = &mut shutdown => {
                    info!("получен сигнал остановки");
                    return Ok(());
                }
                () = tokio::time::sleep(wait) => {}
            }
            match self.create(BackupKind::Scheduled).await {
                Ok((id, Verification::Verified)) => {
                    info!(backup_id = %id, "плановая копия создана и проверена")
                }
                Ok((id, other)) => {
                    error!(backup_id = %id, verification = ?other, "плановая копия не прошла проверку")
                }
                Err(e) => {
                    error!(error = %e, "плановая копия не создана");
                    // Повтор не раньше чем через 5 минут, чтобы не нагружать слабый сервер.
                    tokio::select! {
                        () = &mut shutdown => return Ok(()),
                        () = tokio::time::sleep(Duration::from_secs(300)) => {}
                    }
                }
            }
        }
    }

    async fn until_next_scheduled(&self) -> Duration {
        let last = match self.list().await {
            Ok(copies) => copies
                .iter()
                .filter(|c| {
                    c.kind == BackupKind::Scheduled && c.verification == Verification::Verified
                })
                .map(|c| c.created_unix)
                .max(),
            Err(e) => {
                warn!(error = %e, "каталог недоступен");
                None
            }
        };
        let interval = self.settings.interval.as_secs();
        match last {
            None => Duration::ZERO,
            Some(at) => Duration::from_secs((at + interval).saturating_sub(now_unix())),
        }
    }
}

/// Сверка восстановленной базы с каталогом: версия схемы и число строк каждой таблицы.
async fn compare_restored(
    conn: &mut PgConnection,
    copy: &catalog::Copy,
) -> Result<Result<(), String>, OpError> {
    let version = pg::schema_version(conn).await?;
    if version != copy.schema_version {
        return Ok(Err(format!(
            "версия схемы {version} вместо {}",
            copy.schema_version
        )));
    }
    let counts = pg::table_counts(conn).await?;
    if let Err(reason) = compare_counts(&copy.row_counts, &counts) {
        return Ok(Err(reason));
    }
    let identity = match check_restored_identity(conn, copy.identity.as_ref()).await? {
        Ok(identity) => identity,
        Err(reason) => return Ok(Err(reason)),
    };
    if let Err(reason) =
        check_restored_personality(conn, identity.as_ref(), copy.personality.as_ref()).await?
    {
        return Ok(Err(reason));
    }
    if let Err(reason) =
        check_restored_memory(conn, identity.as_ref(), copy.memory.as_ref()).await?
    {
        return Ok(Err(reason));
    }
    check_restored_knowledge(conn, identity.as_ref(), copy.knowledge.as_ref()).await
}

/// Отметка памяти в базе: последнее событие истории. `None` — память пуста (или нет идентичности).
async fn memory_mark(
    conn: &mut PgConnection,
    identity: Option<&IdentityMark>,
) -> Result<Option<MemoryMark>, OpError> {
    let Some(identity) = identity else {
        return Ok(None);
    };
    Ok(
        match aurora_storage::memory::read_all(conn, identity.aurora_id).await? {
            MemoryStored::Present(snapshot) => snapshot.head.map(|head| MemoryMark {
                head_seq: head.head_seq,
                head_hash: aurora_identity::event::hex(&head.head_hash),
            }),
            MemoryStored::NoSchema => None,
        },
    )
}

/// Проверка памяти в восстановленной копии (`MEMORY_V1.md` §12): полная проверка истории и таблиц (ключами
/// проверенной идентичности копии) и совпадение с отметкой каталога.
async fn check_restored_memory(
    conn: &mut PgConnection,
    identity: Option<&aurora_identity::VerifiedIdentity>,
    expected: Option<&MemoryMark>,
) -> Result<Result<(), String>, OpError> {
    let Some(identity) = identity else {
        return Ok(match expected {
            None => Ok(()),
            Some(_) => Err("в копии нет идентичности, а память отмечена в каталоге".into()),
        });
    };
    let snapshot = match aurora_storage::memory::read_all(conn, identity.aurora_id).await? {
        MemoryStored::Present(snapshot) => snapshot,
        MemoryStored::NoSchema => aurora_storage::memory::Snapshot::default(),
    };
    let memory = match aurora_memory::verify(identity, &snapshot) {
        Ok(memory) => memory,
        Err(e) => return Ok(Err(format!("память в копии не прошла проверку: {e}"))),
    };
    let actual = memory.head.map(|head| MemoryMark {
        head_seq: head.seq,
        head_hash: aurora_identity::event::hex(&head.hash),
    });
    Ok(if actual.as_ref() == expected {
        Ok(())
    } else {
        Err(format!(
            "память в копии не совпадает с каталогом: {actual:?} вместо {expected:?}"
        ))
    })
}

/// Восстановление копии с более короткой историей памяти возвращает память к прежнему состоянию
/// (`MEMORY_V1.md` §12); стёртое после копии содержание вернётся. Это отражается в журнале.
fn warn_memory_rollback(current: Option<&MemoryMark>, copy: Option<&MemoryMark>) {
    let copy_events = copy.map_or(0, |m| m.head_seq);
    if let Some(current) = current
        && copy_events < current.head_seq
    {
        warn!(
            copy_memory_events = copy_events,
            current_memory_events = current.head_seq,
            "память вернётся к более раннему состоянию: записанное после копии будет утрачено, стёртое \
             после копии — возвращено; прежняя база сохраняется"
        );
    }
}

/// Отметка знаний в базе: последнее событие истории. `None` — знания пусты (или нет идентичности).
async fn knowledge_mark(
    conn: &mut PgConnection,
    identity: Option<&IdentityMark>,
) -> Result<Option<KnowledgeMark>, OpError> {
    let Some(identity) = identity else {
        return Ok(None);
    };
    Ok(
        match aurora_storage::knowledge::read_all(conn, identity.aurora_id).await? {
            KnowledgeStored::Present(snapshot) => snapshot.head.map(|head| KnowledgeMark {
                head_seq: head.head_seq,
                head_hash: aurora_identity::event::hex(&head.head_hash),
            }),
            KnowledgeStored::NoSchema => None,
        },
    )
}

/// Проверка знаний и опыта в восстановленной копии (`KNOWLEDGE_V1.md` §13): полная проверка истории и таблиц
/// (ключами проверенной идентичности копии) и совпадение с отметкой каталога.
async fn check_restored_knowledge(
    conn: &mut PgConnection,
    identity: Option<&aurora_identity::VerifiedIdentity>,
    expected: Option<&KnowledgeMark>,
) -> Result<Result<(), String>, OpError> {
    let Some(identity) = identity else {
        return Ok(match expected {
            None => Ok(()),
            Some(_) => Err("в копии нет идентичности, а знания отмечены в каталоге".into()),
        });
    };
    let snapshot = match aurora_storage::knowledge::read_all(conn, identity.aurora_id).await? {
        KnowledgeStored::Present(snapshot) => snapshot,
        KnowledgeStored::NoSchema => aurora_storage::knowledge::Snapshot::default(),
    };
    let knowledge = match aurora_knowledge::verify(identity, &snapshot) {
        Ok(knowledge) => knowledge,
        Err(e) => return Ok(Err(format!("знания в копии не прошли проверку: {e}"))),
    };
    let actual = knowledge.head.map(|head| KnowledgeMark {
        head_seq: head.seq,
        head_hash: aurora_identity::event::hex(&head.hash),
    });
    Ok(if actual.as_ref() == expected {
        Ok(())
    } else {
        Err(format!(
            "знания в копии не совпадают с каталогом: {actual:?} вместо {expected:?}"
        ))
    })
}

/// Восстановление копии с более короткой историей знаний возвращает знания и опыт к прежнему состоянию
/// (`KNOWLEDGE_V1.md` §13); это отражается в журнале.
fn warn_knowledge_rollback(current: Option<&KnowledgeMark>, copy: Option<&KnowledgeMark>) {
    let copy_events = copy.map_or(0, |m| m.head_seq);
    if let Some(current) = current
        && copy_events < current.head_seq
    {
        warn!(
            copy_knowledge_events = copy_events,
            current_knowledge_events = current.head_seq,
            "знания и опыт вернутся к более раннему состоянию: записанное после копии будет утрачено, \
             стёртое после копии — возвращено; прежняя база сохраняется"
        );
    }
}

/// Отметка личности в базе: последнее событие истории. `None` — личности нет (или нет идентичности).
async fn personality_mark(
    conn: &mut PgConnection,
    identity: Option<&IdentityMark>,
) -> Result<Option<PersonalityMark>, OpError> {
    let Some(identity) = identity else {
        return Ok(None);
    };
    Ok(
        match aurora_storage::personality::read_all(conn, identity.aurora_id).await? {
            Stored::Present(Some(head), _) => Some(PersonalityMark {
                head_seq: head.head_seq,
                head_hash: aurora_identity::event::hex(&head.head_hash),
            }),
            // История без вершины — нарушение; копия всё равно создаётся, проверка её отклонит.
            Stored::Present(None, _) | Stored::Empty | Stored::NoSchema => None,
        },
    )
}

/// Проверка личности в восстановленной копии (`PERSONALITY_V1.md` §10): полная проверка истории (ключами
/// проверенной идентичности копии) и совпадение с отметкой каталога.
async fn check_restored_personality(
    conn: &mut PgConnection,
    identity: Option<&aurora_identity::VerifiedIdentity>,
    expected: Option<&PersonalityMark>,
) -> Result<Result<(), String>, OpError> {
    let Some(identity) = identity else {
        return Ok(match expected {
            None => Ok(()),
            Some(_) => Err("в копии нет идентичности, а личность отмечена в каталоге".into()),
        });
    };
    let stored = aurora_storage::personality::read_all(conn, identity.aurora_id).await?;
    let (head, events) = match stored {
        Stored::NoSchema | Stored::Empty => (None, Vec::new()),
        Stored::Present(head, events) => (head, events),
    };
    Ok(
        match (
            expected,
            aurora_personality::verify(identity, head.as_ref(), &events),
        ) {
            (_, Err(e)) => Err(format!("личность в копии не прошла проверку: {e}")),
            (None, Ok(None)) => Ok(()),
            (None, Ok(Some(_))) => Err("в копии есть личность, не отмеченная в каталоге".into()),
            (Some(_), Ok(None)) => Err("в копии нет личности, отмеченной в каталоге".into()),
            (Some(mark), Ok(Some(personality))) => {
                let actual = PersonalityMark {
                    head_seq: personality.head.seq,
                    head_hash: aurora_identity::event::hex(&personality.head.hash),
                };
                if &actual == mark {
                    Ok(())
                } else {
                    Err(format!(
                        "личность в копии не совпадает с каталогом: {actual:?} вместо {mark:?}"
                    ))
                }
            }
        },
    )
}

/// Восстановление копии с более короткой историей личности возвращает личность к прежней версии
/// (`PERSONALITY_V1.md` §10): это допустимо по решению владельца и отражается в журнале.
fn warn_personality_rollback(current: Option<&PersonalityMark>, copy: Option<&PersonalityMark>) {
    match (current, copy) {
        (Some(current), Some(copy)) if copy.head_seq < current.head_seq => warn!(
            copy_profile_version = copy.head_seq,
            current_profile_version = current.head_seq,
            "личность вернётся к более ранней версии профиля; прежняя база сохраняется"
        ),
        (Some(current), None) => warn!(
            current_profile_version = current.head_seq,
            "в копии нет личности: после восстановления её нужно будет создать заново; прежняя база \
             сохраняется"
        ),
        _ => {}
    }
}

/// Отметка идентичности в базе: `aurora_id` и последнее событие истории. `None` — идентичности нет.
async fn identity_mark(conn: &mut PgConnection) -> Result<Option<IdentityMark>, OpError> {
    Ok(aurora_storage::identity::read_all(conn)
        .await?
        .map(|(record, _)| IdentityMark {
            aurora_id: record.aurora_id,
            head_seq: record.head_seq,
            head_hash: aurora_identity::event::hex(&record.head_hash),
        }))
}

/// Проверка идентичности в восстановленной копии (`IDENTITY_V1.md` §7): полная проверка истории и
/// совпадение с отметкой каталога, сделанной в момент создания копии.
/// Возвращает проверенную идентичность копии (`None` — её нет и не ожидалось).
async fn check_restored_identity(
    conn: &mut PgConnection,
    expected: Option<&IdentityMark>,
) -> Result<Result<Option<aurora_identity::VerifiedIdentity>, String>, OpError> {
    let restored = aurora_storage::identity::read_all(conn).await?;
    Ok(match (expected, restored) {
        (None, None) => Ok(None),
        (None, Some(_)) => Err("в копии есть идентичность, не отмеченная в каталоге".into()),
        (Some(_), None) => Err("в копии нет идентичности, отмеченной в каталоге".into()),
        (Some(mark), Some((record, events))) => match aurora_identity::verify(&record, &events) {
            Err(e) => Err(format!("идентичность в копии не прошла проверку: {e}")),
            Ok(identity) => {
                let actual = IdentityMark {
                    aurora_id: identity.aurora_id,
                    head_seq: identity.head.seq,
                    head_hash: aurora_identity::event::hex(&identity.head.hash),
                };
                if &actual == mark {
                    Ok(Some(identity))
                } else {
                    Err(format!(
                        "идентичность в копии не совпадает с каталогом: {actual:?} вместо {mark:?}"
                    ))
                }
            }
        },
    })
}

/// Восстановление не может заменить одну идентичность другой. Если идентичности в рабочей базе нет
/// (потеря данных или база до PHASE-05), восстановление разрешено.
fn check_restore_identity(
    current: Option<&IdentityMark>,
    copy: Option<&IdentityMark>,
) -> Result<(), OpError> {
    let Some(current) = current else {
        return Ok(());
    };
    match copy {
        Some(copy) if copy.aurora_id == current.aurora_id => {
            if copy.head_seq < current.head_seq {
                warn!(
                    aurora_id = %current.aurora_id,
                    copy_head_seq = copy.head_seq,
                    current_head_seq = current.head_seq,
                    "история идентичности в копии короче текущей: прежняя база сохраняется, \
                     ядру понадобится ключ, действовавший на момент копии"
                );
            }
            Ok(())
        }
        Some(copy) => Err(OpError::Refused(format!(
            "копия принадлежит другой идентичности ({}), а рабочая база — {}: \
             данные разных идентичностей не смешиваются",
            copy.aurora_id, current.aurora_id
        ))),
        None => Err(OpError::Refused(format!(
            "в копии нет идентичности, а в рабочей базе есть ({}): восстановление удалило бы её",
            current.aurora_id
        ))),
    }
}

fn compare_counts(
    expected: &BTreeMap<String, i64>,
    actual: &BTreeMap<String, i64>,
) -> Result<(), String> {
    if expected == actual {
        return Ok(());
    }
    let mut differences = Vec::new();
    for (table, count) in expected {
        match actual.get(table) {
            None => differences.push(format!("{table}: нет таблицы")),
            Some(c) if c != count => differences.push(format!("{table}: {c} строк вместо {count}")),
            Some(_) => {}
        }
    }
    for table in actual.keys().filter(|t| !expected.contains_key(*t)) {
        differences.push(format!("{table}: лишняя таблица"));
    }
    Err(format!(
        "содержимое не совпадает с каталогом: {}",
        differences.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mark(aurora_id: Uuid, head_seq: i64) -> IdentityMark {
        IdentityMark {
            aurora_id,
            head_seq,
            head_hash: "ab".repeat(32),
        }
    }

    #[test]
    fn restore_never_replaces_one_identity_with_another() {
        let aurora = Uuid::now_v7();
        let other = Uuid::now_v7();
        // Рабочая база без идентичности (потеря данных, база до PHASE-05): разрешено.
        assert!(check_restore_identity(None, None).is_ok());
        assert!(check_restore_identity(None, Some(&mark(aurora, 1))).is_ok());
        // Та же идентичность, в том числе более ранняя история: разрешено.
        assert!(check_restore_identity(Some(&mark(aurora, 2)), Some(&mark(aurora, 2))).is_ok());
        assert!(check_restore_identity(Some(&mark(aurora, 3)), Some(&mark(aurora, 1))).is_ok());
        // Другая идентичность или копия без идентичности поверх существующей: отказ.
        for copy in [Some(mark(other, 1)), None] {
            let error = check_restore_identity(Some(&mark(aurora, 1)), copy.as_ref()).unwrap_err();
            assert_eq!(error.exit_code(), 1, "{error}");
        }
    }

    #[test]
    fn counts_comparison_reports_differences() {
        let expected: BTreeMap<String, i64> = [
            ("system.instances".to_string(), 3),
            ("public.x".to_string(), 1),
        ]
        .into();
        assert!(compare_counts(&expected, &expected).is_ok());
        let mut actual = expected.clone();
        actual.insert("system.instances".into(), 2);
        actual.remove("public.x");
        actual.insert("public.y".into(), 0);
        let error = compare_counts(&expected, &actual).unwrap_err();
        assert!(
            error.contains("system.instances: 2 строк вместо 3"),
            "{error}"
        );
        assert!(error.contains("public.x: нет таблицы"), "{error}");
        assert!(error.contains("public.y: лишняя таблица"), "{error}");
    }

    #[test]
    fn file_checksum() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        std::fs::write(&path, b"abc").unwrap();
        assert_eq!(
            sha256_file(&path).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn exit_codes() {
        assert_eq!(OpError::Refused(String::new()).exit_code(), 1);
        assert_eq!(OpError::CheckFailed(String::new()).exit_code(), 1);
        assert_eq!(OpError::AdminNotConfigured("x").exit_code(), 78);
        assert_eq!(OpError::Io(io::Error::other("x")).exit_code(), 70);
    }
}
