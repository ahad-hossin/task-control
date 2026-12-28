<#
.SYNOPSIS
Takes pictures of the Monitor screen in light and dark, at 100% and 150%.

.DESCRIPTION
Exit Task Control first (tray icon, Exit) and start it again afterwards: only one copy can run, and the pictures
come from separate copies. The script says so and does nothing while a copy is running.

It starts target\release\taskcontrol.exe with an empty data folder of its own (--data), once for each picture, and
writes the theme into that folder's history file, because the program reads its settings only once per start. Your
history, theme, accent and Windows settings are never touched. The folder is made in ProgramData, by the program
itself, so that it passes the program's check (administrators only, on a local drive). At the end, also after
Ctrl+C, the copy is ended and the folder deleted. Only closing the whole console window leaves them behind.

The pictures show the real screen, so for about 5 minutes leave the mouse, the keyboard and other windows alone. The
pointer is moved out of the way for a moment and put back. On a small screen the 150% window is cut to fit, which
the table says. The colors are those of the default accent; turn high contrast off.

It needs an administrator prompt because the program runs as administrator, and Windows lets no normal program close
its window or write to its folder.

The files are target\shots\monitor-{light,dark}-{100,150}.png. Older ones are replaced.
Exit code: 0 when all four were taken in the right theme, otherwise 1.

.PARAMETER Seconds
How long each copy records before its picture is taken, so that the graphs are not empty.

.EXAMPLE
powershell -ExecutionPolicy Bypass -File tools\shots.ps1

Run it from an administrator prompt in the repository folder.
#>
#Requires -RunAsAdministrator
param([ValidateRange(5, 3600)][int]$Seconds = 60)

. (Join-Path $PSScriptRoot 'budget.ps1') # shared functions

Add-Type -ReferencedAssemblies System.Drawing -TypeDefinition @'
using System;
using System.Drawing;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;
using System.Threading;

public class TcShot {
    public int Width, Height;
    public bool Dark;

    [DllImport("user32.dll")] static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
    [DllImport("user32.dll")] static extern bool GetClientRect(IntPtr window, out Rectangle r);
    [DllImport("user32.dll")] static extern bool ClientToScreen(IntPtr window, ref Point p);
    [DllImport("user32.dll")] static extern bool GetCursorPos(out Point p);
    [DllImport("user32.dll")] static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] static extern int GetSystemMetrics(int index);
    [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] static extern bool SetForegroundWindow(IntPtr window);

    /// Saves what the screen shows of the window: its client area, which is all that is visible of it.
    public static TcShot Take(IntPtr window, string file) {
        // Without this Windows would give scaled sizes on a scaled monitor.
        IntPtr before = SetThreadDpiAwarenessContext(new IntPtr(-4));
        Point pointer;
        bool moved = GetCursorPos(out pointer);
        try {
            SetCursorPos(GetSystemMetrics(76), GetSystemMetrics(77)); // top left of all monitors
            SetForegroundWindow(window);
            Thread.Sleep(1000);
            if (GetForegroundWindow() != window)
                throw new InvalidOperationException("another window was in front");
            Rectangle r; // left, top, right, bottom; the first two are 0
            Point corner = new Point();
            if (!GetClientRect(window, out r) || !ClientToScreen(window, ref corner) || r.Width < 1 || r.Height < 1)
                throw new InvalidOperationException("the window is gone or minimized");
            using (var bitmap = new Bitmap(r.Width, r.Height, PixelFormat.Format24bppRgb)) {
                using (var g = Graphics.FromImage(bitmap))
                    g.CopyFromScreen(corner, Point.Empty, bitmap.Size);
                bitmap.Save(file, ImageFormat.Png);
                float sum = 0;
                for (int i = 0; i < 400; i++)
                    sum += bitmap.GetPixel(r.Width * (i % 20) / 20, r.Height * (i / 20) / 20).GetBrightness();
                return new TcShot { Width = r.Width, Height = r.Height, Dark = sum / 400 < 0.5f };
            }
        } finally {
            if (moved) SetCursorPos(pointer.X, pointer.Y);
            SetThreadDpiAwarenessContext(before);
        }
    }
}
'@

