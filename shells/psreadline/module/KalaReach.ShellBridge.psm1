# The KalaReach root-editor bridge for PowerShell, bound into the installed PSReadLine.
#
# Copyright (c) 2026, KalaReach contributors. Distributed under the BSD 3-Clause Licence in the repository root.
#
# This package rebuilds no shell. PSReadLine is the line editor the person already has, and this
# module binds into it: it wraps the host's read-line entry point for the reader's own boundaries,
# it wraps the editor's own functions to observe the operations that wait for another key, and it
# puts its end-of-file decision on the configured gesture in front of whatever was bound there.
# A handler the person wrote themselves is left as it is, except on the gesture key: there this
# module's decision stands in front of it, and it runs when the key is outside the detach
# condition. Everything this module installs comes off again with it, and a key the person has
# bound since is left to them.
#
# The reader thread is where all of it runs, and only where the reader is between operations: at
# the read-line entry, after each of the editor's own operations has run, and in the gesture
# handler. This editor publishes no asynchronous editing method, so a request that reaches a
# parked reader is answered at its next step rather than at once.

Set-StrictMode -Version 3.0

$script:ModuleRoot = $PSScriptRoot
. (Join-Path $script:ModuleRoot 'KrCbor.ps1')
. (Join-Path $script:ModuleRoot 'KrReader.ps1')
. (Join-Path $script:ModuleRoot 'KrBridge.ps1')

# The PSReadLine versions this package was qualified against.
$script:QualifiedFrom = [version]'2.3.4'
$script:QualifiedBefore = [version]'3.0.0'
$script:IntegrationVersion = '1'

# The advisories against PowerShell itself, or against the .NET runtime it carries, that this
# package refuses to run under. Each names the first fixed release of every series it lists; a
# release of a listed series below that, a pre-release of the fixed release included, is affected.
# A series the advisory does not list is judged by the advisory's own ranges and is not refused
# here. shells/psreadline/manifest.json holds the same list for the identity record, and a test
# holds the two equal.
$script:HostAdvisories = @(
    @{
        Id         = 'CVE-2026-62801'
        Url        = 'https://github.com/PowerShell/Announcements/issues/98'
        FirstFixed = [ordered]@{
            '7.4' = [System.Management.Automation.SemanticVersion]'7.4.20'
            '7.5' = [System.Management.Automation.SemanticVersion]'7.5.11'
            '7.6' = [System.Management.Automation.SemanticVersion]'7.6.6'
        }
    }
    # The named mutex PSReadLine creates for its history file lives in the shared memory directory
    # that CVE-2026-96225 and CVE-2026-96231 describe, on Linux and macOS. They are judged by the
    # .NET runtime the host runs on, whatever the PowerShell release says: a self-contained release
    # carries the runtime it was built with, and a framework-dependent host or a preview takes
    # the one it finds. FirstFixed names the first release of each PowerShell series that carries
    # the fixed runtime, for the register and the advisories check.
    @{
        Id                = 'CVE-2026-96225'
        Url               = 'https://github.com/dotnet/announcements/issues/476'
        Platforms         = @('linux', 'macos')
        RuntimeFirstFixed = [ordered]@{
            '8.0'  = [System.Management.Automation.SemanticVersion]'8.0.32'
            '9.0'  = [System.Management.Automation.SemanticVersion]'9.0.21'
            '10.0' = [System.Management.Automation.SemanticVersion]'10.0.13'
            '11.0' = [System.Management.Automation.SemanticVersion]'11.0.0-rc.2'
        }
        FirstFixed        = [ordered]@{
            '7.4' = [System.Management.Automation.SemanticVersion]'7.4.21'
            '7.5' = [System.Management.Automation.SemanticVersion]'7.5.12'
            '7.6' = [System.Management.Automation.SemanticVersion]'7.6.7'
        }
    }
)

# How the editor describes the binding this module puts on the gesture key, which is what tells it
# from a binding of the person's when the key is put back.
$script:GestureDescription = 'KalaReach: detach at an empty root prompt'

# How the editor describes the bindings this module puts on the chords that begin a host's answer,
# which is what tells them from a binding of the person's when they are taken off.
$script:ReplyDescription = 'KalaReach: drop the host answer to a terminal query'

# How the editor describes the binding this module puts on the key it queues for itself at the start
# of a read, which is what tells it from a binding of the person's.
$script:StartDescription = 'KalaReach: the editor has started its read'

$script:Hooks = @{
    Activated          = $false
    GestureChord       = $null
    GestureBefore      = $null
    GestureBeforeDescribed = $null
    Wrapped            = [System.Collections.Generic.List[hashtable]]::new()
    # The chords this module bound to drop a host's answer.
    Replies            = @()
    # Whether the key it queues at the start of a read is bound.
    Start              = $false
    InnerReadLine      = $null
    InnerIsEditors     = $true
    Wrapper            = $null
    ReadLineInstalled  = $false
    # The handler this module puts in front of the person's own handler for the commands the engine
    # has found, the person's own (called first, and left standing when this module goes), and the
    # handler as the engine holds it, to tell whether the person has replaced it since. A handler of
    # the person's that was set after this module's and calls it keeps reaching it when the hooks go,
    # and the person's own behind it keeps being called: LookupLive says whether it does anything of
    # its own.
    LookupPrior        = $null
    LookupInstalled    = $null
    LookupLive         = $false
    # Held while this module works out what to do with a command, which looks other names up.
    LookupBusy         = $false
    # What the one substituted command runs: the program, the vector it was asked about, the answer.
    Substitution       = $null
}

# The operations whose key wait this module observes by wrapping them. Each runs its own read loop
# inside the handler, so being inside the wrapper is exactly being in the middle of the operation.
# Everything else the editor has bound is wrapped too, so that the reader has a boundary of its own
# to answer at once the key has run.
# The editor's own ways of ending a read without a line: what follows them is a cancellation
# rather than an accepted command.
$script:Cancelling = @('CancelLine', 'CopyOrCancelLine')

$script:Observed = @(
    @{ Function = 'ReverseSearchHistory'; Pending = 'search' }
    @{ Function = 'ForwardSearchHistory'; Pending = 'search' }
    @{ Function = 'HistorySearchBackward'; Pending = 'search' }
    @{ Function = 'HistorySearchForward'; Pending = 'search' }
    @{ Function = 'ViSearchHistoryBackward'; Pending = 'search' }
    @{ Function = 'DigitArgument'; Pending = 'numeric_argument' }
    @{ Function = 'ViDigitArgumentInChord'; Pending = 'numeric_argument' }
    @{ Function = 'CharacterSearch'; Pending = 'vi_motion' }
    @{ Function = 'CharacterSearchBackward'; Pending = 'vi_motion' }
    @{ Function = 'ViDeleteToChar'; Pending = 'vi_motion' }
    @{ Function = 'ViDeleteToCharBackward'; Pending = 'vi_motion' }
    @{ Function = 'ViDeleteToBeforeChar'; Pending = 'vi_motion' }
    @{ Function = 'ViDeleteToBeforeCharBackward'; Pending = 'vi_motion' }
    @{ Function = 'ViReplaceToChar'; Pending = 'vi_motion' }
    @{ Function = 'ViReplaceToCharBackward'; Pending = 'vi_motion' }
    @{ Function = 'Paste'; Pending = 'paste' }
)

function Get-KrPSReadLineVersion {
    $module = Get-Module PSReadLine
    if ($null -eq $module) { $module = Get-Module PSReadLine -ListAvailable | Sort-Object Version -Descending | Select-Object -First 1 }
    if ($null -eq $module) { return $null }
    $module.Version
}

function Clear-KrSecret {
    # The bootstrap secret's bytes are overwritten in place before the reference goes. The
    # runtime's own copies of the environment variable's text and of the key an HMAC object
    # held cannot be reached from here.
    if ($null -ne $script:Kr.Secret -and $script:Kr.Secret.Length -gt 0) {
        [System.Array]::Clear($script:Kr.Secret, 0, $script:Kr.Secret.Length)
    }
    $script:Kr.Secret = [byte[]]::new(0)
}

function Get-KrPackageRoot {
    <#
    .SYNOPSIS
    The installed package this module was imported from, or nothing when it was not.

    .DESCRIPTION
    A published package holds the module at <package>/modules/KalaReach.ShellBridge, so the
    package is two directories up and its identity record sits there. A module imported from the
    source tree has neither, and says so by answering with nothing.
    #>
    $root = Split-Path -Parent (Split-Path -Parent $script:ModuleRoot)
    if ([string]::IsNullOrEmpty($root)) { return $null }
    if (-not (Test-Path (Join-Path $root 'kr-shell-identity.json'))) { return $null }
    $root
}

function Get-KrRunningImage {
    <#
    .SYNOPSIS
    The program this process is, as the system spells it.

    .DESCRIPTION
    A host started by a path is the image at that path, spelt as it was started (a forward slash
    becomes a backslash on Windows), so the path a package records is the one the process reports.
    #>
    try { [System.Diagnostics.Process]::GetCurrentProcess().MainModule.FileName }
    catch { Join-Path $PSHOME $(if ($IsWindows) { 'pwsh.exe' } else { 'pwsh' }) }
}

function Get-KrPublishedModules {
    <#
    .SYNOPSIS
    The module tree the installed package this module was imported from states, or nothing.

    .DESCRIPTION
    A package states its module tree as the publish wrote it, the way a compiled bridge states the
    build it was compiled in: a package that has been moved is the package it was published as,
    and the worker that starts it puts the moved package's own directories first on the module
    path. A module imported from the source tree belongs to no package and answers with nothing.
    #>
    $root = Get-KrPackageRoot
    if ($null -eq $root) { return $null }
    $record = try { Get-Content -Raw -Path (Join-Path $root 'kr-shell-identity.json') | ConvertFrom-Json } catch { $null }
    if ($null -eq $record) { return $null }
    $modules = try { @($record.shell.modules) } catch { @() }
    $stated = @()
    foreach ($module in $modules) {
        if ($null -eq $module -or $module.name -isnot [string] -or $module.search_path -isnot [string] -or
            $module.editor_abi -isnot [string]) {
            return $null
        }
        $stated += @{ name = $module.name; search_path = $module.search_path; editor_abi = $module.editor_abi }
    }
    if ($stated.Count -eq 0) { return $null }
    , $stated
}

function Get-KrPackageIdentity {
    <#
    .SYNOPSIS
    What this process declares about the package it runs in.

    .DESCRIPTION
    This package builds no shell. The executable is the host this process is, which is the host
    the package qualified and the program the worker started, so the declaration is the process's
    own evidence and not a path worked out from where this module sits. The module tree is the one
    the package states, and the editor and the versions are the ones in this process.
    #>
    $version = Get-KrPSReadLineVersion
    $abi = if ($null -eq $version) { 'psreadline-unknown' } else { "psreadline-$($version.Major).$($version.Minor)" }
    $modules = Get-KrPublishedModules
    if ($null -eq $modules) {
        $modules = @(@{ name = 'KalaReach.ShellBridge'; search_path = $script:ModuleRoot; editor_abi = $abi })
    }
    @{
        executable          = Get-KrRunningImage
        upstream_version    = $PSVersionTable.PSVersion.ToString()
        editor_abi          = $abi
        integration_version = $script:IntegrationVersion
        patches             = @()
        modules             = $modules
    }
}

function Get-KrQualifiedHost {
    <#
    .SYNOPSIS
    The host and the editor this package was qualified against, as this process found them.
    #>
    $psrlPath = try { (Get-Module PSReadLine).ModuleBase } catch { '' }
    @{ executable = (Get-KrRunningImage); psreadline_module_base = "$psrlPath" }
}

function Get-KrPublishedQualification {
    <#
    .SYNOPSIS
    What the installed package this module was imported from says it was qualified against.

    .DESCRIPTION
    A published package records the editor the qualification ran against, which is the person's
    own PSReadLine rather than anything the package installs. This reads that record back so the
    editor in this process can be compared with it. A module imported from the source tree belongs
    to no package and answers with nothing.
    #>
    $root = Get-KrPackageRoot
    if ($null -eq $root) { return $null }
    $record = Join-Path $root 'kr-shell-identity.json'
    $answer = @{ Path = $record; ModuleBase = ''; Version = '' }
    $qualified = try {
        (Get-Content -Raw -Path $record | ConvertFrom-Json).PSObject.Properties['qualified']
    } catch { $null }
    if ($null -eq $qualified -or $null -eq $qualified.Value) { return $answer }
    # Each field is taken from the record's own property list rather than read off it by name: a
    # record that holds a qualification with a field missing is a record that says nothing about
    # that field, and asking for it by name would end this function rather than answer it.
    foreach ($field in @(@{ From = 'psreadline_module_base'; To = 'ModuleBase' },
                         @{ From = 'psreadline_found'; To = 'Version' })) {
        $property = $qualified.Value.PSObject.Properties[$field.From]
        if ($null -ne $property) { $answer[$field.To] = "$($property.Value)" }
    }
    $answer
}

