//! Программы PostgreSQL и временный изолированный экземпляр (`STORAGE_V1.md` §6.1, §6.3).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use aurora_secret::Secret;
use sqlx::postgres::PgConnectOptions;
use sqlx::{AssertSqlSafe, Connection as _, PgConnection};
use tokio::process::Command;

/// Ошибка внешней программы или запроса.
#[derive(Debug, thiserror::Error)]
pub enum PgError {
    #[error("{program}: не удалось запустить: {source}")]
    Spawn {
        program: &'static str,
        source: std::io::Error,
    },
    #[error("{program}: код {code:?}: {stderr}")]
    Failed {
        program: &'static str,
        code: Option<i32>,
        stderr: String,
    },
    #[error("база данных: {0}")]
    Sql(#[from] sqlx::Error),
    #[error("ввод-вывод: {0}")]
    Io(#[from] std::io::Error),
}

/// Наибольшая длина сообщения об ошибке программы.
const MAX_STDERR: usize = 2000;

/// Подключение к серверу: адрес, база, пользователь, пароль.
#[derive(Debug, Clone)]
pub struct Endpoint<'a> {
    pub host: &'a str,
    pub port: u16,
    pub database: &'a str,
    pub user: &'a str,
    pub password: &'a Secret,
}

impl Endpoint<'_> {
    /// Параметры sqlx.
    #[must_use]
    pub fn options(&self) -> PgConnectOptions {
        PgConnectOptions::new_without_pgpass()
            .host(self.host)
            .port(self.port)
            .database(self.database)
            .username(self.user)
            .password(self.password.expose())
            .application_name("aurora-backup")
    }

    /// То же подключение к другой базе этого сервера.
    #[must_use]
    pub fn with_database<'b>(&'b self, database: &'b str) -> Endpoint<'b> {
        Endpoint {
            database,
            ..self.clone()
        }
    }
}

/// Программы PostgreSQL.
#[derive(Debug, Clone)]
pub struct Tools {
    bin: Option<PathBuf>,
}

impl Tools {
    #[must_use]
    pub fn new(bin: Option<PathBuf>) -> Self {
        Self { bin }
    }

    fn command(&self, program: &'static str) -> Command {
        let path = self
            .bin
            .as_ref()
            .map_or_else(|| PathBuf::from(program), |dir| dir.join(program));
        let mut command = Command::new(path);
        // Параметры подключения передаются только явно: переменные PG* окружения не влияют.
        for var in [
            "PGHOST",
            "PGPORT",
            "PGDATABASE",
            "PGUSER",
            "PGPASSWORD",
            "PGPASSFILE",
            "PGSERVICE",
        ] {
            command.env_remove(var);
        }
        command.stdin(Stdio::null()).kill_on_drop(true);
        command
    }

    async fn run(&self, program: &'static str, mut command: Command) -> Result<(), PgError> {
        let output = command
            .output()
            .await
            .map_err(|source| PgError::Spawn { program, source })?;
        if output.status.success() {
            return Ok(());
        }
        let mut stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        if stderr.len() > MAX_STDERR {
            let mut end = MAX_STDERR;
            while !stderr.is_char_boundary(end) {
                end -= 1;
            }
            stderr.truncate(end);
        }
        Err(PgError::Failed {
            program,
            code: output.status.code(),
            stderr: stderr.trim().to_owned(),
        })
    }

    /// `pg_dump` в собственном формате по экспортированному снимку.
    ///
    /// # Errors
    /// [`PgError`] — программа не запустилась или завершилась с ошибкой.
    pub async fn dump(
        &self,
        from: &Endpoint<'_>,
        snapshot: &str,
        out: &Path,
    ) -> Result<(), PgError> {
        let mut c = self.command("pg_dump");
        c.args(["--format=custom", "--no-password"])
            .arg(format!("--snapshot={snapshot}"))
            .arg(format!("--file={}", out.display()))
            .arg(format!("--host={}", from.host))
            .arg(format!("--port={}", from.port))
            .arg(format!("--username={}", from.user))
            .arg(format!("--dbname={}", from.database))
            // Пароль — через окружение процесса: не виден в списке процессов.
            .env("PGPASSWORD", from.password.expose());
        self.run("pg_dump", c).await
    }

    /// `pg_restore` в существующую базу рабочего сервера: владельцы и права сохраняются.
    ///
    /// # Errors
    /// [`PgError`].
    pub async fn restore(&self, into: &Endpoint<'_>, file: &Path) -> Result<(), PgError> {
        let mut c = self.command("pg_restore");
        c.args(["--exit-on-error", "--single-transaction", "--no-password"])
            .arg(format!("--host={}", into.host))
            .arg(format!("--port={}", into.port))
            .arg(format!("--username={}", into.user))
            .arg(format!("--dbname={}", into.database))
            .arg(file)
            .env("PGPASSWORD", into.password.expose());
        self.run("pg_restore", c).await
    }
}

