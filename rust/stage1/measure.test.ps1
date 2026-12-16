# Pure-function tests for the Tauri branch of rust/stage0/measure.ps1.
# Dot-sourcing must define the helpers without running a measurement.
$ErrorActionPreference = "Stop"

$measure = Join-Path $PSScriptRoot "..\stage0\measure.ps1"
. $measure

function Assert-True($Condition, $Label) {
  if (-not $Condition) { throw "FAILED: $Label" }
  Write-Host "PASS  $Label"
}

$launch = [datetime]"2026-12-14T10:00:00"
# Launcher (100), WebView2 child (101) and grandchild (102); unrelated
# browser (200), NSIS launcher (300), a reused pid with an older
# CreationDate (104) and its would-be child (105).
$procs = @(
  [pscustomobject]@{ ProcessId = 100; ParentProcessId = 1;   CreationDate = $launch;                Name = "nexus-ai-desktop.exe";  MainWindowTitle = "Nexus AI"; WorkingSet64 = 10MB }
  [pscustomobject]@{ ProcessId = 101; ParentProcessId = 100; CreationDate = $launch.AddSeconds(1);  Name = "msedgewebview2.exe";    MainWindowTitle = "";           WorkingSet64 = 20MB }
  [pscustomobject]@{ ProcessId = 102; ParentProcessId = 101; CreationDate = $launch.AddSeconds(2);  Name = "msedgewebview2.exe";    MainWindowTitle = "";           WorkingSet64 = 30MB }
  [pscustomobject]@{ ProcessId = 200; ParentProcessId = 1;   CreationDate = $launch.AddSeconds(1);  Name = "chrome.exe";            MainWindowTitle = "Other";      WorkingSet64 = 999MB }
  [pscustomobject]@{ ProcessId = 300; ParentProcessId = 1;   CreationDate = $launch.AddSeconds(1);  Name = "Nexus.AI.1.0.1.exe";    MainWindowTitle = "Nexus AI";   WorkingSet64 = 888MB }
  [pscustomobject]@{ ProcessId = 104; ParentProcessId = 100; CreationDate = $launch.AddHours(-1);   Name = "msedgewebview2.exe";    MainWindowTitle = "";           WorkingSet64 = 777MB }
  [pscustomobject]@{ ProcessId = 105; ParentProcessId = 104; CreationDate = $launch.AddSeconds(3);  Name = "msedgewebview2.exe";    MainWindowTitle = "";           WorkingSet64 = 666MB }
)

$ids = @(Get-DescendantIds -RootId 100 -Processes $procs -LaunchTime $launch)
if (($ids -join ',') -ne '100,101,102') { throw 'wrong tree' }
Write-Host "PASS  descendant tree is exactly 100,101,102 (reused/old pid excluded)"

Assert-True (Test-NexusWindowTitle "Nexus AI") "window title 'Nexus AI' matches"
Assert-True (-not (Test-NexusWindowTitle "Other")) "window title 'Other' rejected"
Assert-True (-not (Test-NexusWindowTitle "")) "empty window title rejected"
Assert-True (-not (Test-NexusWindowTitle "Nexus")) "window title 'Nexus' without AI rejected"

$windowProcs = @(Get-NexusWindowProcess -Processes $procs)
Assert-True ((($windowProcs | ForEach-Object ProcessId) -join ',') -eq '100,300') "window filter over fixture finds titled processes"

$profile = Join-Path ([System.IO.Path]::GetTempPath()) "nexus-measure-test-profile"
$env = New-TauriChildEnv -ProfileDir $profile -BaseEnv @{
  PATH          = "C:\Windows\system32;C:\tools"
  APPDATA       = "C:\Users\real\AppData\Roaming"
  LOCALAPPDATA  = "C:\Users\real\AppData\Local"
  SystemRoot    = "C:\Windows"
  WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = "--remote-debugging-port=9999"
}
Assert-True ($env["NEXUS_USER_DATA"] -eq $profile) "env NEXUS_USER_DATA is the profile"
Assert-True ($env["APPDATA"] -eq (Join-Path $profile "appdata")) "env APPDATA inside profile"
Assert-True ($env["LOCALAPPDATA"] -eq (Join-Path $profile "localappdata")) "env LOCALAPPDATA inside profile"
Assert-True ($env["PATH"] -eq "C:\Windows\system32;C:\tools") "env PATH preserved"
Assert-True ($env["SystemRoot"] -eq "C:\Windows") "env unrelated keys preserved"
Assert-True ((@($env.Keys | Where-Object { $_.ToLowerInvariant() -eq "appdata" }).Count) -eq 1) "env has exactly one APPDATA key"
Assert-True ((@($env.Keys | Where-Object { $_.ToLowerInvariant() -eq "webview2_additional_browser_arguments" }).Count) -eq 0) "env strips inherited WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS (no CDP in measurements)"

$treeMb = Get-TreeWorkingSetMb -Processes $procs -Ids $ids
Assert-True ($treeMb -eq 60) "tree working set is 60 MB (fixture), got $treeMb"

