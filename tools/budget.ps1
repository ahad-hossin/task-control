<#
.SYNOPSIS
Measures Task Control against its memory, CPU and size limits.

.DESCRIPTION
Start target\release\taskcontrol.exe --tray first and leave it in the tray. The script measures it for about
65 seconds: 20 s in the tray, 20 s with the window open, 10 s after the window was closed again. The window
comes to the front once; leave it alone. Afterwards it is as it was before, also after Ctrl+C.

Only the copy from this repository's target\release folder is measured. No other program is touched.

"Memory" is the private working set, the number Task Manager shows as "Memory" (column "Memory (private
working set)"). It is read with GetProcessMemoryInfo, which does not depend on the language of Windows.
That needs Windows 11 22H2, or Windows 10 22H2 with its updates. 1 MB is 1024 x 1024 bytes, as in Task Manager.

Exit code: 0 when every limit is met, otherwise 1.

.EXAMPLE
powershell -ExecutionPolicy Bypass -File tools\budget.ps1

Run it from an administrator prompt in the repository folder.
#>
#Requires -RunAsAdministrator
param()

# soak.ps1 and shots.ps1 load this file for the shared functions down to "Main part".
$ErrorActionPreference = 'Stop'
$Exe = Join-Path (Split-Path $PSScriptRoot) 'target\release\taskcontrol.exe'

Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;

[assembly: DefaultDllImportSearchPaths(DllImportSearchPath.System32)]

public static class TcWin {
    // PROCESS_MEMORY_COUNTERS_EX2
    [StructLayout(LayoutKind.Sequential)]
    struct Counters {
        public uint Size, PageFaults;
        public UIntPtr PeakWs, Ws, PeakPaged, Paged, PeakNonPaged, NonPaged, Pagefile, PeakPagefile;
        public UIntPtr Private, PrivateWs;
        public ulong SharedCommit;
    }
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool K32GetProcessMemoryInfo(IntPtr process, ref Counters c, uint size);
    [DllImport("user32.dll")]
    public static extern int GetGuiResources(IntPtr process, int kind);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    static extern IntPtr FindWindowExW(IntPtr parent, IntPtr after, string cls, IntPtr title);
    [DllImport("user32.dll")]
    static extern uint GetWindowThreadProcessId(IntPtr window, out int pid);
    [DllImport("user32.dll", SetLastError = true)]
    static extern bool PostMessageW(IntPtr window, uint msg, IntPtr w, IntPtr l);

    /// Private working set and private bytes.
    public static long[] Memory(IntPtr process) {
        var c = new Counters();
        c.Size = (uint)Marshal.SizeOf(c);
        if (!K32GetProcessMemoryInfo(process, ref c, c.Size))
            throw new Win32Exception(Marshal.GetLastWin32Error());
        return new long[] { (long)c.PrivateWs, (long)c.Private };
    }

    /// The window of this class that belongs to this process, or zero.
    public static IntPtr Find(int pid, string cls) {
        IntPtr w = IntPtr.Zero;
        while ((w = FindWindowExW(IntPtr.Zero, w, cls, IntPtr.Zero)) != IntPtr.Zero) {
            int owner;
            GetWindowThreadProcessId(w, out owner);
            if (owner == pid) return w;
        }
        return w;
    }

    public static void Close(IntPtr window) {
        PostMessageW(window, 0x10, IntPtr.Zero, IntPtr.Zero); // WM_CLOSE
    }
}

/// The SQLite that comes with Windows.
public static class TcDb {
    [DllImport("winsqlite3.dll")]
    static extern int sqlite3_open_v2(byte[] file, out IntPtr db, int flags, IntPtr vfs);
    [DllImport("winsqlite3.dll")]
    static extern int sqlite3_busy_timeout(IntPtr db, int ms);
    [DllImport("winsqlite3.dll")]
    static extern int sqlite3_prepare_v2(IntPtr db, byte[] sql, int len, out IntPtr stmt, IntPtr tail);
    [DllImport("winsqlite3.dll")]
    static extern int sqlite3_step(IntPtr stmt);
    [DllImport("winsqlite3.dll")]
    static extern long sqlite3_column_int64(IntPtr stmt, int column);
    [DllImport("winsqlite3.dll")]
    static extern int sqlite3_finalize(IntPtr stmt);
    [DllImport("winsqlite3.dll")]
    static extern int sqlite3_close_v2(IntPtr db);

