<#
.SYNOPSIS
  Stage 0 measurement baseline for Nexus AI (method from the vault note
  "2026-12-11 - Rust Migration Baseline"). Later stages compare against this output.

.DESCRIPTION
  -Phase idle (Docker Desktop running, no 1cortexai container running) prints:
    dockerIdleMb       vmmemWSL + Docker Desktop + com.docker.* working sets, MB
    vmmemWslMb         vmmemWSL/vmmem working set alone, MB
    freeMbIdle         free physical RAM, MB

  -Shell Electron (default) keeps the Stage 0 portable behaviour. -Shell Tauri
  launches the release exe directly (no CDP) with a fresh temp profile via
  NEXUS_USER_DATA/APPDATA/LOCALAPPDATA in the child env (ProcessStartInfo),
  times launch to the first visible "Nexus AI" window owned by the launched
  PID, and measures the launched process plus all descendants (CreationDate
  checked) including WebView2 children.

  -ProjectFolder <path> with -Shell Tauri selects in-app gateway mode: the
  Rust gateway then lives inside the app on port 8005, so port 8005 must be
  free before launch and <ProjectFolder> must exist. The fresh temp profile
  is seeded with settings.json {"projectFolder": "<path>"} before launch,
  and the gateway probe is skipped before launch; instead, after the app
  window, settle sleep and working-set/free-RAM readings, $Gateway/api is
  polled until it answers 200 (max 30 s) and then measured as usual. Notes
  gain gatewayMode "in-app" and projectFolderSeeded $true (the folder path
  itself is never printed). Without -ProjectFolder (or with -Shell
  Electron), behaviour is unchanged: gatewayMode "external" and the gateway
  is probed before launch.

  -Phase running (default; Docker and all 7 1cortexai containers running) prints:
    dockerRunningMb    vmmemWSL + Docker Desktop + com.docker.* working sets, MB
    vmmemWslMb         vmmemWSL/vmmem working set alone, MB
    containersMb       sum of `docker stats --no-stream` memory for the 1cortexai containers, MB
    appWorkingSetMb    working set of the portable app's processes, 12 s after its window shows, MB
    appStartSeconds    launch until a window titled Nexus is shown, s
    gatewayMedianMs    median of 30 GETs of <Gateway>/api on one keep-alive connection, ms
    gatewayP90Ms       90th percentile of the same 30 GETs, ms
    ollamaWarmSeconds  total_duration of one warm 96-token run of qwen2.5-coder:3b at temperature 0, s
    freeMbAllRunning   free physical RAM while stack, app and model are loaded, MB

  Cold-start precondition for appStartSeconds: the app has not been launched in
  the previous 10 minutes. The first run after a reboot is the strict cold case.
  The script does not enforce this; it records evidence in `notes`:
    uptimeSeconds                  seconds since Windows booted
    secondsSinceLastMeasureLaunch  from %LOCALAPPDATA%\nexus-measure\last-app-launch.txt,
                                   which this script writes just before each launch (null if absent)
    secondsSinceAppUserDataWrite   newest LastWriteTime under the app's Electron userData
                                   folder (%APPDATA%\nexus-ai-desktop or %APPDATA%\Nexus AI; null if absent)
    coldStart                      true when uptimeSeconds < 900, OR when
                                   secondsSinceLastMeasureLaunch is null or > 600 AND
                                   secondsSinceAppUserDataWrite is null or > 600

  The app is started and closed by this script. Nothing secret is read or
  printed: only process memory, container memory, HTTP timings and Ollama timing fields.

.EXAMPLE
  pwsh rust/stage0/measure.ps1 -Phase idle
  pwsh rust/stage0/measure.ps1 -App D:\NexusAI-Share\Nexus.AI.1.0.1.exe -Gateway http://127.0.0.1:8005
  pwsh rust/stage0/measure.ps1 -Phase running -Shell Tauri -App <tauri-exe> -Gateway http://127.0.0.1:8005 -ProjectFolder "D:\path with spaces\project"
#>
param(
  [ValidateSet("idle", "running")][string]$Phase = "running",
  [ValidateSet("Electron", "Tauri")][string]$Shell = "Electron",
  [string]$App,
  [string]$Gateway,
  [AllowNull()][AllowEmptyString()][string]$ProjectFolder,
  [string]$Project = "1cortexai",
  [int]$ExpectedContainers = 7,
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
  if ($used -notmatch '^(?i)([\d.]+)\s*(B|kB|KiB|KB|MB|MiB|GB|GiB)$') { throw "Unparsed docker memory value: '$used'" }
  $n = [double]$Matches[1]
  switch -regex ($Matches[2]) {
    '^(?i)k' { return $n / 1024 }
    '^(?i)m' { return $n }
    '^(?i)g' { return $n * 1024 }
    default { return $n / 1MB }
  }
}

