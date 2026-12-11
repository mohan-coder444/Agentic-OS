<#
.SYNOPSIS
  Stage 0 measurement baseline for Nexus AI (method from the vault note
  "2026-12-11 - Rust Migration Baseline").

.DESCRIPTION
  Prints one JSON object:
    dockerIdleMb       vmmemWSL + Docker Desktop/backend working sets, MB
    containersMb       sum of `docker stats --no-stream` memory for the 1cortexai containers, MB
    appWorkingSetMb    working set of all processes of the portable app, 12 s after its window shows, MB
    appStartSeconds    cold launch until the app's main window is shown, s
    gatewayMedianMs    median of 30 GETs of <Gateway>/api, ms
    gatewayP90Ms       90th percentile of the same 30 GETs, ms
    ollamaWarmSeconds  total_duration of one warm 96-token run of qwen2.5-coder:3b at temperature 0, s
    freeMbAllRunning   free physical RAM while stack, app and model are loaded, MB

  The app is started and closed by this script. Docker and the stack must
  already be running. Nothing secret is read or printed: only process memory,
  container memory, HTTP status timings and Ollama timing fields.

.EXAMPLE
  pwsh rust/stage0/measure.ps1 -App D:\NexusAI-Share\Nexus.AI.1.0.1.exe -Gateway http://127.0.0.1:8005
#>
param(
  [Parameter(Mandatory = $true)][string]$App,
  [Parameter(Mandatory = $true)][string]$Gateway,
  [string]$Project = "1cortexai",
  [string]$Ollama = "http://127.0.0.1:11434",
  [string]$Model = "qwen2.5-coder:3b",
  [int]$Requests = 30,
  [int]$SettleSeconds = 12,
  [int]$StartTimeoutSeconds = 120
)

$ErrorActionPreference = "Stop"

function Get-WorkingSetMb([string[]]$Names) {
  $procs = Get-Process -Name $Names -ErrorAction SilentlyContinue
  if (-not $procs) { return 0 }
  return [math]::Round((($procs | Measure-Object WorkingSet64 -Sum).Sum) / 1MB, 1)
}

function ConvertTo-Mb([string]$Text) {
  # docker stats MemUsage, e.g. "136.6MiB / 7.6GiB" -> 136.6
  $used = ($Text -split "/")[0].Trim()
  if ($used -notmatch '^([\d.]+)\s*([KMG]i?B|B)$') { return 0 }
  $n = [double]$Matches[1]
  switch -regex ($Matches[2]) {
    '^K' { return $n / 1024 }
    '^M' { return $n }
    '^G' { return $n * 1024 }
    default { return $n / 1MB }
  }
}

function Get-Percentile([double[]]$Values, [double]$P) {
  $sorted = $Values | Sort-Object
  $rank = ($P / 100) * ($sorted.Count - 1)
  $lo = [math]::Floor($rank); $hi = [math]::Ceiling($rank)
  return $sorted[$lo] + ($sorted[$hi] - $sorted[$lo]) * ($rank - $lo)
}

if (-not (Test-Path -LiteralPath $App)) { throw "App not found: $App" }

# Docker cost: the Linux VM plus Docker Desktop's own Windows processes.
$dockerNames = @("vmmemWSL", "vmmem", "Docker Desktop", "com.docker.backend", "com.docker.build", "com.docker.dev-envs")
$dockerIdleMb = Get-WorkingSetMb $dockerNames

# Container memory for the compose project.
$names = docker ps --filter "label=com.docker.compose.project=$Project" --format "{{.Names}}"
if (-not $names) { throw "No running containers for compose project $Project" }
$stats = docker stats --no-stream --format "{{.Name}}|{{.MemUsage}}" @names
$containersMb = 0.0
foreach ($line in $stats) {
  $containersMb += ConvertTo-Mb (($line -split "\|", 2)[1])
}
$containersMb = [math]::Round($containersMb, 1)

