param(
    [string]$Direct2D = (Join-Path $PSScriptRoot '..\..\target\release\ring-dock.exe'),
    [string]$Gpui = (Join-Path $PSScriptRoot 'target\release\gpui-preview.exe'),
    [string]$Config = (Join-Path $PSScriptRoot '..\..\target\release\config.json'),
    [int]$Items = 24
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$directOut = Join-Path $root 'direct2d-bench.json'
$gpuiOut = Join-Path $root 'gpui-bench.json'
Remove-Item $directOut, $gpuiOut -ErrorAction SilentlyContinue

if (Test-Path $Config) {
    $cfg = Get-Content $Config -Raw | ConvertFrom-Json
    if ($cfg.quadrants -and $cfg.quadrants.Count -gt 0 -and $cfg.quadrants[0].items) {
        $Items = [Math]::Min(48, [Math]::Max(1, @($cfg.quadrants[0].items).Count))
    }
}

function Wait-Bench($process, $timeoutMs) {
    if ($process.WaitForExit($timeoutMs)) { return $process.ExitCode }
    Stop-Process -Id $process.Id -Force
    return -1
}

$env:RING_DOCK_CONFIG = $Config
$env:RING_DOCK_BENCH_OUT = $directOut
$directProc = Start-Process -FilePath $Direct2D -ArgumentList '--bench-present' -PassThru
$directCode = Wait-Bench $directProc 60000
$env:RING_DOCK_BENCH_OUT = $null

$gpuiProc = Start-Process -FilePath $Gpui -ArgumentList @($gpuiOut, "$Items") -PassThru
$gpuiCode = Wait-Bench $gpuiProc 30000

function Show-Report($title, $path) {
    Write-Output "---- $title ----"
    if (-not (Test-Path $path)) {
        Write-Output "missing $path"
        return
    }
    Get-Content $path -Raw | Write-Output
}
Write-Output "direct2d-exit=$directCode gpui-exit=$gpuiCode items=$Items"
Show-Report 'direct2d' $directOut
Show-Report 'gpui' $gpuiOut
