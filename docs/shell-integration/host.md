# The host side of the root-editor contract

`docs/shell-integration/README.md` is the contract as a shell-package author reads it: the frames,
the reader-thread rules, the state machine and the scenarios. This is the other half. It describes
what the worker does with those rules (where the endpoint is, how a bridge is admitted, what drives
the machine, and what a launch actually goes through) and it is the document to read before changing
any of it.

## The endpoint

Each session has one endpoint, bound before the root shell starts.

On Unix it is a socket file in the environment's runtime directory, which is owner-only (`0700`) and
is checked rather than repaired: one that is group-readable, owned by somebody else or reached
through a symbolic link is refused, because the host cannot tell whether it was widened by accident
or by someone else. The socket itself is `0600` and is removed when the session ends, and only if it
is still the same socket this session bound.

Its name is `b` and six characters of the session identifier, so the host adds one separator and
seven characters to whatever runtime root it is installed under. That is not brevity for its own
sake: a Unix socket address is copied into a fixed array of 104 bytes on the tightest platform, and a
runtime root inside a temporary directory already spends most of it. Six characters are a name rather
than an identity, so a second live session whose identifier begins the same way is given another name
of the same length; the whole identity is in the descriptor either way.

On Windows it is a named pipe, `\\.\pipe\kalareach-<uid>-<session>-shell-bridge`. The pipe namespace
has no directory permissions to inherit, so the pipe carries an owner-only access-control list
instead. The namespace is also shared by every account, so another account could create that name
first. The shell's client therefore opens the pipe for identification only and, before its hello,
reads the pipe's security descriptor as the kernel stores it: the owner has to be the shell's own
user or the owner its new objects receive, the list has to be protected, and every entry that grants
access has to name one of those two or an account that already holds the machine. Any other pipe
gets nothing from the client, and the shell carries on without integration, as it does when the
connect fails.

The shell is told where it is through two reserved variables, and only those two:

| Variable | What it carries |
| --- | --- |
| `KR_SHELL_BRIDGE` | The endpoint, exactly as the worker bound it |
| `KR_SHELL_BRIDGE_SECRET` | 32 random bytes, unpadded base64url, generated for this session alone |

Both come from the worker. A creator's environment snapshot cannot preload either: every name
beginning `KR_` is dropped from the snapshot before the shell's environment is built. Both leave the
exported environment as soon as the handshake succeeds, so a child process started afterwards
inherits neither.

The host owns more names than those two. Before the shell's environment is built, the worker drops from a creator's environment every name the host owns: the names that begin `KR_`, the variables that name the creator's terminal emulator (`ITERM_SESSION_ID`, `TERM_PROGRAM`, `WT_SESSION` and the others), the variables that describe the creator's own terminal and shell (`TERM`, `COLORTERM`, `SHELL`, `SSH_TTY`) and the desktop's variables (`DISPLAY`, `WAYLAND_DISPLAY`, `XDG_RUNTIME_DIR` and the others, which come from the execution context). Names are compared as the platform compares them, so on Windows `Kr_Session` goes the way `KR_SESSION` does, and on Linux and macOS a creator's `kr_session` is a variable of its own and stays. A configuration is stricter. It refuses an addition that names any of these in any letter case, on every platform, so no configuration can add what the host owns.

A creator's `TERMINFO` and `TERMINFO_DIRS`, and a configuration's, are not among the names the host owns. Where the worker has a terminfo database of its own, which Windows never has and a Unix worker may fail to write, its database comes first and the two follow it. Where it has none, they stay as they were sent.

## Being admitted

Three things happen when a bridge connects, and only the last of them decides anything.

1. **The kernel is asked who is calling.** The listener has already refused another user; the host
   then reads the connecting process and its start identity from the operating system. Nothing in
   the hello contributes to that answer.
2. **The proof is verified.** It is HMAC-SHA-256 over
   `CBOR(["kr-shell-bridge/1", session_id, endpoint, shell_process, integration_version])` under the
   bootstrap secret. The host rebuilds that transcript from what *it* knows (its session, its
   endpoint and the root process it launched) so only the integration version comes from the hello.
   The comparison is constant time, and a tag that is not exactly 32 bytes fails without one.
3. **The contract decides.** `contract::transport::decide_handshake` compares the observed process
   with the launched root shell and with the hello's own claim, then reads the verdict above, then
   the declaration. Its order is what names the refusal: a child that inherited the bootstrap values
   is refused as a different process rather than as a bad proof, whichever identity it claims.

A refused bridge is told which named reason it was refused for and the connection ends. It is not a
loss: nothing was registered, so the session has nothing to lose.

## The phase a session is in

Section 7 separates authentication from qualification, and the difference decides real behaviour.

