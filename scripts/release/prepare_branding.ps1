param([Parameter(Mandatory)][string] $ResourceCompiler)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$assets = Join-Path $root 'assets/windows'
[IO.Directory]::CreateDirectory($assets) | Out-Null

function Resize-BrandImage($source, [int] $width, [int] $height, $background) {
    $bitmap = [Drawing.Bitmap]::new($width, $height)
    $graphics = [Drawing.Graphics]::FromImage($bitmap)
    try {
        $graphics.Clear($background)
        $graphics.InterpolationMode = [Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
        $graphics.PixelOffsetMode = [Drawing.Drawing2D.PixelOffsetMode]::HighQuality
        $graphics.DrawImage($source, 0, 0, $width, $height)
    } finally {
        $graphics.Dispose()
    }
    return $bitmap
}

$icon = [Drawing.Image]::FromFile((Join-Path $root 'Petal_icon.png'))
try {
    $sizes = 16, 20, 24, 32, 40, 48, 64, 128, 256
    $payloads = foreach ($size in $sizes) {
        $bitmap = Resize-BrandImage $icon $size $size ([Drawing.Color]::Transparent)
        $stream = [IO.MemoryStream]::new()
        try {
            $bitmap.Save($stream, [Drawing.Imaging.ImageFormat]::Png)
            ,$stream.ToArray()
        } finally {
            $stream.Dispose()
            $bitmap.Dispose()
        }
    }
    $writer = [IO.BinaryWriter]::new([IO.File]::Create((Join-Path $assets 'petal.ico')))
    try {
        $writer.Write([uint16]0)
        $writer.Write([uint16]1)
        $writer.Write([uint16]$sizes.Count)
        $offset = 6 + 16 * $sizes.Count
        for ($index = 0; $index -lt $sizes.Count; $index++) {
            $side = [byte]($sizes[$index] % 256)
            $writer.Write($side)
            $writer.Write($side)
            $writer.Write([uint16]0)
            $writer.Write([uint16]1)
            $writer.Write([uint16]32)
            $writer.Write([uint32]$payloads[$index].Length)
            $writer.Write([uint32]$offset)
            $offset += $payloads[$index].Length
        }
        foreach ($payload in $payloads) { $writer.Write([byte[]]$payload) }
    } finally {
        $writer.Dispose()
    }
} finally {
    $icon.Dispose()
}

$logo = [Drawing.Image]::FromFile((Join-Path $root 'Petal_logo.png'))
try {
    $bitmap = Resize-BrandImage $logo 240 120 ([Drawing.Color]::FromArgb(243, 244, 246))
    $writer = [IO.BinaryWriter]::new([IO.File]::Create((Join-Path $assets 'home-logo.bgr')))
    try {
        for ($row = 0; $row -lt $bitmap.Height; $row++) {
            for ($column = 0; $column -lt $bitmap.Width; $column++) {
                $pixel = $bitmap.GetPixel($column, $row)
                $writer.Write($pixel.B)
                $writer.Write($pixel.G)
                $writer.Write($pixel.R)
            }
        }
    } finally {
        $writer.Dispose()
        $bitmap.Dispose()
    }
} finally {
    $logo.Dispose()
}

Push-Location $assets
try {
    & $ResourceCompiler /nologo /fo petal.res petal.rc
    if ($LASTEXITCODE -ne 0) { throw "Resource compiler failed ($LASTEXITCODE)" }
} finally {
    Pop-Location
}