function Get-KrResolvedPath {
    <#
    .SYNOPSIS
    A path with every link on the way to it followed, not only one at its end.

    .DESCRIPTION
    Used where the filesystem will not name a directory for this module: each component is resolved
    from the last back to the root, so a link anywhere above the name is followed as well, and each
    name is then replaced by the one the directory above it holds. A filesystem that matches a name
    without regard to case answers one spelling for both, and one that keeps two names differing
    only in case answers each of them for itself, because a name it holds exactly as asked is the
    one it means. The recursion is bounded, and a component nothing can be read for is left as it
    was written.
    #>
    param([Parameter(Mandatory)][AllowEmptyString()][string]$Path, [int]$Depth = 0)

    if ([string]::IsNullOrEmpty($Path) -or $Depth -ge 64) { return $Path }
    $item = try { Get-Item -LiteralPath $Path -Force -ErrorAction Stop } catch { $null }
    if ($null -eq $item) { return $Path }
    $target = try { $item.ResolveLinkTarget($true) } catch { $null }
    if ($null -ne $target) { $item = $target }
    $full = "$($item.FullName)"
    $parent = try { [System.IO.Path]::GetDirectoryName($full) } catch { '' }
    $name = try { [System.IO.Path]::GetFileName($full) } catch { '' }
    if ([string]::IsNullOrEmpty($parent) -or [string]::IsNullOrEmpty($name)) { return $full }
    $above = Get-KrResolvedPath -Path $parent -Depth ($Depth + 1)
    [System.IO.Path]::Combine($above, (Get-KrSpelling $above $name))
}

function Get-KrSpelling {
    <#
    .SYNOPSIS
    How the directory `Above` spells the name `Name`, as that directory itself answers it.
    #>
    param([Parameter(Mandatory)][AllowEmptyString()][string]$Above,
          [Parameter(Mandatory)][AllowEmptyString()][string]$Name)

    $entries = try {
        [System.IO.Directory]::GetFileSystemEntries($Above, $Name)
    } catch { @() }
    $spellings = @()
    foreach ($entry in @($entries)) {
        $spelt = "$([System.IO.Path]::GetFileName($entry))"
        # Held exactly as asked for, so this directory means this name and no other.
        if ([string]::Equals($spelt, $Name, [System.StringComparison]::Ordinal)) { return $Name }
        if ([string]::Equals($spelt, $Name, [System.StringComparison]::OrdinalIgnoreCase)) {
            $spellings += $spelt
        }
    }
    # One entry under another case is that name reached by another spelling. Several would be a
    # directory that keeps them apart, which the exact match above would have answered.
    if ($spellings.Count -eq 1) { return $spellings[0] }
    $Name
}

function Get-KrPathIdentity {
    <#
    .SYNOPSIS
    What the filesystem says a directory is, rather than how the path to it is spelt.

    .DESCRIPTION
    One directory has many paths: a link at the end of the path, a link in one of the directories
    above it, or a name this filesystem matches without regard to case. Two directories stay two
    directories even where their names differ only in case, wherever the filesystem keeps both.
    Nothing in a path says which of those two situations a pair of spellings is in, so the
    filesystem is asked instead: the device and the inode it reports name one directory whatever
    path led to it, and the read that gets them follows the links above the name for free. Where it
    reports neither, which is every filesystem that is not a Unix one, the answer is the path with
    every link followed and every name spelt as the directory holding it spells it. A path nothing
    can be read for is its own identity, equal to itself and to no other.
    #>
    param([Parameter(Mandatory)][AllowEmptyString()][string]$Path)

    if ([string]::IsNullOrEmpty($Path)) { return '' }
    $item = try { Get-Item -LiteralPath $Path -Force -ErrorAction Stop } catch { $null }
    if ($null -eq $item) { return "path $Path" }
    # A link at the end of the path is followed to what it names: the directory the editor was
    # loaded from is the question, not the link somebody reached it through.
    $target = try { $item.ResolveLinkTarget($true) } catch { $null }
    if ($null -ne $target) {
        $item = try { Get-Item -LiteralPath $target.FullName -Force -ErrorAction Stop } catch { $item }
    }
    $stat = $item.PSObject.Properties['UnixStat']
    if ($null -ne $stat -and $null -ne $stat.Value) {
        return "device $($stat.Value.DeviceId) inode $($stat.Value.Inode)"
    }
    "path $(Get-KrResolvedPath "$($item.FullName)")"
}

function Test-KrPowerShellRelease {
    <#
    .SYNOPSIS
    The advisory a PowerShell release is affected by, or nothing.

    .DESCRIPTION
    A release is affected by an advisory when the advisory lists its series and the release sorts
    below the first fixed release of that series. Versions compare as semantic versions, so
    7.5.9 is below 7.5.11 and 7.6.6-rc.1 is below 7.6.6.
    #>
    param([Parameter(Mandatory)][System.Management.Automation.SemanticVersion]$Version)

    $series = "$($Version.Major).$($Version.Minor)"
    foreach ($advisory in $script:HostAdvisories) {
        if ($advisory.ContainsKey('RuntimeFirstFixed')) { continue }
        if (-not $advisory.FirstFixed.Contains($series)) { continue }
        $fixed = $advisory.FirstFixed[$series]
        if ($Version -lt $fixed) {
            return @{ Id = $advisory.Id; Url = $advisory.Url; FirstFixed = "$fixed" }
        }
    }
    $null
}

function ConvertFrom-KrFrameworkDescription {
    <#
    .SYNOPSIS
    The .NET runtime version a runtime describes itself with, or nothing.

    .DESCRIPTION
    The description reads ".NET 10.0.13", or ".NET 11.0.0-rc.1.26425.128" for a prerelease, and the
    prerelease label counts: 11.0.0-rc.1 is below 11.0.0-rc.2.
    #>
    param([string]$Text)
    if ($Text -notmatch '^\.NET (\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?)$') { return $null }
    try { [System.Management.Automation.SemanticVersion]$Matches[1] } catch { $null }
}

function Get-KrFrameworkDescription {
    # What the runtime this host runs on calls itself.
    [System.Runtime.InteropServices.RuntimeInformation]::FrameworkDescription
}

function Test-KrRuntimeRelease {
    <#
    .SYNOPSIS
    The advisory a .NET runtime is affected by on this platform, or nothing.

    .DESCRIPTION
    A runtime is affected by an advisory that lists its platform and its series when it sorts below
    that series' first fixed runtime. A series or a platform the advisory does not list is judged
    by the advisory's own ranges and is not refused here. The platform is linux, macos or windows.
    #>
    param(
        [Parameter(Mandatory)][System.Management.Automation.SemanticVersion]$Runtime,
        [Parameter(Mandatory)][string]$Platform
    )

    $series = "$($Runtime.Major).$($Runtime.Minor)"
    foreach ($advisory in $script:HostAdvisories) {
        if (-not $advisory.ContainsKey('RuntimeFirstFixed')) { continue }
        if ($advisory.Platforms -notcontains $Platform) { continue }
        if (-not $advisory.RuntimeFirstFixed.Contains($series)) { continue }
        $fixed = $advisory.RuntimeFirstFixed[$series]
        if ($Runtime -lt $fixed) {
            return @{ Id = $advisory.Id; Url = $advisory.Url; FirstFixed = "$fixed"; Series = $series }
        }
    }
    $null
}

function Get-KrClearingRelease {
    # The newest first fixed release of this PowerShell series among all the advisories, which is
    # the release that clears every one of them.
    param([string]$Series)
    $newest = $null
    foreach ($advisory in $script:HostAdvisories) {
        if (-not $advisory.FirstFixed.Contains($Series)) { continue }
        if ($null -eq $newest -or $advisory.FirstFixed[$Series] -gt $newest) { $newest = $advisory.FirstFixed[$Series] }
    }
    "$newest"
}

function Test-KrQualifiedEditor {
    $affected = Test-KrPowerShellRelease $PSVersionTable.PSVersion
    if ($null -ne $affected) {
        return @{
            Ok     = $false
            Reason = 'powershell_release_affected'
            Detail = "PowerShell $($PSVersionTable.PSVersion) is affected by $($affected.Id) ($($affected.Url)); $($affected.FirstFixed) is the first fixed release of the $($PSVersionTable.PSVersion.Major).$($PSVersionTable.PSVersion.Minor) series, and $(Get-KrClearingRelease "$($PSVersionTable.PSVersion.Major).$($PSVersionTable.PSVersion.Minor)") is the first that clears every advisory; update PowerShell"
        }
    }
    $platform = if ($IsWindows) { 'windows' } elseif ($IsMacOS) { 'macos' } else { 'linux' }
    $description = Get-KrFrameworkDescription
    $runtime = ConvertFrom-KrFrameworkDescription $description
    if ($null -eq $runtime) {
        # A runtime that cannot be read is not a runtime that is clear of an advisory, so on a
        # platform an advisory lists the host is refused, as it is for any other bound it cannot read.
        $judged = @($script:HostAdvisories | Where-Object {
                $_.ContainsKey('RuntimeFirstFixed') -and $_.Platforms -contains $platform })
        if ($judged.Count -gt 0) {
            return @{
                Ok     = $false
                Reason = 'powershell_runtime_unreadable'
                Detail = "the .NET runtime of PowerShell $($PSVersionTable.PSVersion) describes itself as '$description', which this package cannot read, and $($judged[0].Id) ($($judged[0].Url)) lists $platform; update PowerShell"
            }
        }
    }
    $affected = if ($null -ne $runtime) { Test-KrRuntimeRelease $runtime $platform }
    if ($null -ne $affected) {
        return @{
            Ok     = $false
            Reason = 'powershell_release_affected'
            Detail = "PowerShell $($PSVersionTable.PSVersion) runs on .NET $runtime, which $($affected.Id) ($($affected.Url)) affects; $($affected.FirstFixed) is the first fixed runtime of .NET $($affected.Series); update PowerShell, or the .NET runtime it uses"
        }
    }
    $version = Get-KrPSReadLineVersion
    if ($null -eq $version) {
        return @{ Ok = $false; Reason = 'psreadline_absent'; Detail = 'PSReadLine is not loaded' }
    }
    if ($version -lt $script:QualifiedFrom -or $version -ge $script:QualifiedBefore) {
        return @{
            Ok     = $false
            Reason = 'psreadline_version_unqualified'
            Detail = "PSReadLine $version is outside $($script:QualifiedFrom) to $($script:QualifiedBefore)"
        }
    }
    if (-not (Test-KrQueueReadable)) {
        # A fence rests on the reader's own queue, and a build that does not keep one where this
        # package was qualified to find it cannot prove one.
        return @{
            Ok     = $false
            Reason = 'psreadline_queue_unreadable'
            Detail = "PSReadLine $version keeps no reader queue this package can read"
        }
    }
    if (-not (Test-KrKeyReadable)) {
        # A host's answer is taken out of the editor's keys by reading them with the editor's own
        # read of the next key, and a build that keeps none where this package was qualified to
        # find it would put the answer into the line.
        return @{
            Ok     = $false
            Reason = 'psreadline_key_read_unreadable'
            Detail = "PSReadLine $version keeps no read of the next key this package can call"
        }
    }
    if (-not (Test-KrRuntimeReadable)) {
        # The fence also rests on what the runtime has read from the terminal and not handed to the
        # editor, and a runtime that keeps that where this package was qualified to find it is the
        # only one it can prove a queue over.
        return @{
            Ok     = $false
            Reason = 'runtime_reader_unreadable'
            Detail = 'The .NET runtime keeps no reader of the terminal this package can read'
        }
    }
    # This package builds no editor: it binds into the one the person has, and the qualification
    # it publishes names exactly which one that was. A supported range is not that answer, because
    # two installations can be in one range and only one of them was qualified. So a package says
    # yes only to an editor at the directory the record names, at the version it names. What the
    # record holds is that directory and that version, so an editor loaded from somewhere else, or
    # at another version, is diagnosed here; a different installation put at the recorded directory
    # under the recorded version is not something this record can tell apart.
    $published = Get-KrPublishedQualification
    if ($null -ne $published) {
        if ([string]::IsNullOrEmpty($published.ModuleBase) -or
            [string]::IsNullOrEmpty($published.Version)) {
            return @{
                Ok     = $false
                Reason = 'package_qualification_unreadable'
                Detail = "$($published.Path) does not say which editor this package was qualified against"
            }
        }
        $base = try { "$((Get-Module PSReadLine).ModuleBase)" } catch { '' }
        # What the filesystem calls each directory, rather than how each path is spelt: a module
        # search path can reach one editor by several spellings, and a filesystem that keeps two
        # directories whose names differ only in case keeps two editors.
        $here = Get-KrPathIdentity $base
        $there = Get-KrPathIdentity $published.ModuleBase
        if (-not [string]::Equals("$version", $published.Version, [System.StringComparison]::Ordinal) -or
            -not [string]::Equals($here, $there, [System.StringComparison]::Ordinal)) {
            return @{
                Ok     = $false
                Reason = 'psreadline_not_the_qualified_editor'
                Detail = "PSReadLine $version at '$base' is not the $($published.Version) at '$($published.ModuleBase)' this package was qualified against; run Publish-KalaReachQualification to qualify it"
            }
        }
    }
    if ($null -eq (Get-KrEditorsReadLineText)) {
        # The reader is judged against what the editor's own file says it is, and a build whose file
        # does not say so cannot be judged.
        return @{
            Ok     = $false
            Reason = 'psreadline_reader_unreadable'
            Detail = "PSReadLine $version defines no read-line function this package can read from its own file"
        }
    }
    @{ Ok = $true; Reason = ''; Detail = '' }
}

