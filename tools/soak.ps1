<#
.SYNOPSIS
Watches Task Control for an hour for leaks and lost seconds of history.

.DESCRIPTION
Start target\release\taskcontrol.exe --tray first, without --data, and leave it in the tray. Keep the PC awake: seconds
asleep count as lost.

Every 30 seconds one line goes to target\soak-<time>.csv: window state, memory, handles, threads, GDI and USER
objects of the program, and the number of processes on the PC. Every 2 minutes the window is opened or closed,
which takes the keyboard away from whatever you are doing; use -NoWindow to keep working. At the end the window is
as it was before.

The verdict compares samples with the window closed in minutes 10-20 with those of the last 10 minutes. Below 60
minutes these times, the 30 seconds and the 2 minutes all shrink in proportion (samples no closer than 2.5 s, window
changes no closer than 10 s). A short run only shows that the script works; it cannot rule out a leak.

Every line is written at once, so the file is complete also after Ctrl+C. The output of --dbinfo from the start and
the end of the run follows as lines that begin with "#". To load the file:
Get-Content target\soak-<time>.csv | Where-Object { $_ -notlike '#*' } | ConvertFrom-Csv

Exit code: 0 when every limit is met, otherwise 1.

.PARAMETER Minutes
Length of the run, 3 to 1440. The phase gate needs 60.

.PARAMETER NoWindow
Leaves the window alone. It has to be closed, and to stay closed for most of the run.

.EXAMPLE
powershell -ExecutionPolicy Bypass -File tools\soak.ps1 -Minutes 60

Run it from an administrator prompt in the repository folder.

.EXAMPLE
powershell -ExecutionPolicy Bypass -File tools\soak.ps1 -Minutes 60 -NoWindow

The same without opening the window, so that you can go on working.
#>
#Requires -RunAsAdministrator
param(
    [ValidateRange(3, 1440)][int]$Minutes = 60,
    [switch]$NoWindow
)

. (Join-Path $PSScriptRoot 'budget.ps1') # shared functions

# All in seconds. The window changes at every 4th sample.
function Get-SoakPlan([int]$Minutes) {
    $scale = [math]::Min(1.0, $Minutes / 60)
    [pscustomobject]@{
        Every = [math]::Max(2.5, 30 * $scale)
        First = @((600 * $scale), (1200 * $scale))
        Last  = @((60 * $Minutes - 600 * $scale), (60 * $Minutes))
        End   = 60 * $Minutes
    }
}

function Get-SoakSample($Copy, [double]$Seconds, [double]$SinceChange) {
    Assert-Running $Copy
    $Copy.Refresh()
    $memory = [TcWin]::Memory($Copy.Handle)
    [pscustomobject][ordered]@{
        time              = [DateTime]::Now.ToString('s')
        seconds           = [int]$Seconds
        window            = if (Test-WindowOpen $Copy) { 'open' } else { 'closed' }
        since_change      = [int]$SinceChange
        private_ws_bytes  = $memory[0]
        private_bytes     = $memory[1]
        handles           = $Copy.HandleCount
        threads           = $Copy.Threads.Count
        gdi               = [TcWin]::GetGuiResources($Copy.Handle, 0)
        user              = [TcWin]::GetGuiResources($Copy.Handle, 1)
        processes         = [Diagnostics.Process]::GetProcesses().Length
    }
}

# The program is built without a console: PowerShell waits for it only because of the pipe.
function Get-DbInfo {
    $text = & $Exe --dbinfo | Out-String
    if ($LASTEXITCODE -ne 0) { throw 'taskcontrol --dbinfo could not read the history file.' }
    $text.Trim()
}

function Get-DbValue([string]$Info, [string]$Pattern) {
    if ($Info -notmatch "(?m)$Pattern") { throw "Unexpected answer from --dbinfo: $Info" }
    $Matches[1]
}

# $Rows of $Seconds were recorded; $Quick is the answer of quick_check.
function Get-SoakCheck($Samples, $Plan, [string]$Quick, [long]$Rows, [long]$Seconds) {
    # A window that has just closed is still giving memory back.
    $closed = @($Samples | Where-Object { $_.window -eq 'closed' -and [double]$_.since_change -ge 5 })
    $in = {
        param($range)
        @($closed | Where-Object { [double]$_.seconds -ge $range[0] -and [double]$_.seconds -le $range[1] })
    }
    $first = & $in $Plan.First
    $last = & $in $Plan.Last
    if ($first.Count -and $last.Count) {
        $growth = {
            param($value)
            (Get-Median @($last | ForEach-Object $value)) - (Get-Median @($first | ForEach-Object $value))
        }
        $d = (& $growth { [double]$_.private_bytes }) / 1MB
        New-Check 'Private bytes' ('{0:+0.00;-0.00;0.00} MB' -f $d) 'grows under 1 MB' ($d -lt 1)
        $d = & $growth { [double]$_.handles - [double]$_.processes }
        New-Check 'Handles minus processes' ('{0:+0.#;-0.#;0}' -f $d) 'grows under 20' ($d -lt 20)
        $d = & $growth { [double]$_.threads }
        New-Check 'Threads' ('{0:+0.#;-0.#;0}' -f $d) 'no change' ($d -eq 0)
        $d = & $growth { [double]$_.gdi }
        New-Check 'GDI objects' ('{0:+0.#;-0.#;0}' -f $d) 'within 2' ([math]::Abs($d) -le 2)
        $d = & $growth { [double]$_.user }
        New-Check 'USER objects' ('{0:+0.#;-0.#;0}' -f $d) 'within 2' ([math]::Abs($d) -le 2)
    } else {
        New-Check 'Samples with the window closed' "$($first.Count) and $($last.Count)" 'some in both periods' $false
    }
    New-Check 'History file check' $Quick 'ok' ($Quick -eq 'ok')
    $share = if ($Seconds -gt 0) { 100 * $Rows / $Seconds } else { 0 }
    New-Check 'Seconds recorded' ('{0} of {1} ({2:N1} %)' -f $Rows, $Seconds, $share) 'at least 95 %' ($share -ge 95)
}