function Get-Percentile([double[]]$Values, [double]$P) {
  $sorted = $Values | Sort-Object
  $rank = ($P / 100) * ($sorted.Count - 1)
  $lo = [math]::Floor($rank); $hi = [math]::Ceiling($rank)
  return $sorted[$lo] + ($sorted[$hi] - $sorted[$lo]) * ($rank - $lo)
}

function Test-ColdStart($Uptime, $SinceLaunch, $SinceUserData) {
  if ($Uptime -lt 900) { return $true }
  return (($null -eq $SinceLaunch -or $SinceLaunch -gt 600) -and ($null -eq $SinceUserData -or $SinceUserData -gt 600))
}

function Get-FreeMb { [math]::Round((Get-CimInstance Win32_OperatingSystem).FreePhysicalMemory / 1024, 0) }

function Test-Under([string]$Path, [string[]]$Dirs) {
  if (-not $Path) { return $false }
  foreach ($d in $Dirs) { if ($d -and $Path.StartsWith($d.TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase)) { return $true } }
  return $false
}

# --- Pure helpers (dot-sourced by rust/stage1/measure.test.ps1) -------------

function Get-DescendantIds {
  param([int]$RootId, [object[]]$Processes, [datetime]$LaunchTime)
  # Root first, then breadth-first descendants sorted by pid. A descendant
  # counts only when its CreationDate is at/after launch, so a reused pid
  # from before the launch is never counted (and neither is its subtree).
  $byParent = @{}
  foreach ($p in $Processes) {
    $pp = [int]$p.ParentProcessId
    if (-not $byParent.ContainsKey($pp)) { $byParent[$pp] = @() }
    $byParent[$pp] = @($byParent[$pp]) + $p
  }
  $root = @($Processes | Where-Object { [int]$_.ProcessId -eq $RootId }) | Select-Object -First 1
  if (-not $root) { return @() }
  $ids = @($RootId)
  $queue = [System.Collections.Generic.List[object]]::new()
  $queue.Add($root)
  while ($queue.Count -gt 0) {
    $current = $queue[0]
    $queue.RemoveAt(0)
    $children = @()
    if ($byParent.ContainsKey([int]$current.ProcessId)) {
      $children = @($byParent[[int]$current.ProcessId] | Sort-Object { [int]$_.ProcessId })
    }
    foreach ($child in $children) {
      if ([datetime]$child.CreationDate -ge $LaunchTime) {
        $ids += [int]$child.ProcessId
        $queue.Add($child)
      }
    }
  }
  return $ids
}

function Test-NexusWindowTitle {
  param([AllowNull()][AllowEmptyString()][string]$Title)
  return ($Title -like "*Nexus AI*")
}

function Get-NexusWindowProcess {
  param([object[]]$Processes)
  return @($Processes | Where-Object { Test-NexusWindowTitle $_.MainWindowTitle })
}

function New-TauriChildEnv {
  param([string]$ProfileDir, [hashtable]$BaseEnv)
  $overrides = [ordered]@{
    NEXUS_USER_DATA = $ProfileDir
    APPDATA         = Join-Path $ProfileDir "appdata"
    LOCALAPPDATA    = Join-Path $ProfileDir "localappdata"
  }
  $envOut = [ordered]@{}
  if ($BaseEnv) {
    foreach ($key in @($BaseEnv.Keys)) {
      $lower = ([string]$key).ToLowerInvariant()
      $skip = $false
      foreach ($ok in @($overrides.Keys)) {
        if ($lower -eq ([string]$ok).ToLowerInvariant()) { $skip = $true }
      }
      # A measurement must never enable CDP, even if the parent env asks for it.
      if ($lower -eq "webview2_additional_browser_arguments") { $skip = $true }
      if (-not $skip) { $envOut[[string]$key] = [string]$BaseEnv[$key] }
    }
  }
  foreach ($key in @($overrides.Keys)) { $envOut[[string]$key] = [string]$overrides[$key] }
  if (-not $envOut.Contains("PATH") -and $env:PATH) { $envOut["PATH"] = $env:PATH }
  return $envOut
}

function Get-TreeWorkingSetMb {
  param([object[]]$Processes, [int[]]$Ids)
  # Accept both CIM fixtures (.ProcessId) and live Get-Process objects (.Id).
  $selected = @($Processes | Where-Object {
    $pidValue = $_.ProcessId
    if ($null -eq $pidValue) { $pidValue = $_.Id }
    $Ids -contains [int]$pidValue
  })
  if ($selected.Count -eq 0) { return 0 }
  $sum = ($selected | Measure-Object WorkingSet64 -Sum).Sum
  if (-not $sum) { return 0 }
  return [math]::Round($sum / 1MB, 1)
}

