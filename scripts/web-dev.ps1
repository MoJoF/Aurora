# Локальный запуск Авроры с веб-чатом (Windows, Docker).
#
# Поднимает всё на этом компьютере: PostgreSQL в Docker, ядро `aurora` и адаптер `aurora-web`; страница
# открывается по адресу http://127.0.0.1:8080. Ничего не публикуется наружу.
#
# Требуется:
#   - Docker Desktop;
#   - собранные программы (`cargo build --workspace`), страница (`web/ui`, см. web/README.md);
#   - ключ модели DeepSeek в deployment/secrets/deepseek_api_key (deployment/README.md, шаг 4a).
#
# Данные разработки — в data/dev/ (не попадает в Git): пароли ролей, ключ Авроры, журналы, конфигурация.
# Первый запуск сам создаёт базу, роли, идентичность и личность; вход владельца настраивается командой
# `aurora-web owner init` (скрипт запустит её, если вход ещё не настроен).

param(
    # Вход владельца: "none" — без пароля (только этот компьютер, ADR-0027); "password" — пароль и TOTP.
    [ValidateSet("none", "password")]
    [string]$Auth = "none"
)

$ErrorActionPreference = "Stop"

$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

# Консоль Windows по умолчанию не в UTF-8: без переключения кириллица из `aurora` и `aurora-web` (подсказки,
# QR-код) превращается в мусор. PowerShell 5.1 сам этого не делает — переключаем кодовую страницу консоли.
try {
    & "$env:SystemRoot\System32\chcp.com" 65001 *> $null
    $utf8 = New-Object System.Text.UTF8Encoding($false)
    [Console]::InputEncoding = $utf8
    [Console]::OutputEncoding = $utf8
    $OutputEncoding = $utf8
} catch {
    Write-Host "Не удалось включить UTF-8 в консоли: подсказки могут отображаться неверно." -ForegroundColor Yellow
}

$dev = Join-Path $root "data\dev"
$secrets = Join-Path $dev "secrets"
$configs = Join-Path $dev "configs"
$configsWeb = Join-Path $dev "configs-web"
$logs = Join-Path $dev "logs"
$backups = Join-Path $dev "backups"
foreach ($dir in @($dev, $secrets, $configs, $configsWeb, $logs, $backups)) {
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
}

# Процессы прошлого запуска, если скрипт был прерван (окно закрыто, задача снята): иначе ядро не займёт порт 7080.
$pidFile = Join-Path $dev "run.pids"
if (Test-Path $pidFile) {
    Get-Content $pidFile | ForEach-Object {
        if ($_ -match '^\d+$') {
            Stop-Process -Id ([int]$_) -Force -ErrorAction SilentlyContinue
        }
    }
    Remove-Item $pidFile -Force -ErrorAction SilentlyContinue
}

$pgName = "aurora-dev-pg"
$pgPort = 5432
$dbName = "aurora_dev"
$dbAdminUser = "aurora"
$coreUrl = "http://127.0.0.1:7080"
$webUrl = "http://127.0.0.1:8080"
$modelKeyFile = Join-Path $root "deployment\secrets\deepseek_api_key"
$uiDist = Join-Path $root "web\ui\dist"

function Write-Step([string]$text) {
    Write-Host ""
    Write-Host "== $text" -ForegroundColor Cyan
}

# Команды, которым положено завершаться с ошибкой (проверка «создано ли»), не должны останавливать скрипт
# из-за записи в stderr: временно ослабляем $ErrorActionPreference.
function Invoke-NativeQuiet {
    param([scriptblock]$command)
    $previous = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    try {
        & $command *> $null
        return $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $previous
    }
}

function Get-NativeOutput {
    param([scriptblock]$command)
    $previous = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    try {
        return (& $command 2>$null)
    } finally {
        $ErrorActionPreference = $previous
    }
}

function New-Hex([int]$bytes) {
    $buffer = New-Object byte[] $bytes
    $generator = [System.Security.Cryptography.RandomNumberGenerator]::Create()
    $generator.GetBytes($buffer)
    $generator.Dispose()
    return (($buffer | ForEach-Object { $_.ToString("x2") }) -join "")
}

function Get-Secret([string]$name, [scriptblock]$create) {
    $path = Join-Path $secrets $name
    if (-not (Test-Path $path)) {
        & $create | Set-Content -Path $path -NoNewline -Encoding ascii
    }
    return (Get-Content -Path $path -Raw).Trim()
}

