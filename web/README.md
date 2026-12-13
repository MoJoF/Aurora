# web/ — адаптер веб-канала Авроры

Отдельный процесс `aurora-web` (`docs/05-world-interaction/COMMUNICATION_V1.md` §2, §7–8; ADR-0025).

Адаптер разбирает запросы из интернета, но не имеет ни ключа Авроры, ни ключа модели, ни доступа к данным
Авроры: он работает от роли базы `aurora_web` (только схема `web`) и обращается к Авроре через внутренний API
ядра с токеном канала. TLS и сертификат — у `caddy` (TASK-0088).

## Команды

| Команда | Назначение |
|---|---|
| `aurora-web serve` | HTTP-сервер адаптера |
| `aurora-web owner init` | пароль и секрет TOTP; вход разрешён после первого кода |
| `aurora-web owner reset` | новые пароль и секрет TOTP, все сессии завершаются |
| `aurora-web sessions list` | действующие сессии (JSON, по строке) |
| `aurora-web sessions revoke-all` | «выйти на всех устройствах» |
| `aurora-web keygen` | новый ключ шифрования секрета TOTP (`AURORA_WEB_KEY`) |

Пароль читается с терминала, а не из аргументов. Коды выхода: 0 — успех, 2 — неверная команда, 78 —
параметры и секреты, 70 — прочие ошибки.

## Окружение

- `AURORA_ENV` — окружение (`development`, `test`, `staging`, `production`);
- `AURORA_WEB_CONFIG_DIR` — каталог конфигурации (по умолчанию `configs/web`);
- секреты `<ИМЯ>` или `<ИМЯ>_FILE`: `AURORA_CHANNEL_WEB_TOKEN`, `AURORA_WEB_KEY`, `AURORA_WEB_DB_PASSWORD`
  (`aurora-secret`: файл или переменная, не оба сразу; файл — права 400/440/600/640).

## Проверки

- `cargo test -p aurora-web` — правила входа, TOTP (векторы RFC 6238), Argon2id, шифрование секрета, сроки
  сессий, защита запросов, статические файлы;
- с `AURORA_TEST_DATABASE_URL` — вход, блокировка, сессии и публичный API на настоящем PostgreSQL
  (`web/tests/auth.rs`, `web/tests/api.rs`).
