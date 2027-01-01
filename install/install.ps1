# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# Installs KalaReach for the person who runs it:  irm https://reach.kala.to/install.ps1 | iex
#
# It downloads one program for this computer, checks it and runs `kr setup`. Nothing needs an
# administrator, and nothing stays behind if it fails. $env:KR_CHANNEL = 'test' asks for test
# versions.
#
# `kr uninstall` removes KalaReach again.

# Everything is in one function, so a script that arrived only in part runs nothing. It never calls
# `exit`, which would close the window that the line was typed into.
function Start-Setup($program, $words, $forNow) {
    $setup = New-Object Diagnostics.ProcessStartInfo $program, $words
    # Straight to this console: through PowerShell the code for the phone would not be drawn.
    $setup.UseShellExecute = $false
    if ($forNow) { $setup.EnvironmentVariables['KR_TEST_FOR_NOW'] = '1' }
    # `powershell -c "irm ... | iex"`, typed in another shell: this PowerShell is gone after it, and
    # what setup says at its end is for the shell that the person is in.
    $line = [Environment]::CommandLine
    if ($line -match '\biex\b|Invoke-Expression' -and $line -notmatch '\s[-/]noe') {
        $setup.EnvironmentVariables['KR_FROM_COMMAND'] = '1'
    }
    try {
        $ran = [Diagnostics.Process]::Start($setup)
        # Setup says itself why it didn't work.
        $ran.WaitForExit()
    } finally {
        # Also after Ctrl+C on the code for the phone, which stops this script too: `kr` has to be
        # a command in this window.
        $bin = Join-Path $env:LOCALAPPDATA 'Programs\KalaReach\bin'
        if ($env:KR_HOME) { $bin = Join-Path $env:KR_HOME 'bin' }
        # Installs of earlier versions stay where they are.
        elseif (-not (Test-Path -LiteralPath (Join-Path $bin 'kr.exe'))) { $bin = Join-Path $HOME '.kalareach\bin' }
        if ((Test-Path -LiteralPath (Join-Path $bin 'kr.exe')) -and $env:Path.Split(';') -notcontains $bin) {
            $env:Path = "$env:Path;$bin"
        }
    }
}

function Install-KalaReach {
    $ErrorActionPreference = 'Stop'
    # Windows PowerShell downloads many times slower while it draws the progress.
    $ProgressPreference = 'SilentlyContinue'
    $downloads = if ($env:KR_DOWNLOADS) { $env:KR_DOWNLOADS } else { 'https://reach.kala.to/dl' }
    $gone = 'KalaReach was not installed.'

    # Also for a PowerShell of 32 bits. A computer with an ARM processor runs the program for x86.
    $cpu = (Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\Environment').PROCESSOR_ARCHITECTURE
    if ($cpu -ne 'AMD64' -and $cpu -ne 'ARM64') {
        Write-Host "$gone It doesn't run on $cpu processors."
        return
    }
    $name = 'kr-windows-x86_64.gz'
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

    $home_of_kr = Join-Path $env:LOCALAPPDATA 'Programs\KalaReach'
    # Installed already: from here on only what the release keys signed gets in, so kr looks for
    # itself. A kr that doesn't run, or one built from source, is replaced below. The folder is the
    # one kr itself uses: installs up to 0.1.571 have the program beside the data.
    $folder = if ($env:KR_HOME) { $env:KR_HOME }
        elseif (Test-Path (Join-Path $HOME '.kalareach\versions')) { Join-Path $HOME '.kalareach' }
        else { $home_of_kr }
    $installed = Join-Path $folder 'bin\kr.exe'
    $version = $null
    # Asked only where it is: PowerShell 7 remembers a command that it didn't find, and once the
    # install has put it there ends with a long note saying that it wasn't found.
    if (Test-Path -LiteralPath $installed) {
        try { $version = & $installed --version 2>$null } catch { }
    }
    if ($version -like 'kr *' -and $version -notlike '*source*') {
        if ($env:KR_CHANNEL -eq 'test') { & $installed update --test }
        elseif ($env:KR_CHANNEL -eq 'stable') { & $installed update --stable }
        else { & $installed update }
        Start-Setup $installed 'setup'
        return
    }

    # Into the folder where KalaReach stays, not the temporary one that any program can write to.
    $work = Join-Path $home_of_kr "download-$([Guid]::NewGuid().ToString('n'))"
    try {
        New-Item -ItemType Directory -Force $work | Out-Null
        function fetch($address, $file) {
            Invoke-WebRequest -UseBasicParsing -Uri $address -OutFile (Join-Path $work $file)
        }

        # Where there is no stable list yet, or it has nothing for Windows, take the test one.
        $channels = if ($env:KR_CHANNEL) { @($env:KR_CHANNEL) } else { @('stable', 'test') }
        $reached = $false
        foreach ($channel in $channels) {
            try { fetch "$downloads/$channel.txt" 'list' } catch { continue }
            $reached = $true
            # Each line of the list: file name, checksum, place.
            $line = Get-Content (Join-Path $work 'list') | Where-Object { $_.StartsWith("$name ") } | Select-Object -First 1
            if ($line) { break }
        }
        if (-not $reached) { throw "Couldn't reach $downloads. Check the internet connection and run this again." }
        if (-not $line) { throw 'There is no version for this computer yet.' }
        $null, $checksum, $place = $line -split ' '

        Write-Host 'Downloading KalaReach...'
        try { fetch "$downloads/$place" 'kr.gz' }
        catch { throw 'The download broke off. Run this again.' }
        $packed = Join-Path $work 'kr.gz'
        if ((Get-FileHash -Algorithm SHA256 $packed).Hash -ne $checksum) {
            throw 'The download arrived damaged. Run this again.'
        }
        $program = Join-Path $work 'kr.exe'
        $from = New-Object IO.Compression.GZipStream([IO.File]::OpenRead($packed), [IO.Compression.CompressionMode]::Decompress)
        $to = [IO.File]::Create($program)
        try { $from.CopyTo($to) }
        catch { throw "Couldn't unpack it. Is the disk full?" }
        finally { $from.Dispose(); $to.Dispose() }

        # Test versions that nobody asked for last only until there is a stable one.
        $forNow = $channel -eq 'test' -and -not $env:KR_CHANNEL
        Start-Setup $program $(if ($channel -eq 'test') { 'setup --test' } else { 'setup' }) $forNow
    } catch {
        Write-Host "$gone $($_.Exception.Message)"
    } finally {
        Remove-Item $work -Recurse -Force -ErrorAction SilentlyContinue
        # Nothing stays behind when nothing was installed.
        if ((Test-Path $home_of_kr) -and -not (Get-ChildItem $home_of_kr -Force)) {
            Remove-Item $home_of_kr -ErrorAction SilentlyContinue
        }
    }
}
Install-KalaReach
Remove-Item function:Install-KalaReach, function:Start-Setup
