//! Защита секретов (`SECURITY.md` §18, `AUDIT_AND_PRIVACY.md` §22, TASK-0039). Вынесено из ядра (ADR-0014).
//!
//! Секреты не хранятся в коде и конфигурации репозитория. Ядро получает их при запуске: из файла,
//! путь к которому задан в `<ИМЯ>_FILE` (Docker secrets; права только для владельца и, при необходимости, чтение для группы), либо из
//! переменной `<ИМЯ>`. Значение оборачивается в [`Secret`]: оно не выводится в журналы и сообщения
//! об ошибках, не сериализуется и стирается из памяти при удалении.

use std::fmt;
use std::path::Path;

use zeroize::{Zeroize, Zeroizing};

/// Наибольший размер секрета.
const MAX_SECRET_BYTES: u64 = 64 * 1024;

/// Секретная строка. `Debug` и `Display` выводят `<скрыто>`; доступ к значению — только [`Secret::expose`].
#[derive(Clone)]
pub struct Secret(Zeroizing<String>);

impl Secret {
    /// Оборачивает значение.
    #[must_use]
    pub fn new(value: String) -> Self {
        Self(Zeroizing::new(value))
    }

    /// Значение секрета. Вызов должен быть рядом с местом использования (подключение, подпись),
    /// а результат — не сохраняться и не выводиться.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<скрыто>)")
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<скрыто>")
    }
}

/// Ошибка загрузки секрета. Значение секрета в неё не попадает.
#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    #[error("секрет {name} не задан (ни {name}_FILE, ни {name})")]
    Missing { name: String },
    #[error("секрет {name} задан дважды ({name}_FILE и {name}) — оставьте один источник")]
    Ambiguous { name: String },
    #[error("секрет {name}: не удалось прочитать файл {path}: {source}")]
    Read {
        name: String,
        path: String,
        source: std::io::Error,
    },
    #[error("секрет {name}: файл больше {MAX_SECRET_BYTES} байт")]
    TooLarge { name: String },
    #[error("секрет {name} пуст")]
    Empty { name: String },
    #[cfg(unix)]
    #[error(
        "секрет {name}: файл {path} доступен другим пользователям или группе на запись (права {mode:o}); допустимо 400, 440, 600, 640"
    )]
    Permissions {
        name: String,
        path: String,
        mode: u32,
    },
}

/// Загружает секрет `name` из `<name>_FILE` или `<name>`; `env` — источник переменных окружения.
///
/// # Errors
/// [`SecretError`] — секрет отсутствует, задан дважды, пуст, слишком велик, файл не читается или,
/// на Unix, доступен остальным пользователям или группе на запись.
pub fn load(name: &str, env: impl Fn(&str) -> Option<String>) -> Result<Secret, SecretError> {
    let file = env(&format!("{name}_FILE")).filter(|v| !v.is_empty());
    let value = env(name).map(Zeroizing::new).filter(|v| !v.is_empty());
    let mut secret = match (file, value) {
        (Some(_), Some(_)) => return Err(SecretError::Ambiguous { name: name.into() }),
        (None, None) => return Err(SecretError::Missing { name: name.into() }),
        (None, Some(value)) => value,
        (Some(path), None) => read_file(name, Path::new(&path))?,
    };
    // Перевод строки в конце файла не является частью секрета.
    while secret.ends_with('\n') || secret.ends_with('\r') {
        secret.pop();
    }
    if secret.is_empty() {
        return Err(SecretError::Empty { name: name.into() });
    }
    let value = std::mem::take(&mut *secret);
    Ok(Secret::new(value))
}

fn read_file(name: &str, path: &Path) -> Result<Zeroizing<String>, SecretError> {
    let read_error = |source| SecretError::Read {
        name: name.into(),
        path: path.display().to_string(),
        source,
    };
    let meta = std::fs::metadata(path).map_err(read_error)?;
    if meta.len() > MAX_SECRET_BYTES {
        return Err(SecretError::TooLarge { name: name.into() });
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = meta.permissions().mode() & 0o777;
        // Остальным — никаких прав; группе — только чтение: группа определяет, какие контейнеры
        // (пользователи) могут читать общий секрет (deployment/README.md).
        if mode & 0o037 != 0 {
            return Err(SecretError::Permissions {
                name: name.into(),
                path: path.display().to_string(),
                mode,
            });
        }
    }
    let mut bytes = std::fs::read(path).map_err(read_error)?;
    let text = String::from_utf8(std::mem::take(&mut bytes)).map_err(|e| {
        let mut bytes = e.into_bytes();
        bytes.zeroize();
        read_error(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "файл не в UTF-8",
        ))
    })?;
    Ok(Zeroizing::new(text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const VALUE: &str = "s3cr3t-значение";

    fn env(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |name| map.get(name).cloned()
    }

    fn secret_file(dir: &Path, content: &str) -> String {
        let path = dir.join("secret");
        std::fs::write(&path, content).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        path.display().to_string()
    }

    #[test]
    fn secret_is_never_printed() {
        let secret = Secret::new(VALUE.into());
        assert!(!format!("{secret:?}").contains(VALUE));
        assert!(!format!("{secret}").contains(VALUE));
        assert_eq!(secret.expose(), VALUE);
    }

    #[test]
    fn loads_from_file_and_trims_newline() {
        let dir = tempfile::tempdir().unwrap();
        let path = secret_file(dir.path(), &format!("{VALUE}\n"));
        let secret = load("DB_PASSWORD", env(&[("DB_PASSWORD_FILE", &path)])).unwrap();
        assert_eq!(secret.expose(), VALUE);
    }

    #[test]
    fn loads_from_variable() {
        let secret = load("TOKEN", env(&[("TOKEN", VALUE)])).unwrap();
        assert_eq!(secret.expose(), VALUE);
    }

    #[test]
    fn rejects_missing_ambiguous_empty_and_unreadable() {
        assert!(matches!(
            load("X", env(&[])),
            Err(SecretError::Missing { .. })
        ));
        assert!(matches!(
            load("X", env(&[("X", "a"), ("X_FILE", "/p")])),
            Err(SecretError::Ambiguous { .. })
        ));
        let dir = tempfile::tempdir().unwrap();
        let empty = secret_file(dir.path(), "\n");
        assert!(matches!(
            load("X", env(&[("X_FILE", &empty)])),
            Err(SecretError::Empty { .. })
        ));
        let missing = dir.path().join("absent").display().to_string();
        assert!(matches!(
            load("X", env(&[("X_FILE", &missing)])),
            Err(SecretError::Read { .. })
        ));
    }

    #[test]
    fn errors_do_not_contain_the_value() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big");
        std::fs::write(&path, VALUE.repeat(10_000)).unwrap();
        let error = load("X", env(&[("X_FILE", &path.display().to_string())])).unwrap_err();
        assert!(!error.to_string().contains(VALUE));
        assert!(!format!("{error:?}").contains(VALUE));
    }

    #[cfg(unix)]
    #[test]
    fn world_readable_file_is_rejected() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = secret_file(dir.path(), VALUE);
        for mode in [0o644, 0o604, 0o660, 0o620, 0o610] {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            assert!(
                matches!(
                    load("X", env(&[("X_FILE", &path)])),
                    Err(SecretError::Permissions { .. })
                ),
                "права {mode:o} должны быть отклонены"
            );
        }
        for mode in [0o400, 0o440, 0o600, 0o640] {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            assert!(
                load("X", env(&[("X_FILE", &path)])).is_ok(),
                "права {mode:o}"
            );
        }
    }
}