# Gateway latency: 30 anonymous GETs of /api.
$client = [System.Net.Http.HttpClient]::new()
$client.Timeout = [TimeSpan]::FromSeconds(10)
$url = ($Gateway.TrimEnd("/")) + "/api"
$null = $client.GetAsync($url).GetAwaiter().GetResult()  # connection warm-up, not counted
$times = @()
for ($i = 0; $i -lt $Requests; $i++) {
  $sw = [System.Diagnostics.Stopwatch]::StartNew()
  $resp = $client.GetAsync($url).GetAwaiter().GetResult()
  $null = $resp.Content.ReadAsByteArrayAsync().GetAwaiter().GetResult()
  $sw.Stop()
  if ([int]$resp.StatusCode -ne 200) { throw "Gateway $url returned $([int]$resp.StatusCode)" }
  $times += $sw.Elapsed.TotalMilliseconds
}
$client.Dispose()
$gatewayMedianMs = [math]::Round((Get-Percentile $times 50), 1)
$gatewayP90Ms = [math]::Round((Get-Percentile $times 90), 1)

# Ollama: one warm-up, then the measured run.
$body = @{
  model   = $Model
  prompt  = "Write a JavaScript function that returns the sum of an array of numbers."
  stream  = $false
  options = @{ temperature = 0; num_predict = 96; seed = 1 }
} | ConvertTo-Json -Depth 4
$null = Invoke-RestMethod -Method Post -Uri "$Ollama/api/generate" -Body $body -ContentType "application/json" -TimeoutSec 300
$run = Invoke-RestMethod -Method Post -Uri "$Ollama/api/generate" -Body $body -ContentType "application/json" -TimeoutSec 300
$ollamaWarmSeconds = [math]::Round($run.total_duration / 1e9, 2)

# App: cold launch, time to main window, settle, measure, close.
$appName = [System.IO.Path]::GetFileNameWithoutExtension($App)
if (Get-Process -Name $appName -ErrorAction SilentlyContinue) { throw "$appName is already running; close it first" }
$before = @(Get-Process | ForEach-Object Id)
$sw = [System.Diagnostics.Stopwatch]::StartNew()
$launcher = Start-Process -FilePath $App -PassThru
$appStartSeconds = $null
while ($sw.Elapsed.TotalSeconds -lt $StartTimeoutSeconds) {
  # The portable exe unpacks and starts the real Electron "Nexus AI" processes.
  $shown = Get-Process | Where-Object {
    $before -notcontains $_.Id -and $_.MainWindowHandle -ne 0 -and $_.MainWindowTitle -like "*Nexus*"
  }
  if ($shown) { $appStartSeconds = [math]::Round($sw.Elapsed.TotalSeconds, 2); break }
  Start-Sleep -Milliseconds 100
}
if ($null -eq $appStartSeconds) {
  $launcher | Stop-Process -Force -ErrorAction SilentlyContinue
  throw "App window did not appear within $StartTimeoutSeconds s"
}
Start-Sleep -Seconds $SettleSeconds
$appProcs = Get-Process | Where-Object {
  $before -notcontains $_.Id -and ($_.Path -like "*Nexus*" -or $_.ProcessName -like "*Nexus*")
}
$appWorkingSetMb = [math]::Round((($appProcs | Measure-Object WorkingSet64 -Sum).Sum) / 1MB, 1)
$appProcessCount = @($appProcs).Count

# Free RAM with stack, app and model all loaded.
$os = Get-CimInstance Win32_OperatingSystem
$freeMbAllRunning = [math]::Round($os.FreePhysicalMemory / 1024, 0)

# Close the app: ask the window first, then force anything left.
foreach ($p in $appProcs) { if ($p.MainWindowHandle -ne 0) { $null = $p.CloseMainWindow() } }
Start-Sleep -Seconds 5
Get-Process | Where-Object {
  $before -notcontains $_.Id -and ($_.Path -like "*Nexus*" -or $_.ProcessName -like "*Nexus*")
} | Stop-Process -Force -ErrorAction SilentlyContinue
$launcher | Stop-Process -Force -ErrorAction SilentlyContinue

[ordered]@{
  dockerIdleMb      = $dockerIdleMb
  containersMb      = $containersMb
  appWorkingSetMb   = $appWorkingSetMb
  appStartSeconds   = $appStartSeconds
  gatewayMedianMs   = $gatewayMedianMs
  gatewayP90Ms      = $gatewayP90Ms
  ollamaWarmSeconds = $ollamaWarmSeconds
  freeMbAllRunning  = $freeMbAllRunning
  notes             = [ordered]@{
    measuredAt       = (Get-Date).ToString("s")
    appProcessCount  = $appProcessCount
    gatewayRequests  = $Requests
    ollamaEvalTokens = $run.eval_count
    ollamaLoadSeconds = [math]::Round($run.load_duration / 1e9, 2)
  }
} | ConvertTo-Json -Depth 4