function Write-KrDiagnostic {
    param([string]$Reason, [string]$Detail)
    # A named qualification error, never a false ready state.
    [Console]::Error.WriteLine("kalareach: ${Reason}: ${Detail}")
}

# ---- activation ------------------------------------------------------------------------------------

function Initialize-KalaReachBridge {
    <#
    .SYNOPSIS
    Attempts the handshake, unless the bootstrap variables say there is nothing to attempt.
    #>
    [CmdletBinding()]
    param()

    if ($script:Kr.Registered -or $null -ne $script:Kr.Socket) { return }

    $endpoint = $env:KR_SHELL_BRIDGE
    $secret = $env:KR_SHELL_BRIDGE_SECRET
    $session = $env:KR_SESSION
    # Without both bootstrap values there is nothing to attempt, which is what keeps the guarded
    # startup entry inert in every child shell.
    if ([string]::IsNullOrEmpty($endpoint) -or [string]::IsNullOrEmpty($secret)) { return }
    if ([string]::IsNullOrEmpty($session)) { return }

    $qualified = Test-KrQualifiedEditor
    if (-not $qualified.Ok) {
        Write-KrDiagnostic $qualified.Reason $qualified.Detail
        return
    }

    $sessionBytes = ConvertFrom-KrUuidText $session
    if ($null -eq $sessionBytes) { return }
    $secretBytes = ConvertFrom-KrBase64Url $secret
    if ($null -eq $secretBytes -or $secretBytes.Length -eq 0) { return }

    $script:Kr.Session = $sessionBytes
    $script:Kr.Secret = $secretBytes
    $script:Kr.Endpoint = $endpoint
    # Whatever stops the exchange before the handshake is accepted, an error or the person's
    # interrupt included, must leave neither the secret in the module for the life of the process
    # nor a connection the worker did not accept, so both go on the way out of anything that is not
    # an acceptance. An error that the caller's preference lets continue runs the statements after
    # the `try`, which is why they check that the exchange was accepted before they act on it.
    $accepted = $false
    try {
        $script:Kr.Identity = Get-KrProcessIdentity
        $script:Kr.Package = Get-KrPackageIdentity

        $script:Kr.Socket = Connect-KrEndpoint $endpoint
        if ($null -eq $script:Kr.Socket) { return }

        $transcript = Get-KrTranscript $script:Kr.Identity $script:Kr.Package.integration_version
        $mac = [System.Security.Cryptography.HMACSHA256]::new($script:Kr.Secret)
        try { $proof = $mac.ComputeHash($transcript) } finally { $mac.Dispose() }

        if (-not (Send-KrFrame @{ hello = (New-KrHello $script:Kr.Identity $proof $script:Kr.Package) })) {
            return
        }
        if (-not (Wait-KrHandshake)) {
            return
        }
        $accepted = $true
    } finally {
        if (-not $accepted) {
            Disconnect-KrEndpoint
            Clear-KrSecret
        }
    }
    if (-not $accepted) { return }
    $script:Kr.Registered = $true
    $script:Kr.Managed = $true
    Write-KrTrace 'registered'

    # The proof is accepted and nothing reads the secret again: this function is its only reader
    # and returns at once while the bridge is registered. The module's copy is cleared, and the
    # variables that carried it leave the exported environment, where a child process and a
    # user's profile could read them.
    Clear-KrSecret
    Remove-Item -Path ('Env:' + $script:KR_ENDPOINT_VARIABLE) -ErrorAction SilentlyContinue
    Remove-Item -Path ('Env:' + $script:KR_SECRET_VARIABLE) -ErrorAction SilentlyContinue
    # Not `Remove-Item`: a session whose environment never named the wait has nothing to remove,
    # and removing an absent item of the `Env:` drive adds an `$Error` record (see `Set-KrToken`).
    [Environment]::SetEnvironmentVariable($script:KR_HANDSHAKE_WAIT_VARIABLE, [NullString]::Value)

    Install-KrReadLineWrapper
}

# The host's own read-line entry point, with the reader's boundaries around it.
function Install-KrReadLineWrapper {
    $existing = Get-Command -Name 'PSConsoleHostReadLine' -CommandType Function -ErrorAction SilentlyContinue
    if ($null -ne $existing) {
        $script:Hooks.InnerReadLine = $existing.ScriptBlock
        # Decided here, when the function is the one that was there before this module went in front
        # of it, and kept. The editor imported again later exports another object and leaves this
        # one as it was, so asking again would call a reader that is still the editor's somebody
        # else's.
        $script:Hooks.InnerIsEditors = Test-KrEditorsReadLine $existing.ScriptBlock
    }
    # `$?` is the status of the command the person just ran, and this editor shows it. It is read
    # here, as the host's own entry point does, because anything else run first would replace it:
    # a command lookup handler runs before the arguments of the command it looks up are evaluated,
    # so the status is taken by a statement that looks nothing up.
    $wrapper = {
        $krLastStatus = $?
        Invoke-KalaReachReadLine -LastStatus $krLastStatus
    }
    Set-Item -Path function:global:PSConsoleHostReadLine -Value $wrapper
    $script:Hooks.Wrapper = $wrapper
    $script:Hooks.ReadLineInstalled = $true
}

# The text of the editor's own read-line function, as the editor's own file defines it.
#
# Read from the file the loaded editor came from, and from nothing a profile can change: a profile
# that ran before this module can replace the function inside the editor's module scope and export
# the replacement, and what this module would then find first is that replacement. The editor is
# the one the qualification names, so its file is the baseline. It is null when the file does not
# define the function once, which a qualified editor does.
function Get-KrEditorsReadLineText {
    $module = Get-Module -Name 'PSReadLine' | Select-Object -First 1
    if ($null -eq $module -or [string]::IsNullOrEmpty($module.Path)) { return $null }
    try {
        $tokens = $null; $errors = $null
        $ast = [System.Management.Automation.Language.Parser]::ParseFile($module.Path, [ref]$tokens, [ref]$errors)
        $definitions = @($ast.FindAll({
            param($node)
            $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and
                $node.Name -ceq 'PSConsoleHostReadLine'
        }, $true))
        if ($definitions.Count -ne 1) { return $null }
        $body = $definitions[0].Body.Extent.Text
        # What a function's script block says of itself is the text inside its braces.
        if ($body.Length -lt 2 -or -not $body.StartsWith('{') -or -not $body.EndsWith('}')) { return $null }
        $body.Substring(1, $body.Length - 2)
    } catch { $null }
}

# The function the editor's module exports as the host's read-line entry point.
function Get-KrEditorsReadLine {
    $module = Get-Module -Name 'PSReadLine' | Select-Object -First 1
    if ($null -eq $module) { return $null }
    $editor = $module.ExportedFunctions['PSConsoleHostReadLine']
    if ($null -eq $editor) { return $null }
    $editor.ScriptBlock
}

# Whether a script block is the editor's own read-line function.
#
# A function's text alone decides nothing, and neither does the name of the module it lives in: a
# wrapper that calls the editor directly has the editor's call in its text, and a function made
# inside the editor's own module scope reports the editor as its module. So it is two things at
# once. It is the very object the editor's module exports, which an alias, a proxy and a function
# of the person's own are not. And its text is the text the editor's own file gives the function,
# compared character for character, which a function put in the place of the editor's own inside
# its module scope is not, though the module exports it. The editor imported again exports a new
# object with the same text, and it is that one that is accepted.
function Test-KrEditorsReadLine {
    param($ScriptBlock)
    if ($null -eq $ScriptBlock) { return $false }
    $editor = Get-KrEditorsReadLine
    if ($null -eq $editor -or -not [object]::ReferenceEquals($ScriptBlock, $editor)) { return $false }
    $baseline = Get-KrEditorsReadLineText
    if ($null -eq $baseline) { return $false }
    # Ordinal: a culture-aware comparison takes a soft hyphen or a zero-width character for nothing.
    [string]::Equals($ScriptBlock.ToString(), $baseline, [System.StringComparison]::Ordinal)
}

# The command the host runs under the read-line entry point's name, which an alias takes before a
# function.
function Get-KrReadLineCommand {
    Get-Command -Name 'PSConsoleHostReadLine' -ErrorAction SilentlyContinue | Select-Object -First 1
}

# True when the read-line entry point this module went in front of is this editor's own.
#
# A reader of somebody else's is a root-shell replacement rather than the editor this package was
# qualified against, and it is reported by name instead of being bypassed. What was there is judged
# when this module went in front of it, so a profile that imports the editor again afterwards
# cannot turn a reader that was the editor's into somebody else's.
function Test-KrInnerReadLine {
    if ($null -eq $script:Hooks.InnerReadLine) { return $true }
    [bool]$script:Hooks.InnerIsEditors
}

# ---- the user-facing hooks, after the profile has run -----------------------------------------------

# Ends activation by name: the integration is lost, the person is told why, and nothing after that
# claims the hooks are live. The loss closes the session that was being created, and a session being
# closed is not one a report that the hooks went live could qualify.
function Stop-KrActivation {
    param([string]$Reason, [string]$Detail)
    $script:Hooks.Activated = $true
    Send-KrIntegrationLost 'post_startup_failure' "${Reason}: $Detail"
    Write-KrDiagnostic $Reason $Detail
}

function Confirm-KalaReachReadLine {
    <#
    .SYNOPSIS
    Checks, once the last profile has run, that the host still calls this module's read-line entry
    point.
    .DESCRIPTION
    The module goes in front of the entry point when it loads, which is the first thing in the first
    profile so that the bridge is open before anything the person wrote can ask a question. A
    function of the same name that a later profile defines takes the host's calls away from the
    module, and the reader would never run: the session would stay authenticated and not ready with
    nothing to say why. What decides is whether the command the host would call is this module's own
    function or the editor's own, by identity: a function that replaces the entry point, one that
    wraps the function it replaced, one that calls the editor directly, one made inside the editor's
    module scope and an alias are all the host's reader being somebody else's rather than the editor
    the package was qualified against, and each is refused by name. The editor imported again puts its
    own function back, which is the qualified reader, so the module goes back in front of it.
    #>
    [CmdletBinding()]
    param()

    if (-not $script:Kr.Registered -or $script:Hooks.Activated) { return }
    if (-not $script:Hooks.ReadLineInstalled) { return }
    $current = Get-KrReadLineCommand
    $scriptBlock = if ($null -ne $current -and $current.CommandType -eq 'Function') {
        $current.ScriptBlock
    } else { $null }
    if ($null -ne $scriptBlock -and [object]::ReferenceEquals($scriptBlock, $script:Hooks.Wrapper)) {
        return
    }
    if (Test-KrEditorsReadLine $scriptBlock) {
        # The editor imported again put its own function back in front of this module. That is the
        # qualified reader, so the module goes back in front of it.
        Install-KrReadLineWrapper
        return
    }
    Stop-KrActivation 'reader_replaced' 'another read-line entry point is installed'
}

function Enable-KalaReachHooks {
    <#
    .SYNOPSIS
    Says, once, that the user-facing hooks are live, after the profile and before the first reader.
    #>
    [CmdletBinding()]
    param()

    if ($script:Hooks.Activated -or -not $script:Kr.Registered) { return }
    $script:Hooks.Activated = $true

    # The editor was qualified when this module loaded, which is the first thing in the profile so
    # that the bridge is open before anything the profile asks. A profile can still import another
    # editor after that, and the qualification the session reports has to hold for the editor that
    # is reading now.
    $qualified = Test-KrQualifiedEditor
    if (-not $qualified.Ok) {
        Stop-KrActivation $qualified.Reason $qualified.Detail
        return
    }

    if (-not (Test-KrInnerReadLine)) {
        # Somebody else's reader was already the host's entry point, so the editor this package
        # was qualified against is not the one reading this shell.
        Stop-KrActivation 'reader_replaced' 'another read-line entry point is installed'
        return
    }

    $spelling = Test-KrKeySpelling
    if (-not $spelling.Ok) {
        Stop-KrActivation $spelling.Reason $spelling.Detail
        return
    }

    $installed = Install-KrObservedHandlers
    Write-KrTrace ("wrapped " + ((@($installed) | ForEach-Object { "$($_.Chord)=$($_.Function)" }) -join ' '))
    $script:Hooks.Replies = @(Install-KrReplyHandlers)
    Write-KrTrace ("reply chords " + ($script:Hooks.Replies -join ' '))
    $script:Hooks.Start = Install-KrStartHandler
    Write-KrTrace "start key bound=$($script:Hooks.Start)"
    $gesture = Install-KrGestureHandler
    Write-KrTrace ("gesture chord=$($script:Hooks.GestureChord) ok=$($gesture.Ok) $($gesture.Reason) $($gesture.Detail)")
    Install-KrLookupHandler
    Send-KrHooksActivated ([uint64]($script:State.PromptGeneration + 1))

    if (-not $gesture.Ok) {
        # An explicitly incompatible binding is diagnosed rather than silently replaced.
        Send-KrIntegrationLost 'post_startup_failure' "$($gesture.Reason): $($gesture.Detail)"
        Write-KrDiagnostic $gesture.Reason $gesture.Detail
    }
    $script:Hooks.Wrapped = $installed
}

