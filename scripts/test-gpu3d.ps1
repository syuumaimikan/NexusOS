<#
.SYNOPSIS
    Starts the GPU cube from the command bar and checks that a program drew on
    the host's GPU, into its own window, through virgl.

.DESCRIPTION
    Boots through run.ps1 with -Gpu3D (or without, with -NoGpu), opens the
    command bar, starts "3D on the GPU", and waits for the program's own
    verdicts:

      - a test triangle drawn by the GPU arrived in the window's memory, red at
        the top and blue at the bottom, so the format and orientation are right;
      - the first frame of the cube has the cube in the middle and the
        background in the corners;
      - it drew 120 frames on the GPU, and how long each took.

    Then it closes the window and requires the kernel to say it destroyed the
    program's 3D context, which is what keeps a program that exits from leaving
    resources on the host.

    With -NoGpu the machine has no 3D device, and the same program must say so
    and draw with the processor instead.

    This is QEMU's paravirtual 3D on the host's GPU. It says nothing about a
    native driver for a physical card.

.PARAMETER NoGpu
    Boot without the 3D device and check the fallback.

.PARAMETER Timeout
    Seconds to wait for each stage.
#>
[CmdletBinding()]
param(
    [switch]$NoGpu,
    [int]$Timeout = 180
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
. (Join-Path $PSScriptRoot 'qemu.ps1')
. (Join-Path $PSScriptRoot 'private-machine.ps1')
. (Join-Path $PSScriptRoot 'capture.ps1')

$Repo = Split-Path -Parent $PSScriptRoot
$Mode = if ($NoGpu) { 'cpu' } else { 'gpu' }
$Evidence = Join-Path $Repo ("build/gpu3d-check-$Mode-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $Evidence | Out-Null
$Serial = Join-Path $Repo 'build/serial.log'
$Port = Get-FreeMonitorPort
$Arguments = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', (Join-Path $PSScriptRoot 'run.ps1'),
    '-Headless', '-Timeout', ($Timeout * 3), '-MonitorPort', $Port, '-HostHttpPort', 0)
if (-not $NoGpu) { $Arguments += '-Gpu3D' }
$Quoted = @($Arguments | ForEach-Object { '"' + (($_ -replace '(\\*)"', '$1$1\"') -replace '(\\+)$', '$1$1') + '"' })
$Runner = Start-Process -FilePath (Get-Command powershell).Source -ArgumentList $Quoted -WindowStyle Hidden -PassThru `
    -RedirectStandardOutput (Join-Path $Evidence 'run.log') -RedirectStandardError (Join-Path $Evidence 'run-error.log')
$null = $Runner.Handle
$Connection = $null
$Writer = $null

function Wait-Marker([string]$Marker) {
    $Deadline = [DateTime]::UtcNow.AddSeconds($Timeout)
    while ([DateTime]::UtcNow -lt $Deadline -and -not $Runner.HasExited) {
        if (Test-Path -LiteralPath $Serial) {
            $Log = (Get-Content -LiteralPath $Serial -Raw) -replace "`0", ''
            if ($Log -match 'KERNEL PANIC|cube: (PANIC|FAILED)|compositor: (PANIC|FAILED)') {
                throw "the guest failed ($($Matches[0])); see $Serial"
            }
            if ($Log.Contains($Marker)) { return }
        }
        Start-Sleep -Milliseconds 250
    }
    throw "never saw '$Marker'; see $Serial"
}
function Send-Key([string]$Key) {
    $Writer.WriteLine("sendkey $Key")
    Start-Sleep -Milliseconds 700
}
function Save-Frame([string]$Name) {
    $Ppm = Join-Path $Evidence "$Name.ppm"
    Invoke-Screendump -Writer $Writer -Path $Ppm
    Convert-PpmToPng -PpmPath $Ppm -PngPath (Join-Path $Evidence "$Name.png") | Out-Null
    Remove-Item -LiteralPath $Ppm -Force
}