function New-Key64 {
    return New-Hex 32
}

# --- Проверки -----------------------------------------------------------------------------------------------

Write-Step "Проверки"
if (-not (Test-Path $modelKeyFile)) {
    throw "нет ключа модели: $modelKeyFile (deployment/README.md, шаг 4a)"
}
if (-not (Test-Path (Join-Path $uiDist "index.html"))) {
    throw "страница не собрана: web/ui/dist. См. web/README.md, раздел «Страница»."
}
foreach ($binary in @("target\debug\aurora.exe", "target\debug\aurora-web.exe", "target\debug\aurora-backup.exe")) {
    if (-not (Test-Path $binary)) {
        throw "нет $binary — выполните: cargo build --workspace"
    }
}
$docker = Get-Command docker -ErrorAction SilentlyContinue
if ($null -eq $docker) {
    throw "Docker не найден в PATH: нужен Docker Desktop"
}
if ((Invoke-NativeQuiet { docker info }) -ne 0) {
    throw "Docker не отвечает: запустите Docker Desktop"
}

# --- Секреты ------------------------------------------------------------------------------------------------

Write-Step "Сборка"
& cargo build --workspace --quiet
if ($LASTEXITCODE -ne 0) { throw "сборка не удалась" }

$dbAdmin = Get-Secret "db_admin_password" { New-Hex 18 }
$dbApp = Get-Secret "db_app_password" { New-Hex 18 }
$dbBackup = Get-Secret "db_backup_password" { New-Hex 18 }
$dbWeb = Get-Secret "db_web_password" { New-Hex 18 }
$channelToken = Get-Secret "channel_token" { New-Hex 32 }
$webKey = Get-Secret "web_key" {
    $key = New-Object byte[] 32
    $generator = [System.Security.Cryptography.RandomNumberGenerator]::Create()
    $generator.GetBytes($key)
    $generator.Dispose()
    [Convert]::ToBase64String($key)
}
$identityKey = Join-Path $secrets "identity_key"

# --- PostgreSQL ---------------------------------------------------------------------------------------------

Write-Step "PostgreSQL"
$running = docker ps --filter "name=$pgName" --format "{{.Names}}"
if ($running -eq $pgName) {
    Write-Host "контейнер $pgName уже работает"
} else {
    $exists = docker ps -a --filter "name=$pgName" --format "{{.Names}}"
    if ($exists -eq $pgName) {
        docker start $pgName | Out-Null
    } else {
        docker run -d --name $pgName --restart no `
            -p "127.0.0.1:${pgPort}:5432" `
            -e "POSTGRES_DB=$dbName" -e "POSTGRES_USER=$dbAdminUser" -e "POSTGRES_PASSWORD=$dbAdmin" `
            -v "aurora_dev_pg:/var/lib/postgresql" `
            --memory 512m postgres:18-alpine | Out-Null
    }
}
for ($i = 0; $i -lt 60; $i++) {
    docker exec $pgName pg_isready -h 127.0.0.1 -U $dbAdminUser *> $null
    if ($LASTEXITCODE -eq 0) { break }
    Start-Sleep -Seconds 1
}
if ($LASTEXITCODE -ne 0) {
    throw "PostgreSQL не готов"
}

# --- Миграции и роли ----------------------------------------------------------------------------------------

Write-Step "Миграции и роли базы"
$env:AURORA_DB_HOST = "127.0.0.1"
$env:AURORA_DB_PORT = "$pgPort"
$env:AURORA_DB_NAME = $dbName
$env:AURORA_DB_ADMIN_USER = $dbAdminUser
$env:AURORA_DB_ADMIN_PASSWORD = $dbAdmin
$env:AURORA_BACKUP_DIR = $backups
$env:AURORA_DB_APP_PASSWORD = $dbApp
$env:AURORA_BACKUP_DB_PASSWORD = $dbBackup
$env:AURORA_WEB_DB_PASSWORD = $dbWeb
& "target\debug\aurora-backup.exe" migrate | Out-Null
if ($LASTEXITCODE -ne 0) { throw "миграции не применены" }
& "target\debug\aurora-backup.exe" provision-roles | Out-Null
if ($LASTEXITCODE -ne 0) { throw "пароли ролей не назначены" }
# Пароли ролей дальше читаются только из файлов секретов: иначе адаптер получит секрет из двух источников
# сразу и откажется запускаться (aurora-secret).
Remove-Item Env:AURORA_DB_ADMIN_PASSWORD -ErrorAction SilentlyContinue
Remove-Item Env:AURORA_DB_APP_PASSWORD -ErrorAction SilentlyContinue
Remove-Item Env:AURORA_BACKUP_DB_PASSWORD -ErrorAction SilentlyContinue
Remove-Item Env:AURORA_WEB_DB_PASSWORD -ErrorAction SilentlyContinue

