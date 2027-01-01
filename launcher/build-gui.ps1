# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer)
<#
.SYNOPSIS
    Compiles the AMER Lightweight Universal Launcher (AmerLauncher.exe)
    using built-in Windows .NET Framework 4.8 csc.exe (zero external SDK/runtime needed).
#>
[CmdletBinding()]
param(
    [string]$OutputPath = ""
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$scriptDir = $PSScriptRoot
if ([string]::IsNullOrWhiteSpace($OutputPath)) { $OutputPath = Join-Path (Split-Path -Parent $scriptDir) "AmerLauncher.exe" }
$srcFile   = Join-Path $scriptDir "LarpUniversalLauncher.cs"
$logoPng   = Join-Path $scriptDir "amer-logo.png"
$icoFile   = Join-Path $scriptDir "amer.ico"
$cscPath   = "C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe"

if (-not (Test-Path -LiteralPath $srcFile)) {
    throw "Source tidak ditemukan: $srcFile"
}
if (-not (Test-Path -LiteralPath $cscPath)) {
    throw "Compiler csc.exe (.NET 4.8) tidak ditemukan: $cscPath"
}

# 1. Generate multi-resolution Obsidian Ruby AMER PNG-in-ICO icon (16, 32, 48, 256 px)
Add-Type -AssemblyName System.Drawing

function New-AmerPngBytes {
    param([int]$Size)
    $bmp = New-Object System.Drawing.Bitmap($Size, $Size, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    try {
        $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
        $g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
        $g.Clear([System.Drawing.Color]::Transparent)

        $pad = [Math]::Max(1, [int][Math]::Round($Size * 0.06))
        $w   = $Size - ($pad * 2)
        $rad = [Math]::Max(2, [int][Math]::Round($Size * 0.22))
        $d   = $rad * 2

        $path = New-Object System.Drawing.Drawing2D.GraphicsPath
        $path.AddArc($pad, $pad, $d, $d, 180, 90)
        $path.AddArc($pad + $w - $d, $pad, $d, $d, 270, 90)
        $path.AddArc($pad + $w - $d, $pad + $w - $d, $d, $d, 0, 90)
        $path.AddArc($pad, $pad + $w - $d, $d, $d, 90, 90)
        $path.CloseFigure()

        $s  = [single]$Size
        $cx = [single]($s * 0.50)
        $g.SetClip($path)

        # 1. Brushed carbon-obsidian backdrop + deep ruby studio backlight glow
        $bgGrad = New-Object System.Drawing.Drawing2D.LinearGradientBrush(
            (New-Object System.Drawing.PointF(0, 0)),
            (New-Object System.Drawing.PointF(0, $s)),
            [System.Drawing.Color]::FromArgb(32, 26, 31),
            [System.Drawing.Color]::FromArgb(11, 10, 12)
        )
        $g.FillRectangle($bgGrad, 0, 0, $Size, $Size)
        $bgGrad.Dispose()

        $glowPath = New-Object System.Drawing.Drawing2D.GraphicsPath
        $glowPath.AddEllipse([single](-$s * 0.08), [single](-$s * 0.08), [single]($s * 1.16), [single]($s * 1.08))
        $pgb = New-Object System.Drawing.Drawing2D.PathGradientBrush($glowPath)
        $pgb.CenterPoint = New-Object System.Drawing.PointF($cx, [single]($s * 0.44))
        $pgb.CenterColor = [System.Drawing.Color]::FromArgb(82, 212, 28, 60)
        $pgb.SurroundColors = [System.Drawing.Color[]]@([System.Drawing.Color]::FromArgb(0, 11, 10, 12))
        $g.FillPath($pgb, $glowPath)
        $pgb.Dispose()
        $glowPath.Dispose()

        # Subtle metallic ruby inner squircle ring
        if ($Size -ge 32) {
            $inPad = [single]($pad + ($w * 0.085))
            $inW   = [single]($w - ($w * 0.17))
            $inRad = [single]([Math]::Max(2.0, $rad * 0.72))
            $inD   = $inRad * 2.0
            $inPath = New-Object System.Drawing.Drawing2D.GraphicsPath
            $inPath.AddArc($inPad, $inPad, $inD, $inD, 180, 90)
            $inPath.AddArc($inPad + $inW - $inD, $inPad, $inD, $inD, 270, 90)
            $inPath.AddArc($inPad + $inW - $inD, $inPad + $inW - $inD, $inD, $inD, 0, 90)
            $inPath.AddArc($inPad, $inPad + $inW - $inD, $inD, $inD, 90, 90)
            $inPath.CloseFigure()
            $inPen = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(48, 224, 72, 102), [single]([Math]::Max(0.8, $s * 0.014)))
            $g.DrawPath($inPen, $inPath)
            $inPen.Dispose()
            $inPath.Dispose()
        }

        # 2. Grounded shadow under pedestal
        $floorSh = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(115, 0, 0, 0))
        $g.FillEllipse($floorSh, [single]($cx - $s * 0.19), [single]($s * 0.805), [single]($s * 0.38), [single]($s * 0.065))
        $floorSh.Dispose()

        # 3. Crystal pedestal base & slender stem
        $baseGrad = New-Object System.Drawing.Drawing2D.LinearGradientBrush(
            (New-Object System.Drawing.PointF([single]($cx - $s * 0.16), [single]($s * 0.78))),
            (New-Object System.Drawing.PointF([single]($cx + $s * 0.16), [single]($s * 0.84))),
            [System.Drawing.Color]::FromArgb(220, 216, 222),
            [System.Drawing.Color]::FromArgb(132, 122, 134)
        )
        $g.FillEllipse($baseGrad, [single]($cx - $s * 0.165), [single]($s * 0.785), [single]($s * 0.33), [single]($s * 0.056))
        $baseGrad.Dispose()

        $baseRim = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(150, 255, 245, 248), [single]([Math]::Max(0.9, $s * 0.014)))
        $g.DrawArc($baseRim, [single]($cx - $s * 0.165), [single]($s * 0.785), [single]($s * 0.33), [single]($s * 0.056), 190, 160)
        $baseRim.Dispose()

        $stemW = [single]([Math]::Max(1.8, $s * 0.044))
        $stemGrad = New-Object System.Drawing.Drawing2D.LinearGradientBrush(
            (New-Object System.Drawing.PointF([single]($cx - $stemW), [single]($s * 0.56))),
            (New-Object System.Drawing.PointF([single]($cx + $stemW), [single]($s * 0.81))),
            [System.Drawing.Color]::FromArgb(242, 236, 240),
            [System.Drawing.Color]::FromArgb(138, 126, 136)
        )
        $g.FillRectangle($stemGrad, [single]($cx - $stemW * 0.5), [single]($s * 0.575), $stemW, [single]($s * 0.232))
        $stemGrad.Dispose()

        # 4. Sculpted Bordeaux tulip glass bowl
        $bowl = New-Object System.Drawing.Drawing2D.GraphicsPath
        $rimY = [single]($s * 0.185)
        $rimHalf = [single]($s * 0.175)
        $botY = [single]($s * 0.595)
        $bowl.AddLine([single]($cx - $rimHalf), $rimY, [single]($cx + $rimHalf), $rimY)
        $bowl.AddBezier(
            [single]($cx + $rimHalf), $rimY,
            [single]($cx + $s * 0.245), [single]($s * 0.375),
            [single]($cx + $s * 0.210), [single]($s * 0.560),
            $cx, $botY
        )
        $bowl.AddBezier(
            $cx, $botY,
            [single]($cx - $s * 0.210), [single]($s * 0.560),
            [single]($cx - $s * 0.245), [single]($s * 0.375),
            [single]($cx - $rimHalf), $rimY
        )
        $bowl.CloseFigure()

        $crystalBg = New-Object System.Drawing.Drawing2D.LinearGradientBrush(
            (New-Object System.Drawing.PointF([single]($cx - $s * 0.22), $rimY)),
            (New-Object System.Drawing.PointF([single]($cx + $s * 0.22), $botY)),
            [System.Drawing.Color]::FromArgb(36, 255, 250, 252),
            [System.Drawing.Color]::FromArgb(14, 190, 175, 185)
        )
        $g.FillPath($crystalBg, $bowl)
        $crystalBg.Dispose()

        # 5. Rich ruby-garnet wine liquid clipped inside bowl
        $bClip = $g.Save()
        $g.SetClip($bowl, [System.Drawing.Drawing2D.CombineMode]::Intersect)
        $liqY = [single]($s * 0.375)
        $wineGrad = New-Object System.Drawing.Drawing2D.LinearGradientBrush(
            (New-Object System.Drawing.PointF($cx, $liqY)),
            (New-Object System.Drawing.PointF($cx, [single]($botY + $s * 0.02))),
            [System.Drawing.Color]::FromArgb(236, 44, 78),
            [System.Drawing.Color]::FromArgb(84, 6, 22)
        )
        $cb = New-Object System.Drawing.Drawing2D.ColorBlend(3)
        $cb.Positions = [single[]]@(0.0, 0.45, 1.0)
        $cb.Colors = [System.Drawing.Color[]]@(
            [System.Drawing.Color]::FromArgb(236, 44, 78),
            [System.Drawing.Color]::FromArgb(182, 18, 46),
            [System.Drawing.Color]::FromArgb(84, 6, 22)
        )
        $wineGrad.InterpolationColors = $cb
        $g.FillRectangle($wineGrad, [single]($cx - $s * 0.28), $liqY, [single]($s * 0.56), [single]($botY - $liqY + $s * 0.04))
        $wineGrad.Dispose()

        # Glistening ruby meniscus oval
        $menX = [single]($cx - $s * 0.205)
        $menY = [single]($liqY - $s * 0.030)
        $menW = [single]($s * 0.410)
        $menH = [single]($s * 0.062)
        $menGrad = New-Object System.Drawing.Drawing2D.LinearGradientBrush(
            (New-Object System.Drawing.PointF($menX, $menY)),
            (New-Object System.Drawing.PointF([single]($menX + $menW), [single]($menY + $menH))),
            [System.Drawing.Color]::FromArgb(255, 118, 142),
            [System.Drawing.Color]::FromArgb(172, 18, 46)
        )
        $g.FillEllipse($menGrad, $menX, $menY, $menW, $menH)
        $menGrad.Dispose()

        $menRim = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(165, 255, 198, 208), [single]([Math]::Max(0.8, $s * 0.012)))
        $g.DrawArc($menRim, $menX, $menY, $menW, $menH, 15, 150)
        $menRim.Dispose()

        # Luminous ruby inner core glow
        $coreGlow = New-Object System.Drawing.Drawing2D.GraphicsPath
        $coreGlow.AddEllipse([single]($cx - $s * 0.13), [single]($s * 0.43), [single]($s * 0.22), [single]($s * 0.14))
        $cgb = New-Object System.Drawing.Drawing2D.PathGradientBrush($coreGlow)
        $cgb.CenterPoint = New-Object System.Drawing.PointF([single]($cx - $s * 0.03), [single]($s * 0.49))
        $cgb.CenterColor = [System.Drawing.Color]::FromArgb(110, 255, 92, 120)
        $cgb.SurroundColors = [System.Drawing.Color[]]@([System.Drawing.Color]::FromArgb(0, 180, 16, 44))
        $g.FillPath($cgb, $coreGlow)
        $cgb.Dispose()
        $coreGlow.Dispose()

        # Left crystal specular highlight
        if ($Size -ge 24) {
            $glintPen = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(155, 255, 248, 250), [single]([Math]::Max(1.3, $s * 0.026)))
            $glintPen.StartCap = [System.Drawing.Drawing2D.LineCap]::Round
            $glintPen.EndCap   = [System.Drawing.Drawing2D.LineCap]::Round
            $g.DrawBezier($glintPen,
                [single]($cx - $s * 0.140), [single]($s * 0.240),
                [single]($cx - $s * 0.185), [single]($s * 0.355),
                [single]($cx - $s * 0.172), [single]($s * 0.465),
                [single]($cx - $s * 0.105), [single]($s * 0.535)
            )
            $glintPen.Dispose()
        }
        $g.Restore($bClip)

        # Crisp crystal bowl outline + subtle top rim ellipse
        $bowlPen = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(185, 242, 232, 238), [single]([Math]::Max(1.0, $s * 0.020)))
        $g.DrawPath($bowlPen, $bowl)
        $bowlPen.Dispose()
        $bowl.Dispose()

        $rimHi = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(200, 255, 246, 250), [single]([Math]::Max(0.9, $s * 0.015)))
        $g.DrawEllipse($rimHi, [single]($cx - $rimHalf), [single]($rimY - $s * 0.022), [single]($rimHalf * 2.0), [single]($s * 0.044))
        $rimHi.Dispose()

        $g.ResetClip()

        # Subtle refined metallic ruby outer rim
        $penW = [single]([Math]::Max(1.0, $Size * 0.020))
        $rimPen = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(145, 168, 56, 80), $penW)
        $g.DrawPath($rimPen, $path)
        $rimPen.Dispose()
        $path.Dispose()

        $ms = New-Object System.IO.MemoryStream
        $bmp.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
        $bytes = $ms.ToArray()
        $ms.Dispose()
        return ,$bytes
    } finally {
        $g.Dispose()
        $bmp.Dispose()
    }
}

