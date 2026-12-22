<#
.SYNOPSIS
    Verify the native glass desktop and Super shortcuts through run.ps1.
.DESCRIPTION
    Requires a staged, configured default disk. Does not change user settings.
    Captures real QEMU frames and keeps serial evidence; closes only test windows.

    With -Gpu3D the machine has a 3D device and the desktop is painted on the
    host's GPU. After each kind of change -- a glass window, another layout, a
    window moved and resized, another desk, Night Shift, brightness -- the
    compositor is asked (Super+Shift+G) to paint the same screen on the GPU and
    on the processor and compare them pixel by pixel. Every one has to agree.
.PARAMETER Gpu3D
    Paint the desktop on the host's GPU, and check its painting.
#>
[CmdletBinding()]
param([int]$Timeout = 120, [switch]$Gpu3D)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
. (Join-Path $PSScriptRoot 'qemu.ps1')
. (Join-Path $PSScriptRoot 'private-machine.ps1')
. (Join-Path $PSScriptRoot 'capture.ps1')
$Repo = Split-Path -Parent $PSScriptRoot
$Evidence = Join-Path $Repo ('build/desktop-check-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $Evidence | Out-Null
$Serial = Join-Path $Repo 'build/serial.log'
$Port = Get-FreeMonitorPort
$Arguments = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', (Join-Path $PSScriptRoot 'run.ps1'),
    '-Headless', '-Timeout', ($Timeout + 90), '-MonitorPort', $Port, '-HostHttpPort', 0)
