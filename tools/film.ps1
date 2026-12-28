<#
.SYNOPSIS
Makes the film and the pictures of the README from the real screens of Task Control.

.DESCRIPTION
Two ignored tests draw everything off the screen: no window opens, nothing of this PC is shown or changed.
The apps, their values and their history are made up, see src\ui\window\layers\film\world.rs. The scenes are in
src\ui\window\layers\film.rs.

Writes docs\images\*.webp, and film.mp4 (larger and smoother, not for git) into the folder -Work.
Needs ffmpeg on the PATH: https://ffmpeg.org. Takes about ten minutes and 500 MB in -Work, which it frees again.

.EXAMPLE
powershell -ExecutionPolicy Bypass -File tools\film.ps1
#>
param([string]$Work = (Join-Path (Split-Path $PSScriptRoot) 'target\film'))
$ErrorActionPreference = 'Stop'

if (-not (Get-Command ffmpeg -ErrorAction SilentlyContinue)) {
    Write-Host 'ffmpeg is missing. Install it (winget install Gyan.FFmpeg), open a new terminal and try again.'
    exit 1
}
$images = Join-Path (Split-Path $PSScriptRoot) 'docs\images'
New-Item -ItemType Directory -Force $Work, $images | Out-Null

function Invoke-Checked([string]$Exe, [string[]]$Arguments) {
    & $Exe @Arguments
    if ($LASTEXITCODE) { throw "$Exe failed with exit code $LASTEXITCODE" }
}

$old = $env:TASKCONTROL_FILM, $env:CARGO_PROFILE_DEV_OPT_LEVEL
Push-Location (Split-Path $PSScriptRoot)
try {
    $env:TASKCONTROL_FILM = (Resolve-Path $Work).Path
    $env:CARGO_PROFILE_DEV_OPT_LEVEL = '2' # over 2000 large pictures
    Invoke-Checked cargo 'test', '--lib', 'ui::window::layers::film::', '--', '--ignored', '--nocapture', '--test-threads=1'

    foreach ($ppm in Get-ChildItem $Work -Filter *.ppm) {
        $webp = Join-Path $images ($ppm.BaseName + '.webp')
        Invoke-Checked ffmpeg '-y', '-v', 'error', '-i', $ppm.FullName, '-c:v', 'libwebp', '-q:v', '88', '-compression_level', '6', $webp
    }
    # For the page. GitHub shows no film from the repository, but it shows a moving picture.
    # libwebp and not libwebp_anim, which leaves traces of what was there before.
    $film = Join-Path $Work 'film.mkv'
    $small = 'fps=20,scale=1280:-2:flags=lanczos,format=yuva420p'
    Invoke-Checked ffmpeg '-y', '-v', 'error', '-i', $film, '-vf', $small, '-c:v', 'libwebp', '-preset', 'picture', '-q:v', '50', '-cr_threshold', '16', '-cr_size', '32', '-loop', '0', (Join-Path $images 'film.webp')
    Invoke-Checked ffmpeg '-y', '-v', 'error', '-i', $film, '-c:v', 'libx264', '-preset', 'slow', '-crf', '16', '-pix_fmt', 'yuv420p', '-movflags', '+faststart', (Join-Path $Work 'film.mp4')
    Remove-Item (Join-Path $Work '*.ppm'), $film
    Get-ChildItem $images, (Join-Path $Work 'film.mp4') | Format-Table Name, Length
}
finally {
    $env:TASKCONTROL_FILM, $env:CARGO_PROFILE_DEV_OPT_LEVEL = $old
    Pop-Location
}
