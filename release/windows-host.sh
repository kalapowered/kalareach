#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# Builds kr.exe for release.sh on a Windows computer with cargo, reached over ssh. <folder> gets it,
# and what it says of itself there, see build-windows.ps1.
#
#   release/windows-host.sh <commit> <version> <folder>
#
# From the environment:
#   KR_PLUGINS       the folder with the modules of the plugins that are code
#   WINDOWS_HOST     the computer, as ssh knows it
#   WINDOWS_DIR      a folder of our own on it (C:/kalareach-release)
#   WINDOWS_SETUP    PowerShell that makes cargo available there, if that takes anything
#   WINDOWS_PAUSE    seconds between two connections, for a computer that limits them

set -eu
commit=$1 version=$2 folder=$3
: "${WINDOWS_HOST:?}" "${KR_PLUGINS:?}"
dir=${WINDOWS_DIR:-C:/kalareach-release}
repo=$(cd "$(dirname "$0")/.." && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/kr-windows.XXXXXX")
trap 'rm -rf "${work:?}"' EXIT
. "$repo/release/windows-ssh.sh"

git -C "$repo" archive --format=tar.gz -o "$work/src.tar.gz" "$commit"
COPYFILE_DISABLE=1 tar --no-xattrs -C "$KR_PLUGINS" -czf "$work/plugins.tar.gz" .
remote <<EOF
New-Item -ItemType Directory -Force '$dir' | Out-Null
# A build that was left behind would be taken for this one.
Stop-ScheduledTask kalareach-release -ErrorAction SilentlyContinue
\$old = '$dir/src', '$dir/plugins', '$dir/out', '$dir/done', '$dir/log'
Remove-Item -Recurse -Force \$old -ErrorAction SilentlyContinue
if (\$old | Where-Object { Test-Path \$_ }) { throw "what the last build left in $dir can't be removed" }
EOF
pause
scp -q -o ConnectTimeout=30 "$work/src.tar.gz" "$work/plugins.tar.gz" "$WINDOWS_HOST:$dir/"
pause
# A scheduled task, so that the build goes on whatever happens to the connection.
remote <<EOF
\$PSNativeCommandUseErrorActionPreference = \$true
New-Item -ItemType Directory -Force '$dir/src', '$dir/plugins' | Out-Null
# With the times of now: git gives a file the time of its commit, and cargo would take what it
# built before for newer.
tar -m -xzf '$dir/src.tar.gz' -C '$dir/src'
tar -m -xzf '$dir/plugins.tar.gz' -C '$dir/plugins'
Set-Content '$dir/job.ps1' -Value @'
${WINDOWS_SETUP:-}
\$env:CARGO_TARGET_DIR = '$dir/target'
\$env:KR_PLUGINS = '$dir/plugins'
# rustup and cargo look for the repository's settings from where they stand.
Set-Location '$dir/src'
\$code = 1
try { & '$dir/src/release/build-windows.ps1' -Version '$version' -Out '$dir/out' *> '$dir/log'; \$code = 0 }
catch { \$_ | Out-String | Add-Content '$dir/log' }
Set-Content '$dir/done' \$code
'@
\$who = New-ScheduledTaskPrincipal -UserId ([Security.Principal.WindowsIdentity]::GetCurrent().Name) -LogonType S4U
\$what = New-ScheduledTaskAction -Execute pwsh.exe -Argument '-NoProfile -NonInteractive -File "$dir/job.ps1"'
\$how = New-ScheduledTaskSettingsSet -ExecutionTimeLimit (New-TimeSpan -Minutes 40) -Priority 5
Register-ScheduledTask -Force -TaskName kalareach-release -Principal \$who -Action \$what -Settings \$how | Out-Null
Start-ScheduledTask kalareach-release
EOF

tries=0
while :; do
    pause
    state=$(remote <<EOF
\$clock = [Diagnostics.Stopwatch]::StartNew()
while (-not (Test-Path '$dir/done') -and \$clock.Elapsed.TotalSeconds -lt 60) { Start-Sleep 2 }
if (Test-Path '$dir/done') { "done \$(Get-Content '$dir/done')" } else { 'running' }
EOF
    )
    case $state in *running*) ;; *) break ;; esac
    tries=$((tries + 1))
    [ "$tries" -lt 40 ] || { echo "windows-host: the build takes too long" >&2; exit 1; }
done
pause
case $state in
    *'done 0'*) ;;
    *)
        echo "windows-host: the build failed:" >&2
        remote <<EOF >&2
Get-Content '$dir/log' -Tail 40
EOF
        exit 1
        ;;
esac
mkdir -p "$folder"
scp -q -o ConnectTimeout=30 "$WINDOWS_HOST:$dir/out/kr.exe" "$WINDOWS_HOST:$dir/out/said" "$folder/"
