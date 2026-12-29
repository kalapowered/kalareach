# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# Asks kr for a session and shows it in this window, unless it is somewhere that shouldn't: an
# editor or IDE, a terminal that can't draw, a shell that was started to run something, or with
# KR_OFF set.

if ($env:KR_OFF -or $env:TERM -eq 'dumb' -or $env:TERM_PROGRAM -eq 'vscode' -or
    $env:TERM_PROGRAM -eq 'zed' -or $env:ZED_TERM -or "$env:TERMINAL_EMULATOR" -like 'JetBrains*' -or
    $env:VSAPPIDNAME -or $env:NVIM -or $env:VIM_TERMINAL -or $env:INSIDE_EMACS -or $env:TMUX) {
    return
}
# PowerShell takes any start of a switch's name, and -e and -ec for -EncodedCommand.
foreach ($word in [Environment]::GetCommandLineArgs() | Select-Object -Skip 1) {
    if ($word -match '^(?:--|[-/])([a-z]+)') {
        $name = $Matches[1].ToLowerInvariant()
        if ('command'.StartsWith($name) -or 'file'.StartsWith($name) -or $name -eq 'e' -or $name -eq 'ec' -or
            ($name.StartsWith('en') -and 'encodedcommand'.StartsWith($name)) -or
            ($name.StartsWith('noni') -and 'noninteractive'.StartsWith($name))) {
            return
        }
    } elseif ($word -like '*.ps1') {
        return
    }
}

$gone = 'KalaReach did not start. This is a normal terminal.'
$shell = [Diagnostics.Process]::GetCurrentProcess().MainModule.FileName
$at = (Get-Location -PSProvider FileSystem).ProviderPath

# The shell keeps the time: a program that hangs can't.
$ask = New-Object Diagnostics.ProcessStartInfo $kr, "new --shell `"$shell`""
$ask.UseShellExecute = $false
$ask.WorkingDirectory = $at
$ask.RedirectStandardOutput = $true
$ask.StandardOutputEncoding = New-Object Text.UTF8Encoding $false
try {
    $asked = [Diagnostics.Process]::Start($ask)
    if (-not $asked.WaitForExit(1500)) {
        # Just after signing in everything is slow, and then it gets up to ten seconds, with a word
        # about it. The desktop came up when the person signed in.
        $desktop = [Diagnostics.Process]::GetProcessesByName('explorer') |
            Where-Object { $_.SessionId -eq $asked.SessionId } | Sort-Object StartTime |
            Select-Object -First 1
        if ($desktop -and ([DateTime]::Now - $desktop.StartTime).TotalMinutes -lt 3) {
            Write-Host -NoNewline 'Starting KalaReach ...'
            $null = $asked.WaitForExit(8500)
            Write-Host -NoNewline "`r                      `r"
        }
    }
    # A child of its own can keep the output open after it has ended.
    $line = if ($asked.HasExited) { $asked.StandardOutput.ReadLineAsync() }
    if (-not $line -or -not $line.Wait(500)) {
        # With nobody left to hear it, a late kr ends the session that it still starts. It gets a
        # moment for that: one that hangs mustn't stay at the keyboard.
        if (-not $line) { $asked.StandardOutput.Close() }
        if (-not $asked.WaitForExit(2000)) { try { $asked.Kill() } catch {} }
        Write-Host $gone
        return
    }
    $session = "$($line.Result)"
} catch {
    Write-Host $gone
    return
}
if ($session -eq '-') { return }
# Not a name: kr said why, or said nothing at all.
if ($session -cnotmatch '^[2-9a-hjkmnp-z]{6}$') {
    Write-Host $(if ($session) { $session } else { $gone })
    return
}
# The window is kr's from here and ends as the session does, unless kr gives it back.
$show = New-Object Diagnostics.ProcessStartInfo $kr, "window $session --back `"$shell`""
$show.UseShellExecute = $false
$show.WorkingDirectory = $at
try {
    $shown = [Diagnostics.Process]::Start($show)
    $shown.WaitForExit()
} catch {
    Write-Host $gone
    return
}
if ($shown.ExitCode -ne 199) {
    $Host.SetShouldExit($shown.ExitCode)
    exit $shown.ExitCode
}
