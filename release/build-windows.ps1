# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# Builds kr.exe on a Windows computer with cargo, for windows-host.sh. It takes the console that Microsoft
# publishes for programs to ship, which draws what the one in Windows drops. It runs in the folder of
# the sources.
#
#   pwsh release/build-windows.ps1 -Version <version> -Out <folder>
#
# $env:KR_PLUGINS is the folder with the modules of the plugins. Besides kr.exe, <folder> gets `said`:
# the hash of kr.exe, and what that says of its plugins and of itself.

param([Parameter(Mandatory)][string]$Version, [Parameter(Mandatory)][string]$Out)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
if (-not $env:KR_PLUGINS) { throw 'KR_PLUGINS names no folder with the modules of the plugins.' }

$name = 'microsoft.windows.console.conpty'
$pinned = '1.25.261218001'
$sha256 = '86e2d70f26646b6d717471d31d3c66651de9c2d96fd3e893a798e1682c9054ed'

$source = Split-Path $PSScriptRoot
$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $source 'target' }
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $HOME '.cargo' }
$work = Join-Path $target 'conpty'
$files = Join-Path $work 'x64'
New-Item -ItemType Directory -Force $files, $Out | Out-Null
$package = Join-Path $work 'conpty.zip'
Invoke-WebRequest "https://api.nuget.org/v3-flatcontainer/$name/$pinned/$name.$pinned.nupkg" -OutFile $package
if ((Get-FileHash -Algorithm SHA256 $package).Hash -ne $sha256) { throw 'The ConPTY package is not the pinned one.' }
Expand-Archive $package (Join-Path $work 'package') -Force
Copy-Item (Join-Path $work 'package\runtimes\win-x64\native\conpty.dll') $files
Copy-Item (Join-Path $work 'package\build\native\runtimes\x64\OpenConsole.exe') $files

$env:KR_CONPTY_DIR = $files
$env:KR_VERSION = $Version
# Folders of this computer don't belong in the program. These flags take the place of the ones in
# .cargo, so the C runtime is linked in here too.
$flags = '-C', 'target-feature=+crt-static',
    "--remap-path-prefix=$source=/kr", "--remap-path-prefix=$target=/target",
    "--remap-path-prefix=$(rustc --print sysroot)=/rust", "--remap-path-prefix=$cargoHome=/cargo"
$env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]0x1f
$env:CARGO_TARGET_DIR = $target
# Debug assertions let a test server be named, so no release build has them.
$env:CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS = 'false'
cargo build --release --locked -p kr --manifest-path (Join-Path $source 'Cargo.toml')
if ($LASTEXITCODE -ne 0) { throw 'The build failed.' }
$built = Join-Path $target 'release\kr.exe'
$text = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($built))
foreach ($folder in $source, $cargoHome) {
    if ($text.Contains($folder)) { throw "kr.exe has the folder $folder in it." }
}
Copy-Item $built (Join-Path $Out 'kr.exe')

$env:KR_HOME = Join-Path ([IO.Path]::GetTempPath()) "kr-$([Guid]::NewGuid())"
$said = @("$((Get-FileHash -Algorithm SHA256 $built).Hash.ToLower())  kr.exe")
$said += & $built plugins --hashes
if ($LASTEXITCODE -ne 0) { throw 'kr.exe does not say which plugins it has.' }
$said += & $built selftest | Select-Object -Last 1
if ($LASTEXITCODE -ne 0) { throw 'kr.exe fails its own check.' }
[IO.File]::WriteAllText((Join-Path $Out 'said'), ($said -join "`n") + "`n")
Remove-Item -Recurse -Force $env:KR_HOME -ErrorAction SilentlyContinue
