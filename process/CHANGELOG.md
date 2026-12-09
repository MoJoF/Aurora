# Журнал изменений

Формат: `docs/10-project-management/CHANGELOG.md`. Новые записи — сверху.

## 2026-12-09

- **PROJECT_MANAGEMENT** — создана папка `process/` с реестрами статуса, задач, решений и журналом (ADR-0001).
- **DOCUMENTATION** — документация разложена по `docs/01-concept` … `docs/10-project-management`,
  содержимое не изменялось (ADR-0004).
- **TECHNOLOGY** — утверждены Rust для ядра и системных сервисов (ADR-0002) и PostgreSQL (ADR-0003).
- **ARCHITECTURE** — ADR-0005 (модульный монолит + отдельный процесс аварийной остановки): предложен и утверждён владельцем.
- **DEVELOPMENT** — ADR-0006 (ветки `phase-XX/...`), ADR-0007 (CI на GitHub Actions, `.github/workflows/ci.yml`).
- **DEVELOPMENT** — создан Cargo workspace (`core/`, крейт `aurora-core`), `rust-toolchain.toml`,
  строгие линты (`unsafe_code = forbid`), release-профиль под слабый VPS, `scripts/check.ps1`.
- **SECURITY** — `.gitignore` для секретов, `.env.example`; в dev-compose PostgreSQL пароль обязателен,
  порт доступен только на 127.0.0.1.
- **INFRASTRUCTURE** — `deployment/docker-compose.dev.yml` (PostgreSQL 18, лимит памяти 256 МБ).
