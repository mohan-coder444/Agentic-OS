# Records the state of a Nexus AI Desktop install on a disposable, signed-out
# Windows x64 machine. Windows PowerShell 5.1, built-ins only. It reads; the one
# thing it writes is a new file, snapshot-<name>.json, beside this script. It runs
# no program found on the machine and sends no credential.
#
#   powershell -NoProfile -ExecutionPolicy Bypass -File .\check-install.ps1 `
#     -Inventory .\release\payload-inventory.json -Snapshot fresh-install `
#     [-ConfigFolder <project folder>] [-CompareWith <earlier snapshot name>]
#
# A result is a record of what was seen, not a pass. CHECKLIST.md says what each
# step expects. "unverified" means the script could not check it.
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$Inventory,
    [Parameter(Mandatory = $true)][ValidatePattern('^[A-Za-z0-9-]{1,40}$')][string]$Snapshot,
    [string]$ConfigFolder,
    [ValidatePattern('^[A-Za-z0-9-]{1,40}$')][string]$CompareWith
)
$ErrorActionPreference = 'Stop'

function Get-Sha256([string]$Path) {
    # Shared access, so that reading never blocks the app or Setup.
    $stream = [System.IO.File]::Open($Path, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read,
        [System.IO.FileShare]'ReadWrite, Delete')
    try {
        $hasher = [System.Security.Cryptography.SHA256]::Create()
        try { ([System.BitConverter]::ToString($hasher.ComputeHash($stream)) -replace '-', '').ToLowerInvariant() }
        finally { $hasher.Dispose() }
    }
    finally { $stream.Dispose() }
}

function Get-FileFacts([string]$Path) {
    try {
        if (-not (Test-Path -LiteralPath $Path)) { return [ordered]@{ state = 'absent' } }
        $item = Get-Item -LiteralPath $Path -Force
        if ($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) { return [ordered]@{ state = 'link' } }
        return [ordered]@{ state = 'present'; size = $item.Length; sha256 = (Get-Sha256 $item.FullName) }
    }
    catch { return [ordered]@{ state = 'unreadable' } }
}

# Every file under a folder with its size and hash. Links are named, never followed.
function Get-Tree([string]$Root) {
    $tree = [ordered]@{ state = 'absent'; entries = @() }
    try {
        if (-not (Test-Path -LiteralPath $Root)) { return $tree }
        $top = Get-Item -LiteralPath $Root -Force
    }
    catch { $tree.state = 'unreadable'; return $tree }
    if ($top.Attributes -band [System.IO.FileAttributes]::ReparsePoint) { $tree.state = 'link'; return $tree }
    $tree.state = 'present'
    $entries = [System.Collections.Generic.List[object]]::new()
    $pending = [System.Collections.Generic.Stack[string]]::new()
    $pending.Push('')
    while ($pending.Count -gt 0) {
        $folder = $pending.Pop()
        $full = if ($folder) { Join-Path $Root $folder } else { $Root }
        try { $children = @(Get-ChildItem -LiteralPath $full -Force) }
        catch { $entries.Add([ordered]@{ path = $folder; kind = 'unreadable' }); continue }
        foreach ($child in $children) {
            $name = if ($folder) { "$folder/$($child.Name)" } else { $child.Name }
            if ($child.Attributes -band [System.IO.FileAttributes]::ReparsePoint) {
                $entries.Add([ordered]@{ path = $name; kind = 'link' })
            }
            elseif ($child.PSIsContainer) { $pending.Push($name) }
            else {
                $facts = Get-FileFacts $child.FullName
                if ($facts.state -eq 'present') {
                    $entries.Add([ordered]@{ path = $name; kind = 'file'; size = $facts.size; sha256 = $facts.sha256 })
                }
                else { $entries.Add([ordered]@{ path = $name; kind = 'unreadable' }) }
            }
        }
    }
    $tree.entries = @($entries.ToArray() | Sort-Object { $_.path })
    return $tree
}

