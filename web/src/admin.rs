//! Команды владельца на сервере: настройка входа и сессии (`COMMUNICATION_V1.md` §7).
//!
//! Пароль читается с терминала и не попадает ни в аргументы командной строки, ни в историю оболочки. Секрет
//! TOTP показывается один раз: QR-кодом в терминале и строкой `otpauth://` для ручного ввода.

use aurora_storage::Database;
use tracing::info;

use crate::auth::{Accounts, Setup, SetupError};
use crate::cookie;
use crate::error::OpError;
use crate::secretbox::SecretBox;
use crate::settings::{Config, SECRET_DB_PASSWORD, SECRET_WEB_KEY};
use crate::time::format_utc;

/// `aurora-web owner init` и `owner reset`.
///
/// # Errors
/// [`OpError`] — секреты не загружены, база недоступна, пароли не совпали, вход уже настроен.
pub async fn owner(
    config: &Config,
    reset: bool,
    env: impl Fn(&str) -> Option<String>,
) -> Result<(), OpError> {
    let accounts = open_accounts(config, &env).await?;
    let password = ask_password(reset)?;
    let setup = accounts
        .setup(&password, reset)
        .await
        .map_err(setup_error)?;
    print_setup(&setup);
    info!(
        reset,
        "учётные данные владельца заданы, все прежние сессии завершены"
    );
    Ok(())
}

/// `aurora-web sessions list`.
///
/// # Errors
/// [`OpError`] — секреты не загружены или база недоступна.
pub async fn sessions_list(
    config: &Config,
    env: impl Fn(&str) -> Option<String>,
) -> Result<(), OpError> {
    let accounts = open_accounts(config, &env).await?;
    for row in accounts.sessions(100).await? {
        let hash = cookie::to_hex(&row.token_hash);
        println!(
            "{}",
            serde_json::json!({
                "id": hash.chars().take(12).collect::<String>(),
                "created_at": format_utc(row.created_at_ms),
                "last_seen_at": format_utc(row.last_seen_at_ms),
                "expires_at": format_utc(row.expires_at_ms),
                "user_agent": row.user_agent,
            })
        );
    }
    Ok(())
}

/// `aurora-web sessions revoke-all`.
///
/// # Errors
/// [`OpError`] — секреты не загружены или база недоступна.
pub async fn sessions_revoke_all(
    config: &Config,
    env: impl Fn(&str) -> Option<String>,
) -> Result<(), OpError> {
    let accounts = open_accounts(config, &env).await?;
    let revoked = accounts.revoke_all(None).await?;
    println!("{}", serde_json::json!({ "revoked": revoked }));
    info!(revoked, "все сессии завершены");
    Ok(())
}

/// `aurora-web keygen` — новый ключ шифрования секрета TOTP.
///
/// Значение печатается один раз: его сохраняют в файл секрета `AURORA_WEB_KEY_FILE` (права 600). Потеря
/// ключа означает потерю доступа к TOTP — тогда помогает только `owner reset` с новым ключом.
///
/// # Errors
/// [`OpError::Internal`] — генератор случайных чисел недоступен.
pub fn keygen() -> Result<(), OpError> {
    let key = SecretBox::random_key().map_err(|e| OpError::Internal(e.to_string()))?;
    println!("{key}");
    Ok(())
}

/// `aurora-web vapid keygen` — новый ключ VAPID для уведомлений.
///
/// `private_key` сохраняется в секрет `AURORA_WEB_VAPID_KEY_FILE` (права 600); `public_key` — открытая часть,
/// её страница получает через API. Значение показывается один раз.
///
/// # Errors
/// [`OpError::Internal`] — генератор случайных чисел недоступен.
pub fn vapid_keygen() -> Result<(), OpError> {
    let (private, public) = crate::push::keygen().map_err(|e| OpError::Internal(e.to_string()))?;
    println!(
        "{}",
        serde_json::json!({ "private_key": private, "public_key": public })
    );
    Ok(())
}