function Get-MeasuredProcessCounts {
  param([object[]]$Processes)
  $counts = [ordered]@{}
  foreach ($p in $Processes) {
    $name = [string]$p.ProcessName
    if (-not $name) { $name = [string]$p.Name }
    if (-not $name) { continue }
    if (-not $counts.Contains($name)) { $counts[$name] = 0 }
    $counts[$name]++
  }
  return $counts
}

function Get-GatewayMode {
  param([string]$Shell, [AllowNull()][AllowEmptyString()][string]$ProjectFolder)
  # In-app gateway mode only when Tauri is launched with a project folder.
  # Anything else (Electron, or Tauri without the folder) is external, which
  # keeps the pre-existing probe-before-launch behaviour exactly as before.
  if ($Shell -eq "Tauri" -and -not [string]::IsNullOrWhiteSpace($ProjectFolder)) { return "in-app" }
  return "external"
}

function Resolve-ProjectFolderPath {
  param([AllowNull()][AllowEmptyString()][string]$Path)
  if ([string]::IsNullOrWhiteSpace($Path)) { return $Path }
  $candidate = $Path
  if (-not [System.IO.Path]::IsPathRooted($candidate)) {
    $candidate = Join-Path (Get-Location).Path $candidate
  }
  $normalized = [System.IO.Path]::GetFullPath($candidate)
  $root = [System.IO.Path]::GetPathRoot($normalized)
  if ($normalized.Length -gt $root.Length) { $normalized = $normalized.TrimEnd('\', '/') }
  return $normalized
}

function New-TauriSettingsJson {
  param([Parameter(Mandatory = $true)][string]$ProjectFolder)
  return ([ordered]@{ projectFolder = $ProjectFolder } | ConvertTo-Json -Depth 2)
}

function Test-GatewayPortBusy {
  param(
    [int]$Port = 8005,
    [string[]]$Addresses = @("127.0.0.1", "::1"),
    [scriptblock]$IsListening,
    [scriptblock]$GetListeners
  )
  if (-not $IsListening) {
    # Enumeration branch (the default, or an injected -GetListeners seam in
    # tests). Fail closed: if the listeners cannot be enumerated we cannot
    # know the port is free, so throw instead of reporting "not busy".
    try {
      if ($GetListeners) {
        $endpoints = @(& $GetListeners $Port)
      } else {
        $endpoints = @([System.Net.NetworkInformation.IPGlobalProperties]::GetIPGlobalProperties().GetActiveTcpListeners())
      }
    } catch {
      $reason = (($_.Exception.Message -split "\r?\n")[0]).Trim()
      if ([string]::IsNullOrWhiteSpace($reason)) { $reason = "$_" }
      throw "Cannot determine whether port $Port is free: $reason"
    }
    $wantedAddresses = @($Addresses) + @("0.0.0.0", "::")
    foreach ($endpoint in $endpoints) {
      if ($null -eq $endpoint) { continue }
      if (-not $endpoint.PSObject.Properties["Port"] -or -not $endpoint.PSObject.Properties["Address"]) { continue }
      if ([int]$endpoint.Port -eq $Port -and ($wantedAddresses -contains [string]$endpoint.Address)) { return $true }
    }
    return $false
  }
  foreach ($addr in $Addresses) {
    if ([bool](& $IsListening $addr $Port)) { return $true }
  }
  return $false
}

function Wait-GatewayReady {
  param(
    [Parameter(Mandatory = $true)][string]$Url,
    [scriptblock]$Fetch,
    [double]$TimeoutSeconds = 30,
    [int]$IntervalMs = 250
  )
  $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
  $lastError = "no attempt made"
  $attempts = 0
  while ($true) {
    # Deadline-aware: never start an attempt past the deadline, and cap each
    # attempt's fetch timeout at min(5 s, remaining time).
    $remainingSeconds = ($deadline - (Get-Date)).TotalSeconds
    if ($remainingSeconds -le 0) {
      throw "Gateway $Url did not return 200 within $TimeoutSeconds s after $attempts attempt(s); last error: $lastError"
    }
    $attemptTimeoutSeconds = [math]::Min(5.0, $remainingSeconds)
    $attempts++
    try {
      if ($Fetch) {
        $result = & $Fetch $Url $attemptTimeoutSeconds
      } else {
        $probeClient = [System.Net.Http.HttpClient]::new()
        try {
          $probeClient.Timeout = [TimeSpan]::FromSeconds($attemptTimeoutSeconds)
          $result = [int]$probeClient.GetAsync($Url).GetAwaiter().GetResult().StatusCode
        } finally { $probeClient.Dispose() }
      }
      $status = $null
      if ($null -eq $result) {
        $lastError = "empty response"
      } elseif ($result.PSObject.Properties["StatusCode"]) {
        $status = [int]$result.StatusCode
        $lastError = "HTTP $status"
      } else {
        $status = [int]$result
        $lastError = "HTTP $status"
      }
      if ($status -eq 200) { return $true }
    } catch {
      $lastError = $_.Exception.Message
      if ([string]::IsNullOrWhiteSpace($lastError)) { $lastError = "$_" }
    }
    $remainingMs = [int][math]::Ceiling(($deadline - (Get-Date)).TotalMilliseconds)
    if ($remainingMs -le 0) {
      throw "Gateway $Url did not return 200 within $TimeoutSeconds s after $attempts attempt(s); last error: $lastError"
    }
    Start-Sleep -Milliseconds ([math]::Min($IntervalMs, [math]::Max(1, $remainingMs)))
  }
}

function Assert-GatewayListenerOwned {
  param(
    [int]$Port = 8005,
    [int[]]$Pids = @(),
    [scriptblock]$GetConnections
  )
  # Fail closed: if the listening connections cannot be queried, throw
  # instead of assuming the in-app gateway is the process answering.
  try {
    if ($GetConnections) {
      $connections = @(& $GetConnections $Port)
    } else {
      try {
        $connections = @(Get-NetTCPConnection -State Listen -LocalPort $Port -ErrorAction Stop)
      } catch {
        # Get-NetTCPConnection throws when nothing matches; that is a plain
        # "no listener" (handled below), not a query failure.
        if ($_.Exception.Message -match "No matching") { $connections = @() } else { throw }
      }
    }
  } catch {
    $reason = (($_.Exception.Message -split "\r?\n")[0]).Trim()
    if ([string]::IsNullOrWhiteSpace($reason)) { $reason = "$_" }
    throw "Cannot determine who listens on port ${Port}: $reason"
  }
  $matchedOwners = @()
  foreach ($conn in @($connections)) {
    if ($null -eq $conn) { continue }
    $localAddress = $null
    if ($conn.PSObject.Properties["LocalAddress"]) { $localAddress = [string]$conn.LocalAddress }
    if ($localAddress -and @("127.0.0.1", "::1") -notcontains $localAddress) { continue }
    $owner = $null
    foreach ($prop in @("OwningProcess", "OwningProcessId", "ProcessId", "Id", "Pid")) {
      if ($conn.PSObject.Properties[$prop] -and $null -ne $conn.$prop) {
        try { $owner = [int]$conn.$prop } catch { $owner = $null }
        break
      }
    }
    if ($null -ne $owner) { $matchedOwners += $owner } else { $matchedOwners += -1 }
  }
  if ($matchedOwners.Count -eq 0) { throw "No listener on port $Port for 127.0.0.1/::1" }
  foreach ($ownerPid in $matchedOwners) {
    if (@($Pids) -contains $ownerPid) { return $true }
  }
  throw "Port $Port is answered by a process that this run did not launch"
}

# Main body. Skipped when dot-sourced (rust/stage1/measure.test.ps1 uses
# only the pure helpers above).
if ($MyInvocation.InvocationName -ne '.') {

# Docker cost: the Linux VM plus Docker Desktop's own Windows processes.
$vmNames = @("vmmemWSL", "vmmem")
$dockerNames = $vmNames + @("Docker Desktop", "com.docker.backend", "com.docker.build", "com.docker.dev-envs")
$names = @(docker ps --filter "label=com.docker.compose.project=$Project" --format "{{.Names}}")
if ($LASTEXITCODE -ne 0) { throw "docker ps failed; is Docker Desktop running?" }

if ($Phase -eq "idle") {
  if ($names.Count -gt 0) { throw "Phase idle needs no running $Project containers; found $($names.Count). Stop them first." }
  [ordered]@{
    phase        = "idle"
    dockerIdleMb = Get-WorkingSetMb $dockerNames
    vmmemWslMb   = Get-WorkingSetMb $vmNames
    freeMbIdle   = Get-FreeMb
    notes        = [ordered]@{ measuredAt = (Get-Date).ToString("s"); containerCount = 0; shell = $Shell }
  } | ConvertTo-Json -Depth 4
  return
}

if (-not $App -or -not $Gateway) { throw "Phase running needs -App and -Gateway" }
if (-not (Test-Path -LiteralPath $App)) { throw "App not found: $App" }
$gatewayMode = Get-GatewayMode -Shell $Shell -ProjectFolder $ProjectFolder
$inAppGateway = $gatewayMode -eq "in-app"
if ($inAppGateway) {
  $ProjectFolder = Resolve-ProjectFolderPath -Path $ProjectFolder
  if (-not (Test-Path -LiteralPath $ProjectFolder -PathType Container)) { throw "The project folder does not exist or is not a directory" }
  if (Test-GatewayPortBusy -Port 8005) { throw "Something already listens on 127.0.0.1:8005 or [::1]:8005; the in-app gateway launched with the app must own port 8005 - close whatever is using it first" }
}
$exeBytes = (Get-Item -LiteralPath $App).Length
$profileLabel = if ($Shell -eq "Tauri") { "fresh temp" } else { "existing app user data" }
$tauriProfile = $null
$projectFolderSeeded = $false
$tauriProfileRemoved = $null
$launchedPid = $null
$tauriProcess = $null
$tauriDescIds = @()
$tauriLaunchTimeForTree = $null
$launcherDir = Split-Path -Parent (Resolve-Path -LiteralPath $App).Path
if ([System.IO.Path]::GetPathRoot($launcherDir).TrimEnd('\') -eq $launcherDir.TrimEnd('\')) {
  throw "App must not be in a drive root ($launcherDir); move it into a folder"
}
if ($names.Count -ne $ExpectedContainers) { throw "Expected $ExpectedContainers running $Project containers; found $($names.Count)" }

$dockerRunningMb = Get-WorkingSetMb $dockerNames
$vmmemWslMb = Get-WorkingSetMb $vmNames

# Container memory for the compose project.
$stats = docker stats --no-stream --format "{{.Name}}|{{.MemUsage}}" @names
$containersMb = 0.0
foreach ($line in $stats) { $containersMb += ConvertTo-Mb (($line -split "\|", 2)[1]) }
$containersMb = [math]::Round($containersMb, 1)

# Gateway latency: 30 anonymous GETs of /api on one keep-alive connection.
# External mode probes here, before launch, as before. In in-app mode the
# gateway does not exist until the app starts, so the same probe is deferred
# to after launch (see the Tauri branch below, after the RAM readings).
$gatewayMedianMs = $null
$gatewayP90Ms = $null
if (-not $inAppGateway) {
  $client = [System.Net.Http.HttpClient]::new()
  try {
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
  } finally { $client.Dispose() }
  $gatewayMedianMs = [math]::Round((Get-Percentile $times 50), 1)
  $gatewayP90Ms = [math]::Round((Get-Percentile $times 90), 1)
}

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

# App: launch, time to window, settle, measure, close.
# The electron-builder portable exe unpacks to a NEW %TEMP%\ns*.tmp\7z-out on every launch
# and runs "Nexus AI.exe" from there; NSIS deletes it when the launcher exits normally.
$appName = [System.IO.Path]::GetFileNameWithoutExtension($App)
if ($Shell -eq "Tauri") {
  if (Get-Process -Name "nexus-ai-desktop" -ErrorAction SilentlyContinue) { throw "Nexus Tauri is already running; close it first" }
} elseif (Get-Process -Name $appName, "Nexus AI" -ErrorAction SilentlyContinue) {
  throw "Nexus is already running; close it first"
}

# Cold-start evidence, gathered before launch.
$now = Get-Date
$uptimeSeconds = [math]::Round(($now - (Get-CimInstance Win32_OperatingSystem).LastBootUpTime).TotalSeconds, 0)
$stampDir = Join-Path $env:LOCALAPPDATA "nexus-measure"
$stampFile = Join-Path $stampDir "last-app-launch.txt"
$secondsSinceLastMeasureLaunch = $null
if (Test-Path -LiteralPath $stampFile) {
  $last = [datetime]::Parse((Get-Content -LiteralPath $stampFile -Raw).Trim(), [Globalization.CultureInfo]::InvariantCulture, [Globalization.DateTimeStyles]::RoundtripKind)
  $secondsSinceLastMeasureLaunch = [math]::Round(($now.ToUniversalTime() - $last.ToUniversalTime()).TotalSeconds, 0)
}
$secondsSinceAppUserDataWrite = $null
if ($Shell -eq "Tauri") {
  # Fresh temp profile: no prior user-data write exists by construction.
  $tauriProfile = Join-Path ([System.IO.Path]::GetTempPath()) ("nexus-tauri-measure-" + [guid]::NewGuid().ToString("N"))
  $null = New-Item -ItemType Directory -Force -Path (Join-Path $tauriProfile "appdata")
  $null = New-Item -ItemType Directory -Force -Path (Join-Path $tauriProfile "localappdata")
  if ($inAppGateway) {
    # Seed the fresh profile so the in-app gateway is configured with a
    # project folder. A path is not a secret, but it is never echoed into
    # the measurement output.
    $settingsJson = New-TauriSettingsJson -ProjectFolder $ProjectFolder
    Set-Content -LiteralPath (Join-Path $tauriProfile "settings.json") -Value $settingsJson -Encoding UTF8 -NoNewline
    $projectFolderSeeded = $true
  }
} else {
  $userDataDir = @("nexus-ai-desktop", "Nexus AI") | ForEach-Object { Join-Path $env:APPDATA $_ } |
    Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
  if ($userDataDir) {
    $newest = Get-ChildItem -LiteralPath $userDataDir -Recurse -Force -ErrorAction SilentlyContinue |
      Sort-Object LastWriteTime -Descending | Select-Object -First 1
    if ($newest) { $secondsSinceAppUserDataWrite = [math]::Round(($now - $newest.LastWriteTime).TotalSeconds, 0) }
  }
}
$coldStart = Test-ColdStart $uptimeSeconds $secondsSinceLastMeasureLaunch $secondsSinceAppUserDataWrite

# Leftover unpack copies from launchers that were killed before NSIS could clean up.
$nsBefore = @(Get-ChildItem $env:TEMP -Directory -Filter "ns*.tmp" -ErrorAction SilentlyContinue | ForEach-Object FullName)
$staleUnpackDirsBefore = @($nsBefore | Where-Object { Test-Path -LiteralPath (Join-Path $_ "7z-out") }).Count
$before = @(Get-Process | ForEach-Object Id)
$launcher = $null
$unpackDir = $null
$appProcs = @()
try {
  $null = New-Item -ItemType Directory -Force -Path $stampDir
  Set-Content -LiteralPath $stampFile -Value ((Get-Date).ToUniversalTime().ToString("o")) -NoNewline
  $sw = [System.Diagnostics.Stopwatch]::StartNew()
  if ($Shell -eq "Tauri") {
    # Direct launch, no CDP, per-child env via ProcessStartInfo (Start-Process
    # cannot set per-child environment). Fresh temp profile in
    # $tauriProfile (NEXUS_USER_DATA + APPDATA/LOCALAPPDATA inside it).
    $baseEnv = @{}
    Get-ChildItem Env: | ForEach-Object { $baseEnv[$_.Name] = $_.Value }
    $childEnv = New-TauriChildEnv -ProfileDir $tauriProfile -BaseEnv $baseEnv
    $psi = [System.Diagnostics.ProcessStartInfo]::new()
    $psi.FileName = (Resolve-Path -LiteralPath $App).Path
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $false
    $psi.WorkingDirectory = Split-Path -Parent $psi.FileName
    foreach ($existingKey in @($psi.EnvironmentVariables.Keys)) {
      if (@("nexus_user_data", "appdata", "localappdata", "webview2_additional_browser_arguments") -contains ([string]$existingKey).ToLowerInvariant()) {
        $psi.EnvironmentVariables.Remove([string]$existingKey)
      }
    }
    foreach ($key in @($childEnv.Keys)) { $psi.EnvironmentVariables[[string]$key] = [string]$childEnv[$key] }
    $launchTime = Get-Date
    # Launch time minus 2 s is an intentional clock-granularity tolerance for CreationDate checks.
    $tauriLaunchTimeForTree = $launchTime.AddSeconds(-2)
    if ($inAppGateway -and (Test-GatewayPortBusy -Port 8005)) {
      # Re-check immediately before launch (after container stats and the
      # Ollama warm-up): port 8005 must still be free for the in-app gateway.
      # Throwing here still runs the finally cleanup of the temp profile.
      throw "Something already listens on 127.0.0.1:8005 or [::1]:8005; the in-app gateway launched with the app must own port 8005 - close whatever is using it first"
    }
    $tauriProcess = [System.Diagnostics.Process]::Start($psi)
    $launchedPid = $tauriProcess.Id
    $appStartSeconds = $null
    while ($sw.Elapsed.TotalSeconds -lt $StartTimeoutSeconds) {
      $shownProc = Get-Process -Id $launchedPid -ErrorAction SilentlyContinue |
        Where-Object { $_.MainWindowHandle -ne 0 -and (Test-NexusWindowTitle $_.MainWindowTitle) } |
        Select-Object -First 1
      if ($shownProc) { $appStartSeconds = [math]::Round($sw.Elapsed.TotalSeconds, 2); break }
      Start-Sleep -Milliseconds 100
    }
    if ($null -eq $appStartSeconds) { throw "App window did not appear within $StartTimeoutSeconds s" }
    Start-Sleep -Seconds $SettleSeconds
    $cimProcs = @(Get-CimInstance Win32_Process | Select-Object ProcessId, ParentProcessId, CreationDate, Name)
    $tauriDescIds = @(Get-DescendantIds -RootId $launchedPid -Processes $cimProcs -LaunchTime $tauriLaunchTimeForTree)
    if ($tauriDescIds.Count -eq 0) { throw "Tauri process tree not found for launched pid $launchedPid" }
    $appProcs = @(Get-Process -Id $tauriDescIds -ErrorAction SilentlyContinue)
    $appWorkingSetMb = Get-TreeWorkingSetMb -Processes $appProcs -Ids $tauriDescIds
    $freeMbAllRunning = Get-FreeMb
    if ($inAppGateway) {
      # In-app gateway: it only exists now that the app is up. Poll until it
      # answers 200, then run the same warm-up + measured GETs as the
      # external probe above. This is deliberately after the working-set
      # and free-RAM readings so the probe load cannot distort them.
      $url = ($Gateway.TrimEnd("/")) + "/api"
      $fetchGateway = {
        param($u, $timeoutSeconds)
        $effectiveTimeoutSeconds = 5.0
        if ($null -ne $timeoutSeconds) { $effectiveTimeoutSeconds = [math]::Min(5.0, [double]$timeoutSeconds) }
        $probeClient = [System.Net.Http.HttpClient]::new()
        try {
          $probeClient.Timeout = [TimeSpan]::FromSeconds($effectiveTimeoutSeconds)
          $probeResp = $probeClient.GetAsync($u).GetAwaiter().GetResult()
          return [int]$probeResp.StatusCode
        } finally { $probeClient.Dispose() }
      }
      $null = Wait-GatewayReady -Url $url -Fetch $fetchGateway -TimeoutSeconds 30 -IntervalMs 250
      # Before any timed GETs, prove the process answering on the gateway
      # port is this run's app (launched pid or a captured descendant), not
      # a foreign listener that grabbed 8005 during startup.
      $gatewayPort = 8005
      try {
        $parsedGateway = [System.Uri]$Gateway
        if ($parsedGateway.Port -gt 0) { $gatewayPort = $parsedGateway.Port }
      } catch { $gatewayPort = 8005 }
      $null = Assert-GatewayListenerOwned -Port $gatewayPort -Pids (@($launchedPid) + @($tauriDescIds))
      $client = [System.Net.Http.HttpClient]::new()
      try {
        $client.Timeout = [TimeSpan]::FromSeconds(10)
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
      } finally { $client.Dispose() }
      $gatewayMedianMs = [math]::Round((Get-Percentile $times 50), 1)
      $gatewayP90Ms = [math]::Round((Get-Percentile $times 90), 1)
    }
  } else {
    # Electron isolation limit: private TEMP redirects only the portable unpack;
    # user data comes from the real profile (RoamingAppData known folder ignores
    # APPDATA). Future isolated readings: sacrificial user/VM, snapshot-restore
    # with hashing, or --user-data-dir for RAM-only. See RESULTS.md.
    $launcher = Start-Process -FilePath $App -PassThru
    $appStartSeconds = $null
    $shown = $null
    while ($sw.Elapsed.TotalSeconds -lt $StartTimeoutSeconds) {
      $shown = Get-Process | Where-Object {
        $before -notcontains $_.Id -and $_.MainWindowHandle -ne 0 -and $_.MainWindowTitle -like "*Nexus*"
      } | Select-Object -First 1
      if ($shown) { $appStartSeconds = [math]::Round($sw.Elapsed.TotalSeconds, 2); break }
      Start-Sleep -Milliseconds 100
    }
    if ($null -eq $appStartSeconds) { throw "App window did not appear within $StartTimeoutSeconds s" }
    if ($shown.Path) { $unpackDir = Split-Path -Parent $shown.Path }
    Start-Sleep -Seconds $SettleSeconds
    $appProcs = @(Get-Process | Where-Object { $before -notcontains $_.Id -and (Test-Under $_.Path @($launcherDir, $unpackDir)) })
    $appWorkingSetMb = [math]::Round((($appProcs | Measure-Object WorkingSet64 -Sum).Sum) / 1MB, 1)

    # Free RAM with stack, app and model all loaded.
    $freeMbAllRunning = Get-FreeMb
  }
} finally {
  if ($Shell -eq "Tauri") {
    # Close only this run's window, wait for exit, then stop only the
    # launched PID tree captured above (plus a fresh walk with the same
    # launch stamp). Unrelated processes are never touched.
    if ($launchedPid) {
      $selfProc = Get-Process -Id $launchedPid -ErrorAction SilentlyContinue
      if ($selfProc -and $selfProc.MainWindowHandle -ne 0) { $null = $selfProc.CloseMainWindow() }
    }
    if ($tauriProcess) { try { $null = $tauriProcess.WaitForExit(15000) } catch {} }
    $stopIds = @($tauriDescIds)
    if ($launchedPid -and $stopIds -notcontains $launchedPid) { $stopIds = @($launchedPid) + $stopIds }
    try {
      if ($launchedPid -and $tauriLaunchTimeForTree) {
        $cimAgain = @(Get-CimInstance Win32_Process | Select-Object ProcessId, ParentProcessId, CreationDate, Name)
        foreach ($freshId in @(Get-DescendantIds -RootId $launchedPid -Processes $cimAgain -LaunchTime $tauriLaunchTimeForTree)) {
          if ($stopIds -notcontains $freshId) { $stopIds += $freshId }
        }
      }
    } catch {}
    foreach ($stopId in $stopIds) { Stop-Process -Id $stopId -Force -ErrorAction SilentlyContinue }
    if ($tauriProfile -and (Test-Path -LiteralPath $tauriProfile)) {
      for ($attempt = 1; $attempt -le 5; $attempt++) {
        try { Remove-Item -LiteralPath $tauriProfile -Recurse -Force -ErrorAction Stop } catch {}
        if (-not (Test-Path -LiteralPath $tauriProfile)) { break }
        Start-Sleep -Milliseconds 500
      }
    }
    if ($tauriProfile) { $tauriProfileRemoved = -not (Test-Path -LiteralPath $tauriProfile) }
  } else {
    # Close the app window, let the launcher exit on its own (so NSIS removes its unpack
    # folder), then force-stop whatever is left.
    foreach ($p in $appProcs) { if ($p.MainWindowHandle -ne 0) { $null = $p.CloseMainWindow() } }
    if ($launcher) { $null = $launcher.WaitForExit(10000) }
    $nsNew = @(Get-ChildItem $env:TEMP -Directory -Filter "ns*.tmp" -ErrorAction SilentlyContinue |
      ForEach-Object FullName | Where-Object { $nsBefore -notcontains $_ })
    Get-Process | Where-Object { $before -notcontains $_.Id -and (Test-Under $_.Path (@($launcherDir, $unpackDir) + $nsNew)) } |
      Stop-Process -Force -ErrorAction SilentlyContinue
    if ($launcher -and -not $launcher.HasExited) { $launcher | Stop-Process -Force -ErrorAction SilentlyContinue }
  }
}

$measuredProcesses = [ordered]@{}
if ($appProcs -and $appProcs.Count -gt 0) { $measuredProcesses = Get-MeasuredProcessCounts -Processes $appProcs }

$notes = [ordered]@{
  measuredAt                  = (Get-Date).ToString("s")
  containerCount              = $names.Count
  appProcessCount             = $appProcs.Count
  coldStart                     = $coldStart
  uptimeSeconds                 = $uptimeSeconds
  secondsSinceLastMeasureLaunch = $secondsSinceLastMeasureLaunch
  secondsSinceAppUserDataWrite  = $secondsSinceAppUserDataWrite
  staleUnpackDirsBefore         = $staleUnpackDirsBefore
  gatewayRequests             = $Requests
  gatewayConnection           = "one keep-alive connection, 1 uncounted warm-up"
  gatewayMode                 = $gatewayMode
  ollamaEvalTokens            = $run.eval_count
  ollamaTokensPerSecond       = if ($run.eval_duration) { [math]::Round($run.eval_count / ($run.eval_duration / 1e9), 1) } else { $null }
  ollamaLoadSeconds           = [math]::Round($run.load_duration / 1e9, 2)
  shell                       = $Shell
  exeBytes                    = $exeBytes
  measuredProcesses           = $measuredProcesses
  profile                     = $profileLabel
  profileRemoved              = $tauriProfileRemoved
}
if ($projectFolderSeeded) { $notes["projectFolderSeeded"] = $true }

[ordered]@{
  phase             = "running"
  dockerRunningMb   = $dockerRunningMb
  vmmemWslMb        = $vmmemWslMb
  containersMb      = $containersMb
  appWorkingSetMb   = $appWorkingSetMb
  appStartSeconds   = $appStartSeconds
  gatewayMedianMs   = $gatewayMedianMs
  gatewayP90Ms      = $gatewayP90Ms
  ollamaWarmSeconds = $ollamaWarmSeconds
  freeMbAllRunning  = $freeMbAllRunning
  notes             = $notes
} | ConvertTo-Json -Depth 4

} # end main-body guard ($MyInvocation.InvocationName -ne '.')
