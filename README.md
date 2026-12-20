# Аврора

Долгосрочный проект автономной цифровой личности. Правила работы — `CLAUDE.md`,
требования и архитектура — `docs/`, фактический ход разработки — `process/`.

## Структура

| Путь | Назначение |
|---|---|
| `docs/01-…/10-…` | Проектная документация (источник истины) |
| `process/` | Статус, задачи, решения (ADR), журнал изменений, журналы сессий |
| `core/` | Aurora Core (Rust, крейт `aurora-core`, бинарник `aurora`) |
| `guardian/` | Независимый аварийный контроллер `aurora-guardian` — процесс-родитель `aurora` |
| `admin/` | Утилита владельца `aurora-admin`: ключи и подписанные команды |
| `owner-auth/` | Формат и проверка подписанных команд владельца |
| `audit-chain/` | Журналы с цепочкой хешей (аудит, каталог копий) |
| `secret/` | Секреты: значение без вывода в журналы, загрузка из файла |
| `storage/` | Слой хранения `aurora-storage`: PostgreSQL, миграции, Data Access Layer |
| `identity/` | Идентичность `aurora-identity`: ключ Авроры, подписанная история, проверка целостности |
| `personality/` | Личность `aurora-personality`: черты, ценности, подписанная история, правила изменения |
| `memory/` | Память `aurora-memory`: воспоминания, связи, поиск, проверка, рабочая память |
| `ai/` | `aurora-ai`: единый интерфейс моделей, OpenAI-совместимый адаптер, реестр, контекст, журнал |
| `backup/` | `aurora-backup`: резервные копии, проверка, восстановление, миграции владельцем |
| `web/` | Адаптер веб-канала `aurora-web`: вход владельца, сессии, публичный API, страница `web/ui`, уведомления |
| `configs/` | Конфигурация по окружениям (без секретов) |
| `deployment/` | Docker Compose и развёртывание |
| `scripts/` | Служебные скрипты (проверки, сквозные проверки в контейнерах) |

## Локальная среда (Windows)

Требуется: Rust stable (MSVC), Docker Desktop.

```powershell
# Веб-чат целиком: PostgreSQL в Docker, ключи, ядро, адаптер и страница (нужен ключ модели)
powershell -ExecutionPolicy Bypass -File scripts\web-dev.ps1
# → http://127.0.0.1:8080 (при первом запуске — вход по паролю и TOTP; сейчас по умолчанию без входа)

# Проверки: форматирование, clippy, тесты
powershell -ExecutionPolicy Bypass -File scripts/check.ps1

# Запуск (окружение задаётся явно; остановка — Ctrl+C)
$env:AURORA_ENV = "development"
cargo run --bin aurora

# Образ: tini → aurora-guardian → aurora. Сквозная проверка аварийной остановки (Git Bash)
cargo build -p aurora-admin
docker build -f deployment/Dockerfile -t aurora:dev .
bash scripts/guardian-e2e.sh aurora:dev target/debug/aurora-admin.exe

# Хранилище, резервирование и идентичность: миграции, идентичность, копия, проверка, восстановление (Git Bash)
docker build -f deployment/Dockerfile --target backup -t aurora-backup:dev .
bash scripts/storage-e2e.sh aurora:dev aurora-backup:dev

# Тесты хранилища на настоящем PostgreSQL (без переменной — пропускаются)
$env:AURORA_TEST_DATABASE_URL = "postgres://<пользователь>:<пароль>@127.0.0.1:5432/postgres"
cargo test --workspace --all-features

# PostgreSQL для разработки (нужен .env, см. .env.example)
copy .env.example .env   # затем задать пароли
docker compose --env-file .env -f deployment/docker-compose.dev.yml up -d

# Ядро с базой требует идентичность (docs/03-identity-memory/IDENTITY_V1.md): ключ вне репозитория
cargo run --bin aurora -- identity keygen $env:USERPROFILE\aurora-dev\identity_key
$env:AURORA_IDENTITY_KEY_FILE = "$env:USERPROFILE\aurora-dev\identity_key"
cargo run --bin aurora -- identity init     # один раз
cargo run --bin aurora -- personality init  # один раз: профиль, утверждённый владельцем; затем запуск ядра
cargo run --bin aurora -- memory recall "звёзды"  # память: поиск, запись владельцем, проверка (MEMORY_V1.md §10)
cargo run --bin aurora -- continuity snapshot  # снимок преемственности; compare — сравнение (CONTINUITY_V1.md §6)
```

Рабочий запуск на сервере, секреты, резервирование и команды владельца — `deployment/README.md`.

## Состояние

Реализованы каркас (PHASE-01), центральное ядро (PHASE-02), безопасность и контроль владельца (PHASE-03),
слой хранения и резервирование (PHASE-04), идентичность Авроры (PHASE-05), личность и
характер (PHASE-06), память первой версии (PHASE-07), проверка преемственности (PHASE-08), интеллектуальный
слой (PHASE-09), веб-чат (PHASE-10): адаптер `aurora-web`, страница с PWA, вход по паролю и TOTP, текущая
деятельность, уведомления Web Push, развёртывание `web` + `caddy` с HTTPS. Самостоятельной деятельности
(цели, задачи, агенты, обучение) пока нет — следующий этап PHASE-11. Подробно — `process/PROJECT_STATUS.md`.

Коды выхода `aurora`: `0` — штатное завершение, `78` — ошибка конфигурации, `70` — прочие ошибки.