# --- Конфигурация ядра и адаптера ---------------------------------------------------------------------------

Write-Step "Конфигурация"
$coreConfig = @"
environment = "development"

[logging]
level = "info"
format = "pretty"

[shutdown]
component_timeout_secs = 30

[event_bus]
capacity = 1024

[health]
check_interval_secs = 10

[recovery]
max_restarts = 3
window_secs = 600

[audit]
sink = "file"
file_path = "data/dev/audit/core-audit.jsonl"

[admin]
enabled = false

[database]
enabled = true
host = "127.0.0.1"
port = $pgPort
name = "$dbName"
user = "aurora_app"
max_connections = 4
connect_timeout_secs = 10
statement_timeout_secs = 30

[ai]
enabled = true
max_attempts = 3
timeout_secs = 120

[[ai.models]]
id = "deepseek-flash"
provider = "openai-compatible"
base_url = "https://api.deepseek.com"
model = "deepseek-flash"
api_key_secret = "AURORA_DEEPSEEK_API_KEY"
context_tokens = 1_000_000
max_output_tokens = 4096
thinking = false
allow_personal = false
price_currency = "USD"
price_input_per_mtok = "0.30"
price_input_cached_per_mtok = "0.006"
price_output_per_mtok = "1.20"

[communication]
enabled = true
listen = "127.0.0.1:7080"
"@
Set-Content -Path (Join-Path $configs "development.toml") -Value $coreConfig -Encoding utf8

$webConfig = @"
environment = "development"

[logging]
level = "info"
format = "pretty"

[server]
listen = "127.0.0.1:8080"
auth = "$Auth"
public_origin = "http://127.0.0.1:8080"
allowed_origins = ["http://localhost:8080"]
ui_dir = "web/ui/dist"
body_limit_bytes = 65536

[core]
url = "http://127.0.0.1:7080"
timeout_secs = 380

[session]
idle_days = 7
max_days = 30

[push]
enabled = true
subject = "mailto:owner@example.org"
ttl_secs = 600
poll_wait_secs = 30
important_quiet_secs = 600
availability_check_secs = 60
availability_timeout_secs = 120

[database]
host = "127.0.0.1"
port = $pgPort
name = "$dbName"
user = "aurora_web"
max_connections = 4
connect_timeout_secs = 10
statement_timeout_secs = 30
"@
Set-Content -Path (Join-Path $configsWeb "development.toml") -Value $webConfig -Encoding utf8

# Ключ VAPID для уведомлений: создаётся один раз и нужен при каждом запуске (иначе подписки станут неверны).
$vapidKey = Join-Path $secrets "vapid_key"
if (-not (Test-Path $vapidKey)) {
    $env:AURORA_ENV = "development"
    $env:AURORA_WEB_CONFIG_DIR = $configsWeb
    $generated = & "target\debug\aurora-web.exe" vapid keygen 2>$null | Out-String
    if ($LASTEXITCODE -ne 0) { throw "ключ VAPID не создан" }
    $parsed = $generated | ConvertFrom-Json
    if (-not $parsed.private_key) { throw "ключ VAPID не разобран" }
    $parsed.private_key | Set-Content -Path $vapidKey -NoNewline -Encoding ascii
    Write-Host "создан ключ VAPID: $vapidKey"
}

# --- Идентичность и личность (один раз) ---------------------------------------------------------------------

Write-Step "Идентичность и личность"
$env:AURORA_ENV = "development"
$env:AURORA_CONFIG_DIR = $configs
$env:AURORA_DB_PASSWORD_FILE = Join-Path $secrets "db_app_password"
$env:AURORA_IDENTITY_KEY_FILE = $identityKey
$env:AURORA_DEEPSEEK_API_KEY_FILE = $modelKeyFile
$env:AURORA_CHANNEL_WEB_TOKEN_FILE = Join-Path $secrets "channel_token"
$env:AURORA_WEB_CONFIG_DIR = $configsWeb
$env:AURORA_WEB_DB_PASSWORD_FILE = Join-Path $secrets "db_web_password"
$env:AURORA_WEB_KEY_FILE = Join-Path $secrets "web_key"
$env:AURORA_WEB_VAPID_KEY_FILE = $vapidKey