# An installed tree against the payload inventory. uninstall.exe is written by
# Setup and is the one file the inventory does not list.
function Compare-Payload($Tree, $Files) {
    $found = @{}
    $links = @(); $blocked = @()
    foreach ($entry in @($Tree.entries)) {
        $found[$entry.path] = $entry
        if ($entry.kind -eq 'link') { $links += $entry.path }
        if ($entry.kind -eq 'unreadable') { $blocked += $entry.path }
    }
    $matched = 0
    $missing = @(); $changed = @(); $extra = @(); $unverified = @()
    foreach ($file in @($Files)) {
        $entry = $found[$file.path]
        if ($null -eq $entry) {
            $hidden = $Tree.state -eq 'link' -or $Tree.state -eq 'unreadable' -or
                @($blocked | Where-Object { -not $_ -or $file.path.StartsWith("$_/") }).Count -gt 0
            if ($hidden) { $unverified += $file.path } else { $missing += $file.path }
            continue
        }
        $found.Remove($file.path)
        if ($entry.kind -ne 'file') { $unverified += $file.path }
        elseif ($entry.size -eq $file.size -and $entry.sha256 -eq $file.sha256) { $matched += 1 }
        else { $changed += $file.path }
    }
    foreach ($name in @($found.Keys | Sort-Object)) {
        if ($found[$name].kind -eq 'file' -and $name -ne 'uninstall.exe') { $extra += $name }
        if ($found[$name].kind -eq 'unreadable') { $unverified += $name }
    }
    return [ordered]@{ matched = $matched; missing = @($missing); changed = @($changed); extra = @($extra)
        unverified = @($unverified); links = @($links) }
}

# Two records of the same folder. Anything not hashed both times is unverified.
function Compare-Tree($Before, $After) {
    $old = @{}
    foreach ($entry in @($Before.entries)) { $old[$entry.path] = $entry }
    $added = @(); $changed = @(); $unverified = @()
    foreach ($state in @($Before.state, $After.state)) {
        if ($state -ne 'present' -and $state -ne 'absent') { $unverified = @('.') }
    }
    foreach ($entry in @($After.entries)) {
        $prior = $old[$entry.path]
        if ($null -eq $prior) { $added += $entry.path; continue }
        $old.Remove($entry.path)
        if ($entry.kind -ne 'file' -or $prior.kind -ne 'file') { $unverified += $entry.path }
        elseif ($entry.sha256 -ne $prior.sha256) { $changed += $entry.path }
    }
    return [ordered]@{ added = @($added); removed = @($old.Keys | Sort-Object); changed = @($changed)
        unverified = @($unverified) }
}

function Get-Verdict($Difference) {
    if ($Difference.added.Count + $Difference.removed.Count + $Difference.changed.Count) { return 'mismatch' }
    if ($Difference.unverified.Count) { return 'unverified' }
    return 'match'
}