$Expected = if ($NoGpu) {
    @(
        'cube: no 3D on this machine',
        'cube: 120 frames with the processor'
    )
} else {
    @(
        'opened a 3D context',
        'cube: opened a 3D context on the host''s GPU through virgl',
        'cube: the GPU drew a test triangle into the window''s own memory, the right way up',
        'cube: the first frame has the cube in the middle',
        'cube: 120 frames on the GPU',
        'destroyed 3D context'
    )
}

$failures = @()
try {
    $Deadline = [DateTime]::UtcNow.AddSeconds(20)
    while ([DateTime]::UtcNow -lt $Deadline -and -not $Runner.HasExited) {
        try { $Connection = [Net.Sockets.TcpClient]::new('127.0.0.1', $Port); break }
        catch { Start-Sleep -Milliseconds 250 }
    }
    if ($null -eq $Connection) { throw "run.ps1 did not open its monitor; see $Evidence" }
    $Writer = [IO.StreamWriter]::new($Connection.GetStream())
    $Writer.AutoFlush = $true

    Write-Host "==> Waiting for the desktop ($Mode)" -ForegroundColor Cyan
    Wait-Marker 'shell: took the strip along the bottom of the screen'
    Send-Key 'meta_l-spc'
    Wait-Marker 'launch: a window for starting things by name'
    # "gpu" matches "3D on the GPU" and nothing else on the list.
    foreach ($Key in @('g', 'p', 'u')) { Send-Key $Key }
    Send-Key 'ret'
    Wait-Marker 'launch: asked for cube'
    Wait-Marker 'compositor: started the GPU cube'
    Write-Host '==> Waiting for it to draw 120 frames' -ForegroundColor Cyan
    if ($NoGpu) {
        Wait-Marker 'cube: 120 frames with the processor'
    } else {
        Wait-Marker 'cube: 120 frames on the GPU'
    }
    # Three frames a little apart: the cube must be turning.
    foreach ($Step in 1..3) {
        Save-Frame "cube-$Step"
        Start-Sleep -Milliseconds 900
    }
    Write-Host '==> Closing it' -ForegroundColor Cyan
    Send-Key 'meta_l-shift-q'
    Wait-Marker 'cube: finished after'
    if (-not $NoGpu) { Wait-Marker 'destroyed 3D context' }
} catch {
    $failures += $_.Exception.Message
} finally {
    if ($Writer) {
        try { $Writer.WriteLine('quit') } catch { }
    }
    if ($Connection) { $Connection.Close() }
    if (-not $Runner.WaitForExit(30000)) {
        try { $Runner.Kill() } catch { }
    }
}

$Log = if (Test-Path -LiteralPath $Serial) { (Get-Content -LiteralPath $Serial -Raw) -replace "`0", '' } else { '' }
Copy-Item -LiteralPath $Serial -Destination (Join-Path $Evidence 'serial.log') -ErrorAction SilentlyContinue
foreach ($line in $Expected) {
    if ($Log.Contains($line)) {
        Write-Host "    ok   $line" -ForegroundColor DarkGray
    } else {
        $failures += "never reported: $line"
    }
}
foreach ($bad in @('cube: FAILED', 'cube: PANIC', 'KERNEL PANIC', 'compositor: FAILED')) {
    if ($Log.Contains($bad)) {
        $failures += "saw: $bad"
    } else {
        Write-Host "    ok   absent: $bad" -ForegroundColor DarkGray
    }
}
foreach ($line in ($Log -split "`r?`n")) {
    if ($line -match 'cube: (120 frames|the GPU drew|the first frame|no 3D)') {
        Write-Host "    $($line.Trim())" -ForegroundColor Cyan
    }
}

Write-Host ''
if ($failures.Count -eq 0) {
    Write-Host "GPU cube test passed ($Mode); evidence in $Evidence" -ForegroundColor Green
    exit 0
}
foreach ($why in $failures) { Write-Host "    FAIL $why" -ForegroundColor Red }
Write-Host "Evidence: $Evidence"
exit 1
