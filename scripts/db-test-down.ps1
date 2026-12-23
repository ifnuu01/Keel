[CmdletBinding()]
param(
    [switch]$Strict
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$EnvStatePath = Join-Path $env:TEMP "keel-test-env.json"
Remove-Item -Path $EnvStatePath -Force -ErrorAction SilentlyContinue

$dockerCmd = Get-Command docker -ErrorAction SilentlyContinue
if (-not $dockerCmd) {
    if ($Strict) {
        Write-Error "Docker CLI ('docker') was not found on PATH."
        exit 1
    }
    Write-Warning "Docker CLI not found; nothing to tear down."
    exit 0
}

$outFile = [System.IO.Path]::GetTempFileName()
$errFile = [System.IO.Path]::GetTempFileName()
try {
    $proc = Start-Process -FilePath $dockerCmd.Source `
        -ArgumentList @("ps", "-aq", "--filter", "label=keel-test=true") `
        -NoNewWindow -PassThru `
        -RedirectStandardOutput $outFile `
        -RedirectStandardError $errFile

    if (-not $proc.WaitForExit(5000)) {
        try { $proc.Kill() } catch {}
        if ($Strict) {
            Write-Error "Docker Engine did not respond within 5s during teardown."
            exit 1
        }
        Write-Warning "Docker Engine did not respond within 5s; skipping container cleanup."
        exit 0
    }

    if ($proc.ExitCode -ne 0) {
        $errText = (Get-Content -Path $errFile -Raw -ErrorAction SilentlyContinue)
        if ($Strict) {
            Write-Error "Docker Engine failed during teardown: $errText"
            exit 1
        }
        Write-Warning "Docker Engine is offline; skipping container cleanup."
        exit 0
    }

    $ids = @(Get-Content -Path $outFile -ErrorAction SilentlyContinue | Where-Object { $_ -and $_.Trim() -ne "" })
    if ($ids.Count -eq 0) {
        Write-Host "No keel-test containers found."
        exit 0
    }

    Write-Host "Removing $($ids.Count) keel-test container(s)..."
    & docker rm -f -v @ids | Out-Null
    if ($LASTEXITCODE -ne 0) {
        Write-Error "Failed to remove one or more keel-test containers."
        exit 1
    }
    Write-Host "Removed keel-test containers cleanly."
} finally {
    Remove-Item -Path $outFile, $errFile -Force -ErrorAction SilentlyContinue
}
