# The KalaReach shell integration

A managed root shell has to answer one question the rest of the host cannot answer for it: whose
keystrokes reached the line editor. Ctrl-D at an empty root prompt detaches the client that typed
it (where the terminal has an end-of-file character, and in PowerShell's Vi edit mode from the insert table only), a launch installs a command in the root editor and nowhere else, and neither may happen while an
application is reading the terminal. A prompt hook, a process-group check or an empty kernel queue
cannot tell you any of that, so this contract is built on what the shell's own reader can prove.

This reference is the contract as a shell-package author reads it. Four packages implement it,
against their own readers:

| Package | Mailbox mechanism | Pre-EOF mechanism |
| --- | --- | --- |
| Zsh 5.9+ | `key_sequence_boundary_mailbox`: the published ZLE patch checks a mailbox at key-sequence boundaries, with immediate line acceptance and non-destructive cancellation | `native_hook`, in the same patch, immediately before ZLE's empty-EOF branch |
| Bash 5.2+ | `idle_reader_mailbox`: the published patch to the bundled Readline runs a callback after buffered input is consumed | `native_hook`, immediately before Readline's own EOF decision, after the next character has been selected |
| Fish 4.x | `reader_event_bridge` against the Rust reader | `named_reader_binding`: a named binding that receives the actual reader context |
| PowerShell 7.4+ (7.5+ on Linux and macOS, see [PSReadLine](#psreadline)) | `reader_thread_queue`: the qualified PSReadLine module's request queue and signal | `reader_state_handler` over PSReadLine's buffer and invocation state, under the terminal's end-of-file character (a Windows console has none, so there the module reports no gesture); in the Vi edit mode the module binds into the insert table only |

The mechanisms are per package, and the handshake checks them that way: a declaration naming another
shell's mailbox or pre-EOF mechanism describes a reader this package does not have.

The Rust half is `crates/kr-shell-integration`. Its wire types live in `kr_protocol::root`, the
scenarios live in `fixtures/shell-bridge/`, and the state machine is a pure library: it takes clock
readings as arguments and returns actions, so the worker drives it with real sockets and the
scenarios drive it with numbers.

## The bridge endpoint

The worker listens on one endpoint per session inside its own owner-only runtime directory. On Unix
that is a socket with mode 0600 in a directory with mode 0700; on Windows it is a named pipe whose
security descriptor admits the owning user alone. Peer credentials are checked before a frame is
read, so the endpoint serves the session owner or nobody. On Windows the pipe namespace is shared
by every account, so the shell checks the other end too: it opens the pipe for identification only,
which lets the server read which account it is and never act as it, and before it writes its hello
it requires the pipe to be owned by its own user, or by the owner its new objects receive, with a
protected list whose every grant names one of those two or an account that already holds the
machine. A pipe that fails the check gets nothing, and the shell starts without integration.

Peer credentials are not the whole check. The worker also asks the platform which process is on the
other end and compares that, not what the first frame says, against the root shell it launched. A
child that inherited the bootstrap values can name its parent's identifier and compute the matching
proof; it cannot be its parent.

Two reserved variables carry it into the shell:

| Variable | Carries |
| --- | --- |
| `KR_SHELL_BRIDGE` | The endpoint path, or the pipe name on Windows |
| `KR_SHELL_BRIDGE_SECRET` | A one-time 32-byte bootstrap secret, as unpadded base64url |

An endpoint path is absolute and at most 103 bytes. That bound is the tightest platform's, because a
Unix socket address is copied into a fixed array of 104 bytes on macOS and 108 on Linux; a path that
validates against the tighter one binds everywhere rather than only on the machine it was written
on.

Frames are the host's usual ones: a four-byte unsigned big-endian length followed by one KR-CBOR-1
object, bounded by the control stream's maximum frame of 1 MiB. `kr_shell_integration::contract::transport::frame_codec`
returns the codec both sides use, so a package encodes the bytes the worker's own codec reads.

The frame union is closed and each side refuses what its role does not send:

| Frame | Direction | Fields | What it is |
| --- | --- | --- | --- |
| `hello` | bridge to worker | `protocol`, `session_id`, `shell_process`, `shell`, `abi`, `proof` | The opening frame |
| `handshake` | worker to bridge | `accepted` with the acceptance below, or `refused` with `reason` and `error` | Registered, or refused with a named reason |
| `event` | bridge to worker | `id`, `event` | Something the reader did |
| `event_result` | worker to bridge | `id`, `result` | The answer to that event |
| `request` | worker to bridge | `id`, `request` | Something the reader thread must decide |
| `answer` | bridge to worker | `id`, `answer` | The reader thread's answer |
| `fence_published` | worker to bridge | `published` with the fence, `withheld` with `reason` and `state`, or `invalidated` with `fence_id`, `reason` and `state` | Whether a fence became live, why not, or that one which was live has gone |
| `launch_revoked` | worker to bridge | `transaction`, `reason` | A launch transaction is over and nothing may be installed for it |

The nested objects of the handshake:

| Object | Fields |
| --- | --- |
| `shell_process`, `root_process` | `pid`, `source` (`linux_proc_stat`, `macos_proc_bsd_info`, `windows_process_creation_time`), `start_value` |
| `shell` | `kind`, `executable`, `upstream_version`, `editor_abi`, `integration_version`, `patches`, `modules` |
| `patches[]` | `name`, `upstream_revision`, `revision` |
| `modules[]` | `name`, `search_path`, `editor_abi` |
| `abi` | `mailbox`, `pre_eof`, `fence_proof`, `cancellation`, `launch_delivery` |
| `accepted` | `protocol`, `session_id`, `editor_abi`, `hold_ms`, `gesture`, `hint`, `secret_location`, `unexport` |
| `refused.error` | `code`, `message`, `retry`, `diagnostic_id` |
| `backend` | `session_id`, `prompt_generation`, `environment`, `launcher` (the absolute path of the installation's `kr-hook`), or null where the host establishes none |
| `event_result` | `editor_entered`, `editor_left`, `detached`, `command_recorded`, `command_resolved`, `command_block_recorded`, `received`, or `refused` with an error |

A `start_value` is in its source's own unit, and the bridge reports exactly what the worker reads
from the kernel, or the handshake refuses it as a different process:

| `source` | `start_value` |
| --- | --- |
| `linux_proc_stat` | clock ticks since the boot: field 22 of `/proc/<pid>/stat` |
| `macos_proc_bsd_info` | microseconds since 1970-01-01 00:00:00 UTC |
| `windows_process_creation_time` | hundreds of nanoseconds since 1970-01-01 00:00:00 UTC: the creation time `GetProcessTimes` gives, a `FILETIME`, less 116 444 736 000 000 000 |

A bridge holds a fence only between a `published` and the `invalidated` that ends it: every reason
the worker drops one, from a reader entry to a detach to a lost integration, reaches the bridge that
way.

Each side allocates the identifiers it sends, so an answer belongs to its question rather than to
whatever is in flight. Events are answered too: `event_result` carries `editor_entered`,
`editor_left`, `detached`, `command_recorded`, `command_resolved`, `command_block_recorded`,
`received` for an event that needs no answer, or `refused` with the session's error. A refused detach is the one every bridge must handle, because
the gesture has already left the reader.

An enum on the wire is externally tagged: a variant with fields is a single-entry map whose key names
the variant, and a variant without fields is that name as a text string. Identifiers are 16-byte
strings, counters are unsigned integers and durations are milliseconds.

A frame that does not belong on this endpoint ends the connection. A bridge that has the direction of
this contract wrong cannot be trusted with the fence.

## The handshake

The bridge opens with `kr-shell-bridge/2`, or `kr-shell-bridge/1` where it cannot refuse a launch for a
table of its shell, and says what it is:

| Field | What it carries |
| --- | --- |
| `protocol` | `kr-shell-bridge/2` for the Bash, Zsh and Fish bridges, which send the refusal reasons of the check below; `kr-shell-bridge/1` for the PowerShell bridge, which sends none of them |
| `session_id` | The session the shell believes it belongs to. A claim the worker checks against the endpoint, so a stale inherited environment is refused rather than registered against the wrong session |
| `shell_process` | This process's identifier and the kernel's record of when it started |
| `shell` | The executable, the upstream version, the editor ABI, the integration version, every published patch and the module tree with each module's ABI |
| `abi` | The five mechanisms the bridge implements (see "What qualifies a bridge") |
| `proof` | HMAC-SHA-256 over the bootstrap transcript, keyed by the bootstrap secret |

The worker speaks both protocols and answers a hello in the one it offered. A worker built before the
second protocol speaks only the first and refuses a second-protocol hello at the start, with the reason
it already gives for a bridge of another protocol, so it never reads a reason it does not know and no
link closes inside a session. It does not keep that refusal for the create that waits on the hello, and
the bridge shows nothing, so a person who starts a session of a package of this release under that
worker meets a create that fails after 30 seconds with the worker's own words ("the root integration
did not qualify within 30 seconds" and "the session is closed").

The transcript is `CBOR(["kr-shell-bridge/1", session_id, endpoint, shell_process,
integration_version])`, whichever protocol the hello offers. Binding the endpoint and the shell's own process identity is what stops a
proof taken in one session being replayed in another, or by another process of the same user.

The worker checks identity before capability, so a process that is not this session's root shell is
refused before its declaration is read at all:

| Reason | Error code | When |
| --- | --- | --- |
| `protocol_mismatch` | `UNSUPPORTED_SCHEMA` | The bridge offered a protocol this worker does not speak |
| `session_mismatch` | `PERMISSION_DENIED` | The hello named another session |
| `process_mismatch` | `PERMISSION_DENIED` | The process on the other end is not the root shell the worker started |
| `peer_unidentified` | `PERMISSION_DENIED` | The platform could not say which process is calling |
| `proof_mismatch` | `PERMISSION_DENIED` | The proof does not verify |
| `already_registered` | `PERMISSION_DENIED` | This session already has a root integration |
| `unqualified_mailbox` | `SHELL_INTEGRATION_UNSUPPORTED` | The mailbox cannot carry a fenced request |
| `mailbox_not_for_shell` | `SHELL_INTEGRATION_UNSUPPORTED` | The mailbox named belongs to another shell's reader |
| `key_binding_pre_eof` | `SHELL_INTEGRATION_UNSUPPORTED` | The end-of-file decision would come from a key-binding wrapper |
| `pre_eof_not_for_shell` | `SHELL_INTEGRATION_UNSUPPORTED` | The pre-EOF mechanism named belongs to another shell's reader |
| `unprovable_fence` | `SHELL_INTEGRATION_UNSUPPORTED` | The offered fence evidence proves nothing |
| `no_cancellation_path` | `SHELL_INTEGRATION_UNSUPPORTED` | A takeover could not end a pending key wait without losing the buffer |
| `key_injection_forbidden` | `SHELL_INTEGRATION_UNSUPPORTED` | The declaration named pseudo-terminal key injection as its launch path |
| `editor_abi_unsupported` | `SHELL_INTEGRATION_UNSUPPORTED` | The editor ABI is not one this build was qualified against |
| `integration_version_unsupported` | `SHELL_INTEGRATION_UNSUPPORTED` | The integration version is not supported |
| `module_tree_unsupported` | `SHELL_INTEGRATION_UNSUPPORTED` | A module in the tree was built against a different editor ABI, or a module the shell holds after its startup files imports a name nothing the shell holds provides, or could not be read |
| `package_mismatch` | `PERMISSION_DENIED` | The declaration describes a different build from the package this session launched |

An installation is read shell by shell. A record this host cannot read refuses that shell by name
and says what is wrong with it: one that names paths outside its own package, one whose pointer
names an identity that is not there, one missing a field. The shells beside it are unaffected: a
machine whose PowerShell package is broken still has a Zsh package that is exactly what it says it
is, and a managed create naming Zsh still starts.

A refusal is a named qualification error, never a false ready state and never a silently reduced
contract. Loading ordinary startup files is not evidence that a native module matches the packaged
reader, which is why the module tree carries each module's ABI.

A worker that launched a package compares the whole declaration against that package's own record:
the executable, the upstream version, the editor ABI, the integration version, the published reader
patches and the module tree. Two builds of one shell agree on the editor ABI and the integration
version and are still two different readers, so those two alone do not establish that the process
on the endpoint is the package this session started. That comparison comes last, after every
identity check and every capability check, and its answer is `package_mismatch`.

An accept carries the editor ABI the worker took (`editor_abi`), the hold (`hold_ms`, 250), the
configured end-of-file gesture (`gesture`), the hint text (`hint`), where the secret now lives
(`secret_location`) and the variables the bridge removes from the exported environment before it
returns (`unexport`).

### The phases a session passes through

The handshake is not the whole lifecycle. A session is authenticated and ABI-checked before external
input is accepted, and qualified only after the user's startup files have run; a live session can
lose ground afterwards.

| Phase | External input | Ready or create success | Launch and attribution | Holds a fence | Eligible gesture |
| --- | --- | --- | --- | --- | --- |
| `unauthenticated` | no | no | no | no | consumed with the hint |
| `authenticated` | yes, in the reader's own non-primary context while profiles run | no | no | no | consumed with the hint |
| `qualified` | yes | yes | yes | yes | detached under a fence |
| `degraded` | yes | already reported | no | no | consumed with the hint |
| `terminal_only` | yes | no | no | no | the shell's own behaviour |

The phases advance on what the bridge reports, never on a guess. The handshake authenticates it.
`hooks_activated` says its user-facing hooks are live after the startup files, which is what makes a
session qualified. `integration_lost` says the ground has gone, and the worker infers the same when
the bridge's connection ends.

The handshake is made when the editor is set up, which can be before a startup file has run. Some
native modules loaded during startup may therefore not be present in the declaration. The
`hooks_activated` event carries the dynamic modules the shell holds by the time it is sent, and the
worker judges them before the session qualifies.

A module that imports a name that neither the running reader nor anything else the shell holds
provides, or that the bridge could not read, refuses the session with `module_tree_unsupported`. The
create then answers `SHELL_INTEGRATION_UNSUPPORTED` with that reason, the module and either the
import or why it could not be checked, and a description of what to do (rebuild the module, avoid
loading the module in KalaReach sessions, or create the session with `--shell-mode native_compat`;
where a name is missing, load the module that provides it first).

The Zsh package accomplishes this by reading the symbol tables of each loaded module from memory,
then going through the undefined symbols and asking the running shell for each undefined name. This
method will detect modules that have been built against an editor whose functions this one lacks. It
will not detect modules built against an editor with the same names but a different layout, modules
loaded after the hooks go live, or modules the loader itself refuses (the loader reports these). The
Bash, Fish and PSReadLine packages report no modules. This means that Bash loadable builtins
(`enable -f`) and PowerShell binary modules are not checked. See
`docs/shell-integration/upstream.md` for the proof, the limits and the cost.

A loss before qualification closes the creating session, whatever it was: a create that cannot
deliver the managed contract fails rather than succeeding with less, and an explicit compatibility
retry is a new create request. In a live session, losing the semantic hooks or the bridge degrades
it, and an unqualified root replacement makes it terminal-only. Leaving `qualified` invalidates the
fence and cancels a launch transaction, because both rest on a reader the session can no longer
speak for. A degraded session keeps the fail-safe answer: an eligible gesture is consumed with the
hint rather than turned into a native empty-prompt end of file, except in the PowerShell module's Vi
command table, which the module has no decision on (see [PSReadLine](#psreadline)).

### The bootstrap secret, and what a child shell inherits

The secret is in the exported environment only until the handshake succeeds. The integration then
removes both bootstrap variables from the exported environment and wipes its own copy: the compiled
bridges clear the buffer the secret was decoded into (they leave the hash's working variables and
the decoder's accumulator uncleared, as `docs/crypto/README.md` says), and the PowerShell module
clears its array.
Nothing reads the secret again, because activation is its only reader and a bridge that is lost
finds the variables gone. Copies that no bridge code can clear remain: the base64url text of the
secret stays in the memory the process was started with after the variable is unset and in the
blocks the shell freed when it copied or dropped the variable, and the PowerShell runtime keeps
managed copies of the text and of the key its HMAC object held.

A child shell therefore inherits neither an active root token nor automatic activation, and two
independent rules keep it that way:

1. A starting shell attempts the handshake only when both bootstrap values are in its exported
   environment (`decide_activation`). After the root handshake there is nothing to inherit, so the
   guarded startup entry is inert in every child.
2. Even with the values in hand, the handshake binds to the root process the worker started. A child
   has its own process identity, so its hello is refused with `process_mismatch`.

## What each package publishes

Every package records, and the worker keeps with the session:

- the executable actually launched, and the upstream shell version
- the editor ABI revision the bridge was built against
- the integration version
- every published reader patch, with the upstream revision it was rebased onto and its own revision
- the loadable module tree, with each module's search path and the ABI it was built against

## The reader events

Everything below comes from the reader itself, at the moment the reader does the thing. This is the
contract a bridge speaks and the host answers; which of these a given package sends is that
package's own declaration. The Zsh, Bash and fish packages send every event in this table. The
PSReadLine package sends `command_block` for each line, and sends `command_resolve` from the
command-lookup handler it installs once its hooks are live, so a command in that shell runs as it
was typed unless that handler asks about it.

| Event | When | Fields |
| --- | --- | --- |
| `editor_enter` | The actual primary reader starts, not when a prompt is printed | `session_id`, `root_process` (`pid`, `source`, `start_value`), `prompt_generation`, `reader_revision`, `reader_context`, `editor`, `cwd_revision` |
| `editor_leave` | Before command acceptance returns, before preexec, when another reader takes over, on cancellation and on root exit | `session_id`, `prompt_generation`, `reader_revision`, `reason` (`command_accepted`, `preexec`, `reader_takeover`, `cancellation`, `root_exit`) |
| `reader_idle` | The reader has nothing left to read | `session_id`, `prompt_generation`, `reader_revision`, `reader_context`, `snapshot`, `editor`, `cwd_revision` |
| `eof_detach` | An eligible gesture at an empty primary prompt, under a fence | `session_id`, `fence_id`, `prompt_generation`, `input_epoch` |
| `command_accepted` | At acceptance, inside the fenced context, before the reader leaves | `session_id`, `fence_id`, `prompt_generation`, `origin` |
| `command_resolve` | In front of an interactive invocation, before the command starts | `session_id`, `prompt_generation`, `argv`, `executable` (the absolute path the shell's own search resolved the name to), `interactive`, `cwd`, `cwd_revision` |
| `command_block` | When a command starts and again when it ends | `session_id`, `prompt_generation`, `command`, `started_at_ms`, `duration_ms`, `exit_status`, `cwd`, `cwd_revision` |
| `gesture_changed` | The line discipline's `VEOF` changed or was disabled (the PowerShell module reports a Windows console's lack of one at its first prompt) | `session_id`, `gesture`, `effective_at` |
| `pre_eof_consumed` | An eligible gesture was consumed because it could not be attributed | `session_id`, `prompt_generation`, `reason`, `hint_printed` |
| `hooks_activated` | Once, after the user's startup files have run and before the first primary reader | `session_id`, `prompt_generation`, `modules` (each dynamic module the shell holds: `name`, `path`, and `imports`, which is `bound`, `{missing: <name>}` or `{not_read: <why>}`; empty for a shell that lists none) |
| `integration_lost` | The hooks, the reader or the root shell have gone | `session_id`, `loss` (`post_startup_failure`, `semantic_hook_loss`, `bridge_disconnected`, `unqualified_root_replacement`), `detail` |

The nested objects those fields carry:

| Object | Fields |
| --- | --- |
| `editor` | `buffer_revision`, `buffer_empty`, `keymap` (`emacs`, `vi_insert`, `vi_command`, `custom`), `pending` |
| `pending` | `quoted_insertion`, `macro_input`, `search`, `numeric_argument`, `multikey_sequence`, `vi_motion`, `paste`, all booleans |
| `snapshot` | `keys` (the sequence that invoked the current operation), `pending_bytes`, `queued_keys` |
| `queues` | `tty_typeahead_drained`, `macro_input_drained`, `partial_key_drained` |
| `gesture` | `terminal_eof` with `byte`, `disabled`, or `chord` with `keys` |
| `origin` | `fenced` with `attachment_id` and `input_epoch`, `mixed`, or `unverifiable` |
| `reader_context` | `primary`, `continuation` or `read_builtin` |
| `fence_acknowledgement` | `fence_id`, `reader_context`, `prompt_generation`, `reader_revision`, `queues`, `snapshot`, `editor`, `cwd_revision` |
| `fence_refusal` | `fence_id`, `reason` (`reader_busy`, `queues_not_drained`, `reader_moved`, `cancellation_unavailable`), `reader_context`, `snapshot` |
| `launch_accepted` | `transaction`, `installed`, `fence_id`, `prompt_generation`, `buffer_revision`, `reader_revision` |
| `launch_rejected` | `transaction`, `fence_id`, `reason`, `prompt_generation`, `buffer_revision` |
| `cancellation_report` | `sequence`, `epoch`, `prompt_generation`, `reader_revision`, `cancelled`, `buffer_preserved`, `discarded_bytes` |
| `event_result.editor_entered` | `state`, `fence_exchange` |
| `event_result.editor_left` | `state` |
| `event_result.detached` | `detached_attachment`, `state`, `discarded_input_bytes` |
| `event_result.command_recorded` | `origin`, `detach_token`, `state` |
| `event_result.command_resolved` | `arguments`, `added`, `bypass` (`not_integrated`, `disabled`, `absolute_path`, `unmanaged_shell`, `not_interactive`, `backend_unavailable`, `session_closing`, `flags_conflict`, or null), `backend` |
| `event_result.command_block_recorded` | `prompt_generation`, `retained` |

Three ordering rules apply. Leaving invalidates the fence, so `command_accepted` is sent first, from
the reader, inside the fence; a record sent after the leave could only ever say `unverifiable`. A
`VEOF` reassignment takes effect at the prompt it names rather than mid-reader, because the
character the reader is holding was typed under the gesture that was in force when it was typed (the
PowerShell module moves its key binding a little later: see PSReadLine below). And
a leave from a reader that has already been replaced is ignored: the worker compares the prompt
generation and reader revision before it deregisters anything.

### The line capability

`command_recorded` answers `command_accepted` with `detach_token`, and that field is how `kr detach`
inside a session knows which attachment it belongs to. The worker mints one secret per accepted line
and puts it nowhere else: this answer, to this bridge, for this line. A line the worker could not
attribute (a mixed origin, an unverifiable one) carries a null token, because there is nothing for
it to name.

A package that implements it exports the token in the environment of the command it is about to
run, as `KR_DETACH_TOKEN`, and for that command alone. `kr detach` with no `--attachment` presents
whatever that variable holds; the worker resolves the attachment from the token and refuses
everything else with `Use kr detach --attachment <id> to detach`. Nothing about the calling process
is read, and a package must not substitute anything for the token: a process identifier, a process
group, the terminal's foreground job and the parent chain each name the line running now just as
well as they name a caller an earlier line left behind.

The token is valid while its line runs and the worker ends it on its own: at the next accepted
line, at a `command_block` that reports an exit status, at a reader entry or idle at a later prompt
generation, and at `integration_lost`. A package needs no expiry logic of its own; it needs only to
stop exporting a token once the command it exported it for has ended.

One acceptance is not a line: the input a running command reads through the editor. A shell reports
it with `command_accepted` like any other, because to the editor it is one, and the worker tells
them apart by the context the reader entered and acknowledged in. An acceptance from a
`read_builtin` reader records no origin and mints no capability; the answer carries the origin that
stays in force and a null `detach_token`, and the line that started the command goes on holding
both. A `continuation` acceptance is not this case: it is part of the line being typed, at the same
prompt, and that line is the one that runs.

The Zsh and Bash packages export it for a primary or continuation line, after waiting at most one
second for the answer that carries it, and take it out of the environment again when the next
primary reader starts, whether or not the bridge is still connected by then. The fish package
exports it as a global variable just before a line is to be run and undefines it as soon as the last
command in that line has completed. The PSReadLine package sets it in the process environment when a
line has been accepted for running and undefines it at the next entry to its read-line function,
with or without the bridge. Both fish and PSReadLine will wait at most one second for the answer
that carries it. If a line is run that causes a new reader to start (eg breakpoint or a nested
prompt) that reader will inherit the capability for the duration and not advertise its own. If the
line's token is null, or the shell does not have integration, the answer is the instruction to name
the attachment, which is the refusal this contract asks for rather than an attachment the host
cannot stand behind.

### The command a line runs

The Zsh, Bash and fish packages ask before each command of an accepted line that the root shell
starts itself: an external command found on the search path, at the top level of the line, in the
foreground and with no pipe. The question is `command_resolve`, asked from the shell's executor
after its own search has found the file and before it forks, so it names the vector the shell is
about to run, the absolute path it found and the directory it runs in. A command in a subshell, a
command substitution or the background runs in a process the shell forks; a command in any part of a
pipeline is part of that pipeline, including the part a shell runs itself (zsh runs a group at the
end of one, and Bash its last part under `lastpipe`); and one that a function, a sourced or startup
file, an `eval`, a trap or a prompt hook runs is not a command of the line. None of these asks, and
each runs as it was typed. A script is a process of its own, so only the interpreter it is started
with is asked about. Zsh expands a filename pattern and applies the assignments in front of a
command only in the child it forks, so a command with either is not asked about either: `PATH` or
`ARGV0` there would change the file or the vector that runs. The PSReadLine package asks from a
handler of its own for the commands PowerShell has found (`PostCommandLookupAction`), which it puts in
front of the person's when its hooks go live and takes off when it goes, putting the person's back
only if its own is still the one installed. The person's handler is called first, and what it makes
of the command stands, so a handler that replaces a program with a function of its own takes the
program out of the integration, and it is asked once about each command the line runs, whether the
shell runs it as typed or through the launcher. A handler the person sets later is theirs and stays
where they put it: one that calls the handler it replaced still reaches this one, and one that does
not leaves the commands to run as typed. The handler for a name about to be looked up
(`PreCommandLookupAction`) is not touched, and a program it answers with is a program found like any other. A handler of the person's that throws leaves the command to run as typed. The handler acts on a line that is one
native command whose words are all plain constants, and only when the command PowerShell would run
for that name is the program: an alias, a function, a cmdlet or a script that has the name is what
runs, and nothing is asked. It changes a lookup only when the worker answers with a backend, so
every other command runs untouched and leaves `$?`, `$LASTEXITCODE` and `$Error` as the program
left them. After a command that ran through the launcher, the launcher's exit code is in
`$LASTEXITCODE` and in the line's block, and `$?` is true: a script block that replaces the command
cannot report the program's failure as its own. A person whose profile turns a failed program into
an error (`$PSNativeCommandUseErrorActionPreference` with `$ErrorActionPreference = 'Stop'`) gets
that error as it stands, from the launcher and not from the program, and `$?` is false.

The shell waits at most one second for the answer. A bypass, a refusal, the deadline and a lost
endpoint all run the command exactly as the shell would have run it without asking: the same file,
the same vector and the same environment. While an answer is owed nothing waits for another one, so
a worker that has stopped answering costs one wait rather than one per command. When the answer
carries a backend, the forked child starts the launcher the backend names, as `<launcher> launch --
<executable> <arguments>`, with the backend's variables added to that one child's environment. In the PSReadLine package,
`Resolve-KalaReachCommand` returns the launcher, its arguments and the environment, and the
command-lookup handler starts it. The
launcher is only ever the absolute path the answer gives and is never searched for; one that is not
an absolute path to an executable file is refused, and the command runs as it was typed.

None of this changes what the person sees: no key binding, function, alias or hook is added or
replaced (PowerShell's handler for found commands goes in front of the person's own, which it calls first), the
history holds the line as it was typed, and `type` and `which` report the command as they did
before.

Each line also reports its command block from the reader's own boundaries. When a primary line is
accepted, its block starts with the line as the editor accepted it, the directory and that
directory's revision, and a continuation line joins it. When the next primary reader starts, the
block ends with the status the shell itself holds for the line and how long the line ran. fish ends
the block as soon as the line's last command has ended, before `fish_postexec` runs, and the
PSReadLine package ends it at the next read-line entry. An empty line runs nothing and reports no
block, and the input a running command reads through the editor belongs to that command.

A session that names an absolute path in `KR_SHELL_BRIDGE_TRACE` gets one line of diagnostics in
that file for each question, answer and block, as long as the path is a plain file: a pipe or a
device is never opened for writing in a way that could hold the shell up. Otherwise the integration
writes no file of its own.

The PSReadLine module waits five seconds for the worker's answer to its hello, measured on a clock
that only goes forward, so setting the time of day neither shortens nor lengthens the wait. A
session whose environment names a whole number of milliseconds from 1 to 4294967295 in
`KR_SHELL_BRIDGE_HANDSHAKE_WAIT_MS` gets that wait instead; any other value leaves five seconds.
Like the bootstrap values, the variable leaves the exported environment once the handshake is
accepted. The other packages wait two seconds and read no such variable. The worker writes a
refusal and closes the connection, and the module reads the refusal first: it takes the bytes the
worker sent before it acts on the close, whatever frames those are: a launch, a fence or a cancel
that arrives with the close is acted on as well. It then writes the refusal's reason and the
worker's message to standard error, as it does for an editor it cannot qualify, and the shell goes
on without the integration.

## The reader-thread rules

Three requests, each answered on the reader's own thread:

| Request | Fields | The reader must | Answer |
| --- | --- | --- | --- |
| `fence` | `session_id`, `fence_id`, `prompt_generation`, `reader_revision`, `deadline_ms`, `cause` (`editor_entry`, `lease_change`, `retry`) | Read its key queues atomically under its own lock, and say which of the tty/typeahead, macro and partial-key queues are clear | `acknowledged` with `fence_id`, `reader_context`, `prompt_generation`, `reader_revision`, `queues`, `snapshot`, `editor`, `cwd_revision`; or `refused` with `reader_busy`, `queues_not_drained`, `reader_moved` or `cancellation_unavailable` |
| `launch` | `session_id`, `transaction`, `fence_id`, `command`, `expected_prompt_generation`, `expected_buffer_revision`, `expected_cwd_revision`, `deadline_ms` | Check its actual state against every expectation and its own deadline, then install and submit or refuse, atomically | `accepted` with `transaction`, `installed` (the command exactly as the request carried it), `fence_id`, `prompt_generation`, `buffer_revision`, `reader_revision`; or `rejected` with `transaction`, `fence_id`, `reason`, `prompt_generation`, `buffer_revision` |
| `cancel` | `session_id`, `sequence`, `epoch`, `prompt_generation`, `reader_revision` | End the pending key wait and keep the edit buffer | `cancelled` (which operations ended), `buffer_preserved`, `discarded_bytes`, echoing `sequence`, `epoch`, `prompt_generation` and `reader_revision` |

The worker matches what comes back to what it asked, and each kind is matched on its own key. A
fence answer is matched on its fence identifier: one for an exchange the worker is no longer waiting
on is ignored, and one for the current exchange that names another prompt generation or reader
revision than the exchange was asked at is acted on, as a reader that has moved: the fence is
withheld, the held input is released and `EDITOR_BUSY` is sent. A launch answer is matched on its
transaction alone, and a cancellation report on its `sequence` and on the prompt generation and
reader revision it was asked of, so a report whose `sequence` is not the one the worker is waiting
on, or that names another prompt generation or reader revision, is ignored and the cancellation
stays outstanding. A leave or an idle report from a reader the worker has already replaced is
ignored. Two takeovers can happen at one prompt in one reader, and a
departure can happen at the epoch a takeover just produced, which is why the cancellation carries a
sequence of its own beside its epoch: neither the reader's identity nor the epoch tells one
cancellation from the next.

The takeover receipt waits on that report, and only for the hold. The lease change is acknowledged
the moment it happens, because it stands whatever the reader says, and its acknowledgement says
whether the reader's own discards are still outstanding. They arrive once, with the count when the
reader reported it inside the hold and with nothing when it did not, which the receipt states rather
than a zero nobody measured.

The snapshot is the native equivalent of Zsh's `$KEYS`, `$PENDING` and `$KEYS_QUEUED_COUNT`: the
sequence that invoked the current operation, the bytes still unread in the reader's own queue, and
the keys still queued ahead of the terminal. Two reads taken a moment apart describe two different
instants, which is the ambiguity a fence exists to remove, so a qualified package takes them
together. A reader cannot tell a byte a person typed from one the host put into the terminal for
an application, such as the answer to a device query, and it does not try: what it has not read is
unread input, and the Zsh, Bash and Fish readers do not report their queues drained until they have
read it. The Zsh and Bash readers go one step further for an answer that is already whole in the
terminal: they read it, drop it before any key is decoded, and report their queues as they stand
after that. The PowerShell reader counts the keys its editor has queued, what the .NET runtime has read
from the terminal and not yet handed to the editor, and whether the terminal's queue holds anything.
It reads the runtime's buffer where it lies, because asking the console whether a key is available
would take the lock the editor's reading thread holds while it waits. On a Windows console the
runtime reads console records, which the module does not see, so there the editor's own queue is the
only count. In the Emacs edit mode, which is the default outside Windows, the editor types an answer
that reaches an idle prompt into the line as far as it can, as it types any key it has no binding for,
so the line can then hold part of the answer.

A launch is never written into the pseudo-terminal. There is no wake marker and no launch string,
because the process reading the terminal may not be the shell. A rejection installs nothing.

The transaction has its own identity, because a fence does not: the same fence is still valid after a
transaction has timed out, so a second launch would reserve it and a late answer to the first would
look like an answer to the second.

Two clocks, so the decision between installing and cancelling belongs to one of them. It belongs to
the reader, in the step where it reads its mailbox:

- The worker holds input for 250 ms from the moment it reserves the fence. The reader's own budget is
  200 ms, which the request carries and the reader counts from the moment it reads the request. The
  worker sends 200 ms whatever time the request waits in its own queue: it does not shorten the
  budget for that time.
- When the hold expires the worker releases the held input, because that is what the hold was for,
  and sends `launch_revoked`. The frames on this endpoint are ordered, so a revocation the worker
  sent before the reader's atomic step and received by it is one that step sees, and the reader then
  installs nothing and answers `revoked`. The reader sees what it has received: a revocation still in
  transit when the step runs is not seen, and the acceptance that results is the late installation
  described below.
- The caller's answer waits for the reader's word, not for the worker's timer. A rejection carries
  its own reason's code, which is `EDITOR_BUSY` for `revoked` and for every transition failure, and
  `DRAFT_CONFLICT` where the editor's own state had moved. It is then a fact rather than a guess.
  An acceptance means the reader had installed the command when it answered, before it saw the
  revocation: the caller is told what happened and the session records the late installation.
- Every cancellation works the same way, not just the timeout. A reader leave, a lease change, a
  detach or a lost integration all revoke a dispatched transaction and wait for the reader's word,
  because a refusal that claimed nothing was installed would be claiming something the worker cannot
  see.
- More than one transaction can be unresolved at once, and each keeps its own answer.
- If the reader can no longer answer, because the bridge ended or the root shell was replaced or the
  session is closing, the answer is `OUTCOME_UNKNOWN`. The command may or may not be in the editor
  and nothing left can say which, which is the one launch outcome a caller never retries under the
  same action identifier.

This is a deliberate reading of section 7's "on timeout, reject the launch with `EDITOR_BUSY`,
release the held user input in order and install no command". The host installs no command by any
other means, and the ordinary answer is still `EDITOR_BUSY`; it is sent when the worker knows it is
true rather than while a command might be going into the editor. What the reader cannot give is a
cutoff both sides can verify: the two clocks are independent, the delivery delay is unmeasurable
from either end, and a reader that answered a synchronous question would be a blocking reader, which
is what the mailbox exists to avoid. So an uncertain outcome is reported as uncertain rather than
reported as a refusal.

The order at a successful launch is the reader's: it installs and submits the command, answers the
mailbox, reports `command_accepted` for the line, and then leaves. The worker resolves that line's
origin to the client that asked for the launch, which the reader cannot know.

The reader's own check runs in the order the reasons take precedence: this reader
and this fence, inside the deadline, with no input of the person's waiting ahead of it, then the
prompt generation, the working-directory revision and an empty buffer at the revision the caller
named. The reason decides what the caller is told:

| Rejection | Error code |
| --- | --- |
| `editor_left`, `queued_prior_input`, `lease_changed`, `fence_invalid`, `not_primary_reader`, `timeout`, `revoked` | `EDITOR_BUSY` |
| `buffer_not_empty`, `buffer_revision_mismatch`, `prompt_generation_mismatch`, `cwd_revision_mismatch` | `DRAFT_CONFLICT` |
| `confirmation_lost` | `OUTCOME_UNKNOWN` |
| `session_closing` | `SESSION_CLOSED` |
| `function_shadows_launch_word`, `alias_shadows_launch_word`, `global_alias_shadows_launch_word`, `abbreviation_shadows_launch_word`, `command_builtin_changed`, `hashed_program_shadows_launch_word` | `SHELL_INTEGRATION_UNSUPPORTED` |

A launch whose first word is `command` is the caller's way to say "run the program of this name",
and the Bash, Zsh and Fish readers ask the shell's own tables before they install it. Bash and Zsh
refuse it where a function of that name would run in the builtin's place
(`function_shadows_launch_word`), and where the builtin itself is gone or replaced
(`command_builtin_changed`): Bash `enable -n command` and Zsh `disable command` leave the first word
to be read as a program of that name from the search path, and Bash `enable -f` over `command` makes
the shell run the loaded builtin in its place, with no search of the path. Zsh also refuses it where a
hash entry made by hand (`hash name=file`) names a word of the line, because `command` starts the file
the entry names; the entry that the shell makes for a program it found on the search path is no reason
to refuse, and it carries no mark of the person's hand (`hashed_program_shadows_launch_word`). The Bash
hash table keeps no such mark, so a Bash reader cannot tell an entry made by hand from the shell's own
and asks nothing of it. Nor does a Bash reader ask for a builtin loaded under the program's name
(`enable -f`): `command` skips a function of that name and still runs a builtin of it.
Zsh also refuses it where an alias holds the first word as the line
writes it, quotes included (`alias_shadows_launch_word`), or a global alias holds any later word as the
line writes it (`global_alias_shadows_launch_word`). Zsh looks an alias up by a word with its quotes on,
and a global alias is replaced in any place of a line. Zsh suffix aliases are not asked: one is looked
up for the first word alone, and `command` holds no dot. The check runs after the reader's own checks
above and before anything is built, so a refused launch installs nothing, types nothing and leaves the
buffer and the prompt as they were. The shell's own configuration decides it, and the same launch is
refused again until the function or the alias is gone, so the caller is told `SHELL_INTEGRATION_UNSUPPORTED`
(stop, and fix the configuration). Fish takes no function named `command`, and it takes the quotes off a
word before it looks for a keyword, so the quoted `command` that opens the line starts the program after
it, past every function and builtin. Its one table that can still reach a quoted word is the abbreviations:
the editor's own execute expands the abbreviation that matches the word at the cursor, which is the last
word of the line, by the text of the word with its quotes. The Fish reader asks each word in the form the
line writes it, and refuses the launch where an abbreviation holds that form as its name or in its pattern
(`abbreviation_shadows_launch_word`), whatever the abbreviation's position and commands. A launch whose
first word is any other word is installed as it always was, whatever the shell's tables hold, and so is a
command the caller quoted itself.

A package states that its reader has this check by declaring integration version 2 or later in its
handshake, and the worker's `shell.launch.surface` answer carries that as one fact,
`refuses_shadowed_command`, which is absent from the answer when false. A package of an earlier
version installs a launch as it always did and states nothing. A worker built before the fact speaks only
the first protocol, so it refuses a package that declares version 2 at the start, as the handshake above
says, and never reads a refusal reason of the check. A person who starts a session of such a package
under that worker meets what the handshake section describes: the create fails after 30 seconds with
the worker's words, and no link closes inside a session.

The PowerShell reader also gives `buffer_not_empty` for an argument vector whose first word names no
application, or that names a batch program and would not reach it as named, because it has no line
to install. It gives `editor_left` for a launch it reads while its editor is not reading, before a
read has started or after it has ended, because the editor clears its buffer when a read starts and
a command installed then would never run.

Section 23 lists the preconditions of `shell.launch` as `terminal.input`, the current input lease, a
qualified root editor, an empty prompt and fence, the working-directory revision and the launch
profile. The caller supplies the three that are its own, which section 7 names: the argument vector
or quoted command, the expected prompt generation and the expected empty-buffer revision. The rest
are the worker's, checked under its own dispatch barrier: the lease and the rights behind
`terminal.input`, the fence and the prompt, the working-directory revision it recorded at the last
reader boundary, and the session's launch profile.

Each cancellation carries its own sequence number, because neither the reader's identity nor the
epoch tells every one from the next: a takeover and a departure can both cancel at one prompt in one
reader, and a departure can happen at the epoch a takeover just produced. A report is matched on that
sequence. Only a takeover opens a receipt; a departure ends the reader's wait and has no receipt to
fill.

A cancellation that reports `buffer_preserved: false` ended the key wait by losing what the person
had typed. That is not the path this contract requires, so the worker withholds the fence rather
than publishing one over a reader state it cannot attribute input through, and the package is
unqualified.

## The pre-EOF decision

Readline and ZLE recognise an empty-line end of file before an ordinary binding runs, so the decision
belongs to a native hook immediately before that branch, after the next character has been selected
from the reader's input sources. An ordinary key-binding wrapper is downstream of the decision it
claims to make. Readline's buffering shows the same of a character callback alone
(`rl_getc_function`): Readline returns pending and macro input without consulting it, and
`rl_gather_tyi` can call it while it fills a buffer, before preceding characters have changed
`rl_end`, so a test of `rl_end` there can classify typeahead wrongly.

The hook is handed the character (`key`: a `byte` or a `chord`) and the detach condition
(`managed_root_editor`, `reader_context`, `source`, `editor`), at the prompt generation and reader
revision it was selected at. It answers `native` or `consume`, without replacing the user's saved
binding, and `consume` continues the same reader call. `BridgeFenceView::decide` is that answer:

| The reader's situation | Decision | The hook returns |
| --- | --- | --- |
| `VEOF` is disabled | `native`, reason `gesture_disabled` | `native` |
| The character is not the configured gesture | `native`, reason `not_the_gesture` | `native` |
| The detach condition does not hold | `native`, with the named exclusion | `native` |
| A fence is published for this exact reader | `eof_detach(fence_id, prompt_generation, input_epoch)` | `consume` |
| No fence, or one from an earlier prompt or another reader revision | Consume, with at most one hint per prompt | `consume` |
| The worker refused the detach | Consume, with at most one hint per prompt | already consumed |

In the PowerShell module's Vi edit mode the table applies to the keys of the insert table only: the
command table's Ctrl+d is the editor's own, as [PSReadLine](#psreadline) says.

The three compiled bridges (Zsh, Bash and Fish) apply one more rule between the second and third
rows: the gesture is the whole sequence that invoked the operation, so a gesture byte that ends a
longer key sequence is the editor's own and the hook returns `native`. The PowerShell module has no
such rule.

The hint is exactly `Use kr detach --attachment <id> to detach.` The `<id>` stays literal: the hint is
printed only when no fence can name an attachment, and an identifier guessed from the current lease
would be the uncertain attribution the gesture was consumed to avoid. The person names one. After a
successful detach the bridge drops its fence, so a repeated gesture is consumed rather than adopting
the next attachment's identity.

KR does not force `IGNORE_EOF` globally, and it preserves an existing user setting for native cases
outside the detach condition. Explicit `exit`, a real read error and a genuine end of stream keep
their normal closure behaviour, including where `VEOF` is set to byte 255: a value that is not a
byte, such as an end of stream, is never taken for the gesture.

### The detach condition

It requires the managed root editor, the primary prompt and an empty buffer. Ten states exclude it.
They are evaluated in this order: the reader's context (`continuation_input`, then `read_builtin`);
the source of the character (`macro_input` for a `macro` or `pushed_back` character, then `paste` for
a `paste` one); the buffer (`buffer_not_empty`); and then the flags the reader holds, from
`quoted_insertion` to `paste` in the order of the table, where `macro_input` is a macro the reader is
consuming and `paste` is an open bracketed paste:

| Exclusion | Holds when |
| --- | --- |
| `continuation_input` | The reader is on a continuation line |
| `read_builtin` | The `read` builtin is reading through the editor |
| `buffer_not_empty` | The buffer holds something |
| `quoted_insertion` | A quoted insertion waits for its character |
| `macro_input` | The reader is consuming a macro, or this character's source is `macro` or `pushed_back` |
| `search` | A search is active |
| `numeric_argument` | A numeric argument is being accumulated |
| `multikey_sequence` | A multikey sequence waits for its remaining keys |
| `vi_motion` | A vi motion waits for its target |
| `paste` | A bracketed paste is open, or this character's source is `paste` |

The pending flags and the source answer different questions. A flag says the reader is in the middle
of something; the source says where this character came from. The last character of a macro or a
paste arrives with the flags already clear, and it is still not a gesture a person just made, which
is why the source is part of the condition rather than a field nobody reads.

`not_managed_root_editor` is separate: it is the requirement that the contract applies to this reader
at all, not a state of a managed one. Outside the condition the original editor or application
handles the key normally.

### The gesture

The default is Ctrl-D, read from the line discipline rather than assumed. A `VEOF` reassignment is a
user change to the gesture: the bridge records it with the prompt it takes effect at, and the
character typed at the current prompt is still judged by the gesture that was in force when it was
typed. Disabled `VEOF` leaves the terminal with no gesture, so no character is one. On Windows the
worker supplies the same default as on Unix, the terminal's end-of-file byte 4, in the accept, and the
PSReadLine module puts its decision on Ctrl+d when its hooks go live. A Windows console has no line
discipline to read an end-of-file character from, so when the first prompt begins the module reports
the gesture as disabled, in every edit mode, effective at that prompt. It takes its decision off
Ctrl+d when it promotes that report, which is at the first Ctrl+d that reaches the module at that
prompt or a later one (one pressed in the Vi command table does not) or at the next prompt's entry
while the bridge is registered, whichever comes first, and the Ctrl+d that promotes it runs what stood on the key before the
module's decision went there, as every Ctrl+d outside the detach condition does. Where the editor
binds none, as its Windows edit mode does not, that is the editor's handling of an unbound key. From
then on no key detaches the session there, and
`kr detach --attachment <id>` is the way. The protocol also carries a gesture
as a chord (`chord` with `keys`), which the module honours and the worker does not send.

## The fence and detach state machine

A fence is the ownership proof for the input delivered during one editor epoch: the root process, the
prompt generation, the reader revision, the input-lease epoch and exactly one originating attachment.
It is not a guess from the most recent input timestamp.

| State | What it means |
| --- | --- |
| `outside` | No root editor is registered. Input forwards immediately and a lease change waits for nothing |
| `unfenced` | A root editor is registered and nothing proves who owns its input |
| `fenced` | A root editor is registered and its fence is valid |
| `launch_reserved` | A launch transaction holds that fence while the reader's mailbox decides |
| `closing` | The session is closing |

The transitions, as the machine implements them:

Every entry point sweeps the deadlines against the clock reading it is given before it looks at the
stimulus, so a deadline is a fact about the clock rather than about which message arrives next. A
stimulus that discards the held input itself, an attachment removal, a detach or a closure, keeps it
through the sweep: releasing it there and discarding it here would deliver a client's keystrokes on
the way to throwing them away.

The hold belongs to the input, not to the reader. A reader that replaces another inside the same
hold does not restart it: the exchange carries the original deadline, and the bridge is told what is
left of it. Otherwise a succession of restarts could keep somebody's keystrokes waiting
indefinitely.

| Stimulus | State | What the worker does |
| --- | --- | --- |
| Editor entry | `unfenced` | Invalidate the previous fence, withhold an exchange the previous reader was to answer, ask for a fence, hold new input. The hold survives: a retry waits for the mixed queues rather than discarding them |
| Lease change, root editor registered | `unfenced` | Invalidate the fence, cancel the reader's incomplete operations when there was a previous holder, discard the old lease's undelivered input, acknowledge the change, ask for a fence, hold new input |
| Lease change, no root editor | `outside` | Acknowledge the change. Input forwards immediately; an application does not have a reader bridge |
| Acknowledged drain | `fenced` | Publish the fence, then release the held input in its original order |
| Acknowledgement with a queue still holding input | `unfenced` | Withhold the fence, release the held input in order, emit `EDITOR_BUSY`, wait for the queues to drain before publishing anything |
| Acknowledgement from a reader that has moved | `unfenced` | The same, with reason `reader_moved` |
| Refusal | `unfenced` | The same, with reason `refused` |
| A cancellation that did not preserve the buffer | `unfenced` | Withhold the fence, release the held input in order, emit `EDITOR_BUSY` |
| A cancellation that preserved it | unchanged | Add the reader's own discarded bytes to the takeover receipt for that epoch |
| Hold expiry at 250 ms | `unfenced` | The lease change still stands. Withhold, release in order, emit `EDITOR_BUSY` |
| A fence acknowledgement that arrives after its deadline | as the expiry left it | The hold is swept first, so it publishes nothing. A launch answer is different: it is the reader's word on a command that may be in the editor, and it answers the caller |
| Reader entry or idle callback after a withheld fence | `unfenced` | Ask again, respecting the outside-state bypass |
| Idle callback from a reader that has moved | `unfenced` | Invalidate the fence first: it proved something about a reader that is not running now |
| Editor leave | `outside` | Invalidate the fence, cancel a launch in flight, release any held input in order whatever the hold began for. No `EDITOR_BUSY` is owed: nothing is busy once the reader is gone |
| A leave or an idle report from a reader already replaced | unchanged | Ignore it rather than deregistering the reader running now |
| Input from an attachment that is no longer the holder | unchanged | Discard it. A removed or detached attachment's keystrokes go nowhere, even before the epoch advances |
| Eligible gesture with no fence | unchanged | The bridge consumes it with the hint until a fence exists |
| Valid detach | `unfenced` | Invalidate the fence *before* acknowledging, cancel a launch holding it, discard the removed attachment's undelivered input, end the reader's pending wait, remove the attachment, acknowledge |
| Detach naming a stale or missing fence | unchanged | Refuse it. The bridge consumes the gesture and prints the hint |
| Attachment removed | `unfenced` when it owned the fence | Discard its undelivered input, retire an exchange that was to name it, drop its lease, end the reader's pending wait |
| Launch request at a fenced primary prompt | `launch_reserved` | Reserve the fence under a transaction identity, send the mailbox request with the recorded working-directory revision, hold further input for at most 250 ms |
| Launch request in any other state | unchanged | Refuse with `EDITOR_BUSY` or, for a prompt that has moved, `DRAFT_CONFLICT`. Install nothing |
| Launch answered | `fenced` | Answer the caller, release the held input in order. An acceptance records the requesting attachment as the origin of the line it installs |
| Launch hold expiry | `fenced` | Revoke the transaction and release the held input in order. The caller's answer waits for the reader's confirmation |
| The reader's confirmation after a revocation | unchanged | `revoked` is `EDITOR_BUSY`; an acceptance means the command was in the editor when the reader answered, so the caller is told that and the late installation is recorded |
| The bridge ends with a confirmation outstanding | `unfenced` or `outside` | Answer `OUTCOME_UNKNOWN`: nothing left can say whether the command reached the editor |
| An acceptance for a transaction nobody is waiting for | unchanged | Record the installation: the editor held a command whose transaction is over. It shows no breach by the package, because the answer may have crossed the revocation |
| Interrupt under the current epoch | unchanged | Interrupt. It bypasses the hold and accepts only the configured native action |
| Command accepted | unchanged | Record the origin through the fenced context, which for an installed launch is the client that asked for it |
| The integration lost its hooks or its bridge | `unfenced` | Invalidate the fence, cancel a launch, release the hold: nothing left can answer for the reader |
| The root shell was replaced by something unqualified | `outside` | The same, and nothing is registered any more: input forwards like any application's |
| Session closing | `closing` | Invalidate the fence, discard what was held, refuse input, detaches, interrupts and launches |

Four rules are worth stating on their own, because they are the ones a heuristic implementation gets
wrong:

- **A new fence publishes only after an acknowledged drain.** A prompt event or a kernel byte count
  is not a substitute, and a retried fence waits for the mixed queues rather than discarding them.
- **The 250 ms release is not a failed `input.acquire`.** The lease change stands, the epoch in the
  `EDITOR_BUSY` event is the one that now holds input, and the released bytes went to the terminal in
  the order they arrived.
- **A failed fence never restarts the shell**, and it never flushes unrelated accepted text.
  Explicit attachment selection stays available throughout.
- **A detach outranks a launch.** The attachment the fence names is going away, so a transaction
  holding that fence loses it: the caller is told, the reader is told to install nothing, and the
  detach is validated and acknowledged.

At command acceptance the worker records the accepted line's origin through the same fenced context:
the attachment and epoch when the fence and the reader agree, the requesting client when a launch
installed the line, `mixed` when the fence and the reader disagree, and `unverifiable` when there was
no valid fence. `kr detach` without an attachment identifier targets that recorded origin, and
returns `AMBIGUOUS_ATTACHMENT` when it is mixed or unverifiable. A lease change afterwards does not
move it: it never targets whichever client holds the lease when the child command later starts.

## What qualifies a bridge

Five declared mechanisms, of which one value each is qualified:

| Mechanism | Qualified | Not qualified |
| --- | --- | --- |
| Mailbox | The declaring shell's own: `key_sequence_boundary_mailbox` (Zsh), `idle_reader_mailbox` (Bash), `reader_event_bridge` (Fish), `reader_thread_queue` (PSReadLine) | `file_descriptor_watcher`: stock `zle -F`, including `-w`, whose callback can run inside a multikey wait and can guarantee neither immediate acceptance nor cancellation. Another shell's mailbox is refused too |
| Pre-EOF | The declaring shell's own: `native_hook` (Zsh, Bash), `named_reader_binding` (Fish), `reader_state_handler` (PSReadLine) | `key_binding_wrapper`, and any of the other three declared by a shell it does not belong to |
| Fence proof | `atomic_reader_state` | `prompt_hook`, `foreground_process_group`, `screen_coordinates`, `empty_kernel_queue` |
| Cancellation | `non_destructive_key_wait` | `unavailable` |
| Launch delivery | `reader_mailbox` | `pseudo_terminal_key_injection` |

The four rejected fence proofs each describe something adjacent to the reader, and none of them says
that the reader has no input of its own, no plugin-mutated buffer and no imminent transition:

| Offered as proof | What it cannot establish |
| --- | --- |
| A prompt hook firing | It runs before the reader exists and says nothing about its queues |
| The foreground process group | It names a process, not the state of a reader inside it |
| Screen coordinates | They describe what was drawn, not what is waiting to be read |
| An empty kernel queue | It says nothing about input the reader has already taken, a plugin-mutated buffer or an imminent reader transition |

A bridge that cannot prove its delivery fence is unqualified, and it must not fall back to injecting a
private key into the pseudo-terminal. That fallback is not a value a qualified declaration can hold:
`qualify` refuses it outright.

### How a package proves its fence

1. Declare `atomic_reader_state` and implement the fence answer inside the reader, under whatever
   lock the reader already holds at a key-sequence boundary.
2. Read the three queue states and the buffer state in one operation, at one instant.
3. Report each queue separately. A worker that learns which queue still holds input can retry; one
   that learns only that the transition failed cannot.
4. Never report a queue clear on the strength of a prompt hook, the process group, the screen or the
   kernel's own byte count.
5. Answer within the 250 ms hold, or expect the worker to release the held input and ask again at the
   next entry, leave or idle callback.

## What each reader can prove, and what it cannot

The four packages answer one contract, and the mechanism table at the top of this document says
which mechanism each of them answers it with. Two of those mechanisms are not a native hook, so
what they can and cannot establish is written out here rather than left to be discovered.

### Zsh and Bash

Both answer the contract with a native hook, and the mechanism table above says which. This section
is about one thing their readers do with the terminal's bytes.

Neither package asks the terminal anything. A device-attributes answer, a cursor report or a colour
report that reaches one of their prompts is an answer to a program that has ended or never read it:
the host's query broker wrote it into the terminal's input when the program's question went by, and
the line editor is the next process to read that input. ZLE and Readline take the terminal a byte at
a time and look each one up as a key. `ESC [ ?` is no binding, so the editor rings the bell and
drops those three bytes, and `62;22c` is typed into the line. The host cannot close this. Its lane
holds an answer only for an editor that has asked a cursor question, and neither of these editors
asks one; holding it for the next command would give it to a program that did not ask.

The readers take the answer out themselves, at the places where the editor takes a byte for a key.
In ZLE that is `getkeybuf`, which takes each byte of a key. In Readline it is `rl_read_key`, which
takes each key the editor reads, and `_rl_input_available`, the check Readline makes before it
reads a key it expects to find. When a byte is an Escape, the reader looks at the bytes the
terminal has already delivered. If they are a whole answer of the broker, the reader takes all of
them, reports itself idle again, so the worker can prove a fence, and reads on. If an answer starts
at a later Escape in those bytes, behind a key the person pressed, the reader takes that answer and
leaves the key. If they are not an answer, the reader gives every byte back, in order, and the
editor decodes the key as it always did. The bytes given back are still the person's: the reader
does not report them as keys the editor pushed back, so an end-of-input gesture among them is
still a gesture.

Readline asks whether input is waiting in several places, and the code that asks goes on to read a
key it expects to find. If the only input were an answer, that read would drop it and then wait, so
text the person had typed would not be drawn until the next key, and a vi user's Escape would not
leave insert mode. The check drops the answer first, and asks again for what is left of the time
it was given.

- **What counts as an answer.** The device-attributes, status, cursor-position, mode, window and
  keyboard-protocol reports (control sequences), the version, setting, capability and tertiary
  device-attributes reports (device-control strings), and the colour and clipboard answers
  (operating-system commands), each in the 7-bit form the broker writes and each recognised by its
  shape and never by a value in it. A cursor position on the first row with a column from 2 to 16 is
  also what a function key sends with modifiers, so it is left to the person.
- **Nothing waits.** The reader acts on bytes that are already there. A lone Escape, a vi user's
  mode key, goes straight to the editor, and a key typed in the same write as an answer, before or
  after it, reaches the editor whole and in its place. A read that waits for the rest of a key
  keeps its limit: the `KEYTIMEOUT` that Zsh took when the line began runs from the start of the
  wait, and an answer taken out of the way does not start it again. A Readline check with a time
  limit asks again for the time that is left, and a Readline wait with no limit stays one. The
  longest run the reader follows is 480 bytes.
- **When an answer still reaches the line.** An answer the terminal delivers in two parts is the
  exception: the first part has gone to the editor as keys before the second arrives, as it did
  before. A burst of answers larger than the terminal's input queue, such as a request for 32
  capability names, comes in parts. Zsh widgets that read a character directly (`vigetkey`,
  `getfullchar` and `getzlequery`: the vi `f`, `t` and `r` commands, `zap-to-char` and the
  completion question) do not go through `getkeybuf`, so they still take an answer. Bash drops it
  at those reads too. With `BAUD` set, Zsh redraws the line only when no input is waiting, so text
  typed in the same delivery as an answer is drawn with the next key, as it was before the answer
  was dropped. A vi user's Escape can arrive in one delivery with only the first part of an
  answer. The reader gives that part back to its buffer, so Readline takes the Escape for the start
  of a key. If the rest of the answer arrives in the moment before Readline reads the next key, the
  reader takes the answer out and the Escape waits for the next key before it leaves insert mode.
- **Pastes.** Inside a bracketed paste the reader leaves the bytes alone, and so it does in a
  quoted insertion. Readline reads some pasted text again key by key: text pasted in vi replace
  mode, and the rest of a paste whose first byte is the target of a character search, a
  replacement, the motion after a vi operator or a key after a numeric argument. The patch marks
  that text as pasted when Readline puts it back; the reader examines no Escape in marked text and
  follows no run into it, and a byte of it is never the end-of-input gesture. A byte that Readline
  gives back keeps the mark it had when Readline took it, also when it gives several back in a row
  after a key sequence fails, with a key typed behind them. A paste into a Readline search or a
  command name (`C-r`, `M-p`, `M-x`) is found whole: the bytes of its opening that the reader read
  ahead are counted with the terminal's.
- **Where it applies.** The root shell of a session, at the prompts the shell draws, primary and
  continuation. In `vared` and `select` (Zsh) and in `read -e` (Bash) the program that is reading
  may have asked, so the reader leaves the bytes alone. A Zsh `read -k` in a widget never goes
  through the key lookup at all.
- **What the fence sees.** An answer the reader has taken counts as read, so a fence the worker
  proves afterwards is over the line as it was, which the answer did not touch.

### fish

fish 4.x is a Rust shell, so the reader's own half of the bridge is Rust beside the reader and the
shell-independent core is the same C every other package compiles. The published patch set does
four things:

- The bridge's endpoint joins the reader's own `select` set, so a fence, a cancellation or a launch
  that arrives while the reader is blocked is answered then rather than at the person's next key.
- The mailbox is read at every key-sequence boundary: after one complete sequence has been resolved
  and before its binding runs, which is where the reader is between operations. Every wait the
  reader can be in watches the endpoint alongside the terminal: the wait for a key, the wait for
  the rest of a character and the wait for the rest of an escape sequence. It watches for room to
  write while an answer is still going out, and the two waits inside the reader's own decoding
  give up what they are waiting for when a takeover ends them.
- The end-of-file decision is a **named binding**, `kr-eof-decide`, in the reader's own command
  table. The guarded entry under `conf.d` puts it on the configured gesture once the person's own
  configuration has run, in every bind mode the shipped bindings use, keeps whatever was bound
  there in each of them, and runs that outside the detach condition. The decision carries the key
  the reader decoded rather than the byte the terminal sent, so a gesture that arrived as a whole
  escape sequence is still one key. A person who binds the gesture key afterwards takes it back,
  which is theirs to do.
- A cancellation ends a pending key wait through the reader's own interruption path, which returns
  the part-read sequence, handles the interruption and leaves the edit buffer exactly as it was. It
  settles at the boundary the reader comes out at rather than the one it was asked in, and reports
  the bytes it dropped.

The states the detach condition excludes are read from where this reader actually keeps them. Its
vi bindings hold a count and a pending operator in the shell's own variables and in the `operator`
bind mode, and both are reported and both hold the partial-key queue. So do the first bytes of a
character the decoder has not finished and characters the reader has taken from the terminal and
not yet put in the buffer. One thing this reader does not have, and the package says so rather than
claiming it: a quoted insertion of its own. `get-key` waits for a literal key in the same way and
the bridge reports that state, so a package that binds it is covered; nothing binds it by default.

The buffer's revision is the reader's own edit generation, so a binding that changes the line and
puts it back has changed it twice; a directory change counts wherever `PWD` is set, for the same
reason.

The gesture follows the terminal's own end-of-file character, read from the modes the shell hands
to the programs it runs. The reader holds the terminal in the shell's own modes while it reads, and
those keep their own control characters, so a `stty eof` of the person's own lands there and takes
effect at the next prompt.

### PSReadLine

This package rebuilds no shell. PSReadLine is the editor the person already has, and the module
binds into it: it wraps the host's own read-line entry point for the reader's boundaries, wraps the
editor's own operations so the reader has a boundary to answer at and the states they wait in are
observable, and puts its end-of-file decision on the configured gesture in front of whatever was
bound there. A handler the person wrote themselves is left exactly as it is, identified by what the
editor holds rather than by the name a handler carries, and the editor's own binding is put back on
each key the module took when it is removed, except where the person has since bound that key
themselves. Four things hold for the key the gesture is on and for no other. The module binds its
decision there in front of whatever was bound, the person's own script included, which it runs
outside the detach condition. When the decision comes off that key it puts back what it found only
while the key is still the module's decision, so a binding the person made on the key since stays
theirs, and a script of theirs goes back with the description the editor gave it. In the Emacs edit
mode and in the Vi insert table the editor has an operation on Ctrl+d, which the module wraps like
any other bound key before it binds the decision, so what it finds there is its own wrapper. The
wrapper goes back on the key when the decision comes off, and removing the module then puts the
editor's operation back on it. And the module moves its decision to a changed gesture's key when it
promotes the change, which is the first end-of-file decision at the prompt the change names or after
it, or the next prompt's entry while the bridge is registered, whichever comes first, and not when
it reports the change: until then the new key has no decision on it. The press of the old key that
promotes the change runs what stood on that old key, which the module reads before it decides, and
not what the new key held. A key that held nothing does what the editor does with an unbound key:
the character the press carries goes into the line, and a press that carries none does nothing.
Whatever runs gets the key information of the press that happened. The press that promotes a
disabled gesture runs what stood on its key in the same way.

The Vi edit mode has two key tables, and the module binds into the insert table only: the editor
puts a binding made without `-ViMode` there, and the module wraps none of the command table's keys,
which the editor lists in angle brackets (`<Ctrl+d>`). In the command table, which Escape opens,
Ctrl+d stays the editor's own `ViAcceptLineOrExit`, which ends the shell at an empty line, and no
key of that table takes the decision or reads the mailbox. A lookup of a key that both tables bind
returns both entries, except for Escape, whose command table entry is `Ignore`, and the module takes
the entry that is spelled as the key itself, which is the insert table's.

What it pins is a range rather than a release: PowerShell 7.4 or later with PSReadLine 2.3.4 up to
3.0, with one limit on Linux and macOS: the module reads the .NET runtime's decoder, a field that .NET 9 and
later have and the .NET 8 of PowerShell 7.4 has not, so a 7.4 host there is refused as
`runtime_reader_unreadable`. The module declares the versions it found in its handshake and the worker refuses an editor
ABI it was not qualified for. The module also refuses a PowerShell release below the first fixed release of the advisory
against PowerShell itself that its own list holds, naming the advisory and that release
(`powershell_release_affected`; `docs/shell-integration/upstream.md` names the advisory in its
table of sources and assesses every other advisory without the module refusing a host for it). The module makes that refusal inside the shell, which then sends no hello, so a managed create learns of it when the qualification bound runs out; the words it ends with name the entry and the publish command, and the publish names the advisory. On Linux and macOS it does the same for a .NET runtime below the fixed one of the advisory that lists the platform, and it refuses a runtime that describes itself in words it cannot read (`powershell_runtime_unreadable`) rather than taking it as clear. A build that does not keep the reader's own key queue where this
package was qualified to find it is refused with a named error rather than registered.

Section 7 says this package does not claim that the stock public API has an asynchronous editing
method, and that is exactly what it cannot do:

- **The reader is reached when it steps.** The module's queue is serviced on the reader's own
  thread, after each of the editor's own operations has run: every chord the editor has a binding
  for, except the keys of the Vi command table, goes through the module, which runs the editor's
  operation and then reads the queue, unless the editor's own key queue still holds keys, which go
  first. The read-line entry reports the reader and reads the mailbox once, before the editor's read
  starts, and the editor clears its buffer when its read starts. A launch the module reads there is
  refused: with `revoked` when its revocation has arrived, with `fence_invalid` or
  `not_primary_reader` when its fence or the reader no longer fits it, and otherwise with
  `editor_left`, because a line installed before the read would never run. A launch quotes the
  fence of the read it was made for, and the worker publishes this read's fence only after the
  reader has acknowledged one, so what the module reads there is a launch for the read before.
  A launch that arrives while the module waits for the worker's answer to the entry (below) is
  read at the first boundary after the editor has started, and is refused there by its fence or
  the reader it names.
  Outside Windows the entry does not report the reader idle. The first idle report of a read
  comes from the handler of a key the module has queued for the editor, or, where it queues none,
  from the first key that reaches one of its boundaries, which runs once the editor has started
  (see the cursor reply, below). A key the person
  bound to a script of their own is theirs and carries no boundary, and an ordinary
  character goes straight to the editor's own insertion, so a request that arrives at a parked
  reader is answered after its next bound key that leaves the editor's queue empty rather than
  immediately; in the Vi command table that is a bound key of the insert table or the next read-line
  entry. Until then the reader's last idle report is what the
  worker has to go on.
- **A launch is installed where it is decided and accepted at the next step.** The decision, the
  state check and the installation all happen on the reader's thread, inside the fence, at a point
  where the reader is between operations: a key of the person's that has been read and not yet run
  is never one the launch goes in front of, except the end-of-file key, whose handler reads the
  mailbox before it decides that key, so a launch already on the endpoint is installed ahead of it.
  The editor's own accept is what ends the read, and it ends it when the operation the module
  answered from returns. The module asks for that accept only while the editor is reading, because
  the editor clears its buffer when a read starts and a line installed before then is one nobody
  would run.
- **A cancellation ends nothing here, and says so.** Every operation that waits for another key
  runs this editor's own read loop, and nothing of the module's runs on the reader's thread while
  one is running, so a cancellation arrives after the operation it was meant for has finished or
  not at all. The report names nothing ended, discards nothing and leaves the line alone; the
  worker then withholds the fence until the reader's own queues drain, which is the fail-safe
  answer.
- **The key queue is the editor's own.** The reader's key queue is read directly, under the version
  range this package was qualified against. Asking the console whether a key is available instead
  would take the lock the editor's own read is holding, and the reader would wait for itself.
- **The proof here is the editor's own key queue and the runtime's reader.** The editor decodes
  the terminal's bytes inside its own key read, where nothing of the module's runs. What the module
  reports is the editor's own key queue, the operations it is inside, and, outside Windows, what
  the .NET runtime has read from the terminal and not handed over: the characters of its buffer, the
  keys it has made, the bytes its decoder holds for a character not yet whole, and whether the
  terminal's queue holds anything. A sequence the editor has begun to decode and not finished is in
  none of these, so the queue proof here is as good as the editor's queue and the runtime's reader
  and no better. A fence asked while the reader is blocked on a key is answered at the next point
  where the module reads its mailbox (the first point above), against the state it has then.
- **The buffer belongs to the read that is in progress.** Between one line being accepted and the
  next read starting, the editor still holds the line that has gone; the module reports the buffer
  it is about to have, which is empty, and does not read the line that has gone as that buffer.
- **Bytes ahead of the cursor reply are read as part of it.** After its prompt the editor asks the
  terminal where the cursor is (`CSI 6 n`), and the .NET runtime reads the reply from the same
  input as everything else the terminal sends, one byte at a time. It anchors on the first `;` and
  joins every digit up to the `R` into the column, so bytes that come ahead of the reply change the
  number: three answers to a device-attributes query (`CSI ? 62 ; 22 c`) ahead of a reply give a
  column of 226222621, and the editor then throws `ArgumentOutOfRangeException` when it places the
  cursor and stops answering. The broker is the only responder and answers the cursor question
  itself, and the response lane writes replies in the order of their queries, so the reply to a
  query asked after the cursor question never goes ahead of the cursor reply. The reply to an
  earlier query can, and the host holds it: from the moment the worker applies the registration of
  a read of a PowerShell root off Windows until a cursor report is queued for the terminal, the lane
  lets the cursor report out first and every other reply waits behind it, in the order of the
  queries, without being dropped (the terminal document, "The cursor report a root editor waits
  for", has the rule and what it does to a reply's deadline). The hold ends at the first cursor
  report, at the reader's idle report, when the editor leaves, when the integration is lost and when
  the session closes. Nothing is held on Windows, or for Zsh and Bash, which ask no cursor question,
  or for Fish, which asks one in a write with two other questions and reads the three answers in
  order. What the host cannot hold is a reply that the writer has taken (one that waits at the end
  of the writer's queue behind a fence frame it has not written is passed by the report) and a reply
  already in the terminal's input when the editor asks, such as the answer to a query of a program
  that ended before it read it. The module narrows both, in the Emacs edit mode. The read-line
  entry waits for the worker's answer to the entry before it starts the editor, for the answer
  budget at most: the entry and the terminal's output reach the worker on two paths in no fixed
  order, and an editor that began at once could ask its question before the worker had applied the
  entry, which would be answered before the hold began. A worker that does not answer inside the
  budget costs it once, and the read starts without the hold being in place; no later entry waits
  while that answer is owed. Then, before the editor starts, the module reads the keys the terminal
  has already delivered with the console's own read, drops each host answer in them as the chords
  drop one in the editor's keys (the next item), and puts every other key into the editor's queue,
  in the order it came, behind its own key. A run that proves to be no answer gives its Escape and
  introducer to the editor, and the module looks again from the key after them, because an Escape
  among them may start an answer of its own. If a read fails part way, the editor still gets every
  key the module had taken. Nothing is waited for there, and it takes what is in the
  input when it reads: an answer that arrives later, or in two parts across the read, is not taken.
  A reply the writer had taken when the entry was applied is normally written by the time the
  worker's answer arrives, and is then in the input the module reads; one the writer has not yet
  written by then, because its thread has not run or the terminal's input is full, is written ahead
  of the editor's reply. In the Vi and Windows edit modes the module reads nothing, as the next item
  says: an answer already in the input when the editor asks joins the editor's reply there, as it
  did. Where the person has bound one of the chords, or the Escape key, since the module bound its
  own, the module reads the keys and gives every one of them back to the editor, so the answers
  reach it as keys there. What the module controls is when the reader first reports its queues clear. A
  fence proved before the editor has asked its question comes before the reply, and an answer the
  host writes behind that fence lands ahead of the reply and joins it: the runtime takes the
  answer's `ESC [` and its first `;` for the start of the reply and its digits for the position,
  and gives the other bytes back as keys. Some of the answer then reaches the line, and the fence
  the reader proves next is over a line that is not empty. So outside Windows the read-line entry
  queues a key of the module's own in the editor's key queue (`Ctrl+Alt+F24`, which no terminal
  sends and which the module binds where nothing is bound), and the reader reports itself idle
  from that key's handler. The queue is not clear until the editor has run the key, which it does
  after it has asked where the cursor is and read the reply, and before it reads a key from the
  terminal. No fence is proved before then, so an answer written behind a fence is behind the
  reply. The Windows console has no cursor question in its input. The module queues the key only
  where that cannot change what the person's keys do. It queues none into a queue that already
  holds keys: a key the person typed ahead is first in it, and the module's key behind it could be
  taken as the second key of a chord they began with an Escape. It queues none for a read that
  starts in the Vi command table, which happens after a line cancelled from that table and has
  nothing bound on the key. It queues none for the read after a line accepted with
  accept-and-get-next: the editor loads the next history entry into that read and carries the
  person's history search over to it, and any key it runs ahead of the person's ends the search. In
  those reads, and where the key cannot be bound or queued, the entry reports nothing: the reader
  reports itself idle from the handler of the first key it runs, which is after the editor has
  asked, so a launch into such a read waits for that key. A queue that holds keys is not clear
  either, and the editor asks where the cursor is before it runs them. On Windows, where the console
  has no cursor question in its input, the entry keeps its own idle report. The module takes its own
  key out of the queue when it goes.
- **A host's answer is dropped before the editor puts it in the line.** The host answers a question
  an application asked the terminal (its attributes, a colour, its version) in the terminal's input,
  and the answer can reach a prompt with nothing typed at it. The runtime has no key for the
  sequence, so the editor gets an Escape, the character that introduces the sequence, and each
  character after it as keys of their own, and would put them in the line and draw each one. In the
  Emacs edit mode, where Escape is the prefix of two-key chords, the module binds `Escape,[` (a
  control sequence), `Escape,]` (an operating system command) and `Escape,P` (a device control
  string) wherever nothing is bound. Each handler reads the rest of the sequence with the editor's
  own read of the next key and drops it before anything is drawn. A control sequence ends at a
  character from `@` to `~`, an operating system command at the bell or at a backslash, and a device
  control string at a backslash, because the runtime delivers a string's terminator (Escape and
  backslash) as the backslash alone. The handler reads only keys the terminal has delivered and
  never waits for one, so an Escape and a bracket a person pressed take nothing from what they press
  next. The first byte of a character that has not come whole is no key yet, so the handler ends
  there and the editor reads the character when it arrives. A first byte still in the terminal's
  own queue counts as a key, because the runtime says only whether that queue holds anything; a
  terminal sends a character in one write. A key no reply holds, a control
  character or the Escape of something else, ends the drop early and goes back to the front of the
  editor's queue. When the handler ends the reader reports itself idle, so a fence the answer
  withheld is asked for again. The module drops any such sequence the runtime has no key for,
  whoever sent it. The Vi and Windows edit modes bind Escape
  alone to an operation that must run at once, which a chord on Escape would delay, so no chord is
  bound there and an answer still reaches the editor as keys, which in the Vi modes run as commands.
  An Escape and a bracket that end a read reach the editor as the bracket alone, so a reply that a
  read splits there reaches the line. The chords come off with the module, except any the person has
  bound since. An editor with no read of the next key that the module can use is refused as
  `psreadline_key_read_unreadable`.

Running the module on Windows, where the endpoint is a named pipe and the console has no line
discipline to name an end-of-file character, so that the module reports the gesture as disabled at its
first prompt, is qualified separately.

## The scenarios

`fixtures/shell-bridge/` holds 41 scenarios, one JSON file each. Every file names what it
demonstrates, the requirement rows it covers, the shell packages that must reproduce it, and the
exact outcome of every step, including the error codes and the hint text as literals. Three script
kinds drive the three decision points: `handshake` drives the handshake and the activation decision,
`fence` drives the state machine one stimulus at a time at a stated clock reading, and `pre_eof`
drives the decision inside the bridge. The reader thread's own launch checks are driven through each
real reader by the package suites.

```bash
# Replay every scenario against the contract.
cargo test -p kr-shell-integration --test harness

# Rewrite the scenarios after a contract change, and check the committed ones.
cargo run -p kr-shell-integration --bin kr-shell-fixtures
cargo run -p kr-shell-integration --bin kr-shell-fixtures -- --check
```

| Scenario | What it shows |
| --- | --- |
| `handshake-accept` | Each package's qualified declaration registers, and the accept tells it to unexport the bootstrap values |
| `handshake-reject` | Every named qualification error, and the two reasons a starting shell does not attempt the handshake |
| `enter-fence-acknowledge-detach` | The whole path from reader entry to an attributable detach |
| `detach-condition-exclusions` | The eligible case and each of the ten exclusions |
| `takeover-partial-escape`, `takeover-quoted-insertion`, `takeover-vi-motion`, `takeover-incomplete-chord`, `takeover-macro` | A takeover during each kind of incomplete operation: the cancellation and what it ended, the reader's own discarded bytes, a withheld fence while a queue still holds input, a retry at the idle callback, and the edit buffer intact |
| `takeover-destructive-cancellation` | A cancellation that lost the buffer, the fence the worker therefore withholds, and a report from a reader it did not ask |
| `takeover-receipt-superseded` | A departure that supersedes a takeover's cancellation, the receipt that closes as unknown rather than taking the departure's count, and a report that names another reader than the one asked |
| `two-outstanding-confirmations` | Two unresolved transactions, each keeping its own answer |
| `attachment-removed-during-exchange` | An attachment that goes away mid-exchange, taking the exchange and its lease with it |
| `deadline-meets-departure` | A hold that expires at the same moment as a removal or a closure, and input from an attachment that is no longer the holder |
| `detach-at-the-launch-deadline` | A gesture that arrives as the launch hold expires, with the detaching attachment's held input discarded rather than released |
| `integration-lost` | A session that loses its hooks, and one whose root shell was replaced |
| `timeout-editor-entry`, `timeout-takeover`, `timeout-launch` | The 250 ms release in each of the three places it applies, including an answer that arrives late with no timer stimulus first |
| `launch-installed` | A launch the reader installs, and the accepted line attributed to the client that asked for it |
| `launch-confirmation-lost` | A revoked transaction whose confirmation never comes, and the unknown outcome the caller is told |
| `launch-cancelled-by-leave`, `launch-cancelled-by-prior-input`, `launch-cancelled-by-lease-change`, `launch-cancelled-by-buffer-revision` | The four ways a launch is cancelled, which error each one is, and the held input released when the reader leaves |
| `launch-refused-outside-the-primary-prompt` | A launch asked for at a reader that is reading a continuation line: the worker refuses it itself, and the fence stays as it was |
| `detach-during-launch` | A valid gesture while a transaction holds the fence: the launch loses it and the detach goes through |
| `eof-stale-fence`, `eof-missing-fence` | A detach the worker refuses, and a gesture the bridge consumes with one hint per prompt |
| `eof-repeated-after-detach` | A repeated gesture that cannot adopt the next attachment's identity, and the hint a refused detach prints |
| `eof-after-detach-succession` | No new fence until the old queues drain, and the next attachment's own fence when they do |
| `veof-change`, `veof-disabled`, `psreadline-chord-gesture` | A reassigned gesture taking effect at the next prompt, a terminal with no gesture, and a gesture the accept names as a chord, which the contract carries and the worker does not send |
| `acceptance-mixed-context` | A recorded origin, a mixed one and an unverifiable one, what `kr detach` resolves to in each case, and a lease change that does not move it |
| `acceptance-read-builtin` | Input a running command reads through the line editor: it is accepted like a line and is not one, so the record stays with the line that started the command and an unqualified `kr detach` still belongs to the terminal that line was typed in |
| `editor-leave-boundaries` | The five reader boundaries a leave is reported at, and a stale leave that is ignored |
| `retry-at-entry-and-leave` | A retry at the reader's next entry, and a leave that releases what was held |
| `interrupt-bypasses-the-hold` | An interrupt that is not held, and the two ways it is refused |
| `outside-state-bypass` | A lease change and input outside a registered root editor, waiting for nothing |
| `closing-rejects-input` | Closing, and what it refuses |

A package's own tests read these files rather than restating their expectations, so a package and the
worker are checked against one corpus instead of against each other.
