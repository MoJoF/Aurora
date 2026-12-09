//! `aurora-admin` — утилита владельца (ADR-0011, `EMERGENCY_STOP_PROTOCOL.md` §4–5,
//! `AUTHORIZATION_PROCESS.md` §5).
//!
//! Работает на компьютере владельца: создаёт пару ключей, подписывает команды закрытым ключом и
//! отправляет их guardian или ядру (обычно через SSH-туннель). Закрытый ключ компьютер не покидает.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{TcpStream, ToSocketAddrs as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use aurora_owner_auth::{
    Action, ComponentName, CoreAction, Envelope, GuardianAction, KeyId, MAX_REPLY_BYTES, NodeId,
    OwnerSigningKey, Payload, Reason, Reply, ReplyStatus, StopLevel, unix_now,
};

/// Переменная окружения с путём к закрытому ключу.
pub const ENV_KEY: &str = "AURORA_ADMIN_KEY";
/// Переменная окружения с идентификатором узла.
pub const ENV_NODE: &str = "AURORA_ADMIN_NODE";
/// Адрес guardian по умолчанию (конец SSH-туннеля).
pub const DEFAULT_GUARDIAN_ADDRESS: &str = "127.0.0.1:7070";
/// Адрес административного канала ядра по умолчанию.
pub const DEFAULT_CORE_ADDRESS: &str = "127.0.0.1:7071";
/// Срок действия команды, секунды.
pub const COMMAND_VALIDITY_SECS: u64 = 120;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Дольше, чем guardian ждёт исполнения аварийной остановки.
const REPLY_TIMEOUT: Duration = Duration::from_secs(330);

/// Справка.
pub const USAGE: &str = "\
использование:
  aurora-admin keygen --id <id-ключа> --out <файл>
  aurora-admin public-key [--key <файл>]
  aurora-admin guardian status|stop|release [--reason <текст>] [параметры]
  aurora-admin core status|stop|restart|disable [<компонент>] [параметры]

параметры:
  --key <файл>       закрытый ключ (по умолчанию из AURORA_ADMIN_KEY)
  --node <id-узла>   узел (по умолчанию из AURORA_ADMIN_NODE)
  --address <адрес>  guardian: 127.0.0.1:7070, ядро: 127.0.0.1:7071 (конец SSH-туннеля)

stop для guardian — АВАРИЙНАЯ ОСТАНОВКА (LEVEL 3): aurora завершается и не запускается до release.";

/// Куда и с каким ключом отправлять команду.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connection {
    pub key: PathBuf,
    pub node: NodeId,
    pub address: String,
}

/// Разобранная команда.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cli {
    Help,
    Keygen {
        id: KeyId,
        out: PathBuf,
    },
    PublicKey {
        key: PathBuf,
    },
    Guardian {
        connection: Connection,
        action: GuardianAction,
    },
    Core {
        connection: Connection,
        action: CoreAction,
    },
}

#[derive(Default)]
struct Options {
    positional: Vec<String>,
    key: Option<String>,
    node: Option<String>,
    address: Option<String>,
    reason: Option<String>,
    id: Option<String>,
    out: Option<String>,
}

fn options(args: &[String]) -> Result<Options, String> {
    let mut options = Options::default();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let slot = match arg.as_str() {
            "--key" => &mut options.key,
            "--node" => &mut options.node,
            "--address" => &mut options.address,
            "--reason" => &mut options.reason,
            "--id" => &mut options.id,
            "--out" => &mut options.out,
            flag if flag.starts_with("--") => return Err(format!("неизвестный параметр {flag}")),
            _ => {
                options.positional.push(arg.clone());
                continue;
            }
        };
        let value = iter.next().ok_or_else(|| format!("у {arg} нет значения"))?;
        if slot.replace(value.clone()).is_some() {
            return Err(format!("{arg} указан дважды"));
        }
    }
    Ok(options)
}