if (-not (Test-Path $identityKey)) {
    & "target\debug\aurora.exe" identity keygen $identityKey | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "ключ Авроры не создан" }
    Write-Host "создан ключ Авроры: $identityKey"
}
if ((Invoke-NativeQuiet { & "target\debug\aurora.exe" identity show }) -ne 0) {
    & "target\debug\aurora.exe" identity init --reason "Локальная разработка (web-dev.ps1)"
    if ($LASTEXITCODE -ne 0) { throw "идентичность не создана" }
    Write-Host "создана идентичность Авроры"
}
if ((Invoke-NativeQuiet { & "target\debug\aurora.exe" personality show }) -ne 0) {
    & "target\debug\aurora.exe" personality init
    if ($LASTEXITCODE -ne 0) { throw "личность не создана" }
    Write-Host "создана личность Авроры"
}

# --- Вход владельца (один раз) ------------------------------------------------------------------------------

$owners = Get-NativeOutput { docker exec $pgName psql -U $dbAdminUser -d $dbName -tAc "SELECT count(*) FROM web.owner" }
if ($Auth -eq "password" -and [int]$owners -eq 0) {
    Write-Step "Настройка входа владельца"
    Write-Host "Придумайте пароль (не короче 12 символов) и отсканируйте QR-код приложением-аутентификатором."
    & "target\debug\aurora-web.exe" owner init
    if ($LASTEXITCODE -ne 0) { throw "вход владельца не настроен" }
}
if ($Auth -eq "none") {
    Write-Step "Режим разработки"
    Write-Host "Вход без пароля: адаптер слушает только 127.0.0.1 (ADR-0027). Перед развёртыванием вход включается."
}

# --- Запуск -------------------------------------------------------------------------------------------------

Write-Step "Запуск Авроры"
$coreLog = Join-Path $logs "core.log"
$webLog = Join-Path $logs "adapter.log"
$core = Start-Process -FilePath "target\debug\aurora.exe" -NoNewWindow -PassThru `
    -RedirectStandardOutput (Join-Path $logs "core.out") -RedirectStandardError $coreLog
$adapter = Start-Process -FilePath "target\debug\aurora-web.exe" -NoNewWindow -PassThru -ArgumentList "serve" `
    -RedirectStandardOutput (Join-Path $logs "adapter.out") -RedirectStandardError $webLog
Set-Content -Path $pidFile -Value "$($core.Id)`n$($adapter.Id)" -Encoding ascii

function Wait-Url([string]$url, [int]$seconds) {
    for ($i = 0; $i -lt $seconds; $i++) {
        $code = curl.exe -s -o NUL -w "%{http_code}" --max-time 2 $url 2>$null
        if ($code -and $code -ne "000") { return $code }
        Start-Sleep -Milliseconds 500
    }
    return "000"
}

$coreStatus = Wait-Url "$coreUrl/internal/v1/status" 60
if ($coreStatus -eq "000") {
    throw "ядро не ответило: журнал $coreLog"
}
$webStatus = Wait-Url "$webUrl/api/v1/session" 30
if ($webStatus -eq "000") {
    throw "адаптер не ответил: журнал $webLog"
}

Write-Host ""
Write-Host "Аврора запущена: $webUrl" -ForegroundColor Green
if ($Auth -eq "password") {
    Write-Host "Вход — пароль и код из приложения-аутентификатора."
} else {
    Write-Host "Вход отключён (локальная разработка): чат открывается сразу."
}
Write-Host "Журналы: data/dev/logs/ (core.log, adapter.log). Ctrl+C — остановить."
Write-Host ""

try {
    while ($true) {
        Start-Sleep -Seconds 2
        if ($core.HasExited) { throw "ядро остановилось (код $($core.ExitCode)); журнал: $coreLog" }
        if ($adapter.HasExited) { throw "адаптер остановился (код $($adapter.ExitCode)); журнал: $webLog" }
    }
} finally {
    Write-Host ""
    Write-Host "Остановка…"
    foreach ($process in @($adapter, $core)) {
        if (-not $process.HasExited) {
            Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
        }
    }
    Remove-Item $pidFile -Force -ErrorAction SilentlyContinue
    Write-Host "Остановлено. База Docker ($pgName) оставлена: данные сохранятся."
}
