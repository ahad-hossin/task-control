<#
.SYNOPSIS
Makes the film and the pictures of the README from the real screens of Task Control.

.DESCRIPTION
Two ignored tests draw everything off the screen: no window opens, nothing of this PC is shown or changed.
The apps, their values and their history are made up, see src\ui\window\layers\film\world.rs. The scenes are in
src\ui\window\layers\film.rs.

Writes docs\images\*.webp, and film.mp4 (larger and smoother, not for git) into the folder -Work.
Needs ffmpeg on the PATH: https://ffmpeg.org. Takes about ten minutes and 500 MB in -Work, which it frees again.

With -Site it makes the clips of the website instead, site\media\*.mp4, each with its first picture as .webp.
That takes about five minutes.

.EXAMPLE
powershell -ExecutionPolicy Bypass -File tools\film.ps1

.EXAMPLE
powershell -ExecutionPolicy Bypass -File tools\film.ps1 -Site
#>
param([string]$Work = (Join-Path (Split-Path $PSScriptRoot) 'target\film'), [switch]$Site)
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

# The clips of the website. Each is cut out of a recording at the times its test has said.
function New-SiteClips {
    $media = Join-Path (Split-Path $PSScriptRoot) 'site\media'
    New-Item -ItemType Directory -Force $media | Out-Null
    $env:TASKCONTROL_FPS = '30'
    # At the same time, but not in one process: they would share its settings and its folder.
    Invoke-Checked cargo 'test', '--lib', '--no-run'
    $runs = foreach ($test in 'monitor', 'game', 'pages') {
        $log = Join-Path $Work "site-$test.txt"
        $what = "test --lib ui::window::layers::film::site_$test -- --exact --ignored --nocapture"
        $run = Start-Process cargo $what -NoNewWindow -PassThru -RedirectStandardOutput $log
        $null = $run.Handle # without it the exit code is lost
        @{ Run = $run; Log = $log }
    }
    $said = foreach ($r in $runs) {
        $r.Run.WaitForExit()
        if ($r.Run.ExitCode) { throw "The recording failed, see $($r.Log)" }
        Get-Content $r.Log
    }
    $x264 = '-an', '-c:v', 'libx264', '-preset', 'slow', '-pix_fmt', 'yuv420p', '-movflags', '+faststart'
    $of = @{}
    foreach ($test in 'monitor', 'game', 'pages') { $of[$test] = Join-Path $Work "site-$test.mkv" }
    $from = @{
        live = 'monitor'; back = 'monitor'; end = 'monitor'; tabs = 'monitor'; game = 'game'; power = 'game'; details = 'game'
        events = 'pages'; startup = 'pages'; uninstall = 'pages'; themes = 'pages'; look = 'pages'
    }
    # The narrow cards show only the side of the window where it happens.
    $crop = @{ details = 'crop=998:1240:922:0,'; look = 'crop=998:1240:922:0,'; themes = 'crop=998:1240:0:0,' }
    $clips = @{}
    foreach ($line in $said) {
        if ($line -match 'CLIP (\w+) ([\d.]+) ([\d.]+)') { $clips[$Matches[1]] = $Matches[2], $Matches[3] }
    }
    foreach ($name in $clips.Keys) {
        $start, $end = $clips[$name]
        $film = $of[$from[$name]]
        $size = if ($crop[$name]) { $crop[$name] + 'scale=800:-2:flags=lanczos' } else { 'scale=1440:-2:flags=lanczos' }
        $cut = "trim=${start}:${end},setpts=PTS-STARTPTS,$size"
        Invoke-Checked ffmpeg (@('-y', '-v', 'error', '-i', $film, '-vf', $cut, '-crf', '25') + $x264 + (Join-Path $media "$name.mp4"))
        Invoke-Checked ffmpeg '-y', '-v', 'error', '-i', $film, '-vf', $cut, '-frames:v', '1', '-c:v', 'libwebp', '-q:v', '80', (Join-Path $media "$name.webp")
    }
    # The first film of the page: these one after the other, without the half second in which each goes back to its beginning.
    $tour = 'live', 'back', 'end', 'game', 'power', 'startup', 'uninstall', 'themes'
    $inputs = @(); $graph = @(); $last = 'v0'; $at = 0.0
    foreach ($i in 0..($tour.Count - 1)) {
        $start, $end = [double[]]$clips[$tour[$i]]
        $end -= 0.5
        $inputs += '-i', $of[$from[$tour[$i]]]
        $graph += "[${i}:v]trim=${start}:${end},setpts=PTS-STARTPTS,fps=30,scale=1600:-2:flags=lanczos,format=yuv420p,settb=1/30[v$i]"
        if ($i) {
            $at -= 0.3
            $graph += "[$last][v$i]xfade=transition=fade:duration=0.3:offset=$([math]::Round($at, 3))[x$i]"
            $last = "x$i"
        }
        $at += $end - $start
    }
    Invoke-Checked ffmpeg (@('-y', '-v', 'error') + $inputs + '-filter_complex', ($graph -join ';'), '-map', "[$last]", '-crf', '26' + $x264 + (Join-Path $media 'tour.mp4'))
    Invoke-Checked ffmpeg '-y', '-v', 'error', '-i', (Join-Path $media 'tour.mp4'), '-frames:v', '1', '-c:v', 'libwebp', '-q:v', '82', (Join-Path $media 'tour.webp')
    Remove-Item ([string[]]$of.Values)
    Get-ChildItem $media | Format-Table Name, Length
}

$old = $env:TASKCONTROL_FILM, $env:CARGO_PROFILE_DEV_OPT_LEVEL, $env:TASKCONTROL_FPS
Push-Location (Split-Path $PSScriptRoot)
try {
    $env:TASKCONTROL_FILM = (Resolve-Path $Work).Path
    $env:CARGO_PROFILE_DEV_OPT_LEVEL = '2' # over 2000 large pictures
    if ($Site) { New-SiteClips; return }
    # Not those of the website.
    Invoke-Checked cargo 'test', '--lib', 'ui::window::layers::film::', '--', '--skip', 'site_', '--ignored', '--nocapture', '--test-threads=1'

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
    $env:TASKCONTROL_FILM, $env:CARGO_PROFILE_DEV_OPT_LEVEL, $env:TASKCONTROL_FPS = $old
    Pop-Location
}
