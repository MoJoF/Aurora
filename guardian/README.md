# aurora-guardian

Независимый аварийный контроллер Авроры: процесс-родитель `aurora`, хранит аварийное состояние вне Авроры,
принимает подписанные команды владельца, выполняет аварийную остановку (LEVEL 3) и не даёт `aurora`
запуститься, пока владелец не снимет блокировку.

Протокол — `docs/07-security/EMERGENCY_STOP_PROTOCOL.md`; решения — ADR-0011, ADR-0012.

## Запуск

```text
aurora-guardian [--config <путь>]          # путь также из AURORA_GUARDIAN_CONFIG,
                                           # по умолчанию /etc/aurora-guardian/guardian.toml
aurora-guardian verify-audit <файл>        # проверка цепочки аварийного журнала
```

Коды выхода: 0 — штатно; 78 — ошибка конфигурации; 70 — внутренняя ошибка; иначе — код выхода `aurora`,
если она завершилась сама (перезапуск выполняет политика контейнера).

## Конфигурация

Файл принадлежит `root` и недоступен `aurora` для записи. Неизвестные поля — ошибка.

```toml
node = "aurora-vps-1"                 # идентификатор узла; команды для других узлов отклоняются
listen = "0.0.0.0:7070"               # в контейнере; наружу порт публикуется только на 127.0.0.1 хоста
state_dir = "/var/lib/aurora-guardian" # состояние, кэш повторов, аварийный журнал (права 0700)
grace_period_secs = 10                # ожидание штатной остановки перед SIGKILL, 1–120
audit_socket = "/run/aurora-guardian/audit.sock"  # приём аудита ядра (ADR-0012); только Unix

[aurora]
program = "/usr/local/bin/aurora"     # абсолютный путь
args = []
env = { AURORA_ENV = "production", AURORA_CONFIG_DIR = "/etc/aurora/configs", AURORA_DB_PASSWORD_FILE = "/run/secrets/db_app_password", AURORA_IDENTITY_KEY_FILE = "/run/secrets/identity_key", AURORA_DEEPSEEK_API_KEY_FILE = "/run/secrets/deepseek_api_key" }  # полный набор переменных
uid = 10001                           # пользователь aurora; без uid/gid нет смены пользователя и зачистки
gid = 10001

[[owner_keys]]                        # хотя бы один; несколько — для смены ключа без перерыва
id = "owner-2026"
public_key = "<base64 открытого ключа из aurora-admin keygen>"
```

## Файлы в `state_dir`

| Файл | Назначение |
|---|---|
| `state.json` | `running` / `locked`; повреждённый файл считается `locked` |
| `replay.json` | Идентификаторы исполненных команд до истечения их срока |
| `emergency-audit.jsonl` | Аварийный журнал с цепочкой SHA-256; нарушенный журнал сохраняется как `*.broken-<время>` |
| `core-audit.jsonl` | Записи аудита ядра (решения авторизации и результаты операций) с цепочкой SHA-256; предел 100 МиБ |

## Что guardian передаёт `aurora`

`AURORA_NODE`, `AURORA_OWNER_KEYS` (`id=ключ,...`) и `AURORA_AUDIT_SOCKET` задаются guardian из его конфигурации
и заменяют одноимённые значения из `aurora.env`: узел и ключи владельца ядро получает только отсюда.

## Проверки

`cargo test -p aurora-guardian`: модульные тесты и испытания протокола (`tests/emergency.rs`).
Испытания с процессами выполняются только на Unix (CI ubuntu).
