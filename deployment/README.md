# deployment/

Рабочий запуск на VPS — `docker-compose.prod.yml`; локальная разработка — `docker-compose.dev.yml`.
Первый рабочий сервер — VPS у провайдера Kamatera (решение владельца 2026-12-09). Код и развёртывание к провайдеру не привязаны: нужны только Linux x86_64 и Docker (`SYSTEM_ARCHITECTURE.md` §14).
Образы собираются из `Dockerfile`: ядро с guardian (стадия по умолчанию) и резервирование (`--target backup`).

| Сервис | Назначение | Пользователь | Доступ |
|---|---|---|---|
| `postgres` | PostgreSQL 18 | postgres (999) | только внутренняя сеть |
| `aurora` | guardian → ядро | root (KILL, SETUID, SETGID) → 10001 | `127.0.0.1:7070`, `127.0.0.1:7071` |
| `backup` | плановые копии и их проверка | postgres (999) | свой том `backups`, роль `aurora_backup` (только чтение) |
| `db-admin` | команды владельца (профиль `tools`) | postgres (999) | права администратора базы |
| `identity-admin` | команды владельца для идентичности (профиль `tools`) | 10001 | роль ядра `aurora_app`, ключ Авроры |
| `personality-admin` | команды владельца для личности (профиль `tools`) | 10001 | роль ядра `aurora_app`, ключ Авроры |
| `memory-admin` | команды владельца для памяти (профиль `tools`) | 10001 | роль ядра `aurora_app`, ключ Авроры |
| `knowledge-admin` | команды владельца для знаний (профиль `tools`) | 10001 | роль ядра `aurora_app`, ключ Авроры |
| `experience-admin` | команды владельца для опыта (профиль `tools`) | 10001 | роль ядра `aurora_app`, ключ Авроры |
| `continuity-admin` | снимок и сравнение преемственности (профиль `tools`) | 10001 | роль ядра `aurora_app`, без ключа |
| `ai-admin` | обращения к модели, реестр, расходы (профиль `tools`) | 10001 | роль ядра `aurora_app`, ключ API модели, без ключа Авроры |

Решения: ADR-0011 (контур управления), ADR-0013 и ADR-0014 (хранилище), ADR-0015 и ADR-0016 (идентичность),
ADR-0017 и ADR-0018 (личность), ADR-0019 и ADR-0020 (память), ADR-0021 (преемственность), ADR-0022 и ADR-0023 (модели).
Протоколы: `docs/07-security/EMERGENCY_STOP_PROTOCOL.md`, `docs/04-intelligence/AI_GATEWAY_V1.md`,
`docs/08-infrastructure/STORAGE_V1.md`, `docs/03-identity-memory/IDENTITY_V1.md`, `docs/03-identity-memory/PERSONALITY_V1.md`,
`docs/03-identity-memory/MEMORY_V1.md`, `docs/03-identity-memory/CONTINUITY_V1.md`.

## Первый запуск

Команды выполняются из корня репозитория; `C` — сокращение:

```sh
C="docker compose -f deployment/docker-compose.prod.yml"
```

1. **Ключ владельца** — на своём компьютере: `aurora-admin keygen --id owner-2026 --out owner.key`.
2. **`deployment/guardian.toml`** — по образцу `guardian/README.md`, с открытым ключом. В `[aurora] env` должны быть
   `AURORA_DB_PASSWORD_FILE = "/run/secrets/db_app_password"` и
   `AURORA_IDENTITY_KEY_FILE = "/run/secrets/identity_key"`, `AURORA_DEEPSEEK_API_KEY_FILE = "/run/secrets/deepseek_api_key"`,
   `AURORA_CHANNEL_WEB_TOKEN_FILE = "/run/secrets/channel_web_token"` (токен канала веб-чата — общий с адаптером).
   Владелец файла — root, права 644.
