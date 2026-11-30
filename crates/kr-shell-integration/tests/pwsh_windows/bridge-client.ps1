# Drives the PSReadLine package's bridge client against a worker endpoint, without the editor.
#
# Copyright (c) 2026, KalaReach contributors. Distributed under the BSD 3-Clause Licence in the repository root.
#
# The module's endpoint, framing and handshake live in KrBridge.ps1 and are what this exercises:
# it connects to the address the worker exported, sends the hello with the proof over the bootstrap
# transcript, reads the worker's reply, reports one reader event and then either collects the
# answer or waits for the worker to close the endpoint. Nothing here re-implements the module; each
# step is one of the module's own functions.
#
# The editor is deliberately absent. The reader's own state needs a live PSReadLine, and what is
# under test is the transport beneath it, so the package identity comes from the environment the
# caller set rather than from an installed module. Every observation is appended to the report file
# the caller named, so a failure says which step it stopped at.

[CmdletBinding()]
param(
    # Where this package's module files are, in the checkout under test.
    [Parameter(Mandatory)][string]$ModuleDirectory,
    # Where to write what each step observed.
    [Parameter(Mandatory)][string]$Report,
    # `exchange` collects the worker's answer to the event; `closed` waits for the worker to go;
    # `hello` sends the hello to a server that answers nothing and holds the connection until that
    # server lets go, or reports that the client refused the endpoint; `evaluate` runs the module's
    # check of an endpoint's owner and list over the descriptors in `Fixtures`, with no endpoint;
    # `wait` asks the worker about three commands through the module's own ask and reports what each
    # ask did and what stayed in the queue.
    [Parameter(Mandatory)][ValidateSet('exchange', 'closed', 'hello', 'evaluate', 'wait')][string]$Mode,
    # One case per line: a name, a tab, and a security descriptor in SDDL in which `{me}` stands for
    # this account.
    [string]$Fixtures,
    # Makes reading the endpoint's security descriptor fail, as one that cannot be read does.
    [switch]$BreakDescriptorRead
)

Set-StrictMode -Version 3.0
$ErrorActionPreference = 'Stop'

function Write-Report {
    param([string]$Line)
    [System.IO.File]::AppendAllText($Report, "$Line`n")
}

function Stop-WithReason {
    param([string]$Line)
    Write-Report "failed $Line"
    exit 1
}

. (Join-Path $ModuleDirectory 'KrCbor.ps1')
. (Join-Path $ModuleDirectory 'KrBridge.ps1')

if ($BreakDescriptorRead) {
    function Read-KrPipeDescriptor { throw 'the descriptor read is broken for this case' }
}

if ($Mode -eq 'evaluate') {
    if (-not (Get-Command Test-KrPipeDescriptor -ErrorAction SilentlyContinue)) {
        Stop-WithReason 'the module has no check of an endpoint''s owner and list'
    }
    $identity = [System.Security.Principal.WindowsIdentity]::GetCurrent()
    try {
        $me = $identity.User.Value
        $own = @($identity.User.Value, $identity.Owner.Value)
    } finally { $identity.Dispose() }
    foreach ($line in [System.IO.File]::ReadAllLines($Fixtures)) {
        $case, $sddl = $line -split "`t", 2
        # A descriptor this platform will not read is said as such, and the next case still runs.
        try {
            $descriptor = [System.Security.AccessControl.RawSecurityDescriptor]::new($sddl.Replace('{me}', $me))
        } catch {
            Write-Report "$case unreadable $($_.Exception.Message)"
            continue
        }
        $refused = Test-KrPipeDescriptor $descriptor $own
        if ($null -eq $refused) { Write-Report "$case accepted" } else { Write-Report "$case refused $refused" }
    }
    exit 0
}

$endpoint = $env:KR_SHELL_BRIDGE
$secret = $env:KR_SHELL_BRIDGE_SECRET
$session = $env:KR_SESSION
if ([string]::IsNullOrEmpty($endpoint)) { Stop-WithReason 'no endpoint was exported' }
if ([string]::IsNullOrEmpty($secret)) { Stop-WithReason 'no secret was exported' }
if ([string]::IsNullOrEmpty($session)) { Stop-WithReason 'no session was exported' }

$sessionBytes = ConvertFrom-KrUuidText $session
if ($null -eq $sessionBytes) { Stop-WithReason "the session identifier did not parse: $session" }
$secretBytes = ConvertFrom-KrBase64Url $secret
if ($null -eq $secretBytes -or $secretBytes.Length -eq 0) { Stop-WithReason 'the secret did not decode' }

$script:Kr.Session = $sessionBytes
$script:Kr.Secret = $secretBytes
$script:Kr.Endpoint = $endpoint
$script:Kr.Identity = Get-KrProcessIdentity
Write-Report ("identity pid={0} source={1} start={2}" -f
    $script:Kr.Identity.pid, $script:Kr.Identity.source, $script:Kr.Identity.start_value)

# The package identity a qualified installation publishes. It is supplied here because this test
# proves the transport rather than the editor: an installed PSReadLine would make the result depend
# on a machine state nothing in this repository records.
$package = @{
    executable          = $env:KR_BRIDGE_EXECUTABLE
    upstream_version    = $env:KR_BRIDGE_UPSTREAM_VERSION
    editor_abi          = $env:KR_BRIDGE_EDITOR_ABI
    integration_version = $env:KR_BRIDGE_INTEGRATION_VERSION
    patches             = @()
    modules             = @()
}

