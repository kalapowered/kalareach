# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# Written by kr, which replaces this file: changes here are lost.
# Loaded at the top of the PowerShell profile, so also by every PowerShell that an installer or a
# script starts. Such a one has to be as Windows has it, and quick. So whatever nobody types into
# stops here, before anything of kr's is loaded, and without a cmdlet, as the first loads a module.

& {
    # An editor's own PowerShell, or one that reads from a pipe or writes to one.
    if ($Host.Name -ne 'ConsoleHost' -or [Console]::IsInputRedirected -or [Console]::IsOutputRedirected) {
        return
    }
    # Whether it was started to run something, and whether it stays at a prompt after that. A switch
    # can be cut short: -c, -f, -noni.
    $runs = $stays = $value = $false
    $words = [Environment]::GetCommandLineArgs()
    for ($at = 1; $at -lt $words.Length; $at++) {
        if ($words[$at] -notmatch '^[-/]') {
            # What the switch before it is set to, or else what to run.
            if (-not $value) { $runs = $true; break }
            $value = $false
            continue
        }
        $name = $words[$at].TrimStart('-', '/')
        # -Command and -File: all that follows belongs to what is run.
        if ($name -match '^(c(?!onf|us)|f)') { $runs = $true; break }
        # -EncodedCommand and -NonInteractive.
        if ($name -match '^(e$|ec$|en|noni)') { $runs = $true }
        if ($name -match '^noe') { $stays = $true }
        $value = $name -notmatch '^(no|sta|mta|login|i$|int)'
    }
    if ($runs -and -not $stays) { return }
    . '@ROOT@\shell\window.ps1'
}