/// Число строк каждой пользовательской таблицы (`схема.таблица`) в текущей транзакции соединения.
///
/// # Errors
/// Ошибки запроса.
pub async fn table_counts(conn: &mut PgConnection) -> Result<BTreeMap<String, i64>, sqlx::Error> {
    let tables: Vec<(String, String)> = sqlx::query_as(
        "SELECT schemaname::text, tablename::text FROM pg_catalog.pg_tables \
         WHERE schemaname NOT IN ('pg_catalog', 'information_schema') ORDER BY 1, 2",
    )
    .fetch_all(&mut *conn)
    .await?;
    let mut counts = BTreeMap::new();
    for (schema, table) in tables {
        // Имена экранирует сервер (format %I); текст запроса не содержит данных из внешних источников.
        let statement: String =
            sqlx::query_scalar("SELECT format('SELECT count(*) FROM %I.%I', $1::text, $2::text)")
                .bind(&schema)
                .bind(&table)
                .fetch_one(&mut *conn)
                .await?;
        let count: i64 = sqlx::query_scalar(AssertSqlSafe(statement))
            .fetch_one(&mut *conn)
            .await?;
        counts.insert(format!("{schema}.{table}"), count);
    }
    Ok(counts)
}

/// Номер последней успешно применённой миграции; 0 — миграций нет.
///
/// # Errors
/// Ошибки запроса.
pub async fn schema_version(conn: &mut PgConnection) -> Result<i64, sqlx::Error> {
    let exists: bool =
        sqlx::query_scalar("SELECT to_regclass('public._sqlx_migrations') IS NOT NULL")
            .fetch_one(&mut *conn)
            .await?;
    if !exists {
        return Ok(0);
    }
    let version: Option<i64> =
        sqlx::query_scalar("SELECT max(version) FROM public._sqlx_migrations WHERE success")
            .fetch_one(&mut *conn)
            .await?;
    Ok(version.unwrap_or(0))
}

/// Временный экземпляр PostgreSQL без сетевого порта: только сокет во временном каталоге.
/// Не связан с рабочим сервером; данные удаляются при остановке.
#[derive(Debug)]
pub struct IsolatedInstance {
    tools: Tools,
    root: PathBuf,
}

/// Пользователь и база временного экземпляра.
const ISOLATED_USER: &str = "verify";
const ISOLATED_DB: &str = "verify";

impl IsolatedInstance {
    /// Создаёт и запускает экземпляр в `root` (каталог должен не существовать).
    ///
    /// # Errors
    /// [`PgError`] — `initdb`, `pg_ctl` или `createdb` завершились с ошибкой.
    pub async fn start(tools: &Tools, root: PathBuf) -> Result<Self, PgError> {
        std::fs::create_dir_all(&root)?;
        let instance = Self {
            tools: tools.clone(),
            root,
        };
        let data = instance.root.join("data");
        let mut init = tools.command("initdb");
        init.arg(format!("--pgdata={}", data.display()))
            .arg(format!("--username={ISOLATED_USER}"))
            .args([
                "--auth=trust",
                "--encoding=UTF8",
                "--no-locale",
                "--no-sync",
            ]);
        tools.run("initdb", init).await?;

        let socket = instance.socket_dir();
        std::fs::create_dir_all(&socket)?;
        let mut ctl = tools.command("pg_ctl");
        ctl.arg("start")
            .arg(format!("--pgdata={}", data.display()))
            .arg(format!("--log={}", instance.root.join("server.log").display()))
            .args(["--wait", "--timeout=60"])
            .arg(format!(
                "--options=-c listen_addresses='' -k {} -c fsync=off -c full_page_writes=off -c shared_buffers=16MB",
                socket.display()
            ));
        tools.run("pg_ctl", ctl).await?;

        let mut create = tools.command("createdb");
        create
            .arg(format!("--host={}", socket.display()))
            .arg(format!("--username={ISOLATED_USER}"))
            .arg(ISOLATED_DB);
        tools.run("createdb", create).await?;
        Ok(instance)
    }

    fn socket_dir(&self) -> PathBuf {
        self.root.join("socket")
    }

    /// Восстанавливает копию без владельцев и прав (роли рабочего сервера здесь не существуют).
    ///
    /// # Errors
    /// [`PgError`] — восстановление не удалось.
    pub async fn restore(&self, file: &Path) -> Result<(), PgError> {
        let mut c = self.tools.command("pg_restore");
        c.args([
            "--exit-on-error",
            "--single-transaction",
            "--no-owner",
            "--no-acl",
        ])
        .arg(format!("--host={}", self.socket_dir().display()))
        .arg(format!("--username={ISOLATED_USER}"))
        .arg(format!("--dbname={ISOLATED_DB}"))
        .arg(file);
        self.tools.run("pg_restore", c).await
    }

    /// Подключение к базе экземпляра.
    ///
    /// # Errors
    /// Ошибки подключения.
    pub async fn connect(&self) -> Result<PgConnection, sqlx::Error> {
        let options = PgConnectOptions::new_without_pgpass()
            .socket(self.socket_dir())
            .username(ISOLATED_USER)
            .database(ISOLATED_DB);
        PgConnection::connect_with(&options).await
    }

    /// Останавливает экземпляр и удаляет его данные.
    pub async fn stop(self) {
        let mut ctl = self.tools.command("pg_ctl");
        ctl.arg("stop")
            .arg(format!("--pgdata={}", self.root.join("data").display()))
            .args(["--mode=fast", "--wait", "--timeout=60"]);
        if let Err(e) = self.tools.run("pg_ctl", ctl).await {
            tracing::warn!(error = %e, "временный экземпляр не остановился штатно");
        }
        // Даём серверу освободить файлы, затем удаляем каталог.
        tokio::time::sleep(Duration::from_millis(100)).await;
        if let Err(e) = std::fs::remove_dir_all(&self.root) {
            tracing::warn!(error = %e, path = %self.root.display(), "не удалось удалить временный экземпляр");
        }
    }
}
