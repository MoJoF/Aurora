# Аврора

Долгосрочный проект автономной цифровой личности. Правила работы — `CLAUDE.md`,
требования и архитектура — `docs/`, фактический ход разработки — `process/`.

## Структура

| Путь | Назначение |
|---|---|
| `docs/01-…/10-…` | Проектная документация (источник истины) |
| `process/` | Статус, задачи, решения (ADR), журнал изменений, журналы сессий |
| `core/` | Aurora Core (Rust, крейт `aurora-core`, бинарник `aurora`) |
| `configs/` | Конфигурация по окружениям (без секретов) |
| `deployment/` | Docker Compose и развёртывание |
| `scripts/` | Служебные скрипты (проверки) |

## Локальная среда (Windows)

Требуется: Rust stable (MSVC), Docker Desktop.

```powershell
# Проверки: форматирование, clippy, тесты
powershell -ExecutionPolicy Bypass -File scripts/check.ps1

# Запуск (окружение задаётся явно; остановка — Ctrl+C)
$env:AURORA_ENV = "development"
cargo run --bin aurora

# Образ и запуск в Docker (остановка — docker stop, SIGTERM)
docker build -f deployment/Dockerfile -t aurora-core:dev .
docker run --rm -e AURORA_ENV=production aurora-core:dev

# PostgreSQL для разработки (нужен .env, см. .env.example)
copy .env.example .env   # затем задать POSTGRES_PASSWORD
docker compose --env-file .env -f deployment/docker-compose.dev.yml up -d
```

## Состояние

PHASE-01 (базовый каркас): ядро запускается, читает конфигурацию, ведёт журналы и штатно
останавливается. Функциональность личности, памяти и интеллекта ещё не реализована — см. `process/PROJECT_STATUS.md`.

Коды выхода `aurora`: `0` — штатное завершение, `78` — ошибка конфигурации, `70` — прочие ошибки.