| Phase | Input | Fence | Launch | Attribution | Eligible Ctrl-D | Ready |
| --- | --- | --- | --- | --- | --- | --- |
| `unauthenticated` | no | no | no | no | consumed with the hint | no |
| `authenticated` | yes | no | no | no | consumed with the hint | no |
| `qualified` | yes | yes | yes | yes | detach | yes |
| `degraded` | yes | no | no | no | consumed with the hint | no |
| `terminal_only` | yes | no | no | no | the shell's own | no |

The Ctrl-D column describes a key the bridge has a decision on. The PowerShell module has none on the
Vi command table's Ctrl+d, which stays the editor's own whatever the phase (see
[PSReadLine](README.md#psreadline) in the contract).

A session is `authenticated` from the moment its bridge registers and `qualified` from the moment
the integration reports its hooks live, which is after the user's startup files have run. The input
column is enforced where input is accepted: an `unauthenticated` managed session refuses a client's
bytes outright, and from `authenticated` onwards they reach the terminal the moment they arrive,
because no fence is held below `qualified`. That is what keeps a startup profile that asks a question
from waiting for anything.

Before qualification every loss closes the session that was being created and records why: a create
that cannot deliver the managed contract fails rather than succeeding with less. After it, a lost
bridge or lost hooks leave the session `degraded`, and an `exec` to an unqualified replacement leaves
it visibly `terminal_only`. An explicit compatibility retry is a new create request.

## What drives the machine

`contract::fence::FenceMachine` is the single source of fence and detach truth. The worker's driver
adds three things to it and nothing else.

* **The clock and the timer.** The machine takes a reading; the driver supplies it from the
  suspend-aware continuous clock and arms one timer at the machine's own `deadline()`.
* **The phase gate.** Below a qualified session the reader's boundaries are answered and recorded
  and no exchange begins; a launch is refused before the machine sees it; an accepted line is
  recorded as unverifiable rather than attributed.
* **The bytes.** The machine names batches of input; the driver holds the actual bytes and hands
  them to the terminal's writer in the order the machine releases them.

Every consequence is one of the machine's own actions, carried out in the order the outcome lists
them. There is no second state machine and no heuristic fence: nothing in the worker proves a fence from
a prompt, a timestamp or a byte count, and a count of the host's own queued answers can only withhold
or invalidate one.

A loss that leaves the session below `qualified` is followed by an `editor_left` stimulus naming the
reader the bridge last reported, so the machine deregisters it. Without that the machine would keep
a registered editor and start another exchange at the next lease change, and a session the phase says
is degraded would publish a fence and hand out a detach proof it cannot stand behind.

The stimulus and everything that came of it happen under one session lock, and the actions are
carried out as one list, front to back, including the frames for the bridge. Releasing the lock
between the two would let another writer put a batch in front of one the machine had just released;
grouping the actions by kind would tell the bridge a detach had happened before the attachment was
gone, or interrupt an application before the launch that interrupt revoked had been called off.

The driver tells the machine about every byte the host puts into the terminal, not only a person's. The host's answer to a question the application asked holds no lease and is never held behind an exchange, so it can reach the reader after the reader has proved its queues clear. The driver tells the machine about those bytes by giving them to it as a `host_reply_queued` stimulus when they are queued, before anything the machine publishes because of them. If those bytes arrive while an exchange is in progress, the driver withholds the corresponding fence from publication. If they arrive after the fence has been published, the driver invalidates the fence, and a launch reserved on that fence is revoked as queued prior input. Either way, the reader's next idle callback asks again, and its own snapshot accounts for the bytes. The Zsh, Bash, Fish and PowerShell readers count the unread bytes of the terminal in that snapshot. The PowerShell reader on a Windows console counts only the keys its editor has queued, so input still in the console's queue is in none of its counts, and a fence over it does not wait for it.

An answer the writer has not written when an exchange begins is reported again as that exchange's own. The session raises a count of such bytes when it queues an answer. The writer lowers it by the answer's bytes in each piece it writes to the terminal, and by the rest of an answer it drops. A person's own bytes never change it. The writer lowers the count after the write returns, so an exchange that begins between the two steps is withheld for bytes the reader already has. The reader asks again at its next idle report, and a reader that reports idle only once until the next key asks at that key. The writer lowers the count in that order on purpose, and the order stays. The writer drops an answer whose response lane deadline passed while it waited for a terminal that would not take it, before its first byte and never part way through.

| Action | What the worker does |
| --- | --- |
| `ask_fence`, `send_launch`, `cancel_native_operations` | One request on the bridge, which the reader thread answers |
| `hold`, `forward`, `release`, `discard` | The batch waits, is written, is written in arrival order, or is dropped and counted |
| `publish_fence`, `withhold_fence`, `invalidate_fence` | The bridge is told, because it cannot infer any of the three |
| `emit_editor_busy` | An `editor_busy` attachment event to the client whose keystrokes waited |
| `acknowledge_lease_change`, `close_takeover_receipt` | The takeover receipt: what the worker discarded, and what the reader did |
| `remove_attachment`, `acknowledge_detach`, `reject_detach` | The empty-prompt gesture's outcome |
| `install_launch`, `reject_launch`, `revoke_launch`, `late_installation` | The launch transaction's outcome, and what is recorded beside it |
| `interrupt`, `refuse_interrupt` | The configured native interrupt, which bypasses the hold |
| `record_acceptance` | The origin a detach with no attachment identifier resolves against, and the capability minted for that line |
| `retain_acceptance` | Input a running command read through the editor: the record and the capability both stay with the line that started it |

## The takeover receipt

A takeover reports two counts, because they are two different things.

* What the **worker** accepted from a client and never delivered: its own queue, the batches the
  machine was holding, and an incomplete paste delimiter. This is the `discarded_bytes` of the
  `input.acquire` answer.
* What the **reader** discarded from its own queues when its incomplete operation was cancelled.
  That answer arrives later, so the session's own receipt records `pending` while the reader has
  been asked, `known` with the count when it answered inside the hold, and `unknown` when the hold
  ended first or a departure superseded the cancellation. It is never a zero nobody measured, and it
  is the session's record rather than a field of the `input.acquire` answer.

## `shell.launch`

The caller's answer is the reader's word. The sequence is:

1. The mutation is admitted on the ordinary receipt path: the terminal-input right, the current
   input lease held by this connection's own attachment, a session whose mode claims the managed
   editor, and a qualified phase.
2. Inside the session boundary the machine reserves the current fence, holds later input, and the
   request goes into the reader's mailbox with the worker's own recorded working-directory revision
   and a reader budget of 200 ms.
3. The boundary ends there. The caller waits outside it, so a transaction does not hold every other
   mutation on the worker behind it.
4. At the deadline the worker revokes the transaction, releases the held input in its original order
   and emits `editor_busy`. It does not answer the caller: only the reader knows whether it installed
   anything.
5. The answer is what the reader said. The installed result when it installed one; `DRAFT_CONFLICT`
   when the reader's own buffer, prompt or working directory had moved under it; `EDITOR_BUSY` when
   the transaction could not be held; and `OUTCOME_UNKNOWN` when the reader can no longer answer at
   all.

The wait happens on a task of its own rather than on the connection's read loop, so the same client
goes on typing, interrupting and detaching while its launch is with the reader.

Because the outcome is not known when the boundary ends, the receipt is settled when the reader
answers. A reader that proved it installed nothing settles the receipt as `refused`; only an answer
nothing can give any more settles it as `unknown`. The dispatch marker was committed before the
request reached the reader, so a crash in between also leaves it `unknown`, which is exactly what a
command that may be in the editor is. A caller that repeats an `OUTCOME_UNKNOWN` action under the
same identifier is given the retained receipt rather than a second attempt.

Nothing is ever written into the pseudo-terminal for a launch. There is no wake marker, no launch
string and no private key injection; a bridge that offers key injection is refused registration.

### Quoting

The reader quotes the argument vector, on its own thread and in its own language, so what the
person sees on the line is what runs. `eval` is never used, and neither is `Invoke-Expression`.
Every word is single-quoted, the first one included, because a bare word at the start of a line
could be a reserved word, an assignment or an alias:

| Shell | An embedded `'` |
| --- | --- |
| Zsh, Bash | `'it'\''s'` |
| Fish | `'it\'s'` |
| PowerShell | `'it''s'` |

PowerShell reads U+2018, U+2019, U+201A and U+201B as single quotes too, so each of the five is
written twice: `'it’’s'`.

Quoting fixes the words of the vector, not what the first word runs. In Zsh, Bash and Fish a quoted
first word is still looked up as a command, and a function or a builtin with that name replaces the
program. The PowerShell reader keeps the name as given when nothing can stand in for it, so that the
lookup route still sees the launch, and installs the full path of the application only when an
alias, a function or a cmdlet has the name. If no application has that name, the launch is refused
as `DRAFT_CONFLICT` and nothing is installed.

PowerShell puts the call operator before the line, since a quoted word at the start of a line is a
string and not a program. A command the caller has already quoted for its target shell is
installed exactly as given. The host quotes one thing itself: the path of a package in a startup
entry. It writes a path unquoted when every character is an ASCII letter, an ASCII digit or one of
`.,_+:@%/-`, except that PowerShell quotes a path holding `@` or `,`; any other path takes the same
single-quote rule.

## The launch surface

A client reads `shell.launch.surface` before it offers a launch. The worker answers from the
machine's state and from nothing it asks the reader: whether the editor is verified at an empty
primary prompt, the reason it is not, how the asking connection stands to the session's input, the
shell's name and the commands the host offers. The answer is advice. A launch quotes the prompt
generation and the buffer revision the read named, and the worker and the reader refuse a quote
that went stale before anything is typed.

The answer also says, in `refuses_shadowed_command`, whether the session's bridge asks the shell's
own tables before it installs a launch given as `arguments` whose first element is exactly `command`,
and refuses it where a function, an alias, an abbreviation, a disabled or replaced `command` builtin
or (in Zsh) a hash entry made by hand would change what runs. A launch given as `quoted_command` is
not checked. The member's own text lists what no check covers. The worker reads it from the
integration version the bridge declared at its handshake (version 2 or later has the check), so a
bridge of an earlier version and a session with no managed bridge state nothing, and the member is
then absent. The host sends a `command` launch to a reader that states no check all the same, since
the member is advice. The PowerShell reader resolves the first element as an application: for a
`command` launch that is an application named `command`, and where there is none it refuses the
launch and never takes the prefix away. PowerShell needs the program itself as the first element, and
writes that application's own path where another kind of command shadows it.

How the connection stands to the input is a fact about that connection. A connection that holds an
attachment with the input lease reads `held_here`, which is the only connection a launch is
accepted from. Any other reads `held_elsewhere` while somebody holds the lease and `free` while
nobody does, and a free session is never verified, since no fence stands. `kr status` asks on a
connection of its own that holds no attachment, so it reports `held_elsewhere` or `free` and never
`held_here`.

## Launching the root shell

Managed mode launches a KalaReach-qualified package: the exact binary its reader patch was built
into and the module tree it will load. A package's own files are inside it, and a package that builds
no shell names the host it qualified. Nothing is substituted. A shell no package qualifies is
refused with `SHELL_INTEGRATION_UNSUPPORTED`, by name, before a reservation is recorded and before
anything is spawned. A command line rather than an executable is refused the same way: a
non-interactive script request never becomes an interactive shell.

A package is what `scripts/build-shells.sh` installed, and this host reads that installation rather
than a description of its own:

```
<root>/<shell>/current                            the identity this installation uses
<root>/<shell>/<identity>/kr-shell-identity.json  what the package declares in its handshake
```

`<root>` is the installation's own shell directory, or whatever `KR_SHELL_PACKAGES` names, which is
how a test runs against a package that was just built. `docs/shell-integration/packages.md` is where
the record's own shape is stated; these are the parts a session depends on.

| Field | What it is |
| --- | --- |
| `shell.kind` | `zsh`, `bash`, `fish` or `powershell` |
| `shell.executable` | The shell binary, as the build installed it; for a package that builds no shell, the absolute path of the host it qualified |
| `shell.upstream_version` | The upstream release it was built from |
| `shell.editor_abi` | The editor ABI revision the reader patch was built against |
| `shell.integration_version` | The package's own integration version |
| `shell.patches` | Every published reader patch, with the upstream revision each applies to |
| `shell.modules` | The module tree, with each module's search path and ABI |
| `startup_entry.file` | The file the guarded startup entry sources |
| `flags` | The arguments the shell is started with: an `interactive` list and a `login` list |
| `launch` | What a start adds to the shell's environment (see below) |

The Zsh, Bash and Fish packages rebuild their shell with a reader patch, so each record names its
patches. The PSReadLine package rebuilds nothing and patches nothing: its reader bridge is its own
`KalaReach.ShellBridge` module, so its record names no patch and names that module in
`shell.modules`, at the editor ABI it was qualified against.

That package also holds no shell. PowerShell and PSReadLine are the person's, and the record names
the host it qualified, by an absolute path to a program called `pwsh`, as `shell.executable`. A
session starts that program by that path, never by a search, and the module reports the process it
runs in as the executable, so the two strings agree because the worker started what the record
names. Every other file the record names (the module tree, the startup entry) is the package's own
and has to be inside it; a record that names anything else outside its package, or a host that is
not an absolute path to a `pwsh`, is refused for that shell alone. A Microsoft Store build of
PowerShell is installed under `WindowsApps`, whose programs an account does not start by their path,
so publishing a package for one is refused by name and sessions use `--shell-mode native_compat`.

`launch` is the one place a record reaches the environment of the shell a session starts, and it is
held to two things. `launch.environment` sets the .NET runtime's location (`DOTNET_ROOT` and its
forms for one architecture) to the value the qualification found it at, because the host cannot
start without it. `launch.search_paths.PSModulePath` lists the package's module directories, which
the worker puts first on the list of module directories, once each, with every other entry kept in
the order it had: the module a startup entry imports by name is then the package's own, and a
module of the same name that the person listed first is behind it. PowerShell puts its own user,
shared and `$PSHOME` module folders before a list it inherits, so a module of the same name in one
of those is found first; the handshake then names the module it was given, which is not the
package's, and refuses the session. A record that names any other
variable, a variable the host owns, a value with a NUL in it or a directory outside the package is
refused when it is read. The worker applies the block before it adds the two bootstrap values, and
the shells that ask a question of the host (where a profile is, whether an entry sits among whole
statements) are started with it too.

A package states its record as it was published, as a compiled package states the build it came
from, and a session reads the files it opens from where the package is. A package that has been
moved starts its own module and reports the module tree it was published with, which the worker
expects. PowerShell or PSReadLine updated after a publish is a host or an editor the package did not
qualify: the module declines it, and the answer to the create says to run
`Publish-KalaReachQualification` again.

A hello is checked against the package's editor ABI and integration version, and the rest of the
identity it carries (the executable, the upstream revision, the patches and the module tree) is
recorded whole with the session, which is what its diagnostics report.

The arguments a session starts a package's shell with are the package's own. The record's `flags`
holds one list for the interactive startup and one for the login startup, which the build copies
from the package's pinned manifest, and the worker passes on exactly the list for the session's
mode, in its order. The session decides the mode: login on macOS and interactive elsewhere, unless
its profile says otherwise. A record with no `flags` is refused for that shell alone, and the
refusal names the step that writes a new one, which depends on where the record came from. A
release's own package is replaced by replacing the installed release. A build is made again from
current sources into the root the host read. A PowerShell package that a person published is
published again with `Publish-KalaReachQualification`, from the current `KalaReach.ShellBridge`
module with its `manifest.json` beside the module folder; the publisher of an older module cannot
add the field. In an installed release the refusal names no root, so the publisher writes to its
own default, and that is the release's `shells` folder only if `KR_SHELL_PREFIX` names it. When a
record says it is another shell than the folder it is in, the step is the folder's. A hello does
not carry the flags, because they say how a host starts the shell and not what the shell is, so
nothing compares them with the shell that started.
A package whose recorded executable is no longer where the build put it is still read from its own
directory, so a package that was copied somewhere else is the package that is there.

## Setup

`kr shell status` reports the resolved executable, flags, version, editor ABI, integration version
and mode, and where each guarded entry goes and whether it is there. It writes nothing.

`kr shell install` adds one marked entry per shell to the file that shell actually reads:

| Shell | Where |
| --- | --- |
| Zsh | `.zshrc` inside the configured `ZDOTDIR` when there is one |
| Bash | `.bashrc`, plus the one login file Bash reads |
| Fish | a guarded `conf.d` entry; it loads before `config.fish` and its own activation is deferred until after it |
| PowerShell | the two per-user profiles PowerShell itself names, added to and never replaced: the entry that opens the bridge goes below the prologue of the profile every host reads, and the entry that checks the reader goes at the end of the profile its own host reads |

The entry is delimited by `# >>> KalaReach shell integration >>>` and `# <<< KalaReach shell
integration <<<`, and its body is one line that sources the package's own file. PowerShell's reader check is the one exception, and it is described below. Nothing of the
integration's logic is copied into the user's configuration, so upgrading the package changes what
runs without rewriting anything they own. Nothing replaces `.bashrc`, points a shell at another
`ZDOTDIR`, substitutes an `--rcfile` or disables a profile.

PowerShell's first entry loads the module that opens the bridge. The session takes no input from outside until the bridge has authenticated, so a profile that asks a question before the entry would ask one nobody can answer. `kr shell install` therefore puts the entry in the per-user profile that every host reads, below the parts PowerShell requires to come first. A question that the person's profiles ask, in that file or in the one their host reads after it, is then asked of a shell whose bridge is open. Those parts are the `using` statements and a script `param` block, and where they end is a question about PowerShell's grammar, so PowerShell answers it: the PowerShell this host would launch parses the profile and reports where the last `using` statement or `param` block ends. The entry goes on the next line, and only when the rest of that line holds nothing but whitespace, a semicolon or a comment, because an entry cannot go in the middle of a line without moving what follows it. When no line end follows the prologue, the rest of that line is the rest of the file, and the same holds. A byte-order mark is the file's encoding and belongs to no line. The install refuses by name, and writes nothing, for a profile that has another statement on that line, one with a comment or string that runs over its line end, a signed one, one whose line ends are a lone carriage return, and one that begins with a second byte-order mark. The install never writes to a signed profile, which is one whose text holds `# SIG # Begin signature block` in any case and anywhere in the file, the lines of an entry it would replace included, and one that already holds the entries is no exception. PowerShell's own rules say what a signature is and what text it signs, and a profile whose signature the install mistook would be written into and broken. The install leaves the entries a signed profile holds where they are. A profile that only mentions the words, in a string for example, is refused too.

After placing the entry, the install parses the profile again with the entry in it. It refuses the entry unless the entry sits where it belongs, among whole statements. The entry may add no parse error the profile did not have, and may take none away, because a profile that does not run is not one the entry may start running. Every top-level statement must lie wholly between the entry's two marker lines or wholly outside them, and no statement or block may hold the markers inside it. The entry that opens the bridge must come before every statement of the profile and below its `using` statements and `param` block. The entry that checks the reader must come after every statement. The statements outside must be the profile's own, with the same text in the same order, and so must its `using` statements and `param` block. A profile that already has an error, such as a `using module` for a module that is not installed, does not run and keeps its error. <!-- kr-question-install:begin --> If PowerShell does not start, or does not answer within a minute, the install leaves the profile that it asked about as it was and says so. The same holds where PowerShell ends with an error or says something that is not understood. A profile that the same run wrote before the question that failed keeps its entry. Where this host itself fails (it cannot prepare the folder and the files that a question uses, cannot wait for PowerShell or cannot read the answer), the install also leaves the profile as it was, and it shows the path of the program or the file that this host could not use and the system's error, and no more. <!-- kr-question-install:end --> A question asked in an all-users profile, which an administrator owns and PowerShell reads before any of the user's, still runs before the bridge exists and cannot be answered. The other shells load their reader with the shell itself, and their entry only says, after the user's configuration, that the hooks are live, so those entries stay last.

The second entry checks the reader. It has markers of its own, `# >>> KalaReach reader check >>>` and `# <<< KalaReach reader check <<<`, and it is the last thing in the profile PowerShell's own host reads, which is the last profile PowerShell runs. Because the two entries have separate markers, one file can hold both, as when one profile is a link to the other, and removal takes out each. The entry asks the module whether the host would still call the module's read-line entry point. The module goes in front of that entry point when it loads, so a command of the same name that a later profile defines takes the host's calls away from the module, and the session would stay authenticated and not ready with nothing to say why. The check decides by identity and by text. The command the host would run is the module's own function, the editor's own function, or somebody else's reader. The editor's own function is the very object the editor's module exports, with exactly the text the editor's own file gives that function. The module reads that file, not anything a profile can change, because a profile that ran before the module can replace the function inside the editor's module scope and export the replacement. A function that replaces the entry point, one that wraps the function it replaced, one that calls the editor directly, one made inside the editor's module scope, an alias, and the editor's own function replaced where it lives and exported again are each somebody else's reader. Each is refused by name as `reader_replaced`, through an integration loss that closes the session being created. The loss's detail starts with that name, and nothing the reader sends after a loss that closes the session says the hooks are live. The editor imported again puts its own function back, which is the qualified reader, so the module goes back in front of it. Whether the entry point the module went in front of was the editor's own is decided when the module goes in front of it, and kept, so a profile that imports the editor again beside the module does not turn the editor's own reader into somebody else's. A tool whose setup wraps the read-line entry point has to be guarded on `$env:KR_SESSION` to stay out of a KalaReach shell. A profile that leaves the entry point alone is never asked anything.

The check sees what the profile has done by the time the profile reaches its end. It does not see a terminating error, `return` or `exit` in that profile before the check, text added after the check, or a change made after the profiles have run. A person who edits their profile runs `kr shell install` again to put the check last. The module qualifies the editor when it loads and again when the hooks activate after the profile, because a profile that runs in between can import another one.

PowerShell's profile paths differ by edition, by platform and by whether the user's Documents directory is redirected, so they are not derived: the shell this host would launch is asked for `$PROFILE.CurrentUserAllHosts` and `$PROFILE.CurrentUserCurrentHost`. It says each path as base64 of its UTF-8 bytes, so no code page can change a letter of it, and the answer must be two full paths on two lines, at most 64 KiB. Where no PowerShell is installed there is no profile to add an entry to, and this host does not guess one. <!-- kr-question-profiles:begin --> Where PowerShell is found and the question fails, `kr shell install` writes nothing for PowerShell. The question fails in one of three ways. In two of them the install says so: that PowerShell did not say where its profiles are, because it did not answer within a minute, could not start or ended with an error; or that PowerShell's answer was not understood, because it was too long, or it was not two full paths in the form that this host asked for. Where PowerShell's program could not be started, the first of these names the program, and where it ended with a code other than 0 it names the code; each adds that, if PowerShell was updated since its package was published, running `Publish-KalaReachQualification` in PowerShell qualifies the one this account runs. In the third, where this host itself could not prepare the folder and the files that the question uses, could not wait for PowerShell or could not read the file that holds the answer, it does not say so: it shows the path of the program or the file that this host could not use and the system's error, and no more. The last is a failure of this host and not of PowerShell. The two questions that the install asks about a profile, where the entry goes in it and the check of the profile with the entry in it, end the same three ways: the install names the profile and says that PowerShell did not answer in time, could not start or ended with an error, or that its answer was not understood, and where this host failed it shows the path of the program or the file that this host could not use and the system's error, and no profile. An answer in which PowerShell refuses the profile by name is an answer that was used, and is not one of the three ways. <!-- kr-question-profiles:end --> `kr shell status` and `kr shell remove` ask the same question with a limit of five seconds and go on without an answer: status then lists no entry for PowerShell, and remove works from the paths that the installation recorded. Of all the shells, only PowerShell's profile is read to place an entry, and PowerShell itself does the reading: its parser says where the prologue ends and checks the result.

`kr shell install --nsh-bypass` adds the documented session-local bypass for a known auto-wrapper:
`NSH_NO_WRAP=1`, set only where the worker exported the bridge, which is a KalaReach-created shell.
It changes no other setting of that tool and affects no ordinary terminal.

For every shell but PowerShell, nothing decides where an entry goes by reading what is inside a startup file, and the one text
match made on one is the marker, matched as whole lines: a file that prints or talks about the
marker holds no entry, and removal takes out nothing of the person's own.

For every shell but PowerShell, nothing decides where an entry goes by reading what is inside a startup file. A login Bash reads
exactly one of `.bash_profile`, `.bash_login` and `.profile`, and the entry goes in the first of
those that exists, or in `.bash_profile` when none does. Whether that file happens to run `.bashrc`
is not asked: reading a person's shell text without a shell is guesswork, and a guess that goes the
wrong way leaves a login shell with no integration at all. The two entries share one guard
instead, `KR_SHELL_ENTRY`, so a shell that reads both of them sources the package once. The entry
takes that variable back out of the environment as it sets it, so a shell started inside that one
loads the integration of its own and a startup file that turns `allexport` on does not export it.
The entry in `.profile` is written in the language `sh`, `dash` and `ksh` share, and everything it
does is inside a test for Bash that is not in its POSIX mode, which is what `/bin/sh` is on the
platforms where that file is Bash.

Whether the integration actually loaded is established at run time by the handshake, never by
reading a file back. One read comes before the shell starts, to refuse early: a managed create reads
the record described below and, when no file the record names for the shell holds the entry that
opens the bridge, is refused at once under `SHELL_INTEGRATION_UNSUPPORTED` with the words "run
`kr shell install`", instead of waiting out the qualification bound for a hello that cannot come. A
managed create whose shell starts and never opens the bridge ends under the same code, with the
worker's own reason. A record that cannot be read refuses nothing, and an entry put in a file by
hand has no record until `kr shell install` runs.

`kr shell install` records each startup file it puts an entry in, by the file's exact name, before
it writes any of them, in `shell-entries.json` in the installation's state directory. `kr shell
remove` works from that record and from nothing else: it deletes exactly the marked entry from each
file the record names, wherever an entry would go now that a `ZDOTDIR` or a login file may have
changed, and takes the file out of the record. A file the record does not name is left as it is; one
that holds a marked entry all the same is reported as left. Everything the user wrote stays as they
left it. A signed PowerShell profile is the one file `kr shell remove` does not change, because
taking the entries out would change the text its signature covers. It refuses the profile by name,
says that it is signed and what to do (take the signature block out of the profile, run `kr shell
remove` again, and sign the profile again), writes nothing, and leaves the file in the record for
that later removal. A dry run refuses it the same way.

Either one writes the file beside itself and renames it over, so a full disk or a crash leaves the
configuration as it was rather than half of it. The file beside it is created exclusively, under a
name of that call's own and owner-only from its first byte. A startup file that is a symbolic link
into a checkout is written through: the link stays a link, and the entry lands in the file it names,
whether the entry is being added or removed.

A file that changed between being read and being written is left alone and the change is reported,
because a replacement built on what was read would throw away whatever was saved in between. The
contents are checked immediately before the rename, after the write and the flush, and on Unix so is
the file's own identity, so a file that was replaced rather than edited is caught too. What is left
is the interval between that check and the rename: a comparison and a rename are two steps on every
platform this runs on, and an editor that saves inside that interval has its save replaced. Two of
these commands in one process are serialised against each other, and two `kr` processes are
serialised by a lock beside the startup file, held for the whole read, rebuild and write.

The identity half of the check is used only where the filesystem's own numbers appear to hold
still, and that is a heuristic rather than a property established: the file is read twice, and two
readings that disagree fall back to the contents alone, because refusing a write on a filesystem
that synthesises inode numbers would refuse one that should have been made. Two readings that agree
do not prove the numbers are stable, so a filesystem that happens to answer alike twice can still
produce a refusal the contents check would not have made.

`kr host terminal-profile install` adds a terminal application's profile, and it is a separate offer
from these entries; it also makes the profile the application's default where its gates hold (the
command line reference lists them), and `kr host terminal-profile remove` puts the earlier default
back first. The profile's command is `kr new --attach --or-shell` (Windows Terminal's keeps
`--hold-on-failure`): it makes each window or tab a session of its own, ends in the person's own
shell where no session can be made, and writes no startup file and no `exec kr` line there, so
nothing in the person's shell startup changes and a shell started outside the profile is not
affected. Terminal's entry is the exception to the plain command: it holds
`exec '<kr>' new --attach --or-shell` with "Run inside shell" on, so that the shell Terminal
opens reads the quotes and `exec` puts `kr` in its place. That shell reads the person's startup
files before the command, as it does for a plain window, and they run again in the session's own
shell. A managed session created through the profile is still refused under
`SHELL_INTEGRATION_UNSUPPORTED` when the shell has no entry that opens the bridge, as described
above, and `kr shell install` is what adds it. `kr host terminal-profile status` shows whether the
entry of the person's shell is installed. `kr shell install` and `kr shell remove` read and write
`shell-entries.json` alone and never touch a profile, and the profile's own record is
`terminal-profiles.json` in the same state directory.

## The command hooks

Two of the integration's hooks ask the session rather than the fence machine, and the session
answers each on the step that carried it, after everything the same stimulus released. Both travel
on the bridge endpoint as its own frames, like the reader's idle report and the gesture change, so
neither is a method a client could name.

The resolve hook runs in front of an interactive invocation, before the command starts. The
session answers with the argument vector to run: the command name and the vector the person typed,
plus the flags an enabled integration for that command adds. Several things bypass it, and each
keeps the invocation exactly as typed, is given no backend at all, and is named in the answer's
`bypass`: a command named by a path, absolute or relative (`absolute_path`), a command no integration names
(`not_integrated`), an integration the user has not enabled (`disabled`), a line of a script
rather than an interactive invocation (`not_interactive`), a shell whose integration is not a
managed KalaReach root shell yet (`unmanaged_shell`), a session that is closing
(`session_closing`), and an invocation that already uses the integration's flags other than as the
one whole run the integration declares (`flags_conflict`): part of the run, the run out of its
order, one of its options with a value attached, or the run together with another use of one of
its options. The flags are added as one run or not at all, and nothing the person typed is
changed.

An invocation that takes the integration is given its backend before the answer is sent. The answer
carries the flags, the registration file of the backend and the installation's launcher, and the
shell runs the launcher in front of the program. The launcher starts the program once the worker has
committed the launch. For a package that declares an application server, the backend is that server
and the gateway between it and the program: when the launcher says it is going, the worker starts
the server as its own child, in a process group of its own, and binds the gateway's socket, and only
then does the launcher write the socket's address where the package's flags hold `{gateway}` and run
the program. Where the worker can establish no backend, the invocation is answered as a bypass with
`backend_unavailable` and runs as typed: an agent started with the integration's flags and nothing
behind them is worse off than one started without them. That covers a launch the route cannot serve:
an option typed for the program, a word that is the name of another subcommand, a program that is a
script, a runtime directory too long for the socket a backend binds, and, on Windows, where no
gateway runs, a package that declares a server. Where the backends refuse the invocation, the
worker's diagnostics say which; a session with no command backends records nothing. A build the signed index does not name as a qualified build, and a package whose table
declares no tested volatile forwarding mode, are refused later, when the launcher presents itself
after an integrated answer, and the launcher then runs the command as typed.

The block hook reports one command block: the command line the editor accepted, when it
started, how long it ran, what it exited with and the directory it ran in, with the
working-directory revision a launch is checked against. Each block arrives twice, once with no
status when the command starts and once when it ends, and the second replaces the first, so a
reader sees one entry per command. The session keeps the most recent sixty-four and `session.read`
carries the newest. Nothing here is parsed out of terminal output; all of it comes from the
reader's own boundaries.

## Section 23's private group

`root.editor.enter`, `root.editor.leave`, `root.editor.fence`, `root.eof.detach` and
`root.command.accepted` are reachable from a validated root registration over private IPC and
nowhere else. That is true of the transport rather than only of an authority table: they travel on
the bridge endpoint as its own frames, and there is no frame on the worker's client endpoint that
carries one; a request naming one of them is refused by the dispatch, because no handler serves it.
Another process of the same user can open the endpoint; what it cannot do is authenticate as the
root shell the worker launched. The group itself is read from the protocol registry rather than
written out again here, so a method that joins it is covered without anything being kept in step by
hand.

`shell.launch` is not in that group. It is a host-authorised operation a client asks for, bound to
the same fence.