if ($Gpu3D) { $Arguments += '-Gpu3D' }
$Quoted = @($Arguments | ForEach-Object { '"' + (($_ -replace '(\\*)"', '$1$1\"') -replace '(\\+)$', '$1$1') + '"' })
$Runner = Start-Process -FilePath (Get-Command powershell).Source -ArgumentList $Quoted -WindowStyle Hidden -PassThru `
    -RedirectStandardOutput (Join-Path $Evidence 'run.log') -RedirectStandardError (Join-Path $Evidence 'run-error.log')
# Windows PowerShell can otherwise release its temporary process handle and
# later report a null ExitCode even after WaitForExit succeeds.
$null = $Runner.Handle
$Connection = $null
$Writer = $null
function Wait-DesktopMarker([string]$Marker) {
    $Deadline = [DateTime]::UtcNow.AddSeconds($Timeout)
    while ([DateTime]::UtcNow -lt $Deadline -and -not $Runner.HasExited) {
        if (Test-Path -LiteralPath $Serial) {
            $Log = (Get-Content -LiteralPath $Serial -Raw) -replace "`0", ''
            if ($Log -match '(?m)^ EXCEPTION [0-9]+:|KERNEL PANIC|user fault|compositor: (PANIC|FAILED)|launch: (PANIC|FAILED)|shell: FAILED') {
                throw "Desktop guest failed; see $Serial"
            }
            if ($Log.Contains($Marker)) { return }
        }
        Start-Sleep -Milliseconds 250
    }
    throw "Missing '$Marker'; see $Evidence"
}
$script:Checks = 0
# Paint what is on the screen both ways, and require the same picture.
function Test-Painting([string]$What) {
    if (-not $Gpu3D) { return }
    $script:Checks++
    Send-DesktopKey 'meta_l-shift-g'
    $Deadline = [DateTime]::UtcNow.AddSeconds($Timeout)
    while ([DateTime]::UtcNow -lt $Deadline -and -not $Runner.HasExited) {
        $Log = (Get-Content -LiteralPath $Serial -Raw) -replace "`0", ''
        if ($Log -match 'the GPU does not paint any more[^\r\n]*') { throw "$What`: $($Matches[0])" }
        $Agreed = [regex]::Matches($Log,
            'the GPU painted the screen, when asked, as the CPU did: \d+ pixels compared, (\d+) differ by more than \d+, largest difference (\d+)')
        if ($Agreed.Count -ge $script:Checks) {
            $Last = $Agreed[$Agreed.Count - 1].Groups
            Write-Host "    ok   the GPU's picture is the CPU's: $What ($($Last[1].Value) pixels differ, at most $($Last[2].Value) of 255)" -ForegroundColor DarkGray
            return
        }
        Start-Sleep -Milliseconds 250
    }
    throw "$What`: the painting was never compared; see $Evidence"
}
function Send-DesktopKey([string]$Key) {
    $Writer.WriteLine("sendkey $Key")
    Start-Sleep -Milliseconds 900
}
function Save-DesktopFrame([string]$Name) {
    Start-Sleep -Milliseconds 500
    $Ppm = Join-Path $Evidence "$Name.ppm"
    Invoke-Screendump -Writer $Writer -Path $Ppm
    Convert-PpmToPng -PpmPath $Ppm -PngPath (Join-Path $Evidence "$Name.png")
    # Only our exact capture file is disposable; keep its viewable PNG.
    Remove-Item -LiteralPath $Ppm -Force
}
try {
    # The old serial log may remain until the runner acquires its lock. Wait
    # for the new process's monitor before trusting any marker in that log.
    $Deadline = [DateTime]::UtcNow.AddSeconds(20)
    while ([DateTime]::UtcNow -lt $Deadline -and -not $Runner.HasExited) {
        try { $Connection = [Net.Sockets.TcpClient]::new('127.0.0.1', $Port); break }
        catch { Start-Sleep -Milliseconds 250 }
    }
    if ($null -eq $Connection) { throw "Runner did not open its monitor; see $Evidence" }
    $Writer = [IO.StreamWriter]::new($Connection.GetStream())
    $Writer.AutoFlush = $true
    Wait-DesktopMarker 'shell: took the strip along the bottom of the screen'
    Wait-DesktopMarker 'compositor: backdrop blur active (CPU)'
    Wait-DesktopMarker 'client: 4x MSAA resolved with per-sample depth'
    if ($Gpu3D) {
        Wait-DesktopMarker 'compositor: the GPU painted the desktop as the CPU did'
    } else {
        Wait-DesktopMarker 'compositor: no 3D device; the CPU paints the desktop'
        Send-DesktopKey 'meta_l-shift-g'
        Wait-DesktopMarker 'compositor: no GPU is painting, so there is nothing to check'
    }
    Save-DesktopFrame 'desktop'
    Send-DesktopKey 'meta_l-spc'
    Wait-DesktopMarker 'compositor: Super+Space opens the command bar'
    Wait-DesktopMarker 'launch: a window for starting things by name'
    Save-DesktopFrame 'command-bar'
    foreach ($Key in @('t', 'e', 'r')) { Send-DesktopKey $Key }
    Save-DesktopFrame 'command-search'
    Test-Painting 'the command bar, over blurred windows'
    Send-DesktopKey 'ret'
    Wait-DesktopMarker 'launch: asked for term'
    Wait-DesktopMarker 'compositor: started a terminal, and lent it the filesystem and the network'
    Save-DesktopFrame 'terminal'
    Test-Painting 'a terminal beside two windows'
    # Windows place themselves. The terminal joined the two demo windows in
    # the desk's main-and-stack layout; Super+L steps through the other two.
    Wait-DesktopMarker 'compositor: resized frame presented for client 0:'
    Send-DesktopKey 'meta_l-l'
    Wait-DesktopMarker 'wm: desk 1 layout is now Columns'
    Save-DesktopFrame 'layout-columns'
    Test-Painting 'three columns'
    Send-DesktopKey 'meta_l-l'
    Wait-DesktopMarker 'wm: desk 1 layout is now Monocle'
    Save-DesktopFrame 'layout-monocle'
    Test-Painting 'one window over the others'
    Send-DesktopKey 'meta_l-l'
    Wait-DesktopMarker 'wm: desk 1 layout is now Main and stack'
    Send-DesktopKey 'meta_l-ret'
    Wait-DesktopMarker 'compositor: Super+Enter makes the focused window main'
    Wait-DesktopMarker 'wm: made the focused window main'
    Save-DesktopFrame 'layout-main'
    Send-DesktopKey 'meta_l-f'
    Wait-DesktopMarker 'wm: maximized focused window'
    Save-DesktopFrame 'wm-maximized'
    Test-Painting 'a maximized window'
    Send-DesktopKey 'meta_l-f'
    Wait-DesktopMarker 'wm: restored window size'
    Send-DesktopKey 'meta_l-shift-right'
    Wait-DesktopMarker 'wm: moved focused window'
    Send-DesktopKey 'meta_l-shift-l'
    Wait-DesktopMarker 'wm: resized focused window'
    Test-Painting 'a window moved and resized over another'
    Send-DesktopKey 'meta_l-shift-q'
    Wait-DesktopMarker 'compositor: Super+Shift+Q requested closing'
    Wait-DesktopMarker 'term: accepted decoration close'
    Send-DesktopKey 'meta_l-t'
    Wait-DesktopMarker 'compositor: Super+T opens a terminal'
    # Nine desks: send the new terminal to desk 2, look at it there, return.
    Send-DesktopKey 'meta_l-shift-2'
    Wait-DesktopMarker 'wm: sent a window to desk 2'
    Save-DesktopFrame 'desk-1-after-send'
    Send-DesktopKey 'meta_l-2'
    Wait-DesktopMarker 'wm: switched to desk 2'
    Save-DesktopFrame 'desk-2'
    Test-Painting 'another desk'
    Send-DesktopKey 'meta_l-1'
    Wait-DesktopMarker 'wm: switched to desk 1'
    Send-DesktopKey 'meta_l-m'
    Wait-DesktopMarker 'wm: minimized focused window'
    Test-Painting 'a window put away'
    Send-DesktopKey 'meta_l-shift-m'
    Wait-DesktopMarker 'wm: restored hidden windows'
    Send-DesktopKey 'meta_l-shift-t'
    Wait-DesktopMarker 'wm: automatic tiling disabled'
    Send-DesktopKey 'meta_l-shift-t'
    Wait-DesktopMarker 'wm: automatic tiling enabled'
    Wait-DesktopMarker 'wm: tiled visible windows'
    Save-DesktopFrame 'wm-tiled'
    Test-Painting 'windows brought back and tiled'
    # The Control Center. Its switches are put back as they were found, so
    # the disk's settings keep their values.
    Send-DesktopKey 'meta_l-c'
    Wait-DesktopMarker 'compositor: opened the Control Center, and lent it the settings'
    Wait-DesktopMarker 'control: Control Center open'
    Save-DesktopFrame 'control-center'
    Test-Painting 'the Control Center'
    Send-DesktopKey 'right'
    Send-DesktopKey 'ret'
    Wait-DesktopMarker 'control: night shift on'
    Save-DesktopFrame 'night-shift'
    Test-Painting 'Night Shift'
    Send-DesktopKey 'ret'
    Wait-DesktopMarker 'control: night shift off'
    Send-DesktopKey 'down'
    Send-DesktopKey 'down'
    Send-DesktopKey 'left'
    Wait-DesktopMarker 'control: saved display.brightness = 90'
    Save-DesktopFrame 'brightness'
    Test-Painting 'brightness at 90'
    Send-DesktopKey 'right'
    Wait-DesktopMarker 'control: saved display.brightness = 100'
    Send-DesktopKey 'up'
    Send-DesktopKey 'right'
    Send-DesktopKey 'ret'
    Wait-DesktopMarker 'control: asked for sett'
    Wait-DesktopMarker 'compositor: started the settings, and lent them the settings'
    Wait-DesktopMarker 'settings: detected device inventory loaded'
    Save-DesktopFrame 'appearance'
    Test-Painting 'the Appearance window'
    # Glass larger than is ever blurred, which is painted by another rule.
    Send-DesktopKey 'meta_l-f'
    Start-Sleep -Milliseconds 1500
    Save-DesktopFrame 'glass-maximized'
    Test-Painting 'a glass window too large to blur'
    Send-DesktopKey 'meta_l-f'
    for ($Index = 0; $Index -lt 12; $Index++) { Send-DesktopKey 'down' }
    Save-DesktopFrame 'detected-devices'
    Send-DesktopKey 'meta_l-shift-q'
    Send-DesktopKey 'meta_l-spc'
    foreach ($Key in @('n', 'e', 'x')) { Send-DesktopKey $Key }
    Save-DesktopFrame 'window-search'
    Send-DesktopKey 'ret'
    Wait-DesktopMarker 'launch: asked to switch to an open window'
    Wait-DesktopMarker 'compositor: command bar switched to an existing window'
    # Lock from the Control Center; a wrong password stays locked and the
    # account's password (the configured test disk's) unlocks.
    # Super+C is a toggle: open, close, and open again.
    Send-DesktopKey 'meta_l-c'
    Start-Sleep -Milliseconds 1200
    Send-DesktopKey 'meta_l-c'
    Wait-DesktopMarker 'compositor: closed the Control Center'
    Wait-DesktopMarker 'control: dismissed'
    Send-DesktopKey 'meta_l-c'
    Start-Sleep -Milliseconds 1200
    foreach ($Key in @('home', 'down', 'down', 'down', 'ret')) { Send-DesktopKey $Key }
    Wait-DesktopMarker 'control: asked for lock'
    Wait-DesktopMarker 'compositor: the screen is locked'
    Save-DesktopFrame 'locked'
    foreach ($Key in @('x', 'y', 'ret')) { Send-DesktopKey $Key }
    Wait-DesktopMarker 'compositor: lock: wrong password'
    Save-DesktopFrame 'lock-wrong'
    foreach ($Key in @('p', 'a', 's', 's', 'w', 'o', 'r', 'd', 'ret')) { Send-DesktopKey $Key }
    Wait-DesktopMarker 'compositor: unlocked'
    Save-DesktopFrame 'unlocked'
    Test-Painting 'the desktop after unlocking'
    $By = if ($Gpu3D) { 'GPU' } else { 'CPU' }
    Wait-DesktopMarker "repaints by the $By,"
    ((Get-Content -LiteralPath $Serial -Raw) -replace "`0", '') -split "`r?`n" |
        Where-Object { $_ -match "repaints by the $By," } |
        ForEach-Object { Write-Host "    $($_.Trim())" -ForegroundColor Cyan }
    $Writer.WriteLine('quit')
    if (-not $Runner.WaitForExit(15000)) { throw 'Runner did not stop after monitor quit' }
    if ($Runner.ExitCode -ne 0) { throw "run.ps1 failed (exit $($Runner.ExitCode)); see $Evidence" }
    Write-Host "PASS: native AA, blur, three tiling layouts, make-main, nine desks, maximize/restore/move/resize/minimize, Control Center, password lock, launch, switching and appearance; painted by the $By; $Evidence"
} finally {
    if ($null -ne $Writer) {
        if (-not $Runner.HasExited) { try { $Writer.WriteLine('quit') } catch { } }
        $Writer.Dispose()
    }
    if ($null -ne $Connection) { $Connection.Dispose() }
    if (-not $Runner.HasExited) {
        if (-not $Runner.WaitForExit(15000)) { $Runner.Kill(); $Runner.WaitForExit(5000) | Out-Null }
    }
    if (Test-Path -LiteralPath $Serial) { Copy-Item -LiteralPath $Serial -Destination (Join-Path $Evidence 'serial.log') }
}
