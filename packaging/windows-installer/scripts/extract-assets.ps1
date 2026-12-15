param(
    [string]$HtmlPath = (Join-Path (Split-Path -Parent (Split-Path -Parent $PSScriptRoot)) "codeagent_b.html"),
    [string]$AssetsDir = (Join-Path (Split-Path -Parent $PSScriptRoot) "ui\src\assets"),
    [string]$IconsDir = (Join-Path (Split-Path -Parent $PSScriptRoot) "crates\installer-app\icons")
)

$ErrorActionPreference = "Stop"

if (-not (Test-Path $HtmlPath)) {
    throw "Design HTML not found: $HtmlPath"
}

New-Item -ItemType Directory -Force -Path $AssetsDir | Out-Null
New-Item -ItemType Directory -Force -Path $IconsDir | Out-Null

Add-Type -AssemblyName System.Drawing

$html = [System.IO.File]::ReadAllText($HtmlPath, [System.Text.Encoding]::UTF8)
$matches = [regex]::Matches($html, 'data:image/png;base64,([A-Za-z0-9+/=]+)')
if ($matches.Count -lt 2) {
    throw "Expected at least 2 embedded base64 PNG images in $HtmlPath, found $($matches.Count)"
}

# Match 0: Brand Logo PNG
$logoBytes = [Convert]::FromBase64String($matches[0].Groups[1].Value)
$logoPath = Join-Path $AssetsDir "logo.png"
[System.IO.File]::WriteAllBytes($logoPath, $logoBytes)
Write-Host "Wrote $logoPath ($($logoBytes.Length) bytes)"

# Match 1: Hero Illustration PNG (resize from 2340x1728 to crisp 800x591)
$heroRawBytes = [Convert]::FromBase64String($matches[1].Groups[1].Value)
$heroStream = New-Object System.IO.MemoryStream(,$heroRawBytes)
$heroOrig = [System.Drawing.Image]::FromStream($heroStream)
try {
    $targetW = 800
    $targetH = [int][Math]::Round($heroOrig.Height * ($targetW / [double]$heroOrig.Width))
    $resized = New-Object System.Drawing.Bitmap($targetW, $targetH, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    try {
        $g = [System.Drawing.Graphics]::FromImage($resized)
        try {
            $g.CompositingQuality = [System.Drawing.Drawing2D.CompositingQuality]::HighQuality
            $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
            $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::HighQuality
            $g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
            $g.Clear([System.Drawing.Color]::Transparent)
            $g.DrawImage($heroOrig, 0, 0, $targetW, $targetH)
        } finally {
            $g.Dispose()
        }
        $heroPath = Join-Path $AssetsDir "hero.png"
        $resized.Save($heroPath, [System.Drawing.Imaging.ImageFormat]::Png)
        Write-Host "Wrote $heroPath (${targetW}x${targetH}, $((Get-Item $heroPath).Length) bytes)"
    } finally {
        $resized.Dispose()
    }
} finally {
    $heroOrig.Dispose()
    $heroStream.Dispose()
}

# Helper to render square PNG at target size from logo.png
function Save-IconPng {
    param(
        [System.Drawing.Image]$Source,
        [int]$Size,
        [string]$OutPath
    )
    $bmp = New-Object System.Drawing.Bitmap($Size, $Size, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    try {
        $g = [System.Drawing.Graphics]::FromImage($bmp)
        try {
            $g.CompositingQuality = [System.Drawing.Drawing2D.CompositingQuality]::HighQuality
            $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
            $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::HighQuality
            $g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
            $g.Clear([System.Drawing.Color]::Transparent)
            $g.DrawImage($Source, 0, 0, $Size, $Size)
        } finally {
            $g.Dispose()
        }
        $bmp.Save($OutPath, [System.Drawing.Imaging.ImageFormat]::Png)
    } finally {
        $bmp.Dispose()
    }
}

$logoImgStream = New-Object System.IO.MemoryStream(,$logoBytes)
$logoImg = [System.Drawing.Image]::FromStream($logoImgStream)
try {
    $icon32 = Join-Path $IconsDir "32x32.png"
    $icon128 = Join-Path $IconsDir "128x128.png"
    $icon256 = Join-Path $IconsDir "128x128@2x.png"
    Save-IconPng -Source $logoImg -Size 32 -OutPath $icon32
    Save-IconPng -Source $logoImg -Size 128 -OutPath $icon128
    Save-IconPng -Source $logoImg -Size 256 -OutPath $icon256

    # Build multi-frame PNG-encoded ICO (32x32 and 256x256)
    $png32 = [System.IO.File]::ReadAllBytes($icon32)
    $png256 = [System.IO.File]::ReadAllBytes($icon256)
    $icoPath = Join-Path $IconsDir "icon.ico"
    $fs = [System.IO.File]::Open($icoPath, [System.IO.FileMode]::Create, [System.IO.FileAccess]::Write)
    $bw = New-Object System.IO.BinaryWriter($fs)
    try {
        # ICONDIR header: reserved=0 (2B), type=1 (2B), count=2 (2B)
        $bw.Write([uint16]0)
        $bw.Write([uint16]1)
        $bw.Write([uint16]2)

        $offset1 = 6 + 16 * 2
        $offset2 = $offset1 + $png32.Length

        # Entry 0: 32x32
        $bw.Write([byte]32)
        $bw.Write([byte]32)
        $bw.Write([byte]0)
        $bw.Write([byte]0)
        $bw.Write([uint16]1)
        $bw.Write([uint16]32)
        $bw.Write([uint32]$png32.Length)
        $bw.Write([uint32]$offset1)

        # Entry 1: 256x256 (0 means 256 in ICO spec)
        $bw.Write([byte]0)
        $bw.Write([byte]0)
        $bw.Write([byte]0)
        $bw.Write([byte]0)
        $bw.Write([uint16]1)
        $bw.Write([uint16]32)
        $bw.Write([uint32]$png256.Length)
        $bw.Write([uint32]$offset2)

        $bw.Write($png32)
        $bw.Write($png256)
    } finally {
        $bw.Dispose()
        $fs.Dispose()
    }
    Write-Host "Wrote Tauri icons to $IconsDir"
} finally {
    $logoImg.Dispose()
    $logoImgStream.Dispose()
}
