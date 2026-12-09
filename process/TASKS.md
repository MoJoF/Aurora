# Реестр задач — фактический

Формат: `docs/10-project-management/TASKS.md`. Статусы: BACKLOG, READY, IN_PROGRESS, BLOCKED,
REVIEW, COMPLETED, DEFERRED. COMPLETED ставится только после проверки.

## PHASE-00 — Подготовка проекта

| ID | Задача | Тип | Приоритет | Статус | Проверка / примечание |
|---|---|---|---|---|---|
| TASK-0001 | Изучить CLAUDE.md и документацию | ARCHITECTURE | HIGH | COMPLETED | `process/DOC_REVIEW.md`. Документы поздних фаз будут прочитаны детально перед этими фазами |
| TASK-0002 | Выбор стека первой версии | ARCHITECTURE | CRITICAL | COMPLETED | ADR-0002 (Rust), ADR-0003 (PostgreSQL), утверждены владельцем |
| TASK-0003 | Разложить docs по разделам (DR-001) | ADMINISTRATIVE | MEDIUM | COMPLETED | ADR-0004; 50/50 файлов, ссылки с путями отсутствуют |
| TASK-0004 | Cargo workspace, крейт `aurora-core`, бинарник `aurora` | DEVELOPMENT | HIGH | COMPLETED | `scripts/check.ps1`: fmt, clippy `-D warnings`, 1 тест — пройдены; `cargo run` выводит версию |
| TASK-0005 | Отделение конфигурации и секретов от кода | SECURITY | HIGH | COMPLETED | `.gitignore` (исключены `.env*`, ключи), `.env.example`, `configs/README.md` |
| TASK-0006 | Локальный PostgreSQL через Docker Compose | INFRASTRUCTURE | MEDIUM | IN_PROGRESS | `docker compose config` проверен (пароль обязателен, порт только на 127.0.0.1). Контейнер не запускался — понадобится в PHASE-04 |
| TASK-0008 | Коммит результатов PHASE-00 и стратегия ветвления | DEVELOPMENT | HIGH | COMPLETED | ADR-0006. PR #1 слит владельцем в `main` (коммит слияния `ab6eb06`, 2026-12-09) |
| TASK-0009 | Базовый CI | DEVELOPMENT | MEDIUM | COMPLETED | ADR-0007. Прогон 48274694234 в PR #1: ubuntu-latest и windows-latest — pass; по логам выполнены fmt, clippy, test (1 passed) |
| TASK-0010 | Подтверждение ADR-0005 (монолит + отдельный guardian) | ARCHITECTURE | HIGH | COMPLETED | Утверждено владельцем 2026-12-09 |
| TASK-0013 | Обновить реестр в `docs/10-project-management/PROJECT_STATUS.md` (DR-002) | ADMINISTRATIVE | LOW | BACKLOG | |

## PHASE-01 — Базовый каркас

Ветка `phase-01/foundation`, PR #2 слит в `main` (`fdfdbe2`, 2026-12-09).

| ID | Задача | Приоритет | Статус | Проверка / примечание |
|---|---|---|---|---|
| TASK-0007 | Загрузка конфигурации по окружению и её валидация | HIGH | COMPLETED | `core/src/config.rs`, 10 модульных + 4 интеграционных теста. Полноценный Configuration Manager (версии, откат) — PHASE-02 |
| TASK-0011 | Структурированное журналирование | HIGH | COMPLETED | `core/src/logging.rs`; JSON-журнал проверен в контейнере. Корреляционные идентификаторы — TASK-0020 |
| TASK-0014 | Классификация ошибок и коды выхода | HIGH | COMPLETED | `core/src/error.rs`, 3 теста; коды 0/78/70 проверены в контейнере и интеграционными тестами |
| TASK-0015 | Интерфейс компонента, состояния компонента и системы | HIGH | COMPLETED | `component.rs`, `lifecycle.rs`; переходы проверяются, 9 тестов |
| TASK-0016 | Запуск и штатная остановка | HIGH | COMPLETED | `launcher.rs`, 9 тестов (порядок, сбои, тайм-ауты); SIGTERM → код 0 проверен в контейнере |
| TASK-0021 | Контейнерная конфигурация | MEDIUM | COMPLETED | `deployment/Dockerfile`: образ 120 МБ, процесс ~2,3 МБ RAM, uid 10001; проверка добавлена в CI |
| TASK-0022 | Ручная проверка Ctrl+C на Windows | LOW | BACKLOG | Автоматически не проверялось: в тестах трудно послать Ctrl+C дочернему процессу на Windows. Путь SIGTERM проверен на Linux |

## PHASE-02 — Центральное ядро Aurora Core

