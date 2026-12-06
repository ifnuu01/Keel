[CmdletBinding()]
param(
    [switch]$Live,
    [switch]$Release,
    [string]$ReportPath = ""
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$ManifestPath = Join-Path $RepoRoot "src-tauri\Cargo.toml"
if ([string]::IsNullOrWhiteSpace($ReportPath)) {
    $ReportPath = Join-Path $RepoRoot "tickets\TKT-KEEL-47-live-db-integration-tests-and-perf-benchmarks\benchmark-report.md"
}

$EnvStatePath = Join-Path $env:TEMP "keel-test-env.json"
if ($Live -and (Test-Path $EnvStatePath)) {
    try {
        $state = Get-Content -Path $EnvStatePath -Raw | ConvertFrom-Json
        if (-not $env:KEEL_TEST_PG_URL -and $state.KEEL_TEST_PG_URL) {
            $env:KEEL_TEST_PG_URL = $state.KEEL_TEST_PG_URL
        }
        if (-not $env:KEEL_TEST_MYSQL_URL -and $state.KEEL_TEST_MYSQL_URL) {
            $env:KEEL_TEST_MYSQL_URL = $state.KEEL_TEST_MYSQL_URL
        }
    } catch {
        Write-Warning "Failed to read ${EnvStatePath}: $_"
    }
}

$profileArgs = @()
$profileLabel = "dev (dependencies opt-level=2)"
if ($Release) {
    $profileArgs += "--release"
    $profileLabel = "release (lto=true, opt-level=s)"
}

function Invoke-BenchTarget {
    param([string]$TestFilter)
    $args = @(
        "test",
        "--manifest-path", $ManifestPath
    ) + $profileArgs + @(
        "--test", "db_integration",
        $TestFilter,
        "--", "--ignored", "--nocapture"
    )
    Write-Host "Running benchmark: cargo $($args -join ' ')"
    $prevEap = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    try {
        $lines = & cargo @args 2>&1
        $exit = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $prevEap
    }
    $lines | ForEach-Object { Write-Host $_ }
    if ($exit -ne 0) {
        throw "Benchmark '$TestFilter' failed with exit code $exit."
    }
    return $lines
}

$allLines = @()
$allLines += Invoke-BenchTarget -TestFilter "bench_10k_inserts_and_1m_select_offline_sqlite"

if ($Live) {
    if (-not $env:KEEL_TEST_PG_URL) {
        throw "-Live requires KEEL_TEST_PG_URL (run scripts/db-test-up.ps1 first)."
    }
    $allLines += Invoke-BenchTarget -TestFilter "bench_10k_inserts_and_1m_select_live_postgres_and_mysql"
}

$metrics = @()
foreach ($line in $allLines) {
    $text = "$line"
    if ($text -match '^BENCH_JSON\s+(\{.+\})$') {
        $metrics += ($Matches[1] | ConvertFrom-Json)
    }
}

if ($metrics.Count -eq 0) {
    throw "No BENCH_JSON metrics were emitted by benchmark execution."
}

$cs = Get-CimInstance Win32_ComputerSystem
$cpu = Get-CimInstance Win32_Processor | Select-Object -First 1
$os = Get-CimInstance Win32_OperatingSystem
$ramGiB = [math]::Round($cs.TotalPhysicalMemory / 1GB, 2)
$rustcVer = (& rustc --version).Trim()
$timestamp = (Get-Date).ToString("yyyy-MM-dd HH:mm:ss zzz")

$sb = [System.Text.StringBuilder]::new()
[void]$sb.AppendLine("# TKT-KEEL-47 SQL & Import Benchmark Report")
[void]$sb.AppendLine("")
[void]$sb.AppendLine("- **Measured At:** $timestamp")
[void]$sb.AppendLine("- **CPU:** $($cpu.Name.Trim()) ($($cpu.NumberOfCores) cores / $($cpu.NumberOfLogicalProcessors) logical)")
[void]$sb.AppendLine("- **RAM:** $ramGiB GiB")
[void]$sb.AppendLine("- **OS:** $($os.Caption) ($($os.Version))")
[void]$sb.AppendLine("- **Toolchain:** $rustcVer")
[void]$sb.AppendLine("- **Cargo Profile:** $profileLabel")
[void]$sb.AppendLine("- **Live DB Included:** $(if ($Live) { 'Yes' } else { 'No (offline SQLite only)' })")
[void]$sb.AppendLine("")
[void]$sb.AppendLine("## Measured Results")
[void]$sb.AppendLine("")
[void]$sb.AppendLine("| Engine | Scenario | Rows | Elapsed (ms) | Throughput (rows/s) | Peak RSS (MiB) | Notes |")
[void]$sb.AppendLine("|---|---|---:|---:|---:|---:|---|")
foreach ($m in $metrics) {
    [void]$sb.AppendLine("| $($m.engine) | ``$($m.scenario)`` | $($m.rows) | $($m.elapsedMs) | $($m.rowsPerSec) | $($m.peakRssMb) | $($m.notes) |")
}
[void]$sb.AppendLine("")
[void]$sb.AppendLine("## Comparison vs TKT-KEEL-42 / TKT-KEEL-43 Baseline")
[void]$sb.AppendLine("")
[void]$sb.AppendLine("- **TKT-KEEL-43 Recorded Baseline (SQLite in-memory, 10k INSERTs):** ``autocommit_ms=1496``, ``batched_tx_ms=532`` (~2.81x speedup).")
$autoMetric = $metrics | Where-Object { $_.engine -eq "sqlite-memory" -and $_.scenario -eq "10k_insert_autocommit" } | Select-Object -First 1
$batchMetric = $metrics | Where-Object { $_.engine -eq "sqlite-memory" -and $_.scenario -eq "10k_insert_batched_tx" } | Select-Object -First 1
$csvMetric = $metrics | Where-Object { $_.engine -eq "sqlite-memory" -and $_.scenario -eq "10k_insert_multirow_csv" } | Select-Object -First 1
if ($autoMetric -and $batchMetric -and $csvMetric) {
    $speedupBatch = if ($batchMetric.elapsedMs -gt 0) { [math]::Round($autoMetric.elapsedMs / $batchMetric.elapsedMs, 2) } else { "inf" }
    $speedupCsv = if ($csvMetric.elapsedMs -gt 0) { [math]::Round($autoMetric.elapsedMs / $csvMetric.elapsedMs, 2) } else { "inf" }
    [void]$sb.AppendLine("- **Current Run (SQLite in-memory, 10k INSERTs):** ``autocommit=$($autoMetric.elapsedMs) ms``, ``batched_tx=$($batchMetric.elapsedMs) ms`` (${speedupBatch}x vs autocommit), ``multirow_csv=$($csvMetric.elapsedMs) ms`` (${speedupCsv}x vs autocommit).")
}
$cap1k = $metrics | Where-Object { $_.engine -eq "sqlite-wal" -and $_.scenario -eq "1m_select_console_cap_1000" } | Select-Object -First 1
$cap10k = $metrics | Where-Object { $_.engine -eq "sqlite-wal" -and $_.scenario -eq "1m_select_console_cap_10000" } | Select-Object -First 1
$stream1m = $metrics | Where-Object { $_.engine -eq "sqlite-wal" -and $_.scenario -eq "1m_select_stream_decode" } | Select-Object -First 1
if ($cap1k -and $cap10k -and $stream1m) {
    [void]$sb.AppendLine("- **1M-Row Table Bounded Console vs Full Stream (SQLite WAL):** cap 1,000 rows = ``$($cap1k.elapsedMs) ms`` (peak RSS ``$($cap1k.peakRssMb) MiB``), cap 10,000 rows = ``$($cap10k.elapsedMs) ms`` (peak RSS ``$($cap10k.peakRssMb) MiB``), full 1,000,000-row streaming decode = ``$($stream1m.elapsedMs) ms`` ($($stream1m.rowsPerSec) rows/s, peak RSS ``$($stream1m.peakRssMb) MiB``).")
}

$reportDir = Split-Path -Parent $ReportPath
if (-not (Test-Path $reportDir)) {
    New-Item -ItemType Directory -Path $reportDir -Force | Out-Null
}
$sb.ToString() | Set-Content -Path $ReportPath -Encoding UTF8
Write-Host ""
Write-Host "Benchmark report written to: $ReportPath"
