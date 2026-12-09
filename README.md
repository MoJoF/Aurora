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

# Запуск
cargo run --bin aurora

# PostgreSQL для разработки (нужен .env, см. .env.example)
copy .env.example .env   # затем задать POSTGRES_PASSWORD
docker compose --env-file .env -f deployment/docker-compose.dev.yml up -d
```

## Состояние

PHASE-00 (подготовка проекта). Функциональность Авроры ещё не реализована — см. `process/PROJECT_STATUS.md`.
