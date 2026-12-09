# deployment/

Рабочий запуск на VPS — `docker-compose.prod.yml`; локальная разработка — `docker-compose.dev.yml`.
Образы собираются из `Dockerfile`: ядро с guardian (стадия по умолчанию) и резервирование (`--target backup`).

| Сервис | Назначение | Пользователь | Доступ |
|---|---|---|---|
| `postgres` | PostgreSQL 18 | postgres (999) | только внутренняя сеть |
| `aurora` | guardian → ядро | root (KILL, SETUID, SETGID) → 10001 | `127.0.0.1:7070`, `127.0.0.1:7071` |
| `backup` | плановые копии и их проверка | postgres (999) | свой том `backups`, роль `aurora_backup` (только чтение) |
| `db-admin` | команды владельца (профиль `tools`) | postgres (999) | права администратора базы |

Решения: ADR-0011 (контур управления), ADR-0013 и ADR-0014 (хранилище). Протоколы:
`docs/07-security/EMERGENCY_STOP_PROTOCOL.md`, `docs/08-infrastructure/STORAGE_V1.md`.

## Первый запуск

Команды выполняются из корня репозитория; `C` — сокращение:

```sh
C="docker compose -f deployment/docker-compose.prod.yml"
```

1. **Ключ владельца** — на своём компьютере: `aurora-admin keygen --id owner-2026 --out owner.key`.
2. **`deployment/guardian.toml`** — по образцу `guardian/README.md`, с открытым ключом. В `[aurora] env` должен быть
   `AURORA_DB_PASSWORD_FILE = "/run/secrets/db_app_password"`. Владелец файла — root, права 644.
3. **Секреты** — три пароля, у каждого — группа контейнеров, которым он нужен (права 440: группе — только чтение,
   остальным — ничего; иначе программы откажутся их читать):

   ```sh
   sudo install -d -m 700 deployment/secrets
   for f in db_admin_password db_app_password db_backup_password; do
     openssl rand -base64 48 | tr -dc 'A-Za-z0-9' | head -c 40 | sudo tee deployment/secrets/$f >/dev/null
   done
   sudo chown root:999   deployment/secrets/db_admin_password deployment/secrets/db_backup_password
   sudo chown root:10001 deployment/secrets/db_app_password
   sudo chmod 440 deployment/secrets/db_*
   ```

   Пароли ролей — не короче 16 печатных символов ASCII. Каталог `secrets/` в Git не попадает.
4. **База и схема:**

   ```sh
   $C up -d postgres
   $C --profile tools run --rm db-admin migrate          # схема; к пустой базе — без копии
   $C --profile tools run --rm db-admin provision-roles  # вход ролям aurora_app и aurora_backup
   $C up -d --build
   ```

## Команды владельца

| Действие | Команда |
|---|---|
| Список копий | `$C --profile tools run --rm db-admin list` |
| Копия сейчас (с проверкой) | `$C --profile tools run --rm db-admin create` |
| Повторная проверка копии | `$C --profile tools run --rm db-admin verify <id>` |
| Проверка целостности (каталог, файлы копий, схема) | `$C --profile tools run --rm db-admin check` |
| Обновление с новыми миграциями | `$C up -d --build backup`, `$C stop aurora`, `$C --profile tools run --rm db-admin migrate`, `$C up -d --build aurora` |
| Восстановление | `$C stop aurora`, `$C --profile tools run --rm db-admin restore <id>`, `$C start aurora` |

- `migrate` перед изменением непустой базы создаёт и проверяет копию; без неё миграция не выполняется.
- `restore` принимает только проверенную копию и отказывает, пока ядро подключено к базе. Прежняя база
  сохраняется как `aurora_before_restore_<время>`; вернуть её — переименованием, удалить — решение владельца.
- Коды выхода `aurora-backup`: 0 — успех, 1 — отказ или проверка не пройдена, 2 — неверная команда,
  78 — параметры или секреты, 70 — прочее.

## Управление и аварийная остановка

С компьютера владельца через SSH-туннель:

```sh
ssh -N -L 7070:127.0.0.1:7070 -L 7071:127.0.0.1:7071 <vps> &
aurora-admin guardian status --key owner.key --node aurora-vps-1
aurora-admin core status --key owner.key --node aurora-vps-1
```

## Ограничения

- Копии хранятся на том же сервере (том `backups`): при потере сервера теряются и они. Внешнее хранилище и
  шифрование копий — TASK-0049, после выбора провайдера владельцем.
- Соединение с базой не шифруется: база доступна только во внутренней сети Docker на этом узле.