3. **Секреты** — каталог `deployment/secrets`, примонтированный в контейнеры как `/run/secrets` (только чтение).
   У каждого файла — группа контейнеров, которым он нужен (права 440: группе — только чтение, остальным — ничего;
   иначе программы откажутся их читать). Docker secrets для этого не подходят: они монтируются как 0777.

   ```sh
   sudo install -d -m 700 deployment/secrets
   for f in db_admin_password db_app_password db_backup_password db_web_password; do
     openssl rand -base64 48 | tr -dc 'A-Za-z0-9' | head -c 40 | sudo tee deployment/secrets/$f >/dev/null
   done
   # Токен канала веб-чата (32 случайных байта) — общий для ядра и адаптера.
   openssl rand -hex 32 | sudo tee deployment/secrets/channel_web_token >/dev/null
   sudo chown root:999   deployment/secrets/db_admin_password deployment/secrets/db_backup_password
   sudo chown root:10001 deployment/secrets/db_app_password deployment/secrets/db_web_password \
     deployment/secrets/channel_web_token
   sudo chmod 440 deployment/secrets/db_*
   sudo chmod 440 deployment/secrets/channel_web_token
   ```

   Ключи адаптера создаются после сборки образа (п. 5) и один раз:

   ```sh
   docker run --rm -e AURORA_ENV=production -e AURORA_WEB_CONFIG_DIR=/etc/aurora/configs/web \
     aurora:prod aurora-web keygen | sudo tee deployment/secrets/web_key >/dev/null
   docker run --rm -e AURORA_ENV=production -e AURORA_WEB_CONFIG_DIR=/etc/aurora/configs/web \
     aurora:prod aurora-web vapid keygen \
     | python3 -c 'import json,sys; print(json.load(sys.stdin)["private_key"])' \
     | sudo tee deployment/secrets/vapid_key >/dev/null
   sudo chown root:10001 deployment/secrets/web_key deployment/secrets/vapid_key
   sudo chmod 440 deployment/secrets/web_key deployment/secrets/vapid_key
   ```

   `web_key` шифрует секрет TOTP: при его замене вход не восстановить без `web owner reset`. `vapid_key`
   подписывает уведомления: при его замене старые подписки устройств перестанут работать (нужна повторная
   подписка на странице). Укажите свой контакт в `configs/web/production.toml` → `[push] subject`.

   Пароли ролей — не короче 16 печатных символов ASCII. Каталог `secrets/` в Git не попадает.
4. **Ключ Авроры** (`IDENTITY_V1.md` §4). Им подписывается история идентичности; без него ядро не запустится:

   ```sh
   $C build aurora
   K=$(mktemp -d) && sudo chown 10001 "$K"
   $C --profile tools run --rm -v "$K:/out" identity-admin keygen /out/identity_key
   sudo install -o root -g 10001 -m 440 "$K/identity_key" deployment/secrets/identity_key
   ```

   **Сохраните копию `$K/identity_key` вне сервера** (компьютер владельца, офлайн-носитель), затем
   `sudo rm -rf "$K"`. В резервные копии базы ключ не входит; восстановление потерянного ключа — TBD (TASK-0057).
4a. **Ключ API модели** (`AI_GATEWAY_V1.md` §8). В `configs/production.toml` интеллектуальный слой включён
   (`[ai] enabled = true`): без ключа ядро завершается с кодом 78. Ключ создаётся на platform.deepseek.com; на
   сервер его кладёт владелец, не вводя в командную строку (иначе он останется в истории оболочки):

   ```sh
   sudo install -o root -g 10001 -m 440 /dev/null deployment/secrets/deepseek_api_key
   sudo nano deployment/secrets/deepseek_api_key   # вставить ключ одной строкой и сохранить
   ```

   Расходы списываются с баланса DeepSeek (предоплата, лимита в Авроре нет — ADR-0022); учёт — `ai-admin usage`.
   Выключить слой — `enabled = false` в `[ai]` и пересборка образа.
4b. **Домен веб-чата.** Купите или возьмите поддомен и направьте запись DNS `A` на IP сервера; откройте порты
   80 и 443. Домен передаётся `caddy` и адаптеру переменной `AURORA_WEB_DOMAIN` — положите её в
   `deployment/.env`:

   ```sh
   echo "AURORA_WEB_DOMAIN=chat.example.org" | sudo tee deployment/.env
   ```

   Сертификат Let's Encrypt `caddy` выпустит автоматически. Вход владельца обязателен (`auth = "password"`,
   пароль и TOTP, ADR-0024/0027): режим без пароля в production отклоняется при запуске.
5. **База, схема, идентичность и личность:**

   ```sh
   $C up -d postgres
   $C --profile tools run --rm db-admin migrate          # схема; к пустой базе — без копии
   $C --profile tools run --rm db-admin provision-roles  # вход ролям aurora_app и aurora_backup
   $C --profile tools run --rm identity-admin init --reason "первый запуск"   # один раз
   $C --profile tools run --rm personality-admin init --reason "первый запуск" # один раз
   $C up -d --build    # postgres, ядро, резервирование, адаптер web и caddy
   ```

   Ядро идентичность и личность не создаёт: без них оно завершается с кодом 78 и сообщением о
   `aurora identity init` или `aurora personality init`. `personality-admin init` создаёт начальный профиль,
   утверждённый владельцем (`PERSONALITY_V1.md` §3, встроен в образ).

