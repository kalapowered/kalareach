# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# shellcheck shell=sh
#
# For the release scripts that use the Windows computer named in WINDOWS_HOST. One connection at a
# time: `pause` goes between two, for a computer that limits them (WINDOWS_PAUSE seconds).

pause() { sleep "${WINDOWS_PAUSE:-0}"; }

# Runs the PowerShell that comes on stdin on that computer. It fails on an error and when the last
# program that it ran failed: PowerShell alone also fails when it was only told that a file to
# remove isn't there. The single quotes are meant: these are PowerShell's variables.
# shellcheck disable=SC2016
remote() {
    script=$({ printf '%s\n' '$ErrorActionPreference = "Stop"' '$ProgressPreference = "SilentlyContinue"'; cat
        printf '\n%s\n' 'exit [int]$LASTEXITCODE'; } |
        iconv -f UTF-8 -t UTF-16LE | base64 | tr -d '\n')
    ssh -o ConnectTimeout=30 "$WINDOWS_HOST" "pwsh -NoProfile -NonInteractive -EncodedCommand $script"
}