/// Подключение к базе от роли `aurora_web`.
async fn open_db(
    config: &Config,
    env: &impl Fn(&str) -> Option<String>,
) -> Result<Database, OpError> {
    let password = aurora_secret::load(SECRET_DB_PASSWORD, env)?;
    Ok(Database::connect_with_retry(
        &config.database.connect_options(),
        password.expose(),
        config.database.connect_timeout(),
    )
    .await?)
}

/// Учётные данные с ключом шифрования секрета TOTP.
async fn open_accounts(
    config: &Config,
    env: &impl Fn(&str) -> Option<String>,
) -> Result<Accounts, OpError> {
    let db = open_db(config, env).await?;
    let key_secret = aurora_secret::load(SECRET_WEB_KEY, env)?;
    let key = SecretBox::from_secret(&key_secret)
        .map_err(|e| OpError::Config(format!("{SECRET_WEB_KEY}: {e}")))?;
    Ok(Accounts::new(db, key, config.session.policy()))
}

/// Пароль с терминала, прочитанный дважды.
fn ask_password(reset: bool) -> Result<String, OpError> {
    if reset {
        println!(
            "Новые пароль и секрет TOTP заменят прежние; все сессии будут завершены. \
             Старое приложение-аутентификатор перестанет подходить."
        );
    }
    let first = ask_line("Новый пароль (не короче 12 символов): ")?;
    let second = ask_line("Повторите пароль: ")?;
    if first != second {
        return Err(OpError::Config("пароли не совпадают".into()));
    }
    Ok(first)
}

/// Читает строку с терминала без эха. Если терминала нет (контейнер без TTY, автоматическая проверка),
/// читает из stdin — пароль всё равно не попадает в аргументы командной строки.
fn ask_line(prompt: &str) -> Result<String, OpError> {
    match rpassword::prompt_password(prompt) {
        Ok(value) => Ok(value),
        Err(error) => {
            eprintln!(
                "aurora-web: терминал недоступен ({error}); пароль читается из stdin — \
                 так задают вход автоматические проверки и развёртывание без TTY"
            );
            eprint!("{prompt}");
            let mut line = String::new();
            std::io::stdin().read_line(&mut line)?;
            let value = line.trim_end_matches(['\r', '\n']).to_owned();
            if value.is_empty() {
                return Err(OpError::Config("пустой пароль".into()));
            }
            Ok(value)
        }
    }
}

fn setup_error(error: SetupError) -> OpError {
    match error {
        SetupError::AlreadyConfigured => OpError::Config(error.to_string()),
        SetupError::Password(_) => OpError::Config(error.to_string()),
        SetupError::Storage(inner) => OpError::Storage(inner),
        SetupError::Internal(reason) => OpError::Internal(reason),
    }
}

fn print_setup(setup: &Setup) {
    println!();
    println!("Настройте приложение-аутентификатор: отсканируйте QR-код");
    match qrcode::QrCode::new(setup.otpauth_url.as_bytes()) {
        Ok(code) => {
            let image = code.render::<qrcode::render::unicode::Dense1x2>().build();
            println!("{image}");
        }
        Err(error) => eprintln!("QR-код не построен: {error}"),
    }
    println!(
        "Или введите секрет вручную: {}",
        crate::totp::base32(&setup.secret)
    );
    println!("Адрес: {}", setup.otpauth_url);
    println!();
    println!(
        "Вход разрешён после первого кода: он подтверждает, что приложение настроено. \
         Секрет показывается один раз — сохраните доступ к приложению."
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_errors_map_to_config_and_internal() {
        assert!(matches!(
            setup_error(SetupError::AlreadyConfigured),
            OpError::Config(_)
        ));
        assert!(matches!(
            setup_error(SetupError::Internal("x".into())),
            OpError::Internal(_)
        ));
    }
}