6. **Первый вход в веб-чат.** Пароль читается с терминала, показывается QR-код для приложения-аутентификатора;
   вход разрешён после первого кода:

   ```sh
   $C run --rm -it web owner init
   ```

   После этого страница открывается по `https://<домен>`. Проверки: `scripts/web-e2e.sh aurora:prod aurora-backup:prod` в CI
   (страница через caddy с TLS, вход, диалог, ответ поддельной модели, история после перезапуска).

## Команды владельца

| Действие | Команда |
|---|---|
| Список копий | `$C --profile tools run --rm db-admin list` |
| Копия сейчас (с проверкой) | `$C --profile tools run --rm db-admin create` |
| Повторная проверка копии | `$C --profile tools run --rm db-admin verify <id>` |
| Проверка целостности (каталог, файлы копий, схема) | `$C --profile tools run --rm db-admin check` |
| Обновление с новыми миграциями | `$C up -d --build backup`, `$C stop aurora`, `$C --profile tools run --rm db-admin migrate`, `$C up -d --build aurora` |
| Восстановление | `$C stop aurora`, `$C --profile tools run --rm db-admin restore <id>`, `$C start aurora` |
| Идентичность | `$C --profile tools run --rm identity-admin show` |
| Проверка идентичности и ключа | `$C --profile tools run --rm identity-admin verify` |
| Личность (текущий профиль) | `$C --profile tools run --rm personality-admin show` |
| История изменений личности | `$C --profile tools run --rm personality-admin history --limit 20` |
| Проверка личности | `$C --profile tools run --rm personality-admin verify` |
| Изменение личности владельцем | `$C --profile tools run --rm -T personality-admin change - --reason "<основание>" < change.json` (формат — `PERSONALITY_V1.md` §4; затем `$C restart aurora`) |
| Поиск в памяти | `$C --profile tools run --rm memory-admin recall "<запрос>" [--kind fact] [--from 2026-01-01]` |
| Запись воспоминания владельцем | `$C --profile tools run --rm -T memory-admin remember - --reason "<основание>" < memory.json` (формат — `MEMORY_V1.md` §2) |
| Противоречия в памяти | `$C --profile tools run --rm memory-admin conflicts` |
| Стирание содержания воспоминания (только владелец, необратимо) | `$C --profile tools run --rm memory-admin erase <id> --reason "<основание>"` |
| Проверка памяти | `$C --profile tools run --rm memory-admin verify` |
| Поиск знаний и сущностей | `$C --profile tools run --rm knowledge-admin entity search "<запрос>"` и `... claim search "<запрос>"` |
| Добавление сущности | `$C --profile tools run --rm -T knowledge-admin entity add - --reason "<основание>" < entity.json` (формат — `KNOWLEDGE_V1.md` §2) |
| Добавление утверждения | `$C --profile tools run --rm -T knowledge-admin claim add - < claim.json` (формат — `KNOWLEDGE_V1.md` §3) |
| Связь сущностей | `$C --profile tools run --rm knowledge-admin relate <сущность> <сущность> <тип> --reason "<основание>"` |
| Противоречия в знаниях | `$C --profile tools run --rm knowledge-admin conflicts` |
| Проверка знаний и опыта | `$C --profile tools run --rm knowledge-admin verify` |
| Запись опыта | `$C --profile tools run --rm -T experience-admin add - --reason "<основание>" < experience.json` (формат — `KNOWLEDGE_V1.md` §8) |
| Поиск опыта | `$C --profile tools run --rm experience-admin search "<запрос>" [--applies-to build]` |
| Снимок преемственности (перед обновлением, миграцией, восстановлением, переносом) | `$C --profile tools run --rm continuity-admin snapshot > snapshot.json` — хранить вне сервера |
| Сравнение с снимком (после) | `$C --profile tools run --rm -T continuity-admin compare - < snapshot.json` (код 0 — сохранена, 1 — нарушена, с причиной) |
| Вопрос Авроре через модель | `$C --profile tools run --rm ai-admin ask "<сообщение>"` (`--show-context` — показать, что отправлено модели; `--model <id>` — без резервных) |
| Реестр моделей и наличие ключа | `$C --profile tools run --rm ai-admin models` |
| Обращения и расходы | `$C --profile tools run --rm ai-admin usage [--from 2026-12-01] [--to 2026-12-31]` |
| Смена ключа API модели | заменить содержимое `deployment/secrets/deepseek_api_key` (как в п. 4a), `$C up -d --force-recreate aurora` |
| Смена ключа Авроры | новый ключ — как в п. 4 первого запуска (в `$K`), затем `$C --profile tools run --rm -v "$K:/out" identity-admin rotate-key /out/identity_key --reason "<основание>"`, заменить `deployment/secrets/identity_key`, `$C up -d --force-recreate aurora` |
| Вход в веб-чат: настройка / сброс | `$C run --rm -it web owner init` / `$C run --rm -it web owner reset` |
| Сессии веб-чата | `$C run --rm web sessions list`, `$C run --rm web sessions revoke-all` |
| Обновить страницу после правок | `$C up -d --build web` (страница собирается в образе стадией `ui`) |

