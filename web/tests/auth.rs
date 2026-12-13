//! Вход владельца, блокировка и сессии на настоящем PostgreSQL
//! (`COMMUNICATION_V1.md` §7, §12; `STORAGE_V1.md` §11).
//!
//! Без `AURORA_TEST_DATABASE_URL` тесты пропускаются; при `AURORA_REQUIRE_DB_TESTS=1` пропуск — ошибка.
//! Время передаётся явно: сроки сессий и блокировки проверяются без ожидания.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::missing_panics_doc)]

use std::time::Duration;

use aurora_secret::Secret;
use aurora_storage::roles::Role;
use aurora_storage::testing::TestDatabase;
use aurora_web::auth::{Accounts, LoginError, MAX_FAILURES, SessionPolicy, SetupError};
use aurora_web::secretbox::SecretBox;
use aurora_web::totp;

const PASSWORD: &str = "правильный-пароль-2026";
const NEW_PASSWORD: &str = "новый-пароль-2027";
const DAY: i64 = 86_400_000;
/// Условное время теста: 2024-01-01T00:00:00Z.
const T: i64 = 1_704_067_200_000;

fn policy() -> SessionPolicy {
    SessionPolicy {
        idle: Duration::from_secs(7 * 86_400),
        max: Duration::from_secs(30 * 86_400),
    }
}

fn code_at(secret: &[u8], now_ms: i64) -> String {
    let secs = u64::try_from(now_ms / 1000).expect("время");
    totp::code(secret, totp::step_at(secs)).expect("код")
}

struct Fixture {
    db: TestDatabase,
    accounts: Accounts,
    secret: zeroize::Zeroizing<Vec<u8>>,
}

async fn fixture() -> Option<Fixture> {
    let db = TestDatabase::migrated().await?;
    let web = db.connect_as(Role::Web).await;
    let key = SecretBox::from_secret(&Secret::new(SecretBox::random_key().expect("ключ")))
        .expect("ключ шифрования");
    let accounts = Accounts::new(web, key, policy());
    let setup = accounts.setup(PASSWORD, false).await.expect("настройка");
    Some(Fixture {
        db,
        accounts,
        secret: setup.secret,
    })
}

#[tokio::test]
async fn owner_init_login_and_code_reuse() {
    let Some(f) = fixture().await else {
        return;
    };
    let wrong = f
        .accounts
        .login(
            "неверный-пароль",
            &code_at(&f.secret, T),
            T,
            Some("203.0.113.7"),
            Some("test-agent"),
        )
        .await;
    assert!(matches!(wrong, Err(LoginError::InvalidCredentials)));

    let login = f
        .accounts
        .login(
            PASSWORD,
            &code_at(&f.secret, T),
            T,
            Some("203.0.113.7"),
            None,
        )
        .await
        .expect("вход");
    assert_eq!(login.token.len(), 32);
    assert!(login.expires_at_ms > T);

    // Каждый код принимается один раз: тот же шаг второй раз не проходит.
    let reused = f
        .accounts
        .login(PASSWORD, &code_at(&f.secret, T), T, None, None)
        .await;
    assert!(matches!(reused, Err(LoginError::InvalidCredentials)));

    // Следующий шаг TOTP — снова вход.
    let next = T + 30_000;
    assert!(
        f.accounts
            .login(PASSWORD, &code_at(&f.secret, next), next, None, None)
            .await
            .is_ok()
    );

    let mut tx = f.db.admin().begin().await.expect("транзакция");
    let events = tx.web().auth_events(20).await.expect("аудит входа");
    let names: Vec<&str> = events.iter().map(|event| event.event.as_str()).collect();
    for expected in ["login_failed", "login_ok", "totp_confirmed"] {
        assert!(names.contains(&expected), "{expected} нет в {names:?}");
    }
    let owner = tx.web().owner().await.expect("owner").expect("настроен");
    assert!(owner.totp_confirmed);
    assert_eq!(owner.failures, 0);
    tx.rollback().await.expect("откат");
    f.db.drop_database().await;
}

