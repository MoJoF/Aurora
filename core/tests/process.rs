//! Интеграционные проверки процесса `aurora`: запуск с некорректной конфигурацией
//! должен завершаться понятной ошибкой и кодом 78, а не стартовать с умолчаниями.

// Тестовый файл: паника на сбое вспомогательных операций — ожидаемое поведение теста.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_aurora");

fn run_aurora(env: Option<&str>, config_dir: &Path) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.env_remove("AURORA_ENV")
        .env("AURORA_CONFIG_DIR", config_dir);
    if let Some(env) = env {
        cmd.env("AURORA_ENV", env);
    }
    cmd.output().expect("не удалось запустить процесс aurora")
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn refuses_to_start_without_environment() {
    let dir = tempfile::tempdir().unwrap();
    let out = run_aurora(None, dir.path());
    assert_eq!(out.status.code(), Some(78), "{}", stderr(&out));
    assert!(stderr(&out).contains("AURORA_ENV"));
}

#[test]
fn refuses_unknown_environment() {
    let dir = tempfile::tempdir().unwrap();
    let out = run_aurora(Some("prod"), dir.path());
    assert_eq!(out.status.code(), Some(78), "{}", stderr(&out));
}

#[test]
fn refuses_missing_config_file() {
    let dir = tempfile::tempdir().unwrap();
    let out = run_aurora(Some("staging"), dir.path());
    assert_eq!(out.status.code(), Some(78), "{}", stderr(&out));
    assert!(stderr(&out).contains("staging.toml"));
}

#[test]
fn refuses_config_of_another_environment() {
    let dir = tempfile::tempdir().unwrap();
    let text = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../configs/development.toml"),
    )
    .unwrap();
    // Файл production.toml, который объявляет development, — признак ошибки развёртывания.
    std::fs::write(dir.path().join("production.toml"), text).unwrap();
    let out = run_aurora(Some("production"), dir.path());
    assert_eq!(out.status.code(), Some(78), "{}", stderr(&out));
}
