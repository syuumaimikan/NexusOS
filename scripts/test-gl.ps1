<#
.SYNOPSIS
    Runs real OpenGL on the host's GPU inside NexusOS: Mesa's virgl driver, in a
    program built for Linux.

.DESCRIPTION
    Boots a small disposable disk whose first program runs tools/nexus-runtime/gl.c,
    linked with Mesa's own EGL, GBM and driver and with Debian's glibc. It asks
    for an OpenGL 3.3 core context on /dev/dri/renderD128, draws GLSL triangles
    with depth, draws them again with 4x anti-aliasing, and checks the pixels it
    reads back each time.

    This is QEMU's virgl on the host's OpenGL. It is not a native driver for the
    host's graphics card.

    Needs the normal OS build first. Building the runtime fetches pinned
    sources; -SkipRuntimeBuild uses what is there.

.PARAMETER WithI386
    Run the thirty-two bit build of the same program too.
#>
[CmdletBinding()]
param([int]$Timeout = 240, [switch]$SkipRuntimeBuild, [switch]$WithI386)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
. (Join-Path $PSScriptRoot 'stage.ps1')
. (Join-Path $PSScriptRoot 'qemu.ps1')
. (Join-Path $PSScriptRoot 'runtime-stage.ps1')
. (Join-Path $PSScriptRoot 'private-machine.ps1')
. (Join-Path $PSScriptRoot 'maintenance.ps1')
Invoke-NexusCleanup
$Repo = Split-Path -Parent $PSScriptRoot
if (-not $SkipRuntimeBuild) {
    & (Join-Path $PSScriptRoot 'build-gl-runtime.ps1') -WithI386:$WithI386
    & (Join-Path $PSScriptRoot 'build-glibc-runtime.ps1') -WithI386:$WithI386
}
$Run = Join-Path $Repo ('build/runtime-test-' + [guid]::NewGuid().ToString('N'))
$Programs = Join-Path $Run 'programs'
$Esp = Join-Path $Run 'esp'
Register-NexusDisposableRun -Directory $Run
New-Item -ItemType Directory -Force $Programs | Out-Null
Copy-Item (Join-Path $Repo 'build/programs/*') $Programs -Recurse
Publish-PosixRuntime -ProgramDir $Programs -WithGlibc -WithGlibc32:$WithI386
$Widths = @('x86_64')
if ($WithI386) { $Widths += 'i386' }
Publish-GlRuntime -ProgramDir $Programs -Width $Widths
Push-Location $Repo
try {
    $Features = 'runtime-gl-probe'
    if ($WithI386) { $Features += ',runtime-glibc32-probe' }
    & cargo kernel --release --offline
    if ($LASTEXITCODE) { throw 'kernel build failed' }
    & cargo build --release --offline -p nexus-init --bin nexus-runtime-probe --target targets/x86_64-nexus-user.json '-Zbuild-std=core,compiler_builtins,alloc' '-Zbuild-std-features=compiler-builtins-mem' --features $Features
    if ($LASTEXITCODE) { throw 'probe build failed' }
} finally { Pop-Location }
Publish-Program -Elf (Join-Path $Repo 'target/x86_64-nexus-user/release/nexus-runtime-probe') -ProgramDir $Programs -Name 'init.elf' | Out-Null
Publish-Esp -BootEfi (Join-Path $Repo 'build/esp/EFI/BOOT/BOOTX64.EFI') -KernelElf (Join-Path $Repo 'target/x86_64-nexus/release/nexus-kernel') -EspDir $Esp | Out-Null
$GlSizes = @{ SizeMiB = 512; FatMiB = 192 }
& (Join-Path $PSScriptRoot 'make-disk.ps1') -Output (Join-Path $Run 'nexus-disk.img') -ProgramDir $Programs -SizeMiB $GlSizes.SizeMiB -FatMiB $GlSizes.FatMiB
# Make the normal disk-size assertion describe this test's intentionally small disk.
function Get-NexusDiskSizes { return $GlSizes }
$Qemu = (Get-Command qemu-system-x86_64).Source
$Share = Join-Path (Split-Path $Qemu -Parent) 'share'
$Code = Join-Path $Run 'code.fd'
$Vars = Join-Path $Run 'vars.fd'
Copy-Item (Join-Path $Share 'edk2-x86_64-code.fd') $Code
Copy-Item (Join-Path $Share 'edk2-i386-vars.fd') $Vars
$Serial = Join-Path $Run 'serial.log'
$QemuArgs = Get-NexusQemuArgs -BuildDir $Run -EspDir $Esp -FirmwareCode $Code -FirmwareVars $Vars -SerialLog $Serial -MonitorPort (Get-FreeMonitorPort) -HostHttpPort (Get-FreeMonitorPort -From 35000 -To 36000) -Memory '2G' -Headless -Gpu3D
$Process = Start-NexusQemu -Executable $Qemu -Arguments $QemuArgs -ErrorLog (Join-Path $Run 'qemu-error.log')
$Log = ''
try {
    $Deadline = [DateTime]::UtcNow.AddSeconds($Timeout)
    while ([DateTime]::UtcNow -lt $Deadline -and -not $Process.HasExited) {
        Start-Sleep -Milliseconds 500
        if (-not (Test-Path $Serial)) { continue }
        $Log = (Get-Content $Serial -Raw -Encoding UTF8) -replace "`0", ''
        if ($Log -match 'runtime-probe: (FAIL|PANIC|PASS all)|gl-probe: FAIL|KERNEL PANIC|the system has been halted') { break }
    }
} finally {
    if (-not $Process.HasExited) { try { $Process.Kill() } catch { } }
    $Process.WaitForExit(5000) | Out-Null
}
# A libc's writes reach the log in pieces; join them before looking.
$Guest = [regex]::Replace($Log, '\r?\n\[linux\] \S+ wrote: ', "`n")
$Guest -split "`n" | Where-Object { $_ -match 'gl-probe:|\[drm \]' } | ForEach-Object { Write-Host "    $($_.Trim())" }
$Times = $Widths.Count
foreach ($Expected in @(
        'PASS GLSL triangles with depth, drawn by the host''s GPU',
        'PASS occlusion queries, and draws that depend on them',
        'PASS sRGB targets',
        'PASS a geometry shader',
        'PASS 4x multisample anti-aliasing',
        'PASS real OpenGL on the host''s GPU')) {
    $Seen = [regex]::Matches($Guest, [regex]::Escape("gl-probe: $Expected")).Count
    if ($Seen -ne $Times) { throw "'$Expected' was said $Seen time(s), not $Times; see $Serial" }
}
if (-not $Log.Contains('runtime-probe: PASS all configured runtimes')) { throw "the probe did not finish; see $Serial" }
Write-Host "PASS: Mesa's OpenGL 3.3 on the host's GPU through /dev/dri ($($Widths -join ', '))"