if ($MyInvocation.InvocationName -eq '.') { return }

# ----- Main part -----

$code = 1
$copy = $null
$wasOpen = $false
$csv = $null
$done = $false
try {
    $copy = Get-TrayCopy
    $wasOpen = Test-WindowOpen $copy
    if ($NoWindow -and $wasOpen) { throw 'With -NoWindow the window must be closed at the start.' }
    $before = Get-DbInfo
    $history = Get-DbValue $before '^file (.+?)\r?$'
    $lastRow = [long](Get-DbValue $before '^s1 rows .* last Some\((\d+)\)')
    $plan = Get-SoakPlan $Minutes
    $target = Split-Path (Split-Path $Exe)
    $csv = Join-Path $target "soak-$([DateTime]::Now.ToString('yyyyMMdd-HHmmss')).csv"

    Write-Host "Watching Task Control for $Minutes minutes. Ctrl+C stops early and keeps the file:`n$csv"
    if ($NoWindow) { Write-Host 'The window is left alone. Keep it closed.' }
    else {
        Write-Host "The window opens or closes by itself every $(4 * $plan.Every) seconds."
        Write-Host 'Each time it opens it takes the keyboard. To go on working, stop now and use -NoWindow.'
    }
    Write-Host ('Samples with the window closed are compared: minutes {0:0.##}-{1:0.##} with {2:0.##}-{3:0.##}.' -f
        ($plan.First + $plan.Last | ForEach-Object { $_ / 60 }))
    if ($Minutes -lt 60) {
        Write-Host 'Below 60 minutes these times are scaled down, and the result says little about slow leaks.'
    }

    if ($wasOpen) { Close-Window $copy; Start-Sleep -Seconds 5 }
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $changed = -5 # nothing to wait for before the first change
    for ($n = 0; $n * $plan.Every -le $plan.End; $n++) {
        $wait = $n * $plan.Every - $clock.Elapsed.TotalSeconds
        if ($wait -gt 0) { Start-Sleep -Milliseconds (1000 * $wait) }
        $now = $n * $plan.Every
        Get-SoakSample $copy $now ($now - $changed) |
            Export-Csv -LiteralPath $csv -Append -NoTypeInformation -Encoding ASCII
        if (-not $NoWindow -and $n -gt 0 -and $n % 4 -eq 0 -and $now -lt $plan.End) {
            if ($n % 8) { Open-Window $copy } else { Close-Window $copy }
            $changed = $now
        }
    }
    $done = $true
} catch {
    Write-Host "Stopped: $($_.Exception.Message)"
} finally {
    if (-not $NoWindow) { Restore-Window $copy $wasOpen }
    if ($csv -and (Test-Path -LiteralPath $csv)) {
        try {
            $after = Get-DbInfo
            $lines = @('dbinfo at the start') + ($before -split '\r?\n')
            $lines += @('dbinfo at the end') + ($after -split '\r?\n')
            Add-Content -LiteralPath $csv -Encoding ASCII -Value ($lines | ForEach-Object { "# $_" })
        } catch {
            $done = $false
            Write-Host "No history figures: $($_.Exception.Message)"
        }
        if (-not $done) { Write-Host "Not finished, so there is no verdict. Samples so far: $csv" }
    }
}
if ($done) {
    try {
        # Counted in the file: the number of rows alone stands still once the oldest are deleted, after 3 days.
        $end = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
        $newest = [TcDb]::Run($history, 'SELECT max(t) FROM s1', $false)
        if ($end - $newest -le 15) { $end = $newest } # rows are written every 10 seconds
        $rows = [TcDb]::Run($history, "SELECT count(*) FROM s1 WHERE t > $lastRow", $false)
        $samples = Get-Content -LiteralPath $csv | Where-Object { $_ -notlike '#*' } | ConvertFrom-Csv
        $quick = Get-DbValue $after '^quick_check (.+?)\r?$'
        $code = Show-Check (Get-SoakCheck $samples $plan $quick $rows ($end - $lastRow))
        Write-Host "Samples: $csv"
    } catch {
        Write-Host "No verdict: $($_.Exception.Message)"
    }
}
exit $code
