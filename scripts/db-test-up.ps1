[CmdletBinding()]
param(
    [int]$PostgresPort = 55432,
    [int]$MysqlPort = 53306,
    [int]$RedisPort = 56379,
    [string]$PostgresImage = "postgres:16-alpine",
    [string]$MysqlImage = "mysql:8.4",
    [string]$RedisImage = "redis:7-alpine",
    [switch]$IncludeRedis,
    [switch]$StrictPorts,
    [int]$ReadyTimeoutSeconds = 90
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$TestPassword = "keel_test"
$TestUser = "keel_test"
$TestDb = "keel_test"
$EnvStatePath = Join-Path $env:TEMP "keel-test-env.json"

function Assert-DockerRunning {
    $dockerCmd = Get-Command docker -ErrorAction SilentlyContinue
    if (-not $dockerCmd) {
        Write-Error "Docker CLI ('docker') was not found on PATH. Install or start Docker / Keel Engine first."
        exit 1
    }

    $outFile = [System.IO.Path]::GetTempFileName()
    $errFile = [System.IO.Path]::GetTempFileName()
    try {
        $proc = Start-Process -FilePath $dockerCmd.Source `
            -ArgumentList @("info", "--format", "{{.ServerVersion}}") `
            -NoNewWindow -PassThru `
            -RedirectStandardOutput $outFile `
            -RedirectStandardError $errFile

        if (-not $proc.WaitForExit(5000)) {
            try { $proc.Kill() } catch {}
            Write-Error "Docker/Keel Engine did not respond within 5s. Ensure Docker Desktop or Keel WSL2 Engine is running."
            exit 1
        }

        if ($proc.ExitCode -ne 0) {
            $errText = (Get-Content -Path $errFile -Raw -ErrorAction SilentlyContinue)
            Write-Error "Docker/Keel Engine is offline (exit $($proc.ExitCode)): $errText"
            exit 1
        }

        $ver = (Get-Content -Path $outFile -Raw -ErrorAction SilentlyContinue).Trim()
        Write-Host "Docker Engine ready (server $ver)"
    } finally {
        Remove-Item -Path $outFile, $errFile -Force -ErrorAction SilentlyContinue
    }
}

function Test-TcpPortFree {
    param([int]$Port)
    $listener = $null
    try {
        $listener = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, $Port)
        $listener.Start()
        return $true
    } catch {
        return $false
    } finally {
        if ($null -ne $listener) {
            try { $listener.Stop() } catch {}
        }
    }
}

function Resolve-TestPort {
    param(
        [int]$PreferredPort,
        [string]$ServiceName,
        [switch]$Strict
    )
    if (Test-TcpPortFree -Port $PreferredPort) {
        return $PreferredPort
    }
    if ($Strict) {
        throw "Port $PreferredPort required for $ServiceName is already in use (-StrictPorts enabled)."
    }

    for ($offset = 1; $offset -le 50; $offset++) {
        $candidate = $PreferredPort + $offset
        if (Test-TcpPortFree -Port $candidate) {
            Write-Warning "Port $PreferredPort is in use; selected fallback port $candidate for $ServiceName."
            return $candidate
        }
    }
    throw "Could not find a free port near $PreferredPort for $ServiceName."
}

function Cleanup-KeelTestContainers {
    $ids = @(docker ps -aq --filter "label=keel-test=true" 2>$null | Where-Object { $_ -and $_.Trim() -ne "" })
    if ($ids.Count -gt 0) {
        Write-Host "Cleaning up existing keel-test containers ($($ids.Count))..."
        & docker rm -f -v @ids | Out-Null
    }
}

function Get-ContainerTailLogs {
    param([string]$ContainerName)
    $prevEap = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    try {
        return ((& docker logs --tail 25 $ContainerName 2>&1) -join "`n")
    } finally {
        $ErrorActionPreference = $prevEap
    }
}

function Wait-ContainerReady {
    param(
        [string]$ContainerName,
        [string]$DisplayName,
        [scriptblock]$Probe,
        [int]$TimeoutSec
    )
    $deadline = (Get-Date).AddSeconds($TimeoutSec)
    while ((Get-Date) -lt $deadline) {
        $running = (& docker inspect -f "{{.State.Running}}" $ContainerName 2>$null)
        if ($LASTEXITCODE -ne 0 -or $running.Trim() -ne "true") {
            $logs = Get-ContainerTailLogs -ContainerName $ContainerName
            throw "$DisplayName container '$ContainerName' exited prematurely.`n$logs"
        }

        & $Probe | Out-Null
        if ($LASTEXITCODE -eq 0) {
            Write-Host "$DisplayName is ready."
            return
        }
        Start-Sleep -Seconds 1
    }
    $logs = Get-ContainerTailLogs -ContainerName $ContainerName
    throw "Timed out after ${TimeoutSec}s waiting for $DisplayName readiness.`n$logs"
}

