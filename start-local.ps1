param([string]$Allowlist = "$PSScriptRoot/data/allowed-users.json")
$ErrorActionPreference = 'Stop'
if (-not (Test-Path -LiteralPath $Allowlist -PathType Leaf)) {
    throw 'Create data/allowed-users.json with your email/name entries, using configuration/allowed-users.sample.json as a template, or pass -Allowlist <path>.'
}

$env:APP_AUTH_MODE = 'allowlist'
$env:APP_EMAIL_ALLOWLIST = (Resolve-Path -LiteralPath $Allowlist).Path
$env:APP_COOKIE_SECURE = 'true'
$env:CLUSTERING_WEB_BIND = '127.0.0.1:8080'
$env:APP_BASE_PATH = '/app/EOA/incident-clustering-analyzer'
$env:APP_LOG_LEVEL = 'DEBUG'
$env:APP_LOG_FILE = 'C:\codex\clustering-web\target\log\application_log.log'
$env:APP_LOG_CONSOLE = 'true'
$env:APP_LOG_HEADERS = 'true'

Push-Location $PSScriptRoot
try {
    cargo run --release --locked; if ($LASTEXITCODE -ne 0) {
        throw "Application exited with code $LASTEXITCODE" 
    } 
} finally {
    Pop-Location 
}
