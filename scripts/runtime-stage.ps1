# Shared staging for normal images and disposable runtime tests. Dot-source.
function Publish-PosixRuntime {
    param([Parameter(Mandatory)][string]$ProgramDir, [switch]$WithWayland, [switch]$WithMesa, [switch]$WithGlibc, [switch]$WithVulkan, [switch]$WithGlibc32, [switch]$WithSteam)
    $RuntimeRepo = Split-Path -Parent $PSScriptRoot
    $RuntimeDir = Join-Path $RuntimeRepo 'build/runtime'
    $RuntimeEntries = @(
        @('musl-static', 'musl.lx', '/usr/bin/musl-probe'),
        @('musl-threads', 'mthread.lx', '/usr/bin/musl-threads'),
        @('musl-dynamic', 'mdyn.lx', '/usr/bin/musl-dynamic'),
        @('ld-musl-x86_64.so.1', 'muslld.lx', '/lib/ld-musl-x86_64.so.1'),
        @('libnexus-probe.so', 'mlib.lx', '/usr/lib/libnexus-probe.so')
    )
    if ($WithWayland) {
        $RuntimeEntries += @(
            @('wayland/libwayland-client.so.0', 'mwl.lx', '/usr/lib/libwayland-client.so.0'),
            @('wayland/libffi.so.8', 'mffi.lx', '/usr/lib/libffi.so.8'),
            @('wayland/wayland-client', 'wlc.lx', '/usr/bin/wayland-client')
        )
    }
    if ($WithMesa) {
        $RuntimeEntries += @(
            @('libOSMesa.so.8', 'mosm.lx', '/usr/lib/libOSMesa.so.8'),
            @('mesa-probe', 'mesa.lx', '/usr/bin/mesa-probe')
        )
        if ($WithWayland) { $RuntimeEntries[7][0] = 'wayland/mesa-wayland-client' }
    }
    if ($WithGlibc) {
        $RuntimeEntries += @(
            @('glibc/glibc-basic', 'gbase.lx', '/usr/bin/glibc-probe'),
            @('glibc/glibc-threads', 'gthread.lx', '/usr/bin/glibc-threads'),
            @('glibc/glibc-dynamic', 'gdyn.lx', '/usr/bin/glibc-dynamic'),
            @('glibc/libnexus-glibc-probe.so', 'glib.lx', '/usr/lib/libnexus-glibc-probe.so'),
            @('glibc/amd64/ld-linux-x86-64.so.2', 'gld.lx', '/lib64/ld-linux-x86-64.so.2')
        )
        $GlibcIndex = 0
        foreach ($GlibcName in @('libc.so.6','libm.so.6','libdl.so.2','libpthread.so.0','librt.so.1','libresolv.so.2','libnss_dns.so.2','libnss_files.so.2')) {
            $RuntimeEntries += ,@("glibc/amd64/$GlibcName", "gnu$GlibcIndex.lx", "/lib/x86_64-linux-gnu/$GlibcName")
            $GlibcIndex++
        }
    }
    if ($WithGlibc32) {
        $RuntimeEntries += @(
            @('glibc/i386/glibc-basic', 'g32base.lx', '/usr/bin/glibc32-probe'),
            @('glibc/i386/glibc-dynamic', 'g32dyn.lx', '/usr/bin/glibc32-dynamic'),
            @('glibc/i386/glibc-threads', 'g32thrd.lx', '/usr/bin/glibc32-threads'),
            @('glibc/i386/libnexus-glibc-probe.so', 'g32lib.lx', '/usr/lib/i386-linux-gnu/libnexus-glibc-probe.so'),
            @('glibc/i386/ld-linux.so.2', 'g32ld.lx', '/lib/ld-linux.so.2')
        )
        $GlibcIndex = 0
        foreach ($GlibcName in @('libc.so.6','libm.so.6','libdl.so.2','libpthread.so.0','librt.so.1','libresolv.so.2','libnss_dns.so.2','libnss_files.so.2')) {
            $RuntimeEntries += ,@("glibc/i386/$GlibcName", "gnu32$GlibcIndex.lx", "/lib/i386-linux-gnu/$GlibcName")
            $GlibcIndex++
        }
    }
    if ($WithVulkan) {
        $RuntimeEntries += @(
            @('libvk_swiftshader.so', 'vswift.lx', '/usr/lib/libvk_swiftshader.so'),
            @('vulkan-probe', 'vulkan.lx', '/usr/bin/vulkan-probe')
        )
    }
    $RuntimeEntries += ,@('musl-exit-group', 'mexit.lx', '/usr/bin/musl-exit-group')
    if ($WithGlibc) { $RuntimeEntries += ,@('glibc/glibc-exit-group', 'gexit.lx', '/usr/bin/glibc-exit-group') }
    if ($WithGlibc32) { $RuntimeEntries += ,@('glibc/i386/glibc-exit-group', 'g32exit.lx', '/usr/bin/glibc32-exit-group') }
    $RuntimeNotice = [IO.File]::ReadAllText((Join-Path $RuntimeRepo 'tools/nexus-runtime/notices/musl.txt'))
    if ($WithGlibc -or $WithGlibc32) { $RuntimeNotice += "`n`n" + [IO.File]::ReadAllText((Join-Path $RuntimeDir 'glibc/amd64/NOTICE')) }
    if ($WithVulkan) { $RuntimeNotice += "`n`n" + [IO.File]::ReadAllText((Join-Path $RuntimeDir 'swiftshader-notice.txt')) }
    if ($WithWayland) {
        foreach ($NoticeName in @('wayland', 'libffi')) {
            $RuntimeNotice += "`n`n" + [IO.File]::ReadAllText((Join-Path $RuntimeRepo "tools/nexus-runtime/notices/$NoticeName.txt"))
        }
    }
    if ($WithMesa) {
        $RuntimeNotice += "`n`n" + [IO.File]::ReadAllText((Join-Path $RuntimeDir 'mesa-notice.txt'))
    }
    [IO.File]::WriteAllText((Join-Path $ProgramDir 'mnotice.txt'), $RuntimeNotice, [Text.UTF8Encoding]::new($false))
    $RuntimeManifest = Join-Path $ProgramDir 'linux.lst'
    $RuntimeText = [IO.File]::ReadAllText($RuntimeManifest)
    foreach ($RuntimeEntry in $RuntimeEntries) {
        $RuntimeSource = Get-Item -LiteralPath (Join-Path $RuntimeDir $RuntimeEntry[0])
        if ($RuntimeSource.Length -gt 64MB) { throw "Runtime file exceeds NexusFS's 64 MiB limit: $($RuntimeSource.FullName)" }
        Copy-Item -LiteralPath (Join-Path $RuntimeDir $RuntimeEntry[0]) -Destination (Join-Path $ProgramDir $RuntimeEntry[1]) -Force
        # Exactly one entry per destination, including replacing the old fixture.
        $RuntimePattern = '(?m)^\S+\s+' + [regex]::Escape($RuntimeEntry[2]) + '\s*$'
        $RuntimeText = [regex]::Replace($RuntimeText, $RuntimePattern, '')
        $RuntimeText = $RuntimeText.TrimEnd() + "`nBIN/" + $RuntimeEntry[1].ToUpperInvariant() + ' ' + $RuntimeEntry[2] + "`n"
    }
    if ($WithSteam) {
        $SteamRoot = Join-Path $RuntimeDir 'steam'
        $SteamMetadata = Get-Content -LiteralPath (Join-Path $SteamRoot 'manifest.json') -Raw | ConvertFrom-Json
        if ($SteamMetadata.version -ne '1:1.0.0.87' -or
            $SteamMetadata.package_sha256 -ne '765aba9a0ed339a50226ceb614fcc9879a991ba184098bc8de920efb12c714a4') {
            throw 'Steam package provenance is not the reviewed Valve release'
        }
        $SteamEntries = @(
            @('steam', 'steam32.lx', '/usr/lib/steam/ubuntu12_32/steam'),
            @('bootstrap.tar.xz', 'steamboot.lx', '/usr/lib/steam/bootstraplinux_ubuntu12_32.tar.xz'),
            @('steam.sh', 'steamsh.txt', '/usr/lib/steam/steam.sh'),
            @('crashhandler.so', 'smcrash.lx', '/usr/lib/steam/ubuntu12_32/crashhandler.so'),
            @('libgcc_s.so.1', 'smgcc.lx', '/usr/lib/steam/ubuntu12_32/steam-runtime/lib/i386-linux-gnu/libgcc_s.so.1'),
            @('libstdc++.so.6', 'smcpp.lx', '/usr/lib/steam/ubuntu12_32/steam-runtime/usr/lib/i386-linux-gnu/libstdc++.so.6'),
            @('copyright.txt', 'smnotice.txt', '/usr/share/doc/steam-launcher/copyright')
        )
        foreach ($SteamEntry in $SteamEntries) {
            $Source = Join-Path $SteamRoot $SteamEntry[0]
            $Evidence = $SteamMetadata.files.($SteamEntry[0])
            if (-not (Test-Path -LiteralPath $Source) -or -not $Evidence) {
                throw "Verified Steam runtime file is missing: $($SteamEntry[0])"
            }
            $File = Get-Item -LiteralPath $Source
            $Digest = (Get-FileHash -LiteralPath $Source -Algorithm SHA256).Hash.ToLowerInvariant()
            if ($File.Length -ne $Evidence.bytes -or $Digest -ne $Evidence.sha256) {
                throw "Steam runtime file digest mismatch: $($SteamEntry[0])"
            }
            if ($File.Length -gt 64MB) { throw "Steam runtime file exceeds NexusFS's 64 MiB limit: $Source" }
            Copy-Item -LiteralPath $Source -Destination (Join-Path $ProgramDir $SteamEntry[1]) -Force
            $RuntimePattern = '(?m)^\S+\s+' + [regex]::Escape($SteamEntry[2]) + '\s*$'
            $RuntimeText = [regex]::Replace($RuntimeText, $RuntimePattern, '')
            $RuntimeText = $RuntimeText.TrimEnd() + "`nBIN/" + $SteamEntry[1].ToUpperInvariant() + ' ' + $SteamEntry[2] + "`n"
        }
    }
    foreach ($RuntimeAlias in @('/lib/libc.so', '/usr/lib/libc.musl-x86_64.so.1')) {
        $RuntimeText = [regex]::Replace($RuntimeText, '(?m)^\S+\s+' + [regex]::Escape($RuntimeAlias) + '\s*$', '')
        $RuntimeText = $RuntimeText.TrimEnd() + "`nBIN/MUSLLD.LX $RuntimeAlias`n"
    }
    $RuntimeText = [regex]::Replace($RuntimeText, '(?m)^\S+\s+/usr/share/nexus-runtime/NOTICE\s*$', '')
    $RuntimeText = $RuntimeText.TrimEnd() + "`nBIN/MNOTICE.TXT /usr/share/nexus-runtime/NOTICE`n"
    [IO.File]::WriteAllText($RuntimeManifest, $RuntimeText, [Text.UTF8Encoding]::new($false))
}

