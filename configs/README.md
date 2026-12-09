# configs/

Конфигурация отделена от кода (`CODING_STANDARDS.md` §16, `CORE_ARCHITECTURE.md` §18).

## Правила

- Окружения: `development`, `test`, `staging`, `production` (выбор — переменная `AURORA_ENV`).
- Секреты **никогда** не хранятся в этом каталоге и в Git. Ядро читает секрет `<ИМЯ>` из файла, путь к
  которому задан в `<ИМЯ>_FILE` (Docker secrets; на Unix файл должен иметь права 600 или 400), либо из
  переменной `<ИМЯ>` — не обоих сразу (`core/src/secret.rs`). Значение не выводится в журналы и ошибки.
  Хранилище секретов для production — TBD.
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

[audit]
sink = "file"                    # file | guardian; staging/production — только guardian
file_path = "data/audit/core-audit.jsonl"  # только для sink = "file"; для guardian сокет передаёт guardian (AURORA_AUDIT_SOCKET)

[admin]
enabled = false                  # административный канал подписанных команд владельца
listen = "127.0.0.1:7071"        # обязателен при enabled = true
```

В staging/production журналы должны быть в формате `json`, аудит — через guardian (ADR-0012).
Узел и открытые ключи владельца для административного канала задаёт guardian через `AURORA_NODE` и
`AURORA_OWNER_KEYS`; формат `guardian.toml` — `guardian/README.md`.

Неизвестные поля, отсутствующие секции и значения вне диапазона — ошибка запуска (код 78).
Есть файлы `development.toml` и `production.toml`; `test`/`staging` — TBD, будут добавлены при появлении этих окружений.

Полноценный Configuration Manager (версии, откат, защита критических параметров) — TASK-0031.
