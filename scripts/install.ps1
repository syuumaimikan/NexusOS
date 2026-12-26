<#
.SYNOPSIS
    Installs NexusOS onto a drive so it can boot on real hardware.

.DESCRIPTION
    NexusOS already boots in QEMU (scripts/run.ps1). To boot on real hardware
    the bootloader and kernel have to live on an EFI System Partition, and the
    machine's disk image has to be written to a target drive. This script does
    exactly that, and nothing more.

    By default it is read-only: it verifies that the build output is complete
    and lists the drives it could install to. No drive is touched unless you
    pass -TargetDrive and -Confirm together.

    Two destinations are needed:

    * -EspDrive: a drive letter of a FAT32 EFI System Partition. The firmware
      boots \EFI\BOOT\BOOTX64.EFI from it, which loads \nexus\kernel.elf.
    * -DiskDrive: a drive letter of the whole target disk. build/nexus-disk.img
      (a GPT image: a FAT32 program partition plus the NexusFS store) is written
      to it in full, so it replaces whatever was on that disk.

    Run scripts/build.ps1 first so that build/esp and build/nexus-disk.img exist.

.PARAMETER EspDrive
    Drive letter (e.g. D:) of the FAT32 EFI System Partition to receive the
    bootloader and kernel. Required together with -DiskDrive and -Confirm.

.PARAMETER DiskDrive
    Drive letter (e.g. E:) of the whole disk to receive the NexusOS disk image.
    Everything on it is replaced. Required together with -EspDrive and -Confirm.

.PARAMETER Confirm
    Required to actually write. Without it the script only verifies output and
    lists drives. There is no undo for writing a disk image.

.PARAMETER BuildDirectory
    Build directory containing the ESP and disk image. Defaults to build.

