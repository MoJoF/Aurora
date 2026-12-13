#!/usr/bin/env bash
# Сквозная проверка преемственности (docs/03-identity-memory/CONTINUITY_V1.md §7, PHASE-08): идентичность,
# личность и память переживают штатный перезапуск, аварийное завершение и потерю сервера базы с
# восстановлением из копии на чистом сервере; снимок преемственности подтверждает отсутствие потерь и
# обнаруживает утрату данных, записанных после копии.
#
# Использование: scripts/continuity-e2e.sh <образ ядра> <образ резервирования>
# Требования: Docker. Создаёт и удаляет сеть, контейнеры и тома.
#
# «Чистый сервер» — новый контейнер PostgreSQL без данных. Том копий и том ключей сохраняются: они
# изображают копии и ключ Авроры, которые владелец держит вне сервера (внешнее хранилище копий — TASK-0049).
set -euo pipefail
# Поиск в выводе команды: вход читается целиком (`cmd | grep -q` при pipefail ненадёжен — SIGPIPE).
contains() { local text; text=$(cat); grep -q -- "$1" <<<"$text"; }

CORE_IMAGE=${1:?укажите образ ядра}
BACKUP_IMAGE=${2:?укажите образ резервирования}
NET=aurora-continuity-e2e
PG=aurora-continuity-e2e-pg
CORE=aurora-continuity-e2e-core
VOLUME=aurora-continuity-e2e-backups
KEYS=aurora-continuity-e2e-keys
DB=aurora
ADMIN_USER=aurora_admin
export MSYS_NO_PATHCONV=1
host_path() { if command -v cygpath >/dev/null 2>&1; then cygpath -m "$1"; else echo "$1"; fi; }
random() { head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n'; }
ADMIN_PW=$(random)
APP_PW=$(random)
BACKUP_PW=$(random)
WORK=""

cleanup() {
  docker rm -f -v "$CORE" "$PG" >/dev/null 2>&1 || true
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

# Команда владельца в контейнере ядра: aurora <подсистема> …; stdin передаётся команде.
# Ключ Авроры — только для команд, которые подписывают события (NO_KEY=1 — без ключа).
owner() {
  local key_env=(-e AURORA_IDENTITY_KEY_FILE=/keys/identity_key)
  [ -z "${NO_KEY:-}" ] || key_env=()
  docker run --rm -i --network "$NET" --user 10001 --entrypoint /usr/local/bin/aurora \
    -e AURORA_ENV=test -e AURORA_CONFIG_DIR=/cfg -e AURORA_DB_PASSWORD="$APP_PW" "${key_env[@]}" \
    -v "$(host_path "$WORK"):/cfg:ro" -v "$KEYS:/keys:ro" \
    "$CORE_IMAGE" "$@"
}
# Снимок и сравнение не требуют ключа Авроры: только чтение.
continuity() { NO_KEY=1 owner continuity "$@"; }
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
TOML
chmod 755 "$WORK"
chmod 644 "$WORK/test.toml"

start_pg() {
  docker run -d --name "$PG" --network "$NET" \
    -e POSTGRES_USER="$ADMIN_USER" -e POSTGRES_PASSWORD="$ADMIN_PW" -e POSTGRES_DB="$DB" \
    postgres:18-alpine >/dev/null
  for _ in $(seq 1 60); do
    docker exec "$PG" pg_isready -h 127.0.0.1 -U "$ADMIN_USER" -d "$DB" >/dev/null 2>&1 && return 0
    sleep 0.5
  done
  fail "сервер базы не запустился"
}
start_core() {
  docker rm -f "$CORE" >/dev/null 2>&1 || true
  docker run -d --name "$CORE" --network "$NET" --user 10001 \
    --entrypoint /usr/local/bin/aurora \
    -e AURORA_ENV=test -e AURORA_CONFIG_DIR=/cfg -e AURORA_NODE=continuity-e2e \
    -e AURORA_DB_PASSWORD="$APP_PW" -e AURORA_IDENTITY_KEY_FILE=/keys/identity_key \
    -v "$(host_path "$WORK"):/cfg:ro" -v "$KEYS:/keys:ro" \
    "$CORE_IMAGE" >/dev/null
  # Ядро готово, когда зарегистрировало экземпляр (после проверки идентичности, личности и памяти).
  for _ in $(seq 1 60); do
    docker logs "$CORE" 2>&1 | contains "экземпляр зарегистрирован" && break
    [ "$(docker inspect -f '{{.State.Running}}' "$CORE")" = "true" ] || fail "ядро завершилось при запуске"
    sleep 0.5
  done
  local logs
  logs=$(docker logs "$CORE" 2>&1)
  for line in "экземпляр зарегистрирован" "идентичность проверена" "личность проверена" "память проверена"; do
    contains "$line" <<<"$logs" || fail "в журнале ядра нет «$line»"
  done
}
stop_core() {
  docker stop -t 20 "$CORE" >/dev/null
  code=$(docker inspect -f '{{.State.ExitCode}}' "$CORE")
  [ "$code" -eq 0 ] || fail "ядро завершилось с кодом $code"
}
# Сравнение с сохранённым снимком: compare <файл> <ожидаемый код> <ожидаемый статус>.
compare() {
  local out
  out=$(expect_code "$2" continuity compare - < "$1")
  [ "$(json_field status "$out")" = "$3" ] || fail "сравнение с $1: ожидался статус $3: $out"
  echo "$out"
}
# Содержание восстановилось: идентичность, интерес из изменения личности, воспоминание, стёртое — стёрто.
check_content() {
  owner identity show | contains "\"aurora_id\": \"$AURORA_ID\"" || fail "$1: идентичность не та"
  owner personality show | contains '"key": "astronomy"' || fail "$1: нет изменения личности"
  owner personality history | contains "владелец рассказал о звёздах" || fail "$1: нет основания изменения личности"
  owner memory recall "джаз" | contains "$JAZZ" || fail "$1: воспоминание не находится"
  owner memory related "$JAZZ" | contains "$CONCERT" || fail "$1: связь воспоминаний утрачена"
  out=$(owner memory show "$PRIVATE")
  contains '"status": "erased"' <<<"$out" && contains '"content": null' <<<"$out" \
    || fail "$1: стёртое содержание вернулось: $out"
}

# --- Подготовка: сеть, тома копий и ключей, сервер базы ---
docker network create "$NET" >/dev/null
docker volume create "$VOLUME" >/dev/null
docker volume create "$KEYS" >/dev/null
docker run --rm --user root -v "$KEYS:/keys" --entrypoint sh "$CORE_IMAGE" \
  -c "chown 10001:10001 /keys && chmod 700 /keys"
start_pg
backup migrate >/dev/null
backup provision-roles >/dev/null
docker run --rm --network "$NET" --user 10001 --entrypoint /usr/local/bin/aurora \
  -e AURORA_ENV=test -e AURORA_CONFIG_DIR=/cfg -e AURORA_DB_PASSWORD="$APP_PW" \
  -e AURORA_IDENTITY_KEY_FILE=/keys/identity_key \
  -v "$(host_path "$WORK"):/cfg:ro" -v "$KEYS:/keys" \
  "$CORE_IMAGE" identity keygen /keys/identity_key >/dev/null
AURORA_ID=$(json_field aurora_id "$(owner identity init --reason "первый запуск")")
[ -n "$AURORA_ID" ] || fail "идентичность не создана"
owner personality init --reason "первый запуск" >/dev/null
pass "сервер подготовлен: идентичность $AURORA_ID и начальный профиль личности созданы владельцем"

# --- 1–2. Изменение личности и тестовые воспоминания ---
cat > "$WORK/interest.json" <<'JSON'
{"type":"element.added","element":{"kind":"interest","key":"astronomy","name":"Астрономия","description":"","level":40,"status":"active"}}
JSON
owner personality change - --reason "владелец рассказал о звёздах" < "$WORK/interest.json" >/dev/null
remember() { json_field id "$(echo "$1" | owner memory remember - --reason "${2:-тестовое воспоминание}")"; }
JAZZ=$(remember '{"kind":"fact","summary":"Владелец любит джаз","subject":"owner","attribute":"favorite-music","value":"джаз","basis":"confirmed"}')
CONCERT=$(remember '{"kind":"episode","summary":"Владелец рассказал о джазовом концерте","basis":"reported","occurred_at":"2026-11-20","participants":["owner"]}')
OLD=$(remember '{"kind":"fact","summary":"Владелец работает по ночам","basis":"inferred","confidence":40}')
PRIVATE=$(remember '{"kind":"episode","summary":"Владелец рассказал о семейном событии","basis":"confirmed","sensitivity":"personal","occurred_at":"2026-12-01"}')
[ -n "$JAZZ" ] && [ -n "$CONCERT" ] && [ -n "$OLD" ] && [ -n "$PRIVATE" ] || fail "воспоминания не записаны"
owner memory link "$CONCERT" "$JAZZ" supports --reason "концерт подтверждает вкус" >/dev/null
owner memory archive "$OLD" --reason "устарело" >/dev/null
owner memory erase "$PRIVATE" --reason "владелец попросил стереть" >/dev/null
pass "личность изменена владельцем; 4 воспоминания, связь, архивирование и стирание записаны"

# --- Снимок преемственности S1 (ядро работает) ---
start_core
continuity snapshot > "$WORK/s1.json"
S1=$(cat "$WORK/s1.json")
[ "$(json_field aurora_id "$S1")" = "$AURORA_ID" ] || fail "снимок: не та идентичность: $S1"
[ "$(json_field profile_version "$S1")" = "2" ] || fail "снимок: версия профиля: $S1"
echo "$S1" | tr -d ' \n' | contains '"events":7,"head_hash":"[0-9a-f]*","links":1,"memories":{"active":2,"archived":1,"erased":1}' \
  || fail "снимок: память: $S1"
expect_code 1 continuity compare - <<<'{"format":1}' | contains "снимок:" || fail "неверный снимок не отклонён"
pass "снимок S1 построен после полной проверки (без ключа Авроры): профиль версии 2, память — 7 событий"

# --- 3–4. Штатная остановка и перезапуск ---
stop_core
start_core
compare "$WORK/s1.json" 0 identical >/dev/null
check_content "после перезапуска"
pass "штатная остановка (код 0) и перезапуск: состояние то же, что в S1; содержание на месте"

# --- Аварийное завершение (SIGKILL) и перезапуск ---
docker kill -s KILL "$CORE" >/dev/null
[ "$(docker inspect -f '{{.State.ExitCode}}' "$CORE")" -eq 137 ] || fail "ядро не завершено аварийно"
start_core
compare "$WORK/s1.json" 0 identical >/dev/null
check_content "после аварийного завершения"
pass "аварийное завершение (SIGKILL) и перезапуск: состояние то же, что в S1"

# --- 10. Копия при работающем ядре; запись после копии (снимок S2) ---
COPY=$(backup create 2>/dev/null | tail -1)
line=$(backup list | grep "$COPY")
contains '"verification":"verified"' <<<"$line" && contains '"memory_events":7' <<<"$line" \
  || fail "копия не проверена или без памяти: $line"
remember '{"kind":"fact","summary":"Владелец любит звёздное небо","basis":"confirmed"}' "после копии" >/dev/null
continuity snapshot > "$WORK/s2.json"
compare "$WORK/s1.json" 0 continued | contains '"current_events": 8' || fail "S1 → текущее: ожидалось продолжение"
pass "копия $COPY проверена; запись после копии — снимок S2, сравнение с S1: «продолжено»"

# --- 5. Потеря сервера базы: чистый сервер, миграции, восстановление копии ---
stop_core
docker rm -f -v "$PG" >/dev/null
start_pg
[ "$(sql "SELECT count(*) FROM pg_namespace WHERE nspname = 'identity'")" = "0" ] || fail "сервер не чистый"
backup migrate | contains '"applied":\[1,2,3,4,5,6\]' || fail "миграции на чистом сервере"
backup provision-roles >/dev/null
out=$(backup restore "$COPY")
echo "$out" | contains '"previous_kept_as"' || fail "восстановление: $out"
pass "сервер базы потерян; на чистом сервере применены миграции и восстановлена копия $COPY"

# --- 6–9. Проверка идентичности, личности, памяти и истории после восстановления ---
start_core
compare "$WORK/s1.json" 0 identical >/dev/null
check_content "после восстановления"
owner identity verify | contains '"status": "ok"' || fail "идентичность после восстановления"
owner personality verify | contains '"status": "ok"' || fail "личность после восстановления"
owner memory verify | contains '"status": "ok"' || fail "память после восстановления"
[ "$(sql "SELECT count(DISTINCT aurora_id) FROM system.instances")" = "1" ] || fail "экземпляры разных идентичностей"
pass "после восстановления: состояние совпадает с S1, все истории проверены, экземпляры — одной идентичности"

# --- Утрата записанного после копии обнаруживается ---
out=$(compare "$WORK/s2.json" 1 broken)
echo "$out" | contains "памяти: утрачено событий — 1" || fail "утрата не названа: $out"
pass "сравнение с S2: преемственность нарушена (код 1) — названа утрата 1 события памяти после копии"

# --- Аврора продолжает работу на восстановленной базе ---
remember '{"kind":"fact","summary":"Владелец любит звёздное небо","basis":"confirmed"}' "повторно после восстановления" >/dev/null
compare "$WORK/s1.json" 0 continued >/dev/null
stop_core
pass "после восстановления память пополняется; S1 → текущее: «продолжено»; штатная остановка — код 0"

echo "Все проверки пройдены."