# Mesa's OpenGL for the host's GPU, beside the glibc it was linked against,
# which `Publish-PosixRuntime -WithGlibc` puts there.
function Publish-GlRuntime {
    param([Parameter(Mandatory)][string]$ProgramDir, [string[]]$Width = @('x86_64'))
    $Runtime = Join-Path (Split-Path -Parent $PSScriptRoot) 'build/runtime'
    $Manifest = Join-Path $ProgramDir 'linux.lst'
    $Text = [IO.File]::ReadAllText($Manifest)
    foreach ($One in $Width) {
        $Is32 = $One -eq 'i386'
        $Folder = if ($Is32) { '/usr/lib/i386-linux-gnu' } else { '/usr/lib/x86_64-linux-gnu' }
        # Names on the EFI partition are eight letters and three.
        $Tag = if ($Is32) { 'gl3' } else { 'gl6' }
        $Entries = @(
            @('libEGL.so.1', 'egl', "$Folder/libEGL.so.1"),
            @('libgbm.so.1', 'gbm', "$Folder/libgbm.so.1"),
            @('libGLESv2.so.2', 'es2', "$Folder/libGLESv2.so.2"),
            @('libglapi.so.0', 'api', "$Folder/libglapi.so.0"),
            @('libdrm.so.2', 'drm', "$Folder/libdrm.so.2"),
            @('virtio_gpu_dri.so', 'dri', "$Folder/dri/virtio_gpu_dri.so"),
            @('gl-probe', 'prb', $(if ($Is32) { '/usr/bin/gl-probe32' } else { '/usr/bin/gl-probe' }))
        )
        foreach ($Entry in $Entries) {
            $Source = Get-Item -LiteralPath (Join-Path $Runtime "gl/$One/$($Entry[0])")
            if ($Source.Length -gt 64MB) { throw "Runtime file exceeds NexusFS's 64 MiB limit: $($Source.FullName)" }
            $Short = "$Tag$($Entry[1]).lx"
            Copy-Item -LiteralPath $Source.FullName -Destination (Join-Path $ProgramDir $Short) -Force
            $Text = [regex]::Replace($Text, '(?m)^\S+\s+' + [regex]::Escape($Entry[2]) + '\s*$', '')
            $Text = $Text.TrimEnd() + "`nBIN/" + $Short.ToUpperInvariant() + ' ' + $Entry[2] + "`n"
        }
    }
    [IO.File]::WriteAllText($Manifest, $Text, [Text.UTF8Encoding]::new($false))
    $Notice = Join-Path $ProgramDir 'mnotice.txt'
    foreach ($Name in 'mesa-notice.txt', 'gl/libdrm-notice.txt') {
        [IO.File]::AppendAllText($Notice, "`n`n" + [IO.File]::ReadAllText((Join-Path $Runtime $Name)), [Text.UTF8Encoding]::new($false))
    }
}
