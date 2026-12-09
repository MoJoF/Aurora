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
| TASK-0006 | Локальный PostgreSQL через Docker Compose | INFRASTRUCTURE | MEDIUM | REVIEW | `docker compose config` проверен (пароль обязателен, порт только на 127.0.0.1). Контейнер не запускался — понадобится в PHASE-04 |
| TASK-0008 | Коммит результатов PHASE-00 и стратегия ветвления | DEVELOPMENT | HIGH | REVIEW | ADR-0006. Ветка `phase-00/project-setup` отправлена, открыт PR #1 в `main`; ждёт слияния владельцем |
| TASK-0009 | Базовый CI | DEVELOPMENT | MEDIUM | COMPLETED | ADR-0007. Прогон 48274694234 в PR #1: ubuntu-latest и windows-latest — pass; по логам выполнены fmt, clippy, test (1 passed) |
| TASK-0010 | Подтверждение ADR-0005 (монолит + отдельный guardian) | ARCHITECTURE | HIGH | COMPLETED | Утверждено владельцем 2026-12-09 |
| TASK-0013 | Обновить реестр в `docs/10-project-management/PROJECT_STATUS.md` (DR-002) | ADMINISTRATIVE | LOW | BACKLOG | |

## PHASE-01 — Базовый каркас (следующая)

| ID | Задача | Приоритет | Статус | Зависимости |
|---|---|---|---|---|
| TASK-0007 | Configuration Manager: формат, загрузка по окружению, валидация | HIGH | READY | — |
| TASK-0011 | Структурированное журналирование (корреляция, без утечек секретов) | HIGH | READY | — |
| TASK-0014 | Классификация и обработка системных ошибок | HIGH | READY | — |
| TASK-0015 | Базовые интерфейсы компонентов (трейт компонента, состояния жизненного цикла) | HIGH | READY | — |
| TASK-0016 | Механизм запуска и штатной остановки процесса | HIGH | BACKLOG | TASK-0015 |

## Подготовительные спецификации (до соответствующих фаз)

| ID | Задача | К фазе | Статус |
|---|---|---|---|
| TASK-0012 | Проверяемый протокол аварийной остановки (AUDIT-007) | PHASE-03 | BACKLOG |
| TASK-0017 | Единый процесс авторизации действия (AUDIT-005) | PHASE-03 | BACKLOG |
| TASK-0018 | Матрица владения данными (AUDIT-002) | PHASE-04 | BACKLOG |
| TASK-0019 | Определение MVP | — | BACKLOG |