#[tokio::test]
async fn five_failures_lock_login_for_a_minute() {
    let Some(f) = fixture().await else {
        return;
    };
    for attempt in 1..=MAX_FAILURES {
        let result = f.accounts.login(PASSWORD, "000000", T, None, None).await;
        assert!(
            matches!(result, Err(LoginError::InvalidCredentials)),
            "попытка {attempt}: {result:?}"
        );
    }
    let locked = f
        .accounts
        .login(PASSWORD, &code_at(&f.secret, T), T, None, None)
        .await;
    assert!(
        matches!(locked, Err(LoginError::Locked { seconds }) if seconds == 60),
        "ожидалась блокировка на минуту: {locked:?}"
    );
    // Блокировка истекла — вход проходит тем же паролем и новым кодом.
    let later = T + 61_000;
    assert!(
        f.accounts
            .login(PASSWORD, &code_at(&f.secret, later), later, None, None)
            .await
            .is_ok()
    );
    let mut tx = f.db.admin().begin().await.expect("транзакция");
    let events = tx.web().auth_events(20).await.expect("аудит входа");
    assert!(
        events.iter().any(|event| event.event == "login_locked"),
        "событие блокировки не записано"
    );
    let owner = tx.web().owner().await.expect("owner").expect("настроен");
    assert_eq!(owner.failures, 0, "успешный вход сбрасывает счётчик");
    assert!(owner.locked_until_ms.is_none());
    tx.rollback().await.expect("откат");
    f.db.drop_database().await;
}

#[tokio::test]
async fn sessions_expire_logout_and_revoke() {
    let Some(f) = fixture().await else {
        return;
    };
    let login = f
        .accounts
        .login(PASSWORD, &code_at(&f.secret, T), T, None, Some("браузер"))
        .await
        .expect("вход");
    let session = f
        .accounts
        .session(&login.token, T + 1000)
        .await
        .expect("проверка")
        .expect("сессия действует");
    assert_eq!(session.user_agent.as_deref(), Some("браузер"));
    assert!(session.expires_at_ms > T + 1000);

    // 8 дней без обращений — сессия завершена, из базы удалена.
    assert!(
        f.accounts
            .session(&login.token, T + 8 * DAY)
            .await
            .expect("проверка")
            .is_none()
    );

    let next = T + 60_000;
    let login = f
        .accounts
        .login(PASSWORD, &code_at(&f.secret, next), next, None, None)
        .await
        .expect("вход");
    assert!(
        f.accounts
            .logout(&login.token, None, None)
            .await
            .expect("выход")
    );
    assert!(
        f.accounts
            .session(&login.token, next + 1000)
            .await
            .expect("проверка")
            .is_none()
    );

    let later = next + 60_000;
    let login = f
        .accounts
        .login(PASSWORD, &code_at(&f.secret, later), later, None, None)
        .await
        .expect("вход");
    assert_eq!(f.accounts.sessions(10).await.expect("сессии").len(), 1);
    assert_eq!(f.accounts.revoke_all(None).await.expect("завершение"), 1);
    assert!(
        f.accounts
            .session(&login.token, later + 1000)
            .await
            .expect("проверка")
            .is_none()
    );
    f.db.drop_database().await;
}

#[tokio::test]
async fn init_is_once_and_reset_replaces_credentials() {
    let Some(f) = fixture().await else {
        return;
    };
    let login = f
        .accounts
        .login(PASSWORD, &code_at(&f.secret, T), T, None, None)
        .await
        .expect("вход");
    assert!(matches!(
        f.accounts.setup(PASSWORD, false).await,
        Err(SetupError::AlreadyConfigured)
    ));

    let setup = f.accounts.setup(NEW_PASSWORD, true).await.expect("сброс");
    assert!(
        f.accounts
            .session(&login.token, T + 1000)
            .await
            .expect("проверка")
            .is_none(),
        "сброс завершает все сессии"
    );

    let later = T + 60_000;
    assert!(
        f.accounts
            .login(
                NEW_PASSWORD,
                &code_at(&setup.secret, later),
                later,
                None,
                None
            )
            .await
            .is_ok()
    );
    // Прежний пароль больше не подходит.
    let old = f
        .accounts
        .login(PASSWORD, &code_at(&setup.secret, later), later, None, None)
        .await;
    assert!(matches!(old, Err(LoginError::InvalidCredentials)));
    f.db.drop_database().await;
}

#[tokio::test]
async fn login_is_not_configured_before_owner_init() {
    let Some(db) = TestDatabase::migrated().await else {
        return;
    };
    let web = db.connect_as(Role::Web).await;
    let key =
        SecretBox::from_secret(&Secret::new(SecretBox::random_key().expect("ключ"))).expect("ключ");
    let accounts = Accounts::new(web, key, policy());
    let result = accounts.login(PASSWORD, "123456", T, None, None).await;
    assert!(matches!(result, Err(LoginError::NotConfigured)));
    db.drop_database().await;
}
