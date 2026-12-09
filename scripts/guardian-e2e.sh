#!/usr/bin/env bash
# Сквозная проверка аварийной остановки в контейнере (EMERGENCY_STOP_PROTOCOL.md §3, §13).
#
# Использование: scripts/guardian-e2e.sh <образ> <путь к aurora-admin>
# Требования: Docker, свободный порт 127.0.0.1:17070. Создаёт и удаляет контейнер и том.
set -euo pipefail
# Поиск в выводе команды: вход читается целиком. `cmd | grep -q` при pipefail ненадёжен — grep выходит на первом
# совпадении, команда получает SIGPIPE, и конвейер считается неуспешным, хотя строка найдена.
contains() { local text; text=$(cat); grep -q -- "$1" <<<"$text"; }

IMAGE=${1:?укажите образ}
ADMIN=${2:?укажите путь к aurora-admin}
NAME=aurora-guardian-e2e
VOLUME=aurora-guardian-e2e-state
PORT=17070
CORE_PORT=17071
NODE=aurora-e2e
WORK=$(mktemp -d)
# Git Bash на Windows: пути внутри контейнера не преобразовывать, путь к файлу хоста — в формате Windows.
export MSYS_NO_PATHCONV=1
host_path() { if command -v cygpath >/dev/null 2>&1; then cygpath -m "$1"; else echo "$1"; fi; }

cleanup() {
  docker rm -f "$NAME" >/dev/null 2>&1 || true
  docker volume rm "$VOLUME" >/dev/null 2>&1 || true
  rm -rf "$WORK"
}
trap cleanup EXIT
cleanup_on_start() { docker rm -f "$NAME" >/dev/null 2>&1 || true; docker volume rm "$VOLUME" >/dev/null 2>&1 || true; }
cleanup_on_start

fail() { echo "ПРОВАЛ: $*" >&2; docker logs "$NAME" 2>&1 | tail -40 >&2 || true; exit 1; }
pass() { echo "ok: $*"; }

core() { "$ADMIN" core "$@" --key "$(host_path "$WORK/owner.key")" --node "$NODE" --address "127.0.0.1:$CORE_PORT"; }
admin() { "$ADMIN" guardian "$@" --key "$(host_path "$WORK/owner.key")" --node "$NODE" --address "127.0.0.1:$PORT"; }

# Процессы пользователя aurora (uid 10001) внутри контейнера, кроме завершившихся.
aurora_procs() {
  docker exec "$NAME" sh -c 'n=0; for f in /proc/[0-9]*/status; do
    grep -qE "^Uid:[[:space:]]+10001" "$f" 2>/dev/null && ! grep -qE "^State:[[:space:]]+Z" "$f" && n=$((n+1)); done; echo $n'
}

wait_status() {
  for _ in $(seq 1 50); do
    if out=$(admin status 2>/dev/null); then echo "$out"; return 0; fi
    sleep 0.2
  done
  return 1
}

# --- Подготовка ключа и конфигурации ---
"$ADMIN" keygen --id e2e-owner --out "$(host_path "$WORK/owner.key")" > "$WORK/keygen.txt"
PUBLIC=$(grep '^public_key' "$WORK/keygen.txt")
cat > "$WORK/guardian.toml" <<TOML
node = "$NODE"
listen = "0.0.0.0:7070"
state_dir = "/var/lib/aurora-guardian"
grace_period_secs = 5
audit_socket = "/run/aurora-guardian/audit.sock"

[aurora]
program = "/usr/local/bin/aurora"
env = { AURORA_ENV = "test", AURORA_CONFIG_DIR = "/etc/aurora/configs" }
uid = 10001
gid = 10001

[[owner_keys]]
id = "e2e-owner"
$PUBLIC
TOML
chmod 644 "$WORK/guardian.toml"

run_container() {
  docker run -d --name "$NAME" \
    --cap-drop ALL --cap-add KILL --cap-add SETUID --cap-add SETGID \
    --security-opt no-new-privileges:true \
    -p "127.0.0.1:$PORT:7070" \
    -p "127.0.0.1:$CORE_PORT:7071" \
    -v "$(host_path "$WORK/guardian.toml"):/etc/aurora-guardian/guardian.toml:ro" \
    -v "$VOLUME:/var/lib/aurora-guardian" \
    "$IMAGE" >/dev/null
}

# --- 1. Без конфигурации guardian не запускается (код 78) ---
set +e
docker run --rm "$IMAGE" >/dev/null 2>&1
code=$?
set -e
[ "$code" -eq 78 ] || fail "без конфигурации ожидался код 78, получен $code"
pass "без конфигурации guardian отказывается запускаться (78)"

# --- 2. Запуск: guardian запускает aurora под uid 10001 ---
run_container
status=$(wait_status) || fail "guardian не отвечает"
echo "$status" | contains '"state": "running"' || fail "ожидалось running: $status"
sleep 1
[ "$(aurora_procs)" -ge 1 ] || fail "aurora не запущена под uid 10001"
pass "aurora работает под uid 10001, состояние running"

