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
| `configs/` | Конфигурация по окружениям (без секретов) |
| `deployment/` | Docker Compose и развёртывание |
| `scripts/` | Служебные скрипты (проверки, сквозная проверка контейнера) |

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

# PostgreSQL для разработки (нужен .env, см. .env.example)
copy .env.example .env   # затем задать POSTGRES_PASSWORD
docker compose --env-file .env -f deployment/docker-compose.dev.yml up -d
```

Рабочий запуск на сервере и управление владельца — `deployment/docker-compose.prod.yml`,
`guardian/README.md`, `docs/07-security/EMERGENCY_STOP_PROTOCOL.md`.

## Состояние

Реализованы каркас (PHASE-01), центральное ядро (PHASE-02); идёт PHASE-03 — безопасность и контроль владельца
(аварийная остановка готова). Функциональность личности, памяти и интеллекта ещё не реализована —
см. `process/PROJECT_STATUS.md`.

Коды выхода `aurora`: `0` — штатное завершение, `78` — ошибка конфигурации, `70` — прочие ошибки.
