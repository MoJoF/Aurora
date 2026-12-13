#!/usr/bin/env bash
# Сквозная проверка интеллектуального слоя в контейнерах (docs/04-intelligence/AI_GATEWAY_V1.md §9–11):
# реестр и ключ модели из секрета, вопрос владельца, сборка запроса из идентичности, личности и памяти без
# личных воспоминаний, журнал обращений и расходы, отказ модели, отсутствие ключа, неизменность идентичности,
# личности и памяти при замене модели и перезапуске (снимок преемственности до и после).
#
# Использование: scripts/ai-e2e.sh <образ ядра> <образ резервирования>
# Требования: Docker. Создаёт и удаляет сеть, контейнеры и тома. Сети за пределами Docker и настоящего ключа
# не нужно: модель — поддельный OpenAI-совместимый сервер во внутренней сети (`local = true`), ключ — тестовый.
set -euo pipefail
# Поиск в выводе команды: вход читается целиком (`cmd | grep -q` при pipefail ненадёжен — SIGPIPE).
contains() { local text; text=$(cat); grep -q -- "$1" <<<"$text"; }

CORE_IMAGE=${1:?укажите образ ядра}
BACKUP_IMAGE=${2:?укажите образ резервирования}
NET=aurora-ai-e2e
PG=aurora-ai-e2e-pg
CORE=aurora-ai-e2e-core
MODEL=aurora-ai-e2e-model
VOLUME=aurora-ai-e2e-backups
KEYS=aurora-ai-e2e-keys
DB=aurora
ADMIN_USER=aurora_admin
MODEL_KEY=e2e-model-key-not-a-secret
CHANNEL_TOKEN=e2e-channel-token-not-a-secret-0123456789
export MSYS_NO_PATHCONV=1
host_path() { if command -v cygpath >/dev/null 2>&1; then cygpath -m "$1"; else echo "$1"; fi; }
random() { head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n'; }
ADMIN_PW=$(random)
APP_PW=$(random)
BACKUP_PW=$(random)
WORK=""

cleanup() {
  docker rm -f -v "$CORE" "$MODEL" "$PG" >/dev/null 2>&1 || true
  docker volume rm "$VOLUME" "$KEYS" >/dev/null 2>&1 || true
  docker network rm "$NET" >/dev/null 2>&1 || true
  [ -z "$WORK" ] || rm -rf "$WORK"
}
trap cleanup EXIT
cleanup
WORK=$(mktemp -d)

fail() {
  echo "ПРОВАЛ: $*" >&2
  docker logs "$CORE" 2>&1 | tail -20 >&2 || true
  exit 1
}
pass() { echo "ok: $*"; }

backup() {
  docker run --rm --network "$NET" -v "$VOLUME:/var/lib/aurora-backup" \
    -e AURORA_DB_HOST="$PG" -e AURORA_DB_NAME="$DB" \
    -e AURORA_DB_ADMIN_USER="$ADMIN_USER" -e AURORA_DB_ADMIN_PASSWORD="$ADMIN_PW" \
    -e AURORA_DB_APP_PASSWORD="$APP_PW" -e AURORA_BACKUP_DB_PASSWORD="$BACKUP_PW" \
    "$BACKUP_IMAGE" "$@"
}
expect_code() {
  local expected=$1
  shift
  set +e
  out=$("$@" 2>&1)
  code=$?
  set -e
  [ "$code" -eq "$expected" ] || fail "$*: ожидался код $expected, получен $code: $out"
  echo "$out"
}
sql() { docker exec "$PG" psql -X -q -U "$ADMIN_USER" -d "$DB" -tAc "$1"; }

# Команда владельца в контейнере ядра; ключ модели — файлом (NO_MODEL_KEY=1 — без него).
owner() {
  local model_env=(-e AURORA_E2E_MODEL_KEY_FILE=/keys/model_key)
  [ -z "${NO_MODEL_KEY:-}" ] || model_env=()
  docker run --rm -i --network "$NET" --user 10001 --entrypoint /usr/local/bin/aurora \
    -e AURORA_ENV=test -e AURORA_CONFIG_DIR=/cfg -e AURORA_DB_PASSWORD="$APP_PW" \
    -e AURORA_IDENTITY_KEY_FILE=/keys/identity_key "${model_env[@]}" \
    -v "$(host_path "$WORK"):/cfg:ro" -v "$KEYS:/keys:ro" \
    "$CORE_IMAGE" "$@"
}
json_field() { echo "$2" | sed -n "s/.*\"$1\": \"\{0,1\}\([^\",]*\)\"\{0,1\},\{0,1\}$/\1/p" | head -1; }

cat > "$WORK/test.toml" <<TOML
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
api_key_secret = "AURORA_E2E_MODEL_KEY"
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
chmod 755 "$WORK"
chmod 644 "$WORK/test.toml"

# Поддельная модель: на каждое соединение — один ответ в формате OpenAI; полученный запрос сохраняется в
# /tmp/request.<n>. Content-Length — в байтах (`wc -c`): `${#body}` в UTF-8-локали считает символы.
start_model() {
  local body length response
  body='{"id":"e2e","object":"chat.completion","model":"local-e2e-model","choices":[{"index":0,"message":{"role":"assistant","content":"Ты любишь джаз."},"finish_reason":"stop"}],"usage":{"prompt_tokens":1000,"completion_tokens":100,"total_tokens":1100}}'
  length=$(printf "%s" "$body" | wc -c)
  response=$'HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: '"${length// /}"$'\r\n\r\n'"$body"
  docker run -d --name "$MODEL" --network "$NET" -e RESPONSE="$response" alpine:3 \
    sh -c 'i=0; while true; do i=$((i+1)); printf "%s" "$RESPONSE" | nc -l -p 8080 > /tmp/request.$i; done' >/dev/null
}
start_core() {
  docker rm -f "$CORE" >/dev/null 2>&1 || true
  local model_env=(-e AURORA_E2E_MODEL_KEY_FILE=/keys/model_key)
  [ -z "${NO_MODEL_KEY:-}" ] || model_env=()
  docker run -d --name "$CORE" --network "$NET" --user 10001 \
    --entrypoint /usr/local/bin/aurora \
    -e AURORA_ENV=test -e AURORA_CONFIG_DIR=/cfg -e AURORA_NODE=ai-e2e \
    -e AURORA_DB_PASSWORD="$APP_PW" -e AURORA_IDENTITY_KEY_FILE=/keys/identity_key "${model_env[@]}" \
    -e AURORA_CHANNEL_WEB_TOKEN="$CHANNEL_TOKEN" \
    -v "$(host_path "$WORK"):/cfg:ro" -v "$KEYS:/keys:ro" \
    "$CORE_IMAGE" >/dev/null
}

# --- Подготовка: сеть, база, ключи, идентичность, личность, память ---
docker network create "$NET" >/dev/null
docker volume create "$VOLUME" >/dev/null
docker volume create "$KEYS" >/dev/null
docker run --rm --user root -v "$KEYS:/keys" --entrypoint sh "$CORE_IMAGE" \
  -c "chown 10001:10001 /keys && chmod 700 /keys"
docker run -d --name "$PG" --network "$NET" \
  -e POSTGRES_USER="$ADMIN_USER" -e POSTGRES_PASSWORD="$ADMIN_PW" -e POSTGRES_DB="$DB" \
  postgres:18-alpine >/dev/null
for _ in $(seq 1 60); do
  docker exec "$PG" pg_isready -h 127.0.0.1 -U "$ADMIN_USER" -d "$DB" >/dev/null 2>&1 && break
  sleep 0.5
done
backup migrate >/dev/null
backup provision-roles >/dev/null
# Ключ Авроры и тестовый ключ модели — файлы с правами 600, как секреты на сервере.
docker run --rm --user 10001 -v "$KEYS:/keys" -e MODEL_KEY="$MODEL_KEY" --entrypoint sh "$CORE_IMAGE" \
  -c '/usr/local/bin/aurora identity keygen /keys/identity_key >/dev/null && umask 077 && printf "%s\n" "$MODEL_KEY" > /keys/model_key'
AURORA_ID=$(json_field aurora_id "$(owner identity init --reason "первый запуск")")
[ -n "$AURORA_ID" ] || fail "идентичность не создана"
owner personality init --reason "первый запуск" >/dev/null
echo '{"kind":"fact","summary":"Владелец любит джаз","basis":"confirmed"}' \
  | owner memory remember - --reason "тест" >/dev/null
echo '{"kind":"fact","summary":"Владелец слушает джаз от бессонницы","basis":"reported","sensitivity":"personal"}' \
  | owner memory remember - --reason "тест" >/dev/null
NO_MODEL_KEY=1 owner continuity snapshot > "$WORK/before.json"
start_model
pass "подготовлено: идентичность $AURORA_ID, личность, обычное и личное воспоминания; поддельная модель запущена"

# --- 1. Реестр: модель и наличие ключа; значение ключа не выводится ---
out=$(owner ai models)
echo "$out" | contains '"id": "local-e2e"' || fail "в реестре нет модели: $out"
echo "$out" | contains 'AURORA_E2E_MODEL_KEY: загружен' || fail "ключ модели не загружен: $out"
echo "$out" | contains "$MODEL_KEY" && fail "значение ключа в выводе: $out"
out=$(NO_MODEL_KEY=1 owner ai models)
echo "$out" | contains '"key": "нет: ' || fail "отсутствие ключа не названо: $out"
pass "ai models: модель, порядок, цены, ключ из секрета (значение не выводится)"

# --- 2. Вопрос владельца: ответ, контекст, личное не передано, журнал ---
out=$(owner ai ask --show-context "Какой джаз я люблю?")
echo "$out" | contains '"answer": "Ты любишь джаз."' || fail "нет ответа модели: $out"
echo "$out" | contains '"excluded_personal": 1' || fail "личное воспоминание не исключено: $out"
echo "$out" | contains '"amount": "0.000420"' || fail "стоимость не та (1000 × 0.30 + 100 × 1.20 = 420 миллионных): $out"
echo "$out" | contains 'Владелец любит джаз' || fail "в контексте нет воспоминания: $out"
echo "$out" | contains "$AURORA_ID" || fail "в контексте нет Aurora ID: $out"
echo "$out" | contains 'бессонниц' && fail "личное воспоминание в контексте: $out"
request=$(docker exec "$MODEL" cat /tmp/request.1)
echo "$request" | contains "POST /chat/completions" || fail "модель не получила запрос: $request"
echo "$request" | contains "Bearer $MODEL_KEY" || fail "ключ не передан поставщику: $request"
echo "$request" | contains 'бессонниц' && fail "модель получила личное воспоминание"
[ "$(sql "SELECT count(*) FROM intelligence.requests WHERE outcome = 'ok' AND cost_micro = 420 AND excluded_personal = 1 AND model_id = 'local-e2e' AND provider_model = 'local-e2e-model'")" = 1 ] \
  || fail "обращение не записано в журнал: $(sql "SELECT * FROM intelligence.requests")"
pass "ai ask: ответ модели, контекст из идентичности, личности и памяти; личное не передано; журнал и стоимость"

# --- 3. Ядро с включённым слоем запускается и останавливается штатно ---
start_core
for _ in $(seq 1 60); do
  docker logs "$CORE" 2>&1 | contains "экземпляр зарегистрирован" && break
  [ "$(docker inspect -f '{{.State.Running}}' "$CORE")" = "true" ] || fail "ядро завершилось при запуске"
  sleep 0.5
done
docker logs "$CORE" 2>&1 | contains "интеллектуальный слой подключён" || fail "компонент ai не запущен"
docker stop -t 20 "$CORE" >/dev/null
[ "$(docker inspect -f '{{.State.ExitCode}}' "$CORE")" -eq 0 ] || fail "ядро не остановилось штатно"
[ "$(docker exec "$MODEL" sh -c 'ls /tmp/request.* | wc -l')" -le 2 ] || fail "ядро обращалось к модели при запуске"
pass "ядро со слоем запускается без обращений к модели и останавливается штатно"

# --- 4. Без ключа: ядро и команда — ошибка конфигурации (78) ---
NO_MODEL_KEY=1 start_core
for _ in $(seq 1 30); do
  [ "$(docker inspect -f '{{.State.Running}}' "$CORE")" = "true" ] || break
  sleep 0.5
done
[ "$(docker inspect -f '{{.State.ExitCode}}' "$CORE")" -eq 78 ] || fail "ядро без ключа модели должно завершиться с кодом 78"
NO_MODEL_KEY=1 expect_code 78 owner ai ask "Привет" | contains "AURORA_E2E_MODEL_KEY" || fail "ошибка не называет секрет"
pass "без ключа модели ядро и ai ask завершаются с кодом 78"

# --- 5. Замена модели в реестре и перезапуск: Аврора та же, запрос к новой модели тот же ---
sed -i 's/^id = "local-e2e"$/id = "local-e2e-b"/' "$WORK/test.toml"
start_core
for _ in $(seq 1 60); do
  docker logs "$CORE" 2>&1 | contains "экземпляр зарегистрирован" && break
  [ "$(docker inspect -f '{{.State.Running}}' "$CORE")" = "true" ] || fail "ядро с новой моделью завершилось при запуске"
  sleep 0.5
done
docker stop -t 20 "$CORE" >/dev/null
[ "$(docker inspect -f '{{.State.ExitCode}}' "$CORE")" -eq 0 ] || fail "ядро с новой моделью не остановилось штатно"
out=$(owner ai ask "Какой джаз я люблю?")
echo "$out" | contains '"model": "local-e2e-b"' || fail "ответила не новая модель: $out"
body() { docker exec "$MODEL" cat "/tmp/request.$1" | tr -d '\r' | sed '1,/^$/d'; }
[ -n "$(body 1)" ] && [ "$(body 1)" = "$(body 2)" ] || fail "запрос к новой модели отличается: $(body 1) / $(body 2)"
[ "$(sql "SELECT count(*) FROM intelligence.requests WHERE outcome = 'ok' AND model_id = 'local-e2e-b'")" = 1 ] \
  || fail "обращение к новой модели не записано"
pass "замена модели и перезапуск: новой модели ушёл тот же запрос (та же Аврора)"

# --- 6. Канал общения: внутренний API ядра только с токеном канала; диалог, ответ, уведомление ---
start_core
for _ in $(seq 1 60); do
  docker logs "$CORE" 2>&1 | contains "внутренний API каналов открыт" && break
  [ "$(docker inspect -f '{{.State.Running}}' "$CORE")" = "true" ] || fail "ядро с каналом общения завершилось при запуске"
  sleep 0.5
done
# Запрос к API из отдельного контейнера во внутренней сети (busybox wget); на узел порт не публикуется.
channel() {
  local token=$1 path=$2 data=${3:-}
  local args=(-q -O - -T 30 --header "Content-Type: application/json")
  [ -z "$token" ] || args+=(--header "Authorization: Bearer $token")
  [ -z "$data" ] || args+=(--post-data "$data")
  docker run --rm --network "$NET" alpine:3 wget "${args[@]}" "http://$CORE:7080$path" 2>&1
}
[ -z "$(docker port "$CORE")" ] || fail "порт ядра опубликован на узле: $(docker port "$CORE")"
out=$(channel "" /internal/v1/status) || true
echo "$out" | contains "401" || fail "API без токена не отклонён: $out"
out=$(channel "wrong-token-wrong-token-wrong-token-00" /internal/v1/status) || true
echo "$out" | contains "401" || fail "чужой токен не отклонён: $out"
out=$(channel "$CHANNEL_TOKEN" /internal/v1/conversations '{"title":"e2e"}')
CONV=$(echo "$out" | sed -n 's/.*"id":"\([0-9a-f-]*\)".*/\1/p' | head -1)
[ -n "$CONV" ] || fail "диалог не создан: $out"
out=$(channel "$CHANNEL_TOKEN" "/internal/v1/conversations/$CONV/messages" \
  '{"text":"Какой джаз я люблю?","client_message_id":"01a00000-0000-7000-8000-000000000001"}')
echo "$out" | contains '"author":"aurora"' || fail "Аврора не ответила через канал: $out"
channel "$CHANNEL_TOKEN" "/internal/v1/notifications?after=0" | contains '"kind":"reply"' \
  || fail "нет уведомления об ответе"
docker stop -t 20 "$CORE" >/dev/null
[ "$(docker inspect -f '{{.State.ExitCode}}' "$CORE")" -eq 0 ] || fail "ядро с каналом общения не остановилось штатно"
pass "канал общения: без токена — 401, порт не опубликован; диалог, ответ Авроры, уведомление"

# --- 7. Модель недоступна: явный отказ (код 1), обращение в журнале с нулевой стоимостью ---
docker rm -f "$MODEL" >/dev/null
out=$(expect_code 1 owner ai ask "Что ты помнишь про джаз?")
echo "$out" | contains "записано в журнал" || fail "нет ссылки на журнал: $out"
[ "$(sql "SELECT count(*) FROM intelligence.requests WHERE outcome = 'transient' AND cost_micro = 0")" = 1 ] \
  || fail "отказ не записан: $(sql "SELECT outcome, cost_micro FROM intelligence.requests")"
pass "модель недоступна: ответ не имитируется (код 1), обращение записано"

# --- 8. Расходы ---
out=$(owner ai usage --from "$(date -u +%Y-%m-%d)")
echo "$out" | tr -d ' \n' | contains '"totals":\[{"cost":"0.001260","currency":"USD","failed":0,"requests":3}\]' \
  && echo "$out" | contains '"failed_without_answer": 1' || fail "итоги расходов не те: $out"
pass "ai usage: обращения и расходы за день"

# --- 9. Ответы модели не изменили идентичность, личность и память ---
out=$(NO_MODEL_KEY=1 expect_code 0 owner continuity compare - < "$WORK/before.json")
[ "$(json_field status "$out")" = "identical" ] || fail "после обращений к модели снимок изменился: $out"
pass "снимок преемственности после обращений к модели — identical"

echo "Все проверки пройдены."
