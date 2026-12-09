#!/usr/bin/env bash
# Сквозная проверка хранилища и резервирования в контейнерах (docs/08-infrastructure/STORAGE_V1.md §11).
#
# Использование: scripts/storage-e2e.sh <образ ядра> <образ резервирования>
# Требования: Docker. Создаёт и удаляет сеть, контейнеры и том.
#
# Пароли в этой проверке передаются переменными окружения (секрет может быть задан и так);
# в рабочем развёртывании — файлами (<ИМЯ>_FILE), см. deployment/README.md.
set -euo pipefail

CORE_IMAGE=${1:?укажите образ ядра}
BACKUP_IMAGE=${2:?укажите образ резервирования}
NET=aurora-storage-e2e
PG=aurora-storage-e2e-pg
CORE=aurora-storage-e2e-core
SERVE=aurora-storage-e2e-serve
VOLUME=aurora-storage-e2e-backups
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
  docker volume rm "$VOLUME" >/dev/null 2>&1 || true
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
# Ожидаемый отказ: код 1.
backup_refused() {
  set +e
  out=$(backup "$@" 2>&1)
  code=$?
  set -e
  [ "$code" -eq 1 ] || fail "aurora-backup $*: ожидался код 1, получен $code: $out"
  echo "$out"
}
sql() { docker exec "$PG" psql -X -q -U "$ADMIN_USER" -d "${2:-$DB}" -tAc "$1"; }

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

start_core() {
  docker rm -f "$CORE" >/dev/null 2>&1 || true
  docker run -d --name "$CORE" --network "$NET" --user 10001 \
    --entrypoint /usr/local/bin/aurora \
    -e AURORA_ENV=test -e AURORA_CONFIG_DIR=/cfg -e AURORA_NODE=storage-e2e \
    -e AURORA_DB_PASSWORD="$APP_PW" \
    -v "$(host_path "$WORK"):/cfg:ro" \
    "$CORE_IMAGE" >/dev/null
}
stop_core() {
  docker stop -t 20 "$CORE" >/dev/null
  code=$(docker inspect -f '{{.State.ExitCode}}' "$CORE")
  [ "$code" -eq 0 ] || fail "ядро завершилось с кодом $code"
}
# Ждёт, пока в system.instances не станет $1 записей в состоянии running.
wait_running() {
  for _ in $(seq 1 60); do
    [ "$(sql "SELECT count(*) FROM system.instances WHERE status = 'running'" 2>/dev/null || echo -1)" = "$1" ] && return 0
    sleep 0.5
  done
  fail "ожидалось $1 работающих экземпляров, есть: $(sql 'SELECT status FROM system.instances' | tr '\n' ' ')"
}

# --- Подготовка: сеть, сервер базы ---
docker network create "$NET" >/dev/null
docker volume create "$VOLUME" >/dev/null
docker run -d --name "$PG" --network "$NET" \
  -e POSTGRES_USER="$ADMIN_USER" -e POSTGRES_PASSWORD="$ADMIN_PW" -e POSTGRES_DB="$DB" \
  postgres:18-alpine >/dev/null
for _ in $(seq 1 60); do
  docker exec "$PG" pg_isready -h 127.0.0.1 -U "$ADMIN_USER" -d "$DB" >/dev/null 2>&1 && break
  sleep 0.5
done
docker exec "$PG" pg_isready -h 127.0.0.1 -U "$ADMIN_USER" -d "$DB" >/dev/null || fail "сервер базы не запустился"

# --- 1. Ядро не запускается на неподготовленной базе (код 78) ---
start_core
docker wait "$CORE" >/dev/null
code=$(docker inspect -f '{{.State.ExitCode}}' "$CORE")
# Роль aurora_app ещё не существует или схема не создана: ошибка прав (70) или схемы (78) — ядро не работает.
[ "$code" -ne 0 ] || fail "ядро запустилось на неподготовленной базе"
pass "ядро не работает с неподготовленной базой (код $code)"

# --- 2. Миграции владельцем: пустая база — без копии; повтор — ничего не делает ---
out=$(backup migrate)
echo "$out" | grep -q '"applied":\[1\]' || fail "первая миграция: $out"
out=$(backup migrate)
echo "$out" | grep -q '"applied":\[\]' || fail "повторная миграция: $out"
backup provision-roles
pass "миграции применены владельцем, роли получили пароли"

# --- 3. Ядро сохраняет данные ---
start_core
wait_running 1
FIRST_ID=$(sql "SELECT id FROM system.instances")
pass "ядро зарегистрировало экземпляр $FIRST_ID"

# --- 4. Копия создаётся и проверяется восстановлением в отдельный экземпляр ---
COPY_A=$(backup create 2>/dev/null | tail -1)
backup list | grep "$COPY_A" | grep -q '"verification":"verified"' || fail "копия $COPY_A не проверена"
pass "копия $COPY_A создана и проверена"

