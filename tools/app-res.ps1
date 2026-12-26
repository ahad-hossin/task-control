<#
.SYNOPSIS
Draws the program icon and compiles it, with the version details, into assets\app.res.

.DESCRIPTION
Run it after a change to the icon below, to assets\app.rc or to the version in Cargo.toml, and commit the three
files it writes: assets\app.ico, assets\app.rc (only its version lines) and assets\app.res. A build only links
app.res, so building needs neither this script nor the Windows SDK. This script needs the SDK, for rc.exe.

Each size has its own drawing, on whole pixels, so that the small ones are sharp. 48 and 256 pixels show more.

.EXAMPLE
powershell -ExecutionPolicy Bypass -File tools\app-res.ps1
#>
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing

$assets = Join-Path (Split-Path $PSScriptRoot) 'assets'
$teal = [Drawing.Color]::FromArgb(0x0B, 0x7A, 0x7C) # the default accent, see src\ui\theme.rs

# Pixels from the top left. Line: the pulse as x,y pairs. Its flat ends lie so that their edges meet whole pixels.
$sizes = @(
    @{ Px = 16; Round = 3.5; Width = 2; Line = 2,9, 4.5,9, 6.5,4, 9.5,12, 11.5,9, 14,9 }
    @{ Px = 20; Round = 4.5; Width = 2; Line = 3,11, 6,11, 8.5,5, 11.5,15, 14,11, 17,11 }
    @{ Px = 24; Round = 5; Width = 2; Line = 3,13, 7,13, 10,6, 14,18, 17,13, 21,13 }
    @{ Px = 32; Round = 7; Width = 3; Line = 4,17.5, 9.5,17.5, 13.5,8, 18.5,24, 22.5,17.5, 28,17.5 }
    @{ Px = 48; Round = 10; Width = 4; Line = 6,26, 14,26, 20,12, 28,36, 34,26, 42,26; Grid = 15,32; GridWidth = 1 }
    @{ Px = 256; Round = 56; Width = 18; Line = 34,139, 76,139, 107,66, 149,190, 180,139, 222,139; Grid = 84,169; GridWidth = 3 }
)

function New-Drawing($s) {
    $px = $s.Px
    $bitmap = New-Object Drawing.Bitmap $px, $px, ([Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [Drawing.Graphics]::FromImage($bitmap)
    $g.SmoothingMode = 'AntiAlias'
    $g.PixelOffsetMode = 'Half' # whole numbers are the edges of pixels, not their middles

    $square = New-Object Drawing.Drawing2D.GraphicsPath
    $d = 2 * $s.Round
    $square.AddArc(0, 0, $d, $d, 180, 90)
    $square.AddArc($px - $d, 0, $d, $d, 270, 90)
    $square.AddArc($px - $d, $px - $d, $d, $d, 0, 90)
    $square.AddArc(0, $px - $d, $d, $d, 90, 90)
    $square.CloseFigure()
    $g.FillPath((New-Object Drawing.SolidBrush $teal), $square)

    if ($s.Grid) {
        $faint = New-Object Drawing.SolidBrush ([Drawing.Color]::FromArgb(46, 255, 255, 255))
        foreach ($at in $s.Grid) {
            $g.FillRectangle($faint, $at, 0, $s.GridWidth, $px)
            $g.FillRectangle($faint, 0, $at, $px, $s.GridWidth)
        }
    }

    $points = for ($i = 0; $i -lt $s.Line.Count; $i += 2) { New-Object Drawing.PointF $s.Line[$i], $s.Line[$i + 1] }
    $pen = New-Object Drawing.Pen ([Drawing.Color]::White), $s.Width
    $pen.LineJoin = 'Round'
    if ($px -ge 32) { $pen.StartCap = $pen.EndCap = 'Round' }
    $g.DrawLines($pen, [Drawing.PointF[]]$points)
    $g.Dispose()
    $bitmap
}

# One picture as an icon file holds it: a PNG at 256, otherwise a bitmap, bottom row first, with an empty mask.
function Get-IconBytes($bitmap) {
    $px = $bitmap.Width
    $out = New-Object IO.MemoryStream
    if ($px -eq 256) {
        $bitmap.Save($out, [Drawing.Imaging.ImageFormat]::Png)
        return , $out.ToArray()
    }
    $w = New-Object IO.BinaryWriter $out
    $maskSize = [int][Math]::Ceiling($px / 32) * 4 * $px
    foreach ($v in 40, $px, (2 * $px)) { $w.Write([int]$v) }
    $w.Write([int16]1); $w.Write([int16]32)
    foreach ($v in 0, (4 * $px * $px + $maskSize), 0, 0, 0, 0) { $w.Write([int]$v) }
    for ($y = $px - 1; $y -ge 0; $y--) {
        for ($x = 0; $x -lt $px; $x++) { $w.Write($bitmap.GetPixel($x, $y).ToArgb()) }
    }
    $w.Write((New-Object byte[] $maskSize))
    , $out.ToArray()
}

$images = foreach ($s in $sizes) { , (Get-IconBytes (New-Drawing $s)) }
$out = New-Object IO.MemoryStream
$w = New-Object IO.BinaryWriter $out
foreach ($v in 0, 1, $sizes.Count) { $w.Write([int16]$v) }
$at = 6 + 16 * $sizes.Count
for ($i = 0; $i -lt $sizes.Count; $i++) {
    $side = [byte]($sizes[$i].Px % 256) # 0 stands for 256
    $w.Write([byte[]]($side, $side, 0, 0))
    $w.Write([int16]1); $w.Write([int16]32)
    $w.Write([int]$images[$i].Length); $w.Write([int]$at)
    $at += $images[$i].Length
}
foreach ($image in $images) { $w.Write([byte[]]$image) }
[IO.File]::WriteAllBytes("$assets\app.ico", $out.ToArray())

$cargo = [IO.File]::ReadAllText((Join-Path $PSScriptRoot '..\Cargo.toml'))
if ($cargo -notmatch '(?m)^version = "((\d+)\.(\d+)\.(\d+))"') { throw 'No plain version like 1.2.3 in Cargo.toml.' }
$text, $numbers = $Matches[1], "$($Matches[2]),$($Matches[3]),$($Matches[4]),0"
$rc = [IO.File]::ReadAllText("$assets\app.rc")
$rc = $rc -replace '(?m)^(#define VERSION_NUMBERS ).*?(\r?)$', "`${1}$numbers`$2"
$rc = $rc -replace '(?m)^(#define VERSION_TEXT ).*?(\r?)$', "`${1}`"$text`"`$2"
[IO.File]::WriteAllText("$assets\app.rc", $rc)

$kits = (Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows Kits\Installed Roots').KitsRoot10
$compiler = Get-ChildItem "$kits\bin\*\x64\rc.exe" | Sort-Object { [version]$_.Directory.Parent.Name } | Select-Object -Last 1
if (-not $compiler) { throw 'rc.exe not found. Install the Windows SDK.' }
& $compiler.FullName /nologo /fo "$assets\app.res" "$assets\app.rc"
if ($LASTEXITCODE) { throw "rc.exe failed with code $LASTEXITCODE." }
Get-Item "$assets\app.ico", "$assets\app.res" | Select-Object Name, Length
