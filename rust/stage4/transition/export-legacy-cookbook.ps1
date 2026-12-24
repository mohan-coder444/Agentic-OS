param(
    [string]$Container = '1cortexai-cookbook-1',
    [string]$Project = '1cortexai',
    [string]$DataVolume = '1cortexai_cookbook_data',
    [string]$ModelsVolume = '1cortexai_cookbook_models',
    [Parameter(Mandatory=$true)][string]$ExpectedImageId,
    [Parameter(Mandatory=$true)][string]$OutDir,
    [switch]$AllowStopped,
    [switch]$RestartOnly,
    [string]$Docker = 'docker'
)
$ErrorActionPreference = 'Stop'
$pinnedRepo = 'Qwen/Qwen2.5-0.5B-Instruct-GGUF'
$pinnedFile = 'qwen2.5-0.5b-instruct-q4_0.gguf'
$pinnedLength = 428730208
$pinnedSha = '7671c0c304e6ce5a7fc577bcb12aba01e2c155cc2efd29b2213c95b18edaf6ed'

function Invoke-Docker([string[]]$Arguments) {
    $result = & $Docker @Arguments 2>$null
    if ($LASTEXITCODE -ne 0) { throw 'Docker operation failed' }
    return $result
}
function Refuse([string]$Message) { throw $Message }

try {
    $raw = Invoke-Docker @('inspect', $Container)
    $items = @($raw | ConvertFrom-Json)
    if ($items.Count -ne 1) { Refuse 'container identity is ambiguous' }
    $item = $items[0]
    $id = [string]$item.Id
    if (-not $id.StartsWith('sha256:') -or $item.Name.TrimStart('/') -cne $Container -or
        $item.Config.Labels.'com.docker.compose.project' -cne $Project -or
        $item.Image -cne $ExpectedImageId) { Refuse 'container identity did not match' }
    $mounts = @($item.Mounts)
    $data = @($mounts | Where-Object { $_.Destination -ceq '/app/data' -and $_.Type -ceq 'volume' -and $_.Name -ceq $DataVolume })
    $models = @($mounts | Where-Object { $_.Destination -ceq '/root/.cache/huggingface' -and $_.Type -ceq 'volume' -and $_.Name -ceq $ModelsVolume })
    $ollama = @($mounts | Where-Object { $_.Destination -ceq '/ollama-models' -and $_.Type -ceq 'bind' })
    if ($data.Count -ne 1 -or $models.Count -ne 1 -or $ollama.Count -gt 1 -or $mounts.Count -ne (2 + $ollama.Count)) { Refuse 'volume identity did not match' }
    if ($RestartOnly) {
        Invoke-Docker @('start', $id) | Out-Null
        Write-Output 'legacy Cookbook restarted'
        exit 0
    }
    $running = [bool]$item.State.Running
    if (-not $running -and -not $AllowStopped) { Refuse 'stopped container requires -AllowStopped' }
    if ($running) {
        $activityCode = "import json,os,urllib.request; r=urllib.request.Request('http://127.0.0.1:8004/downloads',headers={'X-Service-Key':os.environ.get('NEXUS_SERVICE_KEY','')}); d=json.load(urllib.request.urlopen(r,timeout=10)); print(sum(1 for x in d if x.get('status') not in ('complete','completed','error','cancelled')))"
        $countText = Invoke-Docker @('exec', $id, 'python', '-B', '-c', $activityCode)
        $count = 0
        if (-not [int]::TryParse(($countText | Out-String).Trim(), [ref]$count)) { Refuse 'download activity check failed' }
        if ($count -gt 0) { Refuse 'active downloads prevent export' }
        Invoke-Docker @('stop', $id) | Out-Null
    }
    New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
    New-Item -ItemType Directory -Path (Join-Path $OutDir 'blobs') -Force | Out-Null
    foreach ($name in @('serve_registry.json','active_model.json','download_jobs.json')) {
        Invoke-Docker @('cp', "${id}:/app/data/$name", (Join-Path $OutDir $name)) | Out-Null
    }
    $blobPath = "/root/.cache/huggingface/hub/blobs/ce/ceb66461488e24efd61e2e7975aa71743457ac6a7b27a100694cbf90550dbe1f"
    Invoke-Docker @('cp', "${id}:$blobPath", (Join-Path $OutDir 'blobs/qwen.gguf')) | Out-Null
    $blob = Get-Item (Join-Path $OutDir 'blobs/qwen.gguf')
    if ($blob.Length -ne $pinnedLength -or (Get-FileHash $blob.FullName -Algorithm SHA256).Hash.ToLowerInvariant() -cne $pinnedSha) { Refuse 'pinned cache blob verification failed' }
    Write-Output 'serve_registry.json copied'
    Write-Output 'active_model.json copied'
    Write-Output 'download_jobs.json copied'
    Write-Output "qwen.gguf verified: $($blob.Length) bytes"
} catch {
    [Console]::Error.WriteLine($_.Exception.Message)
    exit 2
}