# --- 5. Штатная остановка отмечает экземпляр ---
stop_core
[ "$(sql "SELECT status FROM system.instances WHERE id = '$FIRST_ID'")" = "stopped" ] || fail "экземпляр не отмечен остановленным"
pass "штатная остановка ядра — код 0, экземпляр отмечен stopped"

# --- 6. Потеря данных; восстановление при работающем ядре запрещено ---
sql "DELETE FROM system.instances" >/dev/null
start_core
wait_running 1
out=$(backup_refused restore "$COPY_A")
echo "$out" | grep -q "ядро подключено" || fail "ожидался отказ из-за подключённого ядра: $out"
stop_core
pass "восстановление при подключённом ядре отклонено"

# --- 7. Восстановление владельцем: данные возвращены, прежняя база сохранена ---
out=$(backup restore "$COPY_A")
PREVIOUS=$(echo "$out" | tail -1 | sed -n 's/.*"previous_kept_as":"\([a-z0-9_]*\)".*/\1/p')
[ -n "$PREVIOUS" ] || fail "нет имени сохранённой базы: $out"
[ "$(sql "SELECT id || ':' || status FROM system.instances")" = "$FIRST_ID:running" ] \
  || fail "восстановленные данные не совпадают с копией: $(sql 'SELECT id, status FROM system.instances')"
[ "$(sql "SELECT count(*) FROM system.instances" "$PREVIOUS")" = "1" ] || fail "прежняя база не сохранена"
pass "база восстановлена из $COPY_A, прежняя сохранена как $PREVIOUS"

# --- 8. Ядро работает на восстановленной базе ---
start_core
wait_running 2
stop_core
pass "ядро запускается и пишет в восстановленную базу"

# --- 9. Испорченная копия обнаруживается и не используется ---
COPY_B=$(backup create 2>/dev/null | tail -1)
docker run --rm -v "$VOLUME:/var/lib/aurora-backup" --entrypoint sh "$BACKUP_IMAGE" \
  -c "printf 'x' >> /var/lib/aurora-backup/copies/$COPY_B.dump"
backup_refused verify "$COPY_B" >/dev/null
backup list | grep "$COPY_B" | grep -q '"verification":"failed' || fail "испорченная копия не отмечена"
backup_refused restore "$COPY_B" >/dev/null
out=$(backup_refused check)
echo "$out" | grep -q "$COPY_B" || fail "проверка целостности не назвала испорченную копию: $out"
pass "испорченная копия $COPY_B отмечена ненадёжной, восстановление из неё отклонено"

# --- 10. Плановое резервирование и штатная остановка процесса ---
docker run -d --name "$SERVE" --network "$NET" -v "$VOLUME:/var/lib/aurora-backup" \
  -e AURORA_DB_HOST="$PG" -e AURORA_DB_NAME="$DB" -e AURORA_BACKUP_DB_PASSWORD="$BACKUP_PW" \
  -e AURORA_BACKUP_INTERVAL_SECS=3600 "$BACKUP_IMAGE" >/dev/null
for _ in $(seq 1 120); do
  docker logs "$SERVE" 2>&1 | grep -q "плановая копия создана и проверена" && break
  sleep 0.5
done
docker logs "$SERVE" 2>&1 | grep -q "плановая копия создана и проверена" || {
  docker logs "$SERVE" 2>&1 | tail -20 >&2
  fail "плановая копия не создана"
}
docker stop -t 20 "$SERVE" >/dev/null
[ "$(docker inspect -f '{{.State.ExitCode}}' "$SERVE")" -eq 0 ] || fail "процесс резервирования не остановился штатно"
backup list | grep '"kind":"scheduled"' | grep -q '"verification":"verified"' || fail "плановой проверенной копии нет"
pass "плановая копия создана и проверена; остановка процесса — код 0"

# --- 11. Миграция непустой базы: сначала проверенная копия; схема новее программы — отказ ---
# Номер применённой миграции подменяется: база непустая, встроенная миграция 1 «не применена», а в базе
# есть неизвестная программе миграция. Ожидается: копия pre-migration создана и проверена, затем отказ.
sql "UPDATE _sqlx_migrations SET version = 999999 WHERE version = 1" >/dev/null
set +e
out=$(backup migrate 2>&1)
code=$?
set -e
[ "$code" -ne 0 ] || fail "миграция схемы новее программы должна быть отклонена: $out"
backup list | grep '"kind":"pre-migration"' | grep -q '"verification":"verified"' \
  || fail "перед миграцией не создана проверенная копия: $out"
[ "$(sql "SELECT count(*) FROM system.instances")" = "2" ] || fail "неудачная миграция изменила данные"
pass "перед миграцией создана и проверена копия; миграция схемы новее программы отклонена (код $code), данные не изменены"

# --- 12. Цепочка каталога цела ---
docker run --rm -v "$VOLUME:/b:ro" --entrypoint /usr/local/bin/aurora-guardian "$CORE_IMAGE" \
  verify-audit /b/catalog.jsonl >/dev/null || fail "цепочка каталога нарушена"
pass "цепочка каталога копий цела"

echo "Все проверки пройдены."