# How the editor stores a binding made with this chord, or nothing when it does not say.
#
# The editor keys its table by the key a terminal sends, which is not always the chord as it is
# spelled: `Ctrl+Alt+?` is stored as the plain question mark, because that is what a terminal sends
# for it. Binding such a chord binds the other key, and whatever was on that one is gone.
function Get-KrBoundSpelling {
    param([string]$Chord)
    try {
        $assembly = $script:Rl.Assembly
        $keys = $assembly.GetType('Microsoft.PowerShell.ConsoleKeyChordConverter').GetMethod(
            'Convert', [type[]]@([string])).Invoke($null, @($Chord))
        $method = $assembly.GetType('Microsoft.PowerShell.PSKeyInfo').GetMethod(
            'FromConsoleKeyInfo', [type[]]@([System.ConsoleKeyInfo]))
        $spelled = foreach ($key in @($keys)) { $method.Invoke($null, @($key)).ToString() }
        $spelled -join ','
    } catch { $null }
}

# Whether the editor says how it spells a chord, which binding only the chords it stores as spelled
# rests on.
function Test-KrKeySpelling {
    if ('Ctrl+d' -ceq (Get-KrBoundSpelling 'Ctrl+d')) {
        return @{ Ok = $true; Reason = ''; Detail = '' }
    }
    @{
        Ok     = $false
        Reason = 'psreadline_key_spelling_unreadable'
        Detail = 'PSReadLine does not say how it spells a key binding, so no chord can be bound safely'
    }
}

# Puts this module in front of every key the editor has a binding for.
#
# This is where the reader reaches its own queue: the wrapper runs the editor's own function and
# then reads the mailbox, so a request the worker sent is answered after the next key has run, on
# the reader's own thread, with the editor between operations. The few operations that run an inner
# read loop also record the state they wait in. A handler the person wrote themselves is left
# exactly as it is.
function Install-KrObservedHandlers {
    $wrapped = [System.Collections.Generic.List[hashtable]]::new()
    $bound = try { Get-PSReadLineKeyHandler -Bound } catch { @() }
    $pendingFor = @{}
    foreach ($observed in $script:Observed) { $pendingFor[$observed.Function] = $observed.Pending }
    # What the person wrote themselves, read from the editor's own table rather than from the
    # description a handler carries: a script of theirs can be described by any name at all,
    # including the name of one of the editor's own operations.
    $theirs = Get-KrScriptChords
    foreach ($binding in @($bound)) {
        $name = "$($binding.Function)"
        $chord = "$($binding.Key)"
        if ([string]::IsNullOrEmpty($name) -or $name -eq 'CustomAction') { continue }
        if ($theirs.PSBase.ContainsKey($chord)) { continue }
        # A chord the editor stores as another key would bind that key, and whatever the person put
        # on it would go. The key it stands for is wrapped by its own entry, if it is bound at all.
        if ($chord -cne (Get-KrBoundSpelling $chord)) { continue }
        if ($null -eq [Microsoft.PowerShell.PSConsoleReadLine].GetMethod(
                $name, [type[]]@([System.Nullable[System.ConsoleKeyInfo]], [object]))) {
            # Not one of this editor's own operations, whatever it is called.
            continue
        }
        $pending = if ($pendingFor.PSBase.ContainsKey($name)) { $pendingFor[$name] } else { '' }
        # The operation and the state it waits in are values the block closes over, not text it is
        # built from.
        $block = { param($key, $arg) Invoke-KalaReachPending -Function $name -Pending $pending -Key $key -Argument $arg }.GetNewClosure()
        try {
            Set-PSReadLineKeyHandler -Chord $chord -ScriptBlock $block `
                -BriefDescription $name -Description "KalaReach: $name"
            $wrapped.Add(@{ Chord = $chord; Function = $name })
        } catch {
            Write-KrTrace "wrap failed $chord $name : $($_.Exception.Message)"
        }
    }
    $wrapped
}

# Binds the chords a host's answer to a terminal query begins with, in the Emacs edit mode, and
# returns the chords it bound.
#
# The Escape that begins the answer is the editor's prefix of two-key chords in that mode, so the
# editor reads the next key itself and looks the pair up. The handler on `Escape,[`, `Escape,]` and
# `Escape,P` reads the rest of the answer and drops it; `Skip-KrReply` says how. A chord the editor
# or the person has already bound is left as it is, and so is an Escape that is not the chord
# prefix: the Vi and Windows edit modes bind Escape alone, to an operation the editor must run at
# once, and a chord on it would make the editor wait for a second key first.
function Install-KrReplyHandlers {
    $bound = [System.Collections.Generic.List[string]]::new()
    try {
        if ("$((Get-PSReadLineOption).EditMode)" -ne 'Emacs') { return @() }
        $escape = $null
        foreach ($entry in (Get-KrBindingTables).Keys.GetEnumerator()) {
            if ("$($entry.Key)" -ceq 'Escape') { $escape = $entry.Value; break }
        }
        if ($null -eq $escape -or "$($escape.BriefDescription)" -cne 'ChordFirstKey') { return @() }
        foreach ($introducer in $script:ReplyShapes.Keys) {
            $chord = "Escape,$introducer"
            if ($null -ne (Get-KrBindingOn $chord)) { continue }
            if ($chord -cne (Get-KrBoundSpelling $chord)) { continue }
            try {
                Set-PSReadLineKeyHandler -Chord $chord -ScriptBlock { param($key, $arg) Invoke-KalaReachReply -Key $key } `
                    -BriefDescription 'KalaReachReply' -Description $script:ReplyDescription
                $bound.Add($chord)
            } catch {
                Write-KrTrace "reply handler failed $chord : $($_.Exception.Message)"
            }
        }
    } catch {
        Write-KrTrace "reply handlers failed: $($_.Exception.Message)"
    }
    @($bound)
}

# Binds the key the module queues for itself at the start of a read, where nothing is bound on it,
# and says whether it did.
#
# The key is one no terminal sends, so the person never meets the binding, and the editor's own
# listing of its bindings names it as this module's.
function Install-KrStartHandler {
    if ($IsWindows) { return $false }
    try {
        if ($script:StartChord -cne (Get-KrBoundSpelling $script:StartChord)) { return $false }
        if ($null -ne (Get-KrBindingOn $script:StartChord)) { return $false }
        Set-PSReadLineKeyHandler -Chord $script:StartChord -ScriptBlock { param($key, $arg) Invoke-KalaReachStart } `
            -BriefDescription 'KalaReachStart' -Description $script:StartDescription
        return $true
    } catch {
        Write-KrTrace "start handler failed: $($_.Exception.Message)"
        return $false
    }
}

# Takes the key off, unless the person has bound the chord since, and takes the module's own key out
# of the editor's queue.
function Restore-KrStartHandler {
    if (-not $script:Hooks.Start) { return }
    $script:Hooks.Start = $false
    Remove-KrStartKeys
    $current = Get-KrBindingOn $script:StartChord
    if ($null -eq $current -or "$($current.Description)" -cne $script:StartDescription) { return }
    try { Remove-PSReadLineKeyHandler -Chord $script:StartChord } catch {
        Write-KrTrace "start restore failed: $($_.Exception.Message)"
    }
}

# Takes off the chords this module bound for a host's answer, the ones that are still its own: a
# chord the person has bound since is theirs.
function Restore-KrReplyHandlers {
    foreach ($chord in @($script:Hooks.Replies)) {
        $current = Get-KrBindingOn $chord
        if ($null -eq $current -or "$($current.Description)" -cne $script:ReplyDescription) { continue }
        try { Remove-PSReadLineKeyHandler -Chord $chord } catch {
            Write-KrTrace "reply restore failed ${chord}: $($_.Exception.Message)"
        }
    }
    $script:Hooks.Replies = @()
}

# The introducers of the chords the module bound for a host's answer that are still its own now.
#
# A chord is the module's own while the editor still holds the module's handler on it and the Escape
# key is still the first key of a chord: a person can bind either at the prompt after the module has
# bound its own, and then the keys behind an Escape are theirs. The editor's tables are read each
# time, because the list of chords the module bound is as it was when it bound them.
function Get-KrOwnReplyIntroducers {
    try {
        $escape = $null
        foreach ($entry in (Get-KrBindingTables).Keys.GetEnumerator()) {
            if ("$($entry.Key)" -ceq 'Escape') { $escape = $entry.Value; break }
        }
        if ($null -eq $escape -or "$($escape.BriefDescription)" -cne 'ChordFirstKey') { return @() }
        $own = [System.Collections.Generic.List[string]]::new()
        foreach ($chord in @($script:Hooks.Replies)) {
            $current = Get-KrBindingOn $chord
            if ($null -ne $current -and "$($current.Description)" -ceq $script:ReplyDescription) {
                $own.Add(($chord -creplace '^Escape,', ''))
            }
        }
        return @($own)
    } catch {
        Write-KrTrace "the module's reply chords could not be read: $($_.Exception.Message)"
        return @()
    }
}

# The editor's tables of bindings in the place this module binds into: the keys, and the chords of
# two keys.
#
# `Set-PSReadLineKeyHandler` and `Remove-PSReadLineKeyHandler` work on the Vi editor's insert tables
# whichever tables the editor is in, while the editor's own listing is of the tables it is in, with
# the command table's bindings beside them spelled in angle brackets. A lookup through the listing
# would read the command table once the editor is in command mode, and would give the command
# table's binding for a key that has none in the insert table. So the tables are read from the
# editor, and the insert ones are taken when it is in command mode.
function Get-KrBindingTables {
    $type = [Microsoft.PowerShell.PSConsoleReadLine]
    if ($type::InViCommandMode()) {
        return @{
            Keys   = $type.GetField('_viInsKeyMap', 'NonPublic,Static').GetValue($null)
            Chords = $type.GetField('_viInsChordTable', 'NonPublic,Static').GetValue($null)
        }
    }
    $singleton = $type.GetField('_singleton', 'NonPublic,Static').GetValue($null)
    @{
        Keys   = $type.GetField('_dispatchTable', 'NonPublic,Instance').GetValue($singleton)
        Chords = $type.GetField('_chordDispatchTable', 'NonPublic,Instance').GetValue($singleton)
    }
}

# The binding the editor holds on a chord in the tables this module binds into, or nothing.
function Get-KrBindingOn {
    param([string]$Chord)
    try {
        $tables = Get-KrBindingTables
        # The chord is a key of the table when the table spells it so. Otherwise it is two keys, and
        # the first of them stays a key of the table for as long as the chord is bound.
        $handler = $null
        foreach ($entry in $tables.Keys.GetEnumerator()) {
            if ("$($entry.Key)" -ceq $Chord) { $handler = $entry.Value; break }
        }
        if ($null -eq $handler) {
            foreach ($first in $tables.Chords.GetEnumerator()) {
                if (-not $tables.Keys.ContainsKey($first.Key)) { continue }
                foreach ($entry in $first.Value.GetEnumerator()) {
                    if ("$($first.Key),$($entry.Key)" -ceq $Chord) { $handler = $entry.Value; break }
                }
                if ($null -ne $handler) { break }
            }
        }
        if ($null -eq $handler) { return $null }
        return [pscustomobject]@{
            Key         = $Chord
            Function    = "$($handler.BriefDescription)"
            Description = "$($handler.LongDescription)"
        }
    } catch {
        Write-KrTrace "binding lookup failed $Chord : $($_.Exception.Message)"
    }
    $null
}

# Puts back every operation of the editor's own that this module went in front of.
#
# Only the ones it still owns: a chord the person has bound since is theirs, and it stays as they
# left it.
function Restore-KrObservedHandlers {
    foreach ($entry in @($script:Hooks.Wrapped)) {
        $current = Get-KrBindingOn $entry.Chord
        if ($null -eq $current -or "$($current.Description)" -ne "KalaReach: $($entry.Function)") {
            continue
        }
        try { Set-PSReadLineKeyHandler -Chord $entry.Chord -Function $entry.Function } catch {
            Write-KrTrace "restore failed $($entry.Chord): $($_.Exception.Message)"
        }
    }
    $script:Hooks.Wrapped = @()
}

# The named handler: this module's decision goes in front of whatever was on the gesture key.
function Install-KrGestureHandler {
    $chord = $script:Kr.GestureChord
    if ($null -eq $chord) {
        if ($script:Kr.GestureDisabled) { return @{ Ok = $true; Reason = ''; Detail = '' } }
        $chord = Get-KrChordForByte ([int]$script:Kr.GestureByte)
    }
    if ($null -eq $chord) {
        return @{ Ok = $false; Reason = 'gesture_unmappable'
                  Detail = "the configured gesture has no chord on this editor" }
    }
    # A chord the editor stores as another key would put the detach on that key, in place of what
    # the person had there.
    if ($chord -cne (Get-KrBoundSpelling $chord)) {
        return @{ Ok = $false; Reason = 'gesture_chord_unbindable'
                  Detail = "the configured gesture's chord $chord is stored by the editor as another key" }
    }

    $previous = Get-KrBindingOn $chord
    # A script of the person's is theirs whatever it is called, so it is read from the editor's own
    # table rather than from the description the binding carries.
    $before = Get-KrCustomHandler $chord
    if ($null -eq $before -and $null -ne $previous) {
        if ($previous.Function -eq 'CustomAction') {
            return @{ Ok = $false; Reason = 'gesture_handler_unreadable'
                      Detail = "a user handler on $chord could not be preserved" }
        }
        $before = $previous.Function
    }
    $script:Hooks.GestureBefore = $before
    # A script on the key goes back as the editor described it, which is also how this module's own
    # wrapper of the editor's operation on that key is told from a handler of the person's.
    $script:Hooks.GestureBeforeDescribed = @{}
    if ($before -is [scriptblock] -and $null -ne $previous) {
        if (-not [string]::IsNullOrEmpty("$($previous.Function)")) {
            $script:Hooks.GestureBeforeDescribed.BriefDescription = "$($previous.Function)"
        }
        if (-not [string]::IsNullOrEmpty("$($previous.Description)")) {
            $script:Hooks.GestureBeforeDescribed.Description = "$($previous.Description)"
        }
    }
    $script:Hooks.GestureChord = $chord
    try {
        Set-PSReadLineKeyHandler -Chord $chord -ScriptBlock { param($key, $arg) Invoke-KalaReachGesture -Key $key -Argument $arg } `
            -BriefDescription 'KalaReachDetach' -Description $script:GestureDescription
    } catch {
        return @{ Ok = $false; Reason = 'gesture_bind_failed'; Detail = "$($_.Exception.Message)" }
    }
    @{ Ok = $true; Reason = ''; Detail = '' }
}

