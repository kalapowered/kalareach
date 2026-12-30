# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# Inside a session: marks where prompts and commands start and end (OSC 133) and which folder the
# shell is in (OSC 7), so that the phone can follow. Nothing that you see changes.

if ($global:__kr) { return }
if (-not $function:PSConsoleHostReadLine) { Import-Module PSReadLine -ErrorAction Ignore }
if (-not $function:PSConsoleHostReadLine) { return }

# A shell started inside this one finds it set, and hands nothing over as the session's own.
if ("$env:KR_SHELL" -notlike "$($env:KR_SESSION):*") { $env:KR_SHELL = "$($env:KR_SESSION):$PID" }

$global:__kr = @{
    Read = $function:PSConsoleHostReadLine; Prompt = $null; Ran = $false; Folder = ''
    Aside = $null; Cursor = 0; Back = $false; Kept = $null
    # What is there before the person's profile runs, which is not theirs.
    Aliases = [Collections.Generic.HashSet[string]]::new([string[]]@((Get-Alias).Name))
    Functions = [Collections.Generic.HashSet[string]]::new([string[]]@((Get-ChildItem Function:).Name))
}

# The aliases and functions of the person's profile, for buttons on the phone. It doesn't wait.
function global:__kr_aliases {
    $said = @(
        Get-Alias | Where-Object { -not $_.Source -and -not $global:__kr.Aliases.Contains($_.Name) } |
            ForEach-Object { $_.Name; $_.Definition }
        Get-ChildItem Function: | Where-Object {
            -not $_.Source -and $_.Name -notlike '__kr*' -and -not $global:__kr.Functions.Contains($_.Name)
        } | ForEach-Object { $_.Name; $_.Definition }
    )
    try {
        $history = (Get-PSReadLineOption).HistorySavePath
        $inner = if ($env:KR_SHELL -ne "$($env:KR_SESSION):$PID") { ' inner' }
        $start = New-Object Diagnostics.ProcessStartInfo '@BIN@\kr.exe', "aliases powershell `"$history`"$inner"
        $start.UseShellExecute = $false
        $start.RedirectStandardInput = $true
        $start.RedirectStandardOutput = $true
        $start.RedirectStandardError = $true
        $hand = [Diagnostics.Process]::Start($start)
        $bytes = [Text.Encoding]::UTF8.GetBytes((($said | ForEach-Object { "$_`0" }) -join ''))
        $hand.StandardInput.BaseStream.Write($bytes, 0, $bytes.Length)
        $hand.StandardInput.Close()
    } catch {}
}

# A coding agent gets no Pushary, which would ask on the phone what KalaReach asks already. Only
# for this command: at the next prompt the shell has what it had.
function global:__kr_quiet([string]$line) {
    # While KalaReach is off, Pushary stays.
    if ([IO.File]::Exists('@ROOT@\off')) { return }
    # An alias or a function of the person's may be what starts it.
    $first = $line.Trim() -split '\s+' | Select-Object -First 1
    # With no name, `Alias:\` would be all of them.
    $own = if ($first) { Get-Item -LiteralPath "Alias:\$first", "Function:\$first" -ErrorAction Ignore }
    if ($own) {
        # An alias of a function says only the function's name, so that is read too.
        $said = $own | ForEach-Object {
            $_.Definition
            if ($_.CommandType -eq 'Alias' -and $_.ResolvedCommand) { $_.ResolvedCommand.Definition }
        }
        $line = "$line $($said -join ' ')"
    }
    if ($line -notmatch '(^|[\s;&|(\\/"''])(claude|codex|opencode)(\.exe|\.cmd|\.ps1)?($|[\s;&|)"''])') { return }
    $global:__kr.Kept = @($env:PUSHARY_API_KEY, $env:PUSHARY_CONFIG_FILE)
    $env:PUSHARY_API_KEY = $null
    $env:PUSHARY_CONFIG_FILE = '@ROOT@\no-pushary'
}

function global:__kr_restore {
    if (-not $global:__kr.Kept) { return }
    $env:PUSHARY_API_KEY, $env:PUSHARY_CONFIG_FILE = $global:__kr.Kept
    $global:__kr.Kept = $null
}

function global:__kr_mark([string]$mark) { "$([char]27)]$mark$([char]7)" }

# kr's own codex comes first, so that it is connected however it is started.
function global:__kr_path {
    $shims = '@ROOT@\shims'
    $parts = $env:Path.Split(';')
    if ($parts[0] -ne $shims -and [IO.Directory]::Exists($shims)) {
        $env:Path = (@($shims) + @($parts | Where-Object { $_ -ne $shims })) -join ';'
    }
}