$pngList = New-Object System.Collections.ArrayList
if (Test-Path -LiteralPath $logoPng) {
    $sizes = @(16, 32, 48, 64, 128, 256)
    $srcImg = [System.Drawing.Image]::FromFile($logoPng)
    try {
        foreach ($sz in $sizes) {
            $bmp = New-Object System.Drawing.Bitmap($sz, $sz, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
            $g = [System.Drawing.Graphics]::FromImage($bmp)
            try {
                $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::HighQuality
                $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
                $g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
                $g.CompositingQuality = [System.Drawing.Drawing2D.CompositingQuality]::HighQuality
                $g.Clear([System.Drawing.Color]::Transparent)
                $g.DrawImage($srcImg, (New-Object System.Drawing.Rectangle(0, 0, $sz, $sz)))
                $ms = New-Object System.IO.MemoryStream
                $bmp.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
                [void]$pngList.Add($ms.ToArray())
                $ms.Dispose()
            } finally {
                $g.Dispose()
                $bmp.Dispose()
            }
        }
    } finally {
        $srcImg.Dispose()
    }
} else {
    $sizes = @(16, 32, 48, 256)
    foreach ($sz in $sizes) {
        $b = New-AmerPngBytes -Size $sz
        [void]$pngList.Add($b)
    }
}

$icoMs = New-Object System.IO.MemoryStream
$bw = New-Object System.IO.BinaryWriter($icoMs)
$bw.Write([UInt16]0)                 # Reserved
$bw.Write([UInt16]1)                 # Type: ICO
$bw.Write([UInt16]$sizes.Count)      # Image count

$offset = 6 + (16 * $sizes.Count)
for ($i = 0; $i -lt $sizes.Count; $i++) {
    $sz = $sizes[$i]
    $data = [byte[]]$pngList[$i]
    $dimByte = if ($sz -ge 256) { [byte]0 } else { [byte]$sz }
    $bw.Write($dimByte)              # Width
    $bw.Write($dimByte)              # Height
    $bw.Write([byte]0)               # ColorCount
    $bw.Write([byte]0)               # Reserved
    $bw.Write([UInt16]1)             # Planes
    $bw.Write([UInt16]32)            # BitCount
    $bw.Write([UInt32]$data.Length)  # BytesInRes
    $bw.Write([UInt32]$offset)       # ImageOffset
    $offset += $data.Length
}
for ($i = 0; $i -lt $sizes.Count; $i++) {
    $bw.Write([byte[]]$pngList[$i])
}
$bw.Flush()
[System.IO.File]::WriteAllBytes($icoFile, $icoMs.ToArray())
$bw.Dispose()
$icoMs.Dispose()
Write-Host ("Icon AMER dibuat        : {0} ({1:N0} bytes)" -f $icoFile, (Get-Item -LiteralPath $icoFile).Length) -ForegroundColor Cyan

# 2. Ensure output directory exists
$outDir = Split-Path -Parent $OutputPath
if ($outDir -and (-not (Test-Path -LiteralPath $outDir))) {
    New-Item -ItemType Directory -Force -Path $outDir | Out-Null
}

# 3. Compile with csc.exe (.NET 4.8)
$manifestFile = Join-Path $scriptDir "amer.manifest"
$cscArgs = @(
    "/nologo",
    "/target:winexe",
    "/platform:x64",
    "/optimize+",
    "/highentropyva+",
    "/warn:4",
    "/win32icon:$icoFile",
    "/out:$OutputPath",
    "/r:System.dll",
    "/r:System.Core.dll",
    "/r:System.Drawing.dll",
    "/r:System.IO.Compression.dll",
    "/r:System.IO.Compression.FileSystem.dll",
    "/r:System.Windows.Forms.dll"
)
if (Test-Path -LiteralPath $manifestFile) {
    $cscArgs += "/win32manifest:$manifestFile"
}
if (Test-Path -LiteralPath $logoPng) {
    $cscArgs += "/resource:$logoPng,amer_logo.png"
}
$keyartJpg = Join-Path $scriptDir "amer-keyart.jpg"
if (Test-Path -LiteralPath $keyartJpg) {
    $cscArgs += "/resource:$keyartJpg,amer_keyart.jpg"
}
$kofiPng = Join-Path $scriptDir "kofi-cup.png"
if (Test-Path -LiteralPath $kofiPng) {
    $cscArgs += "/resource:$kofiPng,amer_kofi.png"
}
$fluxerPng = Join-Path $scriptDir "fluxer-logo.png"
if (Test-Path -LiteralPath $fluxerPng) {
    $cscArgs += "/resource:$fluxerPng,amer_fluxer.png"
}
$drawnSeedGz = Join-Path $scriptDir "pipeline-seed-drawn.txt.gz"
$quadSeedGz  = Join-Path $scriptDir "pipeline-seed-quad.txt.gz"
if (Test-Path -LiteralPath $drawnSeedGz) {
    $cscArgs += "/resource:$drawnSeedGz,amer_seed_drawn.txt.gz"
}
if (Test-Path -LiteralPath $quadSeedGz) {
    $cscArgs += "/resource:$quadSeedGz,amer_seed_quad.txt.gz"
}
$cscArgs += $srcFile

$prevEap = $ErrorActionPreference
$ErrorActionPreference = "Continue"
$compileOut = & $cscPath @cscArgs 2>&1
$exitCode = $LASTEXITCODE
$ErrorActionPreference = $prevEap

if ($compileOut) {
    $compileOut | ForEach-Object { Write-Host "$_" }
}
if ($exitCode -ne 0) {
    throw "Kompilasi csc.exe gagal dengan exit code $exitCode"
}

$fi = Get-Item -LiteralPath $OutputPath
$sha = (Get-FileHash -LiteralPath $OutputPath -Algorithm SHA256).Hash
Write-Host ("Build SUKSES            : {0}" -f $fi.FullName) -ForegroundColor Green
Write-Host ("Ukuran                  : {0:N0} bytes ({1:N1} KB)" -f $fi.Length, ($fi.Length / 1024.0)) -ForegroundColor Green
Write-Host ("SHA-256                 : {0}" -f $sha) -ForegroundColor DarkCyan
