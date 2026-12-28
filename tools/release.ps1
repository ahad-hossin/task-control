<#
.SYNOPSIS
Makes a signing key, or a signed release of Task Control in .claude\cache\release\<version>.

.DESCRIPTION
It uploads and publishes nothing and creates no tag. A small window asks for the password of a key, so that it
can be pasted. The password is only handed to OpenSSL, the one that comes with Git, and never written or shown.

A release needs: a clean main equal to origin/main (it is fetched for that), the same version in Cargo.toml and
assets\app.rc, KEYS and BASE in src\update.rs filled in, and passing tests. The folder then holds update.txt
and taskcontrol.exe, checked with the program's own code.

.PARAMETER NewKey
Makes a password-protected EC P-256 key in -Folder, prints its public key for KEYS and writes that into
taskcontrol-update.public.txt beside it. Only the public key may be shown to others.

.PARAMETER Folder
With -NewKey: an existing folder outside the repository. An existing file is never overwritten.

.PARAMETER Key
The key file that signs the release.

.PARAMETER Notes
A UTF-8 text file: what is new, one line each.

.PARAMETER MinSchema
The oldest history schema that the new version can take over.

.PARAMETER InstalledKey
Only for a release that replaces the keys in KEYS: the public key (128 hex digits) that the installed copies
have for the key that signs. Without it the release is checked against KEYS.

.EXAMPLE
powershell -ExecutionPolicy Bypass -File tools\release.ps1 -NewKey -Folder E:\keys

.EXAMPLE
powershell -ExecutionPolicy Bypass -File tools\release.ps1 -Key E:\keys\taskcontrol-update.key -Notes E:\notes.txt
#>
param(
    [switch]$NewKey,
    [string]$Folder,
    [string]$Key,
    [string]$Notes,
    [ValidateRange(1, 1000)][int]$MinSchema = 1,
    [ValidatePattern('^([0-9a-f]{128})?$')][string]$InstalledKey
)

$ErrorActionPreference = 'Stop'
$Repo = Split-Path $PSScriptRoot
$Target = Join-Path $Repo 'target'

# The one in the folder of Git, wherever that is.
function Find-OpenSsl {
    $git = Get-Command git -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if (-not $git) { throw 'git.exe is not on the PATH. OpenSSL comes with Git for Windows.' }
    $dir = Split-Path $git.Source
    while ($dir) {
        foreach ($at in 'mingw64\bin\openssl.exe', 'usr\bin\openssl.exe') {
            $found = Join-Path $dir $at
            if (Test-Path -LiteralPath $found) { return $found }
        }
        $dir = Split-Path $dir
    }
    throw "There is no openssl.exe in the folders of $($git.Source). Install Git for Windows."
}