$script:Kr.Socket = Connect-KrEndpoint $endpoint
if ($null -eq $script:Kr.Socket) {
    if ($Mode -eq 'hello') {
        Write-Report 'refused'
        exit 0
    }
    Stop-WithReason "the endpoint refused the connection: $endpoint"
}
Write-Report 'connected'

$transcript = Get-KrTranscript $script:Kr.Identity $package.integration_version
$mac = [System.Security.Cryptography.HMACSHA256]::new($script:Kr.Secret)
try { $proof = $mac.ComputeHash($transcript) } finally { $mac.Dispose() }

if (-not (Send-KrFrame @{ hello = (New-KrHello $script:Kr.Identity $proof $package) })) {
    Stop-WithReason 'the hello was not sent'
}
Write-Report 'hello sent'

if ($Mode -eq 'hello') {
    # The connection is held until the server lets go, so the server can read what was sent and
    # read the client's context from the connection while the client is still on it.
    $deadline = (Get-KrNowMs) + 30000
    while (Receive-KrAvailable) {
        if ((Get-KrNowMs) -gt $deadline) { Stop-WithReason 'the server never let go' }
        [System.Threading.Thread]::Sleep(5)
    }
    Write-Report 'server gone'
    exit 0
}

if (-not (Wait-KrHandshake)) { Stop-WithReason 'no handshake reply was read' }
# The hint is written last so a reader of this file can anchor on the whole of it.
Write-Report ("accepted gesture_byte={0} gesture_chord={1} gesture_disabled={2} hint={3}" -f
    $script:Kr.GestureByte, $script:Kr.GestureChord, $script:Kr.GestureDisabled, $script:Kr.Hint)

$script:Kr.Registered = $true
$script:Kr.Managed = $true
Send-KrEvent 'hooks_activated' @{
    modules           = @()
    session_id        = $script:Kr.Session
    prompt_generation = [uint64]1
}
if ($null -eq $script:Kr.Socket) { Stop-WithReason 'the event closed the endpoint' }
Write-Report "event sent id=$($script:Kr.EventCounter)"

if ($Mode -eq 'wait') {
    # The module's own ask, with a short budget so that a withheld answer ends the wait quickly. It
    # sends the question, takes only the answer to it out of what the pipe delivers and leaves
    # everything else in the queue, in order.
    function Ask-About {
        param([string]$Word, [uint64]$BudgetMs)
        Invoke-KrAskResolve @('kr-probe', $Word) 'C:\kr\kr-probe.exe' 'C:\kr' ([uint64]1) ([uint64]1) $BudgetMs
    }
    $first = Ask-About 'one' 20000
    Write-Report ("first answered={0}" -f ($null -ne $first))
    if ($null -ne $first) { Write-Report ("first bypass={0}" -f $first['bypass']) }
    # What the worker wrote ahead of the answer is still there, in the order it came.
    $queued = [System.Collections.Generic.List[string]]::new()
    while ($true) {
        $body = Read-KrFrame
        if ($null -eq $body) { break }
        $queued.Add((Get-KrVariant (ConvertFrom-KrCbor $body)).Name)
    }
    Write-Report ("queued {0}" -f ($queued -join ','))
    # The second question is never answered, so the wait ends with nothing, and the answer is owed.
    $second = Ask-About 'two' 1500
    Write-Report ("second answered={0}" -f ($null -ne $second))
    # While an answer is owed a question sends nothing, which the order of the frames the worker
    # reads shows.
    $third = Ask-About 'three' 1500
    Write-Report ("third answered={0}" -f ($null -ne $third))
    # A known event, which has to be the next frame the worker reads after the second question.
    Send-KrEvent 'hooks_activated' @{
        modules           = @()
        session_id        = $script:Kr.Session
        prompt_generation = [uint64]2
    }
    Write-Report 'known event sent'
    exit 0
}

# Neither branch waits on the endpoint: each one asks the module for what has already arrived,
# exactly as a reader between operations does, and gives up on a deadline of its own.
$deadline = (Get-KrNowMs) + 30000
if ($Mode -eq 'exchange') {
    while ($true) {
        $body = Read-KrFrame
        if ($null -ne $body) {
            $value = ConvertFrom-KrCbor $body
            $variant = Get-KrVariant $value
            if ($null -eq $variant) { Stop-WithReason 'the answer did not decode' }
            Write-Report "answer $($variant.Name)"
            break
        }
        if ((Get-KrNowMs) -gt $deadline) { Stop-WithReason 'the answer never arrived' }
        if (-not (Receive-KrAvailable)) { Stop-WithReason 'the endpoint went before the answer' }
        [System.Threading.Thread]::Sleep(5)
    }
    Disconnect-KrEndpoint
    Write-Report 'disconnected'
    exit 0
}

while ($true) {
    if (-not (Receive-KrAvailable)) { break }
    if ((Get-KrNowMs) -gt $deadline) { Stop-WithReason 'the closed endpoint was never reported' }
    [System.Threading.Thread]::Sleep(5)
}
if ($null -ne $script:Kr.Socket) { Stop-WithReason 'the endpoint was not dropped' }
if ($script:Kr.Registered) { Stop-WithReason 'the registration outlived the endpoint' }
Write-Report 'loss reported'
exit 0
