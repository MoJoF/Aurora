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
| `backup/` | `aurora-backup`: резервные копии, проверка, восстановление, миграции владельцем |
| `configs/` | Конфигурация по окружениям (без секретов) |
| `deployment/` | Docker Compose и развёртывание |
| `scripts/` | Служебные скрипты (проверки, сквозные проверки в контейнерах) |

## Локальная среда (Windows)

Требуется: Rust stable (MSVC), Docker Desktop.

```powershell
# Проверки: форматирование, clippy, тесты
powershell -ExecutionPolicy Bypass -File scripts/check.ps1

# Запуск (окружение задаётся явно; остановка — Ctrl+C)
$env:AURORA_ENV = "development"
cargo run --bin aurora

# Образ: tini → aurora-guardian → aurora. Сквозная проверка аварийной остановки (Git Bash)
cargo build -p aurora-admin
docker build -f deployment/Dockerfile -t aurora:dev .
bash scripts/guardian-e2e.sh aurora:dev target/debug/aurora-admin.exe

# Хранилище и резервирование: миграции, копия, проверка, восстановление (Git Bash)
docker build -f deployment/Dockerfile --target backup -t aurora-backup:dev .
bash scripts/storage-e2e.sh aurora:dev aurora-backup:dev

# Тесты хранилища на настоящем PostgreSQL (без переменной — пропускаются)
$env:AURORA_TEST_DATABASE_URL = "postgres://<пользователь>:<пароль>@127.0.0.1:5432/postgres"
cargo test --workspace --all-features

# PostgreSQL для разработки (нужен .env, см. .env.example)
copy .env.example .env   # затем задать пароли
docker compose --env-file .env -f deployment/docker-compose.dev.yml up -d
```

Рабочий запуск на сервере, секреты, резервирование и команды владельца — `deployment/README.md`.

## Состояние

Реализованы каркас (PHASE-01), центральное ядро (PHASE-02), безопасность и контроль владельца (PHASE-03);
идёт PHASE-04 — слой хранения и резервирование. Функциональность личности, памяти и интеллекта ещё не
реализована — см. `process/PROJECT_STATUS.md`.

Коды выхода `aurora`: `0` — штатное завершение, `78` — ошибка конфигурации, `70` — прочие ошибки.
