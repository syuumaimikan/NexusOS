<#
.SYNOPSIS
    Cross-builds Mesa's OpenGL for the host's GPU, for Linux programs.

.DESCRIPTION
    EGL, GBM and the virgl driver, from the pinned Mesa 23.3.6 source and against
    Debian's glibc 2.36, whose own files build-glibc-runtime.ps1 fetches. A
    program that uses it draws through /dev/dri/renderD128, which is there when
    the machine has the paravirtual 3D device (run.ps1 -Gpu3D).

    The first build fetches Zig, Mesa, libdrm, winflexbison and the Python
    packages Meson needs, each pinned, into build/toolchains and build/mesa.

.PARAMETER WithI386
    Build the thirty-two bit libraries as well, which Steam's client needs.
#>
[CmdletBinding()]
param([switch]$SkipPosixBuild, [switch]$WithI386)
$ErrorActionPreference = 'Stop'
$Repo = Split-Path -Parent $PSScriptRoot
if (-not $SkipPosixBuild) { & (Join-Path $PSScriptRoot 'build-posix-runtime.ps1') }
$Widths = @('x86_64')
if ($WithI386) { $Widths += 'i386' }
& python (Join-Path $Repo 'tools/nexus-runtime/build-gl.py') @Widths
if ($LASTEXITCODE) { throw 'building OpenGL for the GPU failed' }