    /// Runs one statement on an existing file. Returns the number in its first row, or 0 without one.
    public static long Run(string file, string sql, bool write) {
        IntPtr db, stmt = IntPtr.Zero;
        int code = sqlite3_open_v2(Encoding.UTF8.GetBytes(file + "\0"), out db, write ? 2 : 1, IntPtr.Zero);
        try {
            if (code == 0) {
                sqlite3_busy_timeout(db, 5000);
                code = sqlite3_prepare_v2(db, Encoding.UTF8.GetBytes(sql + "\0"), -1, out stmt, IntPtr.Zero);
            }
            if (code == 0) code = sqlite3_step(stmt);
            if (code == 100) return sqlite3_column_int64(stmt, 0);
            if (code == 101) return 0;
            throw new InvalidOperationException("SQLite error " + code + " in " + file);
        } finally {
            sqlite3_finalize(stmt);
            sqlite3_close_v2(db);
        }
    }
}
'@

function Assert-Built {
    if (-not (Test-Path -LiteralPath $Exe)) { throw "$Exe does not exist. Run: cargo build --release" }
}

# The tray copy that was started from $Exe. A --dbinfo or --headless run has no controller window.
function Get-TrayCopy {
    Assert-Built
    $all = @(Get-Process -Name taskcontrol -ErrorAction SilentlyContinue)
    $copy = $all | Where-Object {
        $_.Path -eq $Exe -and [TcWin]::Find($_.Id, 'TaskControl.Controller') -ne [IntPtr]::Zero
    } | Select-Object -First 1
    if ($copy) { return $copy }
    if ($all) { throw "The running Task Control is not the tray copy of $Exe. Exit it and start that one." }
    throw "Task Control is not running. Start $Exe with --tray and wait for its tray icon."
}

function Assert-Running($Copy) {
    if ($Copy.HasExited) { throw 'Task Control ended during the run.' }
}

function Get-MainWindow($Copy) { [TcWin]::Find($Copy.Id, 'TaskControl.Main') }

function Test-WindowOpen($Copy) { (Get-MainWindow $Copy) -ne [IntPtr]::Zero }

function Wait-Window($Copy, [bool]$Open) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    while ((Test-WindowOpen $Copy) -ne $Open) {
        Assert-Running $Copy
        if ($clock.Elapsed.TotalSeconds -gt 10) {
            throw "The window did not $(if ($Open) { 'open' } else { 'close' }) within 10 seconds."
        }
        Start-Sleep -Milliseconds 100
    }
}

# A second start asks the running copy for its window and ends.
function Open-Window($Copy, [string]$Arguments) {
    Assert-Running $Copy
    $start = @{ FilePath = $Exe; PassThru = $true }
    if ($Arguments) { $start.ArgumentList = $Arguments }
    $second = Start-Process @start
    if (-not $second.WaitForExit(10000)) {
        $second.Kill()
        throw 'The second start did not hand over to the running copy.'
    }
    $second.Dispose()
    Wait-Window $Copy $true
}

function Close-Window($Copy) {
    $window = Get-MainWindow $Copy
    if ($window -eq [IntPtr]::Zero) { return }
    [TcWin]::Close($window)
    Wait-Window $Copy $false
}

function Restore-Window($Copy, [bool]$WasOpen) {
    if (-not $Copy -or $Copy.HasExited) { return }
    try {
        if (-not $WasOpen) { Close-Window $Copy } elseif (-not (Test-WindowOpen $Copy)) { Open-Window $Copy }
    } catch { Write-Host "The window was not put back: $($_.Exception.Message)" }
}

