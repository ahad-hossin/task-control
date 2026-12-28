# GitHub's runner is a service. Programs without administrator rights may not use its desktop and end with
# 0xC0000142 before their first line. On the desktop of a user they may, so this opens it for the tests that
# start such programs. Anywhere else it only shows the rights.
$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;

public static class Desk {
    [DllImport("user32.dll")] static extern IntPtr GetProcessWindowStation();
    [DllImport("user32.dll")] static extern IntPtr GetThreadDesktop(uint thread);
    [DllImport("kernel32.dll")] static extern uint GetCurrentThreadId();
    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern IntPtr OpenWindowStationW(string name, bool inherit, uint access);
    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern IntPtr OpenDesktopW(string name, uint flags, bool inherit, uint access);
    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern bool GetUserObjectInformationW(IntPtr h, int what, StringBuilder text, int bytes, out int need);
    [DllImport("user32.dll", SetLastError = true)]
    static extern bool GetUserObjectSecurity(IntPtr h, ref uint what, byte[] sd, int bytes, out int need);
    [DllImport("user32.dll", SetLastError = true)]
    static extern bool SetUserObjectSecurity(IntPtr h, ref uint what, byte[] sd);

    static IntPtr Check(IntPtr h) { if (h == IntPtr.Zero) throw new Win32Exception(); return h; }
    static void Check(bool ok) { if (!ok) throw new Win32Exception(); }

    static string Name(IntPtr h) {
        var text = new StringBuilder(256);
        int need;
        Check(GetUserObjectInformationW(h, 2, text, 512, out need)); // UOI_NAME
        return text.ToString();
    }
    static void Work(IntPtr h, string name, byte[] sd) {
        uint what = 4 | 16; // DACL and label
        var now = new byte[4096];
        int need;
        Check(GetUserObjectSecurity(h, ref what, now, now.Length, out need));
        var text = new System.Security.AccessControl.RawSecurityDescriptor(now, 0)
            .GetSddlForm(System.Security.AccessControl.AccessControlSections.Access);
        Console.WriteLine(name + ": " + text);
        if (sd != null) Check(SetUserObjectSecurity(h, ref what, sd));
    }
    public static void Run(byte[] sd) {
        uint access = 0x20000u | (sd != null ? 0xC0000u : 0); // READ_CONTROL, WRITE_DAC, WRITE_OWNER
        string station = Name(GetProcessWindowStation()), desktop = Name(GetThreadDesktop(GetCurrentThreadId()));
        Work(Check(OpenDesktopW(desktop, 0, false, access)), desktop, sd);
        Work(Check(OpenWindowStationW(station, false, access)), station, sd);
    }
}
'@
$sd = $null
if ($env:GITHUB_ACTIONS -eq 'true') {
    # Everyone, and also programs of a low integrity level.
    $raw = New-Object System.Security.AccessControl.RawSecurityDescriptor 'D:(A;;GA;;;WD)S:(ML;;NW;;;LW)'
    $sd = New-Object byte[] $raw.BinaryLength
    $raw.GetBinaryForm($sd, 0)
}
[Desk]::Run($sd)