# The configuration files the app reads, by hash. Their text is not copied. A
# folder without the three required settings files proves nothing.
function Get-Configuration([string]$Folder) {
    $record = [ordered]@{ state = 'unverified'; folder = $null; entries = @() }
    if (-not $Folder) { return $record }
    $record.folder = (Get-Item -LiteralPath $Folder -Force).FullName.TrimEnd('\')
    $entries = @()
    foreach ($relative in '.env', 'backend/gateway/.env', 'backend/services/auth/.env',
        'backend/services/auth/serviceAccountKey.json', 'backend/services/agent/.env',
        'backend/services/cookbook/.env') {
        $facts = Get-FileFacts (Join-Path $record.folder $relative)
        if ($facts.state -eq 'present') {
            $entries += [ordered]@{ path = $relative; kind = 'file'; size = $facts.size; sha256 = $facts.sha256 }
        }
        elseif ($facts.state -ne 'absent') { $entries += [ordered]@{ path = $relative; kind = $facts.state } }
    }
    $record.entries = @($entries)
    $required = 'backend/gateway/.env', 'backend/services/auth/.env', 'backend/services/agent/.env'
    $found = @($entries | Where-Object { $_.kind -eq 'file' -and $required -contains $_.path })
    if ($found.Count -eq $required.Count) { $record.state = 'present' }
    return $record
}

# Files are compared only between two records of the same folder.
function Compare-Configuration($Before, $After) {
    if (-not $Before.folder -or -not $After.folder -or $Before.folder -ne $After.folder) {
        return [ordered]@{ added = @(); removed = @(); changed = @(); unverified = @('folder') }
    }
    return Compare-Tree $Before $After
}

function Get-Registration([string]$Key, [string[]]$Names) {
    try {
        if (-not (Test-Path -LiteralPath $Key)) { return [ordered]@{ state = 'absent' } }
        $values = Get-ItemProperty -LiteralPath $Key
    }
    catch { return [ordered]@{ state = 'unreadable' } }
    $found = [ordered]@{ state = 'present' }
    foreach ($name in $Names) {
        if ($values -and $values.PSObject.Properties[$name]) { $found[$name] = $values.PSObject.Properties[$name].Value }
    }
    return $found
}

# Reads a shortcut's target. The shortcut is never saved.
function Get-Shortcut([string]$Path, [string]$Expected) {
    try {
        if (-not (Test-Path -LiteralPath $Path)) { return [ordered]@{ state = 'absent' } }
        $shell = New-Object -ComObject WScript.Shell
        $target = $shell.CreateShortcut($Path).TargetPath
        return [ordered]@{ state = 'present'; target = $target; pointsAtInstall = ($target -eq $Expected) }
    }
    catch { return [ordered]@{ state = 'unreadable' } }
}

function Get-Listeners([int[]]$Ports, [string]$InstallDir) {
    try { $open = @(Get-NetTCPConnection -State Listen -ErrorAction Stop | Where-Object { $Ports -contains $_.LocalPort }) }
    catch { return [ordered]@{ state = 'unverified'; listeners = @() } }
    $listeners = @()
    foreach ($connection in $open) {
        $process = Get-Process -Id $connection.OwningProcess -ErrorAction SilentlyContinue
        $image = if ($process) { $process.Path }
        $owner = if (-not $image) { 'unknown' }
            elseif ($image.StartsWith("$InstallDir\", [System.StringComparison]::OrdinalIgnoreCase)) { 'installed' }
            else { 'other' }
        $name = if ($process) { $process.ProcessName }
        $listeners += [ordered]@{ port = $connection.LocalPort; address = $connection.LocalAddress
            processId = $connection.OwningProcess; process = $name; owner = $owner }
    }
    return [ordered]@{ state = 'read'; listeners = @($listeners) }
}

# Each port on its own. A match needs both loopbacks, held by the installed app only.
function Get-PortChecks($Ports) {
    $result = [ordered]@{}
    foreach ($port in 8001..8007) {
        $rows = @($Ports.listeners | Where-Object { $_.port -eq $port })
        $result["port-$port"] =
            if ($Ports.state -ne 'read') { 'unverified' }
            elseif ($rows.Count -eq 0) { 'absent' }
            elseif (@($rows | Where-Object {
                    $_.owner -eq 'other' -or @('127.0.0.1', '::1') -notcontains $_.address }).Count) { 'mismatch' }
            elseif (@($rows | ForEach-Object { $_.address } | Sort-Object -Unique).Count -lt 2) { 'mismatch' }
            elseif (@($rows | Where-Object { $_.owner -ne 'installed' }).Count) { 'unverified' }
            else { 'match' }
    }
    return $result
}

# One GET without credentials or redirects, and only of the installed agent.
function Get-AgentHealth($Listeners) {
    $own = @($Listeners | Where-Object { $_.port -eq 8003 -and $_.address -eq '127.0.0.1' -and $_.owner -eq 'installed' })
    if ($own.Count -eq 0) { return [ordered]@{ state = 'not-asked'; reason = 'no installed listener on 127.0.0.1:8003' } }
    try {
        $request = [System.Net.HttpWebRequest]::Create('http://127.0.0.1:8003/api')
        $request.AllowAutoRedirect = $false
        $request.Proxy = $null
        $request.Timeout = 5000
        $response = $request.GetResponse()
        try {
            $reader = [System.IO.StreamReader]::new($response.GetResponseStream())
            $message = ($reader.ReadToEnd() | ConvertFrom-Json).message
            $status = [int]$response.StatusCode
            return [ordered]@{ state = 'answered'; status = $status
                healthy = ($status -eq 200 -and $message -ceq 'Hello from Agent') }
        }
        finally { $response.Dispose() }
    }
    catch { return [ordered]@{ state = 'no-answer' } }
}

function Add-Check([string]$Name, [string]$Result) {
    $script:checks += [ordered]@{ name = $Name; result = $Result }
}

# --- Refusals, before anything is looked at -------------------------------

if ($env:NEXUS_USER_DATA) { throw 'NEXUS_USER_DATA is set, so the app would use another profile. Unset it first.' }
$resultFile = Join-Path $PSScriptRoot "snapshot-$Snapshot.json"
if (Test-Path -LiteralPath $resultFile) { throw "$resultFile already exists. Choose another -Snapshot name." }
$inventoryPath = (Get-Item -LiteralPath $Inventory).FullName
$expected = Get-Content -Raw -Encoding UTF8 -LiteralPath $inventoryPath | ConvertFrom-Json
if (-not $expected.files) { throw "Not a payload inventory: $inventoryPath" }
$recordPath = Join-Path (Split-Path -Parent $inventoryPath) 'build-record.json'
$version = $null
if (Test-Path -LiteralPath $recordPath) {
    $version = (Get-Content -Raw -Encoding UTF8 -LiteralPath $recordPath | ConvertFrom-Json).version
}
$baseline = $null
if ($CompareWith) {
    $baselinePath = Join-Path $PSScriptRoot "snapshot-$CompareWith.json"
    $baseline = Get-Content -Raw -Encoding UTF8 -LiteralPath $baselinePath | ConvertFrom-Json
}
if ($ConfigFolder -and -not (Test-Path -LiteralPath $ConfigFolder -PathType Container)) {
    throw "Not a folder: $ConfigFolder"
}

# --- The install ------------------------------------------------------------

$checks = @()
$installDir = Join-Path $env:LOCALAPPDATA 'Programs\Nexus AI Desktop'
$executable = Join-Path $installDir 'nexus-ai-desktop.exe'

$running = @(Get-Process -Name 'nexus-ai-desktop' -ErrorAction SilentlyContinue)
$agents = @(Get-Process -Name 'node' -ErrorAction SilentlyContinue |
    Where-Object { $_.Path -and $_.Path.StartsWith("$installDir\", [System.StringComparison]::OrdinalIgnoreCase) })
Add-Check 'app-or-agent-running' $(if ($running.Count + $agents.Count) { 'present' } else { 'absent' })

$installed = Get-Tree $installDir
$payload = Compare-Payload $installed $expected.files
Add-Check 'installed-files' $(
    if ($installed.state -eq 'absent') { 'absent' }
    elseif ($payload.missing.Count + $payload.changed.Count + $payload.extra.Count) { 'mismatch' }
    elseif ($payload.unverified.Count + $payload.links.Count) { 'unverified' }
    else { 'match' })
Add-Check 'uninstaller' $(
    if (@($installed.entries | Where-Object { $_.path -eq 'uninstall.exe' }).Count) { 'present' } else { 'absent' })

$listRow = @($expected.files | Where-Object { $_.path -eq 'install-manifest.txt' })[0]
$list = Get-FileFacts (Join-Path $installDir 'install-manifest.txt')
Add-Check 'installed-file-list-digest' $(
    if ($list.state -eq 'absent') { 'absent' }
    elseif ($list.state -ne 'present') { 'unverified' }
    elseif ($list.sha256 -eq $listRow.sha256) { 'match' }
    else { 'mismatch' })

$leftovers = [ordered]@{}
foreach ($suffix in '.new', '.old', '.setup') { $leftovers[$suffix] = Get-Tree "$installDir$suffix" }
$transaction = Get-Registration 'HKCU:\Software\Nexus AI\Nexus AI Desktop\Setup' @(
    'Phase', 'NewVersion', 'OldVersion', 'NewDigest', 'OldDigest')
Add-Check 'setup-leftovers' $(
    if ($transaction.state -eq 'absent' -and @($leftovers.Values | Where-Object { $_.state -ne 'absent' }).Count -eq 0) {
        'absent'
    }
    else { 'present' })

# --- Registration and shortcuts --------------------------------------------

$registration = Get-Registration 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Nexus AI Desktop' @(
    'DisplayName', 'DisplayVersion', 'Publisher', 'InstallLocation', 'UninstallString', 'DisplayIcon',
    'MainBinaryName', 'ManifestSha256', 'EstimatedSize', 'NoModify', 'NoRepair')
$product = Get-Registration 'HKCU:\Software\Nexus AI\Nexus AI Desktop' @('(default)')
$run = Get-Registration 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' @('Nexus AI Desktop')

if ($registration.state -ne 'present') {
    Add-Check 'registration' $(if ($registration.state -eq 'absent') { 'absent' } else { 'unverified' })
}
else {
    Add-Check 'registration' 'present'
    Add-Check 'registered-location' $(
        if ($registration.InstallLocation -eq "`"$installDir`"") { 'match' } else { 'mismatch' })
    Add-Check 'registered-uninstaller' $(
        if ($registration.UninstallString -eq "`"$installDir\uninstall.exe`"") { 'match' } else { 'mismatch' })
    Add-Check 'registered-version' $(
        if (-not $version) { 'unverified' }
        elseif ($registration.DisplayVersion -eq $version) { 'match' }
        else { 'mismatch' })
    Add-Check 'registered-file-list-digest' $(
        if ($registration.ManifestSha256 -eq $listRow.sha256) { 'match' } else { 'mismatch' })
}

$shortcuts = [ordered]@{
    'start-menu' = Get-Shortcut (Join-Path ([Environment]::GetFolderPath('Programs')) 'Nexus AI Desktop.lnk') $executable
    'desktop' = Get-Shortcut (Join-Path ([Environment]::GetFolderPath('DesktopDirectory')) 'Nexus AI Desktop.lnk') $executable
}
foreach ($name in $shortcuts.Keys) {
    $shortcut = $shortcuts[$name]
    Add-Check "$name-shortcut" $(
        if ($shortcut.state -eq 'absent') { 'absent' }
        elseif ($shortcut.state -ne 'present') { 'unverified' }
        elseif ($shortcut.pointsAtInstall) { 'match' }
        else { 'mismatch' })
}

# --- This machine ------------------------------------------------------------

foreach ($tool in 'node', 'docker') {
    $onPath = Get-Command -Name $tool -CommandType Application -ErrorAction SilentlyContinue
    Add-Check "$tool-on-path" $(if ($onPath) { 'present' } else { 'absent' })
}

$ports = Get-Listeners @(8001, 8002, 8003, 8004, 8005, 8006, 8007) $installDir
foreach ($check in (Get-PortChecks $ports).GetEnumerator()) { Add-Check $check.Key $check.Value }
$health = Get-AgentHealth $ports.listeners
Add-Check 'agent-health' $(
    if ($health.state -ne 'answered') { 'unverified' } elseif ($health.healthy) { 'match' } else { 'mismatch' })

# --- Data the app and the user own -----------------------------------------

$data = [ordered]@{}
$dataFolders = [ordered]@{
    'settings-and-attendance' = Join-Path $env:APPDATA 'nexus-ai-desktop'
    'identifier-roaming' = Join-Path $env:APPDATA 'com.nexusai.desktop'
    'webview2' = Join-Path $env:LOCALAPPDATA 'com.nexusai.desktop'
    'sessions' = Join-Path $env:LOCALAPPDATA 'Nexus AI\Sessions'
    'vectors' = Join-Path $env:LOCALAPPDATA 'Nexus AI\Vectors'
    'cookbook' = Join-Path $env:LOCALAPPDATA 'Nexus AI\Cookbook'
    'agent' = Join-Path $env:LOCALAPPDATA 'Nexus AI\Agent'
}
foreach ($name in $dataFolders.Keys) { $data[$name] = Get-Tree $dataFolders[$name] }

$data['configuration'] = Get-Configuration $ConfigFolder
Add-Check 'configuration' $(if ($data['configuration'].state -eq 'present') { 'present' } else { 'unverified' })

$comparison = [ordered]@{}
if ($baseline) {
    $pairs = [ordered]@{ 'installed' = @($baseline.installed, $installed) }
    foreach ($name in $data.Keys) { $pairs[$name] = @($baseline.data.$name, $data[$name]) }
    foreach ($name in $pairs.Keys) {
        $difference = if ($name -eq 'configuration') { Compare-Configuration $pairs[$name][0] $pairs[$name][1] }
            else { Compare-Tree $pairs[$name][0] $pairs[$name][1] }
        $comparison[$name] = $difference
        Add-Check "unchanged-since-baseline:$name" (Get-Verdict $difference)
    }
}

# --- The one file written ----------------------------------------------------

$report = [ordered]@{
    snapshot = $Snapshot
    takenAtUtc = [System.DateTime]::UtcNow.ToString('o')
    machine = [ordered]@{ windows = [Environment]::OSVersion.VersionString
        x64 = [Environment]::Is64BitOperatingSystem; powershell = "$($PSVersionTable.PSVersion)" }
    expected = [ordered]@{ inventorySha256 = (Get-Sha256 $inventoryPath); version = $version
        files = @($expected.files).Count }
    checks = $checks
    payload = $payload
    installed = $installed
    leftovers = $leftovers
    registration = [ordered]@{ uninstall = $registration; product = $product; transaction = $transaction; run = $run }
    shortcuts = $shortcuts
    ports = $ports
    agentHealth = $health
    data = $data
    comparedWith = $CompareWith
    comparison = $comparison
}
$bytes = [System.Text.UTF8Encoding]::new($false).GetBytes((ConvertTo-Json $report -Depth 8))
$output = [System.IO.File]::Open($resultFile, [System.IO.FileMode]::CreateNew, [System.IO.FileAccess]::Write)
try { $output.Write($bytes, 0, $bytes.Length) }
finally { $output.Dispose() }

foreach ($check in $checks) { Write-Output ('{0,-52} {1}' -f $check.name, $check.result) }
Write-Output "Written: $resultFile"
