# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# Written by kr, which replaces this file: changes here are lost.
# Loaded at the top of the PowerShell profile. It does nothing when kr is gone.

function global:__kr_start {
    $kr = '@ROOT@\bin\kr.exe'
    if (-not [IO.File]::Exists($kr)) { return }
    if ($env:Path.Split(';') -notcontains '@ROOT@\bin') { $env:Path = '@ROOT@\bin;' + $env:Path }
    # Only a window that somebody types into.
    if ($Host.Name -ne 'ConsoleHost' -or [Console]::IsInputRedirected -or [Console]::IsOutputRedirected) {
        return
    }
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
    . '@ROOT@\shell\join.ps1'
}
__kr_start
Remove-Item function:__kr_start