# The mark for the folder, when it is another one than before.
function global:__kr_folder {
    $at = $ExecutionContext.SessionState.Path.CurrentLocation
    if ($at.Provider.Name -ne 'FileSystem' -or $at.ProviderPath -ceq $global:__kr.Folder) { return }
    $global:__kr.Folder = $at.ProviderPath
    $parts = $at.ProviderPath.Split('\') | ForEach-Object { [Uri]::EscapeDataString($_) }
    __kr_mark "7;file://$env:COMPUTERNAME/$($parts -join '/')"
}

# At the first line that is read: everything in the person's profile has run, so it is their
# prompt that is wrapped and their key bindings that are added to.
function global:__kr_hook {
    $global:__kr.Prompt = $function:prompt
    function global:prompt {
        $ok = $global:?
        $code = $global:LASTEXITCODE
        __kr_restore
        $marks = ''
        if ($global:__kr.Ran) {
            $global:__kr.Ran = $false
            # A program's exit code, or 1 for what PowerShell itself calls a failure.
            $exit = if ($ok) { 0 } elseif ($code) { $code } else { 1 }
            $marks = __kr_mark "133;D;$exit;aid=$env:KR_SESSION"
        }
        __kr_path
        # Written before their prompt runs, which may write some of itself.
        [Console]::Write("$marks$(__kr_folder)$(__kr_mark "133;A;aid=$env:KR_SESSION")")
        # It may show whether the last command worked.
        if (-not $ok) { Write-Error 'kr' -ErrorAction Ignore }
        $text = & $global:__kr.Prompt
        "$($text -join '')$(__kr_mark "133;B;aid=$env:KR_SESSION;aside=1")"
    }

    # The phone sends this key, which no keyboard has, before a command of its own.
    $aside = {
        $line = $null
        $cursor = $null
        [Microsoft.PowerShell.PSConsoleReadLine]::GetBufferState([ref]$line, [ref]$cursor)
        if ($line) {
            $global:__kr.Aside = $line
            $global:__kr.Cursor = $cursor
            [Microsoft.PowerShell.PSConsoleReadLine]::RevertLine()
        }
        # One that hasn't come back yet waits for the prompt after this.
        $global:__kr.Back = $false
        # What comes behind it is typed letter by letter, so vi keys must not be left where letters
        # are commands.
        if ((Get-PSReadLineOption).EditMode -eq 'Vi') {
            [Microsoft.PowerShell.PSConsoleReadLine]::ViInsertMode()
        }
        # kr types it only once this has said that nothing else stands there.
        [Console]::Write((__kr_mark "133;S;aid=$env:KR_SESSION"))
    }
    Set-PSReadLineKeyHandler -Chord F24 -ScriptBlock $aside
    switch ((Get-PSReadLineOption).EditMode) {
        Vi { Set-PSReadLineKeyHandler -Chord F24 -ViMode Command -ScriptBlock $aside }
        # There a lone Esc waits for the key after it.
        Emacs { Set-PSReadLineKeyHandler -Chord 'Escape,F24' -ScriptBlock $aside }
    }
    # The line comes back at the next prompt, once that one waits for keys.
    $null = Register-EngineEvent -SourceIdentifier PowerShell.OnIdle -Action {
        if ($global:__kr.Back) {
            $global:__kr.Back = $false
            [Microsoft.PowerShell.PSConsoleReadLine]::Insert($global:__kr.Aside)
            [Microsoft.PowerShell.PSConsoleReadLine]::SetCursorPosition($global:__kr.Cursor)
            $global:__kr.Aside = $null
        }
    }

    # Where installed programs are found from.
    $file = '@ROOT@\path'
    try {
        if ($env:KR_SHELL -ne "$($env:KR_SESSION):$PID") {
        } elseif (-not [IO.File]::Exists($file) -or [IO.File]::ReadAllText($file) -cne $env:Path) {
            [IO.File]::WriteAllText($file, $env:Path)
        }
    } catch {}

    __kr_aliases
    __kr_path

    # This prompt is drawn already.
    [Console]::Write("$(__kr_folder)$(__kr_mark "133;B;aid=$env:KR_SESSION;aside=1")")
}

function global:PSConsoleHostReadLine {
    $ok = $?
    if ($function:__kr_hook) {
        __kr_hook
        Remove-Item function:__kr_hook
    }
    $global:__kr.Back = $null -ne $global:__kr.Aside
    # PSReadLine shows whether the last command worked.
    if (-not $ok) { Write-Error 'kr' -ErrorAction Ignore }
    $line = & $global:__kr.Read
    if ("$line".Trim()) {
        $global:__kr.Ran = $true
        $text = "$line"
        if ($text.Length -gt 4000) { $text = $text.Substring(0, 4000) }
        [Console]::Write((__kr_mark "133;C;cmdline_url=$([Uri]::EscapeDataString($text));aid=$env:KR_SESSION"))
        __kr_quiet "$line"
    }
    $line
}
