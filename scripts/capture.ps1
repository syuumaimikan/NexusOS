<#
.SYNOPSIS
    Screen capture helpers shared by the screenshot scripts.

.DESCRIPTION
    Dot-source this from a script that has QEMU's monitor open:

        . (Join-Path $PSScriptRoot 'capture.ps1')

    Nothing here starts or stops QEMU; the caller owns the process.
#>

Set-StrictMode -Version Latest

# Wait for a file to appear and stop growing.
#
# A screendump at this resolution is about seven megabytes, and how long QEMU
# takes to write it depends on the host. Polling for a size that has stopped
# changing says the capture is finished; a fixed sleep only says a plausible
# interval has passed, and would hand a half-written PPM to the converter on a
# busy machine.
function Wait-ForStableFile {
    param(
        [Parameter(Mandatory = $true)][string]$Path,
        [int]$TimeoutSeconds = 20
    )

    $previous = -1
    $stable = 0
    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)

    while ((Get-Date) -lt $deadline) {
        Start-Sleep -Milliseconds 250
        if (-not (Test-Path $Path)) { continue }

        $size = (Get-Item $Path).Length
        if ($size -gt 0 -and $size -eq $previous) {
            $stable++
            # Two consecutive equal readings, half a second apart. One is not
            # enough: the writer can be paused between blocks.
            if ($stable -ge 2) {
                # And the writer has let go of it. All the bytes can be there
                # while QEMU still holds the file, and reading it then fails.
                # Sharing only reads is what makes this say so.
                try {
                    [System.IO.File]::Open($Path, [System.IO.FileMode]::Open,
                        [System.IO.FileAccess]::Read, [System.IO.FileShare]::Read).Dispose()
                    return $true
                } catch [System.IO.IOException] { }
            }
        } else {
            $stable = 0
        }
        $previous = $size
    }
    return $false
}