# Every chord the person has put a script of their own on, with the script.
function Get-KrScriptChords {
    $chords = @{}
    try {
        $tables = Get-KrBindingTables
        foreach ($entry in $tables.Keys.GetEnumerator()) {
            if ($null -ne $entry.Value.ScriptBlock) { $chords["$($entry.Key)"] = $entry.Value.ScriptBlock }
        }
        # The two-key chords are a table of their own, and a script of the person's on one of them
        # is theirs in the same way.
        foreach ($first in $tables.Chords.GetEnumerator()) {
            foreach ($second in $first.Value.GetEnumerator()) {
                if ($null -ne $second.Value.ScriptBlock) {
                    $chords["$($first.Key),$($second.Key)"] = $second.Value.ScriptBlock
                }
            }
        }
    } catch { }
    $chords
}

# The script block behind a user's own handler, so it keeps running outside the detach condition.
function Get-KrCustomHandler {
    param([string]$Chord)
    $chords = Get-KrScriptChords
    if ($chords.PSBase.ContainsKey($Chord)) { return $chords[$Chord] }
    $null
}

# Moves the gesture to the key the terminal now names, keeping whatever was bound to either.
#
# A person who changes their terminal's own end-of-file character changes which key this decision
# belongs on. The one it was on goes back to what it was doing before.
function Sync-KrGestureHandler {
    $wanted = if ($script:Kr.GestureDisabled) { $null } else {
        if ($null -ne $script:Kr.GestureChord) { $script:Kr.GestureChord }
        else { Get-KrChordForByte ([int]$script:Kr.GestureByte) }
    }
    if ("$wanted" -eq "$($script:Hooks.GestureChord)") { return }
    Restore-KrGestureHandler
    if ($null -eq $wanted) { return }
    $gesture = Install-KrGestureHandler
    if (-not $gesture.Ok) {
        Send-KrIntegrationLost 'post_startup_failure' "$($gesture.Reason): $($gesture.Detail)"
        Write-KrDiagnostic $gesture.Reason $gesture.Detail
    }
}

# Puts back what was on the gesture key, when the key is still this module's: one the person has
# bound since is theirs, and it stays as they left it.
function Restore-KrGestureHandler {
    $chord = $script:Hooks.GestureChord
    if ($null -eq $chord) { return }
    $before = $script:Hooks.GestureBefore
    $described = $script:Hooks.GestureBeforeDescribed
    if ($null -eq $described) { $described = @{} }
    $current = Get-KrBindingOn $chord
    if ($null -ne $current -and "$($current.Description)" -eq $script:GestureDescription) {
        try {
            if ($null -eq $before) {
                Remove-PSReadLineKeyHandler -Chord $chord -ErrorAction SilentlyContinue
            } elseif ($before -is [scriptblock]) {
                Set-PSReadLineKeyHandler -Chord $chord -ScriptBlock $before @described
            } else {
                Set-PSReadLineKeyHandler -Chord $chord -Function $before
            }
        } catch { }
    }
    $script:Hooks.GestureChord = $null
    $script:Hooks.GestureBefore = $null
    $script:Hooks.GestureBeforeDescribed = $null
}

# ---- what the reader calls ---------------------------------------------------------------------------

function Invoke-KalaReachReadLine {
    <#
    .SYNOPSIS
    The host's read-line entry point, with the reader's own boundaries around it.
    #>
    [CmdletBinding()]
    param([bool]$LastStatus = $true)

    # What the line that has just run left is read before anything else is run: it is the status the
    # editor shows, and everything this function does from here on could replace it. A prompt a
    # running line opened itself is not the end of that line.
    $nested = Test-KrNestedPrompt
    if (-not $nested) { Complete-KrLine (Get-KrLineStatus $LastStatus) }
    $script:State.Nested = $nested

    $script:State.LastStatus = $LastStatus
    if (-not $script:Hooks.Activated) {
        # The profile has run by the time the host asks for a line, and the reader has not started.
        Enable-KalaReachHooks
    } elseif ($script:Kr.Registered) {
        # Says in the trace when the person has replaced the lookup handler since the last prompt.
        Install-KrLookupHandler
    }
    # A reader a running line starts is not a new prompt: the generation the worker holds the line
    # under stays the line's.
    if (-not $nested) { $script:State.PromptGeneration++ }
    $script:State.ReaderRevision++
    $script:State.InsideReader++
    $script:State.AcceptRequested = $false
    $script:State.IdleReported = $false
    $script:State.InvokingKeys = [byte[]]::new(0)
    $script:State.Reading = $false
    $script:State.Cancelled = $false
    $script:State.ReaderThreadId = [System.Threading.Thread]::CurrentThread.ManagedThreadId
    $script:State.BufferSeen = ''
    $script:State.BufferRevision++
    # Read here, where the runspace is this function's own, and used by the reader's own thread.
    $script:State.EditMode = try { "$((Get-PSReadLineOption).EditMode)" } catch { 'Emacs' }
    # The editor has not started. It asks the terminal where the cursor is, from the same input as
    # every other byte, and the .NET runtime reads the reply by joining the digits of what it finds
    # up to the `R`, so a host's answer written ahead of that reply is read as part of it. A fence
    # proved before the editor asks says nothing about that, and the answer the host writes behind it
    # is the one that joins. So the module queues a key of its own for the editor to meet first, which
    # keeps its queue from being clear, and no fence is proved, until the editor has asked and the
    # key's handler runs: the reader reports itself idle from there. It queues none where that would
    # change what the person's keys do or the key would not run (`Add-KrStartKey` says where). A queue
    # that holds keys is not clear either, and the editor asks before it runs them.
    $started = Add-KrStartKey
    Send-KrEditorEnter
    if ($IsWindows) {
        # The console has no question about the cursor in its input, so there is nothing for a
        # report of idleness to wait for. The reader is about to read and has nothing left, which is
        # one of the three points a worker retries a withheld fence at. The entry's own event,
        # above, has already read the mailbox, and a launch is refused there: the editor clears its
        # buffer when its read starts, so a line installed before that is a line nobody would ever
        # run. The next launch is decided at the reader's next boundary instead.
        Send-KrReaderIdle
        $script:State.IdleReported = $true
    }
    # Outside Windows no report of idleness goes out here. The reader reports itself idle from the
    # handler of its first key, which is after the editor has asked and been answered: a report before
    # that would end the worker's hold at once. In a read that queues no key of its own (a read with
    # keys ahead of it, one that starts in the Vi command table or after accept-and-get-next) that is
    # the first key that reaches one of the module's boundaries; an ordinary character does not.

    $accepted = $false
    try {
        if (-not $IsWindows) {
            # The worker holds the answers it writes for the terminal back from the moment it has
            # applied the entry until it has written the reply to the editor's question, so the
            # read does not start before it has: a question asked first would be answered ahead of
            # the hold. This is inside the `try` because an interrupt during the wait ends the
            # pipeline, and the reader is then left as it is left by any other interrupt.
            Wait-KrEntryAnswered
            # An answer it had handed to its writer before then is already on its way, and no hold
            # reaches it, so what is in the terminal's input now is taken out before the editor
            # asks.
            Clear-KrStaleReplies
        }
        $line = [Microsoft.PowerShell.PSConsoleReadLine]::ReadLine(
            $Host.Runspace, $ExecutionContext, $script:State.LastStatus)
        # This editor ends an interrupted read the same way it ends an accepted empty one, so what
        # separates them is the operation the person's key ran.
        $accepted = ($null -ne $line) -and -not $script:State.Cancelled
        $line
    } finally {
        $script:State.InsideReader--
        $script:State.Reading = $false
        if ($script:Kr.Registered) {
            if ($accepted) {
                # The accepted line is reported from inside the fence, before the leave that
                # invalidates it.
                Send-KrCommandAccepted
                Send-KrEditorLeave 'command_accepted'
                if (-not $nested) { Start-KrLine $line }
            } else {
                Send-KrEditorLeave 'cancellation'
            }
        }
        $script:Kr.Hinted = $false
    }
}

# ---- the line the root shell runs ----------------------------------------------------------------

# Whether the reader about to read is one a running line opened itself.
function Test-KrNestedPrompt {
    $level = $ExecutionContext.SessionState.PSVariable.GetValue('NestedPromptLevel')
    ($level -is [int]) -and $level -gt 0
}

# The directory a native command starts in: the file system location, which is not `$PWD` when the
# current location belongs to another provider.
function Get-KrFileSystemDirectory {
    try { $ExecutionContext.SessionState.Path.CurrentFileSystemLocation.ProviderPath } catch { '' }
}

# The first of what the session holds in `$Error`, without adding a record of its own.
function Get-KrFirstError {
    # The session's own list: this module's scope reads an empty one of its own.
    $errors = $global:Error
    if ($errors -is [System.Collections.IList] -and $errors.Count -gt 0) { return $errors[0] }
    $null
}

# Puts the capability in the environment of this line's commands, or takes whatever is there out.
#
# A variable is removed with a null that is a null string: the shell passes a plain `$null` on as
# an empty string, which on Unix leaves the variable there with no value. Neither way adds an
# `$Error` record, which removing it as a variable of the `Env:` drive would when it is absent.
function Set-KrToken {
    param($Token)
    $value = if ([string]::IsNullOrEmpty($Token)) { [NullString]::Value } else { [string]$Token }
    [Environment]::SetEnvironmentVariable('KR_DETACH_TOKEN', $value)
}

# The line the person accepted is about to run. It is reported to the worker, which answers with the
# capability minted for it, and that is exported for the commands of this line and no other. The
# next prompt reads it back out, whether the bridge is still there or not.
function Start-KrLine {
    param([string]$Text)
    $line = $script:Line
    if (-not $script:Kr.Registered -or [string]::IsNullOrWhiteSpace($Text)) { return }
    Update-KrRevisions $script:State
    $line.Running = $true
    $line.Text = $Text
    $line.Cwd = Get-KrFileSystemDirectory
    $line.CwdRevision = [uint64]$script:State.CwdRevision
    $line.PromptGeneration = [uint64]$script:State.PromptGeneration
    $line.StartedMs = Get-KrNowMs
    $line.StartedTick = Get-KrTickMs
    $line.Asked = $false
    $line.Called = $false
    $line.Active = $false
    $line.Route = $null
    $line.RouteRead = $false
    $line.RouteWords = $null
    Send-KrCommandBlock $line $null $null
    # A capability an earlier line left, or one the environment held, is not this line's.
    $token = Get-KrLineToken
    Set-KrToken $token
    # What `$Error` holds once the work above is done is the baseline an error of the line's own is
    # told from.
    $line.ErrorFirst = Get-KrFirstError
}

# The status the line that has just run leaves.
#
# `$LastStatus` is the editor's own `$?`, read first. A line a lookup handler substituted a script
# block for sets `$?` from errors rather than from the program, so the program's exit code is what
# it left. Otherwise `$?` decides success, and a failure reads the exit code only when the line's
# own native command is what failed: nothing was added to `$Error`, or what was added is the
# native command's own exit exception.
function Get-KrLineStatus {
    param([bool]$LastStatus)
    $line = $script:Line
    if (-not $line.Running) { return $null }
    # A block the lookup handler substituted starts by taking its substitution. One still there when
    # the line is over never ran: a handler of the person's set after this module's chose another
    # command once it had called this module's.
    if ($null -ne $script:Hooks.Substitution) {
        $script:Hooks.Substitution = $null
        $line.Called = $false
    }
    $variables = $ExecutionContext.SessionState.PSVariable
    $code = $variables.GetValue('LASTEXITCODE')
    if ($line.Called -and $code -is [int]) { return [uint64]([int64]$code -band 4294967295L) }
    if ($LastStatus) { return [uint64]0 }
    if ($code -is [int] -and $code -ne 0) {
        $first = Get-KrFirstError
        $own = [object]::ReferenceEquals($first, $line.ErrorFirst)
        $exit = ($null -ne $first) -and ($first.Exception -is [System.Management.Automation.NativeCommandExitException]) -and
                ($first.Exception.ExitCode -eq $code)
        if ($own -or $exit) { return [uint64]([int64]$code -band 4294967295L) }
    }
    [uint64]1
}

