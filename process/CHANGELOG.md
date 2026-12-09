# Журнал изменений

Формат: `docs/10-project-management/CHANGELOG.md`. Новые записи — сверху.

## 2026-12-09 — PHASE-07 (ветка `phase-07/memory`, в работе)

- **MEMORY** — спецификация `MEMORY_V1.md`; решения владельца — ADR-0019, технические — ADR-0020.
- **DOCUMENTATION** — `MVP.md`: модель MVP — DeepSeek по API (решение владельца).

## 2026-12-09 — PHASE-06 (PR #7, слит)

- **DOCUMENTATION** — владелец добавил `docs/CHAT_GPT_DIALOG.md` (исходный диалог об идее проекта).
- **PERSONALITY** — спецификация `PERSONALITY_V1.md`: начальный профиль по выбору владельца, история изменений,
  правила изменения; решения владельца — ADR-0017, технические — ADR-0018.
- **DOCUMENTATION** — проект определения MVP `docs/09-development/MVP.md` (PROPOSED, TASK-0019).
- **DATABASE** — миграция 0003: схема `personality` (история только с добавлением, вершина с изменением
  только своих столбцов).
- **PERSONALITY** — крейт `aurora-personality`: элементы 7 видов, подписанные события (отдельное назначение
  подписи ключа Авроры), правила изменения для владельца и Авроры, полная проверка истории с окном действия
  ключа; начальный профиль, утверждённый владельцем, встроен в программу.
- **IDENTITY** — подписи с назначением (`SignaturePurpose`), время введения и замены версий ключа.
- **CORE** — компонент `personality` (без личности — код 78, при нарушении — 70); команды владельца
  `aurora personality init/show/history/verify/change`.
- **BACKUP** — отметка личности в каталоге, проверка истории личности в копии, предупреждение об откате версии.
- **INFRASTRUCTURE** — сервис `personality-admin`; `storage-e2e.sh` — 20 шагов.
- **TESTING** — 267 тестов на Linux; 15 мутаций защит личности обнаруживаются тестами.

## 2026-12-09 — PHASE-05 (PR #6, слит)

- **IDENTITY** — спецификация `IDENTITY_V1.md`; решения владельца — ADR-0015 (идентичность создаёт владелец,
  история подписывается ключом Авроры), технические — ADR-0016.
- **DATABASE** — миграция 0002: схема `identity` (одна строка идентичности, история только с добавлением,
  права ядра по столбцам), `system.instances.aurora_id`.
- **IDENTITY** — крейт `aurora-identity`: ключ Ed25519, подписанные события с цепочкой SHA-256, полная
  проверка и якорь доверия, создание и смена ключа.
- **CORE** — компонент `identity` (проверка при запуске, регистрация экземпляра с `aurora_id`); `storage`
  передаёт подключение зависимым компонентам; команды владельца `aurora identity keygen/init/show/verify/rotate-key`.
- **BACKUP** — отметка идентичности в каталоге, проверка истории в копии, отказ восстановить чужую идентичность.
- **INFRASTRUCTURE** — секрет `identity_key`, сервис `identity-admin`, инструкции; `storage-e2e.sh` — 18 шагов.
- **TESTING** — 234 теста на Linux (из них 20 на PostgreSQL), в том числе миграция непустой базы.

## 2026-12-09 — PHASE-04 (PR #5, слит)

- **DATABASE** — спецификация `STORAGE_V1.md`, матрица владения данными `DATA_OWNERSHIP.md` (TASK-0018);
  решения владельца — ADR-0013, технические — ADR-0014.
- **DATABASE** — крейт `aurora-storage` (sqlx 0.9): миграция 0001 (схема `system`, `system.instances`, роли
  `aurora_app` и `aurora_backup`), Database Manager, транзакции, классификация ошибок, сверка миграций,
  репозиторий экземпляров с версией записи, пароли ролей через SCRAM-SHA-256.
- **CORE** — компонент `storage`, секция `[database]`; staging/production требуют базу.
- **BACKUP** — `aurora-backup`: копии по снимку, каталог с цепочкой хешей, проверка во временном экземпляре,
  политика хранения, восстановление с сохранением прежней базы, миграции после проверенной копии.
- **SECURITY** — крейт `aurora-secret` (вынесен из ядра); файлы секретов могут быть доступны группе на чтение.
- **CONFIG** — `configs/test.toml` для сквозных проверок.
- **INFRASTRUCTURE** — образ резервирования, PostgreSQL в рабочем compose, секреты, `deployment/README.md`;
  CI: тесты на PostgreSQL и `scripts/storage-e2e.sh`. MSRV 1.94.
- **TESTING** — 206 тестов на Linux (из них 11 на PostgreSQL); сквозные проверки guardian и хранилища.

## 2026-12-09 — PHASE-03 (PR #4, слит)

- **SECURITY** — спецификации `EMERGENCY_STOP_PROTOCOL.md` (TASK-0012) и `AUTHORIZATION_PROCESS.md` (TASK-0017);
  решения владельца — ADR-0011, технические — ADR-0012.
- **SECURITY** — крейт `aurora-owner-auth`: подписанные Ed25519 команды владельца (узел, срок ≤ 5 минут,
  UUIDv7), строгая проверка, кэш повторов, формат ответа.
- **SECURITY** — крейт `aurora-audit-chain`: журнал JSONL с цепочкой SHA-256, проверка, сохранение повреждённого
  журнала.
- **SECURITY** — `aurora-guardian`: родитель процесса ядра от другого пользователя ОС; аварийная остановка
  LEVEL 3 (блокировка сохраняется до остановки, SIGTERM → SIGKILL, группа процессов, все процессы uid ядра),
  снятие блокировки, приём и хранение аудита ядра через unix-сокет.
- **SECURITY** — `aurora-admin`: генерация ключей, подписанные команды guardian и ядру.
- **CORE** — Permission Manager: неизменяемые ограничения, запрет по умолчанию, аудит до выполнения,
  `Authorized<T>` для `ControlHandle::send`; административный канал (`system.status`, `component.*`);
  тип `Secret` и загрузка секретов из `<ИМЯ>_FILE`.
- **CONFIG** — секции `[audit]` и `[admin]`; staging/production требуют аудит через guardian и журналы JSON.
- **INFRASTRUCTURE** — образ: tini → guardian → aurora (uid 10001), capabilities KILL/SETUID/SETGID, порты только
  на 127.0.0.1; `scripts/guardian-e2e.sh` в CI.
- **TESTING** — 172 теста на Linux (Windows: 151, часть тестов только для Unix) и сквозная проверка в контейнере.

## 2026-12-09 — PHASE-02 (PR #3, слит)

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