function Get-ShotCheck([string]$Name, [string]$Theme, [int]$Dpi, $Shot, [string]$Problem) {
    # Halves round up, as in the program.
    $limit = '{0} x {1}, {2}' -f [math]::Floor(853 * $Dpi / 96 + 0.5), [math]::Floor(959 * $Dpi / 96 + 0.5), $Theme
    if ($Problem) { return New-Check $Name $Problem $limit $false }
    $seen = if ($Shot.Dark) { 'dark' } else { 'light' }
    $size = '{0} x {1}' -f $Shot.Width, $Shot.Height
    $cut = if ("$size, $Theme" -ne $limit) { ' (cut to fit the screen)' }
    New-Check $Name "$size, $seen$cut" $limit ($seen -eq $Theme)
}

if ($MyInvocation.InvocationName -eq '.') { return }

# ----- Main part -----

$code = 1
$data = Join-Path $env:ProgramData "Task Control shots $([guid]::NewGuid().ToString('N'))"
$history = Join-Path $data 'history.db'
$script:own = $null

function Start-OwnCopy([int]$Dpi) {
    $script:own = Start-Process -FilePath $Exe -ArgumentList "--data `"$data`" --dpi $Dpi --tray" -PassThru
    $clock = [Diagnostics.Stopwatch]::StartNew()
    while ([TcWin]::Find($own.Id, 'TaskControl.Controller') -eq [IntPtr]::Zero) {
        if ($own.HasExited) { throw 'Task Control ended at once. Is another copy running?' }
        if ($clock.Elapsed.TotalSeconds -gt 15) { throw 'Task Control did not reach the tray within 15 seconds.' }
        Start-Sleep -Milliseconds 100
    }
}

# Exit, as from the tray menu: closing the controller window ends the program and closes its history file.
# Only ever for the copy started above.
function Stop-OwnCopy {
    if (-not $own) { return }
    if (-not $own.HasExited) {
        [TcWin]::Close([TcWin]::Find($own.Id, 'TaskControl.Controller'))
        if (-not $own.WaitForExit(15000)) { $own.Kill(); $own.WaitForExit() }
    }
    $script:own = $null
}

try {
    Assert-Built
    if (Get-Process -Name taskcontrol -ErrorAction SilentlyContinue) {
        throw 'Task Control is running. Exit it (tray icon, Exit), run this again, and start it again afterwards.'
    }
    $folder = Join-Path (Split-Path (Split-Path $Exe)) 'shots'
    $null = New-Item -ItemType Directory -Force -Path $folder
    $long = [math]::Ceiling((4 * $Seconds + 60) / 60)
    Write-Host "Taking 4 pictures, about $long minutes. Leave the mouse and keyboard alone."

    # The first start only makes the folder and the history file.
    Start-OwnCopy 96
    $clock = [Diagnostics.Stopwatch]::StartNew()
    while (-not (Test-Path -LiteralPath $history)) {
        if ($clock.Elapsed.TotalSeconds -gt 15) { throw "Task Control made no history file in $data." }
        Start-Sleep -Milliseconds 100
    }
    Stop-OwnCopy

    $checks = foreach ($theme in 'light', 'dark') {
        $null = [TcDb]::Run($history, "INSERT OR REPLACE INTO meta(key,value) VALUES('theme','$theme')", $true)
        foreach ($dpi in 96, 144) {
            $name = "monitor-$theme-$($dpi * 100 / 96).png"
            $file = Join-Path $folder $name
            if (Test-Path -LiteralPath $file) { Remove-Item -LiteralPath $file }
            Start-OwnCopy $dpi
            Start-Sleep -Seconds $Seconds
            $shot = $null; $problem = ''
            try {
                Open-Window $own "--data `"$data`" --dpi $dpi"
                Start-Sleep -Seconds 3
                $shot = [TcShot]::Take((Get-MainWindow $own), $file)
            } catch { $problem = $_.Exception.GetBaseException().Message }
            Stop-OwnCopy
            Get-ShotCheck $name $theme $dpi $shot $problem
        }
    }
    $code = Show-Check $checks
    Write-Host "Pictures: $folder"
} catch {
    Write-Host "No pictures: $($_.Exception.Message)"
} finally {
    Stop-OwnCopy
    if (Test-Path -LiteralPath $data) {
        try { Remove-Item -LiteralPath $data -Recurse -Force }
        catch { Write-Host "Please delete this folder yourself: $data" }
    }
}
exit $code