function Get-Median([double[]]$Values) {
    $sorted = @($Values | Sort-Object)
    $half = [math]::Floor($sorted.Count / 2)
    if ($sorted.Count % 2) { $sorted[$half] } else { ($sorted[$half - 1] + $sorted[$half]) / 2 }
}

# $Pass is $null for a line without a limit.
function New-Check([string]$Check, [string]$Measured, [string]$Limit, $Pass) {
    $result = if ($null -eq $Pass) { 'info' } elseif ($Pass) { 'pass' } else { 'FAIL' }
    [pscustomobject]@{ Check = $Check; Measured = $Measured; Limit = $Limit; Result = $result }
}

# Prints the table and returns the exit code.
function Show-Check($Checks) {
    Write-Host "`n$(($Checks | Format-Table -AutoSize | Out-String -Width 160).Trim())`n"
    [int](@($Checks).Result -contains 'FAIL')
}

# Medians of one sample a second, and the average CPU in percent of the whole PC.
function Measure-Copy($Copy, [int]$Seconds) {
    $ws = @(); $private = @()
    $Copy.Refresh()
    $cpu = $Copy.TotalProcessorTime
    $clock = [Diagnostics.Stopwatch]::StartNew()
    for ($i = 0; $i -lt $Seconds; $i++) {
        Start-Sleep -Seconds 1
        Assert-Running $Copy
        $memory = [TcWin]::Memory($Copy.Handle)
        $ws += $memory[0]; $private += $memory[1]
    }
    $Copy.Refresh()
    $used = ($Copy.TotalProcessorTime - $cpu).TotalSeconds
    [pscustomobject]@{
        MemoryMB  = (Get-Median $ws) / 1MB
        PrivateMB = (Get-Median $private) / 1MB
        Cpu       = 100 * $used / $clock.Elapsed.TotalSeconds / [Environment]::ProcessorCount
    }
}

# $Stages: name, limit in MB and measurement of each stage.
function Get-BudgetCheck($Stages, [double]$ExeBytes) {
    foreach ($s in $Stages) {
        $m = $s.Measured
        $ok = $m.MemoryMB -lt $s.LimitMB
        New-Check "$($s.Name): memory" ('{0:N1} MB' -f $m.MemoryMB) "under $($s.LimitMB) MB" $ok
        New-Check "$($s.Name): CPU" ('{0:N2} %' -f $m.Cpu) ('under {0:N1} %' -f 0.5) ($m.Cpu -lt 0.5)
        New-Check "$($s.Name): private bytes" ('{0:N1} MB' -f $m.PrivateMB) '-' $null
    }
    New-Check 'Size of taskcontrol.exe' ('{0:N2} MB' -f ($ExeBytes / 1MB)) 'under 5 MB' ($ExeBytes -lt 5MB)
}

if ($MyInvocation.InvocationName -eq '.') { return }

# ----- Main part -----

$code = 1
$copy = $null
$wasOpen = $false
try {
    $copy = Get-TrayCopy
    $wasOpen = Test-WindowOpen $copy
    Write-Host 'Measuring for about 65 seconds. The window opens once by itself; leave it alone.'
    if ($wasOpen) { Close-Window $copy; Start-Sleep -Seconds 5 }
    $tray = Measure-Copy $copy 20
    Open-Window $copy
    Start-Sleep -Seconds 5
    $window = Measure-Copy $copy 20
    if (-not (Test-WindowOpen $copy)) { throw 'The window was closed while it was being measured.' }
    Close-Window $copy
    Start-Sleep -Seconds 5
    $after = Measure-Copy $copy 10
    if (Test-WindowOpen $copy) { throw 'The window was opened again while the tray was being measured.' }
    $code = Show-Check (Get-BudgetCheck @(
            @{ Name = 'In the tray'; LimitMB = 15; Measured = $tray }
            @{ Name = 'Window open'; LimitMB = 40; Measured = $window }
            @{ Name = 'After closing'; LimitMB = 15; Measured = $after }
        ) (Get-Item -LiteralPath $Exe).Length)
} catch {
    Write-Host "Not measured: $($_.Exception.Message)"
} finally {
    Restore-Window $copy $wasOpen
}
exit $code
