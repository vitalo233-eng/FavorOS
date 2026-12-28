# The PowerShell of a Terminal tab (favor-ps starts it, see crates/favor-terminal/src/favor_ps.rs).
# PowerShell asks PSConsoleHostReadLine for the next command: it comes from the input line of bash
# instead of the keyboard, everything else is PowerShell's own (output, errors, Ctrl+C, variables).

Remove-Module PSReadLine -ErrorAction Ignore
$global:__fw = [hashtable]::Synchronized(@{
    Dir = '\\?\unix' + ($env:FAVOR_PS_DIR -replace '/', '\')
    Env = $null; Out = $null; Busy = $false; Ok = $null
    Names = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    # Names that mean something else in Linux, or nothing: they stay on their side.
    Own = [regex]'^(PATH|PATHEXT|PSModulePath|HOME.*|USERPROFILE|TE?MP|TMPDIR|PWD|OLDPWD|SHLVL|_|=.*|LANG|LC_.*|LS_COLORS|TERM.*|COLORTERM|COLUMNS|LINES|WINE.*|FAVOR_.*|LD_.*|XDG_.*|DBUS_.*|DISPLAY|WAYLAND_.*|BASH.*|HIST.*|PS\d|PROMPT.*|POWERSHELL_.*|SHELL|USER|LOGNAME)$'
})
Remove-Item Env:FAVOR_PS_DIR, Env:FAVOR_CMDLINE -ErrorAction Ignore
$utf8 = [System.Text.UTF8Encoding]::new($false)
$__fw.Req = [System.IO.StreamReader]::new([System.IO.FileStream]::new("$($__fw.Dir)\req", 'Open', 'Read', 'ReadWrite', 1), $utf8)
$__fw.Done = [System.IO.FileStream]::new("$($__fw.Dir)\done", 'Open', 'Write', 'ReadWrite', 1)
Remove-Variable utf8
[Console]::OutputEncoding = [Console]::InputEncoding = $OutputEncoding = [System.Text.UTF8Encoding]::new($false)

function global:__fw_send([string]$Text) {
    $b = [System.Text.Encoding]::UTF8.GetBytes($Text)
    $__fw.Done.Write($b, 0, $b.Length); $__fw.Done.Flush()
}
function global:__fw_b64([string]$Text) { [Convert]::ToBase64String([System.Text.Encoding]::UTF8.GetBytes($Text)) }
function global:__fw_text([string]$B64) { [System.Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($B64)) }
function global:__fw_env {
    $h = @{}
    foreach ($e in [Environment]::GetEnvironmentVariables().GetEnumerator()) { if (-not $__fw.Own.IsMatch($e.Key)) { $h[$e.Key] = $e.Value } }
    $h
}

# Lines of the Linux command in front of this one.
function global:__fw_in {
    $s = [System.IO.FileStream]::new("$($__fw.Dir)\in.$($__fw.Id)", 'Open', 'Read', 'ReadWrite', 1)
    __fw_send "I`n"
    $r = [System.IO.StreamReader]::new($s, [System.Text.UTF8Encoding]::new($false))
    try { while ($null -ne ($l = $r.ReadLine())) { $l } } finally { $r.Dispose() }
}
# Text for the Linux command behind it.
function global:__fw_out {
    begin {
        $w = [System.IO.StreamWriter]::new([System.IO.FileStream]::new("$($__fw.Dir)\out.$($__fw.Id)", 'Open', 'Write', 'ReadWrite', 1), [System.Text.UTF8Encoding]::new($false))
        $w.NewLine = "`n"; $w.AutoFlush = $true
    }
    process { foreach ($l in "$_".Split("`n")) { $w.WriteLine($l.TrimEnd()) } }
    clean { if ($w) { $w.Dispose() } }
}

function global:prompt { $__fw.Ok = $?; "`r" }

function global:PSConsoleHostReadLine {
    if ($__fw.Busy) {
        $ok = if ($null -ne $__fw.PipeOk) { $__fw.PipeOk } else { $__fw.Ok }
        $rc = if ($ok) { 0 } elseif ($global:LASTEXITCODE) { $global:LASTEXITCODE } else { 1 }
        $at = Get-Location -PSProvider FileSystem
        $lines = [System.Collections.Generic.List[string]]::new()
        $now = __fw_env
        foreach ($k in $now.Keys) { if ($__fw.Env[$k] -cne $now[$k]) { $lines.Add("E $(__fw_b64 $k) $(__fw_b64 $now[$k])") } }
        foreach ($k in $__fw.Env.Keys) { if (-not $now.ContainsKey($k)) { $lines.Add("E $(__fw_b64 $k)") } }
        # Names bash cannot know: functions and aliases made here.
        foreach ($d in 'Function:', 'Alias:') {
            foreach ($f in Get-ChildItem $d) {
                if ($f.Name -notmatch '^[A-Za-z_][\w.-]*$' -or $f.Name -like '__fw_*' -or $f.Source -or -not $__fw.Names.Add("$d$($f.Name)")) { continue }
                $lines.Add("F $(__fw_b64 $f.Name)")
            }
        }
        # Keys the command did not read belong to the next prompt.
        $keys = ''
        while ([Console]::KeyAvailable) { $k = [Console]::ReadKey($true).KeyChar; if ($k -ne "`0") { $keys += $k } }
        if ($keys) { $lines.Add("K $(__fw_b64 $keys)") }
        $lines.Add("C $(__fw_b64 $at.ProviderPath)")
        $lines.Add("D $rc")
        $__fw.Busy = $false
        __fw_send (($lines -join "`n") + "`n")
    }
    $cmd = ''; $flags = ''; $cwd = ''
    while ($null -ne ($l = $__fw.Req.ReadLine())) {
        $f = $l.Split(' ')
        switch -CaseSensitive ($f[0]) {
            'N' { $__fw.Id = $f[1]; $flags = $f[2] }
            'C' { $cwd = __fw_text $f[1] }
            'E' { $k = __fw_text $f[1]; [Environment]::SetEnvironmentVariable($k, $(if ($f.Count -gt 2) { __fw_text $f[2] } else { $null })) }
            'T' { $cmd = __fw_text $f[1] }
        }
        if ($f[0] -ceq 'T') { break }
    }
    if ($null -eq $l) { return 'exit' }
    if ($cwd) { Set-Location -LiteralPath $cwd -ErrorAction Ignore }
    $__fw.Env = __fw_env
    $__fw.Busy = $true; $__fw.PipeOk = $null
    if ($flags -match 'i') { $cmd = "__fw_in | $($cmd.TrimStart())" }
    if ($flags -match 'o') { $cmd = ". {`n$cmd`n`$__fw.PipeOk = `$? } | Out-String -Stream -Width 200 | __fw_out" }
    $cmd
}

foreach ($d in 'Function:', 'Alias:') { foreach ($f in Get-ChildItem $d) { $null = $__fw.Names.Add("$d$($f.Name)") } }
Remove-Variable d, f

# From here on the console collects keys, also those no command reads.
$null = [Console]::KeyAvailable

if (Test-Path $PROFILE.CurrentUserAllHosts) { . $PROFILE.CurrentUserAllHosts }
if (Test-Path $PROFILE.CurrentUserCurrentHost) { . $PROFILE.CurrentUserCurrentHost }