- `migrate` перед изменением непустой базы создаёт и проверяет копию; без неё миграция не выполняется.
- `restore` принимает только проверенную копию и отказывает, пока ядро подключено к базе. Прежняя база
  сохраняется как `aurora_before_restore_<время>`; вернуть её — переименованием, удалить — решение владельца.
- `restore` не восстанавливает копию другой идентичности (или копию без идентичности) поверх базы, где
  идентичность есть. Если идентичности в базе нет (потеря данных), восстановление разрешено.
- Проверка копии включает полную проверку истории идентичности, истории личности и памяти.
- Восстановление копии с более короткой историей личности возвращает личность к прежней версии профиля
  (в журнале — предупреждение). То же для памяти: записанное после копии утрачивается, а содержание, стёртое
  после копии, возвращается.
- `erase` стирает содержание воспоминания только в рабочей базе: в созданных ранее резервных копиях оно
  остаётся до их удаления по сроку хранения (`MEMORY_V1.md` §12).
- Коды выхода `aurora-backup`, `aurora identity`, `aurora personality`, `aurora memory`, `aurora continuity` и `aurora ai`: 0 — успех, 1 — отказ или проверка не пройдена,
  2 — неверная команда, 78 — параметры или секреты, 70 — прочее.
- Если ядро не запускается с кодом 70 и сообщением о целостности идентичности или о ключе, —
  `identity-admin verify` назовёт нарушение. Автоматического исправления нет: восстановление из проверенной
  копии или правильный ключ. Для личности и памяти — то же с
  `personality-admin verify` и `memory-admin verify`.

## Восстановление на новом сервере (`CONTINUITY_V1.md` §7)

Нужны: копия Авроры из тома `backups` (каталог `catalog.jsonl` и файлы `copies/`), сохранённая вне прежнего
сервера, копия ключа Авроры и, желательно, последний снимок преемственности. Пока копии хранятся только на
сервере (TASK-0049), переносить их владелец должен сам.

1. На новом сервере — шаги 1–3 первого запуска; ключ Авроры — **прежний** (из копии владельца), не новый.
2. Вернуть каталог и копии в том `backups` (владелец — uid 999, как у службы `backup`).
3. `$C up -d postgres`, `$C --profile tools run --rm db-admin migrate`, `$C --profile tools run --rm db-admin provision-roles`.
4. `$C --profile tools run --rm db-admin list` — выбрать проверенную копию; `$C --profile tools run --rm db-admin restore <id>`.
5. `$C up -d`; затем `$C --profile tools run --rm -T continuity-admin compare - < snapshot.json`.
   `identical` или `continued` — преемственность подтверждена; `broken` с утратой событий — данные, записанные
   после копии, потеряны (ожидаемо, если снимок новее копии).

`aurora identity init` на новом сервере **не выполнять**: это создаст другую Аврору, и копия прежней не
восстановится поверх неё.

## Управление и аварийная остановка

С компьютера владельца через SSH-туннель:

```sh
ssh -N -L 7070:127.0.0.1:7070 -L 7071:127.0.0.1:7071 <vps> &
aurora-admin guardian status --key owner.key --node aurora-vps-1
aurora-admin core status --key owner.key --node aurora-vps-1
```

## Локальный запуск с веб-чатом (разработка)

На компьютере разработчика (Windows, Docker Desktop):

```powershell
scripts\web-dev.ps1
```

Скрипт поднимает PostgreSQL в Docker, применяет миграции, назначает пароли ролей, один раз создаёт ключ
Авроры, идентичность и личность, запускает ядро и адаптер `aurora-web`; чат открывается на
**http://127.0.0.1:8080** (наружу ничего не публикуется). При первом запуске он предложит
`aurora-web owner init` — пароль и QR-код для приложения-аутентификатора.

Страница собирается отдельно: `cd web/ui; pnpm install; pnpm run build` (см. `web/README.md`). Данные
разработки — в `data/dev/` (не в Git), журналы — `data/dev/logs/`. Нужен ключ модели
`deployment/secrets/deepseek_api_key` (шаг 4a). Развёртывание с `caddy` и HTTPS на домене — TASK-0088.

## Ограничения

- Копии хранятся на том же сервере (том `backups`): при потере сервера теряются и они. Внешнее хранилище и
  шифрование копий — TASK-0049, после выбора провайдера владельцем.
- Соединение с базой не шифруется: база доступна только во внутренней сети Docker на этом узле.
- Потеря или компрометация ключа Авроры пока не восстанавливается процедурой (TASK-0057): храните копию ключа.
