# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# For a PowerShell that somebody types into: the kr command, and a session for its window. It does
# nothing when kr is gone. start.ps1 loads it and says in $runs whether there is a command first.

$kr = '@BIN@\kr.exe'
if (-not [IO.File]::Exists($kr)) { return }
if ($env:Path.Split(';') -notcontains '@BIN@') { $env:Path = '@BIN@;' + $env:Path }
# A window that was opened from a session has the variable and isn't one, so kr is asked.
if ($env:KR_SESSION) {
    # With a time limit: a program that hangs must not hold the profile.
    $ask = New-Object Diagnostics.ProcessStartInfo $kr, 'new --inside'
    $ask.UseShellExecute = $false
    try {
        $asked = [Diagnostics.Process]::Start($ask)
        if (-not $asked.WaitForExit(1500)) { $asked.Kill(); return }
    } catch { return }
    if ($asked.ExitCode -eq 0) { . '@ROOT@\shell\marks.ps1'; return }
}
# A session would take the window before the command has run.
if (-not $runs) { . '@ROOT@\shell\join.ps1' }