Assert-DockerRunning

# Clean any leftover keel-test containers first so ports and names are deterministic.
Cleanup-KeelTestContainers

$pgPort = Resolve-TestPort -PreferredPort $PostgresPort -ServiceName "PostgreSQL" -Strict:$StrictPorts
$myPort = Resolve-TestPort -PreferredPort $MysqlPort -ServiceName "MySQL" -Strict:$StrictPorts
$rdPort = $null
if ($IncludeRedis) {
    $rdPort = Resolve-TestPort -PreferredPort $RedisPort -ServiceName "Redis" -Strict:$StrictPorts
}

$pgName = "keel-test-postgres"
$myName = "keel-test-mysql"
$rdName = "keel-test-redis"

try {
    Write-Host "Starting $pgName on 127.0.0.1:$pgPort ($PostgresImage)..."
    & docker run -d `
        --name $pgName `
        --label "keel-test=true" `
        -e "POSTGRES_USER=$TestUser" `
        -e "POSTGRES_PASSWORD=$TestPassword" `
        -e "POSTGRES_DB=$TestDb" `
        -p "127.0.0.1:${pgPort}:5432" `
        $PostgresImage | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "Failed to start $pgName." }

    Write-Host "Starting $myName on 127.0.0.1:$myPort ($MysqlImage)..."
    & docker run -d `
        --name $myName `
        --label "keel-test=true" `
        -e "MYSQL_ROOT_PASSWORD=$TestPassword" `
        -e "MYSQL_DATABASE=$TestDb" `
        -e "MYSQL_USER=$TestUser" `
        -e "MYSQL_PASSWORD=$TestPassword" `
        -p "127.0.0.1:${myPort}:3306" `
        $MysqlImage | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "Failed to start $myName." }

    if ($IncludeRedis) {
        Write-Host "Starting $rdName on 127.0.0.1:$rdPort ($RedisImage)..."
        & docker run -d `
            --name $rdName `
            --label "keel-test=true" `
            -p "127.0.0.1:${rdPort}:6379" `
            $RedisImage | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "Failed to start $rdName." }
    }

    Wait-ContainerReady -ContainerName $pgName -DisplayName "PostgreSQL" -TimeoutSec $ReadyTimeoutSeconds -Probe {
        & docker exec $pgName pg_isready -U $TestUser -d $TestDb 2>$null
    }

    Wait-ContainerReady -ContainerName $myName -DisplayName "MySQL" -TimeoutSec $ReadyTimeoutSeconds -Probe {
        & docker exec $myName mysqladmin ping -h 127.0.0.1 -u $TestUser "-p$TestPassword" --silent 2>$null
    }

    if ($IncludeRedis) {
        Wait-ContainerReady -ContainerName $rdName -DisplayName "Redis" -TimeoutSec $ReadyTimeoutSeconds -Probe {
            & docker exec $rdName redis-cli ping 2>$null
        }
    }

    $pgUrl = "postgres://${TestUser}:${TestPassword}@127.0.0.1:${pgPort}/${TestDb}?sslmode=disable"
    $myUrl = "mysql://${TestUser}:${TestPassword}@127.0.0.1:${myPort}/${TestDb}?sslmode=disable"
    $rdUrl = if ($IncludeRedis) { "redis://127.0.0.1:${rdPort}/0" } else { $null }

    $env:KEEL_TEST_PG_URL = $pgUrl
    $env:KEEL_TEST_MYSQL_URL = $myUrl
    if ($rdUrl) {
        $env:KEEL_TEST_REDIS_URL = $rdUrl
    }

    $state = [ordered]@{
        KEEL_TEST_PG_URL    = $pgUrl
        KEEL_TEST_MYSQL_URL = $myUrl
        KEEL_TEST_REDIS_URL = $rdUrl
        postgresPort        = $pgPort
        mysqlPort           = $myPort
        redisPort           = $rdPort
        createdAt           = (Get-Date).ToString("o")
    }
    $state | ConvertTo-Json | Set-Content -Path $EnvStatePath -Encoding UTF8

    Write-Host "KEEL_TEST_PG_URL=postgres://${TestUser}:***@127.0.0.1:${pgPort}/${TestDb}?sslmode=disable"
    Write-Host "KEEL_TEST_MYSQL_URL=mysql://${TestUser}:***@127.0.0.1:${myPort}/${TestDb}?sslmode=disable"
    if ($rdUrl) {
        Write-Host "KEEL_TEST_REDIS_URL=$rdUrl"
    }
} catch {
    Write-Warning "Setup failed; rolling back keel-test containers..."
    Cleanup-KeelTestContainers
    Remove-Item -Path $EnvStatePath -Force -ErrorAction SilentlyContinue
    Write-Error $_
    exit 1
}
