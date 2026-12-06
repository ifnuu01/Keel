[CmdletBinding()]
param(
    [switch]$Live,
    [switch]$Bench,
    [switch]$IncludeRedis,
    [switch]$SkipE2E,
    [switch]$ReleaseBench
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$ManifestPath = Join-Path $RepoRoot "src-tauri\Cargo.toml"

function Invoke-Step {
    param(
        [string]$Label,
        [scriptblock]$Command
    )
    Write-Host ""
    Write-Host "=== [$Label] ===" -ForegroundColor Cyan
    & $Command
    if ($LASTEXITCODE -ne 0) {
        throw "Step '$Label' failed with exit code $LASTEXITCODE."
    }
    Write-Host "PASS: $Label" -ForegroundColor Green
}

Push-Location $RepoRoot
try {
    Invoke-Step "cargo fmt --check" {
        & cargo fmt --manifest-path $ManifestPath --all -- --check
    }

    Invoke-Step "cargo clippy --all-targets -- -D warnings" {
        & cargo clippy --manifest-path $ManifestPath --all-targets -- -D warnings
    }

    Invoke-Step "cargo test (offline unit + integration)" {
        & cargo test --manifest-path $ManifestPath
    }

    Invoke-Step "npm run check" {
        & npm run check
    }

    Invoke-Step "npm run build" {
        & npm run build
    }

    if (-not $SkipE2E) {
        Invoke-Step "npm run test:e2e" {
            & npm run test:e2e
        }
    } else {
        Write-Warning "Skipping Playwright E2E (-SkipE2E)."
    }

    if ($Bench -and -not $Live) {
        Invoke-Step "scripts/bench-sql.ps1 (offline)" {
            & (Join-Path $PSScriptRoot "bench-sql.ps1") -Release:$ReleaseBench
        }
    }

    if ($Live) {
        $startedContainers = $false
        $envStatePath = Join-Path $env:TEMP "keel-test-env.json"

        try {
            if (-not $env:KEEL_TEST_PG_URL -or -not $env:KEEL_TEST_MYSQL_URL) {
                Invoke-Step "scripts/db-test-up.ps1" {
                    & (Join-Path $PSScriptRoot "db-test-up.ps1") -IncludeRedis:$IncludeRedis
                }
                $startedContainers = $true

                if (Test-Path $envStatePath) {
                    $state = Get-Content -Path $envStatePath -Raw | ConvertFrom-Json
                    if ($state.KEEL_TEST_PG_URL) { $env:KEEL_TEST_PG_URL = $state.KEEL_TEST_PG_URL }
                    if ($state.KEEL_TEST_MYSQL_URL) { $env:KEEL_TEST_MYSQL_URL = $state.KEEL_TEST_MYSQL_URL }
                    if ($state.KEEL_TEST_REDIS_URL) { $env:KEEL_TEST_REDIS_URL = $state.KEEL_TEST_REDIS_URL }
                }
            }

            Invoke-Step "cargo test (live Postgres & MySQL integration)" {
                & cargo test --manifest-path $ManifestPath --test db_integration live_postgres_ -- --ignored --nocapture
                if ($LASTEXITCODE -ne 0) { return }
                & cargo test --manifest-path $ManifestPath --test db_integration live_mysql_ -- --ignored --nocapture
                if ($LASTEXITCODE -ne 0) { return }
                if ($IncludeRedis -or $env:KEEL_TEST_REDIS_URL) {
                    & cargo test --manifest-path $ManifestPath --test db_integration live_redis_ -- --ignored --nocapture
                }
            }

            Invoke-Step "scripts/bench-sql.ps1 -Live" {
                & (Join-Path $PSScriptRoot "bench-sql.ps1") -Live -Release:$ReleaseBench
            }
        } finally {
            if ($startedContainers) {
                Write-Host ""
                Write-Host "=== [scripts/db-test-down.ps1] ===" -ForegroundColor Cyan
                & (Join-Path $PSScriptRoot "db-test-down.ps1")
            }
        }
    }

    Write-Host ""
    Write-Host "ALL QUALITY GATES PASSED." -ForegroundColor Green
} finally {
    Pop-Location
}