/// Разбирает аргументы командной строки; `env` — источник переменных окружения.
///
/// # Errors
/// Текст ошибки для пользователя.
pub fn parse(args: &[String], env: impl Fn(&str) -> Option<String>) -> Result<Cli, String> {
    let Some((command, rest)) = args.split_first() else {
        return Ok(Cli::Help);
    };
    let mut o = options(rest)?;
    let key = |o: &Options| {
        o.key
            .clone()
            .or_else(|| env(ENV_KEY))
            .map(PathBuf::from)
            .ok_or_else(|| format!("не указан закрытый ключ (--key или {ENV_KEY})"))
    };
    let connection = |o: &Options, default_address: &str| -> Result<Connection, String> {
        let node = o
            .node
            .clone()
            .or_else(|| env(ENV_NODE))
            .ok_or_else(|| format!("не указан узел (--node или {ENV_NODE})"))?;
        Ok(Connection {
            key: key(o)?,
            node: NodeId::new(node).map_err(|e| e.to_string())?,
            address: o
                .address
                .clone()
                .unwrap_or_else(|| default_address.to_string()),
        })
    };
    let reason = |o: &Options| o.reason.clone().map(Reason::new).transpose();
    let no_extra = |o: &Options, allowed: usize| {
        if o.positional.len() > allowed {
            Err(format!(
                "лишние аргументы: {}",
                o.positional[allowed..].join(" ")
            ))
        } else {
            Ok(())
        }
    };

    match command.as_str() {
        "help" | "--help" | "-h" => Ok(Cli::Help),
        "keygen" => {
            no_extra(&o, 0)?;
            let id = o.id.take().ok_or("не указан --id")?;
            let out = o.out.take().ok_or("не указан --out")?;
            Ok(Cli::Keygen {
                id: KeyId::new(id).map_err(|e| e.to_string())?,
                out: PathBuf::from(out),
            })
        }
        "public-key" => {
            no_extra(&o, 0)?;
            Ok(Cli::PublicKey { key: key(&o)? })
        }
        "guardian" => {
            let action = match o.positional.first().map(String::as_str) {
                Some("status") => GuardianAction::Status,
                Some("stop") => GuardianAction::EmergencyStop {
                    level: StopLevel::LEVEL_3,
                    reason: reason(&o)?,
                },
                Some("release") => GuardianAction::Release {
                    reason: reason(&o)?,
                },
                Some(other) => return Err(format!("неизвестное действие guardian: {other}")),
                None => return Err("не указано действие guardian".into()),
            };
            no_extra(&o, 1)?;
            if matches!(action, GuardianAction::Status) && o.reason.is_some() {
                return Err("--reason не применяется к status".into());
            }
            Ok(Cli::Guardian {
                connection: connection(&o, DEFAULT_GUARDIAN_ADDRESS)?,
                action,
            })
        }
        "core" => {
            if o.reason.is_some() {
                return Err("--reason не применяется к командам ядра".into());
            }
            let component = || -> Result<ComponentName, String> {
                let name = o.positional.get(1).ok_or("не указан компонент")?;
                ComponentName::new(name.clone())
            };
            let action = match o.positional.first().map(String::as_str) {
                Some("status") => {
                    no_extra(&o, 1)?;
                    CoreAction::SystemStatus
                }
                Some("stop") => CoreAction::ComponentStop {
                    component: component()?,
                },
                Some("restart") => CoreAction::ComponentRestart {
                    component: component()?,
                },
                Some("disable") => CoreAction::ComponentDisable {
                    component: component()?,
                },
                Some(other) => return Err(format!("неизвестное действие ядра: {other}")),
                None => return Err("не указано действие ядра".into()),
            };
            no_extra(&o, 2)?;
            Ok(Cli::Core {
                connection: connection(&o, DEFAULT_CORE_ADDRESS)?,
                action,
            })
        }
        other => Err(format!("неизвестная команда {other}")),
    }
}