# Real Get-Process objects expose .Id (CIM objects expose .ProcessId); the
# summer must accept both or a live Tauri tree would measure 0 MB.
$idStyle = @(
  [pscustomobject]@{ Id = 11; ProcessName = "nexus-ai-desktop"; WorkingSet64 = 5MB }
  [pscustomobject]@{ Id = 12; ProcessName = "msedgewebview2";   WorkingSet64 = 7MB }
)
Assert-True ((Get-TreeWorkingSetMb -Processes $idStyle -Ids @(11, 12)) -eq 12) "tree working set accepts Get-Process .Id objects"

$counts = Get-MeasuredProcessCounts -Processes @($procs | Where-Object { $ids -contains $_.ProcessId })
Assert-True ($counts["nexus-ai-desktop.exe"] -eq 1) "measured counts: app x1"
Assert-True ($counts["msedgewebview2.exe"] -eq 2) "measured counts: webview2 x2"

# --- Stage 2 Task 5: in-app gateway mode helpers ---------------------------
$folderWithSpaces = 'C:\Users\test user\My Projects\Nexus AI\data folder'
$settingsJson = New-TauriSettingsJson -ProjectFolder $folderWithSpaces
$settingsParsed = $settingsJson | ConvertFrom-Json
Assert-True ($settingsParsed.projectFolder -eq $folderWithSpaces) "settings JSON round-trips path with spaces/backslashes exactly"
Assert-True ((@($settingsParsed.PSObject.Properties.Name) -join ',') -eq 'projectFolder') "settings JSON has only projectFolder"

Assert-True ((Get-GatewayMode -Shell "Tauri" -ProjectFolder $folderWithSpaces) -eq "in-app") "Tauri + ProjectFolder selects in-app gateway mode"
Assert-True ((Get-GatewayMode -Shell "Electron" -ProjectFolder $folderWithSpaces) -eq "external") "Electron + ProjectFolder stays external (backward compatible)"
Assert-True ((Get-GatewayMode -Shell "Tauri" -ProjectFolder "") -eq "external") "Tauri + empty ProjectFolder stays external"
Assert-True ((Get-GatewayMode -Shell "Tauri") -eq "external") "Tauri without ProjectFolder stays external"
Assert-True ((Get-GatewayMode -Shell "Electron") -eq "external") "Electron default stays external"

Assert-True (Test-GatewayPortBusy -Port 8005 -IsListening { param($addr, $port) $addr -eq "127.0.0.1" -and $port -eq 8005 }) "port busy when 127.0.0.1:8005 listens"
Assert-True (Test-GatewayPortBusy -Port 8005 -IsListening { param($addr, $port) $addr -eq "::1" }) "port busy when [::1]:8005 listens"
Assert-True (-not (Test-GatewayPortBusy -Port 8005 -IsListening { param($addr, $port) $false })) "port free when nothing listens"
Assert-True (-not (Test-GatewayPortBusy -Port 9999 -IsListening { param($addr, $port) $port -eq 8005 })) "port busy check honours requested port"

$pollState = @{ count = 0 }
$fetchFlaky = {
  param($u)
  $pollState.count++
  if ($pollState.count -lt 3) { throw "refused (attempt $($pollState.count))" }
  return 200
}.GetNewClosure()
Assert-True (Wait-GatewayReady -Url "http://127.0.0.1:8005/api" -Fetch $fetchFlaky -TimeoutSeconds 5 -IntervalMs 10) "poll succeeds after 2 failures"
Assert-True ($pollState.count -eq 3) "poll attempted exactly 3 times, got $($pollState.count)"

$pollState2 = @{ count = 0 }
$fetchNon200ThenOk = {
  param($u)
  $pollState2.count++
  if ($pollState2.count -lt 3) { return 503 }
  return 200
}.GetNewClosure()
Assert-True (Wait-GatewayReady -Url "http://127.0.0.1:8005/api" -Fetch $fetchNon200ThenOk -TimeoutSeconds 5 -IntervalMs 10) "poll succeeds after non-200 responses"
Assert-True ($pollState2.count -eq 3) "non-200 poll attempted exactly 3 times, got $($pollState2.count)"

$timeoutMessage = $null
try {
  Wait-GatewayReady -Url "http://127.0.0.1:8005/api" -Fetch { param($u) throw "actively refused" } -TimeoutSeconds 0.3 -IntervalMs 10 | Out-Null
} catch { $timeoutMessage = $_.Exception.Message }
Assert-True ($timeoutMessage -match "did not return 200") "poll timeout message says did not return 200: $timeoutMessage"
Assert-True ($timeoutMessage -match "actively refused") "poll timeout preserves last error: $timeoutMessage"
Assert-True ($timeoutMessage -match [regex]::Escape("http://127.0.0.1:8005/api")) "poll timeout names the url: $timeoutMessage"

$statusMessage = $null
try {
  Wait-GatewayReady -Url "http://127.0.0.1:8005/api" -Fetch { param($u) return 503 } -TimeoutSeconds 0.3 -IntervalMs 10 | Out-Null
} catch { $statusMessage = $_.Exception.Message }
Assert-True ($statusMessage -match "503") "poll timeout on non-200 reports the status: $statusMessage"

Write-Host "ALL PASS"
