#!/usr/bin/env bash
# Сквозная проверка веб-чата в контейнерах (docs/05-world-interaction/COMMUNICATION_V1.md §12):
# страница и PWA через caddy (TLS internal), вход владельца (пароль и TOTP), сессии и cookie, диалоги,
# отправка сообщения и ответ поддельной модели, история после перезапуска ядра и адаптера, недоступность
# внутреннего API снаружи, отсутствие кэша /api в service worker.
#
# Использование: scripts/web-e2e.sh <образ ядра (с адаптером и страницей)>
# Требования: Docker, bash, openssl, base32, od, curl. Сеть за пределами Docker и настоящий ключ модели не
# нужны: модель — поддельный OpenAI-совместимый сервер во внутренней сети.
set -euo pipefail
contains() { local text; text=$(cat); grep -qi -- "$1" <<<"$text"; }

CORE_IMAGE=${1:?укажите образ ядра с адаптером}
BACKUP_IMAGE=${2:?укажите образ резервирования (миграции и роли)}
NET=aurora-web-e2e
PG=aurora-web-e2e-pg
CORE=aurora-web-e2e-core
WEB=aurora-web-e2e-web
CADDY=aurora-web-e2e-caddy
MODEL=aurora-web-e2e-model
PUSH_OK=aurora-web-e2e-push-ok
PUSH_GONE=aurora-web-e2e-push-gone
KEYS=aurora-web-e2e-keys
CADDY_DATA=aurora-web-e2e-caddy-data
DB=aurora
ADMIN_USER=aurora_admin
PORT=${WEB_E2E_PORT:-18443}
ORIGIN="https://caddy:$PORT"
PASSWORD=e2e-owner-password-123
CHANNEL_TOKEN=e2e-channel-token-not-a-secret-0123456789
export MSYS_NO_PATHCONV=1
host_path() { if command -v cygpath >/dev/null 2>&1; then cygpath -m "$1"; else echo "$1"; fi; }
random() { head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n'; }
random_uuid() {
  local h
  h=$(openssl rand -hex 16)
  printf '%s-%s-%s-%s-%s' "${h:0:8}" "${h:8:4}" "${h:12:4}" "${h:16:4}" "${h:20:12}"
}
ADMIN_PW=$(random)
APP_PW=$(random)
BACKUP_PW=$(random)
WEB_PW=$(random)
WEB_KEY=""
WORK=""

cleanup() {
  # WEB_E2E_KEEP=1 оставляет контейнеры и файлы для разбора (не для CI).
  [ -z "${WEB_E2E_KEEP:-}" ] || return 0
  docker rm -f -v "$CORE" "$WEB" "$CADDY" "$MODEL" "$PUSH_OK" "$PUSH_GONE" "$PG" >/dev/null 2>&1 || true
  docker volume rm "$CADDY_DATA" "$KEYS" >/dev/null 2>&1 || true
  docker network rm "$NET" >/dev/null 2>&1 || true
  [ -z "$WORK" ] || rm -rf "$WORK"
}
trap cleanup EXIT
cleanup
mkdir -p target/tmp
WORK="$(pwd)/target/tmp/web-e2e.$$"
mkdir -p "$WORK"
# Windows-путь для docker и curl.exe (bash-пути им не подходят).
WORK_WIN=$(host_path "$WORK")

fail() {
  echo "ПРОВАЛ: $*" >&2
  for container in "$WEB" "$CORE" "$CADDY"; do
    echo "--- $container ---" >&2
    docker logs "$container" 2>&1 | tail -15 >&2 || true
  done
  exit 1
}
pass() { echo "ok: $*"; }
expect_status() {
  local expected=$1
  shift
  local code
  code=$(curl -sS -o "$WORK_WIN/status.json" -w '%{http_code}' --max-time 20 "${CURL_TLS[@]}" "$@" || true)
  [ "$code" = "$expected" ] || fail "$*: ожидался статус $expected, получен $code"
}
sql() { docker exec "$PG" psql -X -q -U "$ADMIN_USER" -d "$DB" -tAc "$1"; }

# TOTP (RFC 6238, SHA-1, 6 цифр, шаг 30 с) из base32-секрета.
totp() {
  local secret=$1 step hex bytes key_hex digest offset part value
  step=$(( $(date +%s) / 30 ))
  hex=$(printf '%016x' "$step")
  bytes=$(printf '\\x%s\\x%s\\x%s\\x%s\\x%s\\x%s\\x%s\\x%s' \
    "${hex:0:2}" "${hex:2:2}" "${hex:4:2}" "${hex:6:2}" \
    "${hex:8:2}" "${hex:10:2}" "${hex:12:2}" "${hex:14:2}")
  key_hex=$(printf '%s' "$secret" | base32 -d | od -An -tx1 | tr -d ' \n')
  digest=$(printf "$bytes" | openssl dgst -sha1 -mac HMAC -macopt "hexkey:$key_hex" -binary \
    | od -An -tx1 | tr -d ' \n')
  offset=$((16#${digest: -1}))
  part=${digest:$((offset * 2)):8}
  value=$((16#$part & 0x7fffffff))
  printf '%06d' $((value % 1000000))
}

# --- Конфигурация: ядро и адаптер (test) ---
mkdir -p "$WORK/corecfg" "$WORK/webcfg"
cat > "$WORK/corecfg/test.toml" <<TOML
environment = "test"
[logging]
level = "info"
format = "json"
[shutdown]
component_timeout_secs = 10
[event_bus]
capacity = 64
[health]
check_interval_secs = 2
[recovery]
max_restarts = 3
window_secs = 600
[audit]
sink = "file"
file_path = "/tmp/core-audit.jsonl"
[admin]
enabled = false
[database]
enabled = true
host = "$PG"
name = "$DB"
user = "aurora_app"
connect_timeout_secs = 5
[ai]
enabled = true
max_attempts = 1
timeout_secs = 10
[[ai.models]]
id = "local-e2e"
provider = "openai-compatible"
base_url = "http://$MODEL:8080"
model = "local-e2e-model"
local = true
context_tokens = 100_000
max_output_tokens = 512
allow_personal = false
price_currency = "USD"
price_input_per_mtok = "0.30"
price_input_cached_per_mtok = "0.006"
price_output_per_mtok = "1.20"
[communication]
enabled = true
listen = "0.0.0.0:7080"
TOML

cat > "$WORK/webcfg/test.toml" <<TOML
environment = "test"
[logging]
level = "info"
format = "json"
[server]
listen = "0.0.0.0:8080"
public_origin = "$ORIGIN"
ui_dir = "/usr/share/aurora-web/ui"
body_limit_bytes = 65536
[core]
url = "http://$CORE:7080"
timeout_secs = 30
[session]
idle_days = 7
max_days = 30
[push]
enabled = true
subject = "mailto:owner@example.org"
ttl_secs = 600
poll_wait_secs = 1
important_quiet_secs = 600
availability_check_secs = 1
availability_timeout_secs = 2
# Служба доставки в проверке — без HTTPS (только test).
allow_http = true
[database]
host = "$PG"
port = 5432
name = "$DB"
user = "aurora_web"
max_connections = 4
connect_timeout_secs = 5
statement_timeout_secs = 30
TOML

cat > "$WORK/Caddyfile" <<CADDY
https://caddy:$PORT {
	tls internal
	reverse_proxy web:8080
}
CADDY
chmod -R a+rX "$WORK"

# --- Поддельная модель: ответ OpenAI-совместимого вида ---
start_model() {
  local body length response
  body='{"id":"e2e","object":"chat.completion","model":"local-e2e-model","choices":[{"index":0,"message":{"role":"assistant","content":"Web e2e reply"},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15}}'
  length=$(printf "%s" "$body" | wc -c)
  response=$'HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: '"${length// /}"$'\r\n\r\n'"$body"
  docker run -d --name "$MODEL" --network "$NET" -e RESPONSE="$response" alpine:3 \
    sh -c 'i=0; while true; do i=$((i+1)); printf "%s" "$RESPONSE" | nc -l -p 8080 > /tmp/request.$i; done' >/dev/null
}

# Поддельные службы доставки: одна принимает (201), другая отвергает подписку (410).
start_push() {
  local name=$1 alias=$2 status=$3 response
  response=$'HTTP/1.1 '"$status"$'\r\nContent-Length: 0\r\nConnection: close\r\n\r\n'
  docker run -d --name "$name" --network "$NET" --network-alias "$alias" -e RESPONSE="$response" alpine:3 \
    sh -c 'i=0; while true; do i=$((i+1)); printf "%s" "$RESPONSE" | nc -l -p 8081 > /tmp/request.$i; done' >/dev/null
}

# Команда ядра владельцем (идентичность, личность).
owner() {
  docker run --rm -i --network "$NET" --user 10001 --entrypoint /usr/local/bin/aurora \
    -e AURORA_ENV=test -e AURORA_CONFIG_DIR=/cfg -e AURORA_DB_PASSWORD="$APP_PW" \
    -e AURORA_IDENTITY_KEY_FILE=/keys/identity_key \
    -v "$(host_path "$WORK/corecfg"):/cfg:ro" -v "$KEYS:/keys:ro" \
    "$CORE_IMAGE" "$@"
}
# Команда адаптера (keygen, owner init) — с секретами адаптера.
web_command() {
  docker run --rm -i --network "$NET" --entrypoint /usr/local/bin/aurora-web \
    -e AURORA_ENV=test -e AURORA_WEB_CONFIG_DIR=/webcfg \
    -e AURORA_WEB_DB_PASSWORD="$WEB_PW" -e AURORA_WEB_KEY="$WEB_KEY" \
    -v "$(host_path "$WORK/webcfg"):/webcfg:ro" \
    "$CORE_IMAGE" "$@"
}

# --- Подготовка: сеть, база, ключи, идентичность, личность, поддельная модель ---
docker network create "$NET" >/dev/null
docker volume create "$KEYS" >/dev/null
docker volume create "$CADDY_DATA" >/dev/null
docker run --rm --user root -v "$KEYS:/keys" --entrypoint sh "$CORE_IMAGE" \
  -c "chown 10001:10001 /keys && chmod 700 /keys"
docker run -d --name "$PG" --network "$NET" \
  -e POSTGRES_USER="$ADMIN_USER" -e POSTGRES_PASSWORD="$ADMIN_PW" -e POSTGRES_DB="$DB" \
  postgres:18-alpine >/dev/null
for _ in $(seq 1 60); do
  docker exec "$PG" pg_isready -h 127.0.0.1 -U "$ADMIN_USER" -d "$DB" >/dev/null 2>&1 && break
  sleep 0.5
done
docker run --rm --network "$NET" --user root -v "$KEYS:/keys" --entrypoint /usr/local/bin/aurora-backup \
  -e AURORA_DB_HOST="$PG" -e AURORA_DB_NAME="$DB" \
  -e AURORA_DB_ADMIN_USER="$ADMIN_USER" -e AURORA_DB_ADMIN_PASSWORD="$ADMIN_PW" \
  -e AURORA_DB_APP_PASSWORD="$APP_PW" -e AURORA_BACKUP_DB_PASSWORD="$BACKUP_PW" \
  -e AURORA_WEB_DB_PASSWORD="$WEB_PW" -e AURORA_BACKUP_DIR=/keys \
  "$BACKUP_IMAGE" migrate >/dev/null
docker run --rm --network "$NET" --user root -v "$KEYS:/keys" --entrypoint /usr/local/bin/aurora-backup \
  -e AURORA_DB_HOST="$PG" -e AURORA_DB_NAME="$DB" \
  -e AURORA_DB_ADMIN_USER="$ADMIN_USER" -e AURORA_DB_ADMIN_PASSWORD="$ADMIN_PW" \
  -e AURORA_DB_APP_PASSWORD="$APP_PW" -e AURORA_BACKUP_DB_PASSWORD="$BACKUP_PW" \
  -e AURORA_WEB_DB_PASSWORD="$WEB_PW" -e AURORA_BACKUP_DIR=/keys \
  "$BACKUP_IMAGE" provision-roles >/dev/null
# Проверкам нужна подписка на службу доставки без HTTPS: ограничение адреса снимается только в этой базе.
docker exec "$PG" psql -X -q -U "$ADMIN_USER" -d "$DB" \
  -c "ALTER TABLE web.push_subscriptions DROP CONSTRAINT push_endpoint_check;" >/dev/null
docker run --rm --user 10001 -v "$KEYS:/keys" --entrypoint sh "$CORE_IMAGE" \
  -c '/usr/local/bin/aurora identity keygen /keys/identity_key >/dev/null'
owner identity init --reason "web e2e" >/dev/null
owner personality init --reason "web e2e" >/dev/null
WEB_KEY=$(web_command keygen | tr -d '\r\n')
[ -n "$WEB_KEY" ] || fail "ключ адаптера не создан"
VAPID_JSON=$(web_command vapid keygen 2>/dev/null)
VAPID_KEY=$(printf '%s' "$VAPID_JSON" | sed -n 's/.*"private_key":"\([^"]*\)".*/\1/p')
[ -n "$VAPID_KEY" ] || fail "ключ VAPID не создан: $VAPID_JSON"
OWNER_OUT=$(printf '%s\n%s\n' "$PASSWORD" "$PASSWORD" | web_command owner init 2>&1) || fail "owner init: $OWNER_OUT"
SECRET=$(printf '%s' "$OWNER_OUT" | sed -n 's/.*secret=\([A-Z2-7][A-Z2-7]*\).*/\1/p' | head -1)
[ -n "$SECRET" ] || fail "секрет TOTP не найден в выводе owner init: $OWNER_OUT"
start_model
start_push "$PUSH_OK" push-ok "201 Created"
start_push "$PUSH_GONE" push-gone "410 Gone"

# --- Запуск ядра, адаптера и caddy ---
docker run -d --name "$CORE" --network "$NET" --user 10001 --entrypoint /usr/local/bin/aurora \
  -e AURORA_ENV=test -e AURORA_CONFIG_DIR=/cfg -e AURORA_DB_PASSWORD="$APP_PW" \
  -e AURORA_IDENTITY_KEY_FILE=/keys/identity_key -e AURORA_CHANNEL_WEB_TOKEN="$CHANNEL_TOKEN" \
  -v "$(host_path "$WORK/corecfg"):/cfg:ro" -v "$KEYS:/keys:ro" \
  "$CORE_IMAGE" >/dev/null
for _ in $(seq 1 60); do
  docker logs "$CORE" 2>&1 | contains "внутренний API каналов открыт" && break
  [ "$(docker inspect -f '{{.State.Running}}' "$CORE")" = "true" ] || fail "ядро завершилось при запуске"
  sleep 0.5
done
docker run -d --name "$WEB" --network "$NET" --network-alias web --user 10001 --entrypoint /usr/local/bin/aurora-web \
  -e AURORA_ENV=test -e AURORA_WEB_CONFIG_DIR=/webcfg \
  -e AURORA_WEB_DB_PASSWORD="$WEB_PW" -e AURORA_WEB_KEY="$WEB_KEY" \
  -e AURORA_WEB_VAPID_KEY="$VAPID_KEY" -e AURORA_CHANNEL_WEB_TOKEN="$CHANNEL_TOKEN" \
  -v "$(host_path "$WORK/webcfg"):/webcfg:ro" \
  "$CORE_IMAGE" serve >/dev/null
docker run -d --name "$CADDY" --network "$NET" -p "127.0.0.1:$PORT:$PORT" \
  -v "$(host_path "$WORK/Caddyfile"):/etc/caddy/Caddyfile:ro" -v "$CADDY_DATA:/data" \
  caddy:2-alpine >/dev/null
for _ in $(seq 1 60); do
  docker exec "$CADDY" test -f /data/caddy/pki/authorities/local/root.crt >/dev/null 2>&1 && break
  sleep 0.5
done
docker cp "$CADDY:/data/caddy/pki/authorities/local/root.crt" "$WORK_WIN/root.crt" >/dev/null
CURL_TLS=(--cacert "$WORK_WIN/root.crt" --resolve "caddy:$PORT:127.0.0.1")
# Windows-версия curl (schannel) отказывается принимать сертификат внутреннего CA без сведений об отзыве.
if curl --version 2>/dev/null | grep -qi schannel; then
  CURL_TLS+=(--ssl-no-revoke)
fi
for _ in $(seq 1 120); do
  code=$(curl -sS -o "$WORK_WIN/status.json" -w '%{http_code}' --max-time 5 "${CURL_TLS[@]}" "$ORIGIN/" 2>"$WORK_WIN/curl.err" || true)
  [ "$code" = "200" ] && break
  sleep 0.5
done
[ "$code" = "200" ] || {
  echo "--- порты caddy ---" >&2
  docker port "$CADDY" >&2 || true
  echo "--- ошибка curl ---" >&2
  cat "$WORK_WIN/curl.err" >&2 || true
  fail "страница через caddy не открылась"
}
pass "подготовлено: база, идентичность, личность, вход владельца, поддельная модель; страница через caddy открыта"

# --- 1. Страница и PWA ---
page=$(curl -sS --max-time 20 "${CURL_TLS[@]}" -D "$WORK_WIN/page.h" "$ORIGIN/")
echo "$page" | contains "Аврора" || fail "на странице нет «Аврора»"
grep -qi 'content-security-policy:.*default-src' "$WORK/page.h" || fail "нет CSP"
grep -qi 'x-content-type-options: nosniff' "$WORK/page.h" || fail "нет nosniff"
manifest=$(curl -sS --max-time 20 "${CURL_TLS[@]}" "$ORIGIN/manifest.webmanifest")
echo "$manifest" | contains '"display": "standalone"' || fail "манифест без standalone: $manifest"
echo "$manifest" | contains 'icon-512.png' || fail "в манифесте нет значка 512"
sw=$(curl -sS --max-time 20 "${CURL_TLS[@]}" "$ORIGIN/sw.js")
echo "$sw" | contains "aurora-shell-" || fail "service worker без версии оболочки"
echo "$sw" | contains "startsWith('/api/')" || fail "service worker не исключает /api из кэша"
expect_status 200 "$ORIGIN/icons/icon-192.png"
expect_status 200 "$ORIGIN/app.js"
pass "страница, манифест, service worker и значки отдаются через caddy; /api не кэшируется"

# --- 2. Внутренний API снаружи недоступен, без сессии — 401 ---
set +e
curl -sS --max-time 2 -o /dev/null "http://127.0.0.1:7080/internal/v1/status" 2>/dev/null
unpublished=$?
set -e
[ "$unpublished" -ne 0 ] || fail "внутренний API ядра доступен снаружи"
expect_status 401 "$ORIGIN/api/v1/conversations"
pass "внутренний API не опубликован; публичный API без сессии отвечает 401"

# --- 3. Вход: неверный код, верный код, cookie ---
WRONG=$(curl -sS --max-time 20 "${CURL_TLS[@]}" -o "$WORK_WIN/wrong.json" -w '%{http_code}' \
  -H "Origin: $ORIGIN" -H 'Content-Type: application/json' \
  -d '{"password":"e2e-owner-password-123","code":"000000"}' "$ORIGIN/api/v1/session")
[ "$WRONG" = "401" ] || fail "неверный код: ожидался 401, получен $WRONG"
contains "INVALID_CREDENTIALS" < "$WORK/wrong.json" || fail "нет кода INVALID_CREDENTIALS"
CODE=$(totp "$SECRET")
LOGIN=$(curl -sS --max-time 20 "${CURL_TLS[@]}" -D "$WORK_WIN/login.h" -o "$WORK_WIN/login.json" -w '%{http_code}' \
  -H "Origin: $ORIGIN" -H 'Content-Type: application/json' \
  -d "{\"password\":\"$PASSWORD\",\"code\":\"$CODE\"}" "$ORIGIN/api/v1/session")
[ "$LOGIN" = "204" ] || fail "вход: ожидался 204, получен $LOGIN"
grep -qi 'set-cookie: __Host-aurora_session=' "$WORK/login.h" || fail "cookie сессии не выдана"
grep -qi 'set-cookie: .*Secure' "$WORK/login.h" || fail "cookie без Secure"
grep -qi 'set-cookie: .*HttpOnly' "$WORK/login.h" || fail "cookie без HttpOnly"
grep -qi 'set-cookie: .*SameSite=Strict' "$WORK/login.h" || fail "cookie без SameSite=Strict"
COOKIE=$(sed -n 's/^[Ss]et-[Cc]ookie: \(__Host-aurora_session=[^;]*\).*/\1/p' "$WORK/login.h" | head -1)
[ -n "$COOKIE" ] || fail "cookie не разобрана"
session_json=$(curl -sS --max-time 20 "${CURL_TLS[@]}" -H "Cookie: $COOKIE" "$ORIGIN/api/v1/session")
echo "$session_json" | contains '"mode":"password"' || fail "режим сессии не password: $session_json"
STATUS_JSON=$(curl -sS --max-time 20 "${CURL_TLS[@]}" -H "Cookie: $COOKIE" "$ORIGIN/api/v1/status")
echo "$STATUS_JSON" | contains '"activity"' || fail "в состоянии нет текущей деятельности: $STATUS_JSON"
echo "$STATUS_JSON" | contains '"state":"idle"' || fail "без работы Аврора не «свободна»: $STATUS_JSON"
echo "$STATUS_JSON" | contains '"title":"Аврора свободна"' || fail "заголовок деятельности не тот: $STATUS_JSON"
pass "вход по паролю и TOTP: неверный код — 401, верный — 204 и защищённая cookie"

# --- Подписка на уведомления и доставка через поддельные службы ---
openssl ecparam -name prime256v1 -genkey -noout -out "$WORK_WIN/ua.pem" 2>/dev/null
P256DH=$(openssl ec -in "$WORK_WIN/ua.pem" -pubout -outform DER 2>/dev/null | tail -c 65 \
  | base64 -w0 | tr '+/' '-_' | tr -d '=')
AUTH=$(openssl rand 16 | base64 -w0 | tr '+/' '-_' | tr -d '=')
[ ${#P256DH} -ge 80 ] || fail "ключ подписки не создан"
SUBSCRIBE_BODY="$WORK_WIN/subscription.json"
subscribe() {
  printf '{"endpoint":"%s","keys":{"p256dh":"%s","auth":"%s"}}' "$1" "$P256DH" "$AUTH" \
    > "$WORK/subscription.json"
  curl -sS --max-time 20 "${CURL_TLS[@]}" -o "$WORK_WIN/subscription.out" -w '%{http_code}' \
    -H "Cookie: $COOKIE" -H "Origin: $ORIGIN" -H 'Content-Type: application/json' \
    --data-binary "@$SUBSCRIBE_BODY" "$ORIGIN/api/v1/push/subscriptions"
}
PUSH_STATE=$(curl -sS --max-time 20 "${CURL_TLS[@]}" -H "Cookie: $COOKIE" "$ORIGIN/api/v1/push")
echo "$PUSH_STATE" | contains '"enabled":true' || fail "уведомления выключены: $PUSH_STATE"
echo "$PUSH_STATE" | contains '"public_key"' || fail "нет ключа VAPID: $PUSH_STATE"
code=$(subscribe "http://push-ok:8081/sub/ok")
[ "$code" = "204" ] || fail "подписка ok: $code: $(cat "$WORK/subscription.out")"
code=$(subscribe "http://push-gone:8081/sub/gone")
[ "$code" = "204" ] || fail "подписка gone: $code: $(cat "$WORK/subscription.out")"
[ "$(sql "SELECT count(*) FROM web.push_subscriptions")" = "2" ] || fail "подписки не записаны"

# --- 4. Диалог, сообщение и ответ; чужой Origin отклоняется ---
CREATED=$(curl -sS --max-time 20 "${CURL_TLS[@]}" -o "$WORK_WIN/conversation.json" -w '%{http_code}' \
  -H "Cookie: $COOKIE" -H "Origin: $ORIGIN" -H 'Content-Type: application/json' \
  -d '{}' "$ORIGIN/api/v1/conversations")
[ "$CREATED" = "201" ] || fail "создание диалога: ожидался 201, получен $CREATED"
CONVERSATION=$(sed -n 's/.*"id":"\([^"]*\)".*/\1/p' "$WORK/conversation.json" | head -1)
[ -n "$CONVERSATION" ] || fail "идентификатор диалога не найден"
expect_status 403 -X POST -H "Cookie: $COOKIE" -H "Origin: https://evil.example" \
  -H 'Content-Type: application/json' -d '{}' "$ORIGIN/api/v1/conversations"
# Тело — файлом: кириллица в аргументе команды на Windows искажается при передаче программе.
cat > "$WORK/send_request.json" <<JSON
{"text":"Привет, Аврора!","client_message_id":"$(random_uuid)"}
JSON
SENT=$(curl -sS --max-time 30 "${CURL_TLS[@]}" -o "$WORK_WIN/send.json" -w '%{http_code}' \
  -H "Cookie: $COOKIE" -H "Origin: $ORIGIN" -H 'Content-Type: application/json' \
  --data-binary "@$(host_path "$WORK/send_request.json")" \
  "$ORIGIN/api/v1/conversations/$CONVERSATION/messages")
[ "$SENT" = "200" ] || fail "отправка: ожидался 200, получен $SENT: $(cat "$WORK/send.json")"
contains "Web e2e reply" < "$WORK/send.json" || fail "ответ модели не получен: $(cat "$WORK/send.json")"
HISTORY=$(curl -sS --max-time 20 "${CURL_TLS[@]}" -H "Cookie: $COOKIE" \
  "$ORIGIN/api/v1/conversations/$CONVERSATION/messages")
echo "$HISTORY" | contains "Привет, Аврора!" || fail "в истории нет сообщения владельца"
echo "$HISTORY" | contains "Web e2e reply" || fail "в истории нет ответа Авроры"
[ "$(sql "SELECT count(*) FROM conversation.messages WHERE conversation_id = '$CONVERSATION'")" = "2" ] \
  || fail "в базе не два сообщения"
pass "диалог, сообщение владельца и ответ Авроры сохранены; чужой Origin — 403"

# --- Доставка уведомления и удаление отвергнутой подписки ---
for _ in $(seq 1 40); do
  pushed=$(docker exec "$PUSH_OK" sh -c 'ls /tmp/request.* 2>/dev/null | wc -l' | tr -d ' ')
  [ "${pushed:-0}" -ge 1 ] && break
  sleep 0.5
done
[ "${pushed:-0}" -ge 1 ] || fail "служба доставки не получила уведомление"
request=$(docker exec "$PUSH_OK" cat /tmp/request.1)
echo "$request" | contains "POST /sub/ok" || fail "нет запроса к службе доставки: $request"
echo "$request" | contains "authorization: vapid t=" || fail "нет VAPID-подписи"
echo "$request" | contains "content-encoding: aes128gcm" || fail "нет шифрования aes128gcm"
echo "$request" | contains "ttl: 600" || fail "нет заголовка TTL"
for _ in $(seq 1 20); do
  gone=$(sql "SELECT count(*) FROM web.push_subscriptions WHERE endpoint LIKE '%gone%'")
  [ "$gone" = "0" ] && break
  sleep 0.5
done
[ "$gone" = "0" ] || fail "подписка, отвергнутая службой (410), не удалена"
[ "$(sql "SELECT last_notification FROM web.delivery")" -gt 0 ] || fail "номер доставленного не сохранён"
pass "уведомление доставлено службе (VAPID, aes128gcm); подписка с 410 удалена; номер доставленного сохранён"

# --- 5. Перезапуск ядра и адаптера: та же сессия, тот же диалог, та же история ---
delivered_before=$(sql "SELECT last_notification FROM web.delivery")
docker restart "$CORE" "$WEB" >/dev/null
for _ in $(seq 1 120); do
  code=$(curl -sS -o "$WORK_WIN/status.json" -w '%{http_code}' --max-time 5 "${CURL_TLS[@]}" "$ORIGIN/" 2>/dev/null || true)
  [ "$code" = "200" ] && break
  sleep 0.5
done
[ "$code" = "200" ] || fail "страница не открылась после перезапуска"
LIST=$(curl -sS --max-time 20 "${CURL_TLS[@]}" -H "Cookie: $COOKIE" "$ORIGIN/api/v1/conversations")
echo "$LIST" | contains "$CONVERSATION" || fail "диалог пропал после перезапуска"
HISTORY=$(curl -sS --max-time 20 "${CURL_TLS[@]}" -H "Cookie: $COOKIE" \
  "$ORIGIN/api/v1/conversations/$CONVERSATION/messages")
echo "$HISTORY" | contains "Web e2e reply" || fail "история пропала после перезапуска"
[ "$(sql "SELECT last_notification FROM web.delivery")" = "$delivered_before" ] \
  || fail "номер доставленного уведомления изменился без новых событий"
pass "после перезапуска ядра и адаптера сессия, диалог и история сохраняются; доставленные уведомления не повторяются"

# --- 6. Выход и завершение сессии ---
expect_status 204 -X DELETE -H "Cookie: $COOKIE" -H "Origin: $ORIGIN" "$ORIGIN/api/v1/session"
expect_status 401 -H "Cookie: $COOKIE" "$ORIGIN/api/v1/session"
pass "выход завершает сессию"

# --- 7. «Аврора недоступна» и «снова доступна» ---
push_count() { docker exec "$PUSH_OK" sh -c 'ls /tmp/request.* 2>/dev/null | wc -l' | tr -d ' '; }
before=$(push_count)
docker stop "$CORE" >/dev/null
for _ in $(seq 1 30); do
  down=$(push_count)
  [ "${down:-0}" -gt "${before:-0}" ] && break
  sleep 1
done
[ "${down:-0}" -gt "${before:-0}" ] || fail "уведомление о недоступности ядра не отправлено"
docker start "$CORE" >/dev/null
for _ in $(seq 1 30); do
  back=$(push_count)
  [ "${back:-0}" -gt "${down:-0}" ] && break
  sleep 1
done
[ "${back:-0}" -gt "${down:-0}" ] || fail "уведомление о возвращении ядра не отправлено"
pass "уведомления о недоступности и возвращении ядра отправлены"

echo "все проверки веб-чата пройдены"
