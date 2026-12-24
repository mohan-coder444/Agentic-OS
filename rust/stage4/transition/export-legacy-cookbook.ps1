param(
    [string]$Container = '1cortexai-cookbook-1',
    [string]$Project = '1cortexai',
    [string]$DataVolume = '1cortexai_cookbook_data',
    [string]$ModelsVolume = '1cortexai_cookbook_models',
    [Parameter(Mandatory = $true)][string]$ExpectedImageId,
    [Parameter(Mandatory = $true)][string]$OutDir,
    [switch]$AllowStopped,
    [switch]$RestartOnly,
    [string]$Docker = 'docker',
    [long]$FreeSpaceReserveBytes = 8589934592
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$pinnedLength = 428730208
$pinnedSha = '7671c0c304e6ce5a7fc577bcb12aba01e2c155cc2efd29b2213c95b18edaf6ed'
$blobPath = '/root/.cache/huggingface/hub/blobs/ce/ceb66461488e24efd61e2e7975aa71743457ac6a7b27a100694cbf90550dbe1f'
$script:SafeRefusal = $null
$id = ''
$running = $false
$fullOutDir = ''

function Refuse([string]$Message) {
    $script:SafeRefusal = $Message
    throw 'refused'
}

function Invoke-Docker([string[]]$Arguments) {
    $result = $null
    try {
        $result = & $Docker @Arguments 2>$null
    } catch {
        Refuse 'docker operation failed'
    }
    if ($LASTEXITCODE -ne 0) { Refuse 'docker operation failed' }
    return $result
}

function Has-Prop($Object, [string]$Name) {
    return $null -ne $Object.PSObject.Properties[$Name]
}

function Get-Prop($Object, [string]$Name) {
    return $Object.PSObject.Properties[$Name].Value
}

function Assert-DestinationSafe {
    $Path = $OutDir
    if ([string]::IsNullOrWhiteSpace($Path)) { Refuse 'destination is unsafe' }
    $fullPath = [System.IO.Path]::GetFullPath($Path)
    $root = [System.IO.Path]::GetPathRoot($fullPath)
    $trimmed = $fullPath.TrimEnd('\', '/')
    if ($trimmed -ceq $root.TrimEnd('\', '/')) { Refuse 'destination is unsafe' }
    $segments = @($trimmed -split '[\\/]' | Where-Object { $_ -ne '' })
    for ($i = 0; $i -lt $segments.Count; $i++) {
        $segment = $segments[$i]
        if ($i -eq 0 -and $segment -cmatch '^[A-Za-z]:$') { continue }
        if ([string]::IsNullOrWhiteSpace($segment)) { Refuse 'destination is unsafe' }
        if ($segment -ceq '.' -or $segment -ceq '..') { Refuse 'destination is unsafe' }
        if ($segment.EndsWith('.') -or $segment.EndsWith(' ')) { Refuse 'destination is unsafe' }
        if ($segment.IndexOfAny([char[]]('<', '>', ':', '"', '|', '?', '*')) -ge 0) { Refuse 'destination is unsafe' }
    }
    $cursor = $fullPath
    while ($true) {
        if (Test-Path -LiteralPath $cursor) {
            $ancestor = Get-Item -LiteralPath $cursor -Force
            if (($ancestor.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) { Refuse 'destination is unsafe' }
        }
        $parent = [System.IO.Path]::GetDirectoryName($cursor)
        if ([string]::IsNullOrEmpty($parent) -or $parent -ceq $cursor) { break }
        $cursor = $parent
    }
    if (Test-Path -LiteralPath $fullPath) {
        $existing = Get-Item -LiteralPath $fullPath -Force
        if (($existing.Attributes -band [System.IO.FileAttributes]::Directory) -eq 0) { Refuse 'destination is unsafe' }
        if (@(Get-ChildItem -LiteralPath $fullPath -Force).Count -gt 0) { Refuse 'destination is unsafe' }
    }
    return $fullPath
}

function Assert-FreeSpace([string]$Path) {
    $root = [System.IO.Path]::GetPathRoot($Path)
    if ([string]::IsNullOrEmpty($root) -or $root.StartsWith('\\')) { Refuse 'destination is unsafe' }
    $free = [long]0
    try {
        $free = [System.IO.DriveInfo]::new($root).AvailableFreeSpace
    } catch {
        Refuse 'destination is unsafe'
    }
    if ($free -le $pinnedLength) { Refuse 'not enough free space' }
    if ($FreeSpaceReserveBytes -gt ($free - $pinnedLength)) { Refuse 'not enough free space' }
}

function Assert-RegularFile([string]$Path) {
    $item = $null
    try {
        $item = Get-Item -LiteralPath $Path -Force
    } catch {
        Refuse 'copied file is not a regular file'
    }
    if ($item.PSIsContainer) { Refuse 'copied file is not a regular file' }
    if (-not ($item -is [System.IO.FileInfo])) { Refuse 'copied file is not a regular file' }
    if (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) { Refuse 'copied file is not a regular file' }
    return $item
}

function Assert-NotReparseDirectory([string]$Path) {
    $item = $null
    try {
        $item = Get-Item -LiteralPath $Path -Force
    } catch {
        Refuse 'destination is unsafe'
    }
    if (-not $item.PSIsContainer) { Refuse 'destination is unsafe' }
    if (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) { Refuse 'destination is unsafe' }
}

function Assert-ApprovedContents([string]$Path) {
    $rootItems = @(Get-ChildItem -LiteralPath $Path -Force)
    if ($rootItems.Count -ne 4) { Refuse 'destination contents are not approved files' }
    $seenBlobs = $false
    foreach ($rootItem in $rootItems) {
        if ($rootItem.Name -cin @('serve_registry.json', 'active_model.json', 'download_jobs.json')) {
            if ($rootItem.PSIsContainer) { Refuse 'destination contents are not approved files' }
            if (-not ($rootItem -is [System.IO.FileInfo])) { Refuse 'destination contents are not approved files' }
            if (($rootItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) { Refuse 'destination contents are not approved files' }
        } elseif ($rootItem.Name -ceq 'blobs') {
            if ($seenBlobs) { Refuse 'destination contents are not approved files' }
            $seenBlobs = $true
            if (-not $rootItem.PSIsContainer) { Refuse 'destination contents are not approved files' }
            if (($rootItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) { Refuse 'destination contents are not approved files' }
        } else {
            Refuse 'destination contents are not approved files'
        }
    }
    if (-not $seenBlobs) { Refuse 'destination contents are not approved files' }
    $blobItems = @(Get-ChildItem -LiteralPath (Join-Path $Path 'blobs') -Force)
    if ($blobItems.Count -ne 1) { Refuse 'destination contents are not approved files' }
    if ($blobItems[0].Name -cne 'qwen.gguf') { Refuse 'destination contents are not approved files' }
    if ($blobItems[0].PSIsContainer) { Refuse 'destination contents are not approved files' }
    if (-not ($blobItems[0] -is [System.IO.FileInfo])) { Refuse 'destination contents are not approved files' }
    if (($blobItems[0].Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) { Refuse 'destination contents are not approved files' }
}
try {
    if ($Container -notmatch '^[A-Za-z0-9][A-Za-z0-9_.-]*$') { Refuse 'invalid export parameters' }
    if ($Project -notmatch '^[A-Za-z0-9][A-Za-z0-9_.-]*$') { Refuse 'invalid export parameters' }
    if ($DataVolume -notmatch '^[A-Za-z0-9][A-Za-z0-9_.-]*$') { Refuse 'invalid export parameters' }
    if ($ModelsVolume -notmatch '^[A-Za-z0-9][A-Za-z0-9_.-]*$') { Refuse 'invalid export parameters' }
    if ($ExpectedImageId -cnotmatch '^sha256:[0-9a-f]{64}$') { Refuse 'invalid export parameters' }
    if ([string]::IsNullOrWhiteSpace($Docker)) { Refuse 'invalid export parameters' }
    if ($FreeSpaceReserveBytes -lt 0) { Refuse 'invalid export parameters' }

    if (-not $RestartOnly) {
        $fullOutDir = Assert-DestinationSafe
        Assert-FreeSpace $fullOutDir
    }

    $rawLines = @(Invoke-Docker @('inspect', $Container))
    $rawText = ($rawLines -join "`n")
    if ([string]::IsNullOrWhiteSpace($rawText)) { Refuse 'container identity could not be verified' }
    $parsed = $null
    try {
        $parsed = $rawText | ConvertFrom-Json -NoEnumerate
    } catch {
        Refuse 'container identity could not be verified'
    }
    if (-not ($parsed -is [array]) -or $parsed.Count -ne 1) { Refuse 'container identity could not be verified' }
    $item = $parsed[0]
    if (-not ($item -is [PSCustomObject])) { Refuse 'container identity could not be verified' }

    if (-not (Has-Prop $item 'Id')) { Refuse 'container identity did not match' }
    $idValue = Get-Prop $item 'Id'
    if (-not ($idValue -is [string])) { Refuse 'container identity did not match' }
    if ($idValue -cnotmatch '^[0-9a-f]{64}$') { Refuse 'container identity did not match' }
    $id = $idValue

    if (-not (Has-Prop $item 'Name')) { Refuse 'container identity did not match' }
    $nameValue = Get-Prop $item 'Name'
    if (-not ($nameValue -is [string])) { Refuse 'container identity did not match' }
    if ($nameValue -cne ('/' + $Container)) { Refuse 'container identity did not match' }
    if (-not (Has-Prop $item 'Image')) { Refuse 'container identity did not match' }
    $imageValue = Get-Prop $item 'Image'
    if (-not ($imageValue -is [string])) { Refuse 'container identity did not match' }
    if ($imageValue -cnotmatch '^sha256:[0-9a-f]{64}$') { Refuse 'container identity did not match' }
    if ($imageValue -cne $ExpectedImageId) { Refuse 'container identity did not match' }


    if (-not (Has-Prop $item 'Config')) { Refuse 'container identity did not match' }
    $config = Get-Prop $item 'Config'
    if (-not ($config -is [PSCustomObject])) { Refuse 'container identity did not match' }
    if (-not (Has-Prop $config 'Labels')) { Refuse 'container identity did not match' }
    $labels = Get-Prop $config 'Labels'
    if (-not ($labels -is [PSCustomObject])) { Refuse 'container identity did not match' }
    if (-not (Has-Prop $labels 'com.docker.compose.project')) { Refuse 'container identity did not match' }
    $projectValue = Get-Prop $labels 'com.docker.compose.project'
    if (-not ($projectValue -is [string])) { Refuse 'container identity did not match' }
    if ($projectValue -cne $Project) { Refuse 'container identity did not match' }

    if (-not (Has-Prop $item 'State')) { Refuse 'container identity did not match' }
    $state = Get-Prop $item 'State'
    if (-not ($state -is [PSCustomObject])) { Refuse 'container identity did not match' }
    if (-not (Has-Prop $state 'Running')) { Refuse 'container identity did not match' }
    $runningValue = Get-Prop $state 'Running'
    if (-not ($runningValue -is [bool])) { Refuse 'container identity did not match' }
    $running = $runningValue

    if (-not (Has-Prop $item 'Mounts')) { Refuse 'volume identity did not match' }
    $mounts = Get-Prop $item 'Mounts'
    if (-not ($mounts -is [array])) { Refuse 'volume identity did not match' }
    if ($mounts.Count -lt 2 -or $mounts.Count -gt 3) { Refuse 'volume identity did not match' }
    $seenData = $false
    $seenModels = $false
    $seenOllama = $false
    foreach ($mount in $mounts) {
        if (-not ($mount -is [PSCustomObject])) { Refuse 'volume identity did not match' }
        if (-not (Has-Prop $mount 'Type') -or -not (Has-Prop $mount 'Destination')) { Refuse 'volume identity did not match' }
        $mountType = Get-Prop $mount 'Type'
        $mountDest = Get-Prop $mount 'Destination'
        if (-not ($mountType -is [string]) -or -not ($mountDest -is [string])) { Refuse 'volume identity did not match' }
        if (Has-Prop $mount 'Source') {
            $mountSource = Get-Prop $mount 'Source'
            if (-not ($mountSource -is [string])) { Refuse 'volume identity did not match' }
        }
        if ($mountDest -ceq '/app/data') {
            if ($seenData) { Refuse 'volume identity did not match' }
            $seenData = $true
            if ($mountType -cne 'volume') { Refuse 'volume identity did not match' }
            if (-not (Has-Prop $mount 'Name')) { Refuse 'volume identity did not match' }
            $mountName = Get-Prop $mount 'Name'
            if (-not ($mountName -is [string])) { Refuse 'volume identity did not match' }
            if ($mountName -cne $DataVolume) { Refuse 'volume identity did not match' }
        } elseif ($mountDest -ceq '/root/.cache/huggingface') {
            if ($seenModels) { Refuse 'volume identity did not match' }
            $seenModels = $true
            if ($mountType -cne 'volume') { Refuse 'volume identity did not match' }
            if (-not (Has-Prop $mount 'Name')) { Refuse 'volume identity did not match' }
            $mountName = Get-Prop $mount 'Name'
            if (-not ($mountName -is [string])) { Refuse 'volume identity did not match' }
            if ($mountName -cne $ModelsVolume) { Refuse 'volume identity did not match' }
        } elseif ($mountDest -ceq '/ollama-models') {
            if ($seenOllama) { Refuse 'volume identity did not match' }
            $seenOllama = $true
            if ($mountType -cne 'bind') { Refuse 'volume identity did not match' }
            if (-not (Has-Prop $mount 'Source')) { Refuse 'volume identity did not match' }
            $bindSource = Get-Prop $mount 'Source'
            if (-not ($bindSource -is [string])) { Refuse 'volume identity did not match' }
            if ([string]::IsNullOrWhiteSpace($bindSource)) { Refuse 'volume identity did not match' }
        } else {
            Refuse 'volume identity did not match'
        }
    }
    if (-not $seenData -or -not $seenModels) { Refuse 'volume identity did not match' }

    if ($RestartOnly) {
        [void](Invoke-Docker @('start', $id))
        Write-Output 'legacy Cookbook restarted'
        exit 0
    }

    if (-not $running -and -not $AllowStopped) { Refuse 'stopped container requires -AllowStopped' }

    $activityCode = "import json,os,sys,urllib.request;A=type('NoRedirect',(urllib.request.HTTPRedirectHandler,),{'redirect_request':lambda *a:None});k=os.environ.get('NEXUS_SERVICE_KEY','');assert k;req=urllib.request.Request('http://127.0.0.1:8004/downloads',headers={'x-nexus-service-key':k},method='GET');op=urllib.request.build_opener(urllib.request.ProxyHandler({}),A());r=op.open(req,timeout=10);assert r.status==200;d=json.loads(r.read().decode('utf-8'));r.close();assert isinstance(d,dict);jobs=d['jobs'];assert isinstance(jobs,list);sts=[j['status'] for j in jobs];assert all(isinstance(s,str) for s in sts);T={'done','error','cancelled'};N={'queued','downloading','cancelling'};assert all((s in T) or (s in N) for s in sts);print(sum(1 for s in sts if s not in T))"
    if ($running) {
        $activityLines = @(Invoke-Docker @('exec', $id, 'python', '-B', '-c', $activityCode))
        if ($activityLines.Count -ne 1) { Refuse 'download activity check failed' }
        $countText = $activityLines[0]
        if (-not ($countText -is [string])) { Refuse 'download activity check failed' }
        $countTrimmed = $countText.Trim()
        if ($countTrimmed -cnotmatch '^(0|[1-9][0-9]*)$') { Refuse 'download activity check failed' }
        $count = 0
        if (-not [int]::TryParse($countTrimmed, [ref]$count)) { Refuse 'download activity check failed' }
        if ($count -lt 0) { Refuse 'download activity check failed' }
        if ($count -gt 0) { Refuse 'active downloads prevent export' }
        $fullOutDir = Assert-DestinationSafe
        Assert-FreeSpace $fullOutDir
        [void](Invoke-Docker @('stop', $id))
    }

    $fullOutDir = Assert-DestinationSafe
    try {
        New-Item -ItemType Directory -Path $fullOutDir -Force | Out-Null
        New-Item -ItemType Directory -Path (Join-Path $fullOutDir 'blobs') -Force | Out-Null
    } catch {
        Refuse 'destination is unsafe'
    }
    Assert-NotReparseDirectory $fullOutDir
    Assert-NotReparseDirectory (Join-Path $fullOutDir 'blobs')

    $jsonLengths = @{}
    foreach ($name in @('serve_registry.json', 'active_model.json', 'download_jobs.json')) {
        $dest = Join-Path $fullOutDir $name
        [void](Invoke-Docker @('cp', ($id + ':/app/data/' + $name), $dest))
        $copied = Assert-RegularFile $dest
        $jsonLengths[$name] = $copied.Length
    }

    Assert-FreeSpace $fullOutDir
    Assert-NotReparseDirectory $fullOutDir
    Assert-NotReparseDirectory (Join-Path $fullOutDir 'blobs')
    $blobDest = Join-Path (Join-Path $fullOutDir 'blobs') 'qwen.gguf'
    [void](Invoke-Docker @('cp', ($id + ':' + $blobPath), $blobDest))
    [void](Assert-RegularFile $blobDest)
    Assert-ApprovedContents $fullOutDir
    $blobItem = Assert-RegularFile $blobDest
    if ($blobItem.Length -ne $pinnedLength) { Refuse 'pinned cache blob verification failed' }
    $hashValue = ''
    try {
        $hashValue = (Get-FileHash -LiteralPath $blobDest -Algorithm SHA256).Hash
    } catch {
        Refuse 'pinned cache blob verification failed'
    }
    if (-not ($hashValue -is [string])) { Refuse 'pinned cache blob verification failed' }
    if ($hashValue -cne $pinnedSha.ToUpperInvariant()) { Refuse 'pinned cache blob verification failed' }

    Write-Output ('serve_registry.json copied: ' + $jsonLengths['serve_registry.json'] + ' bytes')
    Write-Output ('active_model.json copied: ' + $jsonLengths['active_model.json'] + ' bytes')
    Write-Output ('download_jobs.json copied: ' + $jsonLengths['download_jobs.json'] + ' bytes')
    Write-Output ('qwen.gguf verified: ' + $blobItem.Length + ' bytes')
} catch {
    $message = 'legacy Cookbook export refused'
    if ($null -ne $script:SafeRefusal) { $message = $script:SafeRefusal }
    [Console]::Error.WriteLine($message)
    exit 2
}