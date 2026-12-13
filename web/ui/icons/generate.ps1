# Значки страницы Авроры (COMMUNICATION_V1.md §8.1). Запуск: powershell -File web/ui/icons/generate.ps1
#
# Простой знак: тёмный квадрат, орбита и буква «А». Владелец может заменить значки своими (те же имена).
# Обычные значки — со скруглёнными углами; maskable — во весь квадрат с запасом по краям; apple-touch-icon —
# квадрат без прозрачности (iOS скругляет сам).

Add-Type -AssemblyName System.Drawing

$dir = $PSScriptRoot

function New-Icon {
    param([int]$Size, [string]$Name, [switch]$Maskable, [switch]$Square)

    $bitmap = New-Object System.Drawing.Bitmap($Size, $Size)
    $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
    $graphics.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
    $graphics.TextRenderingHint = [System.Drawing.Text.TextRenderingHint]::AntiAliasGridFit

    $background = [System.Drawing.ColorTranslator]::FromHtml('#101418')
    $ring = [System.Drawing.Color]::FromArgb(153, 59, 130, 246)
    $dot = [System.Drawing.ColorTranslator]::FromHtml('#6ea8fe')
    $text = [System.Drawing.ColorTranslator]::FromHtml('#e6edf3')

    if ($Square -or $Maskable) {
        $graphics.Clear($background)
    } else {
        $graphics.Clear([System.Drawing.Color]::Transparent)
        $radius = [int]($Size * 0.22)
        $path = New-Object System.Drawing.Drawing2D.GraphicsPath
        $d = $radius * 2
        $path.AddArc(0, 0, $d, $d, 180, 90)
        $path.AddArc($Size - $d, 0, $d, $d, 270, 90)
        $path.AddArc($Size - $d, $Size - $d, $d, $d, 0, 90)
        $path.AddArc(0, $Size - $d, $d, $d, 90, 90)
        $path.CloseFigure()
        $brush = New-Object System.Drawing.SolidBrush($background)
        $graphics.FillPath($brush, $path)
        $brush.Dispose()
        $path.Dispose()
    }

    $scale = if ($Maskable) { 0.62 } else { 0.82 }
    $ringRadius = $Size * 0.305 * $scale * 1.22
    $ringWidth = [Math]::Max(2, [int]($Size * 0.02 * $scale * 1.22))
    $pen = New-Object System.Drawing.Pen($ring, $ringWidth)
    $center = $Size / 2
    $graphics.DrawEllipse($pen, [float]($center - $ringRadius), [float]($center - $ringRadius),
        [float]($ringRadius * 2), [float]($ringRadius * 2))
    $pen.Dispose()

    $dotRadius = $Size * 0.035 * $scale * 1.22
    $dotBrush = New-Object System.Drawing.SolidBrush($dot)
    $graphics.FillEllipse($dotBrush, [float]($center - $dotRadius), [float]($center - $ringRadius - $dotRadius),
        [float]($dotRadius * 2), [float]($dotRadius * 2))
    $dotBrush.Dispose()

    $fontSize = $Size * 0.46 * $scale * 1.22
    $font = New-Object System.Drawing.Font('Segoe UI', [float]$fontSize,
        [System.Drawing.FontStyle]::Bold, [System.Drawing.GraphicsUnit]::Pixel)
    $format = New-Object System.Drawing.StringFormat
    $format.Alignment = [System.Drawing.StringAlignment]::Center
    $format.LineAlignment = [System.Drawing.StringAlignment]::Center
    $textBrush = New-Object System.Drawing.SolidBrush($text)
    $box = New-Object System.Drawing.RectangleF(0, 0, $Size, $Size)
    $graphics.DrawString('А', $font, $textBrush, $box, $format)
    $textBrush.Dispose()
    $format.Dispose()
    $font.Dispose()
    $graphics.Dispose()

    $target = Join-Path $dir $Name
    $bitmap.Save($target, [System.Drawing.Imaging.ImageFormat]::Png)
    $bitmap.Dispose()
    Write-Host "значок: $Name ($Size px)"
}

New-Icon -Size 192 -Name 'icon-192.png'
New-Icon -Size 512 -Name 'icon-512.png'
New-Icon -Size 192 -Name 'icon-maskable-192.png' -Maskable
New-Icon -Size 512 -Name 'icon-maskable-512.png' -Maskable
New-Icon -Size 180 -Name 'apple-touch-icon.png' -Square