# The line has finished: its block is reported with the status it left, and the capability goes.
function Complete-KrLine {
    param($Status)
    $line = $script:Line
    if (-not $line.Running) { return }
    $line.Running = $false
    Set-KrToken $null
    if ($script:Kr.Registered) {
        $duration = [uint64]((Get-KrTickMs) - $line.StartedTick)
        Send-KrCommandBlock $line $Status $duration
    }
}

# The one command a line is, as the module may ask the worker about it: the name of a single
# command, as the line was typed, or nothing.
#
# The line has to be exactly one statement, a pipeline of one command, with no other command
# anywhere in it (a script block, a subexpression and a nested pipeline all hide one), not run in
# the background and without a redirection or `--%`, which lose the byte stream a native command is
# given. The name has to be a constant: a variable's value is not what the person typed.
function Get-KrRouteParts {
    param([string]$Text)
    $language = [System.Management.Automation.Language.Parser]
    $tokens = $null
    $problems = $null
    $tree = $language::ParseInput($Text, [ref]$tokens, [ref]$problems)
    if ($problems.Count -ne 0) { return $null }
    $block = $tree.EndBlock
    if ($null -eq $block -or $null -ne $tree.BeginBlock -or $null -ne $tree.ProcessBlock -or
        $null -ne $tree.DynamicParamBlock -or $null -ne $tree.ParamBlock -or $block.Statements.Count -ne 1) {
        return $null
    }
    $statement = $block.Statements[0]
    if ($statement -isnot [System.Management.Automation.Language.PipelineAst]) { return $null }
    if ($statement.Background -or $statement.PipelineElements.Count -ne 1) { return $null }
    $command = $statement.PipelineElements[0]
    if ($command -isnot [System.Management.Automation.Language.CommandAst]) { return $null }
    $commands = $tree.FindAll({ param($node) $node -is [System.Management.Automation.Language.CommandAst] }, $true)
    if (@($commands).Count -ne 1) { return $null }
    if ($command.Redirections.Count -ne 0) { return $null }
    if ($command.InvocationOperator -eq [System.Management.Automation.Language.TokenKind]::Dot) { return $null }
    foreach ($token in $tokens) {
        if ($token.Text -eq '--%') { return $null }
    }
    $first = $command.CommandElements[0]
    if ($first -isnot [System.Management.Automation.Language.StringConstantExpressionAst]) { return $null }
    @{ Name = $first.Value; Words = (Get-KrConstantWords @($command.CommandElements | Select-Object -Skip 1)) }
}

function Get-KrRouteName {
    param([string]$Text)
    $parts = Get-KrRouteParts $Text
    if ($null -eq $parts) { return $null }
    $parts.Name
}

# The words a native command would be given, when every one of them is a constant the person typed
# and the shell passes on exactly as it is written; nothing at all when one is not.
#
# A word that is a variable, an expansion, a list, a subexpression or anything else the shell works
# out is not what was typed. A bareword that the shell would expand (a pattern, a leading tilde, an
# escape) is not either, and a parameter that is given a value the shell splits in two is passed as
# two words rather than the one it is written as. The route is for the line whose vector is plain.
function Get-KrConstantWords {
    param([object[]]$Elements)
    $words = [System.Collections.Generic.List[string]]::new()
    foreach ($element in $Elements) {
        if ($element -is [System.Management.Automation.Language.StringConstantExpressionAst]) {
            if ($element.StringConstantType -eq [System.Management.Automation.Language.StringConstantType]::BareWord) {
                $text = $element.Extent.Text
                if ($text -ne $element.Value -or $text -match '[*?\[`~{}@]' ) { return $null }
            }
            $words.Add($element.Value)
        } elseif ($element -is [System.Management.Automation.Language.CommandParameterAst]) {
            $text = $element.Extent.Text
            if ($text.EndsWith(':')) { return $null }
            if ($null -ne $element.Argument) {
                $argument = $element.Argument
                if ($argument -isnot [System.Management.Automation.Language.StringConstantExpressionAst] -or
                    $argument.StringConstantType -ne [System.Management.Automation.Language.StringConstantType]::BareWord -or
                    $argument.Extent.Text -ne $argument.Value -or $text -match '\s|[`$]') {
                    return $null
                }
            }
            $words.Add($text)
        } elseif ($element -is [System.Management.Automation.Language.ConstantExpressionAst] -and
                  $element.Extent.Text -match '^(0|[1-9][0-9]*)$') {
            $words.Add($element.Extent.Text)
        } else {
            return $null
        }
    }
    , $words.ToArray()
}

# Whether the entry points may speak for the line that is running now, and the name of the one
# command it is.
function Get-KrRoute {
    $line = $script:Line
    if (-not $script:Kr.Registered -or -not $line.Running) { return $null }
    # A prompt a running line opened is not the line the worker was told of.
    if (Test-KrNestedPrompt) { return $null }
    Read-KrAnswers
    if ($script:Kr.Owed -ne 0) { return $null }
    if (-not $line.RouteRead) {
        $line.RouteRead = $true
        $parts = try { Get-KrRouteParts $line.Text } catch { $null }
        $line.Route = if ($null -ne $parts) { $parts.Name } else { $null }
        # The comma keeps a vector of one word, or of none, an array when it is assigned.
        $line.RouteWords = if ($null -ne $parts -and $null -ne $parts.Words) { , $parts.Words } else { $null }
    }
    $line.Route
}

# Whether `$Origin` is the one the entry points act at, which is a command typed at the prompt.
function Test-KrRunspaceOrigin {
    param($Origin)
    ($null -ne $Origin) -and ("$Origin" -ceq 'Runspace')
}