# --- 2a. Административный канал ядра: авторизация и аудит у guardian ---
for _ in $(seq 1 50); do core status >/dev/null 2>&1 && break; sleep 0.2; done
reply=$(core status) || fail "ядро не выполнило status: $reply"
echo "$reply" | contains '"system": "Running"' || fail "ожидалось Running: $reply"
if reply=$(core restart ghost); then fail "команда для несуществующего компонента выполнена: $reply"; fi
echo "$reply" | contains 'resource.unknown' || fail "ожидался отказ resource.unknown: $reply"
records=$(docker exec "$NAME" sh -c 'wc -l < /var/lib/aurora-guardian/core-audit.jsonl')
[ "$records" -ge 3 ] || fail "в журнале аудита ядра $records записей, ожидалось не меньше 3"
docker exec "$NAME" aurora-guardian verify-audit /var/lib/aurora-guardian/core-audit.jsonl \
  | contains "цепочка цела" || fail "журнал аудита ядра нарушен"
pass "канал ядра: status выполнен, несуществующий компонент запрещён, решения записаны у guardian ($records)"

# --- 3. Разделение привилегий: aurora не может воздействовать на guardian ---
GUARDIAN_PID=$(docker exec "$NAME" cat /proc/1/task/1/children | awk '{print $1}')
[ -n "$GUARDIAN_PID" ] || fail "не найден pid guardian"
if docker exec -u 10001 "$NAME" sh -c "kill -9 $GUARDIAN_PID" 2>/dev/null; then fail "uid 10001 смог послать сигнал guardian"; fi
if docker exec -u 10001 "$NAME" sh -c "kill -9 1" 2>/dev/null; then fail "uid 10001 смог послать сигнал init"; fi
if docker exec -u 10001 "$NAME" ls /var/lib/aurora-guardian >/dev/null 2>&1; then fail "uid 10001 читает каталог guardian"; fi
if docker exec -u 10001 "$NAME" sh -c 'echo x >> /etc/aurora-guardian/guardian.toml' 2>/dev/null; then fail "uid 10001 изменил конфигурацию guardian"; fi
if docker exec -u 10001 "$NAME" sh -c 'echo x > /var/lib/aurora-guardian/state.json' 2>/dev/null; then fail "uid 10001 изменил состояние guardian"; fi
if docker exec -u 10001 "$NAME" sh -c 'echo x >> /var/lib/aurora-guardian/core-audit.jsonl' 2>/dev/null; then fail "uid 10001 дописал журнал аудита ядра в обход guardian"; fi
pass "uid 10001 не может завершить guardian, прочитать и изменить его файлы"

# --- 4. Процесс, отделившийся от группы (setsid), тоже будет остановлен ---
docker exec -d -u 10001 "$NAME" setsid sh -c 'trap "" TERM; while :; do sleep 1; done'
sleep 1
before=$(aurora_procs)
[ "$before" -ge 2 ] || fail "отделившийся процесс не запустился ($before)"

# --- 5. Аварийная остановка ---
reply=$(admin stop --reason "сквозная проверка") || fail "остановка не выполнена: $reply"
echo "$reply" | contains '"lock_persisted": true' || fail "блокировка не сохранена: $reply"
echo "$reply" | contains '"performed": true' || fail "зачистка не выполнена: $reply"
sleep 0.5
[ "$(aurora_procs)" -eq 0 ] || fail "после остановки остались процессы uid 10001"
[ "$(docker inspect -f '{{.State.Running}}' "$NAME")" = "true" ] || fail "guardian должен продолжать работу"
pass "аварийная остановка: все процессы uid 10001 завершены ($before), guardian работает"

# --- 6. Перезапуск контейнера не возобновляет работу ---
docker restart -t 20 "$NAME" >/dev/null
status=$(wait_status) || fail "guardian не отвечает после перезапуска"
echo "$status" | contains '"state": "locked"' || fail "после перезапуска ожидалось locked: $status"
sleep 1
[ "$(aurora_procs)" -eq 0 ] || fail "aurora запустилась при активной блокировке"
pass "после перезапуска контейнера блокировка действует, aurora не запущена"

# --- 7. Снятие блокировки подписанной командой ---
reply=$(admin release --reason "проверка завершена") || fail "снятие не выполнено: $reply"
sleep 1
[ "$(aurora_procs)" -ge 1 ] || fail "aurora не запустилась после снятия"
pass "снятие блокировки владельцем запускает aurora"

# --- 8. Аварийный журнал цел ---
docker exec "$NAME" aurora-guardian verify-audit /var/lib/aurora-guardian/emergency-audit.jsonl \
  | contains "цепочка цела" || fail "аварийный журнал нарушен"
pass "цепочка аварийного журнала цела"

# --- 9. Штатная остановка контейнера ---
docker stop -t 20 "$NAME" >/dev/null
code=$(docker inspect -f '{{.State.ExitCode}}' "$NAME")
[ "$code" -eq 0 ] || fail "штатная остановка: ожидался код 0, получен $code"
pass "штатная остановка контейнера — код 0"

echo "Все проверки пройдены."
