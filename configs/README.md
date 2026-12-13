# configs/

Конфигурация отделена от кода (`CODING_STANDARDS.md` §16, `CORE_ARCHITECTURE.md` §18).

## Правила

- Окружения: `development`, `test`, `staging`, `production` (выбор — переменная `AURORA_ENV`).
- Секреты **никогда** не хранятся в этом каталоге и в Git. Ядро читает секрет `<ИМЯ>` из файла, путь к
  которому задан в `<ИМЯ>_FILE` (Docker secrets; на Unix права 400, 440, 600 или 640: остальным — ничего, группе — только чтение), либо из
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

[database]
enabled = false                  # PostgreSQL (STORAGE_V1.md §9); staging/production — только true
host = "127.0.0.1"               # host, name, user обязательны при enabled = true
port = 5432
name = "aurora_dev"
user = "aurora_app"              # роль ядра: без DELETE и DDL
max_connections = 4              # 1..=32
connect_timeout_secs = 5         # ожидание базы при запуске; меньше shutdown.component_timeout_secs
statement_timeout_secs = 30      # 1..=600, предел одного запроса
```

Пароля в конфигурации нет: секрет `AURORA_DB_PASSWORD` (`AURORA_DB_PASSWORD_FILE`). Поле `password` в файле —
ошибка запуска.

В staging/production журналы должны быть в формате `json`, аудит — через guardian (ADR-0012), база включена.
Узел и открытые ключи владельца для административного канала задаёт guardian через `AURORA_NODE` и
`AURORA_OWNER_KEYS`; формат `guardian.toml` — `guardian/README.md`.

Неизвестные поля, отсутствующие секции и значения вне диапазона — ошибка запуска (код 78).
Есть файлы `development.toml`, `test.toml` (сквозные проверки в контейнере: как production, но без базы) и
`production.toml`; `staging` — TBD, будет добавлен при появлении этого окружения.

Полноценный Configuration Manager (версии, откат, защита критических параметров) — TASK-0031.

## web/ — конфигурация адаптера веб-канала

Адаптер `aurora-web` — отдельный процесс (`COMMUNICATION_V1.md` §10, ADR-0025); у него свой каталог
`configs/web/<окружение>.toml`, который выбирается тем же `AURORA_ENV`, а каталог задаётся
`AURORA_WEB_CONFIG_DIR` (по умолчанию `configs/web`). Отличия от конфигурации ядра:

- `[server]` — `listen`, `auth` (`password` — по умолчанию; `none` — без входа, только loopback в
  development/test, ADR-0027), `public_origin` (в staging/production только `https://`, без пути и
  завершающей косой черты), `allowed_origins` (дополнительные адреса страницы; в разработке —
  `http://localhost:8080`, чтобы чат открывался и по `localhost`, и по `127.0.0.1`), `ui_dir` (каталог
  страницы) и `body_limit_bytes`;
- `[core]` — адрес внутреннего API ядра во внутренней сети Docker и ожидание ответа (`timeout_secs` больше
  суммы ожиданий ядра: ответ модели приходит целиком);
- `[session]` — сроки сессий: `idle_days` (по умолчанию 7) и `max_days` (30);
- `[database]` — только роль `aurora_web` (другая роль — ошибка запуска): адаптер не имеет доступа к данным
  Авроры.

Секреты адаптера: `AURORA_CHANNEL_WEB_TOKEN` (тот же, что у ядра), `AURORA_WEB_KEY` (ключ шифрования секрета
TOTP; создаёт `aurora-web keygen`), `AURORA_WEB_DB_PASSWORD`. Формат и правила те же, что для ядра.