/// Создаёт пару ключей. Закрытый ключ пишется в новый файл (существующий не перезаписывается),
/// на Unix — с правами `0600`. Возвращает строки для конфигурации guardian.
///
/// # Errors
/// Текст ошибки.
pub fn keygen(id: KeyId, out: &Path) -> Result<String, String> {
    let key = OwnerSigningKey::generate(id).map_err(|e| e.to_string())?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options
        .open(out)
        .map_err(|e| format!("не удалось создать {}: {e}", out.display()))?;
    file.write_all(key.to_secret_file().as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|e| format!("не удалось записать {}: {e}", out.display()))?;
    Ok(owner_key_entry(&key))
}

/// Фрагмент конфигурации guardian с открытым ключом.
#[must_use]
pub fn owner_key_entry(key: &OwnerSigningKey) -> String {
    format!(
        "[[owner_keys]]\nid = \"{}\"\npublic_key = \"{}\"",
        key.id(),
        key.public_key().to_base64()
    )
}

/// Читает закрытый ключ.
///
/// # Errors
/// Текст ошибки (содержимое файла в него не попадает).
pub fn load_key(path: &Path) -> Result<OwnerSigningKey, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("не удалось прочитать ключ {}: {e}", path.display()))?;
    OwnerSigningKey::from_secret_file(&text).map_err(|e| format!("ключ {}: {e}", path.display()))
}

/// Подписывает команду: строка конверта для отправки.
///
/// # Errors
/// Текст ошибки.
pub fn sign<A: Action>(key: &OwnerSigningKey, node: &NodeId, action: A) -> Result<String, String> {
    let payload = Payload::new(node.clone(), action, unix_now(), COMMAND_VALIDITY_SECS);
    Envelope::sign(key, &payload)
        .and_then(|envelope| envelope.to_line())
        .map_err(|e| e.to_string())
}

/// Отправляет строку и читает одну строку ответа.
///
/// # Errors
/// Текст ошибки соединения или формата ответа.
pub fn send(address: &str, line: &str) -> Result<Reply, String> {
    let target = address
        .to_socket_addrs()
        .map_err(|e| format!("адрес {address}: {e}"))?
        .next()
        .ok_or_else(|| format!("адрес {address} не найден"))?;
    let mut stream = TcpStream::connect_timeout(&target, CONNECT_TIMEOUT)
        .map_err(|e| format!("нет соединения с {address}: {e} (открыт ли SSH-туннель?)"))?;
    stream
        .set_read_timeout(Some(REPLY_TIMEOUT))
        .and_then(|()| stream.set_write_timeout(Some(CONNECT_TIMEOUT)))
        .map_err(|e| e.to_string())?;
    stream
        .write_all(format!("{line}\n").as_bytes())
        .map_err(|e| format!("запрос не отправлен: {e}"))?;
    let limit = u64::try_from(MAX_REPLY_BYTES).unwrap_or(u64::MAX) + 1;
    let mut response = Vec::new();
    BufReader::new(stream.take(limit))
        .read_until(b'\n', &mut response)
        .map_err(|e| format!("ответ не получен: {e}"))?;
    if response.last() != Some(&b'\n') {
        return Err("ответ оборван или слишком большой".into());
    }
    serde_json::from_slice(&response).map_err(|e| format!("некорректный ответ: {e}"))
}