# In this repository, its worktrees, or any other one.
function Test-InRepository([string]$Path) {
    $ErrorActionPreference = 'Continue' # git says "not a repository" on stderr
    $null = & git -C $Path rev-parse --git-dir 2>$null
    if ($LASTEXITCODE -eq 0) { return $true }
    $common = & git -C $Repo rev-parse --path-format=absolute --git-common-dir
    if ($LASTEXITCODE) { throw 'git cannot read this repository.' }
    $root = (Split-Path ([IO.Path]::GetFullPath($common))).TrimEnd('\') + '\'
    ([IO.Path]::GetFullPath($Path).TrimEnd('\') + '\').StartsWith($root, [StringComparison]::OrdinalIgnoreCase)
}

# OpenSSL writes SEQUENCE { INTEGER r, INTEGER s }; the program wants r and s, 32 bytes each.
function ConvertTo-RawSignature([byte[]]$Der) {
    $bad = 'OpenSSL made a signature that this script cannot read.'
    if ($Der.Length -lt 8 -or $Der[0] -ne 0x30 -or $Der[1] -ne $Der.Length - 2) { throw $bad }
    $raw = New-Object byte[] 64
    $at = 2
    foreach ($to in 0, 32) {
        if ($at + 2 -gt $Der.Length -or $Der[$at] -ne 2) { throw $bad }
        $n = [int]$Der[$at + 1]
        $at += 2
        if ($n -lt 1 -or $at + $n -gt $Der.Length) { throw $bad }
        $skip = 0 # the zero that keeps a high number positive
        while ($skip -lt $n - 1 -and $Der[$at + $skip] -eq 0) { $skip++ }
        $len = $n - $skip
        if ($len -gt 32) { throw $bad }
        [Array]::Copy($Der, $at + $skip, $raw, $to + 32 - $len, $len) # a short number gets zeros in front
        $at += $n
    }
    if ($at -ne $Der.Length) { throw $bad }
    , $raw
}

# Only what every keyboard and code page has, or the password could not be typed elsewhere.
function Test-Password([string]$Text) { $Text -cmatch '^[\x21-\x7e]([\x20-\x7e]{10,}[\x21-\x7e])$' }

# A window with one field to paste or type into.
function Read-Password([string]$Title) {
    Add-Type -AssemblyName System.Windows.Forms, System.Drawing
    $form = New-Object Windows.Forms.Form -Property @{
        Text = 'Task Control'; ClientSize = '440,176'; StartPosition = 'CenterScreen'; TopMost = $true
        FormBorderStyle = 'FixedDialog'; MaximizeBox = $false; MinimizeBox = $false
        Font = New-Object Drawing.Font 'Segoe UI', 10
    }
    $head = New-Object Windows.Forms.Label -Property @{ Text = $Title; Location = '16,14'; Size = '408,24' }
    $field = New-Object Windows.Forms.TextBox -Property @{
        Location = '16,44'; Width = 408; UseSystemPasswordChar = $true; AccessibleName = $Title
    }
    $show = New-Object Windows.Forms.CheckBox -Property @{ Text = 'Show'; Location = '16,78'; Size = '80,24' }
    $hint = New-Object Windows.Forms.Label -Property @{ Location = '100,80'; Size = '324,40' }
    $ok = New-Object Windows.Forms.Button -Property @{
        Text = 'OK'; Location = '228,130'; Size = '94,32'; DialogResult = 'OK'; Enabled = $false
    }
    $cancel = New-Object Windows.Forms.Button -Property @{
        Text = 'Cancel'; Location = '330,130'; Size = '94,32'; DialogResult = 'Cancel'
    }
    $say = {
        $ok.Enabled = Test-Password $field.Text
        $hint.Text = if ($ok.Enabled) { "$($field.Text.Length) characters" }
        else { "$($field.Text.Length) characters. At least 12 letters, digits or signs, no space at the ends." }
    }
    $field.add_TextChanged($say)
    $show.add_CheckedChanged({ $field.UseSystemPasswordChar = -not $show.Checked })
    $form.Controls.AddRange(@($head, $field, $show, $hint, $ok, $cancel))
    $form.AcceptButton = $ok
    $form.CancelButton = $cancel
    & $say
    try {
        if ($form.ShowDialog() -ne 'OK') { throw 'Cancelled. Nothing was made.' }
        $field.Text
    } finally {
        $form.Dispose()
    }
}

# Runs $Do while OpenSSL can read the password. The environment is seen only by programs of this user.
function Use-Password([string]$Title, [scriptblock]$Do) {
    $env:TC_KEY_PASSWORD = Read-Password $Title
    try { & $Do } finally { $env:TC_KEY_PASSWORD = '' }
}

# x and y, as 64 bytes. $Scratch is a file that is written and deleted.
function Get-PublicKey([string]$OpenSsl, [string]$KeyFile, [string]$Scratch) {
    & $OpenSsl pkey -in $KeyFile -passin env:TC_KEY_PASSWORD -pubout -outform DER -out $Scratch
    if ($LASTEXITCODE) { throw 'OpenSSL could not read the key.' }
    $der = [IO.File]::ReadAllBytes($Scratch)
    Remove-Item -LiteralPath $Scratch
    # A P-256 public key: 26 bytes of header, then 4, x, y.
    if ($der.Length -ne 91 -or $der[26] -ne 4) { throw 'This is not a P-256 key.' }
    , [byte[]]$der[27..90]
}

function New-KeyFile([string]$OpenSsl, [string]$Path) {
    try {
        # shortcut: OpenSSL's default password stretching (2048 rounds), so the password has to be long.
        & $OpenSsl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -aes-256-cbc `
            -pass env:TC_KEY_PASSWORD -out $Path
        if ($LASTEXITCODE) { throw 'OpenSSL made no key.' }
        $public = Get-PublicKey $OpenSsl $Path "$Path.pub"
    } catch {
        Remove-Item -LiteralPath $Path, "$Path.pub" -ErrorAction SilentlyContinue
        throw
    }
    $public
}

# Writes taskcontrol.exe and update.txt into the new folder $Dir.
function Write-Release([string]$OpenSsl, [string]$KeyFile, [string]$Exe, [string]$Version, [string[]]$New,
    [int]$MinSchema, [string]$Dir) {
    $null = New-Item -ItemType Directory -Path $Dir
    $copy = Join-Path $Dir 'taskcontrol.exe'
    Copy-Item -LiteralPath $Exe -Destination $copy
    $lines = @(
        'Task Control update 1'
        "version $Version"
        "size $((Get-Item -LiteralPath $copy).Length)"
        "sha256 $((Get-FileHash -LiteralPath $copy -Algorithm SHA256).Hash.ToLowerInvariant())"
        "min_schema $MinSchema"
        $New | ForEach-Object { "new $_" }
    )
    $signed = (New-Object Text.UTF8Encoding $false).GetBytes(($lines -join "`n") + "`n")
    $in, $out = (Join-Path $Dir 'signed'), (Join-Path $Dir 'signature')
    [IO.File]::WriteAllBytes($in, $signed)
    & $OpenSsl dgst -sha256 -sign $KeyFile -passin env:TC_KEY_PASSWORD -out $out $in
    if ($LASTEXITCODE) { throw 'OpenSSL did not sign.' }
    $raw = ConvertTo-RawSignature ([IO.File]::ReadAllBytes($out))
    Remove-Item -LiteralPath $in, $out
    $first = [Text.Encoding]::ASCII.GetBytes([BitConverter]::ToString($raw).Replace('-', '').ToLowerInvariant() + "`n")
    [IO.File]::WriteAllBytes((Join-Path $Dir 'update.txt'), [byte[]]($first + $signed))
}

# Has the program's own code judge the folder.
function Test-Release([string]$Dir, [string]$InstalledKey) {
    $env:TC_RELEASE = $Dir
    $env:TC_RELEASE_KEY = $InstalledKey # empty removes it
    try {
        $said = & cargo test --locked --target-dir $Target --lib update::tests::release_folder -- --ignored --exact | Out-String
        Write-Host $said
        # A test that is not found passes too, so it is counted.
        if ($LASTEXITCODE -or $said -notmatch ' 1 passed') { throw 'The program does not accept this release.' }
    } finally {
        $env:TC_RELEASE = $env:TC_RELEASE_KEY = ''
    }
}

# A trial loads the functions with a dot.
if ($MyInvocation.InvocationName -eq '.') { return }

$openssl = Find-OpenSsl

if ($NewKey) {
    if (-not $Folder) { throw 'Name the folder for the key: -NewKey -Folder <folder>' }
    if (-not (Test-Path -LiteralPath $Folder -PathType Container)) { throw "$Folder is not a folder." }
    $dir = (Resolve-Path -LiteralPath $Folder).ProviderPath
    # A "\" before the closing quote would garble what git is given.
    if ($dir -ne [IO.Path]::GetPathRoot($dir)) { $dir = $dir.TrimEnd('\') }
    if (Test-InRepository $dir) { throw 'A key never goes into the repository. Name another folder.' }
    $path = Join-Path $dir 'taskcontrol-update.key'
    if (Test-Path -LiteralPath $path) { throw "$path exists. It is not overwritten." }
    $public = Use-Password "New password for the key in $dir" { New-KeyFile $openssl $path }
    Write-Host "`nThe key: $path`nFor KEYS in src\update.rs:"
    Write-Host "    [$(($public | ForEach-Object { '0x{0:x2}' -f $_ }) -join ', ')],"
    $hex = [BitConverter]::ToString($public).Replace('-', '').ToLowerInvariant()
    [IO.File]::WriteAllText((Join-Path $dir 'taskcontrol-update.public.txt'), "$hex`r`n")
    Write-Host "The same as hex, also in taskcontrol-update.public.txt: $hex"
    return
}

if (-not $Key -or -not $Notes) { throw 'Give -Key <key file> -Notes <text file>, or -NewKey -Folder <folder>.' }
$Key = (Resolve-Path -LiteralPath $Key).ProviderPath
if (Test-InRepository (Split-Path $Key)) { throw 'The key is in a repository. Move it out, and think of it as known.' }
$new = @([IO.File]::ReadAllLines((Resolve-Path -LiteralPath $Notes).ProviderPath) |
    ForEach-Object { $_.Trim() } | Where-Object { $_ })
if (-not $new) { throw "$Notes is empty. Say what is new." }
if ($new -match '\p{Cc}') { throw "$Notes has a tab or another control character." }

$source = [IO.File]::ReadAllText((Join-Path $Repo 'src\update.rs'))
if ($source -match 'const KEYS: &\[Key\] = &\[\s*\];') { throw 'KEYS in src\update.rs is empty.' }
if ($source -match 'const BASE: &str = "[^"]*<') { throw 'BASE in src\update.rs is not filled in.' }

$branch = & git -C $Repo rev-parse --abbrev-ref HEAD
if ($branch -ne 'main') { throw "Releases are made from main, not from $branch." }
if (& git -C $Repo status --porcelain) { throw 'There are changes that are not committed.' }
& git -C $Repo fetch --quiet origin main
if ($LASTEXITCODE) { throw 'origin/main could not be fetched.' }
$head = & git -C $Repo rev-parse HEAD
$origin = & git -C $Repo rev-parse refs/remotes/origin/main
if ($head -ne $origin) { throw 'main is not equal to origin/main.' }

if ([IO.File]::ReadAllText((Join-Path $Repo 'Cargo.toml')) -notmatch '(?m)^version = "(\d+\.\d+\.\d+)"') {
    throw 'No plain version like 1.2.3 in Cargo.toml.'
}
$version = $Matches[1]
$rc = [IO.File]::ReadAllText((Join-Path $Repo 'assets\app.rc'))
$numbers = $version.Replace('.', ',') + ',0'
if ($rc -notmatch "(?m)^#define VERSION_TEXT `"$([regex]::Escape($version))`"\r?`$" -or
    $rc -notmatch "(?m)^#define VERSION_NUMBERS $numbers\r?`$") {
    throw "assets\app.rc does not say version $version. Run tools\app-res.ps1."
}

$out = Join-Path $Repo ".claude\cache\release\$version"
if (Test-Path -LiteralPath $out) { throw "$out exists. Delete it to make this release again." }
$work = "$out.tmp"
if (Test-Path -LiteralPath $work) { Remove-Item -LiteralPath $work -Recurse -Force }
$null = New-Item -ItemType Directory -Force -Path (Split-Path $out)

Push-Location $Repo
try {
    & cargo test --locked --target-dir $Target --lib
    if ($LASTEXITCODE) { throw 'The tests fail.' }
    & cargo build --release --locked --target-dir $Target
    if ($LASTEXITCODE) { throw 'The build fails.' }
    $exe = Join-Path $Target 'release\taskcontrol.exe'
    # app.res is compiled by hand, so it can be behind app.rc.
    $built = (Get-Item -LiteralPath $exe).VersionInfo.FileVersion
    if ($built -ne $version) { throw "The program says it is $built. Run tools\app-res.ps1." }

    Use-Password 'Password of the key that signs' {
        Write-Release $openssl $Key $exe $version $new $MinSchema $work
    }
    Test-Release $work $InstalledKey
    Rename-Item -LiteralPath $work -NewName $version
} finally {
    Pop-Location
}
Write-Host "The release is in $out. Nothing was uploaded."
