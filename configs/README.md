# configs/

Конфигурация отделена от кода (`CODING_STANDARDS.md` §16, `CORE_ARCHITECTURE.md` §18).

## Правила

- Окружения: `development`, `test`, `staging`, `production` (выбор — переменная `AURORA_ENV`).
- Секреты **никогда** не хранятся в этом каталоге и в Git: только переменные окружения / `.env`
  (локально) и хранилище секретов (production, TBD).
- Шаблон локальных переменных: `/.env.example`.
- Критические параметры не могут изменяться Авророй самостоятельно.

## Формат

Файл `<окружение>.toml`; окружение выбирается переменной `AURORA_ENV` (обязательна),
каталог — `AURORA_CONFIG_DIR` (по умолчанию `configs`). Реализация — `core/src/config.rs`.

```toml
environment = "development"      # обязан совпадать с AURORA_ENV

[logging]
level = "debug"                  # trace | debug | info | warn | error
format = "pretty"                # pretty | json

[shutdown]
component_timeout_secs = 10      # 1..=300, тайм-аут initialize/start/stop одного компонента

[event_bus]
capacity = 1024                  # 16..=65536, ёмкость очереди событий

[health]
check_interval_secs = 10         # 1..=3600, интервал проверки состояния компонентов

[recovery]
max_restarts = 3                 # 0..=100, автоматических перезапусков компонента за окно (0 — не перезапускать)
window_secs = 600                # 1..=86400, окно подсчёта перезапусков
```

Неизвестные поля, отсутствующие секции и значения вне диапазона — ошибка запуска (код 78).
Есть файлы `development.toml` и `production.toml`; `test`/`staging` — TBD, будут добавлены при появлении этих окружений.

Полноценный Configuration Manager (версии, откат, защита критических параметров) — PHASE-02.
