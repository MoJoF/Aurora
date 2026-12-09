# Базовые проверки проекта (локально и в будущем CI).
# Запуск из корня репозитория:  powershell -ExecutionPolicy Bypass -File scripts/check.ps1
$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..')

function Invoke-Step([string]$Name, [scriptblock]$Command) {
    Write-Host "==> $Name"
    & $Command
    if ($LASTEXITCODE -ne 0) { throw "Проверка не пройдена: $Name (код $LASTEXITCODE)" }
}

Invoke-Step 'cargo fmt --check'   { cargo fmt --all -- --check }
Invoke-Step 'cargo clippy'        { cargo clippy --workspace --all-targets --all-features -- -D warnings }
Invoke-Step 'cargo test'          { cargo test --workspace --all-features }

Write-Host 'Все проверки пройдены.'
