//! Конфигурация guardian (`EMERGENCY_STOP_PROTOCOL.md` §12).
//!
//! Отдельный файл, недоступный процессу `aurora` для записи. Проверяется строго: неизвестные поля,
//! пустой список ключей и недопустимые значения — ошибка запуска.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use aurora_owner_auth::{KeyId, NodeId, OwnerPublicKey, Verifier};
use serde::Deserialize;

/// Переменная окружения с путём к файлу конфигурации.
pub const ENV_VAR_CONFIG: &str = "AURORA_GUARDIAN_CONFIG";

/// Переменные окружения, которые guardian передаёт `aurora` (`AUTHORIZATION_PROCESS.md` §5, ADR-0012).
pub const ENV_AURORA_NODE: &str = "AURORA_NODE";
pub const ENV_AURORA_OWNER_KEYS: &str = "AURORA_OWNER_KEYS";
pub const ENV_AURORA_AUDIT_SOCKET: &str = "AURORA_AUDIT_SOCKET";

/// Путь по умолчанию.
pub const DEFAULT_CONFIG_PATH: &str = "/etc/aurora-guardian/guardian.toml";

/// Ошибка конфигурации.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("не удалось прочитать {path}: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("ошибка формата {path}: {source}")]
    Parse {
        path: PathBuf,
        source: Box<toml::de::Error>,
    },
    #[error("недопустимое значение: {0}")]
    Invalid(String),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    node: NodeId,
    listen: SocketAddr,
    state_dir: PathBuf,
    grace_period_secs: u64,
    #[serde(default)]
    audit_socket: Option<PathBuf>,
    aurora: RawAurora,
    owner_keys: Vec<RawKey>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAurora {
    program: PathBuf,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    uid: Option<u32>,
    #[serde(default)]
    gid: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawKey {
    id: KeyId,
    public_key: String,
}

/// Как запускать `aurora`.
#[derive(Debug, Clone)]
pub struct AuroraLaunch {
    pub program: PathBuf,
    pub args: Vec<String>,
    /// Полный набор переменных окружения процесса: остальные не передаются.
    pub env: BTreeMap<String, String>,
    /// Пользователь и группа ОС. Если заданы — `aurora` запускается под ними, и после аварийной
    /// остановки зачищаются все процессы этого пользователя. Без них зачистки нет (разработка).
    pub user: Option<(u32, u32)>,
}

/// Проверенная конфигурация.
#[derive(Debug, Clone)]
pub struct Config {
    pub node: NodeId,
    pub listen: SocketAddr,
    pub state_dir: PathBuf,
    pub grace_period: Duration,
    /// Сокет приёма записей аудита ядра (ADR-0012); без него ядро не может вести аудит через guardian.
    pub audit_socket: Option<PathBuf>,
    pub aurora: AuroraLaunch,
    pub owner_keys: Vec<(KeyId, OwnerPublicKey)>,
}

/// Наибольший `grace_period`, секунды: аварийная остановка не должна ждать долго.
const MAX_GRACE_SECS: u64 = 120;

impl Config {
    /// Разбирает и проверяет текст конфигурации.
    ///
    /// # Errors
    /// [`ConfigError`] при ошибке формата или недопустимом значении.
    pub fn parse(text: &str, path: &Path) -> Result<Self, ConfigError> {
        let raw: RawConfig = toml::from_str(text).map_err(|source| ConfigError::Parse {
            path: path.to_path_buf(),
            source: Box::new(source),
        })?;

        if !(1..=MAX_GRACE_SECS).contains(&raw.grace_period_secs) {
            return Err(ConfigError::Invalid(format!(
                "grace_period_secs должен быть от 1 до {MAX_GRACE_SECS}"
            )));
        }
        if !raw.state_dir.has_root()
            || !raw.aurora.program.has_root()
            || raw.audit_socket.as_ref().is_some_and(|p| !p.has_root())
        {
            return Err(ConfigError::Invalid(
                "state_dir, audit_socket и aurora.program должны быть абсолютными путями".into(),
            ));
        }
        let user = match (raw.aurora.uid, raw.aurora.gid) {
            (Some(0), _) | (_, Some(0)) => {
                return Err(ConfigError::Invalid(
                    "aurora не может работать от root (uid/gid 0)".into(),
                ));
            }
            (Some(uid), Some(gid)) => Some((uid, gid)),
            (None, None) => None,
            _ => {
                return Err(ConfigError::Invalid(
                    "aurora.uid и aurora.gid задаются вместе".into(),
                ));
            }
        };
        if raw.owner_keys.is_empty() {
            return Err(ConfigError::Invalid(
                "нужен хотя бы один открытый ключ владельца (owner_keys)".into(),
            ));
        }
        let mut owner_keys = Vec::with_capacity(raw.owner_keys.len());
        for key in raw.owner_keys {
            if owner_keys.iter().any(|(id, _)| *id == key.id) {
                return Err(ConfigError::Invalid(format!(
                    "ключ {} указан дважды",
                    key.id
                )));
            }
            let public = OwnerPublicKey::from_base64(&key.public_key)
                .map_err(|e| ConfigError::Invalid(format!("ключ {}: {e}", key.id)))?;
            owner_keys.push((key.id, public));
        }

        // Узел, ключи владельца и сокет аудита ядро получает только от guardian: значения из `aurora.env`
        // с теми же именами заменяются.
        let mut env = raw.aurora.env;
        env.insert(ENV_AURORA_NODE.into(), raw.node.to_string());
        env.insert(
            ENV_AURORA_OWNER_KEYS.into(),
            owner_keys
                .iter()
                .map(|(id, key)| format!("{id}={}", key.to_base64()))
                .collect::<Vec<_>>()
                .join(","),
        );
        env.remove(ENV_AURORA_AUDIT_SOCKET);
        if let Some(socket) = &raw.audit_socket {
            env.insert(ENV_AURORA_AUDIT_SOCKET.into(), socket.display().to_string());
        }

        Ok(Self {
            node: raw.node,
            listen: raw.listen,
            state_dir: raw.state_dir,
            grace_period: Duration::from_secs(raw.grace_period_secs),
            audit_socket: raw.audit_socket,
            aurora: AuroraLaunch {
                program: raw.aurora.program,
                args: raw.aurora.args,
                env,
                user,
            },
            owner_keys,
        })
    }

    /// Читает файл конфигурации.
    ///
    /// # Errors
    /// [`ConfigError`].
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        Self::parse(&text, path)
    }

    /// Проверяющий команд для этого узла.
    #[must_use]
    pub fn verifier(&self) -> Verifier {
        Verifier::new(self.node.clone(), self.owner_keys.iter().cloned())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use aurora_owner_auth::OwnerSigningKey;

    /// Текст корректной конфигурации с указанным открытым ключом.
    pub(crate) fn sample(public_key: &str) -> String {
        format!(
            r#"
node = "aurora-test"
listen = "127.0.0.1:0"
state_dir = "/var/lib/aurora-guardian"
grace_period_secs = 10

[aurora]
program = "/usr/local/bin/aurora"
args = []
env = {{ AURORA_ENV = "production" }}
uid = 10001
gid = 10001

[[owner_keys]]
id = "owner"
public_key = "{public_key}"
"#
        )
    }

    fn public() -> String {
        OwnerSigningKey::generate(KeyId::new("owner").unwrap())
            .unwrap()
            .public_key()
            .to_base64()
    }

    fn parse(text: &str) -> Result<Config, ConfigError> {
        Config::parse(text, Path::new("guardian.toml"))
    }

    #[test]
    fn parses_valid_config() {
        let config = parse(&sample(&public())).unwrap();
        assert_eq!(config.node.as_str(), "aurora-test");
        assert_eq!(config.grace_period, Duration::from_secs(10));
        assert_eq!(config.aurora.user, Some((10001, 10001)));
        assert_eq!(
            config.aurora.env.get("AURORA_ENV").map(String::as_str),
            Some("production")
        );
        assert_eq!(config.owner_keys.len(), 1);
    }

    #[test]
    fn rejects_invalid_values() {
        let good = sample(&public());
        let cases = [
            good.replace("grace_period_secs = 10", "grace_period_secs = 0"),
            good.replace("grace_period_secs = 10", "grace_period_secs = 121"),
            good.replace("uid = 10001", "uid = 0"),
            good.replace("gid = 10001\n", ""),
            good.replace("\"/var/lib/aurora-guardian\"", "\"relative\""),
            good.replace("node = \"aurora-test\"", "node = \"Bad Node\""),
            good.replace(
                "[[owner_keys]]\nid = \"owner\"",
                "[[unused]]\nid = \"owner\"",
            ),
            good.replace(&public_key_line(&good), "public_key = \"AAAA\""),
            good.replace("args = []", "args = []\nunknown = 1"),
            format!(
                "{good}\n[[owner_keys]]\nid = \"owner\"\npublic_key = \"{}\"\n",
                public()
            ),
        ];
        for text in cases {
            assert!(parse(&text).is_err(), "{text}");
        }
    }

    fn public_key_line(text: &str) -> String {
        text.lines()
            .find(|l| l.starts_with("public_key"))
            .unwrap()
            .to_string()
    }

    #[test]
    fn identity_keys_and_audit_socket_are_passed_to_aurora() {
        let key = public();
        let text = sample(&key)
            .replace(
                "grace_period_secs = 10",
                "grace_period_secs = 10
audit_socket = \"/run/aurora-guardian/audit.sock\"",
            )
            .replace(
                "AURORA_ENV = \"production\"",
                "AURORA_ENV = \"production\", AURORA_NODE = \"forged\"",
            );
        let config = parse(&text).unwrap();
        let env = &config.aurora.env;
        assert_eq!(
            env.get(ENV_AURORA_NODE).map(String::as_str),
            Some("aurora-test")
        );
        assert_eq!(
            env.get(ENV_AURORA_OWNER_KEYS).cloned(),
            Some(format!("owner={key}"))
        );
        assert_eq!(
            env.get(ENV_AURORA_AUDIT_SOCKET).map(String::as_str),
            Some("/run/aurora-guardian/audit.sock")
        );
        assert!(
            !parse(&sample(&key))
                .unwrap()
                .aurora
                .env
                .contains_key(ENV_AURORA_AUDIT_SOCKET)
        );
    }

    #[test]
    fn user_is_optional_for_development() {
        let text = sample(&public())
            .replace("uid = 10001\n", "")
            .replace("gid = 10001\n", "");
        assert_eq!(parse(&text).unwrap().aurora.user, None);
    }
}
