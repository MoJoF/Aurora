# Журнал изменений

Формат: `docs/10-project-management/CHANGELOG.md`. Новые записи — сверху.

## 2026-12-09 — PHASE-02 (ветка `phase-02/core`, на проверке)

- **CORE** — Dependency Manager: метод `Component::dependencies`, вычисление порядка запуска, обнаружение
  отсутствующих зависимостей и циклов до вызова любого компонента; ошибка состава даёт код выхода 78.
  Остановка идёт в обратном порядке зависимостей.
- **CORE** — манифест компонента (`ComponentManifest`: id, версия, назначение, зависимости). Трейт `Component`
  вместо `id()` предоставляет `manifest()`; ядро хранит копию манифеста, сделанную при регистрации.
- **CORE** — Event Bus (ADR-0009): события по `CORE_ARCHITECTURE.md` §8.3, ограниченная очередь, фильтры, явное
  сообщение о потерянных событиях. Компонент получает `ComponentContext` в `initialize` и публикует только от
  своего имени; id `core` зарезервирован. Ядро публикует `module.*` и `system.*`.
- **CORE** — идентификаторы корреляции запуска и остановки в событиях и журнале (TASK-0020).
- **CONFIG** — секция `[event_bus] capacity`.
- **CORE** — State Manager: снимок состояния системы и компонентов с номером ревизии; наблюдатели и компоненты
  (через `ComponentContext::state`) читают его без блокировки, в том числе во время работы.
- **TECHNOLOGY** — зависимости `uuid`, `serde_json`.
- **CORE** — наблюдение за работой (ADR-0010): обязательная проверка состояния компонентов, `Degraded`,
  Error Handler (перезапуск временных ошибок в пределах лимита, изоляция остальных), команды управления
  `stop`/`restart`/`disable` через `ControlHandle`; зависимости соблюдаются и во время работы.
- **CONFIG** — секции `[health]` и `[recovery]`; `LauncherSettings::from_config`.
- **TESTING** — 56 новых тестов (всего 88 модульных и 4 интеграционных).

## 2026-12-09 — PHASE-01 (PR #2, слит)

- **CORE** — загрузка конфигурации по окружению (`AURORA_ENV` обязательна, строгая валидация), структурированные
  журналы (JSON/pretty), категории ошибок и коды выхода, трейт `Component`, состояния компонентов и системы
  с проверкой переходов, `Launcher`: запуск по порядку, остановка в обратном порядке с тайм-аутами.
- **CORE** — обработка Ctrl+C и SIGTERM для штатной остановки.
- **INFRASTRUCTURE** — `deployment/Dockerfile` (многоэтапная сборка, непривилегированный пользователь), `.dockerignore`.
- **DEVELOPMENT** — CI: сборка образа, проверка кода 78 без окружения и штатной остановки по SIGTERM. `clippy.toml`.
- **TECHNOLOGY** — ADR-0008: зависимости tokio, serde, toml, tracing, thiserror.
- **TESTING** — 32 модульных и 4 интеграционных теста.

## 2026-12-09 — PHASE-00 (PR #1, слит)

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