/// Текст ответа для владельца.
#[must_use]
pub fn render(reply: &Reply) -> String {
    let status = match reply.status {
        ReplyStatus::Ok => "OK",
        ReplyStatus::Rejected => "ОТКЛОНЕНО",
        ReplyStatus::Error => "ОШИБКА",
    };
    let mut text = format!("{status}: {}", reply.message);
    if !reply.data.is_null() {
        text.push('\n');
        text.push_str(&serde_json::to_string_pretty(&reply.data).unwrap_or_default());
    }
    if let Some(head) = &reply.audit_head {
        text.push_str(&format!(
            "\nголова журнала: запись {}, хеш {} — сохраните для сверки",
            head.seq, head.hash
        ));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurora_owner_auth::Verifier;
    use std::net::TcpListener;

    fn args(text: &str) -> Vec<String> {
        text.split_whitespace().map(String::from).collect()
    }

    fn env(name: &str) -> Option<String> {
        match name {
            ENV_KEY => Some("/keys/owner.key".into()),
            ENV_NODE => Some("aurora-vps-1".into()),
            _ => None,
        }
    }

    fn no_env(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn parses_guardian_commands_with_defaults_from_environment() {
        let Cli::Guardian { connection, action } =
            parse(&args("guardian stop --reason тест"), env).unwrap()
        else {
            panic!("ожидалась команда guardian");
        };
        assert_eq!(connection.address, DEFAULT_GUARDIAN_ADDRESS);
        assert_eq!(connection.node.as_str(), "aurora-vps-1");
        assert_eq!(connection.key, PathBuf::from("/keys/owner.key"));
        assert_eq!(
            action,
            GuardianAction::EmergencyStop {
                level: StopLevel::LEVEL_3,
                reason: Some(Reason::new("тест").unwrap())
            }
        );
        assert!(matches!(
            parse(
                &args("guardian release --node n1 --key k --address 10.0.0.1:1"),
                no_env
            )
            .unwrap(),
            Cli::Guardian {
                action: GuardianAction::Release { reason: None },
                ..
            }
        ));
    }

    #[test]
    fn parses_core_commands() {
        let Cli::Core { connection, action } = parse(&args("core restart memory"), env).unwrap()
        else {
            panic!("ожидалась команда ядра");
        };
        assert_eq!(connection.address, DEFAULT_CORE_ADDRESS);
        assert_eq!(
            action,
            CoreAction::ComponentRestart {
                component: ComponentName::new("memory").unwrap()
            }
        );
        assert!(matches!(
            parse(&args("core status"), env).unwrap(),
            Cli::Core {
                action: CoreAction::SystemStatus,
                ..
            }
        ));
    }

    #[test]
    fn rejects_invalid_usage() {
        for (line, environment) in [
            ("guardian", env as fn(&str) -> Option<String>),
            ("guardian destroy", env),
            ("guardian status --reason x", env),
            ("guardian stop", no_env),
            ("core stop", env),
            ("core status extra", env),
            ("core stop a b", env),
            ("core stop a --reason x", env),
            ("keygen --id owner", env),
            ("keygen --id BAD --out f", env),
            ("guardian stop --node", env),
            ("guardian stop --node a --node b", env),
            ("guardian stop --force", env),
            ("unknown", env),
        ] {
            assert!(parse(&args(line), environment).is_err(), "{line}");
        }
        assert_eq!(parse(&[], env).unwrap(), Cli::Help);
    }

    #[test]
    fn keygen_creates_usable_key_and_never_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("owner.key");
        let entry = keygen(KeyId::new("owner").unwrap(), &path).unwrap();
        let key = load_key(&path).unwrap();
        assert!(entry.contains(&key.public_key().to_base64()));
        assert!(!entry.contains(key.to_secret_file().split_whitespace().nth(2).unwrap()));
        assert!(keygen(KeyId::new("owner").unwrap(), &path).is_err());
        assert_eq!(load_key(&path).unwrap().public_key(), key.public_key());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn signed_command_round_trip_over_tcp() {
        let key = OwnerSigningKey::generate(KeyId::new("owner").unwrap()).unwrap();
        let node = NodeId::new("aurora-vps-1").unwrap();
        let verifier = Verifier::new(node.clone(), [(key.id().clone(), key.public_key())]);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let command = verifier
                .verify::<GuardianAction>(line.trim_end().as_bytes(), unix_now())
                .unwrap();
            let reply = Reply::new(ReplyStatus::Ok, format!("{:?}", command.action));
            let mut stream = stream;
            writeln!(stream, "{}", serde_json::to_string(&reply).unwrap()).unwrap();
        });
        let line = sign(&key, &node, GuardianAction::Status).unwrap();
        let reply = send(&address, &line).unwrap();
        server.join().unwrap();
        assert_eq!(reply.status, ReplyStatus::Ok);
        assert_eq!(reply.message, "Status");
        assert!(render(&reply).starts_with("OK: Status"));
    }

    #[test]
    fn connection_failure_is_reported() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        drop(listener);
        assert!(send(&address, "{}").unwrap_err().contains("нет соединения"));
    }
}