# Capture the guest's display to a PPM through an open QEMU monitor.
function Invoke-Screendump {
    param(
        [Parameter(Mandatory = $true)]$Writer,
        [Parameter(Mandatory = $true)][string]$Path
    )

    if (Test-Path $Path) { Remove-Item $Path -Force }

    # HMP splits command words on spaces. Quoted forward-slash paths work on
    # Windows as well and do not turn path backslashes into escape sequences.
    $monitorPath = $Path.Replace('\', '/').Replace('"', '\"')
    $Writer.WriteLine('screendump "' + $monitorPath + '"')
    if (-not (Wait-ForStableFile -Path $Path)) {
        throw 'QEMU never finished the screendump'
    }
}

# Convert the binary PPM QEMU writes into a PNG that ordinary tools read.
function Convert-PpmToPng {
    param(
        [Parameter(Mandatory = $true)][string]$PpmPath,
        [Parameter(Mandatory = $true)][string]$PngPath
    )

    Add-Type -AssemblyName System.Drawing
    $bytes = [System.IO.File]::ReadAllBytes($PpmPath)

    # P6, width, height, maxval -- whitespace separated, with `#` comments
    # allowed between any two of them.
    $pos = 0
    $tokens = New-Object System.Collections.Generic.List[string]
    while ($tokens.Count -lt 4 -and $pos -lt $bytes.Length) {
        while ($pos -lt $bytes.Length -and [char]$bytes[$pos] -match '\s') { $pos++ }
        if ($pos -lt $bytes.Length -and [char]$bytes[$pos] -eq '#') {
            while ($pos -lt $bytes.Length -and $bytes[$pos] -ne 10) { $pos++ }
            continue
        }
        $start = $pos
        while ($pos -lt $bytes.Length -and -not ([char]$bytes[$pos] -match '\s')) { $pos++ }
        $tokens.Add([System.Text.Encoding]::ASCII.GetString($bytes, $start, $pos - $start))
    }
    # The single whitespace character that ends the header; pixels follow.
    $pos++

    if ($tokens[0] -ne 'P6') { throw "Unexpected screendump format: $($tokens[0])" }
    $width = [int]$tokens[1]
    $height = [int]$tokens[2]

    $expected = $pos + $width * $height * 3
    if ($bytes.Length -lt $expected) {
        throw "screendump is truncated: $($bytes.Length) bytes, expected $expected"
    }

    $bitmap = New-Object System.Drawing.Bitmap($width, $height, [System.Drawing.Imaging.PixelFormat]::Format24bppRgb)
    $rect = New-Object System.Drawing.Rectangle(0, 0, $width, $height)
    $data = $bitmap.LockBits($rect, [System.Drawing.Imaging.ImageLockMode]::WriteOnly, $bitmap.PixelFormat)
    try {
        $row = New-Object byte[] $data.Stride
        for ($y = 0; $y -lt $height; $y++) {
            $src = $pos + $y * $width * 3
            for ($x = 0; $x -lt $width; $x++) {
                $i = $src + $x * 3
                $o = $x * 3
                # PPM is RGB; a 24bpp GDI+ bitmap is BGR.
                $row[$o]     = $bytes[$i + 2]
                $row[$o + 1] = $bytes[$i + 1]
                $row[$o + 2] = $bytes[$i]
            }
            [System.Runtime.InteropServices.Marshal]::Copy($row, 0, [IntPtr]($data.Scan0.ToInt64() + $y * $data.Stride), $data.Stride)
        }
    } finally {
        $bitmap.UnlockBits($data)
    }

    $bitmap.Save($PngPath, [System.Drawing.Imaging.ImageFormat]::Png)
    $bitmap.Dispose()

    return [pscustomobject]@{ Width = $width; Height = $height }
}

# Capture the guest's display to a PPM through QEMU's VNC server.
#
# For displays `screendump` cannot see. With virgl the scanout is an OpenGL
# texture rather than a surface, and QEMU's screendump answers "no surface";
# egl-headless still reads each flushed frame back for VNC, so a VNC client
# sees exactly what the GPU is showing. RFB 3.8, no authentication, raw
# encoding, 32 bits a pixel -- the least a server must speak. In C#, because a
# 1920x1200 frame is two million pixels and a PowerShell loop over them takes
# longer than the boot it is checking.
function Invoke-VncCapture {
    param(
        [Parameter(Mandatory = $true)][int]$Port,
        [Parameter(Mandatory = $true)][string]$Path,
        [int]$TimeoutMs = 20000
    )

    if (-not ('NexusVncCapture' -as [type])) {
        Add-Type -TypeDefinition @'
using System;
using System.IO;
using System.Net.Sockets;
using System.Text;

public static class NexusVncCapture {
    static byte[] Exact(Stream s, long count) {
        byte[] buffer = new byte[count];
        long got = 0;
        while (got < count) {
            int n = s.Read(buffer, (int)got, (int)Math.Min(count - got, 1 << 20));
            if (n <= 0) throw new IOException("the VNC server closed the connection");
            got += n;
        }
        return buffer;
    }
    static int U16(byte[] b, int at) { return (b[at] << 8) | b[at + 1]; }
    static long U32(byte[] b, int at) {
        return ((long)b[at] << 24) | ((long)b[at + 1] << 16) | ((long)b[at + 2] << 8) | b[at + 3];
    }

    public static string Capture(string host, int port, string path, int timeoutMs) {
        using (TcpClient client = new TcpClient()) {
            client.ReceiveTimeout = timeoutMs;
            client.SendTimeout = timeoutMs;
            client.Connect(host, port);
            NetworkStream s = client.GetStream();

            string version = Encoding.ASCII.GetString(Exact(s, 12));
            if (!version.StartsWith("RFB ")) throw new IOException("not a VNC server: " + version.Trim());
            s.Write(Encoding.ASCII.GetBytes("RFB 003.008\n"), 0, 12);
            int kinds = Exact(s, 1)[0];
            if (kinds == 0) throw new IOException("the VNC server refused the connection");
            if (Array.IndexOf(Exact(s, kinds), (byte)1) < 0) throw new IOException("the VNC server wants a password");
            s.WriteByte(1);
            if (U32(Exact(s, 4), 0) != 0) throw new IOException("VNC security handshake failed");
            s.WriteByte(1); // shared

            byte[] init = Exact(s, 24);
            int width = U16(init, 0), height = U16(init, 2);
            Exact(s, U32(init, 20)); // the desktop's name

            // 32 bits a pixel, true colour, little-endian, red at bit 16:
            // in memory blue, green, red, padding.
            byte[] format = new byte[20];
            format[4] = 32; format[5] = 24; format[6] = 0; format[7] = 1;
            format[9] = 255; format[11] = 255; format[13] = 255;
            format[14] = 16; format[15] = 8; format[16] = 0;
            s.Write(format, 0, 20);
            s.Write(new byte[] { 2, 0, 0, 1, 0, 0, 0, 0 }, 0, 8); // raw only
            byte[] rgb = new byte[(long)width * height * 3];
            // Twice: QEMU answers the first request from its own copy of the
            // screen, which it brings up to date only on its refresh timer,
            // and with no client connected that timer does nothing. The
            // second answer is what the display is showing.
            for (int frame = 0; frame < 2; frame++) {
            if (frame > 0) System.Threading.Thread.Sleep(1500);
            s.Write(new byte[] { 3, 0, 0, 0, 0, 0,
                (byte)(width >> 8), (byte)width, (byte)(height >> 8), (byte)height }, 0, 10);
            while (true) {
                int kind = Exact(s, 1)[0];
                if (kind == 0) {
                    Exact(s, 1);
                    int rects = U16(Exact(s, 2), 0);
                    for (int r = 0; r < rects; r++) {
                        byte[] head = Exact(s, 12);
                        int x = U16(head, 0), y = U16(head, 2), w = U16(head, 4), h = U16(head, 6);
                        long encoding = U32(head, 8);
                        if (encoding != 0) throw new IOException("unexpected VNC encoding " + encoding);
                        byte[] data = Exact(s, (long)w * h * 4);
                        for (int row = 0; row < h; row++) {
                            for (int col = 0; col < w; col++) {
                                long from = ((long)row * w + col) * 4;
                                long to = ((long)(y + row) * width + x + col) * 3;
                                if (to + 2 >= rgb.Length) continue;
                                rgb[to] = data[from + 2];
                                rgb[to + 1] = data[from + 1];
                                rgb[to + 2] = data[from];
                            }
                        }
                    }
                    break;
                } else if (kind == 1) {
                    byte[] head = Exact(s, 5);
                    Exact(s, U16(head, 3) * 6L);
                } else if (kind == 2) {
                    // a bell
                } else if (kind == 3) {
                    Exact(s, 3);
                    Exact(s, U32(Exact(s, 4), 0));
                } else {
                    throw new IOException("unexpected VNC message " + kind);
                }
            }
            }

            using (FileStream file = File.Create(path)) {
                byte[] header = Encoding.ASCII.GetBytes("P6\n" + width + " " + height + "\n255\n");
                file.Write(header, 0, header.Length);
                file.Write(rgb, 0, rgb.Length);
            }
            return width + "x" + height;
        }
    }
}
'@
    }
    return [NexusVncCapture]::Capture('127.0.0.1', $Port, $Path, $TimeoutMs)
}
