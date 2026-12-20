#!/usr/bin/env bash
# Сквозная проверка хранилища, резервирования, идентичности, личности и памяти в контейнерах
# (docs/08-infrastructure/STORAGE_V1.md §11, docs/03-identity-memory/IDENTITY_V1.md,
# docs/03-identity-memory/PERSONALITY_V1.md, docs/03-identity-memory/MEMORY_V1.md).
#
# Использование: scripts/storage-e2e.sh <образ ядра> <образ резервирования>
# Требования: Docker. Создаёт и удаляет сеть, контейнеры и тома.
#
# Пароли в этой проверке передаются переменными окружения (секрет может быть задан и так);
# в рабочем развёртывании — файлами (<ИМЯ>_FILE), см. deployment/README.md. Ключ Авроры — файлом.
set -euo pipefail
# Поиск в выводе команды: вход читается целиком. `cmd | grep -q` при pipefail ненадёжен — grep выходит на первом
# совпадении, команда получает SIGPIPE, и конвейер считается неуспешным, хотя строка найдена.
contains() { local text; text=$(cat); grep -q -- "$1" <<<"$text"; }

CORE_IMAGE=${1:?укажите образ ядра}
BACKUP_IMAGE=${2:?укажите образ резервирования}
NET=aurora-storage-e2e
PG=aurora-storage-e2e-pg
CORE=aurora-storage-e2e-core
SERVE=aurora-storage-e2e-serve
VOLUME=aurora-storage-e2e-backups
KEYS=aurora-storage-e2e-keys
DB=aurora
ADMIN_USER=aurora_admin
WORK=$(mktemp -d)
export MSYS_NO_PATHCONV=1
host_path() { if command -v cygpath >/dev/null 2>&1; then cygpath -m "$1"; else echo "$1"; fi; }
random() { head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n'; }
ADMIN_PW=$(random)
APP_PW=$(random)
BACKUP_PW=$(random)

cleanup() {
  docker rm -f "$CORE" "$SERVE" "$PG" >/dev/null 2>&1 || true
  docker volume rm "$VOLUME" "$KEYS" >/dev/null 2>&1 || true
  docker network rm "$NET" >/dev/null 2>&1 || true
  rm -rf "$WORK"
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
# Команда должна завершиться с кодом $1; печатает вывод (stdout и stderr).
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
backup_refused() { expect_code 1 backup "$@"; }
sql() { docker exec "$PG" psql -X -q -U "$ADMIN_USER" -d "${2:-$DB}" -tAc "$1"; }

# Команды владельца для идентичности: роль ядра, ключ из файла /keys/$KEY (по умолчанию identity_key).
identity() {
  docker run --rm --network "$NET" --user 10001 --entrypoint /usr/local/bin/aurora \
    -e AURORA_ENV=test -e AURORA_CONFIG_DIR=/cfg -e AURORA_DB_PASSWORD="$APP_PW" \
    -e AURORA_IDENTITY_KEY_FILE="/keys/${KEY:-identity_key}" \
    -v "$(host_path "$WORK"):/cfg:ro" -v "$KEYS:/keys" \
    "$CORE_IMAGE" identity "$@"
}
# Команды владельца для личности; stdin передаётся команде (изменение через `change -`).
personality() {
  docker run --rm -i --network "$NET" --user 10001 --entrypoint /usr/local/bin/aurora \
    -e AURORA_ENV=test -e AURORA_CONFIG_DIR=/cfg -e AURORA_DB_PASSWORD="$APP_PW" \
    -e AURORA_IDENTITY_KEY_FILE="/keys/${KEY:-identity_key}" \
    -v "$(host_path "$WORK"):/cfg:ro" -v "$KEYS:/keys:ro" \
    "$CORE_IMAGE" personality "$@"
}
# Команды владельца для памяти; stdin передаётся команде (запись через `remember -`).
memory() {
  docker run --rm -i --network "$NET" --user 10001 --entrypoint /usr/local/bin/aurora \
    -e AURORA_ENV=test -e AURORA_CONFIG_DIR=/cfg -e AURORA_DB_PASSWORD="$APP_PW" \
    -e AURORA_IDENTITY_KEY_FILE="/keys/${KEY:-identity_key}" \
    -v "$(host_path "$WORK"):/cfg:ro" -v "$KEYS:/keys:ro" \
    "$CORE_IMAGE" memory "$@"
}
# Команды владельца для знаний и опыта; stdin передаётся команде (запись через `add -`).
knowledge() {
  docker run --rm -i --network "$NET" --user 10001 --entrypoint /usr/local/bin/aurora \
    -e AURORA_ENV=test -e AURORA_CONFIG_DIR=/cfg -e AURORA_DB_PASSWORD="$APP_PW" \
    -e AURORA_IDENTITY_KEY_FILE="/keys/${KEY:-identity_key}" \
    -v "$(host_path "$WORK"):/cfg:ro" -v "$KEYS:/keys:ro" \
    "$CORE_IMAGE" knowledge "$@"
}
experience() {
  docker run --rm -i --network "$NET" --user 10001 --entrypoint /usr/local/bin/aurora \
    -e AURORA_ENV=test -e AURORA_CONFIG_DIR=/cfg -e AURORA_DB_PASSWORD="$APP_PW" \
    -e AURORA_IDENTITY_KEY_FILE="/keys/${KEY:-identity_key}" \
    -v "$(host_path "$WORK"):/cfg:ro" -v "$KEYS:/keys:ro" \
    "$CORE_IMAGE" experience "$@"
}
# Значение поля JSON-вывода: json_field <поле> <текст>.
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

# Ядро с ключом /keys/$KEY (по умолчанию identity_key).
start_core() {
  docker rm -f "$CORE" >/dev/null 2>&1 || true
  docker run -d --name "$CORE" --network "$NET" --user 10001 \
    --entrypoint /usr/local/bin/aurora \
    -e AURORA_ENV=test -e AURORA_CONFIG_DIR=/cfg -e AURORA_NODE=storage-e2e \
    -e AURORA_DB_PASSWORD="$APP_PW" -e AURORA_IDENTITY_KEY_FILE="/keys/${KEY:-identity_key}" \
    -v "$(host_path "$WORK"):/cfg:ro" -v "$KEYS:/keys:ro" \
    "$CORE_IMAGE" >/dev/null
}
stop_core() {
  docker stop -t 20 "$CORE" >/dev/null
  code=$(docker inspect -f '{{.State.ExitCode}}' "$CORE")
  [ "$code" -eq 0 ] || fail "ядро завершилось с кодом $code"
}
# Ядро не должно запуститься: код $1, в журнале — текст $2.
core_refuses() {
  start_core
  docker wait "$CORE" >/dev/null
  code=$(docker inspect -f '{{.State.ExitCode}}' "$CORE")
  [ "$code" -eq "$1" ] || fail "ядро: ожидался код $1, получен $code"
  docker logs "$CORE" 2>&1 | contains "$2" || fail "в журнале ядра нет «$2»"
}
# Ждёт, пока в system.instances не станет $1 записей в состоянии running.
wait_running() {
  for _ in $(seq 1 60); do
    [ "$(sql "SELECT count(*) FROM system.instances WHERE status = 'running'" 2>/dev/null || echo -1)" = "$1" ] && return 0
    sleep 0.5
  done
  fail "ожидалось $1 работающих экземпляров, есть: $(sql 'SELECT status FROM system.instances' | tr '\n' ' ')"
}

# --- Подготовка: сеть, сервер базы, том ключей (только для uid 10001) ---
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
docker exec "$PG" pg_isready -h 127.0.0.1 -U "$ADMIN_USER" -d "$DB" >/dev/null || fail "сервер базы не запустился"

# --- 1. Ключ Авроры: создаётся с правами 0600 и не перезаписывается ---
out=$(identity keygen /keys/identity_key)
PUBLIC_KEY=$(json_field public_key "$out")
[ -n "$PUBLIC_KEY" ] || fail "keygen: нет открытого ключа: $out"
mode=$(docker run --rm -v "$KEYS:/keys:ro" --entrypoint stat "$CORE_IMAGE" -c '%a %u' /keys/identity_key)
[ "$mode" = "600 10001" ] || fail "права файла ключа: $mode"
expect_code 1 identity keygen /keys/identity_key | contains "не перезаписан" || fail "ключ перезаписан"
pass "ключ Авроры создан (права 600), повторное создание не перезаписывает файл"

# --- 2. Ядро не запускается на неподготовленной базе ---
start_core
docker wait "$CORE" >/dev/null
code=$(docker inspect -f '{{.State.ExitCode}}' "$CORE")
# Роль aurora_app ещё не существует или схема не создана: ошибка прав (70) или схемы (78) — ядро не работает.
[ "$code" -ne 0 ] || fail "ядро запустилось на неподготовленной базе"
pass "ядро не работает с неподготовленной базой (код $code)"

# --- 3. Миграции владельцем: пустая база — без копии; повтор — ничего не делает ---
out=$(backup migrate)
echo "$out" | contains '"applied":\[1,2,3,4,5,6\]' || fail "первая миграция: $out"
out=$(backup migrate)
echo "$out" | contains '"applied":\[\]' || fail "повторная миграция: $out"
backup provision-roles
pass "миграции применены владельцем, роли получили пароли"

# --- 4. Ядро не создаёт идентичность само ---
core_refuses 78 "aurora identity init"
[ "$(sql "SELECT count(*) FROM identity.aurora")" = "0" ] || fail "ядро создало идентичность"
[ "$(sql "SELECT count(*) FROM system.instances")" = "0" ] || fail "экземпляр без идентичности"
pass "без идентичности ядро не запускается (код 78) и не создаёт её"

# --- 5. Идентичность создаёт владелец, один раз ---
out=$(identity init --reason "первый запуск")
AURORA_ID=$(json_field aurora_id "$out")
[ -n "$AURORA_ID" ] || fail "init: нет aurora_id: $out"
[ "$(json_field public_key "$out")" = "$PUBLIC_KEY" ] || fail "init: ключ не тот: $out"
expect_code 1 identity init | contains "уже существует" || fail "повторное создание не отклонено"
identity verify | contains '"status": "ok"' || fail "verify после создания"
pass "идентичность $AURORA_ID создана владельцем; повторное создание отклонено"

# --- 6. Без личности ядро не запускается; начальный профиль создаёт владелец, один раз ---
core_refuses 78 "aurora personality init"
[ "$(sql "SELECT count(*) FROM personality.events")" = "0" ] || fail "ядро создало личность"
[ "$(sql "SELECT count(*) FROM system.instances")" = "0" ] || fail "экземпляр без личности"
out=$(personality init --reason "первый запуск")
[ "$(json_field profile_version "$out")" = "1" ] || fail "personality init: $out"
expect_code 1 personality init | contains "уже создана" || fail "повторное создание личности не отклонено"
personality verify | contains '"status": "ok"' || fail "personality verify после создания"
# Выбор владельца (PERSONALITY_V1.md §3.1): спокойная эмоциональность, дружба.
out=$(personality show)
echo "$out" | tr -d ' \n' | contains '"key":"emotional-expressiveness","kind":"trait","name":"[^"]*","stability":"[a-z]*","strength":25' \
  || fail "в профиле нет выбора владельца: $out"
echo "$out" | contains '"basis": "friend"' || fail "в профиле нет основы отношений: $out"
pass "без личности ядро не запускается (код 78); начальный профиль создан владельцем, повтор отклонён"

# --- 7. Ядро проверяет идентичность и личность, регистрирует экземпляр как представителя идентичности ---
start_core
wait_running 1
FIRST_ID=$(sql "SELECT id FROM system.instances")
[ "$(sql "SELECT aurora_id FROM system.instances")" = "$AURORA_ID" ] || fail "экземпляр не связан с идентичностью"
docker logs "$CORE" 2>&1 | contains "личность проверена" || fail "ядро не проверило личность"
docker logs "$CORE" 2>&1 | contains "память проверена" || fail "ядро не проверило память"
pass "ядро проверило личность и память, зарегистрировало экземпляр $FIRST_ID идентичности $AURORA_ID"

# --- 7a. Память: запись владельцем, поиск, противоречие, стирание содержания (MEMORY_V1.md §10) ---
memory verify | contains '"events": 0' || fail "память до первой записи не пуста"
cat > "$WORK/jazz.json" <<'JSON'
{"kind":"fact","summary":"Владелец любит джаз","subject":"owner","attribute":"favorite-music","value":"джаз","basis":"confirmed"}
JSON
cat > "$WORK/rock.json" <<'JSON'
{"kind":"fact","summary":"Владелец любит рок","subject":"owner","attribute":"favorite-music","value":"рок","basis":"reported"}
JSON
cat > "$WORK/private.json" <<'JSON'
{"kind":"episode","summary":"Владелец рассказал о семейном празднике","basis":"confirmed","sensitivity":"personal","occurred_at":"2026-12-01"}
JSON
out=$(memory remember - --reason "владелец рассказал" < "$WORK/jazz.json")
JAZZ=$(json_field id "$out")
[ "$(json_field seq "$out")" = "1" ] && [ -n "$JAZZ" ] || fail "memory remember: $out"
expect_code 1 memory remember - < "$WORK/jazz.json" | contains "уже есть среди действующих" || fail "дубликат не отклонён"
out=$(memory remember - < "$WORK/rock.json")
echo "$out" | contains '"property": "owner.favorite-music"' || fail "противоречие не названо при записи: $out"
memory conflicts | contains '"count": 1' || fail "противоречие не видно в conflicts"
out=$(memory recall "джаз")
echo "$out" | contains '"count": 1' && echo "$out" | contains "$JAZZ" || fail "поиск не нашёл воспоминание: $out"
out=$(memory remember - < "$WORK/private.json")
PRIVATE=$(json_field id "$out")
expect_code 2 memory erase "$PRIVATE" | contains "основание" || fail "стирание без основания не отклонено"
out=$(memory erase "$PRIVATE" --reason "владелец попросил забыть")
echo "$out" | contains '"backups"' || fail "в отчёте о стирании нет сведений о копиях: $out"
memory recall "праздник" --all | contains '"count": 0' || fail "стёртое содержание находится поиском"
[ "$(sql "SELECT count(*) FROM memory.records WHERE record_id = '$PRIVATE' AND summary IS NULL AND status = 'erased'")" = "1" ] \
  || fail "содержание не стёрто в таблице"
out=$(memory verify)
[ "$(json_field events "$out")" = "4" ] || fail "memory verify: $out"
MEMORY_EVENTS=4
pass "память: запись, отказ от дубликата, противоречие названо, поиск; стирание владельцем с отчётом; история из $MEMORY_EVENTS событий верна"

# --- 7b. Знания и опыт: сущности, утверждения, связь, противоречие, опыт (KNOWLEDGE_V1.md §11) ---
knowledge verify | contains '"events": 0' || fail "знания до первой записи не пусты"
cat > "$WORK/rust.json" <<'JSON'
{"kind":"tool","name":"rust","title":"Rust","description":"Язык программирования","domain":"programming","basis":"confirmed"}
JSON
cat > "$WORK/mozilla.json" <<'JSON'
{"kind":"organization","name":"mozilla","title":"Mozilla","domain":"programming","basis":"confirmed"}
JSON
cat > "$WORK/released.json" <<'JSON'
{"subject":"rust","predicate":"released-in","value":"2015","basis":"confirmed"}
JSON
cat > "$WORK/released-late.json" <<'JSON'
{"subject":"rust","predicate":"released-in","value":"2020","basis":"hypothesis"}
JSON
cat > "$WORK/build-experience.json" <<'JSON'
{"situation":"Сборка образа","action":"docker build","outcome":"failure","lesson":"проверять конфигурацию","applies_to":["build"],"basis":"reported"}
JSON
out=$(knowledge entity add - --reason "владелец рассказал" < "$WORK/rust.json")
RUST=$(json_field id "$out")
[ -n "$RUST" ] || fail "knowledge entity add: $out"
knowledge entity add - < "$WORK/mozilla.json" >/dev/null
expect_code 1 knowledge entity add - < "$WORK/rust.json" | contains "с таким именем уже есть" \
  || fail "повтор имени сущности не отклонён"
out=$(knowledge claim add - < "$WORK/released.json")
CLAIM=$(json_field id "$out")
[ -n "$CLAIM" ] || fail "knowledge claim add: $out"
knowledge claim add - < "$WORK/released-late.json" >/dev/null
knowledge conflicts | contains '"count": 1' || fail "противоречие не видно в conflicts"
knowledge relate rust mozilla produces --reason "создала Mozilla" | contains '"id"' || fail "knowledge relate"
out=$(experience add - < "$WORK/build-experience.json")
[ -n "$(json_field id "$out")" ] || fail "experience add: $out"
knowledge entity search "программирования" | contains '"count": 1' || fail "поиск сущностей"
knowledge claim search "2015" | contains '"count": 1' || fail "поиск утверждений"
experience search "сборка" | contains '"count": 1' || fail "поиск опыта"
knowledge entity erase "$RUST" --reason "владелец попросил" | contains '"erased"' \
  || fail "в отчёте о стирании сущности нет сведений"
out=$(knowledge verify)
KNOWLEDGE_EVENTS=$(json_field events "$out")
[ "$KNOWLEDGE_EVENTS" = "7" ] || fail "knowledge verify: $out"
pass "знания: сущности, утверждение, связь, противоречие, опыт; стирание владельцем с отчётом; история из $KNOWLEDGE_EVENTS событий верна"

# --- 8. Копия создаётся и проверяется восстановлением в отдельный экземпляр ---
COPY_A=$(backup create 2>/dev/null | tail -1)
line=$(backup list | grep "$COPY_A")
echo "$line" | contains '"verification":"verified"' || fail "копия $COPY_A не проверена: $line"
echo "$line" | contains "\"aurora_id\":\"$AURORA_ID\"" || fail "в каталоге нет идентичности копии: $line"
echo "$line" | contains '"profile_version":1' || fail "в каталоге нет личности копии: $line"
echo "$line" | contains "\"memory_events\":$MEMORY_EVENTS" || fail "в каталоге нет памяти копии: $line"
echo "$line" | contains "\"knowledge_events\":$KNOWLEDGE_EVENTS" || fail "в каталоге нет знаний копии: $line"
pass "копия $COPY_A создана и проверена, идентичность, личность и память отмечены в каталоге"

# --- 9. Штатная остановка отмечает экземпляр ---
stop_core
[ "$(sql "SELECT status FROM system.instances WHERE id = '$FIRST_ID'")" = "stopped" ] || fail "экземпляр не отмечен остановленным"
pass "штатная остановка ядра — код 0, экземпляр отмечен stopped"

# --- 10. Потеря данных; восстановление при работающем ядре запрещено ---
sql "DELETE FROM system.instances" >/dev/null
start_core
wait_running 1
out=$(backup_refused restore "$COPY_A")
echo "$out" | contains "ядро подключено" || fail "ожидался отказ из-за подключённого ядра: $out"
stop_core
pass "восстановление при подключённом ядре отклонено"

# --- 11. Восстановление владельцем: данные возвращены, прежняя база сохранена ---
out=$(backup restore "$COPY_A")
PREVIOUS=$(echo "$out" | tail -1 | sed -n 's/.*"previous_kept_as":"\([a-z0-9_]*\)".*/\1/p')
[ -n "$PREVIOUS" ] || fail "нет имени сохранённой базы: $out"
[ "$(sql "SELECT id || ':' || status FROM system.instances")" = "$FIRST_ID:running" ] \
  || fail "восстановленные данные не совпадают с копией: $(sql 'SELECT id, status FROM system.instances')"
[ "$(sql "SELECT count(*) FROM system.instances" "$PREVIOUS")" = "1" ] || fail "прежняя база не сохранена"
pass "база восстановлена из $COPY_A, прежняя сохранена как $PREVIOUS"

# --- 12. Ядро работает на восстановленной базе с той же идентичностью ---
start_core
wait_running 2
stop_core
[ "$(sql "SELECT count(DISTINCT aurora_id) || ':' || min(aurora_id::text) FROM system.instances")" = "1:$AURORA_ID" ] \
  || fail "после восстановления идентичность изменилась"
pass "ядро запускается на восстановленной базе; идентичность прежняя"

# --- 13. Изменение личности владельцем; подмена её истории обнаруживается; восстановление возвращает профиль ---
cat > "$WORK/change.json" <<'JSON'
{"type":"element.added","element":{"kind":"interest","key":"astronomy","name":"Астрономия","description":"","level":40,"status":"active"}}
JSON
out=$(personality change - --reason "владелец рассказал о звёздах" < "$WORK/change.json")
[ "$(json_field profile_version "$out")" = "2" ] || fail "personality change: $out"
expect_code 2 personality change - < "$WORK/change.json" | contains "основание" || fail "изменение без основания не отклонено"
out=$(personality history)
echo "$out" | contains '"initiator": "owner-console"' || fail "в истории нет инициатора: $out"
echo "$out" | contains "владелец рассказал о звёздах" || fail "в истории нет основания: $out"
# В восстановленной копии экземпляр $FIRST_ID отмечен работающим (копия сделана при работающем ядре).
start_core
wait_running 2
docker logs "$CORE" 2>&1 | contains '"profile_version":2' || fail "ядро не загрузило профиль версии 2"
stop_core
# Подмена силы черты администратором базы.
sql "UPDATE personality.events SET payload = convert_to(replace(convert_from(payload, 'UTF8'), '\"strength\":25', '\"strength\":90'), 'UTF8') WHERE seq = 1" >/dev/null
core_refuses 70 "нарушена целостность личности"
expect_code 1 personality verify | contains "нарушена целостность личности" || fail "personality verify не обнаружил подмену"
backup_refused create >/dev/null
backup list | grep '"verification":"failed' | contains "личность в копии не прошла проверку" \
  || fail "копия базы с подменённой личностью не отмечена ненадёжной"
backup restore "$COPY_A" >/dev/null
out=$(personality verify)
echo "$out" | contains '"status": "ok"' || fail "после восстановления личность не цела: $out"
[ "$(json_field profile_version "$out")" = "1" ] || fail "личность не вернулась к версии копии: $out"
pass "владелец изменил личность (версия 2); подмена её истории — ядро не запускается (код 70), копия ненадёжна; восстановление вернуло профиль версии 1"

# --- 13a. Подмена содержания памяти обнаруживается; восстановление возвращает память копии ---
memory remember - --reason "после копии" < "$WORK/private.json" >/dev/null
[ "$(json_field events "$(memory verify)")" = "$((MEMORY_EVENTS + 1))" ] || fail "запись после копии не добавила событие"
sql "UPDATE memory.records SET value = 'попса', summary = 'Владелец любит попсу' WHERE record_id = '$JAZZ'" >/dev/null
core_refuses 70 "память не подтверждена"
expect_code 1 memory verify | contains "нарушена целостность памяти" || fail "memory verify не обнаружил подмену"
backup_refused create >/dev/null
backup list | grep '"verification":"failed' | contains "память в копии не прошла проверку" \
  || fail "копия базы с подменённой памятью не отмечена ненадёжной"
backup restore "$COPY_A" >/dev/null
out=$(memory verify)
[ "$(json_field events "$out")" = "$MEMORY_EVENTS" ] || fail "память не вернулась к состоянию копии: $out"
memory recall "джаз" | contains "$JAZZ" || fail "после восстановления воспоминание не находится"
start_core
wait_running 2
stop_core
pass "подмена содержания памяти — ядро не запускается (код 70), копия ненадёжна; восстановление вернуло память копии ($MEMORY_EVENTS событий)"

# --- 13b. Подмена знания обнаруживается; восстановление возвращает знания копии ---
cat > "$WORK/written-in.json" <<'JSON'
{"subject":"mozilla","predicate":"written-in","value":"JavaScript","basis":"reported"}
JSON
knowledge claim add - < "$WORK/written-in.json" >/dev/null
[ "$(json_field events "$(knowledge verify)")" = "$((KNOWLEDGE_EVENTS + 1))" ] \
  || fail "утверждение после копии не добавило событие"
sql "UPDATE knowledge.claims SET value = 'Java' WHERE claim_id = '$CLAIM'" >/dev/null
core_refuses 70 "знания не подтверждены"
expect_code 1 knowledge verify | contains "нарушена целостность знаний" || fail "knowledge verify не обнаружил подмену"
backup_refused create >/dev/null
backup list | grep '"verification":"failed' | contains "знания в копии не прошли проверку" \
  || fail "копия базы с подменёнными знаниями не отмечена ненадёжной"
backup restore "$COPY_A" >/dev/null
out=$(knowledge verify)
[ "$(json_field events "$out")" = "$KNOWLEDGE_EVENTS" ] || fail "знания не вернулись к состоянию копии: $out"
knowledge claim search "2015" | contains "$CLAIM" || fail "после восстановления утверждение не находится"
start_core
wait_running 2
stop_core
pass "подмена знания — ядро не запускается (код 70), копия ненадёжна; восстановление вернуло знания копии ($KNOWLEDGE_EVENTS событий)"

# --- 14. Подмена истории идентичности обнаруживается; копия подменённой базы ненадёжна; восстановление исправляет ---
sql "UPDATE identity.events SET payload = convert_to(replace(convert_from(payload, 'UTF8'), 'Аврора', 'Другая'), 'UTF8')" >/dev/null
core_refuses 70 "нарушена целостность идентичности"
expect_code 1 identity verify | contains "нарушена целостность" || fail "verify не обнаружил подмену"
backup_refused create >/dev/null
backup list | grep '"verification":"failed' | contains "идентичность в копии не прошла проверку" \
  || fail "копия подменённой базы не отмечена ненадёжной"
backup restore "$COPY_A" >/dev/null
identity verify | contains '"status": "ok"' || fail "после восстановления идентичность не цела"
pass "подмена истории: ядро не запускается (код 70), копия ненадёжна; восстановление из $COPY_A вернуло целую историю"

# --- 15. Чужая идентичность: восстановление поверх неё отклоняется; без идентичности — разрешено ---
WIPE="TRUNCATE conversation.notifications, conversation.messages, conversation.conversations, intelligence.attempts, intelligence.requests, system.instances, knowledge.experiences, knowledge.relations, knowledge.claims, knowledge.entities, knowledge.events, knowledge.head, memory.links, memory.records, memory.events, memory.head, personality.events, personality.head, identity.events, identity.aurora"
sql "$WIPE" >/dev/null
KEY=other_key identity keygen /keys/other_key >/dev/null
OTHER_ID=$(json_field aurora_id "$(KEY=other_key identity init)")
[ -n "$OTHER_ID" ] && [ "$OTHER_ID" != "$AURORA_ID" ] || fail "вторая идентичность не создана"
backup_refused restore "$COPY_A" | contains "другой идентичности" || fail "восстановление чужой идентичности не отклонено"
[ "$(sql "SELECT aurora_id FROM identity.aurora")" = "$OTHER_ID" ] || fail "отклонённое восстановление изменило базу"
sql "$WIPE" >/dev/null
backup restore "$COPY_A" >/dev/null
[ "$(sql "SELECT aurora_id FROM identity.aurora")" = "$AURORA_ID" ] || fail "идентичность не восстановлена"
start_core
wait_running 2
stop_core
pass "копия идентичности $AURORA_ID не восстанавливается поверх $OTHER_ID; после потери данных — восстанавливается"

# --- 16. Смена ключа: Aurora ID прежний, старый ключ больше не принимается, личность остаётся верной ---
identity keygen /keys/identity_key_2 >/dev/null
out=$(identity rotate-key /keys/identity_key_2 --reason "плановая смена")
[ "$(json_field aurora_id "$out")" = "$AURORA_ID" ] || fail "смена ключа изменила aurora_id: $out"
[ "$(json_field key_version "$out")" = "2" ] || fail "версия ключа: $out"
core_refuses 70 "прежний ключ версии 1"
KEY=identity_key_2 start_core
wait_running 2
stop_core
KEY=identity_key_2 identity verify | contains '"status": "ok"' || fail "verify с новым ключом"
# История личности, подписанная прежним ключом, остаётся верной; новые изменения подписываются новым ключом,
# прежний ключ их подписать не может.
KEY=identity_key_2 personality verify | contains '"status": "ok"' || fail "personality verify с новым ключом"
expect_code 1 personality change - --reason "старым ключом" < "$WORK/change.json" | contains "версии 1" \
  || fail "прежний ключ подписал изменение личности"
out=$(KEY=identity_key_2 personality change - --reason "новым ключом" < "$WORK/change.json")
[ "$(json_field profile_version "$out")" = "2" ] || fail "изменение новым ключом: $out"
KEY=identity_key_2 personality history --limit 1 | contains '"key_version": 2' || fail "событие не подписано ключом версии 2"
# То же для памяти.
KEY=identity_key_2 memory verify | contains '"status": "ok"' || fail "memory verify с новым ключом"
expect_code 1 memory remember - --reason "старым ключом" < "$WORK/private.json" | contains "версии 1" \
  || fail "прежний ключ подписал запись памяти"
KEY=identity_key_2 memory remember - --reason "новым ключом" < "$WORK/private.json" >/dev/null
KEY=identity_key_2 memory history --limit 1 | contains '"key_version": 2' || fail "событие памяти не подписано ключом версии 2"
KEY=identity_key_2 memory verify | contains '"status": "ok"' || fail "memory verify после записи новым ключом"
pass "ключ сменён (версия 2), прежний ключ отклоняется; истории личности и памяти верны, новые события подписаны новым ключом"

# --- 17. Испорченная копия обнаруживается и не используется ---
COPY_B=$(backup create 2>/dev/null | tail -1)
docker run --rm -v "$VOLUME:/var/lib/aurora-backup" --entrypoint sh "$BACKUP_IMAGE" \
  -c "printf 'x' >> /var/lib/aurora-backup/copies/$COPY_B.dump"
backup_refused verify "$COPY_B" >/dev/null
backup list | grep "$COPY_B" | contains '"verification":"failed' || fail "испорченная копия не отмечена"
backup_refused restore "$COPY_B" >/dev/null
out=$(backup_refused check)
echo "$out" | contains "$COPY_B" || fail "проверка целостности не назвала испорченную копию: $out"
pass "испорченная копия $COPY_B отмечена ненадёжной, восстановление из неё отклонено"

# --- 18. Плановое резервирование и штатная остановка процесса ---
docker run -d --name "$SERVE" --network "$NET" -v "$VOLUME:/var/lib/aurora-backup" \
  -e AURORA_DB_HOST="$PG" -e AURORA_DB_NAME="$DB" -e AURORA_BACKUP_DB_PASSWORD="$BACKUP_PW" \
  -e AURORA_BACKUP_INTERVAL_SECS=3600 "$BACKUP_IMAGE" >/dev/null
for _ in $(seq 1 120); do
  docker logs "$SERVE" 2>&1 | contains "плановая копия создана и проверена" && break
  sleep 0.5
done
docker logs "$SERVE" 2>&1 | contains "плановая копия создана и проверена" || {
  docker logs "$SERVE" 2>&1 | tail -20 >&2
  fail "плановая копия не создана"
}
docker stop -t 20 "$SERVE" >/dev/null
[ "$(docker inspect -f '{{.State.ExitCode}}' "$SERVE")" -eq 0 ] || fail "процесс резервирования не остановился штатно"
backup list | grep '"kind":"scheduled"' | contains '"verification":"verified"' || fail "плановой проверенной копии нет"
pass "плановая копия создана и проверена; остановка процесса — код 0"

# --- 19. Миграция непустой базы: сначала проверенная копия; схема новее программы — отказ ---
# Номер применённой миграции подменяется: база непустая, встроенная миграция 1 «не применена», а в базе
# есть неизвестная программе миграция. Ожидается: копия pre-migration создана и проверена, затем отказ.
# Успешная миграция непустой базы проверяется тестами storage/tests/identity.rs (схема 1 → 2 с данными) и
# storage/tests/personality.rs (2 → 3 с идентичностью).
INSTANCES=$(sql "SELECT count(*) FROM system.instances")
sql "UPDATE _sqlx_migrations SET version = 999999 WHERE version = 1" >/dev/null
set +e
out=$(backup migrate 2>&1)
code=$?
set -e
[ "$code" -ne 0 ] || fail "миграция схемы новее программы должна быть отклонена: $out"
backup list | grep '"kind":"pre-migration"' | contains '"verification":"verified"' \
  || fail "перед миграцией не создана проверенная копия: $out"
[ "$(sql "SELECT count(*) FROM system.instances")" = "$INSTANCES" ] || fail "неудачная миграция изменила данные"
pass "перед миграцией создана и проверена копия; миграция схемы новее программы отклонена (код $code), данные не изменены"

# --- 20. Цепочка каталога цела ---
docker run --rm -v "$VOLUME:/b:ro" --entrypoint /usr/local/bin/aurora-guardian "$CORE_IMAGE" \
  verify-audit /b/catalog.jsonl >/dev/null || fail "цепочка каталога нарушена"
pass "цепочка каталога копий цела"

echo "Все проверки пройдены."