# Whether a name can be asked about: a bare command name, never a path or a drive.
function Test-KrCommandName {
    param($Name)
    ($Name -is [string]) -and $Name.Length -gt 0 -and
        $Name.IndexOfAny([char[]]@('/', '\', ':', [char]0)) -lt 0
}

function Test-KalaReachCommand {
    <#
    .SYNOPSIS
    Whether the command being looked up is one the module may ask the worker about.

    .DESCRIPTION
    True only for a command typed at the prompt, alone on the line that is running, whose name is
    the one given. The lookup handler substitutes a script block for a command only when this is
    true, because a substituted block changes `$?` and carries text rather than bytes.
    #>
    [CmdletBinding()]
    param($Origin, $Name)
    try {
        if (-not (Test-KrRunspaceOrigin $Origin)) { return $false }
        if (-not (Test-KrCommandName $Name)) { return $false }
        $route = Get-KrRoute
        if ($null -eq $route) { return $false }
        return [string]::Equals($route, $Name, [System.StringComparison]::OrdinalIgnoreCase)
    } catch {
        return $false
    }
}

# The environment the answer adds to the one command's own: names without `=` or NUL, each once.
function Get-KrLaunchEnvironmentOf {
    param($Entries)
    $comparer = if ($IsWindows) { [System.StringComparer]::OrdinalIgnoreCase } else { [System.StringComparer]::Ordinal }
    $named = [System.Collections.Generic.Dictionary[string, string]]::new($comparer)
    foreach ($entry in @($Entries)) {
        if ($entry -isnot [hashtable]) { return $null }
        $name = $entry['name']
        $value = $entry['value']
        if ($name -isnot [string] -or $value -isnot [string] -or $name.Length -eq 0 -or
            $name.Contains('=') -or $name.Contains([char]0) -or $value.Contains([char]0)) {
            return $null
        }
        if ($named.ContainsKey($name)) { return $null }
        $named[$name] = $value
    }
    , $named
}

# What the answer runs the command as: the launcher, its vector and the variables it adds, or
# nothing, which is the command as it was typed. The launcher is an absolute path to a program that
# exists, and the vector keeps the command name the person typed.
function Get-KrLaunch {
    param([string]$Name, [string]$Executable, $Answer)
    if ($null -eq $Answer) { return $null }
    $backend = $Answer['backend']
    if ($backend -isnot [hashtable]) { return $null }
    $launcher = $backend['launcher']
    if ($launcher -isnot [string] -or $launcher.Length -eq 0 -or $launcher.Contains([char]0)) { return $null }
    if (-not [System.IO.Path]::IsPathFullyQualified($launcher)) { return $null }
    if (-not [System.IO.File]::Exists($launcher)) { return $null }
    if ($IsWindows) {
        if (-not $launcher.EndsWith('.exe', [System.StringComparison]::OrdinalIgnoreCase)) { return $null }
    } else {
        $mode = try { [int][System.IO.File]::GetUnixFileMode($launcher) } catch { 0 }
        if (($mode -band 73) -eq 0) { return $null }
    }
    $vector = $Answer['arguments']
    if ($vector -isnot [object[]] -or $vector.Count -eq 0) { return $null }
    foreach ($word in $vector) {
        if ($word -isnot [string] -or $word.Contains([char]0)) { return $null }
    }
    # The integration adds flags; it never renames the command the person typed.
    if (-not [string]::Equals([string]$vector[0], $Name, [System.StringComparison]::Ordinal)) { return $null }
    $environment = Get-KrLaunchEnvironmentOf $backend['environment']
    if ($null -eq $environment) { return $null }
    [pscustomobject]@{
        Launcher    = $launcher
        Arguments   = [string[]](@('launch', '--', $Executable) + @($vector))
        Environment = $environment
    }
}

function Resolve-KalaReachCommand {
    <#
    .SYNOPSIS
    Asks the worker what the command being started resolves to, and answers what to run.

    .DESCRIPTION
    Returns nothing when the command runs as typed, and otherwise the launcher, its argument vector
    and the variables to add to the one child's environment. Nothing here changes the line: a
    refusal, a bypass, a failure, the deadline and every check that does not hold all return
    nothing, and the caller runs the command as it was typed.
    #>
    [CmdletBinding()]
    param($Origin, $Name, $Arguments, $Executable)
    $line = $script:Line
    if ($line.Active) { return $null }
    $line.Active = $true
    try {
        if (-not (Test-KalaReachCommand -Origin $Origin -Name $Name)) { return $null }
        # From here the lookup handler's script block is what runs this line, whatever the answer.
        $line.Called = $true
        if ($line.Asked) { return $null }
        if ($Executable -isnot [string] -or -not [System.IO.Path]::IsPathFullyQualified($Executable)) { return $null }
        # The route never integrates a shim: on Windows a command that resolves to a script is run
        # by the shell as typed.
        if ($IsWindows -and -not ($Executable.EndsWith('.exe', [System.StringComparison]::OrdinalIgnoreCase) -or
                $Executable.EndsWith('.com', [System.StringComparison]::OrdinalIgnoreCase))) {
            return $null
        }
        $words = [System.Collections.Generic.List[string]]::new()
        $words.Add([string]$Name)
        foreach ($argument in @($Arguments)) {
            if ($argument -isnot [string]) { return $null }
            $words.Add($argument)
        }
        $line.Asked = $true
        Update-KrRevisions $script:State
        $answer = Invoke-KrAskResolve $words.ToArray() $Executable (Get-KrFileSystemDirectory) `
            ([uint64]$script:State.CwdRevision) ([uint64]$script:State.PromptGeneration)
        Get-KrLaunch ([string]$Name) $Executable $answer
    } catch {
        Write-KrTrace "resolve failed: $($_.Exception.GetType().FullName)"
        $null
    } finally {
        $line.Active = $false
    }
}

# ---- the command-lookup handler ---------------------------------------------------------------------

# The block that runs one integrated command, or nothing when the command is to run as it was typed.
#
# What decides is the line and what the engine found for it: the line is one command whose words are
# plain constants, the command the engine found, once the person's own handler has had its say, is a
# program, and the worker answers with a launch. Anything else is left to the engine untouched, which
# is what keeps an alias, a function or a script of that name winning as it always has, and the status
# a command leaves exactly the one it left.
function Get-KrLookupSubstitute {
    param([string]$Name, $found)
    if (-not (Test-KrCommandName $Name)) { return $null }
    $route = Get-KrRoute
    if ($null -eq $route -or -not [string]::Equals($route, $Name, [System.StringComparison]::OrdinalIgnoreCase)) { return $null }
    $line = $script:Line
    if ($null -eq $line.RouteWords) { return $null }
    [string[]]$words = @($line.RouteWords)
    $program = "$($found.Source)"
    $launch = Resolve-KalaReachCommand -Origin 'Runspace' -Name $Name -Arguments $words -Executable $program
    if ($null -eq $launch) {
        # Nothing was substituted, so the engine runs the command and its status is the command's.
        $line.Called = $false
        return $null
    }
    $script:Hooks.Substitution = @{ Program = $program; Words = $words; Launch = $launch }
    {
        $substitution = $script:Hooks.Substitution
        $script:Hooks.Substitution = $null
        $words = $substitution.Words
        $started = $true
        $saved = @{}
        foreach ($variable in $substitution.Launch.Environment.Keys) {
            $saved[$variable] = [System.Environment]::GetEnvironmentVariable($variable)
            [System.Environment]::SetEnvironmentVariable($variable, $substitution.Launch.Environment[$variable])
        }
        try {
            & $substitution.Launch.Launcher @($substitution.Launch.Arguments)
        } catch [System.Management.Automation.NativeCommandExitException] {
            # The launcher ran and the program failed: that is the program's failure, once.
            throw
        } catch {
            # The launcher could not be started, so nothing ran.
            $started = $false
        } finally {
            foreach ($variable in $saved.Keys) {
                $before = if ($null -eq $saved[$variable]) { [NullString]::Value } else { $saved[$variable] }
                [System.Environment]::SetEnvironmentVariable($variable, $before)
            }
        }
        if (-not $started) { & $substitution.Program @words }
    }
}

# The cmdlet that puts a failed status back, found once.
$script:WriteError = Get-Command -Name 'Microsoft.PowerShell.Utility\Write-Error' -CommandType Cmdlet

# The handler the engine calls once it has found a command. The person's own handler, if there was
# one, runs first and what it makes of the command stands; this one acts only on a program that is
# still what the command is, typed at the prompt, and never changes what it does not substitute. It
# is the one place the module decides, so the person's handler is asked once about each command.
$script:LookupHandler = {
    param($CommandName, $EventArgs)
    $kept = $?
    # A lookup this module makes itself is not one the person's handler is asked about again.
    if ($script:Hooks.LookupBusy) { return }
    try {
        $prior = $script:Hooks.LookupPrior
        if ($null -ne $prior) { $prior.Invoke($CommandName, $EventArgs) }
        if (-not $script:Hooks.LookupLive) { return }
        if ($EventArgs.StopSearch -or $null -ne $EventArgs.CommandScriptBlock) { return }
        $found = $EventArgs.Command
        if ($null -eq $found -or $found.CommandType -ne [System.Management.Automation.CommandTypes]::Application) { return }
        if (-not $script:Line.Running -or "$($EventArgs.CommandOrigin)" -cne 'Runspace') { return }
        $script:Hooks.LookupBusy = $true
        try {
            $block = Get-KrLookupSubstitute ([string]$CommandName) $found
            if ($null -ne $block) {
                $EventArgs.CommandScriptBlock = $block
            }
        } catch {
            Write-KrTrace "lookup failed: $($_.Exception.GetType().FullName)"
        }
    } finally {
        # What this handler ran must not have changed the status the person's line reads, whichever
        # way it ends. The last statement puts it back, with the cmdlet as it was found when this
        # module loaded, so that putting it back is not a lookup of a name that the person's handler
        # or a function of theirs could answer.
        $script:Hooks.LookupBusy = $false
        if (-not $kept) { & $script:WriteError 'kalareach' -ErrorAction Ignore }
    }
}

# Puts the handler in front of whatever handler the engine holds, remembering that one to call first.
# Done once, when the hooks go live. A handler the person sets after that is theirs and stays where
# they put it: it is not taken out or put behind this one again, because a handler that calls the one
# it replaced would then be called by the one it is behind, for ever. If theirs calls this module's,
# this module's still answers; if it does not, the commands it would have asked about run as typed,
# and the trace says so.
function Install-KrLookupHandler {
    $current = $ExecutionContext.InvokeCommand.PostCommandLookupAction
    if ($null -ne $script:Hooks.LookupInstalled) {
        if (-not [object]::ReferenceEquals($current, $script:Hooks.LookupInstalled)) {
            Write-KrTrace 'the lookup handler was replaced by the person''s own; commands run as typed unless it calls this one'
        }
        # Hooks that go live again after a removal that could not take the handler out answer in it.
        $script:Hooks.LookupLive = $true
        return
    }
    $script:Hooks.LookupPrior = $current
    $ExecutionContext.InvokeCommand.PostCommandLookupAction = $script:LookupHandler
    $script:Hooks.LookupInstalled = $ExecutionContext.InvokeCommand.PostCommandLookupAction
    $script:Hooks.LookupLive = $true
    Write-KrTrace ("lookup handler installed in front of " + $(if ($null -eq $current) { 'nothing' } else { 'the person''s own' }))
}

# Takes the handler off, and puts back the person's own only if this module's is still the one the
# engine holds. When a handler of the person's that was set after this module's holds the engine, it
# may call this module's, and this module's then goes on calling the handler that was in front of it
# and does nothing else, so that the person's chain is as it was before the hooks went in.
function Remove-KrLookupHandler {
    if ($null -eq $script:Hooks.LookupInstalled) { return }
    $script:Hooks.LookupLive = $false
    if ([object]::ReferenceEquals($ExecutionContext.InvokeCommand.PostCommandLookupAction, $script:Hooks.LookupInstalled)) {
        $ExecutionContext.InvokeCommand.PostCommandLookupAction = $script:Hooks.LookupPrior
        $script:Hooks.LookupInstalled = $null
        $script:Hooks.LookupPrior = $null
    }
}

function Invoke-KalaReachService {
    <#
    .SYNOPSIS
    Reads the mailbox and answers what is in it, on the reader's own thread.
    #>
    [CmdletBinding()]
    param()

    # The reader's own thread and no other. The host decides where it delivers this signal, and
    # the editor's state belongs to the thread that is reading: touching it from anywhere else
    # would be reaching into a reader that is running.
    if ($script:State.ReaderThreadId -eq 0 -or
        [System.Threading.Thread]::CurrentThread.ManagedThreadId -ne $script:State.ReaderThreadId) {
        return
    }
    try {
        if (-not $script:Kr.Registered) { return }
        if ($script:State.InsideReader -le 0) { return }
        # What the person typed is theirs and goes first: nothing of the worker's is answered
        # while the editor still has keys of its own to act on.
        if ((Get-KrQueuedKeys) -gt 0) { return }
        if (-not $script:State.IdleReported) {
            # The reader has nothing left to read, which is one of the three points a worker
            # retries a withheld fence at.
            $script:State.IdleReported = $true
            Send-KrReaderIdle
        }
        Invoke-KrService
    } catch {
        # The reader is never left without its signal because one answer went wrong.
        Write-KrTrace "service failed: $($_.Exception.GetType().FullName): $($_.Exception.Message)"
    }
}

# Runs one of the editor's own operations by name, as the editor runs it for the key.
#
# The editor ends the shell from an empty prompt by throwing its exit exception out of the
# operation. It handles that itself for an operation it runs, and reports it as a failed handler
# when a script block ran the operation, which leaves the person's Ctrl+d doing nothing once this
# module is in front of it. The exception is recognised here and the shell is ended the way the
# editor documents a handler ending it: the line is replaced by `exit` and accepted.
function Invoke-KrEditorOperation {
    param([string]$Name, $Key, $Argument)
    $type = [Microsoft.PowerShell.PSConsoleReadLine]
    $method = $type.GetMethod($Name, [type[]]@([System.Nullable[System.ConsoleKeyInfo]], [object]))
    if ($null -eq $method) { return }
    try {
        $method.Invoke($null, @($Key, $Argument)) | Out-Null
    } catch {
        $ends = $false
        for ($inner = $_.Exception; $null -ne $inner; $inner = $inner.InnerException) {
            if ($inner.GetType().FullName -eq 'Microsoft.PowerShell.ExitException') { $ends = $true; break }
        }
        if (-not $ends) { throw }
        $type::RevertLine()
        $type::Insert('exit')
        $type::AcceptLine()
    }
}

function Invoke-KalaReachPending {
    <#
    .SYNOPSIS
    Runs one of the editor's own operations with the state it waits in recorded.
    #>
    [CmdletBinding()]
    param([string]$Function, [string]$Pending, $Key, $Argument)

    # The reader is between operations here, which is where its own queue is read. Whatever
    # happens there, the key the person pressed still does what the editor says it does.
    # The editor is reading, which is what makes its buffer this reader's own.
    $script:State.Reading = $true
    if (-not [string]::IsNullOrEmpty($Pending)) { $script:Pending[$Pending]++ }
    $script:State.IdleReported = $false
    # The sequence that invoked this operation is what the reader is in the middle of, and it is
    # the person's own: anything the worker asks for waits behind it.
    $previousKeys = $script:State.InvokingKeys
    if ($null -ne $Key -and $Key.KeyChar -ne [char]0) {
        $script:State.InvokingKeys = [byte[]]@([byte]([int]$Key.KeyChar -band 0xFF))
    } else {
        $script:State.InvokingKeys = [byte[]]@([byte]0x1b)
    }
    try {
        Invoke-KrEditorOperation $Function $Key $Argument
    } finally {
        if (-not [string]::IsNullOrEmpty($Pending)) { $script:Pending[$Pending]-- }
        $script:State.InvokingKeys = $previousKeys
        $script:State.IdleReported = $false
        # The person's key has run and the reader is between operations, which is where its own
        # queue is read. Nothing of the worker's is answered while a key of theirs is still
        # waiting to run: what it would be told, and what it would install, is not what the
        # reader is about to have.
        if ($script:Cancelling -contains $Function) { $script:State.Cancelled = $true }
        try { Invoke-KalaReachService } catch {
            Write-KrTrace "the key boundary did not read the mailbox: $($_.Exception.Message)"
        }
    }
}

function Invoke-KalaReachReply {
    <#
    .SYNOPSIS
    Drops the host's answer to a terminal query, which the editor has begun to take as keys.
    #>
    [CmdletBinding()]
    param($Key)

    # The editor is reading, which is what makes its buffer this reader's own.
    $script:State.Reading = $true
    $script:State.IdleReported = $false
    # The answer is the host's and not a key of the person's.
    $previousKeys = $script:State.InvokingKeys
    $script:State.InvokingKeys = [byte[]]::new(0)
    try {
        $null = Skip-KrReply ([char]$Key.KeyChar)
    } finally {
        $script:State.InvokingKeys = $previousKeys
        $script:State.IdleReported = $false
        # The answer is gone and the reader is between operations again, which is where it reports
        # itself idle and reads the mailbox, so a fence the answer withheld is asked for again.
        try { Invoke-KalaReachService } catch {
            Write-KrTrace "the end of a host answer did not read the mailbox: $($_.Exception.Message)"
        }
    }
}

function Invoke-KalaReachStart {
    <#
    .SYNOPSIS
    The editor has started its read: the key the module queued for itself has reached it.
    #>
    [CmdletBinding()]
    param()

    # The editor has asked where the cursor is and read the reply, and it is reading, which is what
    # makes its buffer this reader's own. This is the first point the reader reports itself idle at,
    # and the worker asks for a fence again.
    $script:State.Reading = $true
    $script:State.IdleReported = $false
    try { Invoke-KalaReachService } catch {
        Write-KrTrace "the start of a read did not read the mailbox: $($_.Exception.Message)"
    }
}

function Invoke-KalaReachGesture {
    <#
    .SYNOPSIS
    The end-of-file decision, taken with the actual reader context.
    #>
    [CmdletBinding()]
    param($Key, $Argument)

    # The editor is reading, which is what makes its buffer this reader's own.
    $script:State.Reading = $true
    # What stood on this key is read before the decision, because the decision can move the gesture
    # to another key and take that key's binding with it. The press is this key's whatever happens
    # next.
    $before = $script:Hooks.GestureBefore
    # The mailbox is read first: the fence this decision rests on is the one the worker last
    # published, and a frame already on the endpoint belongs before this key. Whatever happens
    # there, the key the person pressed still does what the editor says it does.
    try { Invoke-KrService } catch {
        Write-KrTrace "the gesture did not read the mailbox: $($_.Exception.Message)"
    }

    $byte = 0
    if ($null -ne $Key -and $Key.KeyChar -ne [char]0) { $byte = [int]$Key.KeyChar }
    $script:State.InvokingKeys = [byte[]]@([byte]($byte -band 0xFF))
    $decision = Invoke-KrPreEof $byte 'terminal'
    if ($decision -eq 'consume') { return }

    # Outside the detach condition the previous function or script block runs. A key that had
    # nothing bound to it does what this editor does with an unbound key: the character it carries
    # goes into the line, and a key that carries none does nothing. The end-of-file key is no
    # different, so where the editor binds none, as its Windows mode does not, this key is not one
    # that ends the shell.
    if ($null -eq $before) {
        if ($null -ne $Key -and $Key.KeyChar -ne [char]0) {
            try {
                Invoke-KrEditorOperation 'SelfInsert' $Key $Argument
            } catch { }
        }
        return
    }
    if ($before -is [scriptblock]) {
        & $before $Key $Argument
        return
    }
    Invoke-KrEditorOperation ([string]$before) $Key $Argument
}

function Test-KalaReachBridge {
    <#
    .SYNOPSIS
    Whether this shell registered as a managed root shell.
    #>
    [CmdletBinding()]
    param()
    $script:Kr.Registered
}

function Write-KalaReachLoss {
    <#
    .SYNOPSIS
    Reports that the ground the integration stood on has gone.
    #>
    [CmdletBinding()]
    param(
        [ValidateSet('post_startup_failure', 'semantic_hook_loss', 'bridge_disconnected',
                     'unqualified_root_replacement')]
        [string]$Loss = 'semantic_hook_loss',
        [string]$Detail = ''
    )
    Send-KrIntegrationLost $Loss $Detail
}

# ---- publishing the qualification ------------------------------------------------------------------

function Get-KrCacheRoot {
    if ($env:KR_SHELL_PREFIX) { return $env:KR_SHELL_PREFIX }
    if ($IsWindows) {
        # Where the host looks for packages on Windows, beside its state under the local
        # application data folder: HOME is not set there.
        if ([string]::IsNullOrEmpty($env:LOCALAPPDATA)) {
            throw 'kalareach: the local application data folder is not set, so there is nowhere to publish the package'
        }
        return (Join-Path (Join-Path $env:LOCALAPPDATA 'KalaReach') 'shells')
    }
    if ($IsMacOS) { return (Join-Path $HOME 'Library/Caches/kalareach/shells') }
    if ($env:XDG_CACHE_HOME) { return (Join-Path $env:XDG_CACHE_HOME 'kalareach/shells') }
    Join-Path $HOME '.cache/kalareach/shells'
}

function Get-KrFileDigest {
    param([string]$Path)
    (Get-FileHash -Path $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

# What the recorded executable needs in its environment to start at all.
function Get-KrLaunchEnvironment {
    $environment = [ordered]@{}
    foreach ($name in @('DOTNET_ROOT', "DOTNET_ROOT_$($env:PROCESSOR_ARCHITECTURE)", 'DOTNET_ROOT_ARM64', 'DOTNET_ROOT_X64')) {
        if ([string]::IsNullOrEmpty($name)) { continue }
        $value = [Environment]::GetEnvironmentVariable($name)
        if (-not [string]::IsNullOrEmpty($value) -and -not $environment.Contains($name)) {
            $environment[$name] = $value
        }
    }
    $environment
}

function Test-KrHostCanBeStarted {
    <#
    .SYNOPSIS
    Whether the host this process is can be named in a package, or why it cannot.

    .DESCRIPTION
    A package names the host it qualified by an absolute path to a program called pwsh, which a
    session then starts by that path and by no search. A Microsoft Store build is installed under
    WindowsApps, whose programs this account does not start by their path, so a package cannot be
    made for one.
    #>
    param([string]$Executable)
    if ([string]::IsNullOrEmpty($Executable) -or -not [System.IO.Path]::IsPathFullyQualified($Executable)) {
        return @{ Reason = 'powershell_host_unnamed'; Detail = 'this PowerShell does not say where its program is, so a package cannot name it' }
    }
    $leaf = [System.IO.Path]::GetFileName($Executable)
    if (-not ($leaf -ieq 'pwsh' -or $leaf -ieq 'pwsh.exe')) {
        return @{ Reason = 'powershell_host_not_pwsh'; Detail = "$Executable is not a program called pwsh, which is the only PowerShell a package names" }
    }
    if ($IsWindows -and $Executable.IndexOf('\WindowsApps\', [System.StringComparison]::OrdinalIgnoreCase) -ge 0) {
        return @{
            Reason = 'powershell_store_build'
            Detail = "$Executable is a Microsoft Store build of PowerShell, installed under WindowsApps, whose programs this account does not start by their path; install PowerShell from its MSI package or its zip archive, or create sessions with --shell-mode native_compat"
        }
    }
    if (-not (Test-Path -LiteralPath $Executable -PathType Leaf)) {
        return @{ Reason = 'powershell_host_missing'; Detail = "$Executable is not a file" }
    }
    $null
}

function Publish-KalaReachQualification {
    <#
    .SYNOPSIS
    Qualifies this host's PowerShell and PSReadLine against the package and records what it found.

    .DESCRIPTION
    This package builds no shell, so there is nothing to compile and nothing to install into the
    shell's own tree. What it publishes instead is the qualification: the editor it binds into, the
    versions it was qualified against, and a digest of the module and the manifest that were
    qualified, so the same inputs name the same package and a rebuilt module is a different one.

    Run it again after PowerShell or PSReadLine is updated: a package is the editor and the host it
    qualified, and a session declines any other. A package is published for the account that runs
    this, under its own cache, and an elevated session reads the elevated account's package as it
    reads that account's profile.
    #>
    [CmdletBinding()]
    param([string]$Prefix)

    $packageRoot = Split-Path -Parent $script:ModuleRoot
    $manifestPath = Join-Path $packageRoot 'manifest.json'
    $manifest = Get-Content -Raw -Path $manifestPath | ConvertFrom-Json

    $qualified = Test-KrQualifiedEditor
    if (-not $qualified.Ok) {
        throw "kalareach: $($qualified.Reason): $($qualified.Detail)"
    }
    # This package builds no shell and holds no program: the shell a session starts is the host
    # this qualification ran in, named by its absolute path in the record, and the package's own
    # files (the module, the startup entry, the record) are inside the package. What a start adds
    # to the host's environment is the launch block below. A host a package cannot name is refused
    # before anything is written, so a refusal leaves nothing behind.
    $qualifiedHost = Get-KrQualifiedHost
    $unstartable = Test-KrHostCanBeStarted $qualifiedHost.executable
    if ($null -ne $unstartable) {
        throw "kalareach: $($unstartable.Reason): $($unstartable.Detail)"
    }
    $launchEnvironment = Get-KrLaunchEnvironment
    $identityInfo = Get-KrPackageIdentity
    $psrl = Get-KrPSReadLineVersion

    $inputs = [System.Collections.Generic.List[string]]::new()
    $inputs.Add('kr-shell-package/1')
    $inputs.Add("shell=$($manifest.shell)")
    $inputs.Add("manifest=$(Get-KrFileDigest $manifestPath)")
    foreach ($file in (Get-ChildItem -Path $script:ModuleRoot -File | Sort-Object Name)) {
        $inputs.Add("module=$(Get-KrFileDigest $file.FullName) $($file.Name)")
    }
    $startupSource = Join-Path $packageRoot $manifest.startup.file
    $inputs.Add("startup=$(Get-KrFileDigest $startupSource) $($manifest.startup.file)")
    $inputs.Add("powershell=$($PSVersionTable.PSVersion)")
    $inputs.Add("psreadline=$psrl")
    $inputs.Add("executable=$($identityInfo.executable)")

    $blob = [System.Text.Encoding]::UTF8.GetBytes(($inputs -join "`n") + "`n")
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try { $digest = ($sha.ComputeHash($blob) | ForEach-Object { $_.ToString('x2') }) -join '' }
    finally { $sha.Dispose() }
    $identity = $digest.Substring(0, 16)

    if ([string]::IsNullOrEmpty($Prefix)) { $Prefix = Get-KrCacheRoot }
    $destination = Join-Path (Join-Path $Prefix $manifest.shell) $identity
    if (Test-Path $destination) { Remove-Item -Recurse -Force $destination }
    # The module goes where a module path can find it by name, so the marked profile block needs
    # no path of its own and the person's own module path is added to rather than replaced.
    $modules = Join-Path (Join-Path $destination 'modules') 'KalaReach.ShellBridge'
    New-Item -ItemType Directory -Force -Path $modules | Out-Null
    New-Item -ItemType Directory -Force -Path (Join-Path $destination 'startup') | Out-Null
    Copy-Item -Path (Join-Path $script:ModuleRoot '*') -Destination $modules -Recurse -Force
    Copy-Item -Path $startupSource -Destination (Join-Path $destination 'startup') -Force

    $record = [ordered]@{
        identity      = $identity
        shell         = [ordered]@{
            kind                = $manifest.shell
            executable          = $qualifiedHost.executable
            upstream_version    = $identityInfo.upstream_version
            editor_abi          = $identityInfo.editor_abi
            integration_version = $identityInfo.integration_version
            patches             = @()
            modules             = @(
                [ordered]@{ name = 'KalaReach.ShellBridge'
                            search_path = (Join-Path $destination 'modules')
                            editor_abi = $identityInfo.editor_abi }
            )
        }
        abi           = [ordered]@{
            mailbox         = $manifest.mailbox_mechanism
            pre_eof         = $manifest.pre_eof_mechanism
            fence_proof     = 'atomic_reader_state'
            cancellation    = 'non_destructive_key_wait'
            launch_delivery = 'reader_mailbox'
        }
        build         = [ordered]@{
            upstream       = [ordered]@{
                archive = ''
                url     = $manifest.upstream.url
                sha256  = ''
            }
            configure      = @()
            cflags         = @()
            inputs_sha256  = $digest
            toolchain      = "powershell $($PSVersionTable.PSVersion); psreadline $psrl"
            upstream_tests = 'not run: this package builds no shell'
        }
        startup_entry = [ordered]@{
            file       = $manifest.startup.file
            target     = $manifest.startup.target
            marker     = $manifest.startup.marker
            end_marker = $manifest.startup.end_marker
        }
        # How a host starts the shell, as the pinned manifest declares it, for each startup mode.
        flags         = [ordered]@{
            interactive = @($manifest.flags.interactive)
            login       = @($manifest.flags.login)
        }
        # What this package was qualified against, which is the person's own host and editor. It
        # is recorded here rather than among the paths this package holds, because it is neither
        # installed nor replaced by this package.
        qualified     = [ordered]@{
            psreadline_from        = $script:QualifiedFrom.ToString()
            psreadline_before      = $script:QualifiedBefore.ToString()
            powershell_advisories  = @($script:HostAdvisories | ForEach-Object {
                    $first = [ordered]@{}
                    foreach ($series in $_.FirstFixed.Keys) { $first[$series] = "$($_.FirstFixed[$series])" }
                    $entry = [ordered]@{ id = $_.Id; url = $_.Url }
                    if ($_.ContainsKey('Platforms')) { $entry['platforms'] = @($_.Platforms) }
                    $entry['first_fixed'] = $first
                    if ($_.ContainsKey('RuntimeFirstFixed')) {
                        $runtime = [ordered]@{}
                        foreach ($series in $_.RuntimeFirstFixed.Keys) { $runtime[$series] = "$($_.RuntimeFirstFixed[$series])" }
                        $entry['runtime_first_fixed'] = $runtime
                    }
                    $entry
                })
            psreadline_found       = "$psrl"
            psreadline_module_base = $qualifiedHost.psreadline_module_base
        }
        # What a start of the host adds to its environment, which the worker that starts it sets:
        # the host's own image needs its runtime's location, which the process that qualified it
        # was given, and the module is found by name in the package's directory, put first on the
        # list of module directories.
        launch        = [ordered]@{
            environment  = $launchEnvironment
            search_paths = [ordered]@{ PSModulePath = @((Join-Path $destination 'modules')) }
        }
    }
    $record | ConvertTo-Json -Depth 8 | Set-Content -Path (Join-Path $destination 'kr-shell-identity.json')
    Set-Content -Path (Join-Path (Join-Path $Prefix $manifest.shell) 'current') -Value $identity

    [pscustomobject]@{
        Identity   = $identity
        Directory  = $destination
        Executable = $identityInfo.executable
        EditorAbi  = $identityInfo.editor_abi
        PSReadLine = "$psrl"
    }
}

function Remove-KalaReachHooks {
    <#
    .SYNOPSIS
    Takes off everything this module installed, leaving the editor as it found it.
    #>
    [CmdletBinding()]
    param()
    Restore-KrGestureHandler
    Restore-KrReplyHandlers
    Restore-KrStartHandler
    Restore-KrObservedHandlers
    Remove-KrLookupHandler
    # A capability belongs to the line that is running, and nothing runs once the bridge is gone.
    if ($script:Line.Running) {
        $script:Line.Running = $false
        Set-KrToken $null
    }
    if ($script:Hooks.ReadLineInstalled) {
        if ($null -ne $script:Hooks.InnerReadLine) {
            Set-Item -Path function:global:PSConsoleHostReadLine -Value $script:Hooks.InnerReadLine
        } else {
            Remove-Item -Path function:global:PSConsoleHostReadLine -ErrorAction SilentlyContinue
        }
        $script:Hooks.ReadLineInstalled = $false
    }
    $script:Hooks.Activated = $false
    Disconnect-KrEndpoint
}

$ExecutionContext.SessionState.Module.OnRemove = { Remove-KalaReachHooks }

Export-ModuleMember -Function @(
    'Initialize-KalaReachBridge'
    'Enable-KalaReachHooks'
    'Confirm-KalaReachReadLine'
    'Invoke-KalaReachReadLine'
    'Invoke-KalaReachService'
    'Invoke-KalaReachPending'
    'Invoke-KalaReachReply'
    'Invoke-KalaReachStart'
    'Invoke-KalaReachGesture'
    'Test-KalaReachBridge'
    'Test-KalaReachCommand'
    'Resolve-KalaReachCommand'
    'Write-KalaReachLoss'
    'Publish-KalaReachQualification'
    'Remove-KalaReachHooks'
)

# The bridge loads with the module: the marked profile block imports it before the first prompt.
Initialize-KalaReachBridge
