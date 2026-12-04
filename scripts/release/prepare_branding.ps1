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
    # Keep the root logo's 2:1 aspect ratio inside the Home renderer's 336x156 canvas.
    $bitmap = Resize-BrandImage $logo 304 152 ([Drawing.Color]::Transparent)
    $writer = [IO.BinaryWriter]::new([IO.File]::Create((Join-Path $assets 'home-logo.la')))
    try {
        for ($row = 0; $row -lt 156; $row++) {
            for ($column = 0; $column -lt 336; $column++) {
                $x = $column - 16
                $y = $row - 2
                if ($x -lt 0 -or $x -ge $bitmap.Width -or $y -lt 0 -or $y -ge $bitmap.Height) {
                    $writer.Write([uint16]0)
                    continue
                }
                $pixel = $bitmap.GetPixel($x, $y)
                # The flower is in the left half of the root logo. Mark the right-half
                # wordmark as white ink while retaining the original alpha on both.
                $writer.Write([byte]$(if ($x -lt ($bitmap.Width / 2)) { $pixel.R } else { 255 }))
                $writer.Write($pixel.A)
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