Ветка `phase-02/core`. Bootstrap, Lifecycle, Configuration и Shutdown Manager частично реализованы в PHASE-01
(`main.rs`, `launcher.rs`, `config.rs`) и дорабатываются в задачах ниже.

| ID | Задача | Приоритет | Статус | Проверка / примечание |
|---|---|---|---|---|
| TASK-0023 | Dependency Manager: порядок запуска, отсутствующие зависимости, циклы | HIGH | COMPLETED | `dependency.rs` (9 тестов), `launcher.rs` (+4 теста). Необязательные зависимости и совместимость версий — TBD |
| TASK-0024 | Module Registry: манифест компонента | HIGH | COMPLETED | `manifest.rs` (5 тестов): id, версия `MAJOR.MINOR.PATCH`, назначение, зависимости; ядро хранит копию манифеста. Тип, интерфейсы, разрешения, параметры запуска, совместимость — TBD |
| TASK-0025 | Event Bus: внутрипроцессная шина с ограниченной очередью, разделение событий и команд | HIGH | COMPLETED | `event.rs` (13 тестов), события жизненного цикла в `launcher.rs` (+4 теста), ADR-0009. Подтверждение и повторная доставка — TBD (после PHASE-04) |
| TASK-0026 | State Manager: снимок состояния системы и компонентов | HIGH | COMPLETED | `state.rs` (3 теста), `launcher.rs` (+2 теста): снимок с ревизией, только чтение для наблюдателей и компонентов, доступен во время работы. Постоянное хранение — PHASE-04 |
| TASK-0027 | Health Monitor: проверки состояния, Degraded, ограниченный перезапуск | MEDIUM | COMPLETED | `launcher/supervision.rs`, обязательный `Component::check_health`, ADR-0010; тесты деградации, перезапуска, лимита, зависания проверки. Ресурсные метрики (§14.1) — TBD |
| TASK-0028 | Error Handler: централизованная регистрация ошибок | MEDIUM | COMPLETED | `error_handler.rs` (6 тестов): реакция по категории, лимит перезапусков за окно, счётчик ошибок. Постоянный журнал — PHASE-04 |
| TASK-0029 | Module Manager: остановка, перезапуск и отключение компонента во время работы | MEDIUM | COMPLETED | `ControlHandle`: stop/restart/disable с учётом зависимостей. Проверка полномочий — PHASE-03 |
| TASK-0030 | Проверка: повторный запуск не повреждает состояние | HIGH | COMPLETED | 20 перезапусков командами + автоматический: вызовы каждого компонента строго `initialize→start→stop`, снимок совпадает с ядром; 3 запуска подряд новых экземпляров. Тесты проверены намеренной поломкой перезапуска — 4 теста упали |
| TASK-0031 | Configuration Manager: версии конфигурации, откат, защита критических параметров | MEDIUM | BACKLOG | Из PHASE-02 §6 п. 5; зависит от хранилища (PHASE-04) и полномочий (PHASE-03) |

## PHASE-03 — Базовая безопасность и административный контроль

Ветка `phase-03/security`. Решения владельца — ADR-0011, технические — ADR-0012. Протоколы:
`docs/07-security/EMERGENCY_STOP_PROTOCOL.md`, `docs/07-security/AUTHORIZATION_PROCESS.md`.