#>
[CmdletBinding()]
param(
    [string]$EspDrive,
    [string]$DiskDrive,
    [switch]$Confirm,
    [string]$BuildDirectory = 'build'
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

. (Join-Path $PSScriptRoot 'maintenance.ps1')

$RepoRoot = Split-Path -Parent $PSScriptRoot
$BuildDir = if ([IO.Path]::IsPathRooted($BuildDirectory)) { $BuildDirectory } else { Join-Path $RepoRoot $BuildDirectory }
$EspDir = Join-Path $BuildDir 'esp'
$DiskImage = Join-Path $BuildDir 'nexus-disk.img'

Write-Host 'NexusOS real-hardware install' -ForegroundColor Cyan
Write-Host ''

# -- verify the build output is complete --------------------------------------

$bootEfi = Join-Path $EspDir 'EFI\BOOT\BOOTX64.EFI'
$kernelElf = Join-Path $EspDir 'nexus\kernel.elf'

$missing = @()
if (-not (Test-Path -LiteralPath $bootEfi)) { $missing += $bootEfi }
if (-not (Test-Path -LiteralPath $kernelElf)) { $missing += $kernelElf }
if (-not (Test-Path -LiteralPath $DiskImage)) { $missing += $DiskImage }

if ($missing.Count -gt 0) {
    Write-Host 'Build output is incomplete; run scripts/build.ps1 first.' -ForegroundColor Red
    foreach ($m in $missing) { Write-Host "  missing: $m" -ForegroundColor DarkGray }
    exit 1
}

Write-Host "Build output complete:" -ForegroundColor Gray
Write-Host "  bootloader : $bootEfi"
Write-Host "  kernel     : $kernelElf"
Write-Host "  disk image : $DiskImage"
Write-Host ""

# -- list drives (read-only) --------------------------------------------------

Write-Host 'Drives the installer can target:' -ForegroundColor Gray
$volumes = @()
$error = $null
try {
    $volumes = Get-Volume -ErrorAction Stop
} catch {
    $error = $_.Exception.Message
}
if ($null -ne $error -or $volumes.Count -eq 0) {
    Write-Host "  (could not enumerate volumes: $error)" -ForegroundColor DarkGray
} else {
    foreach ($v in $volumes) {
        $letter = if ($v.DriveLetter) { "$($v.DriveLetter):" } else { '(no drive letter)' }
        $size = if ($v.Size -gt 0) { [math]::Round($v.Size / 1GB, 2) } else { '?' }
        $fs = if ($v.FileSystem) { $v.FileSystem } else { 'raw' }
        Write-Host "  $letter  $size GB  $fs  $($v.FileSystemLabel)" -ForegroundColor DarkGray
    }
}
Write-Host ""

# -- refuse to do anything destructive without an explicit target + confirm ----

if (-not $Confirm) {
    Write-Host 'Nothing was written. To install for real, rerun with:' -ForegroundColor Cyan
    Write-Host "  .\scripts\install.ps1 -EspDrive <ESP letter> -DiskDrive <disk letter> -Confirm" -ForegroundColor Gray
    Write-Host ''
    Write-Host 'After installing, boot the target machine and choose the NexusOS entry from' -ForegroundColor Cyan
    Write-Host 'the firmware boot menu. The first boot shows the first-run setup wizard.' -ForegroundColor Gray
    exit 0
}

# Both targets are required for a real install.
if (-not $EspDrive) { throw '-EspDrive is required with -Confirm' }
if (-not $DiskDrive) { throw '-DiskDrive is required with -Confirm' }

# Normalise drive letters to a rooted path QEMU/Windows can write.
$espRoot = if ($EspDrive -match '^[a-zA-Z]:$') { "$EspDrive\" } else { throw "invalid -EspDrive: $EspDrive (expected a drive letter like D:)" }
$diskRoot = if ($DiskDrive -match '^[a-zA-Z]:$') { "\\.\${DiskDrive}:" } else { throw "invalid -DiskDrive: $DiskDrive (expected a drive letter like E:)" }

Write-Host "About to install NexusOS:" -ForegroundColor Yellow
Write-Host "  ESP partition : $espRoot  (bootloader + kernel)"
Write-Host "  target disk   : $diskRoot  (entire disk replaced by nexus-disk.img)"
Write-Host ''
Write-Host 'This erases everything on the target disk. The ESP partition must be FAT32.' -ForegroundColor Yellow
Write-Host ''

# -- copy the bootloader and kernel onto the ESP partition --------------------

Write-Host "==> Staging bootloader and kernel on $espRoot" -ForegroundColor Cyan
$espEfiDir = Join-Path $espRoot 'EFI\BOOT'
$espNexusDir = Join-Path $espRoot 'nexus'
New-Item -ItemType Directory -Force -Path $espEfiDir | Out-Null
New-Item -ItemType Directory -Force -Path $espNexusDir | Out-Null
Copy-Item $bootEfi (Join-Path $espEfiDir 'BOOTX64.EFI') -Force
Copy-Item $kernelElf (Join-Path $espNexusDir 'kernel.elf') -Force
Write-Host '    bootloader and kernel staged.' -ForegroundColor Gray

# -- write the disk image to the target disk ----------------------------------

Write-Host "==> Writing NexusOS disk image to $diskRoot (this replaces the whole disk)" -ForegroundColor Cyan
$imageBytes = [System.IO.File]::ReadAllBytes($DiskImage)
$diskStream = [System.IO.File]::Open($diskRoot, [System.IO.FileMode]::Open, [System.IO.FileAccess]::ReadWrite, [System.IO.FileShare]::None)
try {
    $written = 0
    while ($written -lt $imageBytes.Length) {
        $chunk = $imageBytes[$written..([math]::Min($written + 64 * 1024 * 1024, $imageBytes.Length) - 1)]
        $diskStream.Write($chunk, 0, $chunk.Length)
        $written += $chunk.Length
    }
    $diskStream.Flush()
    Write-Host "    wrote $written bytes to $diskRoot." -ForegroundColor Gray
} finally {
    $diskStream.Dispose()
}

Write-Host ''
Write-Host 'Installation complete.' -ForegroundColor Green
Write-Host 'Boot the target machine and select NexusOS from the firmware boot menu.' -ForegroundColor Gray
Write-Host 'The first boot shows the first-run setup wizard.' -ForegroundColor Gray