| ID | Задача | Приоритет | Статус | Проверка / примечание |
|---|---|---|---|---|
| TASK-0032 | `aurora-owner-auth`: формат команды владельца, подпись, проверка срока, узла, получателя, повтора | CRITICAL | COMPLETED | 21 тест: подделка и подмена подписи, чужой ключ/узел/получатель, окно времени, версия, лишние поля, повтор, переполнение кэша |
| TASK-0033 | `aurora-admin`: создание ключей, подпись и отправка команд | HIGH | COMPLETED | 6 тестов: разбор команд, ключ не перезаписывается и создаётся с правами 0600, подписанная команда проверяется получателем по TCP |
| TASK-0034 | `aurora-guardian`: состояние, аварийный журнал, канал команд, запуск `aurora`, LEVEL 3, снятие блокировки | CRITICAL | COMPLETED | 20 модульных + 12 испытаний протокола (Linux): остановка, SIGKILL при игнорировании SIGTERM, группа процессов, блокировка после перезапуска, повтор после перезапуска, повреждённые файлы, журнал без неподтверждённых запросов, TCP. Намеренное отключение записи блокировки — 2 теста упали. Зачистка по uid проверяется в контейнере (TASK-0035) |
| TASK-0035 | Развёртывание: guardian в контейнере, разделение пользователей и capabilities, испытания в CI | CRITICAL | COMPLETED | Образ `tini → guardian → aurora`, `docker-compose.prod.yml`; `scripts/guardian-e2e.sh` (локально пройден, добавлен в CI): uid 10001 не может завершить guardian и прочитать/изменить его файлы, остановка завершает и процессы после `setsid`, блокировка переживает перезапуск контейнера, снятие подписанной командой, журнал цел, штатная остановка — код 0 |
| TASK-0036 | Security Module и Permission Manager в ядре: субъекты, неизменяемые ограничения, маркер разрешения | CRITICAL | COMPLETED | `core/src/security.rs`: порядок §3, запрет по умолчанию, решение в аудите до исполнения, без аудита — запрет; `ControlHandle::send` принимает только `Authorized<ComponentControl>` |
| TASK-0037 | Audit System: записи решений, передача guardian, локальный файл для разработки, отказ без аудита | HIGH | COMPLETED | Общий крейт `aurora-audit-chain`; `GuardianSink` (сокет, подтверждение после `fsync`), `FileSink` (разработка); guardian хранит `core-audit.jsonl` (предел 100 МиБ). В контейнере: записи появляются, цепочка цела, uid 10001 не может дописать журнал; без сокета ядро не запускается |
| TASK-0038 | Admin Control ядра: канал подписанных команд к `ControlHandle` | HIGH | COMPLETED | `core/src/admin.rs` (4 теста + сквозная проверка): подпись, повтор, команда guardian не исполняется ядром, несуществующий компонент — `resource.unknown`, без аудита ничего не исполняется. Узел и ключи передаёт guardian (`AURORA_NODE`, `AURORA_OWNER_KEYS`) |
| TASK-0039 | Защита секретов: тип секрета без вывода в журналы, загрузка из файлов | HIGH | COMPLETED | `SECURITY.md` §18, `AUDIT_AND_PRIVACY.md` §22 |
| TASK-0040 | Безопасная конфигурация окружений: проверки рабочего окружения | MEDIUM | COMPLETED | staging/production: аудит только через guardian, журналы только JSON; `admin.listen` обязателен при включённом канале; guardian: `aurora` не может работать от root, пути абсолютные, хотя бы один ключ |
| TASK-0041 | Шифрование закрытого ключа владельца паролем | MEDIUM | BACKLOG | ADR-0012, отложено |

## PHASE-04 — Слой хранения и модели данных

Ветка `phase-04/storage`. Решения владельца — ADR-0013, технические — ADR-0014. Спецификация:
`docs/08-infrastructure/STORAGE_V1.md`; владение данными — `docs/02-architecture/DATA_OWNERSHIP.md`.

| ID | Задача | Приоритет | Статус | Проверка / примечание |
|---|---|---|---|---|
| TASK-0042 | Начальная схема данных, роли базы, миграции | HIGH | IN_PROGRESS | `STORAGE_V1.md` §2, §3, §5 |
| TASK-0043 | `aurora-storage`: Database Manager, транзакции, классификация ошибок, проверка схемы | HIGH | PLANNED | |
| TASK-0044 | Data Access Layer: репозиторий экземпляров, проверка входных данных, версии записей | HIGH | PLANNED | |
| TASK-0045 | Компонент ядра `storage` и секция `[database]` | HIGH | PLANNED | |
| TASK-0046 | `aurora-backup`: копии, каталог, проверка в отдельном экземпляре, политика хранения | CRITICAL | PLANNED | |
| TASK-0047 | Миграции и восстановление владельцем, проверка целостности | CRITICAL | PLANNED | |
| TASK-0048 | Развёртывание, сквозная проверка восстановления, интеграционные тесты в CI | HIGH | PLANNED | |
| TASK-0049 | Внешнее хранилище копий и шифрование копий | HIGH | BACKLOG | ADR-0013: после выбора провайдера владельцем |

## Подготовительные спецификации (до соответствующих фаз)

| ID | Задача | К фазе | Статус |
|---|---|---|---|
| TASK-0012 | Проверяемый протокол аварийной остановки (AUDIT-007) | PHASE-03 | COMPLETED — `docs/07-security/EMERGENCY_STOP_PROTOCOL.md`, ADR-0011 |
| TASK-0017 | Единый процесс авторизации действия (AUDIT-005) | PHASE-03 | COMPLETED — `docs/07-security/AUTHORIZATION_PROCESS.md` (версия 1; ABAC/ReBAC, подтверждения, делегирование — TBD) |
| TASK-0018 | Матрица владения данными (AUDIT-002) | PHASE-04 | COMPLETED — `docs/02-architecture/DATA_OWNERSHIP.md` (версия 1: существующие данные; будущие — в своих фазах) |
| TASK-0019 | Определение MVP | — | BACKLOG |
| TASK-0020 | Корреляционные идентификаторы и trace_id в журналах | PHASE-02 (вместе с Event Bus) | COMPLETED — идентификаторы корреляции в событиях и журнале (проверено в контейнере); trace_id для распределённой трассировки не нужен, пока процесс один |
