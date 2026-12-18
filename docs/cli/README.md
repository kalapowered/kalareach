# The `kr` command line

`kr` is a local client. It reaches the control daemon for what the daemon owns, and it reaches a
worker directly for what a session owns.

## Commands

| Command | Short | What it does |
| --- | --- | --- |
| `kr` | — | Typed alone at a terminal, start a session: the same as `kr new` without options |
| `kr new` | `kr n` | Create one worker, pseudo-terminal and root shell under an idempotent create token |
| `kr attach <id>` | `kr a` | Attach to an existing session. It never resumes or creates a replacement |
| `kr detach [--attachment <id>]` | `kr d` | Remove an attachment |
| `kr export <id> --output <file>` | — | Write a closed session's retained output to a file you name, as a JSON document or an asciicast recording, in this environment or an enrolled one |
| `kr backup setup [--replace]` | — | Set this host's backups up: show a recovery kit once and turn on a backup of closed sessions and the host's configuration, made at most once a day |
| `kr backup restore --into <folder>` | — | Open a backup of this host's data with the recovery kit and write it as readable files into a folder you made; it records the generation it verified in the recovery bundle and, only when asked, applies the backup's device configuration to this host |
| `kr close [id] [--after-unknown <action>]` | `kr c` | Close a session and terminate the processes it owns |
| `kr close --idle` | `kr c` | Close every session of this environment that nobody is attached to, whose shell is at a prompt with nothing running under it, and that is at least a minute old |
| `kr list` | `kr l` | List sessions with their display numbers, states, foreground applications and shells |
| `kr status [id]` | `kr s` | Show one session's state |
| `kr wait <session> [--timeout <time>] [--json]` | — | Wait for the end of one command that runs in another session and print how it ended |
| `kr question [list/show/answer/cancel]` | — | Read and answer the questions agents are waiting on |
| `kr skill [install/status/remove]` | — | Install the contact skill and its tool configuration for an agent |
| `kr agent-tools --stdio` | — | Run the contact tools for the agent that launched this process |
| `kr doctor` | — | Read-only diagnostics, this host's effective configuration, and support bundles |
| `kr host power` | — | Show or change whether this host stays awake for work it has admitted |
| `kr host desktop-checks` | — | Run the disclosed desktop checks now, in a session's own worker, and show what each found |
| `kr host shell-mode` | — | Show or choose the shell mode a new session is created in when none is named |
| `kr host push-gateways` | — | Show or choose the push gateways, besides the official one, that a paired device's notification credential may name |
| `kr host terminal` | — | Show the terminal applications this host has, and which one a new window opens in |
| `kr host terminal-profile` | — | Show, add, make the default, take out or finish a waiting change to the `KalaReach` profile in one terminal application, so each window or tab opened through it is a session of its own |
| `kr host startup` | — | Show or choose how `kr new` starts this environment's control daemon when none is running |
| `kr host stop` | — | Ask this installation's control daemon to stop, wait until it has ended, and say what that left |
| `kr host restart` | — | Stop this installation's control daemon as `kr host stop` does, start one the way `kr new` does, and say which daemon answers |
| `kr host network` | — | Show which network and services this host selects, join the service that publishes a description of itself, or leave it |
| `kr host descriptions` | — | Show what session descriptions offer on this host, turn them on or off, and fetch the model's files |
| `kr host import-journals` | — | Bring this environment's journals that are older than this build migrates forward, once, while its daemon is stopped |
| `kr host repair-grants` | — | Remove the grants rows this build cannot read and withdraw the live grants below them, or put back the copy a repair made, while its daemon is stopped |
| `kr host install` | — | Put a first release into this user's store of releases and make it current |
| `kr host update --archive <file>` | — | Update this host to a newer release: its control daemons are handed over, and every live session keeps the release it started from |
| `kr host update` | — | Update this host to the newest release its update channel signs for this system, read as `updates.source` of the configuration document names it |
| `kr host update --policy automatic --source <address>` | — | Let this host switch itself to the releases a channel publishes: chosen at a terminal outside every session, confirmed by a typed word |
| `kr host update --policy manual` | — | Take that choice back: the host changes release only when a person runs `kr host update` |
| `kr host update --automatic` | — | The update a scheduler of the owner's own runs: it does nothing unless the policy is automatic, and takes only a release that keeps what this host holds |
| `kr host rollback [--to <release>]` | — | Go back to an older release this host keeps: its control daemons are handed over as an update hands them over, and every live session keeps the release it started from |
| `kr host versions` | — | The releases this host keeps and which one is current, what this host's update policy is, and an update that stopped part way |
| `kr host machine [join/merge/split/plan/finish/undo]` | — | Show the machine group an environment records for itself, take one owner-approved step that changes it, or keep a merge over several environments as a plan |
| `kr host clock --establish` | — | Trust this host's clock again, as its owner |
| `kr host policy --confirm` | — | Confirm, as the person at this machine, the policy this host holds after it found that policy restored from an earlier state |
| `kr bridge --stdio` | — | Serve this environment to a local process bridge on standard input and output |
| `kr bridge [list/enrol/forget/refresh]` | — | The environments this host has enrolled, and what it last saw of them |
| `kr pair [invite/confirm/cancel/status]` | `kr p` | Pair a device: issue an invitation, approve the device that answers it, withdraw one, or read one |
| `kr project [list/init/clone/adopt]` | — | An environment's source repositories: list them, create one, clone one, or register a checkout that exists |
| `kr workspace [list/create/remove]` | — | The shared or isolated working copies of a repository. A live session is never moved |
| `kr launch [list/add/remove]` | — | The commands the launch buttons offer beside the installed agents: list them, save one, or remove one |
| `kr external start <session> -- <program> [arguments...]` | — | Start a program outside a session's job, so that closing the session does not end it |
| `kr changeset [capture/read/test-reports/materialize]` | — | Capture an exact version of a workspace's work, read one, read the test reports of its runs, or write one out on its own |
| `kr diff [read/apply/revert]` | — | Read changes, or apply or revert a change-set version at a destination you name |
| `kr workflow rearm <causal-root> --grant <id>` | — | Give a causal chain of automation workflows whose budget ran out a new budget, and continue it |
| `kr device [list/revoke]` | — | The devices paired with this host, and revoking one |
| `kr action read <action>` | — | Show the receipt the host keeps for an action: its state, its revision and the failure recorded for it |
| `kr share [invite/list/revoke/transfer]` | — | Share a session with a paired device, see who holds a share, take one back, or hand a session's control to another device |
| `kr plugin [list/install/remove/pin/enable/disable]` | — | Plugin packages and what they may do |
| `kr plugin repo [list/add/sync/pin/remove]` | — | The repositories plugins come from, and the trust placed in them |
| `kr privacy [on/off/status/delete]` | — | Turn this environment's privacy mode on or off, show where it stands, or ask the service to delete a copy that left this host |
| `kr destination [list/configure/remove]` | — | The places this host sends notifications besides paired devices: a webhook, Slack, Discord, Telegram or email |
| `kr account [sign-in/sign-out/show]` | — | Sign this host in to the managed account service, in a browser, sign it out, or show where the sign-in stands |
| `kr host paths` | — | Show where this installation keeps its runtime files and its state |
| `kr organisation [enrol/list/present/policy/withdraw/exclusive]` | — | Enrol this host in an organisation's policy, show what it holds for each organisation, present the lease signed for the host's own key, apply the policy an organisation signed, leave one, or make the host exclusively organisation-managed or end that |

`--help`, `--version` and `--json` work everywhere. A literal `--` ends option parsing. Neither
shell commands nor paths are assembled by interpolating text.

The commands from `kr project` to `kr organisation` act in this installation's own environment, or in the
one `--environment <id>` names. Each is a client of one method the control daemon serves, and
the daemon decides every refusal; `kr action read` of a live session is the exception, which asks
that session's worker, and looks for that session in every environment of this host when
`--environment` names none. A command that removes or revokes something names it by its
identifier, never by a label or a number.

A session is named by its display number or its identifier. Display numbers increase within an
environment and are never reused. A number that names sessions in more than one environment is
`AMBIGUOUS_SESSION`: the command says so and stops, and never picks the first match.

## `kr new`

`kr` typed alone, with no word after it, is `kr new` without options when standard input, standard
output and standard error are all terminals. It is a request for a session from any program that
gives its commands a terminal, such as an editor's task, a recorder or a remote login with a forced
terminal. The session outlives the terminal that made it: `exit` in its shell or `kr close` ends it.

Where one of the three is not a terminal, `kr` alone starts nothing and exits 2 with the usage, as
any line that lacks a command does; `kr --json` alone is such a line. On macOS and Linux, where the
terminal answers which process group is in front, the same holds for a `kr` alone that runs in the
background of its terminal. All of this holds once the check of the installed release has passed: a
failure of that check ends the command first, with its own status.

At a terminal, in the foreground, inside a session (`KR_SESSION` or `KR_ATTACHMENT` is set) and for
the root account, `kr` alone starts nothing and exits 2 with one sentence that names `kr new`,
which is not refused there. A program that the session's shell starts as its own child, such as a
window or an editor, has the session's variable too, so a bare `kr` there is refused in the same
way. A program that something else starts has the variable only if that something has it. Inside a
session, a bare `kr` whose input, output or error is not a terminal gets the usage, not that
sentence.

The presentation flags are mutually exclusive:

| Flag | What happens |
| --- | --- |
| `--attach` | Create and attach in this terminal. The default when input and output are terminals |
| `--terminal` | Create a session and ask the host to open an installed terminal application on it |
| `--invisible` | Create a session with no local terminal attachment |

Without a terminal and without a flag the command stops and asks for one, rather than choosing.

`--terminal` opens the window through the control daemon, which is the only party on the host that
can open one for a session created somewhere else: a paired device asking for a local tab takes the
same path. The daemon chooses in the order section 7 fixes: the application `--terminal-app` names,
then the environment's saved preference, then what it detects. Choosing a terminal and creating a
session are separate steps, so a host that cannot open a window still has the session. The command
then exits with `TERMINAL_UNAVAILABLE` and the reason, and the session is there to attach to;
running `kr new` again would make a second session rather than a second attempt at the window. A
create token asked twice is answered with what became of the first attempt, and never opens a
second window.

Two flags decide the session's launch profile, which is fixed when the session is created and read
back by `kr status`:

| Flag | What happens |
| --- | --- |
| `--terminal-app <id>` | Which terminal application `--terminal` opens in. The host detects what is installed when this is absent, and an application it does not have is `TERMINAL_UNAVAILABLE` rather than a different one |
| `--startup <host-default\|interactive\|login>` | Which startup files the root shell reads. The host default is login startup on macOS and the interactive startup alone elsewhere |
| `--no-fenced-launch` | Refuse `shell.launch` in this session. The fence, the empty-prompt Ctrl-D and the attributed acceptance all stay; what goes is installing a command the person did not type |

Where the session runs is a separate choice, and these two are mutually exclusive as well:

| Flag | What happens |
| --- | --- |
| `--desktop` | Run in this host's current desktop. The session closes with `desktop_lost` when that desktop's login ends |
| `--headless` | Run in this host's headless user context, which is given none of the desktop's own handles. What that means for reaching a desktop differs by platform, and `kr doctor` says which |

Neither is the default. Without one, the session runs where the host says it creates sessions: a
desktop host uses its own desktop and an SSH-only or headless installation uses its configured
headless context. The command prints the execution context and where the choice came from before it
creates anything, and the receipt records the context the session actually got:

```text
execution context desktop_bound (this host's default)
created session 1 (d6d64b2b-f6f1-4617-a07a-bb89a08cd3fd)
execution context desktop_bound: desktop macos_security_session:uid=501:session=100019:generation=1788258227274902:boot=3239...
```

`--invisible` is about the terminal and nothing else. An invisible session in a desktop context
keeps that desktop's access, so a command inside it can open a browser on the screen in front of
you, and it closes with the desktop like any other desktop-bound session. It is not a headless
mode: what survives a logout is decided by the execution context, not by whether a terminal was
opened.

`--environment`, `--cwd`, `--shell` and `--shell-mode` select execution properties. For `--attach`
the creating terminal's size is registered before the shell starts, so the first prompt is drawn at
the real geometry. An invisible session starts at 120x40.

`--palette` chooses the colours the session starts with, and creation is the only moment it can be
chosen: afterwards the palette is the session's own, and an attachment joining from a differently
themed terminal is shown what the session has rather than what it has itself.

| Value | What the session records |
| --- | --- |
| `light` | The light preset |
| `dark` | The dark preset |
| `probe` | This terminal's own default foreground and background, as a client preference |
| absent | The profile default |

`probe` asks this terminal through the same bounded exchange an attach uses, for its default
foreground and its default background and nothing else: one second for the whole of it, a guard
holding this terminal's state throughout, and the replies never reaching an application. What the
person typed while the question was out is theirs, and with `--attach` it is the first input the
attachment forwards, in front of its own handshake's typing; with `--terminal` there is nothing
forwarding input here, so the command says how many bytes it could not deliver. A terminal that
does not report both colours has shared no palette, and the command says so rather than recording a
provenance nothing measured. `--invisible --palette probe` is refused for the same reason: there is
no terminal to ask.

### Ending in the shell where no session can be made

`--or-shell` is for a window that exists only to run this command, such as the one a
[terminal profile](#kr-host-terminal-profile) opens, and it takes the place of `--hold-on-failure`
there. It works with `--attach` at a terminal on macOS and Linux, and `--json` refuses it. Where the
command cannot make or attach a session, the window is still a terminal: `kr` puts the account's own
shell in its place (`$SHELL`, else the account's login shell, else `/bin/sh`; a login shell on macOS
and an interactive one elsewhere), after one line that says why:

- `plain shell: KalaReach is not running; type kr to start it`, where a start is chosen and no
  daemon answers. `--or-shell` never starts one: a typed `kr` does.
- `plain shell: KalaReach is not set up; run kr setup`, where no start is chosen.
- `plain shell: KalaReach cannot read its settings; run kr doctor`, where the configuration
  document cannot be used.
- `plain shell: KalaReach has no room for another session; kr close --idle frees room`, at the
  limit of the environment.
- `plain shell: KalaReach has no startup entry for your shell; run kr shell install`, where the
  host refuses to manage the shell and this account's record says the shell has no startup entry.
  The same refusal with an entry in place (start files that do not qualify in time, a replaced
  root shell, a shell with no package) is the next line, with its own reason.
- `plain shell: KalaReach made no session (<the reason>)`, for any other refusal or an older host,
  the reason cut to one line of at most 80 characters.

Every ending before the host answers the create is the shell: a release being replaced, the usage
of the command, a runtime or a security library that cannot start, and a panic. So is a window that
is already inside a session (`KR_SESSION` or `KR_ATTACHMENT` set and its worker says so), a command
in the background, and one run by root, with no line. The look at the host is bounded to 3 seconds.
The wait for the answer is as long as the person's own start files take; after 2 seconds one line
says so, and Ctrl-C or closing the window ends the wait without a session and leaves what was typed
for the shell. After the host answers, an attach that fails before its first frame closes the
session it made and falls back to the shell with the line above, and every later failure holds the
window for a key as `--hold-on-failure` does. A window that works prints nothing before the first
prompt.

### Holding the window open on a failure

`--hold-on-failure` is for a window that exists only to run this command, such as the one a
[terminal profile](#kr-host-terminal-profile) opens. That window closes the moment its command ends,
so a failure would vanish with it. With the flag, a failed `kr new` prints the failure as it always
does, then the line `kr: this window stays open so the error above can be read; press any key to
close it`, and waits for one key. After the key it exits with the status it would have had without
the flag.

The command holds on every ending except three: the session's shell exiting, with any status, a
close on request, and a detach. It holds when it could not create or attach the session, and when
the attachment ended any other way: a signal ended the shell, the shell never started, the worker
went, the desktop login ended, the host shut down, the connection to the session ended, another
attachment took the input lease, or input may not have reached the session
([When the session closes](#when-the-session-closes) lists them). A session whose shell exited, with
any status, ended the way the person ended it. A detach is not a failure, because the session goes
on and can be attached again, so a detach of any origin ends the command at once: Ctrl-D at an empty
root prompt, `kr detach` typed in the window, and `kr detach --attachment` run from another place
all close the window without a key. The command cannot tell where a detach came from, so a detach
from another place closes the window as well. In each of these cases the command exits with the
status the attachment ends with at once, and the window closes as its terminal application normally
closes it.

The part of the command that reads the terminal's keys while the session is attached waits for the
terminal and for a pipe at once, and the end of the attachment closes the pipe. That part has ended
before the wait begins, whether the command reads the terminal through its standard input or through
`/dev/tty`, on macOS and on Linux, so the first key pressed is the wait's and not one the attachment
read and dropped. The one exception is a terminal that another process reads as well: the command
does not wait more than a second for a reader that process kept in a read, and says nothing of it.

It waits only when standard input and standard output are terminals and the run is not `--json`.
Anywhere else it never waits, so a script that reads the output of `kr new` does not stop for a key
nobody will press. While it waits, the terminal is in single-key mode with its signal keys off, so
Ctrl-C is a key like any other. What was typed before the wait began is thrown away. One key, the
end of the input or a failed read ends the wait, and the terminal's modes are put back on every path
out. A hangup, which is what closing the window sends, or a terminate, interrupt or quit signal sent
from outside ends the process as that signal would, after the modes are back. A terminal that
cannot be put into single-key mode is left alone and the wait is skipped.

### When no control daemon is running

`kr new` asks the environment's control daemon for the session, and a host where none is running
has to have been set up for one to be started. One that was not is answered `HOST_NOT_CONFIGURED`
with what to do: start the daemon, `kr-controller`, or choose the standalone start with
`kr host startup --set standalone`. The command installs no service, enables no lingering and
obtains no privilege on the way.

With the standalone start chosen, `kr new` starts the daemon itself when nothing listens on the
environment's endpoint: the `kr-controller` installed beside `kr`, detached from the command. It runs
in a session and a process group of its own with no controlling terminal and none of the command's
standard streams, works in the environment's own state directory, and is told the environment's own
runtime and state roots. It inherits the command's environment, `PATH` included, exactly as a daemon
started by hand from the same shell does, so the tools it runs by name are the ones that shell
finds. It is otherwise an ordinary start: its keys go where an installed daemon keeps them, it serves
the usual owner-only endpoints, and it takes the environment's singleton lock and advances its
generation. That lock is what leaves one daemon when several commands start one at once; a daemon
that cannot take it ends, and the command that started it goes on with the one that did. The start
is for this installation's own environment only, and a command that names another environment is
told to start that environment's daemon.

On Windows the standalone start is this user's scheduled task for the environment, which
`kr host startup --set standalone` registers: `KalaReach-` and the first eight digits of the
environment's identifier, logging on where you are signed in and running the `kr-controller`
installed beside `kr` as the environment's starter. With nothing listening, `kr new` checks the task,
leaves a request for its starter and asks the Task Scheduler to run it; the starter starts the
daemon, with its output in `controller.log` in the environment's state directory. The Task
Scheduler creates the daemon, so it is in none of the command's jobs. It runs in the session where
you are signed in, at the console or over remote desktop, connected or
not, with the environment the Task Scheduler gives you rather than the command's own, and it ends
when you sign out of that session, with every session it holds. A task that is not registered, that
is not this environment's own, that is not the one this installation registers, or whose daemon is
no longer beside `kr` ends the command with `HOST_NOT_CONFIGURED` and
`kr host startup --set standalone`, and the task is not run. The Task Scheduler starts the task only
where you are signed in; if it does not start it within the wait, the command ends with
`ENVIRONMENT_UNAVAILABLE`, says where you have to sign in, and gives the task's last result. The
request lapses when `kr new` stops waiting, so a starter that comes to it later starts nothing for
it, and `kr new` withdraws it before it says why no daemon answered; if the Task Scheduler does not
confirm the run, the request is withdrawn at once. A daemon a starter admitted before the request
lapsed can still come up after `kr new` has given up.

The command waits up to 30 seconds for an answer, then creates the session exactly as it would with
a daemon that was already running. In text form it first says, on standard error, which daemon it
started. A daemon that has not answered in 30 seconds ends the command with
`ENVIRONMENT_UNAVAILABLE` and exit status 1, naming the process, whether it is still running and the
last line of its log. What the daemon writes goes to `controller.log` in the environment's state
directory, which has to be a file of this user's that nobody else can read or write; a log grown
past 1 MiB is emptied when the next start begins. The command does not end a daemon that is slow to
come up, such as one waiting for somebody to allow it into a credential store: it may still come up,
and the lock keeps a second one from serving beside it.

Something that is listening on the endpoint and does not answer within 10 seconds is reported the
same way, `ENVIRONMENT_UNAVAILABLE`, and nothing is started beside it.

Other commands never start a daemon. `kr list`, `kr status` and the rest answer `HOST_NOT_CONFIGURED`
with the same setup action when none is running.

### Shell mode

`kr new` without `--shell-mode` creates the session in this host's default mode: the choice in the
host's configuration (`kr host shell-mode --set`), and otherwise `managed`. A request outranks the
host's choice, and the host's choice outranks the product default; `native_compat` is a stock shell
chosen on purpose and never an automatic fallback, so a host nobody has configured refuses a shell
no installed package qualifies. `kr doctor` reports the mode in force as `shell.mode` with its
source, and it applies to the sessions created afterwards.

`native_compat` is the stock shell you name, run as an interactive session root shell. It keeps
create, attach, detach, close, transfer and terminal presentation. It does **not** claim managed
empty-prompt Ctrl-D, fenced `shell.launch` or authoritative editor-buffer observation.

`managed` launches a KalaReach-qualified shell package, and claims all three, except that the
PowerShell package on Windows reports no end-of-file gesture and so claims no empty-prompt Ctrl-D
(`kr detach --attachment <id>` detaches there), and that in the package's Vi edit mode the module
takes the empty-prompt Ctrl-D only in the insert table and answers the worker's requests after keys
of that table and at each prompt's entry (in the command table Ctrl-D ends the shell at an empty
line). A shell no installed
package qualifies returns `SHELL_INTEGRATION_UNSUPPORTED` naming that shell; `native_compat` is
never substituted for it.

In `native_compat`, Ctrl-D at the prompt does whatever that shell does, which usually means the
shell exits and the session closes. `kr detach` is the way to leave a session without ending it,
and outside the session's own context it takes `--attachment`, which a `native_compat` session
always is: it records no originating attachment. The mode is printed when a session is created and
appears in `kr list`, `kr status` and the `--json` output, beside the launch profile, which says
whether a fenced launch is admitted at all.

## `kr attach`

Attaching reads the published descriptor and challenges the worker itself, so it works while the
control daemon is restarting.

A session's descriptor goes when the session closes. With no descriptor to read, `kr attach` asks
the environment's control daemon, whose registry keeps each closure, and starts nothing either way.
A session that has closed is refused with exit code 8 (`SESSION_CLOSED` in `--json`), naming how it closed,
and `--json` carries its closure record as `closure` beside `session_id`. A session the registry
never held is `UNKNOWN_SESSION`. When no daemon is running for the environment, the command says
so and exits with 3: what cannot be asked is never reported as a closure.

It's possible for a worker to outlive an upgrade, and for `kr attach` to encounter a worker from another build. To help with this, the worker states its build in its answer to the hello. The build consists of a build identifier and the version of the protocol package the worker was built from. `kr attach` reads a worker's screens when the worker's protocol version has the same compatibility level as its own. The compatibility level is the minor number before version `1.0.0` and the major number from `1.0.0`; the patch number is irrelevant. A worker of another public major than the `kr`'s refuses the `kr`'s hello, so nothing states its build and nothing below applies: `kr attach` stops as it does for any session it cannot reach, with exit code 3 (`HOST_NOT_CONFIGURED` when `--json` was passed), and the session stays open ([the support window](../releases/support-window.md#sessions-that-outlive-an-update)).

When attaching to any other worker of the `kr`'s own public major, `kr attach` looks in the host's store for the `kr` of that release. If the store holds the worker's release, with a `kr`, and that release's manifest states the worker's compatibility level, `kr attach` replaces itself with that `kr` before it touches the terminal. The replacement `kr` attaches to the session in the normal way, using the session identifier and options it received. Otherwise there is no `kr` in the store, either because this `kr` was run outside a store, or because the worker's release is not in the store or an update is removing it, or because the worker states no build because it is from an earlier build. In that case, `kr attach` refuses the worker and exits with exit code 8 (`UNSUPPORTED_SCHEMA` when `--json` was passed). The refusal happens before `kr attach` asks the session for anything, so nothing is attached, no terminal size is claimed and no input lease is taken. The message explains the mismatch and what to do about it. Both builds and versions are shown, so the user can find the correct version. The protocol version of a worker can also be found with `kr-worker --version`:

```text
kr: session 3 runs on kr-worker/0.1.0 with protocol 0.45.0, and this is kr/0.1.0 with protocol 0.46.0: this kr cannot show a session whose worker speaks another protocol version. Close the session with `kr close 3`, or attach with a kr of the worker's build
Update this app or the host: their versions do not agree.
```

Direct mode puts the outer terminal into raw mode and writes what the host sends it, in order.
Nothing is decoded into text and re-encoded, nothing is normalised and no status bar is installed.
When an application turns mouse reporting on, the outer terminal produces those events and they are
forwarded; when it turns it off, the terminal's scrollback behaves normally again.

### What the command does to a keystroke

The command does nothing to a keystroke. It is worth saying as a list, because each item is
something a terminal client is often built to do and this one must not:

| What the person does | What the command sends |
| --- | --- |
| Presses a key, any key | the bytes their terminal produced, unchanged |
| Presses Return | the byte their terminal produced, whichever it is; no line ending is rewritten |
| Pastes text | the bytes the terminal sent, delimiters and all, so the application sees one paste |
| Types a character the command cannot decode | the bytes; nothing is replaced with a substitution character |
| Types a combining mark | two scalars, because that is what arrived; nothing is composed |
| Turns the wheel | the mouse report their terminal produced, never an arrow key |
| Clicks or drags | the mouse report, in whichever protocol the application enabled |
| Moves the window's focus | a focus event, and only while this attachment holds the input lease |

Shift and Page Up, and Shift and Page Down, are the exception, and they are not input: they move
the window this terminal is looking through and never reach the session. The command reports the
new position through `attachment.viewport`, the host installs the pages that cover it, and the
input lease does not move: section 8 puts passive scrollback among the things that never seize it,
so a terminal that may not type can still read what is above the live page. A step is one window
less the line that joins the two pages, and a read of several of the key is that many pages. The
wheel does the same while the window is above the live page, where this terminal's own scrollback
holds nothing and the reports would otherwise address rows the application's grid does not have.

A size counts as sent only once the session has answered it, by accepting it or by a definite
refusal. When the session says it cannot establish what became of the report, its outcome is
unknown and it is not made again, because an unknown outcome is not retried: the next report the
terminal makes carries the size it has, and a terminal that makes none leaves the session at
whatever size it has. When the session refuses it for now, the newest size is said again, even if
the terminal is still at the size that was sent. It goes at once if the terminal
changed size or a key moved the window while the report was on its way. Otherwise it goes with the
session's next word, up to three times in a row, and after that with the terminal's next resize or
key. A move, or the return to the live screen that typing asks for, is not made again, whatever the
session answers: press the key again. One the session refuses for now is settled as not taken. One
it cannot say what became of is settled as unknown, and a return of unknown outcome may have been
taken. If the terminal owes a size after such a return, or the question a refused resize leaves
owed, it sends it at the live screen, where the typing wanted the window, until a screen says where
the window is. That includes the size the return itself carried: the return takes the newest size
with it, and when the session refuses the return for now the size is owed again, with the session's
next word. A resize that the terminal makes as the owner of the session's size, and that the
session refuses for now, is asked about with the session's next word: the answer says what size the
session has, and the terminal resizes again if the session is at another. It does this for at most
three such resizes in a row, and after that the session stays at the size it has until the terminal
is resized again. A resize that the session cannot say what became of, or that it answers with a
success the terminal cannot read, may have been dispatched, and an unknown outcome is not retried:
no answer sends that resize again, and nothing is asked in its place, because a size report changes
the window the session keeps for the terminal and is not a read. The session stays at the size it
has until the terminal is resized again. If the unknown resize was taken, that next resize is
refused for the size owner's epoch, unless a later answer has updated the epoch, and the question
follows that refusal as above.

A read is one of those keys or it is the session's, whole and unchanged. That is the rule rather
than a reader that looks inside a batch, because looking inside is how a command starts altering
what somebody typed: it would have to hold back the beginning of a sequence a read boundary cut in
half and decide what a key means among bytes it did not recognise. What arrives among other bytes
is forwarded like every other byte, so a key that reaches the command that way scrolls nothing and
the person presses it again.

A Windows console reports keys, not bytes, so there the command reads the console with
`ReadConsoleInputW` and asks it for none of its own translation into terminal sequences. The key
records of a read go to the session as a `console_keys` write: for each key it sends, the virtual
key, the scan code, the UTF-16 code unit, whether the key went down or came up, the modifier state
and the repeat count, as the console reported them. A record that is not a key ends the run, and the
first half of a character outside the basic plane waits for its second half, across the records
between the halves that spell nothing (a key coming up, a modifier, and for a character the console
was given as text the Alt going down and the keypad digits of the second half). The command spells
nothing and invents no scan code. The worker spells the records for the session's terminal, in the
win32 input mode format when that terminal asked for it and as legacy terminal input otherwise (see
the host reference). Under legacy terminal input (`Fidelity::LegacyVt`: every session of a Unix
worker, and a Windows session whose pseudo-console did not ask for records) the worker spells
console keys only as ordinary terminal input, which is a different key while the application has
negotiated `modifyOtherKeys` or the Kitty keyboard protocol, so it refuses the write. Under
`Fidelity::Records` the worker carries the records unchanged in any keyboard state, and the keyboard
state refuses none of them.

When the session refuses the records, the command asks the console to spell its keys itself (its own
virtual-terminal input) between two of its reads of the console, and reads the text the console
spells from then on with `ReadConsoleW`, so that the console's code page has no part in it. It sends
that text as UTF-8, a NUL included and a held key as many times as the console spells it, and the
session takes it in that encoding. The command reads nothing from the console while it changes the
mode, and reads the console's text only when the console holds some, which it tells from the records
the console keeps that make none (a key coming up, a modifier, the Apps key) by the key's character
and virtual key. A key going down with no character counts as text when Ctrl is held and the key is
not a modifier or a lock, which is how the console stores a NUL (Ctrl+Space and Ctrl+@) on whichever
key its layout names for one, or on none. The command names no key, because the console's layout may
not be the command's. The rule leans to text on purpose. A record wrongly taken for text makes one
read wait for the next key, and if the stop comes first it has to ask for that read to be cancelled,
which can cost the key the console gives it and which the command says; a record wrongly taken for
none is a key the person typed, lost. The rule was run on Windows build 26100 with a US layout only,
and no older build or other layout was run. The attachment keeps its input lease and invents no
spelling. The command stops its reader before the terminal is the person's again. The reader looks
for the stop before each read of the console, before it asks the console to spell its keys and
before each send, and a reader that has seen the stop does none of them. One that is already inside
one of those calls finishes it. If the reader has not ended after a second, the command says so: the
reader may still take the next key typed, the console's input mode may still change, and the keys
the reader had taken are not counted. If the command asked the system to cancel a read of the
console to end the reader, it says that too: the request can race with the read's own end, and the
console hands the next key typed to a read that was cancelled, so a key may be lost. After the
terminal is the person's again, the command says once that its keys went as the console spells them,
with the console's own modifier detail and without key releases. Keys typed just before the session
refused them are lost, and the command says so only when a typed key was lost: a modifier on its
own, a key coming up and a lock key are not typed keys, but an Alt coming up with a character
composed on the numeric keypad is, since the console reports that character on the Alt's release.
What is lost is the batch the session refused, the writes already sent as records behind it, whose
answers the command ignores, the records it had already read, which it drops and does not turn into
bytes, and the half of a character the reader was holding. Some losses are not counted. One is a key
with no character that was still in the console's own queue when the command changed the mode, which
the console passes over because it reads that queue as text from then on. Another is text the reader
had read and not sent when it was stopped, or a half of a character of that text. A third is the
next key typed after the command asked for a read to be cancelled, which the command says instead. A
console that will not spell its keys gives the lease back and goes on watching, and the command says
that and says that every key typed since was not sent. The scroll-back keys above are taken from the
records of Shift and Page Up or Page Down, key by key: the key going down and the same key coming up
are the window's. The release of a key this attachment did not see go down, the Return that started
the command among them, is not sent, unless it is an Alt coming up with a character composed on the
numeric keypad, which is the person's text and is sent. Every other record is the session's. A key
is told by its virtual key, its scan code and whether it is an enhanced key, so the left and right
Shift are two keys and each one's release is sent. The command does not ask the console for window-size
records.

The mouse is a virtual-terminal operation on this path too. It is not a record the session spells.
The command reads what the session writes to learn whether the application asked for mouse
reporting: DEC mode 1000 for presses and the wheel, 1002 for a move with a button held, 1003 for
every move, and 1006 for the SGR encoding. The tracking is one setting, as it is on a terminal and
in the session's screen: setting one of the three modes replaces the one in force, and resetting any
of them turns tracking off. The one exception is the screen a session started before an upgrade
draws when the command attaches or reconnects: it writes every tracking mode, the ones that are off
among them, so a reset of a tracking mode that is not on changes nothing there, and that screen is
read as what the application asked for. What the application writes itself is read as a terminal
reads it. A screen the command draws resets the three first and then sets the one that is on.

The encoding is one setting too, as xterm documents it: setting 1005 (UTF-8 coordinates) or 1006
replaces the one in force, and resetting the one in force returns the original report, where
resetting the other changes nothing. The command spells the SGR report while 1006 is the one in
force and the original report otherwise, which is what it also spells for 1005. Terminal.app and
iTerm return the original report at a reset of either mode, so after a sequence the application
wrote that resets the mode that is not in force, the command writes the reset of both modes and the
set of the one in force, and the terminal ends in the state the session holds; so does a sequence
that names several modes or that arrives in two parts. A screen the command draws resets both modes
(1005 and 1006) and then sets the one that is on. A screen of a session started before an upgrade
that holds both 1005 and 1006 is read as 1006.

While the application asks and this attachment may send input, the command asks the console for
mouse records, which takes the mouse away from the console's text selection. It gives the mouse back
when the application stops asking, when the attachment can no longer send input, and when the
attachment ends. Each record the console reports in between goes to the application as the report it
asked for, sent as input bytes at the cell the pointer is over, counted from the console's window.
That is a press or release of each button, the wheel a notch at a time (a wheel that turns less than
a notch at a time is counted until it has turned one), a move with a button held in mode 1002, and a
move with none in mode 1003. A record that is none of the events the application asked for is
dropped, although the console no longer selects text with the mouse. The command spells the original
encoding and the SGR encoding (mode 1006) and does not spell UTF-8 coordinates (mode 1005) or mode
1015, so an application that asks for either of them without 1006 is sent the original encoding. A
position the original encoding has no room for (past column or row 223, with mode 1006 off) is not
reported as another cell, and a wheel that turns sideways is not reported. Until the application
asks, and in an attachment that may not send input, the console keeps the mouse and nothing is
sent.

Bracketed paste is the one piece of context the command keeps, and it keeps it by watching the
bytes as they go past rather than by holding any of them: a start delimiter opens a paste and an
end delimiter closes it, wherever in a read each one falls and whether or not a read boundary cut
it in half, and while a paste is open nothing is a key or a pointer report. Pasted text therefore
reaches the session byte for byte. A paste a terminal sends without delimiters at all is text the
command cannot tell from typing.

The session decides which window this terminal is looking through. Each report about it waits for
the one before it to settle. Usually that is when the session has answered it and the screen that
answer names has arrived: every answer and every screen names a revision of the window, so a screen
the session drew before a report, a repaint of where the window was, is never taken for the report's
own. A refusal settles a report at once and changes nothing. So does an answer that hands this
terminal the session's own bytes, and so does a new subscription that begins with them, because the
session hands its bytes only to a window at the live screen's first line and column. Nothing is
reported while a new subscription is being asked for, so the first thing it delivers can only answer
what was sent before. That settles where the window is, and not what became of a size: when the
session's answer to a report that carried the size, a size report, the question a refused resize
leaves owed or a return to the live screen, comes after the first bytes and says the session
refused it for now, the size is owed again as above, unless a newer report has carried the size
since and the session took that report or could not say what became of it. Then the session has
the size, or sending it again would send that report again. A session that refuses a new
subscription for now has changed nothing: the stream goes on, and the subscription is asked for
again after the pause the retry policy gives, whether or not the session says anything meanwhile,
up to three times, after which the attachment ends as it does when the session refuses in its
definite word.
What the person presses meanwhile waits too, and goes from where that screen puts the window.
Presses in one direction add up, and a reversal waits its turn, so a press the window cannot make
is spent without taking the next one with it. A report of this terminal's *size*
waits the same way. Only the newest size waits, carrying where the window is, so a report refused
meanwhile never takes a newer size with it. A resize this terminal makes as the size's owner is not
such a report and goes at once. The subscription an attachment makes first, before its screen is
drawn, is asked for again in the same way when the session refuses it for now.

They are this terminal's keys only where this terminal has no history of its own. A terminal being
handed the session's bytes has them, so its own scrollback holds what scrolled past and the command
takes none of its keys; a terminal drawing a projection was never sent them, and the session's
window is the only way above its screen. They are also the application's while a full-screen
program is running, because its buffer keeps no history and it has its own use for those keys; the
window comes back to the live screen with the screen that program took.

While this terminal is showing rows above the live page, no pointer report reaches the application.
It would address a cell of the live screen, and the rows the person is looking at are not on it;
section 8 gives that case its answer, that input outside the visible grid has no application effect.
Every report is taken, whether it arrives on its own, among other bytes, or in halves a read
boundary cut it into, and the wheel among them moves the window. Half of one waits a moment for the
rest; if nothing comes it was not a report and it goes to the application, which is the one way a
report split by a long pause reaches it. Inside a bracketed paste nothing is taken at all. Typing
goes to the application wherever the window is, and with `--follow-live` the first key brings the
window back to the live screen, because what a person types is answered there.

The command does not map pointer coordinates for a window that is panned across the columns; that
belongs with the rest of a window's pointer handling.

A window stays where the person put it while the session goes on writing underneath. `--follow-live`
brings it back to the live screen as soon as the session writes something, which the command reads
from the session's own output cursor moving rather than from why a screen arrived. It is this
command's own choice and nothing on the wire follows or does not follow.

A terminal that may not type at all is told so once, on standard error, and goes on watching. That
is what happens under `--no-probe`: the host checks that a controller can supply the encoding the
application has negotiated, and a terminal nobody was allowed to ask about cannot be shown to.

A Windows console sets no `TERM`, so the command declares it as `windows-console`: its keys are
console key records, which the session spells in the ordinary encoding. It is given the input lease
while the application reads that encoding, and the session is drawn to it as a viewport, because the
host has qualified no console to be handed the session's byte stream. A `TERM` that is set is the
declaration, as on any platform, and `--no-probe` withholds either.

Losing the keys part way through is a different thing and ends the attachment. An application can
turn on a keyboard protocol the outer terminal does not implement, and the host then takes the keys
rather than let it send an encoding that means other keys; the next keystroke is refused with
`LEASE_LOST`, and the command exits with the refused-request code (8) after putting the terminal
back. Nothing reacquires them by itself: attaching again while that protocol is in force gives a
terminal that watches, and attaching once the application has left it gives one that can type.

What the host sends is not always every byte the application wrote. The session's canonical grid
answers the application's queries itself and routes a bell, a clipboard write or a notification to
the one attachment holding the input lease, so two attached terminals can never both answer a
question and a secret can never land on every device that happens to be watching.

`--no-probe` withholds this terminal's own declaration of what it is. The host then serves this
attachment the canonical grid rather than the byte stream, because it has not been told what those
bytes would do here. It is the conservative choice, not a faster one.

Attaching shows the session's screen immediately, from the host's canonical grid. It is never the
replayed history: replaying those bytes would replay whatever they contained.

### Projected mode

A terminal of any other size, or one the host will not hand the stream to, is projected: it receives
the canonical grid as state and draws it itself. What arrives is one snapshot, its rows in bounded
pages, and then one bounded update per batch of output, each naming the base it continues from. The
command draws each change at canonical cell positions, with autowrap off and an absolute cursor
address for every run, so a glyph this terminal measures differently cannot wrap or scroll anything.
A cluster the window's edge falls inside becomes a space rather than half a character.

A window narrower or shorter than the session shows the part it has room for. Nothing is reflowed:
what is outside the window is not drawn, and a line the application wrapped is drawn as two rows,
which is what a destination told about a row it has drawn itself can carry.

An update this terminal cannot apply (one continuing from a screen it does not hold, or from another
projection generation) is not drawn. The command asks the session for a fresh screen instead, which
is what the contract says to do and is cheaper than reasoning about what was missed.

Two things are drawn only when they exist: the outer terminal keeps whatever it was showing while a
snapshot's pages are still arriving, because a screen half installed is not the session's screen,
and a pending wrap is reported rather than reproduced, because every cursor placement clears one.

`--take-geometry` makes this terminal the size owner. Ordinary attach never moves size ownership,
and taking input never moves it either.

A frame also establishes the coordinate system its addresses are written in. Origin mode off, no
margins, the whole screen as the scroll region, replace rather than insert: a terminal that was
being forwarded the stream a moment ago can be in any of those, and each one changes where an
absolute address lands or what drawing a cell does to its neighbours. The session's own are
installed after the last row, so a projection that becomes a direct presentation hands the
application the terminal it is writing for. A window showing part of the grid cannot carry a margin,
which is a row of the grid, and says so through the projection's own report rather than installing
something close.

The palette travels as state: the session's foreground, background, cursor and selection colours,
every indexed colour an application overrode, and where the palette came from, recorded when the
session was created. What a projection does not do is impose the profile's own table on the rest. An
indexed colour nothing overrode is drawn in the destination's, exactly as it would be if this
terminal were being forwarded the stream. Two terminals with different themes therefore agree about
every colour the session set and keep their own for the ones it did not.

### The restoration guard

A broken connection must not leave a terminal in raw mode, and the restoration has to survive the
attach process being killed, which no in-process handler can do, because `SIGKILL` runs no handler.

So the saved state lives in another process. `kr attach` starts `kr-attach-guard` before anything
touches the terminal and gives it one end of a pipe, its own handle on the terminal and the
terminal's complete mode state.

* A clean exit restores the terminal and sends the guard a byte, and the guard leaves without
  acting.
* Any other end (a crash, `SIGKILL` or the machine running out of memory) closes the pipe. The
  guard's read returns end of file and it restores the terminal itself.

The guard runs in its own process group, so signals aimed at the attach process do not reach it, and
it handles the background-write signal so that changing the terminal from the background is not a
reason to stop it.

Its limit is that nothing recovers a terminal whose emulator has died, because there is nothing left
to restore.

Only then does it ask the terminal anything. The capability handshake is bounded and synchronous,
and every question in it must be answered, so the questions follow the profile the terminal
declares. A terminal calling itself `xterm-kitty` or `ghostty` is asked which keyboard protocols it
has negotiated: the Kitty protocol's flags, and xterm's `modifyOtherKeys` level, neither of which
termios describes. Every terminal is asked for its device attributes, and that reply is the
terminator: the one thing that proves no earlier answer is still in flight.

Nothing else is asked. A question whose answer is optional is not a question this command may ask,
and nothing beyond the terminator can be required of a terminal calling itself `xterm-256color`:
Terminal.app answers neither colour query, and requiring one would fail every attach there. What the
command may do instead is not ask, and so not know. A reply a terminal volunteers is still recorded,
because a terminal that says what it has negotiated has told the truth about itself either way, and
what it reported is what a cleanup puts back. Reading the answers means putting the terminal into a
mode where they arrive, which is why the guard exists first. The answers then reach the guard over
the same pipe.

An answer may arrive in pieces. A terminal is free to send half a reply, and the exchange keeps its
place between reads rather than treating the first half as something the person typed. The terminal
is put into a mode where a read waits for nothing at all, and the clock is checked between reads, so
the exchange ends within a millisecond of its one second rather than a tenth of a second past it.
What the person typed around the answers is theirs: before the terminator, after it, and the half of
a key they were part way through pressing when it arrived.

The record that makes a retry require a fresh terminal is written **before the first question**, and
removed only when the terminator arrives. A process killed in the middle of asking runs no cleanup
at all, and the terminal it was asking is exactly the one whose stream may still deliver a reply.

Nothing the terminal replies reaches the application. What the person typed during the exchange is
kept apart from the answers, in the order they typed it, and is the first input the attachment
forwards. Outside the handshake the command does not scan input for anything reply-shaped: after it,
every byte from the terminal is the person's.

A terminal that does not finish the handshake within a second fails this attach with
`TERMINAL_PROBE_FAILED` and exit code 6; it does not begin forwarding input on a stream that may
still receive a late reply. What the person typed while the host was asking is kept apart from the
answers and is the first input the attachment forwards.

Both paths out put everything back: the mode words, the control characters, the sequences that undo
what an application may have left enabled (the alternate screen, mouse reporting, bracketed paste
and the coordinate system a projection installed), and then the keyboard protocols the terminal had
chosen for itself. A cleanup that runs before the attachment began forwarding, because the handshake
failed or the process was killed during it, leaves those protocols alone: nothing that had happened
could have changed them.

Those sequences are the documented defaults, and for the modes the attachment itself changes they
are not the last word. The handshake asks a terminal declaring one of xterm's names what it has set
for the cursor's visibility, the three mouse tracking modes, the SGR mouse encoding and bracketed
paste, before anything changes any of them. What it reports is written back over the defaults, so a
person whose mouse reporting was already on gets it back rather than a terminal nobody had touched.
Those values travel to the restoration guard as well, so an attach process killed outright still
leaves the terminal as its owner had it.

A mode report is the one question whose silence is an answer. Every one of these modes has a
documented default, which is the state a restoration used before any of them were asked, so a
terminal that answers none of them is attached to, restored to those defaults, and told so: the
command ends by naming each mode it had to default rather than read.

`--no-probe` asks the terminal nothing at all, which is what makes it the choice for a terminal that
does not answer. The session's own keyboard modes are still cleared when the attachment ends, since
the session could have set them, but nothing comes back afterwards: that is what never asking costs.

A projection decides the two keyboard protocols separately, because they cannot be put back the
same way. The Kitty flags are installed only on a terminal that reported its own: that protocol has
no sequence returning a terminal to what it had, and its stack cannot be read, so flags installed on
a terminal nobody asked could not be taken off again. The `modifyOtherKeys` level is installed
whenever the person at this terminal can type, because that is the encoding the host advertises for
them and `CSI > 4 m` returns any terminal to the level it started with; a terminal the host will not
let type is left alone entirely, since installing a level there would change a terminal nobody asked
about for no one's benefit.

The choice is made before the first byte goes out, which is the only time it can be made honestly.
After a failed handshake the stream is not clean any more: a late reply could still arrive on it, so
a retry needs a fresh terminal and `--no-probe` on the same one is refused rather than treated as a
purge. Calling it afterwards would not unsend the questions.

### When the session closes

An attachment ends when the person detaches, when another attachment takes the input lease, when the
session closes, or when the connection to its worker ends. The command prints one line saying which,
and exits with the status that line implies.

A session closes when its root shell exits, reads the end of its input or crashes, and when somebody
runs `kr close`. Its worker sends every attachment the session's closure record, after all the
output that attachment was owed, and only then exits. The attachment ends with the status the record
implies:

| Status | When |
| --- | --- |
| 0 | The shell exited with status 0, or somebody closed the session |
| 1 | Any other closure: the shell exited with another status, a signal ended it, it never became ready, its desktop login ended or its host shut down. A record the command could not read ends here too. The failure's code is `SESSION_CLOSED` |
| 3 | The connection ended before a whole closure record reached this attachment: the worker went without saying how the session ended, or exited before it could write the record to this attachment, or the connection was lost |

The worker waits five seconds at the most to write the record to an attachment that has stopped
reading. A record it could not finish writing in that time is lost with the connection when the
worker exits, and that attachment ends with 3 even when the session closed cleanly. A record written
in time stays on the attachment's connection, and the attachment reads it when it reads again.

The line comes from the record:

```text
the session closed: its shell exited with status 0
the session closed: its shell exited with status 7
the session closed: a signal ended its shell (<signal>)
the session closed: it was closed on request
the connection to the session ended
```

The command does not pass the shell's status through. Codes 2 to 8 already mean something here, so
a shell that exited with 3 would look like a missing host. The status is in the line and in the
`--json` record instead.

A closing session refuses input from the moment its closure begins. Once the host has refused
something typed at the attachment, the attachment sends nothing more. It goes on showing what the
session writes until the closure arrives, and its line ends with `; what was typed while it was
closing was not delivered`.

`kr new` ends the same way when it attaches this terminal to the session it created.

### Nesting

`kr attach` inside a KalaReach session works, and the outer session treats the inner command as an
ordinary foreground application. Everything the person types while it is in the foreground goes to
the inner attachment, the end-of-file byte included: there is no outer interception in the way of
it, and the outer session's own shell never sees it. The inner command probes the terminal it is in,
which is the outer KalaReach terminal, and that worker answers as the sole responder for its own
session. `TERM_PROGRAM` is a hint about what the terminal is, never authentication and never proof
of compatibility.

A paste passes through a nesting once. Each session in the chain frames it for the application
reading it, so an application that turned bracketed paste on receives one pair of markers however
many sessions the keystrokes crossed, and one that did not receives the text.

### Over SSH, including to the same host

An attachment over SSH is an ordinary attachment. The terminal it asks is the pseudo-terminal `sshd`
gave it, the replies come back over the same connection, and every capability comes from that
exchange rather than from anything about the host: nothing is assumed because the far end happens to
be this machine. A loopback, `ssh localhost kr attach 1`, is therefore the same path as a remote
one, with two consequences. The handshake's one-second bound covers the round trip, so a link slow
enough to lose the terminator fails that attach rather than continuing on a stream that may still
deliver a late reply. And SSH's own escape character stays SSH's: `~.` closes the connection before
the attachment sees it, exactly as it does inside any other full-screen application.

### In an enrolled environment

`kr new` and `kr attach` take an enrolled WSL distribution or container for `--environment`, by
label or identifier. They open a process bridge to it, ask the helper there for the environment's
own control daemon or session worker, and carry the same frames a local `kr` would send over a local
socket. The two actions that may start an environment are the only ones that do. A create or an
attach starts a stopped distribution by running the helper in it, and starts a stopped container
with the container runtime. The helper then reaches the daemon through that environment's own
configured startup, and says what to set up when none is configured. A listing, a refresh without
`--start`, an enrolment, an export and a `kr host machine` command start nothing.

Sessions started in this way will have an initial working directory of the home directory of the
user that the kr helper process is running as in the environment, or of the root where the
destination has none, unless `--cwd` is specified with a path that exists in the environment. A
session the person is shown (`--attach`) starts with a small allowlisted subset of the environment
variables that the kr helper process itself has access to, with the `HOME` environment variable set
to the resolved path to that user's home directory, or to the root where the destination has none. A
session created with `--invisible` sends no variables with the create: it starts with the
destination host's environment, as an invisible session does on any host, and `HOME` in it is an
absolute path, unless the destination's owner has configured a `HOME` of their own. The section *The
environment a session starts with* of `docs/host/README.md` says what that environment holds. The
`--terminal` option is not supported for sessions in enrolled environments, as there is no way to
start a terminal application in an enrolled environment from the host. If the connection to the
enrolled environment is lost while waiting for a `kr new` action to complete, kr will report that it
doesn't know whether the session has been created and will not retry; it will also report the
identifier of the action it was asked as. To determine whether a session has been created in this
case, use `kr attach`.

Attempting to attach to a session that has already closed will fail, before attempting to connect to
the session's terminal, with the reason that the session closed. This behaviour is the same as for
local sessions, and will involve starting the kr control daemon in the environment if necessary
(which `kr attach` may do).

A bridge to an environment whose daemon or worker is of another compatibility level, as every
release of level 0.78 is for this one, is refused with a sentence that names both builds and says to
update kr in one of them so both are of one release. A helper from before 0.62.0 cannot read the
opening frame, so the command says that the environment runs a kr that states no protocol version,
and to update kr there. A daemon or worker from before 0.62.0 answers an ordinary connection but not
the one a bridge makes, so the command names both builds and says to restart it or to attach from
inside the environment with the kr of its own build.

A terminal that falls behind does not end the attachment. When what the bridge holds for it passes 8
MiB, the output and screen frames are dropped, and one resynchronise marker is left in their place.
Answers stay, and so does the frame that opens a stream. The terminal then asks for the screen
again, as it does when a worker on this host replaces a stream. Why a bridge stopped is said once
the terminal is yours again.

Session clipboard writes will be sent to attached terminals if they have taken a lease on the
session's input and if the environment has been enrolled with that terminal as the clipboard
destination (see `kr bridge`).

## `kr host terminal`

`kr host terminal` prints the terminal applications this host has, in the order it would choose
between them, and which one it prefers. `--set <id>` saves a preference for this environment, and
`--clear` removes it and lets the host choose again. A `--set` that names an application this host
does not have is `TERMINAL_UNAVAILABLE` and changes nothing. A `--set` that finds a saved preference
of a later format, or one it cannot read, leaves it as it is and says so; `--clear` removes it.

The preference is the middle step of the order a `terminal` presentation uses: `kr new
--terminal-app` wins over it, and detection decides when neither says anything. A preference that
names something no longer installed is not an error, because nobody asked for it just now.

## `kr host terminal-profile`

```text
kr host terminal-profile status
kr host terminal-profile install <terminal> [--dry-run]
kr host terminal-profile remove [<terminal>] [--dry-run]
kr host terminal-profile apply
```

A terminal profile is a profile named `KalaReach` in one terminal application's own list of
profiles. Its command is `<kr> new --attach --or-shell` (Terminal's entry holds it in the form
described below; Windows Terminal's profile keeps `--hold-on-failure`), so each window or tab opened
through it creates a session and attaches to it, and each has a session of its own. Where no session
can be made, the window is still a terminal: `--or-shell` ends in the person's own shell, after one
line that says why. `<kr>` is the `kr` that ran `install`, named through the store's `current` link
when it belongs to a release of one, so an update leaves the profile pointing at the release that is
current. A release from before `--or-shell` refuses it as a usage error, so every window opened
through a profile closes at once with that message: run `remove` before going back to one.

Terminal's entry is the one that has a shell read the command. Terminal splits a command that it
runs in place of the shell at white space and reads no quote, so a store path with a space, as the
macOS store's has, would be cut in two. The entry therefore has "Run inside shell" on and holds
`exec '<kr>' new --attach --or-shell`. Terminal opens the shell it opens for a plain window, which
is the login shell or the program set under "Shells open with", and that shell reads its startup
files and then the command. `exec` puts `kr` in the shell's place, so the window still ends with its
session, and `--or-shell` ends in the person's own shell where no session can be made.

Because that shell starts first, the person's startup files run twice in each window: in that shell,
and again in the session's own shell. What they export and the directory they set reach the session,
and so does a `KR_STATE_DIR` or `KR_RUNTIME_DIR` they set, and their run time adds to the window's
start. A startup file that waits for a key, or that starts another program in place of the shell,
such as tmux, stops the command or changes it. The shell has to read `exec` and single quotes, as
sh, bash, zsh, ksh, dash, fish, csh and tcsh do and PowerShell does not, so a Terminal set to open
PowerShell cannot use this profile. The path is quoted so that no backslash stands inside single
quotes, where fish, and tcsh with `backslash_quote` set, read one as an escape, and a `!` is written
outside them, since csh applies history substitution inside. A Terminal entry that an earlier
release wrote holds the old command, `kr new --attach --hold-on-failure`, and `status` still
reports it as written and unchanged: quit Terminal and run `kr host terminal-profile install
apple-terminal` again to write the new one. The same holds for every other application's profile
that an earlier release wrote.

`install` makes the profile the application's default where every gate holds, so that each new window
or tab the application opens is a session. The gates are these, read in this order, and the first
that fails is named in the output and in `no_default` of the JSON document, with the profile written
and the default left as it was:

- The host starts with no typed `kr`: the login item stands (`kr host login-item status` shows
  `installed`), or the boot start does (enabled in the user's service manager, and its file is what
  this installation writes). The choice `service` of `kr host startup` is not this: it starts the
  host only when a command asks, never at sign-in. A window never starts a host, so each window
  would be a plain shell until a `kr` was typed (`sign_in_start`).
- The shell the person has is one KalaReach qualifies and has its startup entry, which a session
  needs (`shell_not_qualified`, `shell_entry`).
- Neither `KR_STATE_DIR` nor `KR_RUNTIME_DIR` is set in the environment of the command, because a
  window the application opens does not have it (`state_roots`).
- A trial session of the person's shell qualified: `install` runs this installation's own `kr new
  --invisible --json` as a child, bounded at 90 seconds, then closes the session it made, bounded
  at 20, before it takes the writers' lock; a session that cannot be closed is one idle session,
  which `kr close --idle` closes (`trial_failed`, `trial_not_run`).
- The application's earlier default profile starts the person's own shell, not a command of its own,
  a container or a login shell, and can be read (`earlier_default_command`,
  `earlier_default_container`, `earlier_default_login_shell`, `earlier_default_unread`); the
  setting that names the default can be read (`key_unreadable`); the application is not a Snap
  package, which does not read the profile (`snap`); and the profile is as `kr` wrote it
  (`not_as_written`). Windows Terminal gets no default (`not_written`): its profile keeps
  `--hold-on-failure`, and the person chooses it.

Where the default is made, the profile takes the look of the earlier default (GNOME Terminal and
Ptyxis copy its keys, Konsole and iTerm2 name it as the parent, and Terminal's entry was copied from
it when it was written), and the record keeps what each key held before. `remove` puts the earlier default back first: a key
the person changed since stays theirs, a key that was not set is deleted, and an earlier default that
is gone is replaced by another profile the application has, where it keeps a list. `remove` says
what became of each key once, and `--json` lists those as `defaults` (`restored`, `cleared`,
`theirs_kept`, `earlier_gone`, `not_restorable`) where a key was put back. A profile that the person
made the default by hand, or that an earlier release's record names with no default, is not put
back by `remove`: it is left until another profile is the default. Where the profile is the default,
`install` and `status` print the command, for each key, that puts the earlier default back with no
`kr`, for a person who has no `kr` left to run `remove` with. The program is quit first: one that
runs writes its settings again when it quits.

A profile that is the default starts a session for every window and tab, including the ones the
person meant as plain shells, and closing such a window leaves its session running. The application
also decides what its window does when the command ends; `kr` changes none of that. A window that
cannot make a session is the person's shell, and a failure after the session exists holds the window
for a key, so an error stays readable whichever way the window ends.

Terminal, iTerm2 and Konsole rewrite their settings when they quit, so a change made while one runs
would be lost. While the application runs, `install` records the change as pending, and `remove`
does too where the profile is the default or is Terminal's entry; a profile that is a file and no
default is taken out at once. The host looks for the program's exit and runs `kr host
terminal-profile apply`, which makes each pending change whose application has quit, from the record
(Konsole's key and earlier profile are read from the environment of the run), with the gates read
again and a trial session made first for a default; one try is made for each exit. A change that
fails, whose trial session did not qualify or whose key could not be read stays pending and is tried
at the next exit and at the host's next start; a default that is made, or is refused for a reason
that lasts (the host's start, the shell's entry), ends the change, and `apply` says which. `status`
shows a pending change under the application's line, and under the line of a profile that is not the
default it gives `not the default:` and the first gate that holds the default back now, read again
at each `status` (the trial session is not one of them). The host runs `apply` only where its roots
are the person's own, the default roots; a host that runs with a state folder of its own makes no
change and no default, and says so in its log. Run `apply` yourself once the
application has quit where no host runs. A `remove` that comes to waiting while no host runs is
refused, with the change recorded: run `kr host restart`, and the host makes it when the application
quits, or quit the application and run `kr host terminal-profile apply` in another terminal
application or an SSH login.
`kr host stop` and `kr host restart` say when a change is pending, and `kr` is not removed until
`status` shows none, because a default that names a deleted `kr` breaks every new window.

The way to a plain terminal needs no `kr`: a window of another profile of the same application, or
an SSH login. A refusal that sends the person to another terminal says it in one form: for each
application that has the KalaReach profile, where its own menus open a window of another profile,
then any other terminal of the account that is not a KalaReach session, such as an SSH login. Where
no profile is written it is the second part alone. `status` prints the same words.

The profile is separate from the other offers. `install` writes no shell startup file, no service
definition and no login item, and `kr shell install`, `kr host startup` and the desktop installer's
login item write no profile. A window opened through the profile creates a session only if the host
can start one: a managed session needs the startup entry of its shell, and `kr new` needs a control
daemon running: a window the profile opens starts none, and where none runs it says so and is the
person's shell. The command carries no `KR_STATE_DIR` or `KR_RUNTIME_DIR`, so
a window the application opens uses the default roots, except in Terminal, where the shell's startup
files may set either. `install` says so when either is set in its own environment, and a later
`remove` finds the record only with the same variable set.

| Identifier | Application | On | What `install` writes |
| --- | --- | --- | --- |
| `iterm2` | iTerm2 | macOS | `KalaReach.json` in iTerm2's `DynamicProfiles` folder, which iTerm2 reloads while it runs |
| `apple-terminal` | Terminal | macOS | a `KalaReach` entry in the `Window Settings` of Terminal's preferences, copied, fonts and colours included, from the profile the person has chosen as Terminal's default, with "Run inside shell" on and the command `exec '<kr>' new --attach --or-shell` |
| `gnome-terminal` | GNOME Terminal | Linux | the keys of one profile under `/org/gnome/terminal/legacy/profiles:/`, and its identifier in the shared `list` |
| `ptyxis` | Ptyxis | Linux | the keys of one profile under `/org/gnome/Ptyxis/Profiles/`, and its identifier in the shared `profile-uuids` |
| `konsole` | Konsole | Linux | `KalaReach.profile` in the `konsole` folder of the user's data directory |
| `windows-terminal` | Windows Terminal | Windows | `kalareach.json` in a `KalaReach` folder inside Windows Terminal's `Fragments` folder, with a profile identifier of its own |

`install` takes the identifiers of the platform it runs on and an application that is installed. A
dry run shows what would be written and writes nothing. An application installed as a Flatpak or a
Snap keeps its profiles in folders of its own, which `install` does not write to: a Flatpak is not
found, and a Snap whose program is on the `PATH` is found and given a profile that it does not
read. A watched folder that is a link to another file
system makes `install` and `remove` fail with nothing written, because the file is built beside the
folder's parent and moved in.

Ptyxis 50 starts a profile's command through `systemd-run --user --scope` when `systemd-run` is
installed. Where no user systemd session answers, such as a session bus of its own with no systemd
behind it, Ptyxis does not run the command, whatever the profile holds. A tab is opened through the
profile with `ptyxis --tab-with-profile=<identifier>`, the identifier being the last part of the
path `status` prints.

`status` writes nothing. For each application of the platform it says whether the application is
installed and what state its profile is in:

| State | Meaning |
| --- | --- |
| `none` | no profile written |
| `matches` | written and unchanged |
| `changed` | altered after `kr` wrote it |
| `missing` | the profile `kr` wrote is gone |
| `unlisted` | its settings are written, and it is not in the list the application reads its profiles from |
| `unreadable` | the program that reads it, `gsettings`, `defaults` or `plutil`, did not answer; or the application's settings schema is gone (it was uninstalled), a file that is there does not read, or the settings that name the default do not |
| `default` | the profile `kr` wrote is the application's default |
| `foreign` | a profile named `KalaReach` that `kr` did not write, left alone |

It names the applications `kr` writes no profile for, each with its reason: xfce4-terminal and xterm
have no profiles; Alacritty and kitty keep one configuration file with no list of profiles;
Ghostty's configuration is a file of the person's own, and WezTerm's a script of the person's own;
and VS Code's terminal profiles are the editor's settings. It ends with what a window opened
through the profile needs, as far as that can be read without a daemon: whether the startup entry
of the person's shell is installed, and how `kr new` starts the control daemon.

`install` refuses, and writes nothing, in these cases:

- The application is not installed. The failure is `TERMINAL_UNAVAILABLE` (exit 7) and names what
  is installed.
- A file or entry for `KalaReach` is at the profile's place and `kr` did not write it, or `kr`
  wrote it and it was changed after. Move it aside or rename it: `remove` leaves a changed profile
  as it is.
- Konsole would expand a character of the command: it expands `$` and a leading `~` in a profile's
  command, so a `kr` at such a path cannot be named.
- For GNOME Terminal and Ptyxis: `gsettings` or the application's schema is missing; the
  application's list of profiles names no default, because a profile added to such a list could
  become the default; another profile named `KalaReach` is there that `kr` did not write; or the
  settings backend does not keep what was written, as the `memory` backend does not. In that last
  case what the install wrote is taken back.
- For Terminal: its preferences must hold a profile to copy. A Terminal that is running does not
  refuse the install: the whole entry waits for it to quit, as described above.

These are usage failures (exit 2). A failure of `gsettings`, `defaults` or `plutil`, of the record or
of a file exits 1. A failure while the default is made leaves the profile written, says so, and
exits 1.

An install that fails after it began writing takes back what it wrote. For GNOME Terminal and
Ptyxis the keys go back to what they held when the write began, which for an install again is the
profile `kr` wrote before, and a profile that was in the list stays in it; each key put back is read
back by another process, and a key that is not back keeps the record's entry; a key the person
changed after `kr` wrote it is not put back over. Before a key changes,
`kr` reads it again, and a key the person changed since the keys were read for the write stops the
install as a changed profile, with the keys it had written put back and the person's key as it is.
So does a key `kr` does not write that the person set (a font, a colour): every key of the profile is
read when the write begins, again just before the first is set and a last time once the keys are
written, and an install that finds one writes nothing, or puts back what it wrote. That last read
checks the three keys `kr` writes too: one the person changed after `kr` read it back stops the
install in the same way, and keeps the value the person set.
For Terminal the preferences are read again by another process, and an entry that is not as written,
or another profile that moved, puts this entry back as it was before the write (the entry, or none)
and touches nothing else but for one case: an entry the person changed since the write is not put
back, and taking out an entry that was not there before writes the dictionary of profiles whole,
only while the preferences are as the read just before shows them, with the named limit of a removal
below. For a file, an
install again over a profile the person saved to since the install was planned does not overwrite
it: the person's file is put back and the install fails as a changed profile. Terminal's entry is
checked against the record again on the preferences as they are when the write is made, so an entry
of the name that appeared after the plan is not written over either. When the settings service or
`defaults` stops answering during the install, so that even taking the write back fails, the profile
may hold what it held before or what was to be written, or for GNOME Terminal and Ptyxis some of
each: the record then keeps both, so the profile still reads as `kr`'s, `status` does not call it
changed, and `install` or `remove` run again finishes the job. An install again that fails once more
keeps the values the profile held before the first one failed, beside the ones it was to write, until
a write holds or a removal has taken the profile out; for Terminal, whose entry is written whole,
the record names the entry it holds when the install again begins.

`install` records what it will write in `terminal-profiles.json` in the installation's state
directory before it writes anything: for a file its path and its SHA-256, for settings the keys and
their values, for Terminal's preferences the entry as `plutil` writes it, with its keys in order, so
that a font or colour kept as data is compared too. `remove` works from that record and from
nothing else, and takes out only what still matches it. A profile changed after `kr` wrote it is
left where it is, named in the output, and forgotten by the record; so is one that an install cut
short left with only some of its settings, while it is in the application's list. A profile that
is already gone is forgotten. A profile that is still the application's default after the earlier
default was put back, which is one the person made the default by hand, is left, and stays in the
record until another default is chosen. None of these is an error. A profile that cannot be read
is none of them: if `gsettings`, `defaults` or `plutil` does not answer, or a Windows Terminal
settings file is there and does not read, so that it is not known whether the profile is the
default, the removal fails and the record keeps the entry, and a removal run again finishes the
job. An application whose settings schema was uninstalled cannot be read through `gsettings`: `status`
says `unreadable`, and a removal says so and keeps the entry; install the application again and run
the removal, or take the profile's settings and its place in the list out of the settings database
by hand (`dconf`, which needs no schema). A profile that is not in the application's list is out of
the person's sight: `remove` takes
its settings out, and `install` puts it back in the list. A removal of GNOME Terminal's or Ptyxis's
profile reads every key of it before it writes anything, those `kr` did not write included, and
again once the profile is out of the list, just before it resets each key of its own, and a last time
after the resets. A key that
holds something the person put there stops the removal as a changed profile: the keys already reset
and the profile's place in the list are put back (at the end of the list), so the profile is left as
`kr` found it, and the record forgets it; if they cannot be put back the record keeps the entry. A
reset that the settings say worked and did not keep is a failure, and so is a key that another writer
set between `kr`'s reset of it and the read that checks the reset, or after that check and before the
last look, which reads the three keys `kr` resets too: the removal puts back what it had changed,
leaves that key, fails, and the record keeps the entry. A key that the person sets between
`kr`'s last read of it and its write or reset is overwritten or reset, and a key that the person sets
after the last look is not seen, `kr`'s own included: named limits, as the list's are.

`remove` without an application takes out every profile in the record, and `--dry-run` says what
each would come to. A record of a later format, or one that cannot be read, is left as it is and
named, and nothing is written. `install` and `remove` hold the writers' lock the update takes, and a
release that reads the record at another version refuses them before anything is written. A
removal of Terminal's profile checks the entry and the default again on one read of the
preferences, reads them once more just before it writes, and writes the dictionary of profiles
without the entry only if the dictionary has not moved since the first read; if it has, nothing is
written, the removal fails, and the record keeps the entry. It then reads the dictionary back by
another process, and puts the entry back if the result is not what it meant. `defaults` has no
operation that takes one entry out of a dictionary, so the dictionary is written whole, and a change
another application makes to another profile in the short time between the second read and the
write is lost: a named limit, as the shared list's is for GNOME Terminal and Ptyxis. Terminal's entry is compared as the
`plutil` on the machine writes it, so a macOS update that changes how a property list is written does
not make an entry `changed`.

GNOME Terminal's and Ptyxis's list of profiles is shared with the application's preferences window
and with anything else that edits it, and the settings database has no compare-and-set. `kr` reads
the list, reads it again just before writing, writes it, and reads it back with another process. A
change in between, or an element missing afterwards, starts the write over, up to a bound; past it
the install fails with nothing of the profile left. Two interleavings remain, and neither is
detected. Another writer landing between the last read and the write is overwritten by it: a profile
the person added in the preferences window at that moment leaves the list, or one they deleted
comes back, though the profile's own settings stay. And a writer that read the list before `kr`
wrote it and writes after `kr` read it back can overwrite the list: the profile then loses its
entry in it (`status` says `unlisted`, and `install` puts it back), or, in a removal, its
identifier returns to the list after its settings were reset.

With `--json`, each subcommand prints one document, and a failure of the command is its exit
status, with nothing printed after the document. `status` has `terminals` (for each, `terminal`,
`name`, `installed`, `profile` with one of the states above, `pending` as `install`, `remove` or
`null`, `default_made` as whether an install made the profile the default and recorded what it
replaced, `no_default` as the word of the gate that holds the default back now, read again at each
`status` and `null` where the profile is the default, none is recorded or every gate holds, `undo` as
the commands that put the earlier default back with no `kr` (none where no default was made), and
where the profile is and its `command` when one is recorded), `no_profile_to_add_to`
(each with `terminal` and `why`) and `readiness` (`shell`, `shell_entry` as `installed`,
`not_installed` or `unknown`, and `sign_in_start` as `login_item`, `boot` or `null`: what starts the
host with no typed `kr`). `install` has `ok`, `terminal`, `dry_run`, where
the profile is (`file`, `settings` or `preferences`), `command` as the program and its options,
`default` as whether the profile is now the default, `pending` as whether a change waits for the
application to quit, `no_default` as the word of the gate that held the default back (or `null`),
`undo` as the commands that put the earlier default back with no `kr`, `roots_from_environment` and
`readiness`; a dry run gives `false`, `false` and `null`. `remove` has
`ok`, `dry_run` and `profiles`, each with `terminal` and a `result` of `removed`, `already_gone`,
`left_changed` (with `left`, the place it was left), `left_default`, `pending`, `not_recorded` or
`failed`, and `defaults` where a key of the default was put back; a dry run gives the profile's state
in place of those. `apply` has `ok` and `applied`, each with `terminal` and a `result` of
`nothing_pending`, `waiting`, `made_default`, `already_default`, `no_default`, `removed` or `failed`. The `failed` entry of a profile that could not be taken out carries `code`, `message` and
`exit_code`. A removal that cannot take out one of its profiles takes out the others, says which it
could not, and exits with the status of the first it could not take out: 1 for a failure of a tool,
the record or a file, 2 for a missing `gsettings` or a missing schema, or for a removal that waits
for a running application while no host runs.

## `kr host descriptions`

`kr host descriptions` shows what session descriptions offer on this host and changes the two settings that govern them. With no option it only reads. It prints the settings, the model's name, its exact size in bytes, the addresses a fetch would reach and that no account is needed, whether anything has been fetched, and what state inference is in. The cost is shown before anything is fetched, and nothing is fetched until the `--download` option is given.

| Option | What it does |
| --- | --- |
| `--on`, `--off` | Turn descriptions on or off. Off stops a fetch that is running and ends the description process |
| `--battery on`, `--battery off` | Allow or forbid inference while the host is on battery |
| `--download` | Fetch the model's files, check each against the profile and keep them |
| `--cancel` | Stop the fetch that is running and remove what it wrote |
| `--environment <id>` | Act in another environment than this installation's own |

The options `--on` and `--off` are mutually exclusive, and `--download` cannot be combined with
`--off` or `--cancel`. One action on the settings and one on the download can be given at the same
time. The settings are recorded in the host's configuration and a fetch is started in the daemon,
and the command prints what setup shows afterwards, so the output of `--download` is what setup
shows once the fetch has been started. A battery setting that is neither `on` nor `off` is a usage
failure and changes nothing.

With `--json` the same answer is printed as a document with the fields `offered`, `enabled`, `on_battery`, `profile_id`, `asset_bytes`, `sources`, `download`, `fetched_bytes`, `failure`, `can_cancel`, `can_disable`, `needs_hosted_account`, `unavailable`, `state` and `paused`. The daemon of the environment must be running when this command is run.

## `kr detach`

`kr detach` removes one attachment and leaves the session running. Run inside a managed root shell
it takes no identifier: the session already knows which terminal the command's own line was typed
in, because the root integration records the originating attachment and input epoch through the
editor fence at the moment the line is accepted. That record is what the detach resolves against,
so the terminal that gets removed is the one the person is sitting at, never whichever client
happens to hold the input lease by the time the command runs.

What connects the running command to that record is a capability, not anything about the process the
command runs in. The worker mints one secret for the line it has just recorded and gives it to that
line's own execution, through the integration, in `KR_DETACH_TOKEN`. `kr detach` with no
`--attachment` presents whatever that variable holds and the session answers from it alone: one
line, one capability, one attachment. Nothing about a caller's process is read, because nothing
about a process says which line it belongs to: it can be started by an earlier line, resumed from
the background with `fg`, left running after the line that started it finished, or share the shell's
own process group because job control is off. Each of those is a caller that looks exactly like the
line running now and is not it.

The capability lasts as long as its line runs. It ends when that line's command reports the status
it exited with, when the reader comes back at a later prompt, when the next line is accepted, and
when the integration is lost. A client taking the input lease part-way through does not end it,
because the line goes on running and goes on belonging to the terminal it was typed in.

Run anywhere else it takes an identifier, because a caller outside a line holds no capability.

Everything else returns `AMBIGUOUS_ATTACHMENT` and names no attachment: a caller presenting no
capability, one presenting a capability that is not this session's current line's, a line whose
input came from more than one attachment or epoch, a line accepted without a valid fence, an
origin whose terminal has already left, a session whose root editor has accepted nothing yet, and
a `native_compat` session, which records no origin at all. The refusal says `Use kr detach
--attachment <id> to detach`, and passing `--attachment <id>` is the answer to every one of them.
One remaining terminal is not proof that it is the one the command came from, so it is not treated
as one.

Against a worker of another compatibility level, `kr detach` hands over to the `kr` of that release as
`kr attach` does, naming the session by its identifier and carrying `--attachment` along. When the store holds no
`kr` of that release it is refused with exit code 8 (`UNSUPPORTED_SCHEMA` in `--json`). A worker of another
public major than the `kr`'s refuses its hello and is not handed over.

The Zsh, Bash, fish and PowerShell packages all export the capability. It reaches each of them in the
answer to `root.command.accepted`, which they send, and each puts it in the environment of the
command it is about to run.

## `kr close`

`kr close [id]` closes a session through the control daemon where one is running, and through the
session's worker when none is. It sends one request, under an action it makes for it. When the
outcome of that request is not known (see the exit codes), the command ends with exit status 1 and
`OUTCOME_UNKNOWN`, names the action and the `kr action read <action> --session <session>
--environment <environment>` that shows what the host holds of it, and sends nothing again. If the session's worker holds that close as an
outcome it could not establish, a plain `kr close` is refused while it does. The refusal gives the worker's words, which name the
earlier close, and then the `kr action read` command that shows it and the `kr close <session> --environment <environment>
--after-unknown <action>` command that makes the later request.

`kr close [id] --after-unknown <action>` is the person's later request. It reads that action's
receipt from the session's worker, which also notes for the worker that this caller was shown it,
prints the receipt on standard error, and sends a new close that names the action and the revision
shown, through the control daemon where one is running, which passes the request to the worker
whole. It refuses, with exit status 2 and nothing sent, an action that is not a close or whose
receipt does not stand in the `unknown` state; an action the worker holds no receipt for is the
worker's own refusal. For a session with no descriptor, because it has closed or its descriptor
cannot be found, there is no worker to read an earlier close from: the command exits with 2 and
sends nothing. When a descriptor remains but its worker is gone, the command exits with 3 and
sends nothing. When the receipt cannot be shown on standard error, the command exits with 1 and
sends nothing, because a later close names a result the person was shown. When the new close's
outcome is not known either, the command
stops again with `OUTCOME_UNKNOWN` and names the new action, which the flag then takes in turn. An
earlier close that stays unknown keeps holding later plain closes back while the worker lives; the
worker names the newest one in its refusal, and that is the action the flag takes. A failure of the
control daemon's own connection to the worker reaches `kr` as the daemon's refusal, and is reported
as that refusal, without the action named.

`kr close --idle` closes the sessions that nobody can miss. Closing a terminal window leaves its
session running, so a host whose every new window is a session collects them. The command lists the
live sessions of the environment and closes each one that has no attachment, whose root is a shell
and not a command, whose foreground is that shell at its prompt, that has nothing running under the
shell, and that is at least a minute old. A session whose foreground is not read, and one whose
shell's children cannot be read, is left. Each session is read again just before its close, and the
closes are asked together under one bound of 60 seconds for the whole command; a close not answered
by then is not counted and is not taken back. The command names no session and takes no
`--after-unknown`. It prints one line, `closed <n> idle sessions in environment <id>` (`closed 1 idle session` for one), and with
`--json` gives `ok`, `closed` and `environment_id`.

## `kr wait`

`kr wait` waits for the end of one command that runs in another session and prints how it ended. It
is for a program that started a long command in a session, such as a build or a test run, and has to
know when that command is over. It reads nothing else of the session: no command line, no directory
and no output.

```text
kr wait <session> [--timeout <time>] [--json]
```

`<session>` is a display number or an identifier, looked for in the environment the command runs in:
inside a session, that session's environment; outside any session, as a plain terminal of the same
person is, this installation's own. A session of another environment is answered as one that does
not exist, in the same words. Where the caller cannot be placed, because the session variables are
set and no worker claims the process or the caller's own session cannot be read, the command does
not start, and exits with 3. A session cannot wait for its own command: that is refused, with 2.

`--timeout` is a whole number followed by `s`, `m` or `h`, from `1s` to `24h`. The default is `10m`.
The time starts before the session is looked for and covers every stage: each connection and each
question has a bound of its own, never more than the time left, and a question that is not answered
has its connection closed and not used again. The clock counts a computer's sleep, and the time is
tested before an answer is taken, so an answer that arrives after a pause past the time is not taken.
The time cannot stop a call that blocks: the lookup of the session and of the environments, which
read the host's files and its registry, and the writing of the last line. While one blocks, neither
the time nor a signal acts until it returns.

The wait binds once. It binds to the command that runs in the session when its first question is
answered or, when none runs, to the next command that starts there. It then asks about that command
alone, and never about another, over one connection, once a second. A lost first answer is asked
again with the wait's own identifier, so that, while the worker holds the wait's binding (it holds
the newest 256 waits), it never leads to a binding to a later command, and a wait never binds again
to a replacement of the session or of its worker. While the control daemon says that the session
lives, the wait goes on through a restart of the daemon.

The status of the command is printed and is never this command's own exit code, which would collide
with the codes below. A script reads the status from `--json`.

| Outcome | Text | Exit code |
| --- | --- | --- |
| `ended` | `ended with status 7 after 4.2 s` | 0 |
| `not_available` | `not available` | 12 |
| `closed` | `session closed` | 13 |
| `no_shell_integration` | `no shell integration in that session` | 14 |
| `timed_out` | `time ran out` | 15 |
| `interrupted` | `interrupted` | none: a signal ends it |

`not available` is said when the worker cannot tell how the command ended and never will: it no
longer holds the command, another command followed it before it ended, a report of its own line
and stamp was left out by the time boundary, privacy mode is on in that session, or the caller's
history of the session does not reach its start. A session that closes during the wait ends it
with `closed`, also while its worker still answers. `no shell integration` is said for a shell
with none or one whose handshake failed; a managed session whose shell has not finished its
handshake has no command yet, and the wait goes on. The host not being reached for the rest of the
time ends the wait with 3, and a session whose worker cannot be asked how a command ended, such
as one that started before the host was updated, is refused with 8 and is sent nothing: start a
new session. A host under an organisation's rule that holds new methods gives the same refusal
until it is updated.

What the serials show. A serial counts the commands that were kept, plus the serials that were
spent for a wait bound at rest. A privacy turn-on, a report of a new line that is not a kept start
and a report about no command that runs here each spend, once, the serial that some wait held at
that moment, whatever was typed. So the serials are not an exact count of the kept commands, and
the waits of other callers spend them too. Any caller with the right can see a spent
serial in a later answer, so it learns that some wait, not only its own, was bound at rest when a
period began; a period spends at most one serial. No answer carries a time or a count of the
reports that were processed while privacy mode was on.

One thing remains visible after privacy mode is turned off. A line that was typed while it was on
can report its start after the turn-off, and the time boundary then leaves it out. While such a
line runs, a wait on that session asked again and again ends at once with `not available` (12),
where on an idle session it goes on until its time runs out (15). A caller that binds a fresh wait
at rest in each gap between two such reports can count them one at a time, and a waiter in a loop
leaves that count readable later in one serial.

With `--json` the command prints one document with five members, always: `outcome` (the word in the
first column), `exit_status`, `duration_ms`, `started_at_ms` and `ended_at_ms`. The last four are
`null` unless the command ended; the end is the start plus the duration, added by the session's
worker, which reports the command as not available when the sum does not fit. No command line,
directory, serial, identifier or name is in it. An ordinary failure, such as a usage mistake, an
unknown session or a host that is not reached, is not this document: it is the ordinary failure
document, with its own code.

Who may ask. The local owner alone may. The control daemon has no route for the read, so a paired
device, a share guest, a workflow and a local caller under a grant cannot ask through it. The worker
takes every process of the same account for its local owner, as it does for `session.read`; the
limit of a wait to the environment of the session that runs it is this command's, not a boundary of
the worker, and a process bridge is a second way to ask that gives no more than `session.read`
gives over the same bridge. The right to view the session and the history are decided before any
state or count of commands is given, at every question, and a right that was withdrawn ends the wait.

An interrupt, a hang-up and a terminate each print `interrupted`, or its document with `--json`, and
then end the command by that signal, so that a loop that called it stops. The three are watched from
before the session is looked for, and a signal that comes while a call that cannot be stopped
blocks acts when that call returns. The one exception is a signal that was ignored when the command
started, as `nohup` leaves a hang-up: it stays ignored. On Windows a console
interrupt or break prints the same line and ends the command with the status 0xC000013A, which is
what the console gives a process that an interrupt ended.

The cost is about 600 questions for the default time and at most 86,400 in a day for one waiter, over
one connection. Each question takes the privacy fence's note, the session and the fence's lease
within one budget of 250 ms for the three together, and then the session's input domain with no
budget. The questions go to the worker alone, but the command reads the session's entry in the
control daemon's registry (`session.read`) when it looks for the session and each time a worker does
not answer. No attachment is made and no journal entry is written. A privacy turn-on of the session
waits up to five seconds after the last answer to a wait, because the answer is made under a lease
of that length. The worker remembers what each of
the 256 newest waits of a session was bound to. A wait whose first answer was lost, and that asks its
first question again after 256 newer waits have bound, is bound again as a new wait, to what runs
then. A wait that names its serial is answered from the worker's records for that serial, whatever
the 256 hold, so a long wait does not end because other waits came.

The connections are shared. A wait keeps one connection to its session's worker for as long as it
runs, and that worker serves 64 connections in all, attachments and the control daemon's link
among them. New waits can hold up to 32 of them for their whole life, and while the attachments are
at their own limit a reconnect or the daemon's link then finds no place until a wait ends. A
question that names a serial is never counted, so a wait that reconnects, or a new wait that took
the place of one, is answered at any count. A question
that would bind a new wait is refused while the worker serves more than 32 connections, the
asking one among them, and the command ends with code 8; a wait that is bound goes on at any
count. The count is taken at the moment of the question and keeps no place: connections that come
later can still fill the worker's 64, and a client that is refused need not go away. When the three
acquisitions of a question take longer than their 250 ms budget the worker answers `busy`, and the
command asks again over the same connection.

## `kr export`

`kr export` writes the output a closed session retained to a file you name. The session is named by
display number or identifier. `--environment` says where it lives, as it does for `kr attach`: one
of this host's own environments by identifier, or an enrolled WSL distribution or container by label
or identifier.

```text
kr export <session> --output <file> [--environment <id|label>] [--max-bytes <bytes>]
          [--format json|asciicast]
```

A session that has not closed is refused, because its worker still owns its output. Export it after
it ends. A session whose worker the daemon has not confirmed ended is refused with the daemon's own
answer. For an enrolled environment the command opens a bridge that starts nothing. A distribution
or container that is stopped is reported as `ENVIRONMENT_UNAVAILABLE` and no file is made. A create
or an attach starts an environment, and an export does not.

Privacy mode fences the read. While an environment's privacy mode is on, nothing is exported from
it, closed sessions included. A session that still owes the cleanup privacy mode asked for is not
exported either, because what its worker retained is not known to be gone. Both are refused with
`PERMISSION_DENIED`, and the message names the reason. The command reads privacy mode before the
first page of output and again after the last. If it changed in between, nothing is written and the
command tells you to export again. Turning privacy mode on after the file exists cannot recall the
file.

The retained output is the raw bytes the session's terminal received (on Windows, ConPTY's rendering of what the program did), and those bytes include what the program
asked the terminal to do: write the clipboard, raise a notification, ring the bell, ask what the
terminal is. A file that kept them would do those things again to whoever replayed it. So the
command reads the output through the terminal engine that read it the first time, and the file
carries only the spans the engine clears for a terminal to draw. Everything else is counted by kind
under `omissions`: clipboard writes, notifications, progress reports, bells, questions the program
asked the terminal (a read of the clipboard is one), image and window requests, sequences the engine
has no class for, control strings it dropped, malformed text, and the bytes not carried. The kinds
are the ones the engine counts; the bytes not carried include others it does not. The content of a
clipboard write appears nowhere in the file.

The archive can have lost the start of the output, or a range inside it. Output that resumes after
such a gap can begin inside a control string whose start is gone: the end of a clipboard write looks
like text, and the byte that closes it looks like a bell. The archive does not say what state the
terminal was in, so after a gap nothing is read until a point that ends every state: a cancel or a
substitute character, or a string terminator (an escape and a backslash) that follows a byte other
than an escape. A bell, an escape alone and a line ending do not count: a bell ends only some
strings, a string being discarded for its size keeps an escape, and a string carries line endings as
part of what it holds. Output with no such point after a gap is not read, and every byte skipped is
counted under `output_resumed_mid_stream`. A gap the archive reports on every page without skipping
anything is listed once.

By default the file is one JSON document of the format `kalareach-session-export/2`. It names the
session and its environment, and carries the session's summary, its closure record and the last
size the session had. The output is a list of chunks, each with the cursor it starts at, the
wall-clock reading of when its first byte was written (`at_ms`, null for a chunk the host recorded
no time for) and its bytes as unpadded base64url. A chunk never spans two stretches of output that
were timed apart, so each has one time. Beside it are the cursor the read began at, the next
cursor, the oldest cursor the archive still retains, and under `gaps` every range the archive no
longer holds, each with its cause. Every 64-bit value in the file, such as a cursor, a time, a
count or a display number, is a decimal string, as the protocol writes it, so a reader that holds
numbers as floating point loses no digits.

With `--format asciicast` the file is an asciicast v2 recording of the same output, read through the
same terminal engine, so it holds the same spans and no more. Its header gives the session's last
size, the time of the first timed piece in whole seconds, and, under `kalareach`, the omissions the
file declares; its events are the pieces as text, each at the number of seconds since that first
piece. An event is never earlier than the one before it, so a wall clock that stepped back is not
played backwards, and a piece with no recorded time plays with the one before it. A piece cut in
the middle of a character carries its start into the next piece when the two are adjacent, and
bytes that are not text are not written; they are counted with the bytes not carried. A recording
needs at least one timed piece: for a session whose host recorded none (it closed before the host
kept times, or its record is lost), or an environment whose daemon is of a release that does not
record them, the recording is refused with the reason and the JSON document can still be made. A
session with no retained output gives a recording with no events.

The file says what it does not hold. The host records when output was written in stretches and not
byte by byte: each time is the reading when the first byte of its stretch was written, so a byte
was written at or after it. Bytes with no recorded time are counted under `output_timestamps`, and
bytes whose time was read from a wall clock the host could not prove under
`output_clock_unproven`. The archive keeps the session's last size and not the sizes before it, and
it does not report whether it lost output beyond the gaps it lists. Each of these is declared
under `omissions`. A session whose own record is gone is exported with its shell, working
directory, execution context, shell mode, creation time and size set to null, and `omissions` says
they are not known.

`--max-bytes` bounds how much retained output is read, 16 MiB by default, and must be at least one.
The start of what is retained is kept, and when output is left behind the file says `truncated`.
A session keeps at most 128 MiB, so `--max-bytes 134217728` reads all of it. The file holds at
most 192 MiB. A read that would take it near that size stops at a page, keeps the start of the
output and says `truncated`, whatever `--max-bytes` is. The
file is created new. Something already at the name, a link included, is refused before the output is
read and again where the file is made, and is left as it was. The bytes go into a file beside the
final name, which is given its name without replacing anything, so a failed export leaves no partial
file. The mode is 0600 on Unix, and on Windows the file takes the access list of the folder it is
in. On Unix the file is given its name by a hard link, so an export to a FAT or exFAT volume, or to
some network shares, is refused. Windows gives it its name by a rename that replaces nothing, and has
no such limit. Nothing is uploaded, and no destination
is chosen for you.

With `--json` the command prints one document: `ok`, `session_id`, `display_number`, `path`,
`format` (`kalareach-session-export/2` or `kalareach-session-recording/1`), `bytes_read`,
`bytes_carried`, `bytes_untimed`, `gaps`, `truncated`, and `omissions`, the kinds the file
declares. As in every other command, its counts are numbers.

## `kr backup setup`

`kr backup setup` sets up backups for this host. It displays a recovery kit once and configures a backup of closed sessions and the host's configuration, made at most once a day. The kit is the only way to read those backups if you lose this host, and KalaReach does not store a copy of it.

```text
kr backup setup [--replace] [--environment <id>]
```

`--environment` names the environment to act in by identifier. Without it, the command acts in this installation's own.

This command requires that this host has chosen a storage service (set by `storage.origin`), and that you are signed in to an account on that service with the backup scope (see `kr account sign-in`). It runs at a terminal on macOS, Linux and Windows. On Windows, run it in a console window or in Windows Terminal. The kit is shown there once. A console window can keep it in its buffer, where programs of your Windows account can read it until the window is closed or the buffer is cleared, and Windows Terminal can save a window's text when it closes. Clear the buffer when the kit is stored. It must be run with standard input, standard output and standard error attached to a terminal, and it has no `--json` form. It must not be run inside a KalaReach session, because the session worker's retained output would contain the recovery kit and would be accessible to the agents in the session.

On macOS and Linux, before it makes the recovery seed, the command keeps its own process out of a core dump, to reduce the risk of the seed being recorded on disk. It sets the process resource limit for core size to 0 and, on Linux, it also sets the process to non-dumpable, because a core pattern that pipes to a handler ignores the limit. If either of these operations fails, the command makes nothing.

On Windows, before it makes the recovery seed, the command ends itself at once on an unhandled exception that reaches its own filter, so Windows Error Reporting makes no dump of it. It also sets the access lists of its process, its threads and its token, so that a program of your account that opens them later, to read the command's memory, to make a dump, to take over a thread or to change what the command's later threads allow, is refused. It refuses if a list cannot be set, if a list reads back other than set, or if a debugger is attached. This does not cover a handle that a program opened before the command set its lists: the console window's own program (conhost.exe, or OpenConsole.exe in Windows Terminal) always keeps one with full access, and the program that started the command usually keeps one, so a program of your account that copies the handle from either is not stopped. It does not cover a crash that Windows reports without exception handling, such as an out-of-memory abort, dump settings that an administrator makes, programs that run as an administrator with the debug privilege or as the system, the page file, the hibernation file, or the text in the console window.

The command asks the daemon where this host stands. It stops, and says why, if no storage service has been chosen for this host, if you are not signed in or are signed in in a way that cannot carry a backup request, or if a setup is already under way for this host. If backups are already set up for this host, it names the fingerprint of the kit in use and tells you to use `--replace` if you want a new kit. Otherwise, it prints a plan and asks for `yes`. The plan states that the retained output of closed sessions and the host's configuration will be backed up at most once a day, when something has changed, and that a session that is still open is not backed up until it closes. It states that everything is encrypted on this host and that the service holds ciphertext only. It states that setup turns managed backup storage on for the account when it is off, that nothing is read while privacy mode is on, and that the backups belong to the account signed in now, so that if this host signs in as another account, it stops backing up until it signs in as this one again or is set up again with `--replace`. It also states that the host keeps the newest backups the account's retention records, at least two and at most 30, and deletes the older ones at the service, which charges for deleted storage for seven more days. A backup that privacy mode has drawn a line under stays until you delete it, so the account can hold more than 30.

If you answer `yes`, the kit is written straight to the terminal, once. The terminal's scrollback keeps it until you clear the scrollback. On Windows the window's buffer can keep it; the Windows paragraph above says who can read it. Below the kit, the command prints the kit fingerprint: eight symbols in two groups of four, taken from a hash of the recovery key's public half. The fingerprint says nothing about the seed. It tells you which host a kit belongs to only if you keep the two together. The kit contains the recovery seed, the bundle's locator and the service's origin.

To show that you read the kit, type the last eight symbols of its `seed:` line. It does not matter whether you get the case wrong, or whether you include or leave out dashes or spaces. You get three tries. Then type `yes` to say that the kit is stored. Until you have done both, the command writes nothing to the service and this host records nothing. On Windows a console can keep the eight symbols you type in its command history for that window, so close the window when you are done. The daemon never sees the seed. It is given the recovery key's public half, the bundle's locator and the sealed bundle, and from the kit it keeps only the public key and the kit fingerprint.

The daemon then writes the bundle to the service, has this host's owner key enrol the host's writer for the archive, turns managed backup storage on if it is off, and records the setup. The command ends in one of three ways.

If the host is set up, the command prints the fingerprint, and the kit is in use.

If the command says that nothing was set up, the kit opens nothing and you can delete it. If you can mend the cause (the sign-in, an account with no allowance for backup storage, a change of account during the call, or a refusal by the service), the command offers the same kit again. Type `retry` once you have mended it. The command makes this offer three times at most.

If the daemon could not say how the call ended, this command repeats the call with the same bytes, waiting as the answer says, up to five times. However, some endings are not repeated: the command gives up immediately and states that the outcome is unknown. These endings are if the daemon refuses the call after it was sent, if the connection to the daemon fails once the call was sent, and if the user interrupts the command with Ctrl-C while the call is under way. In these cases, the daemon may have already recorded the setup. Also, if the daemon declines a repeat of the call, the command gives up immediately and states that the outcome is unknown. An earlier try whose answer was lost may have recorded the setup. Finally, if the daemon declines the call for an archive that this host already records, the command gives up immediately and states that the outcome is unknown. Only if the daemon states that it did not record any setup, the command can say that the kit does not open anything.

If the outcome is unknown, the kit should not be deleted until `kr doctor` is used to clarify the situation. If `kr doctor` states that backups are set up with the fingerprint of the kit, the kit is in use. If `kr doctor` states that there is no setup and that no setup is in progress, the kit does not open anything. For any other fingerprint displayed by `kr doctor`, a later setup call may have replaced the setup and the kit should not be deleted.

When run with the `--replace` option, this command sets up backups again with a new kit. The old kit is then no longer the kit of new backups. Also, the upload of unfinished backups to the old archive is stopped. However, the old archive and the bundle for the old archive remain at the service until you delete them. If the outcome of the command with the `--replace` option is unknown, the new kit does not open anything if `kr doctor` displays the fingerprint of the old kit and states that no setup is in progress. For any other fingerprint displayed by `kr doctor`, a later replace call may have replaced the setup made with the new kit and the new kit should not be deleted.

Whenever the command ends in a way that lets it run, it puts the terminal back and throws away input still waiting, so text you pasted past your last answer does not reach your shell. On Windows this holds for input already in the console's queue when the throwing away succeeds; putting the console back and throwing input away can fail. If the console does not give up a read within two seconds, the command says so and ends without putting the console back or throwing input away. Text that Windows Terminal has not yet passed to the console can still reach your shell. A forced end stops it before it can, and on Windows so do closing the window, signing out and shutting down. Ctrl-C stops the command at any point. If the kit had been shown by then, the command says whether the kit opens nothing or must be kept.

## `kr backup restore`

`kr backup restore` allows you to open a backup of this host's data by providing the recovery kit. The data is written to a folder you create. It is not imported into this host. That is, no keys or grants or devices come back, and any host configuration in the backup is written for you to read, and is applied only if you pass `--apply-configuration`. A restore through the daemon requires this host to be signed in to the storage service that `storage.origin` names: the managed account service with `kr account sign-in`, or a service you run with `kr account sign-in --storage`. A kit that names only another service is refused by name, and the restore reads backup data only from that one service. A restore from an export file (`--from-export`) opens only with the kit that the file was made with.

```text
kr backup restore --into <folder> [--kit-file <path>] [--archive <id>] [--from-export <path>] [--accept-older <generation>] [--apply-configuration] [--preview | --confirm-plan <digest>]
```

The recovery kit is never provided as an argument. It may be provided in a file with the flag `--kit-file`, which has to be a regular file. It may be provided on standard input if standard input is not a terminal. On Unix systems, it may also be provided on standard input if standard input is a terminal. If provided on standard input at a terminal, paste the recovery kit as a single document. No characters are displayed. The recovery kit ends at the first empty line following its first line, or at Ctrl-D, or after 2,048 bytes. On Windows systems, provide the recovery kit with the flag `--kit-file` or via a pipe. Save the kit as UTF-8 text. Windows PowerShell 5.1 writes UTF-16 with `>` and `Out-File` unless you give an encoding, and a UTF-16 file is refused. Delete the file after the restore. The recovery kit is read in a way that ignores an initial byte-order mark and treats CR LF as a line end, so that it may be provided in a file created by a text editor. The recovery kit is read into a buffer that is cleared, not into the standard library's input buffer, which is not cleared. After reading the recovery kit, the names of the services specified by the recovery kit and the first eight characters of the recovery kit's locator are printed with echoing turned on, and nothing else of it. If the recovery kit was typed at a terminal, you must type `yes` to use the recovery kit; this gives you the chance to see a mistyped locator before it is used. A question discards whatever was typed before it was shown, so an answer is always to what is on the screen. If you provided additional text when pasting the recovery kit at a terminal, that text is discarded when the terminal is returned to you; it is not read by the shell or saved in the shell's history. (The shell will read it if you paste after the command has returned the terminal to you.) This command refuses to run inside a KalaReach session, because the session's worker keeps its output and an agent running in the session can read it. At any time, you may press Ctrl-C to return the terminal to you, remove the files this run made, and stop. On Unix systems, a hang-up or a termination request does the same, and the prompt stops waiting after ten minutes without input.

If the flag `--preview` is provided, the restoration plan is printed but no files are written. The restoration plan identifies the service, archive, and generation, prints the time the writer signed the generation and the identifier of the writer's key, and says where the generation stands against the checkpoint in the recovery bundle. It lists the files that would be written, along with their sizes, and any members that would not be written, along with the reason they would not be written. It says what the restore does to the recovery bundle once the files are written: records the generation it verified, finds it already recorded, keeps a newer checkpoint it already holds, or, for a restore from an export file, records nothing because no service is reached. Finally, it prints a digest of all of that, the destination folder and the environment. To write the files listed in the plan, provide the digest of the plan via the flag `--confirm-plan`. If you are running at a terminal on a Unix system, you can type `yes` to confirm the plan instead. If any of these change (for example, the generation is newer, or the destination folder or environment is different), the digest will be different and no files will be written. Confirmation of a plan is local only. It adds no authority, and it is not one of the owner's confirmed actions.

`--from-export` restores from an offline export file instead of from the storage service, with the same kit and the same checks. The companion writes the file: the recovery bundle exactly as the service holds it and one archive's newest generation, as ciphertext. No service is reached and no sign-in is needed, so a host that has lost its account, or a service that has gone, can still restore from a copy kept elsewhere. The file adds no protection of its own and holds no kit text; it is read whole into memory, and a file larger than an export is, an archive of more than 256 MiB of ciphertext among them, is refused by name. A file that is not an export, that is in another format than this release reads, or whose bundle does not authenticate under the kit restores nothing. The recovery bundle at the service is not changed by such a restore, so it records no checkpoint, and the output says so.

A recovery bundle that holds saved settings can be read by `kr` 0.79 and later. An earlier `kr` opens the bundle, cannot read the settings member, and says that the bundle did not authenticate; update `kr`, then run the restore again. A bundle that `kr` opened and cannot read says: "Your recovery bundle opened, but this version of KalaReach cannot read it. A later version may have written it. Update KalaReach, then try again." When the recovery bundle has no room for both the generation's record and the saved settings, `kr backup restore` writes the record, removes the settings from the bundle, and says so.

A recovery kit may name several services. A restore through the daemon uses the one service this host is configured for, wherever the kit lists it, and reaches no other; a kit that names none of this host's services is refused by name. A restore from an export file reaches no service, and the kit must name the service the file was made at. The kit `kr backup setup` prints names exactly the service this host is configured for.

`--archive` names the archive when the recovery bundle names more than one at this service. Without it, a bundle that names several is refused, and the refusal lists each with its newest generation.

Files are named based on the role and number of the member and not based on the archive from which they were obtained. Session files are written as `session-0001.json`, `session-0002.json`, and so on, in the format written by `kr export`. The configuration file is written as `configuration.json`. A member that holds a key the table never restores, a host authority, a revoked grant, or a name this host's archives do not carry is listed in the restoration plan along with the reason it is not restored, and it is not read. A session larger than 192 MiB, a configuration larger than 1 MiB, and any member that would take the total past 1.5 GiB, with every member after it, are listed in the restoration plan as not restored and are not read. A manifest of more than 4,096 members is refused as a whole.

Create the folder yourself. The folder must exist, be empty and be a folder and not a link to a folder. On Unix, it must belong to you and must not be writable by every account, although it can be writable by a group, because that is your choice. A `.DS_Store` file in the folder counts as not empty. After you confirm, the command opens the folder once and holds it open, so a rename or a link put at its path afterwards reaches no write and no removal. It never makes, removes or replaces the folder itself. Each file it creates is new and, on Unix, has mode 0600, and is synchronised. On Windows, each file takes the access list of the folder. A writer you admitted to the folder can still replace a name between the command making a file and removing it, and the command removes only, by name, the files it made. Before the first member is downloaded, the command tries to give a finished file its name without replacing an existing name, and it refuses to go on if it cannot, as on FAT or exFAT.

`restore.json` is written last and given its name whole. It contains the plan as you confirmed it and a description of what has been written, what was not and why, and it does not contain the seed, its checksum or the locator. A folder without a `restore.json` file is an incomplete restore. If a run fails or is interrupted before that, the files it wrote are removed. If the program is killed, however, they remain, and the next run finds the folder not empty and refuses to run. You will need to remove them.

Because a restore puts content on disk outside what this host retains, it follows the rules of `kr export`. It refuses to run while privacy mode is on. Privacy mode is checked before the command asks for anything, and again after the final file has been written. If privacy mode is on then, or its generation has changed, the files are removed and no record is made. Turning on privacy mode after `restore.json` has been created will not cause the files to be removed, however, and privacy mode never removes the restored folder, since it is yours.

When the storage service asks to be left alone, the daemon sends it nothing until the time has passed. The command waits for that time, prints a message to the error stream to say how long, and then asks again, at most five times for each read. If, after five waits, the service still asks for quiet, the command stops, removes the files it made, and says when to try again.

A recovery bundle gives one flat set of writers, so any writer the bundle trusts can verify any of the owner's archives at any generation. When a writer is replaced, the old one continues to be trusted for as long as the bundle contains it. An older authentic revision of the bundle still opens and supplies an older checkpoint. The plan shows which revision of the bundle is being used and the generation it last verified, so that you can see both. After the files and `restore.json` are written, the command records the generation it verified in the bundle at the service. It reads the bundle again, opens it with the kit, changes only that archive's checkpoint, and writes it back so that it replaces the bundle only if no one has changed it since. A writer, a producer or a checkpoint that another device added in the meantime is kept, and the command reads and merges again if it finds the bundle moved. A service that refuses the write for now is asked again after a pause, at most three times, and the output then says why the checkpoint is not recorded. A checkpoint never goes down: a restore of a generation older than the one recorded, which you accepted, leaves the bundle as it was. The same generation recorded with another manifest is refused and reported. If the checkpoint cannot be recorded, the restore stays done and the output says why and that restoring again records it. The next restore then refuses a service that offers an older generation. This has limits. The first restore after a loss has nothing to compare with, and a service can hold the bundle back as well as an archive. A checkpoint you can trust independently of the service comes from pairing.

`--accept-older <generation>` is for a service that was put back to an earlier state on purpose. Without it, a service that holds an older generation than the bundle recorded is refused, and the refusal names the generation the service holds, the generation the bundle recorded and this flag. With it, exactly the generation you name is restored, and only if the service holds that generation and nothing newer. A name given when the service holds the recorded generation or a newer one is refused by name, because that generation needs no such word and would otherwise be restored under one you gave for another. The plan shows that you named it, and its digest covers it, so a confirmation made without the flag does not write. The flag does not lower the bundle's checkpoint, the plan says the bundle keeps the newer one, and it never accepts the recorded generation's number with another manifest.

`--apply-configuration` applies the backup's device configuration to this host after the files are written: the preferences, the named profiles, the default profile, the description settings and the agent choices. The plan shows which parts change and the digest covers the document that would be written, so a confirmation of another plan writes nothing. The document is read again when the configuration is applied, after the files are written: one that changed since the plan was shown is not written over, the output says so, and the files and the record stay. It never applies the ceilings, the services this host selects, the references to secrets, the commands a workflow runs or how the control daemon starts: those stay as the host has them, and `kr host startup` remains the way to change the last. It does not apply the variables a session is given or the packages whose command integration applies, in the base preferences or in any profile, because they can carry a secret and run code: the host keeps its own in each set the backup has. The restore replaces the set of profiles with the backup's, so a profile this host has and the backup does not is removed with its own variables and integrations, and the plan lists the named profiles among the parts it changes. A preview in words, the `--json` plan and the result name each set of preferences that held some, the base preferences and each profile by name, and never a variable or a value; the plan you confirm at the terminal says how many sets, and the result names them. The backup's `configuration.json` in the folder holds what was left out for you to add by hand. A configuration from a newer release than this one reads is refused by name, and nothing is written. It also does not restore keys, grants or pairing; after a loss, pair this host's devices again with the owner's authorisation.

With `--json` the command prints one document. For a preview it has `ok`, `written` set to false, `folder`, `service`, `archive`, `backup_generation`, `published_at_ms`, `writer_key`, `standing`, `bundle_revision`, `digest`, `files` (each with `file`, `bytes` and `role`) and `not_restored` (each with `object`, `stored_bytes` and `because`), `records_generation` (the generation the bundle will be updated to record, or null when it records nothing), `applies_configuration`, `configuration_changes` and `configuration_left_out` (`preferences`, and `profiles` by name). For a restore it has the same keys, `written` set to true, `record` naming `restore.json`, `warnings`, which lists anything it could not tidy after the record was made, `checkpoint` (what recording the generation did, in words), `checkpoint_recorded` and `configuration` (what applying the configuration did, in words, or that it was not asked for).

## `kr question`

The companion app is the primary place to answer an agent's question. These commands are the same
surface on the machine the session is on.

| Command | What it does |
| --- | --- |
| `kr question list [--session <id>] [--include-resolved]` | Lists what is waiting |
| `kr question show <question_id>` | One question in full |
| `kr question answer <question_id> (--text \| --choice <id> \| --yes \| --no \| --other <text>)` | Answers it |
| `kr question cancel <question_id> [--after-unknown <action>]` | Withdraws it without answering |
| `kr question drafts` | Lists the answers kept on this device, and says of each whether it can still be sent |
| `kr question send <question_id>` | Sends one kept answer |

Exactly one answer flag is required. `--other` is the free-text option every `select` and `confirm`
carries; it stays free text and is never read as a listed choice or as yes.

Listings lead with the application identity the host verified: the executable the kernel names and
its process identifier. The `agent_name` the caller supplied appears beside it as an unverified
label.

The revision the command read is the revision it submits. A question that was answered, cancelled
or expired between reading and answering is refused with `QUESTION_RESOLVED` or `QUESTION_EXPIRED`
rather than answered as though it had not moved.

Questions belong to the session, so these reach the session's worker directly, the way attaching
does; they keep working while the control daemon is restarting.

The commands `kr question answer`, `kr question cancel`, and `kr question send` check the worker's build, which it states in its answer to the hello, before they send an answer or a cancellation. If the worker announces a protocol version whose major number (or minor number if below 1.0) is different from the one of the running instance of `kr`, or does not announce a build at all, the worker is refused with exit code 8 (`UNSUPPORTED_SCHEMA` in `--json`), and the command says that nothing was sent, because it can't be sure to properly read the worker's reply. In that case, use the `kr` of the build the worker is using.

The `kr question list`, `show`, `answer` and `cancel` commands read a worker's build from its hello before they ask it anything. If the worker is of another compatibility level than the `kr`'s own, then the command does not ask that worker about the question. A worker of another public major refuses the hello, so `list` leaves it out and reports nothing, and `show`, `answer` and `cancel` report that the session cannot be reached. When `list` skips a worker of another level, it reports which session it did not read, the release that the session is running and the command to run with the `kr` from that release. When `list` is run with the `--json` option it also reports the same information in the `unread` key of the JSON. When `show`, `answer` or `cancel` find the question in no worker they read, and some worker was not read, they exit with exit code 8 (`UNSUPPORTED_SCHEMA` if `--json` is specified), report that they did not send anything, and give the same notes as `list`; when every worker was read, they exit with exit code 2. `kr question drafts` and `send` leave such a worker unread too: they exit with exit code 8 (`UNSUPPORTED_SCHEMA`), name the session and the command to run, and retire none of its kept answers.

`show`, `answer` and `cancel` ask each worker for the question by its identifier, which fits a frame however long the session's history is. A worker that does not hold the question refuses that read, so the command then asks for the worker's pending questions, and a worker that shows them was asked and lacks the question. A worker that cannot be asked is not taken for one that lacks the question: it cannot be reached (a descriptor an ended worker left behind is such a worker), a session descriptor on this host cannot be read, it refuses to show its questions, or its read fails some other way. When no worker holds the question and one could not be asked, the command reports that failure, sends nothing and keeps nothing. With a worker that cannot be reached, or a descriptor that cannot be read, it exits with code 3 and, with `--json`, has no `kept` member; with one that refuses to show its questions it exits with code 8 and the worker's own code; with a reply it cannot read, with code 1. When a worker of another release was not read either, the exit code 8 report above names the session that could not be asked as well.

`kr question answer` writes the answer and a record of the identifier it goes out under to this
user's state directory before it sends it. Both files are readable only by their owner, and the
answer names the question and the revision it answered. The answer stays kept when the worker could
not take it: the connection failed before the answer was sent, the connection ended while it was
being sent so that nobody can say whether it arrived, or the worker refused it for the moment. The
command says so and exits with 3, and its `--json` document carries `"kept": true` beside the
failure: `OUTCOME_UNKNOWN` when whether it arrived is not known, and otherwise the code of what
stopped it. What the command says of the answer is what its attempt established, step by step: that
it did not send it, that the worker did not take it, or that whether the worker took it is not
known. It never calls an answer unsent when it may have arrived. A reply that is not a message came
after the answer went out, so the answer stays kept and the command says that whether the worker
took it is not known; its code is that of the failure to read the reply. A new answer replaces
the answer kept earlier for its question as soon as it is recorded. If the worker then refuses the
new answer in its own word, the new answer stays kept while an earlier send of it is unsettled, and
otherwise no answer is kept for the question. A refusal because the question ended or was answered
removes the new answer once the worker could say what became of each earlier send; if it could not,
the answer stays kept. It stays kept too when the worker took a send that another command recorded
for the answer after this command wrote its own record, because this command cannot say which came
first; `kr question drafts` names that send. When the worker has an earlier send and has not
finished with it, the command sends nothing and keeps no new answer, and says whether an answer kept
earlier is still kept. Its exit status 3 and its `"kept": true` then stand for that earlier answer,
if there is one, and not for the answer the command was given.

When the answer cannot be written to this device, the command sends nothing, says so, and says
whether an answer kept earlier for the question is still kept. It exits with 1, or with 9 when an
update of this host is switching releases and held the writers' lock for the whole wait of 30
seconds. In that case run the command again once the update has finished. A worker that replied that
it took the answer took it. When that reply cannot be read, or the copy kept on this device cannot
be removed afterwards, the command says the worker took the answer and exits with 1, and the next
`kr question drafts` retires any copy still kept. When the store on this device cannot be read after
an attempt, the command says so beside what the attempt established, never in place of it, and exits
with 1.

`kr question drafts` reads each kept answer's question again and asks the worker what became of
every send the answer went out under, so an answer whose reply was lost is found. It lists each
answer as offered, waiting, unlisted, unsettled, taken or retired.

- An answer is taken when the worker took one of its sends while the reply was lost. It is not sent
  again and is no longer kept. The document still holds the text that was kept on this device, which
  can differ from the text of the send the worker took.
- An answer is waiting when the worker has a send and has not finished with it. It stays kept and is
  not offered.
- An answer whose question is still pending at the revision it answered is offered, and stays kept.
  The document's `earlier` member says what the worker said of each earlier send: that its outcome
  could not be established, that it refused the send, that it has no record of it, or that it could
  not be asked. No record proves nothing about whether the send arrived late.
- An answer whose question ended or moved is unsettled, and stays kept, when the worker could not
  be asked about a send, and so is an answer that changed while it was read. A read that fails
  retires no answer.
- An answer whose question its session no longer lists, while the session's daemon does not record
  the session ended, is unlisted. It stays kept and is not offered, and `kr question send` neither
  sends nor retires it.
- Every other answer is retired: its question was answered, cancelled or expired, or moved to
  another revision, or its session no longer lists it and the daemon records the session ended. The
  command does not send a retired answer, and it is no longer kept.

`kr question drafts` sends nothing, however often it runs. `kr question send` is the one way a kept
answer is sent. It reads the question once more, asks the worker about every send already made, and
sends the answer only while that question is still what the person answered. An answer whose outcome
was not known is found taken by the next reading if it did arrive, and that reading does not send it
again. A send made while an earlier one was still on its way can reach the worker after it, and the
worker then takes one of the two and refuses the other as answered; the command says so.

The worker refuses a later answer from the same caller while a send of the caller's has an outcome
the worker could not establish, unless the new send names it. `kr question answer` and `kr question
send` therefore print the earlier outcome on standard error before they send, and name the send in
the `earlier` member of their `--json` document, which a failed send carries too. A kept answer
records at most eight sends whose outcome is not settled. A ninth is not sent, and the answer is
retired once its question ends. A send the worker refused in its own word leaves the record at once.
When `kr question send` cannot send the answer, the failure keeps its own code and says the answer
is still kept. A `kr question answer` for a question that has ended or moved when the command reads
it sends nothing, and says whether an answer kept for that question earlier is still kept. A send
that the worker refuses because the question was answered meanwhile has reached the worker, and the
command reports the refusal. If the worker took another send of the answer, one that this command did
not know of, the answer stays kept and the failure points to `kr question drafts`, which names the
send.

`kr question cancel` sends the cancellation once. When the worker cannot say what became of it, or the
connection ends after it was written, the command exits with 1 and `OUTCOME_UNKNOWN`, names the
action, the `kr action read` that shows its receipt and the later request, and sends nothing again.
A plain `kr question cancel` after that is refused by the worker while the earlier outcome stands,
and the refusal ends with the `--after-unknown` command that makes the later request.
`kr question cancel <question_id> --after-unknown <action>` is the person's later request: it reads
that action's receipt from the worker, which also notes for the worker that this caller was shown it,
prints the receipt on standard error, and sends a new action that names the action and the revision
shown. It refuses, with exit status 2 and nothing sent, an action that is not a cancellation, or
whose receipt does not stand in the `unknown` state.

A kept answer is retired as gone only on the word of the daemon of the environment its session ran
in: a closure its registry keeps, or, for a session with no descriptor, no record of the session at
all. Nothing on disk, or missing from it, retires one, and neither does a session's worker that no
longer lists the question. An answer is retired as ended or moved on its session's own report of its
question. The descriptor is looked for only in the environment the session ran in, under the
session's own name. When the descriptor is missing and there is no daemon to ask, when the daemon
reports the session still live, when the descriptor or its directory cannot be read or is readable
by anyone but its owner, and when the environment cannot be identified, `kr question drafts` fails
and retires nothing. A worker that cannot be reached retires its answer only on a closure its daemon
keeps; the descriptor it left behind says nothing either way. Otherwise `kr question drafts` exits
with 3, names the worker it could not reach and what its daemon said of the session, and retires
nothing.

## `kr skill`

`kr skill install --agent <agent> --scope <user|project> [--project-dir <path>]` writes the
`kalareach-contact` package and registers `kr agent-tools --stdio` as a tool server for that agent.
The agents are `codex`, `claude-code`, `opencode`, `gemini-cli`, `kimi-code-cli` and `qoder-cli`. A
project scope with no `--project-dir` means this directory.

`kr skill status` can report the skill as not installed even when files or hooks remain. Check
the status for a list of changes. `kr skill remove` reports what was removed and what was kept.
Removing at the user scope also prevents auto install on setup for that connection.

On install, it checks for skill files that it doesn’t own and refuses to use symlinks for skill
files. It also checks if skill files have been changed before replacing them, and leaves a file
alone if it detects a change. By then it may have already written some other files.

The installer also refuses a server entry the host did not write, a JSON configuration
document that names a member twice in one object, and a
configuration document whose access controls a replacement could not carry. On macOS and Linux that
is a document with an access-control list, or one whose owner or group is not the one a replacement
written beside it would get. On Windows it is a document with another owner, a protected, absent or
empty list, encryption, a control this host does not evaluate, or an entry set on the file itself
where its list records which entries it inherited. Three things the document alone cannot show are
caught when the copy that would replace a file is compared with it: an entry set on a file whose
list was written the older way and records no inheritance, a directory whose list changed after the
document inherited from it, and a document moved in from another directory. A copy that differs
stops the change there, after whatever was written before it. After an interrupted installation,
`kr skill install` says so and lists under `unresolved` anything that neither it nor a removal can
account for.

If the host can’t confirm the outcome, check the status before issuing a new installation or
removal command. To install again after removing, use the current `kr skill install` command. If
the daemon is out of date and doesn’t recognise the user installation method, restart it or
update the host.

The result of an installation also holds `next_steps`: what only the person can do next, such as
trusting Codex's hooks. An installation that has only these is finished. The command prints them
after the unresolved lines, under `One step is yours:` for one step and `<n> steps are yours:` for
more, one line for each step.

## `kr agent-tools`

`kr agent-tools --stdio` speaks the Model Context Protocol on standard input and output. It is what
an installed agent runs; there is nothing to read in its output by hand, and it writes nothing else
to that stream.

It offers four tools (`ask_user`, `wait_for_answer`, `cancel_question` and `send_notification`)
bound to the session this process is running in. Outside a session every tool answers
`NOT_IN_KR_SESSION` with the instruction to start the agent inside one, and creates nothing.
[docs/contact/README.md](../contact/README.md) explains the binding, the states and the limits.

Before it reads a request, `kr agent-tools --stdio` will search for a session to run in for up to 5 seconds. If it finds a session, and the session's worker is of another compatibility level and the host's store holds that release's `kr`, then the running `kr` will replace itself with that `kr`, invoked as `agent-tools --stdio`. If it finds no session within 5 seconds, it starts serving, and each call looks for the session again. When the store holds no such `kr`, each call in that session is refused with `UNSUPPORTED_SCHEMA`. A worker of another public major refuses the hello, so the search does not find its session, nothing is handed over, and each call answers `NOT_IN_KR_SESSION`.

## Exit codes

| Code | Meaning |
| --- | --- |
| 0 | The command succeeded |
| 1 | Something else failed |
| 2 | The arguments are not a valid request |
| 3 | No host is running for this environment, or the connection to it ended |
| 4 | The named session does not exist, or the command needed one and had none |
| 5 | A display number names sessions in more than one environment |
| 6 | The command needed a terminal, or the terminal could not be changed, or a command that had otherwise succeeded wrote to a stream that refused it, as a full disk does. A refused standard error changes no status when standard output holds a `--json` document or a protocol's frames, nor when the line was refused before a package manager's `kr` handed the command to the store's `kr`, which then ends the command as it would have ended it |
| 7 | No terminal application could be opened |
| 8 | The host refused the request, or, for `kr wait`, the session's worker cannot be asked how a command ended, as a session that started before the host was updated, or a host under an organisation's rule that holds new methods, gives |
| 9 | An update of this host waits: a live session runs at a level the new release does not retain, something does not answer, another install or update is running, a control daemon of the store has been starting for more than thirty seconds, a control daemon answers that it does not stop, a control daemon on Windows is not one the environment's scheduled task would start again as it is (it was started by hand, with another key store, in another directory or with another home, or the task is missing or is not this installation's), a release an earlier install or update left in the store is held by a running program, or a command that writes a stored record holds the writers' lock for more than thirty seconds. Nothing was replaced, and whatever the update stopped runs again. A command that waits that long for an update's switch or for the install lock it holds exits with 9 as well, and does not make the write it waited for |
| 10 | A guided `kr pair` was cancelled: the invitation was withdrawn, or the device that answered it was denied, and nothing was paired |
| 11 | A guided `kr pair` ended with its invitation and the person did not ask for a new one |
| 12 | `kr wait`: the end of the command is not available, because the session's worker cannot say how it ended and never will |
| 13 | `kr wait`: the session closed |
| 14 | `kr wait`: the session has no shell integration, so none of its commands is reported |
| 15 | `kr wait`: the time ran out before the command ended |
| 69 | The security library of this copy of KalaReach did not start, so the command did not run and changed nothing. Two lines on standard error say so and where to get help; `--json` gives the code `LIBRARY_UNAVAILABLE` in the document, and the second line stays on standard error |

A command that sent nothing before its connection ended exits with 3. `kr close` and `kr question
cancel` each send one request that changes a session, and when the exchange with the host fails
after the request may have been written, the host's answer cannot be read, or the host answers that
it cannot say what became of it, they exit with 1 and `OUTCOME_UNKNOWN`. They name the action the
request was made as and the `kr action read <action> --session <session>` (with `--environment`
for a session of another environment) that shows what the host holds of it, and send nothing
again, under that action or a new one. Only the person's later request sends a new action:
`kr close --after-unknown <action>` or `kr question cancel --after-unknown <action>`, which shows
the earlier outcome first. A request the connection could not carry was not written, and is not an
unknown outcome.

`kr attach`, and `kr new` when it attaches, exit 0 when the session closed cleanly, 1 when it closed
any other way, and 3 when the connection ended before a whole closure record arrived. [When the
session closes](#when-the-session-closes) says which closure is which.

A refusal by the host is said as the reason for the refusal as said by the host followed by a new
line and a description of the action that needs to be taken as indicated by the code, such as
pairing again, waiting, or changing a setting. The protocol code is not in it. If the code indicates
no action should be taken then only the reason for the refusal as given by the host is shown. Where
the refuser itself says what a person does about its refusal, as a managed service does, that action
is said instead of the code's. A host that cannot run Git does so too: the sentence it refuses with
says to install Git or to use another host, which it names: one on macOS or Linux, one on an x86-64
or aarch64 machine, or one whose kernel offers the interface. The commands that run Git are
`kr project init`, `kr project clone`, `kr project adopt`, `kr workspace create`,
`kr workspace remove`, `kr changeset capture`, `kr diff read`, `kr diff apply` and `kr diff revert`,
and they show that sentence alone.

A `--json` failure carries the same information, and the protocol code with it. A refusal's
`message` begins with its code:

```json
{ "ok": false, "code": "AMBIGUOUS_SESSION", "message": "...", "exit_code": 5 }
```

## `kr doctor`

`kr doctor` is read-only: it asks the host what it is, what it is configured from and what is wrong
with it, and it repairs nothing.

```sh
kr doctor                          # each check's verdict, with evidence only where one did not pass
kr doctor --verbose                # every check's evidence, including the checks that passed
kr doctor --bundle support.tar     # write a redacted support bundle
kr doctor --bundle support.tar --include-content   # add each session's shell, directory and closure, shown first
```

The output opens with the environment, the execution context, the desktop and its capabilities and
the sleep policy, then a line for each live session saying where its `PATH`, locale and working
directory came from, then this host's effective configuration, then the checks and a summary:

```text
configuration /home/someone/.config/kalareach/environments/ab12cd34/config.json (schema version 3, revision 3): version 3
  runtime directory /run/user/1000/kalareach/ab12cd34
  state directory /home/someone/.local/state/kalareach/environments/ab12cd34
  document belongs at $XDG_CONFIG_HOME/kalareach/environments/<prefix>/config.json, or
    ~/.config/kalareach/environments/<prefix>/config.json where that variable is not set
  runtime_directory belongs at $XDG_RUNTIME_DIR/kalareach/<prefix>, or ~/.cache/kalareach/run/<prefix>
    where that variable is not set
  state_directory belongs at $XDG_STATE_HOME/kalareach/environments/<prefix>, or
    ~/.local/state/kalareach/environments/<prefix> where that variable is not set
  sleep_inhibition = mains_only from host_configuration, applies immediately
  worker_profile = headless_user from default, applies to new sessions only
  runtime_directory = /run/user/1000/kalareach/ab12cd34 from default, applies to new sessions only
  state_directory = /home/someone/.local/state/kalareach/environments/ab12cd34 from default, applies to new sessions only
  network.enabled = true from host_configuration, applies at the next start
  network.relay_urls = https://relay.example.com from host_configuration, applies at the next start
  network.dns_origin = none from default, applies at the next start
  …
  voice.broker_origin = none from default, applies at the next start
  storage.origin = none from default, applies at the next start
  authority.origin = none from default, applies at the next start
  mailbox.origin = none from default, applies at the next start
  relay.origin = none from default, applies at the next start
  automation.test_suites = none from default, applies immediately
  automation.test_outputs = none from default, applies immediately
  push.gateways = none from default, applies immediately
  session_limit ceiling 128
  enrolment ceiling 67108864 metadata bytes, 100000 entries, 5 generations retained, …;
    configured here: retained_generations
  disable_policy ceiling warn only: a live binding on a revoked release keeps serving, and says so
  grant_rights ceiling every right the grant and the host policy allow
ok             The runtime directory is owner-only
warning        Every published descriptor answered its challenge
               1 verified, 1 quarantined
               A worker that was busy when the daemon started returns once it is free, when a read of its session, the session list, a local caller's prompt or a device's link looks for it. A descriptor that is still counted after that is never used: remove it once its session is known to be gone.
not_applicable Catalogue metadata and its capability evidence
               no catalogue is synchronised on this host
14 checks: 12 passed, 1 with something worth knowing, 0 failed, 1 not applicable
```

Each engineering default the product makes configurable is printed with the value in force and the
rung it came from, so what this host is doing and why are one reading rather than two. A value is
printed by what it is made of: a word or a number as itself; a relay or a proxy as its scheme, host,
port and path, never a user name, a password or a query written into it; a path with this host's
runtime and state directories whole and any other name only when this installation writes it; and
anything else as its class and its length. The
locations are printed twice over: the paths this host resolved, which is where your files are, and
the rule this platform follows, which is where the next one would go. A location an allowlisted
variable chose says so in place of the rule. This is your own host answering you about your own
machine; a support bundle is written for somebody else to read and carries those paths as their
class and their length instead. A paired device that asks this host for its diagnostics, its
environments, its capabilities or its metadata is answered the way a bundle is written: it is told
which environment this is and what it runs on, and never your account name, a path on your disk or
what the platform said. The value in
force is the one the host is enforcing, not the one the document asks for: where an effect could
not be applied, the `configuration-in-force` check fails and says what stopped it, and the ceiling
lines show both what was asked for and what is in force. `--json` carries the same two facts as
`configuration.not_in_force` and `configuration.fence_outstanding`.

The document's `network` and `voice` sections are printed the same way, one line for each of their
eleven fields, and each says `applies at the next start`: the daemon reads them when it starts, and
no environment variable reaches them. The `configuration-network` check reports what the running
network and voice services are doing, and warns when the document now selects a different network
or voice broker, which takes a restart to put into force.

The `configuration-overrides` check names the two variables that take part in the precedence, and
the variables this build reads outside it that are set here, each with what it selects: the
platform's locations and login, and `SystemRoot`, which the endpoint's network library reads itself.
It also says that `SSL_CERT_FILE` and `SSL_CERT_DIR` are not read, and which of them is set: an
authority given only through one of them is not trusted by the managed-service, rendezvous,
delivery, plugin repository and mail clients until it is installed in the system store. The network
endpoint's relays and discovery servers are verified against the public anchors and
`network.relay_trust_anchors` instead.

Asking for the diagnostics is what puts this host's configuration into force, so a ceiling somebody
edited by hand takes effect during the run. One that changes what a caller may do withdraws the
authority this command's own connection was admitted under; the command opens a new one and asks
again, so the report is the one this host is acting on rather than the one it was acting on a
moment ago.

A `metric` line follows the checks for each series this host has counted of what it measures about
itself: how long a paired device was without a connection, the faults a terminal's parser met and
the failures of an adapter, each under labels from a closed list. A host that has counted nothing
prints no such line, and one that gives this caller no metrics says so on a `metric` line of its
own. `--json` carries the state and the series under `doctor.metrics` (`state` is `counted` or
`withheld`; the member is `null` for a host of an earlier level), and the support bundle below
carries the lines as they are. The host guide's "What the host measures about itself" says what
each one counts.

The exit status is 0 when no check failed and 1 when one did. `--json` returns one document with
`ok`, `host`, `doctor`, `configuration` and `environment`, and `bundle` when one was written.

### Support bundles

`--bundle <path>` writes an uncompressed `tar` archive holding `manifest.json`, which carries the
software versions, the capability evidence, the diagnostics, the effective configuration and a list
of this host's errors, which `kr doctor` leaves empty, and `report.txt`, the same diagnostics as readable lines. Both are written from the
bundle's own exported copy rather than from what the terminal showed: the report on your screen
names your paths because you are at this machine, and the file you send somebody carries each of
them as its class and its length. The file's mode is 0600 on Unix, and on Windows it takes the
access list of the folder it is in, which is yours to choose.

Every field in it is redacted by what it is rather than by what it looks like. Each exported field
is listed once, with what its value is made of, and a field whose value came from outside this
build leaves as its class and its length: `[message withheld, 47 bytes]` in place of a library's
error, `[path withheld, 62 bytes]` in place of a directory, `[name withheld, 5 bytes]` in place of
a name an account, a platform or a person supplied. What leaves as itself is what this build wrote:
its own sentences, the words of its own closed sets, its numbers, and the identifiers it generated.

"What this build wrote" is decided by the value rather than by the field it sits in. Each of those
sentences is held in a type that knows whether this process composed it, so a diagnostic `kr doctor`
read back from the daemon and a capability record a worker reported are measured on their way into
the bundle rather than repeated.

The daemon's own build identity is the one thing a bundle names although it arrived in a reply,
because which build is running is the first thing somebody reading one needs. Nothing of the text
survives the parse: what is kept is the program's name, out of the closed list of the programs this
product builds, the three numbers of its version and, when the reply gives one, the twelve
lower-case hexadecimal digits of its commit. What is printed is composed from those.
`kr-controller/0.1.0` is named in full; a component this product does not build and a version that
is not three numbers are not a build identity, and carry their length like any other name. The
parse settles the shape and not the build: the reply still chooses the three numbers, so a bundle
names the build the daemon reported rather than proving which one is installed.

That is why a credential cannot reach a bundle by being spelled in an unexpected way. Nothing reads
a value to decide about it, so a lower-case scheme word, an unfamiliar token alphabet and a
credential in the middle of an ordinary sentence are all gone for the same reason: the field they
arrived in is one this host does not publish the text of.

This does not include any content by default. To include content, pass `--include-content`. This
will create a single file, `content/sessions.json`, with the content of the sessions the host lists,
live or closed, that are not left out. It holds the identifier, shell, working directory, times and
closure of each session it exports. This will print the content of this file in full before writing
it, and only write it if you approve.

#### What the export leaves out

This does not export private sessions. All sessions are private when in privacy mode, including
those created after privacy mode is on, and those that have not yet been cleaned up after privacy
mode was turned off (you can list these sessions using `kr privacy status`). If the worker of one of
these sessions ended before it could complete the cleanup, it stays on the list, even after you turn
off privacy mode, until the daemon has removed what it kept. The daemon does that when privacy mode
is turned on, for a worker that has ended by then, and at its next pass for a worker that ends
later. When a removal leaves anything, the daemon tries again on a schedule, with privacy mode on or
off, and `kr privacy status` gives the reason. There is no other reason why a session would be
private. Turning privacy mode off starts new retention from that point, so a session that went
through a private period but does not owe anything to it anymore is exported, and so is a session
that was created when privacy mode was on but has completed its cleanup.

This first reads whether the host is in privacy mode, then reads the sessions, and then reads
whether the host is in privacy mode again. A session that either read lists as still owing cleanup
is left out too. If the host is in privacy mode at either read, or if the
generation of privacy mode changes between the two reads of privacy mode, this will not export any
sessions and, if the host lists any, print the number of sessions that it left out and the reason.
(If privacy mode is off at the second read but changed since the first, the reason will tell you to
run the command again.) If any other error occurs while reading the privacy mode or the sessions,
this will fail (and not write anything on disk). An empty bundle (with no sessions) is valid, so
this will exit as if it were only running diagnostics, for example by printing:

```text
  content/sessions.json: the shell, working directory and closure of 0 sessions, redacted by session-content-1 and printed before it was written (digest 9f2c...); 2 sessions left out: privacy mode is on
```

The content preview, the manifest and the `content_left_out` key of the `--json` document all
include the number of sessions left out for each reason.

#### What it shows and what it removes

The content preview is written to the error stream, so `--json` keeps standard output for its
document. It includes the text of the file as it will be written, with a digest of that text and of
how many sessions were left out for each reason (the digest does not name the sessions left out),
and a reminder of the filter's limit. The filter removes credentials according to the rules below,
which it names `session-content-1` in the file and in the manifest. This filter will:

- replace the value of assignments whose names appear to be credentials (e.g. `TOKEN=...`,
  `--password=...`, `?token=...`) with `[redacted]`;

- replace the value of options whose names appear to be credentials but don't use `=` to separate
  them from their value (e.g. `--password x`) with `[redacted]`, if the value is not itself an
  option (i.e. it doesn't start with `--`);

- replace the user information of a URL (e.g. in `https://user:secret@host/`) with `[redacted]@`;

- replace the value of the environment variable that indicates your home directory (the `HOME`
  environment variable, or `USERPROFILE` on Windows) in paths that start with it, unless this value
  is empty, a root, not an absolute path, or doesn't contain any letters or digits (it will be
  replaced by `[home]`). Where a home directory overlaps a credential, the whole region they cover
  is replaced.

A name is considered to be made of ASCII letters, digits, `_`, `.` and `-`. A name is considered to
refer to a credential if, ignoring the punctuation and the case of letters, it contains the words
"password", "passwd", "passphrase", "secret", "token", "credential", "apikey", "privatekey" or
"bearer" (so `TOK_EN` would match), or if it contains one of the words "pass", "auth",
"authorization", "key" or "cookie" as one of its parts. To split a name into parts, any character
that is not a letter or a digit is used, as well as the separation between a lower-case letter or
digit and a capital letter, or before the last capital letter of a series of capital letters
followed by a lower-case letter. In other words, something like `PWD` would not be redacted but
`tokenizer` would be. The value of a credential will be read as a shell would read a word. A quoted
word, or a word with both quoted and unquoted parts (for example `abc"d e"`), is the value. A quote
can be a quote or a character of a name, such as the apostrophe in `/Users/Tom's x` or in `Rock 'n
Roll`, and the text cannot say which. As it is impossible to know which, if a quote is seen before
the value of an assignment or option whose name appears to be a credential, it is assumed that the
quote might be quoting the value (which might even be open until the end of the text), and the whole
field will not be included and its length will be reported; this includes an assignment in a quoted
argument such as `"PASSWORD=two words"` or in the script of a `sh -c` command. Similarly, if a quote
is part of the value and it cannot be closed, it is assumed that the value might be quoted and the
whole field will not be included. Finally, if a field contains an assignment or option with a name
that appears to be a credential and a value, and the field ends with an open quote (probably one
used in a word, for example an apostrophe in a path), the field will not be included and its length
will be reported.

A filter is not a guarantee that no secret remains, and this one cannot tell a secret from other
text by its value. It has no rule for positional secrets, plain path components, values to `-p` and
`-u user:secret`, values of an `Authorization` header, connection string components, passwords that
include non-escaped `/`, `?` or `#` in URLs, options that start with only one `-` such as
`-password`, a quoted option name, `--user u:secret`, a quote character that is part of a secret, a
value in `$'...'` quoting, a value with a command substitution, backticks, `${...}` or a
parenthesised array in it, or user names included in paths (except your home directory); a secret in
one of these forms stays unless another rule happens to match it, as one named `Password=...` in a
connection string would be. Before continuing, look over the content in the preview and make sure
there is nothing in it you do not want to share. Some invisible characters, such as text direction
overrides and zero-width characters, are written as escapes, so that what you see on the screen is
what is in the file.

#### Writing it

When this command is run from a terminal, after printing the above, it will wait for you to enter
yes to confirm you want this content to be written to the bundle file, or the id of one of the
sessions listed above to print the content again, with that session left out. Entering anything
else, or ending the input, will make this command exit with a non-zero status (1) and no file will
be written. Entering an id that does not match any session in the content will make this command ask
for the id again. When you enter yes, the content will be read from the host again, and will be
written to the bundle only if its digest is the same as the last time it was printed. The content
will not be written if the content has changed since the last time it was printed, or if the number
of sessions that were removed for each reason has changed. This is done to reduce as much as
possible the time between the last time the content was read and the time when it is written (this
time cannot be reduced to zero).

When this command is not run from a terminal, you must run it twice. Run it once with `--preview`,
which will make it print the content as described above, but will not write anything; then run it
again with `--confirm-content` and the digest printed the first time:

```sh
kr doctor --bundle support.tar --include-content --preview
kr doctor --bundle support.tar --include-content --confirm-content 9f2c...
kr doctor --bundle support.tar --include-content --exclude-session <id> --preview
```

The second time, the content will be composed again. If its digest matches the one passed on the
command line with `--confirm-content`, the content will be printed again, and will be written to the
bundle. Otherwise, the command will exit with a non-zero status (1), will not print the content, and
will not write the bundle (if there was already a file at the bundle path, it will not be changed).
If you want to exclude any session from the content, pass its id on the command line with
`--exclude-session`. Be sure to pass it both times, as leaving a session out changes the content and
the counts that the digest covers. When this command is run not from a terminal, without either
`--preview` or `--confirm-content`, it will fail with a usage error before it consults the host.

When `--json` is passed on the command line, when the content is either previewed or approved for
export, the document printed will have a `content_digest` field, a `content_left_out` field, a
`content_written` field, and a `bundle` field if and only if the bundle was written. If the export
was not successful (because it was refused, declined, or because the content could not be read,
printed or written), a failure document will be printed, without the `bundle` field or the fields
mentioned above. Note that if the bundle is written but at least one of the diagnostic checks did
not pass, the usual document will be printed, but with the `ok` field set to false.

#### What it cannot do

Once the bundle is written, it is the file on your machine, and nothing in it can be recalled. It
cannot prevent content from being printed or the bundle from being written if you enable privacy
mode between the time the host was last read and the time the preview was printed or the bundle was
written. The two reads and the look before the write narrow that window and do not close it, and a
matching digest shows that the content is what was printed, not that anyone read it. For instance,
if there is a program or device which has the ability to interact with your terminal (or the session
in which you're running this command, if you're running this in a session on this host), it could
simply respond to the confirmation query with yes. If there is anything that has the ability to look
at your sessions, it will be able to see the content printed to your terminal, as it is part of the
output of the session in which this command was run (if this was run in a session on this host), and
will be treated by the host no differently than any other session output.

## `kr bridge`

`kr bridge --stdio` is the destination half of a local process bridge. It is what a Windows host
starts inside a WSL distribution, and what a container host starts inside an enrolled container:

```text
wsl.exe --distribution Ubuntu-24.04 --user kala --exec /usr/local/bin/kr bridge --stdio
podman exec --interactive --user kala -- 8f3c1d2e4a5b /usr/local/bin/kr bridge --stdio
```

It reads protocol frames from standard input, carries them to this environment's own control
daemon or session worker over local IPC, and writes the answers back to standard output. Standard
error stays diagnostic. Nothing is printed on standard output but frames, so the stream cannot be
corrupted by a message meant for a person.

The bridge serves locally authenticated invocations only. A handshake that says the request
arrived from the network is refused with `PERMISSION_DENIED` before anything is connected, and so
is one that says the request has already crossed a bridge. A frame larger than the protocol's
control-frame maximum is refused rather than truncated.

The other four operations act on the environments this host has enrolled:

```text
kr bridge list [--access wsl|container|ssh|paired]
kr bridge enrol --access wsl --label ubuntu --target Ubuntu-24.04 \
  --user kala --helper /usr/local/bin/kr \
  (--environment-id <uuid> | --probe) [--clipboard terminal]
kr bridge forget <label>
kr bridge refresh <label> [--start]
```

`--target` is the identity the platform issued: the distribution name WSL registered, the
identifier the container runtime issued, or the SSH destination. `--label` is what a person types
to select the record; it is never compared as an identity, so a container recreated under the same
name does not inherit the old one. `--helper` is absolute, in the target environment's own terms.

An enrolment names the environment's own identity. Pass it with `--environment-id`, or pass
`--probe` to ask the destination for it. A probe runs the helper inside that environment, so the
environment has to be running already: enrolment starts nothing, and a probe of a stopped
environment is refused rather than starting it. A container's `--target` is resolved through the container runtime
first, and the identifier it answers with is what the record keeps; a name, or a short prefix of an
identifier, is not one. The runtime is given a minute for each call: a call that has not ended by
then is ended, and the refusal names the runtime. A program that enrolment asks something of and
that cannot be run, does not end in its time, ends without a status or with a failure that says
nothing of the destination, or answers with something that is not an identifier (or, to the
question whether a container runs, is neither `true` nor `false`) is a failure of an outside
program: it exits 1, and a `--json` failure carries `RESOURCE_UNAVAILABLE`. So is a helper that a
probe could not start, whose stream failed, that said nothing for long enough or that could not be
ended after it answered. A target the runtime says it does not know (also when the runtime ended
without a status after saying so), a destination that is shown not to be running, and a helper
that answers as another user, as one of this host's own environments or in a way this host cannot
use are usage failures (exit 2). A listing of WSL
distributions that ends with a failure shows nothing of the distribution, and is read as one that
is not running, so it exits 2 too.

`list` reads this host's cache. It contacts nothing and starts nothing, and every row says so:
each carries the environment identity, when it was last observed, an explicit `running`,
`environment_stopped` or `stale` status, and whether that came from the cache or from an
observation. `refresh` is the only one that asks the platform, and it starts the environment it
selected only with `--start`.

A refresh of a running environment also opens a bridge to it and reports what answered: the
environment identity, the user the helper runs as inside it, the protocol version and the frame
bound. That line is the connection diagnostic. It names the step that failed by its role and then
its program (the container runtime (`podman`) for a container, the SSH client (`ssh`) for an SSH
host, the WSL launcher (`wsl.exe`) for a WSL distribution) and how it failed, whichever step it was:
the look at whether the environment runs, its start with `--start`, or the opening of the bridge.
The classes are that the program was not found, that it could not be started, that it ended with an
exit code, that a signal ended it, that it did not answer within a number of seconds and was ended
(or that the host could not confirm that it ended, so it may still be running), that this host could
not read what it printed or could not wait for it, that its answer to the look could not be read,
and that the environment refused the bridge, in which case the line gives the refusal's code. Before
the destination acknowledged the bridge, the line tells every exit code as the program's own, since
the program passes the helper's code on and the host cannot tell the two apart. The exception is the
126 and 127 that the container runtime ends with when it cannot run or find the helper, and that the
shell on an SSH host ends with for the same reasons: the line says that the helper could not be run.
`wsl.exe` runs the helper with no shell, so it has no such exception. After the acknowledgement the
helper has run: the container runtime's 125 and `ssh`'s 255 are the program's own, and any other
code of either is the helper's. For `wsl.exe` a code above 255 is the launcher's own, and a code
from 0 to 255 may be the helper's or the launcher's, which ends with 1 when the channel that carries
the helper's status is lost, so the line says that the launcher reported it and not which program
ended with it. A failed look does not say the environment is not running, which the host does not
then know: the row reads stale. That holds for the look at a WSL distribution, whether the listing
of registered or of running distributions failed, and for a look that fails after `--start` started
the environment: the first line says that the refresh started it, and the second says how the look
failed. What the operating system or the destination wrote in its own words, and what a program
printed, show only as a class and length, as every message from the host does. `--json` carries the
same sentence in `connection`.

An SSH host is enrolled with `--access ssh`, and `--probe` asks its helper over ssh which
environment it is. The same refresh registers it: the helper answers once, over ssh, and the answer
has to be the environment the record names, run as the user the record names, and not one of this
host's own. A socket forwarded from here answers as this host, so it is refused. No request crosses
ssh.

`--clipboard` names where the environment's clipboard writes go. The one destination there is is
`terminal`: the terminal an attachment is made from, which writes the escape sequence itself. Any
other name is refused when the record is made. Without it, a session in that environment that asks
to write the clipboard reaches nobody: the write is not sent to any terminal, and the session's own
journal records that a write was declined, with its selection and size and none of its content. A
write goes to the attachment that holds the input lease and to no other. Enrolling again replaces
the record, and an attach reads it once, when it opens its bridge. A read of the clipboard is
answered empty in every case. `kr bridge list` shows the name a record holds under
`clipboard_destination` and, under `takes_clipboard_writes`, whether the host delivers to it: a
record kept with any name but `terminal` shows `false`.

## `kr pair`

`kr pair` pairs a device with this host over the host's network endpoint. It is the owner's side of
section 10's pairing; the new device runs its own side, in the companion application.

| Command | What it does |
| --- | --- |
| `kr pair invite --owner` | Issue an invitation for an owner device: every right over this host, until it is revoked |
| `kr pair invite --guest [MINUTES]` | Issue an invitation for a guest: a device that reaches no session until one is shared with it, for the minutes given (one day by default) |
| `kr pair invite --guest [MINUTES] --organisation <id>` | Issue that invitation for a member of an organisation this host is enrolled in, so what the device asks for under its pairing answers to the organisation's lease |
| `kr pair confirm <invitation>` | Approve the device that answered, once it shows its verification value |
| `kr pair cancel <invitation> [--deny]` | Withdraw the invitation, or deny the device that answered it |
| `kr pair status <invitation>` | Show where the invitation has reached, and the device that answered it |

An invitation is a ten-character code shown as `XXXX-XXX-XXX` beside the rendezvous origin it is
reserved at, with a QR code that carries both; `--origin` names another rendezvous origin than
this host's default. `--direct` offers a QR code instead, which carries everything the new device
needs to reach this host on the same network and contacts no rendezvous service. Either lasts five
minutes. A code may be guessed at five times before the invitation closes, and `kr pair status`
says how many guesses are left. The QR code is drawn black on white whatever the terminal's own
colours are.

Use `kr pair invite --guest [MINUTES]` to pair a guest: a device that stays paired for the minutes
given, one day by default and at most 30 days, and reaches no session until one is shared with it
(see `kr share invite <session> --to <device>`). Any share the device receives cannot outlast the
pairing.

Issuing an invitation and approving a device each need a fresh owner confirmation naming exactly
that action, and `kr` asks the host for one first. On a host that has an owner, an owner device
confirms it in its own ceremony: `kr` says so on standard error and waits, asking the host again
every second, until the confirmation arrives or the challenge runs out after two minutes. The wait
is the one the plugin commands use. A host that says it cannot take the request now, with a
transient code, is asked again, and a request refused for now after the host spent the owner
device's answer ends the wait with that refusal. A host that does not answer, or a connection that
ends after the request was sent, leaves the outcome unknown: the command says so, with
`OUTCOME_UNKNOWN`, and exits 1. A host that does not answer the request for the challenge, or the
read of what the owner device is shown, within thirty seconds, or before the challenge ends if that
comes first, has changed nothing: the command says so and exits 3. So does a connection that fails
before the host answers the read of what the owner device is shown, whether it ended or sent what
could not be read: the command says what failed and ends there, and does not ask for the effect on
a connection that has failed. A host whose release cannot read the request for what the owner
device is shown has not failed to answer: the request was not sent and the connection stands. The
command goes on without it, except at a terminal that needs it to say what it confirms, where it
ends with `UNSUPPORTED_CAPABILITY` and exit status 8. A challenge that has ended when it arrives is
said to have run out, with `OWNER_CONFIRMATION_REQUIRED`, and the host is not asked what the owner
device is shown for it. At a terminal that confirms for a host with no owner, the answer to the
challenge and the effect it confirms are each waited for as long as the wait gives a request the
host began to perform, and a host that answers neither leaves the outcome unknown, as above.

### A host's first owner

A host starts with no owner, and its first owner is paired at the terminal of the person who owns
it: `kr pair invite --owner` issues the invitation at once, with no word to type, because they
typed the command at that terminal just now. It prints `This computer has no owner yet. The device
that you approve becomes its owner, with full control until you revoke it.` as the last line
before the invitation's code. `kr pair confirm` asks them to type the verification value the new
device shows, and that value is read from the controlling terminal itself, not from standard
input. `kr` then confirms on the host's
`local_bootstrap_terminal` channel with a key it makes for that one confirmation. The host accepts
that channel only while it has no owner, and only for this pairing and for establishing its clock
(`kr host clock --establish`). The pairing that commits closes it for good, and a host with no owner
refuses to issue anything else first.

The first owner is confirmed only at an interactive terminal outside every KalaReach session.
Standard input and output must be terminals, the controlling terminal must open, neither
`KR_SESSION` nor `KR_ATTACHMENT` may be set, and every live session's worker must establish that
the command is not one of its own processes. Where a worker cannot establish it, because a reading
of the process tree it needed failed or changed while it read it, `kr` refuses as well, as it does
where a worker does not answer or a session descriptor cannot be read: what cannot be established
is not taken as outside. The refusals are exit code 6 for a missing terminal and 8 for a session.

On macOS the kernel does not describe another user's processes, and Terminal and iTerm2 start
each shell through the system's `login` by default, which runs as root. A worker establishes that
such a terminal is outside its session when the terminal's shell started before the session did,
and cannot establish it otherwise. So in a window opened after a session started, `kr pair invite
--owner` can refuse while that session runs, because the worker cannot always establish that the
window is outside the session: use a window opened earlier, or end the session first.

This guard exists so that an agent running in a session cannot start the ceremony by accident. It
is not isolation from other code running under the same account, which can do anything `kr` does.

## `kr host clock`

`kr host clock --establish` trusts a host's clock again by spending an owner's confirmation of that action. A host that finds its wall clock going backwards stops forgetting records by it and stops deciding expiring grants against it, and only its owner ends that. The command will show the time that the host sees and ask for the owner to confirm this specific action, similar to the owner confirmation required by `kr pair`.

If the host does not have an owner, the confirmation happens on the host's own terminal. The `kr` program will show the time, ask the user to type `clock`, and then use a newly-generated key to answer a challenge from the host on the `local_bootstrap_terminal` channel. In this case, the program will ensure that standard input and standard output are terminals, that the controlling terminal can be opened, and that the program is not running in a KalaReach session, as it does when taking a host's first owner. Otherwise, `kr` will wait for the confirmation to happen on one of the owner's devices, as it does for `kr pair invite`. If that host is not on the network, the command will refuse at once, because no owner device can reach it.

This command spends a confirmation once, and it ends the distrust of the clock, the holds that follow from it and a lost clock continuity together or not at all, but it will not cause an object that has already expired to become unexpired. An owner's device refuses a challenge that has already expired by its own clock, so a host whose clock is more than two minutes behind the device's cannot be confirmed from it: correct the host's clock first, then confirm it. With the `--json` option, the command prints the ID of the confirmation that was spent.

## `kr host policy`

`kr host policy --confirm` ends the wait that a restored policy puts on every remote grant. A host that finds its authority feed holding a revision above its registry's knows the registry was put back to an earlier state. From then on it refuses every grant but the owner's at this machine, owner devices included, and it carries out again what the feed shows completed. Catching up does not end the refusal: the person at this machine ends it by confirming the policy the host holds, meaning the enrolments, the exclusive management and the bounds the restored state brought back. `kr doctor` shows the wait as `restored-policy`.

Without `--json` the command prints what `kr organisation list` prints and then confirms the policy as it stands. It changes none of it, so end what you do not want in force first, with `kr organisation withdraw`, `kr device revoke` and `kr share revoke`, which need no confirmation and work while the wait stands. Ending exclusive management takes an owner device's confirmation, which the wait refuses, or the terminal's when no owner device is left whose grant could confirm, so that comes after this command unless the terminal can end it. A host that is exclusively organisation-managed cannot withdraw its last enrolment until exclusive management has ended. The command itself takes no owner device's confirmation, since the wait refuses every owner device. It is refused while the host knows it is behind its feed, with or without a wait standing. While a wait stands it is also refused while a device or share that a request the feed holds names is live: the refusal names up to eight of them, a share as a share, counts the rest, and says when the list the host keeps is full, and `kr doctor` shows the same in the `restored-policy` check. Revoke each at the machine with `kr device revoke` or `kr share revoke`, which need no confirmation, and run the command again. When what is named is every owner device, the refusal and `kr doctor` give the steps that keep one: revoke the others, stop the daemon, remove the record's file by hand (the refusal gives its full path), start the daemon, pair a new owner device with the kept owner device's confirmation and revoke the kept one if it must go; the host then checks nothing else on its list, and when a withdrawal it cannot verify also stands, take `authority.origin` out of the configuration document until the new owner device is paired. On a host that reads a feed the command is also refused until a scan in this run has read the feed through and written what it owes, including what the host put off while it was behind and what is held behind a request it cannot yet judge: until then the registry is the restored one, and a device an owner revoked through the feed after the copy is live in it. The refusal says so, `kr doctor` shows it in the `restored-policy` check until the scan is done, and the host asks its feed again by itself, so run the command again. A host whose route to its services is closed, or that started over a configuration document it cannot use, reads no feed in that run and does not retry: it asks its feed only after a start with the route open or over a document it can use, so that start comes before running the command again. A request whose issuer's standing the host cannot decide, because the clock lost its continuity, does not hold the confirmation back, but what it names is owed and the refusal names it. The feed check of `kr doctor` names the issuing device, and a reboot of the machine lets the host judge the request; `kr device revoke` of the issuing device holds the request, and what it names stays owed. A host that cannot reach its feed is confirmed by taking `authority.origin` out of the configuration document and starting the daemon again, once no device or share on its list is live, at this cost: the host then reads no feed, so it serves every device an owner revoked through the feed since the copy that the list does not name until you have revoked it at the machine, and learns no remote revocation while it reads none; revoke those devices first. A host whose feed removed it reads no more and is confirmed once no device or share on its list is live, at the same cost. On a host that was waiting for nothing it says so and changes nothing. With `--json` it prints `lifted`, true when the call ended a wait. The confirmation also removes a record of the restore that cannot be read.

## `kr project`

`kr project` works with an environment's source repositories. Plugin repositories are a separate
thing, managed with `kr plugin repo`.

| Command | What it does |
| --- | --- |
| `kr project list` | Lists the repositories, each with its state, its origin and how many workspaces it has |
| `kr project init <path> [--label <label>] [--initial-branch <name>]` | Creates an empty repository in a new directory |
| `kr project clone <source> <path> [--label <label>] [--remote-name <name>] [--credential-broker <name>]` | Clones into a new directory |
| `kr project adopt <path> [--label <label>]` | Registers a Git checkout that already exists, and changes nothing inside it |

`<path>` is a directory whose parent exists, and a relative one is taken from the directory `kr`
runs in. The daemon opens the parent with this host's own authority and creates the one name inside
it, so nothing lands anywhere else. Without `--label` a repository is labelled with its directory's
name, and from then on it is named by the identifier the daemon gave it.

A clone's source is an `https://` URL, an ssh remote (`ssh://host/path` or `user@host:path`), the
absolute path of a repository on this machine, or the identifier of a repository this environment
has registered. Anything else, a `git://` or `file://` URL included, is refused before anything is
sent. The credential broker `--credential-broker` names authenticates a network remote; it is
`os-secret-store` unless you say otherwise, and a URL that carries a credential is refused.

## `kr workspace`

| Command | What it does |
| --- | --- |
| `kr workspace list [--project <id>]` | Lists workspaces. Listing one never removes anything |
| `kr workspace create <project> --kind shared` | Uses the repository's own tree, where it is |
| `kr workspace create <project> --kind isolated --isolation <git-worktree\|independent-clone> --path <path> [--include <class>]... [--base <revision>] [--base-change-set <id>] [--preview]` | Makes a separate tree from a base |
| `kr workspace remove <workspace> [--remove-retained]` | Removes a workspace once no live session or run is bound to it |

There is no default kind. A shared workspace is the person's own tree, and all of their uncommitted
work stays in it, so `--include` is refused there. An isolated one starts with the classes of
uncommitted work `--include` names: `dirty-files`, `untracked-files`, `submodules`, `binary-files`,
`generated-artefacts`, or `all`. A class it does not name is left out of the new tree and stays
where it is in the original. A Git worktree shares the repository's objects and references under
the same account, so it is not a sandbox, and an independent clone has objects of its own.

`--preview` sends the same request with nothing written and prints what the workspace would hold:
each class with how many of its paths would come across, the base revision, and what the host says
the preview cannot promise.

A removal keeps what the workspace still holds, which is its uncommitted work, the change sets
pinned against it and review evidence. It lists them and leaves the workspace waiting, and
`--remove-retained` removes them too. The tree of a shared workspace is never removed.

## `kr launch`

| Command | What it does |
| --- | --- |
| `kr launch list` | Lists the launch commands saved on this host |
| `kr launch add <label> -- <program> [arguments...]` | Saves a launch command, or replaces the command that has the same label |
| `kr launch remove <label>` | Removes the launch command with this label |

A saved launch command is a label, a program and its arguments. The control daemon keeps the list
of an environment in `launch-commands.json` in that environment's state directory, and the
companion shows each command as a button under "Saved commands", beside the installed agents. A
button never starts anything by itself: pressing it types the command at the session's prompt, and
only where the prompt is verified and empty and the person holds the keys.

The host decides every rule, and `kr` prints the host's sentence as the host wrote it. A label has
1 to 48 characters. A program has 1 to 512 bytes. A command has at most 16 arguments of at most 512
bytes each, and an argument may be empty. A command may use at most 3,072 bytes in all, label
included, and a host holds 32 commands. No field may hold a control, format, invisible or
line-break character; the refusal names the first one by its position and its code point, for
example `Character 3 of the label is U+202E, which is not allowed.` A label is unique without
regard to case: saving a label that exists replaces that command in its place and keeps the new
spelling.

The program and each argument are kept and typed exactly as written. They are never joined into
one string, and a leading `~`, a `$VARIABLE`, a pipe or a redirection is not expanded. On bash,
zsh and fish every word is single-quoted when it is typed, so the shell finds the program itself
and the arguments reach it as they were saved; for sh and the other stock shells the page shows
the line to type, with every word single-quoted. POSIX shells split the words, so the vector is
exact. PowerShell is the one place where a `~` is read: it looks for a program word that begins
with `~` under the home folder, and an argument that begins with `~` stays as written. Where the
session runs PowerShell the page says: "The program and each argument are passed as written: a
$VARIABLE, or a ~ at the start of an argument, is not expanded, and there are no pipes or
redirections. A program that begins with ~ is looked for under the home folder. Use a full path, or
a program on the shell's path." On Windows a program parses its own command line, and Windows PowerShell 5.1 drops an
empty argument and changes quotes inside an argument; the companion's form shows what it will
type.

A command is saved as written and shown to this host's owner devices. Do not put a secret in one:
when its button is pressed the command is typed in the terminal, where anyone who can see that
terminal or its history can read it.

`list`, `add` and `remove` refuse inside a session, because the list is typed into a terminal later
and what `list` prints goes into a session's output, which its worker keeps and an agent in it can
read. The guard stops an accident. It is not isolation from other code that runs as this account,
which can reach the daemon's local socket and the file.

A write reads the list and sends its change with the revision it read, and `kr` never sends it
again by itself:

- A confirmed save or removal exits 0, including a save that asks for what the list already holds
  (`The launch command "x" is already saved as written.`) and a removal of a label that is not
  there (`No launch command is named "x".`).
- A write that the host did not apply because the list moved, where the list does not already hold
  the result (the command as written for a save, no command with the label for a removal), prints
  `The saved launch commands changed before this request could apply. Run the command again.`,
  with the list as it now stands, and exits 8. Nothing was applied. Running the command again
  applies it against the new list.
- A write whose outcome the host could not confirm, or that failed after `kr` composed the request
  (in sending it, waiting for the reply or reading it), prints
  `The host could not confirm the change. Run kr launch list to check the current list.` and exits
  8. It says nothing of what the list holds now: the host may have saved the change. A failure
  before the request is composed sends nothing and keeps its own answer; a host that is not running
  exits 3.
- A save or a removal that the host answers with `STORAGE_UNAVAILABLE`, after `kr` read the list,
  prints `The host could not save the change. Run kr launch list to check the current list.` and
  exits 8. The host did not save this change. Run `kr launch list` to see what the list holds now:
  another request may have changed it since `kr` read it. The sentence says nothing of the file and
  advises no removal.
- A rule the host refuses, a refusal of the host, and the refusal inside a session exit 8. A
  usage mistake exits 2, and a host that is not running exits 3.
- A file the host cannot read stops all three commands at the read, never replaces the file, and
  names it:
  `The saved launch commands could not be read: <path>. Move that file away, then add the commands
  again.`

`kr launch list` prints a line for each command, `label: "program" "argument 1" ...`, each word in
double quotes with `\` and `"` escaped. `--json` prints `{ "ok": true, "revision": "<decimal
string>", "commands": [ { "label", "program", "arguments" } ] }`. The revision is a decimal string,
as the protocol writes a 64-bit counter, because a JSON reader that holds a number as a double
rounds one above 2^53. For `add` and `remove` it prints the answer
as the host wrote it: `applied`, `changed` and `replaced` for `add`, `applied` and `removed` for
`remove`, then `revision` and `commands`. A stale or unconfirmed write also carries `ok: false`,
`code` (`RESYNC_REQUIRED` or `OUTCOME_UNKNOWN`), `message` and `exit_code`.

A paired device with `host.manage` may list; saving and removing are possible only on the local
connection. A rollback to a release that does not know the list leaves the file as it is and hides
the buttons until the next update.

## `kr external`

| Command | What it does |
| --- | --- |
| `kr external start <session> [--environment <id>] -- <program> [arguments...]` | Starts a program outside the session's job, so that closing the session does not end it |

`kr external start` is for a browser, a simulator or another program the person wants to keep after
the session. The session is named by display number or identifier, as for `kr close`; the program
is the absolute path of an executable, and what follows it on the line is its arguments, which `kr`
passes as they are written. The session's worker starts the program in the folder of its own
executable, with no input and no output, none of the worker's handles and none of its variables
whose name begins with `KR_`, and the session's closure lists it while it runs, as a surviving
resource of the kind `external`, and never ends it. `kr` prints the process identifier and the
start value of the process it started, which are what to end it by with the system's own tools.
`--json` prints `{ "session_id", "start": { "pid", "source", "start_value" } }`.

The command runs only in a terminal that is not a KalaReach session. Inside one it refuses before it
sends anything, with exit 8 and `PERMISSION_DENIED`, because a command inside the session could
start a replacement for itself that the session's job does not hold; the worker asks the kernel who
is calling and refuses such a caller too. The check reads the caller against the session the request names. A process inside a different session of the same person that does not use `kr` and connects to this session's worker directly is outside this session as the worker reads it, so the worker serves it and the program runs outside both sessions' jobs. That is a stated limit of this method, not a case the worker closes. Only a worker on Windows that is bound to the person's
desktop starts a program: a worker with a desktop of its own, and a worker on any other platform,
refuses with `UNSUPPORTED_CAPABILITY`. A session has at most sixteen such programs that still run.

## `kr changeset` and `kr diff`

| Command | What it does |
| --- | --- |
| `kr changeset capture <workspace> (--label <label> \| --change-set <id>) [--include <class>]... [--include-path <path>]... [--exclude-path <path>]... [--quiesced] [--require <per-file\|quiesced\|atomic>] [--pin] [--note <text>]` | Records one immutable version of a workspace's work |
| `kr changeset read <change-set> [--version <n>]` | Reads one exact version, the latest by default, with every version beside it |
| `kr changeset test-reports <change-set> [--version <n>] [--run <run>]` | Prints what this host read out of the test reports the suites that ran against that version wrote: each report's format, its counts and the cases that did not pass plainly, by name. The newest runs come first, at most 32 reports, and `--run` names one run |
| `kr changeset materialize <change-set> <version> --purpose <test\|review\|inspection> [--label <label>]` | Writes one exact version into a directory of the host's own |
| `kr diff read (--workspace <id> \| --change-set <id> --version <n>)` | Reads the changes of a live tree or of one captured version, each path with its content digest |
| `kr diff apply <change-set> <version> --to <proposal\|reference\|working-tree> ...` | Applies that version at the destination named |
| `kr diff revert <change-set> <version> --to <proposal\|reference\|working-tree> ...` | Reverts it there |

A capture takes the classes of uncommitted work `--include` names and nothing else, the way an
isolated workspace does. `--include-path` and `--exclude-path` narrow what it reads, and the host's
own secret rules always apply. The version records the consistency the host could establish about
its source: `per_file_capture`, `quiesced_capture` or `atomic_snapshot`. `--quiesced` records what
you say about the tree and decides nothing, and `--require` refuses a capture that cannot reach the
class it names.

An apply names its destination every time. `proposal` records a new version and writes to no tree.
`reference` moves the Git reference `--reference` names to the object `--reference-to` names, and
only while the reference holds the value `--reference-at` gives. The host makes no commit, so that
object is one the repository already holds. The host moves a reference that exists and does not
create one: `absent` works only with `--preflight` and no `--reference-to`, and then nothing moves.
Moving the reference back is another apply that names the earlier value as `--reference-to` and the
later one as `--reference-at`. If the host stops during the move, or Git reports a failure and the
reference then holds the object `--reference-to` names, read the reference to see where it stands
before you run the command again: each run is a new action, and it finds the reference moved, which
is `DRAFT_CONFLICT`, or not moved, and moves it. A host of level 0.77 or earlier
refuses a request that carries `--reference-to`. Windows refuses every repository
operation, so this destination is not available there. `working-tree` writes the workspace's own
files in place. Every destination but a bare proposal names `--workspace`.

Each path the change writes is named with `--expect PATH=DIGEST`, the digest being the one
`kr diff read` shows, or with `--expect PATH=absent`, and the host checks every one before it
writes. A destination that is not as expected is `DRAFT_CONFLICT`, and nothing is written. `--path`
limits the apply to some of the version's paths and `--preflight` checks without writing. A write
to a working tree is refused until you pass back each limitation the host states for it, with
`--acknowledge`. A `reference` apply reads and writes no path: `--expect` has no effect on it, and
`--path` does not limit it, though a path it names must still be one the version holds.

`kr diff read` shows `absent` only for a path the change deletes. A path it has no digest for
otherwise, such as a link or a file the host could not read, shows `unavailable`, which `--expect`
does not take.

An apply or a revert that began and did not finish exits with 1: `DRAFT_CONFLICT` when the
destination stopped being what the request expected part way, `OUTCOME_UNKNOWN` when the host
stopped before it finished or cannot say what the destination holds. The text names each path
that changed or could not be established and the versions to recover from, and the `--json`
document is the host's whole result with the failure's code and status beside it. A `reference`
apply has no path and no result of that kind: the host refuses it, with exit code 8. The code is
`DRAFT_CONFLICT` when the reference does not hold the value `--reference-at` gives, or when Git
reports a failure and the reference holds neither that value nor the object `--reference-to`
names. It is `OUTCOME_UNKNOWN` when Git reports a failure and the reference holds that object,
because the host cannot tell its own update from another writer's. A reference that still holds the
expected value after a failure, or one the host cannot read, is the Git failure itself.

## `kr workflow`

| Command | What it does |
| --- | --- |
| `kr workflow rearm <causal-root> --grant <grant> [--generation <n>]` | Gives a causal chain whose budget ran out a new budget, and continues it |

Workflows that trigger one another share one causal budget. When it runs out, the chain is paused,
no further descendant starts, and one attention item says so. Only an explicit, authorised re-arm
gives the chain a new budget, and `kr workflow rearm` is that request. It reads the chain's
budget with `workflow.read` and sends `workflow.rearm`. The daemon decides whether the re-arm is
allowed, and the command itself refuses a root the daemon holds no budget for.

The chain is named by its causal root. The attention item for an exhausted chain names it as
`automation.causal_budget.` followed by the root's identifier, and the identifier is the argument.
`--grant` names the grant the re-arm is made under, by the identifier `kr share list` shows or
`grant.list` returns: a grant the host must hold as live, for this environment, with the right to
manage automation. The command reads the budget generation the chain is on, shown as `generation`
beside the chain's budget in `workflow.read`, and asks to leave it. With `--generation <n>` it asks
to leave the generation you name instead, which is what makes a repeat of the command safe: a chain
already on the generation after it is told where it is and is given no second budget, whether or not
it has run out again since. A chain whose budget has not run out, a generation the chain is neither
on nor just past, a grant without the right, and a root the host holds no budget for are each
refused, with the exit code of a refusal by the daemon.

Before it sends the request, the command prints on standard error the generation it asks to leave,
and the command that repeats the request with that generation named:
`kr workflow rearm <causal-root> --grant <grant> --generation <n>`, with the identifiers and the
number filled in, and `--environment <environment>` when the command was given one. A reply that
does not arrive leaves no other way to know the number, and a repeat that names it is answered and
gives no second budget. A run of the command without `--generation`
can give a chain that has since run out again a second budget, because it reads the generation anew.
When a failure is not the daemon's refusal, the command prints that line again.

On success the command prints `Chain <root>: the rearm that leaves budget generation <m> has been
made, and its budget is on generation <n>. A command that names --generation <m> gives it no second
budget.` The answer to a repeat of a re-arm is the answer to the first, so the line says that the
re-arm has been made and not which request made it. With `--json`
it prints `{ "ok": true, "causal_root_id": "...", "generation": "1" }`, the generation as text, as
the protocol encodes a 64-bit number. The runs the re-arm continues start in the daemon once the
re-arm has committed, and `workflow.read` shows them. The re-arm also resumes the runs that a
ceiling of the chain paused at a node, moves the runs that wait or run onto the new budget, and
ends the attention item the chain raised. The automation guide says which runs it leaves paused.

## `kr device`

`kr device list [--include-revoked]` lists the devices paired with this host: each one's
identifier, whether it is revoked, an owner device or paired, and its name. It ends with the
authority revision in force, and says when this host's reading of the revocation feed is not
current or the feed was removed.
`--json` also gives each device's platform, when its pairing ends, whether the host finds the
pairing run out and whether the pairing opens every session, with the same feed state. A host that
cannot read the feed cannot apply a revocation it has not received, and the feed state is how you
see whether the list may be stale.

`kr device revoke <device>` revokes a device and every grant it holds. An identifier this host never
paired is refused with `RESOURCE_UNAVAILABLE` and nothing is sent; a device already revoked answers
with its revocation as it stands.

A revocation is complete when every affected session's worker has fenced it, so the command says
how far they have got. Until then it is pending, not a success: the command names each worker it
waits for with the reason the host gives, and exits with 1 and `RESOURCE_UNAVAILABLE`; its `--json`
document is the host's whole result with the failure beside it. Running it again reports how far
the revocation has got. The command names every worker the host listed with its state, whether
or not any is pending, so a result where one session's worker has fenced it and another's has not
says which is which, and a complete one says which sessions' workers acknowledged it and which had
ended. A worker that has fenced it but whose evidence has not all arrived is named
too, and so is any action a worker could not show did not run before the revocation reached it.

## `kr action`

`kr action read <action> [--session <session>]` shows the receipt the host keeps for an action: the
method, the state the action stands in, the revision of that state, the failure recorded for it and
whether a result is still retained. It changes no receipt. Reading a live session's receipt does
have one effect: the session's worker notes, for you, the revision it showed. That note is what the
worker checks when a later request names the action, so a worker that let the note go for room
after 1,024 reads has to be asked again. The daemon and the archive note nothing.

Where the receipt is kept decides what `--session` does. An action a live session performed is kept
by that session's worker, and the command asks the worker directly. An action a closed session
performed is kept in the environment's archive, which the control daemon serves. A live session is
looked for in every environment of this host unless `--environment` names one, and a display number
that two environments use is refused as `AMBIGUOUS_SESSION`. A closed session is looked for only in
the environment `--environment` names, or in this installation's own when it names none, as
`kr close` looks, so a closed session of another environment needs `--environment`. A catalogue or plugin change names no
session, so leave `--session` out and the daemon answers. Other actions the daemon performs are not
served by this read yet, and the daemon refuses them. A session whose worker the daemon has not published has no
receipts to read, and the command says so. An identifier nothing holds is refused by whoever was
asked.

An action whose outcome the host could not establish, a receipt in the `unknown` state or one that
ended in `OUTCOME_UNKNOWN`, is shown as exactly that, and the command says the host never sends it
again under its identifier. Only a session's worker holds a later request for the same thing to a
rule, so only a receipt read from a worker says more: a later request is a new action that has to
name this one and the revision shown here, when this is the latest uncertain outcome of its subject.
With `--json` the command prints `ok`, `action_id`, `method`, `revision`, `state`,
`outcome_unknown`, `error_code` and `error_message` (null when no failure is recorded) and
`result_retained`.

## `kr share`

`kr share` shares a session with a paired device, shows who holds a share, takes one back and hands
a session's control to another device. The device is a guest, or any device whose pairing does not
already open every session. An owner device, a device whose pairing opens every session, a device
whose pairing has run out and a revoked device are refused, each with its reason.

`kr share invite` shows the details of the invitation before it exists, namely, the identifier and
name of the device, the name of the role and the rights that it represents, the end time, what the
device will see of the session, the host's sentence for each consequence of the rights, and a list
of any shares of the session that the device already holds. If `--live` is specified, the lines that
are currently displayed on the screen are also shown, with any terminal control characters written
out as an escape, and the command refuses a screen too big for a preview. The screen shown is the
screen at the time it is read. When the device opens the session, a resize or a program that
switches screens can bring earlier lines into view, and the command says so. The role line says
what the role sees and does: a viewer invited to answer the agent's questions is still described as
a viewer, and the sentences for the consequences say what the answer lets the device do.

An invitation that carries a consequence or the live screen is issued only after `share` is typed at
the controlling terminal, which has to be outside every KalaReach session. No flag skips that
question for such an invitation; `--yes` skips it for one that carries neither. The question only
prevents an accident. It does not stop other code running as the same user from sending the request
itself.

The device to share with is named by its identifier or by an exact name that only one device has.
The share lasts one hour by default, or until the device's pairing ends when that comes first, and
never longer than the pairing. After the host writes the invitation, the command compares the lines
the host kept with the lines it showed. If they differ, it prints the lines the host kept and the
command that withdraws the invitation.

Before it sends, the command prints the identifier of the grant it would write, the command that
lists what the host holds, and the time until which the host can still act on the request. If the
reply to the invitation is not received, exactly the same request is sent again, on a connection of
its own, and the state of the host is read. The command reports that the invitation did not happen
only once nothing more of it can. If it cannot read the host for a minute after that time, it stops,
says what it does not know and exits with a non-zero exit code, indicating that the outcome is
unfinished. After a lost invitation, the command first prints what the host shows for that device,
so that whoever runs it again sees what is already there; a second run issues another invitation.

If `--json` is specified, `kr share invite` prints the identifiers of the grant, invitation,
session, and device, the name of the role, the actions, the end time, and an indication of whether
the screen has changed. The actions and the end time are there only when the host's answer was read.
If the screen has changed, the document also holds the lines the host kept. It always holds the
command that withdraws the invitation.

`kr share list` shows each share with its state (waiting to be accepted, active, ended or revoked),
the device it goes to, what it allows, whether it includes the live screen, its session and when it
ends. What a share allows is the widest role whose default actions the share carries, then `plus`
and each right that role does not cover, so a viewer share that lets the device answer questions is
listed as `viewer plus question.respond`. A share that carries no role in full, because it has no
`session.view`, is listed as `custom:` and its rights.
`kr share revoke` takes a share back, or withdraws an invitation nobody has accepted. A revocation
is complete when every affected session's worker has fenced it; until then it is pending and exits
with 1. Pending or complete, the command names every session the host listed with its state, the
ones whose workers have fenced it as well as the ones that have not. When the host cut its
list of workers, it listed those still waiting first, so the command says "at least" before the
count of them, and `barrier.workers_total` gives how many workers were affected in all. Asking again
is a new revocation. What the device already saw stays with it. With `--json` it returns `grant_id`
and the revocation result: `authority_revision`, `revoked_grants`, `revoked_grants_total` and the
`barrier`, which lists each affected worker with its session and state. `ok` is true when every
worker has fenced the revocation, and `barrier.workers[].state` says which have; the document has
no `barrier_holds` member, so a script that read it has to read those two. When the host's answer
was not read, the document has only `grant_id` and the failure, and the command says it does not
know whether each worker has fenced the revocation.

`kr share transfer` hands a session's control to another device. The host describes the transfer
from its own records, an owner device confirms exactly that plan, and the command then sends the
transfer under the action the confirmation was asked for. Afterwards the receiving device holds the
session and the giving device's grant is revoked. That revocation is stated as `kr share revoke`
states one: the authority revision the host issued and each affected session's worker with its
state. The command calls the giving grant revoked only when every worker has fenced it; until then
it says the revocation is pending, names the sessions as above and exits with 1. When the host's
answer was not read, it says that the receiving device was handed the session and that whether the
giving grant is fenced is not known. With `--json` the document carries `authority_revision`,
`revoked_grants`, `revoked_grants_total` and the `barrier` beside the session, the two grants and
the receiving device, and carries no `barrier_holds` member.

While it waits for the owner device, the command reads the host's list of pending confirmations
once a second. Each read is given thirty seconds, and never past the end of the challenge, which is
measured once, when the challenge arrives. A host that does not answer a read within thirty
seconds, or a connection that fails, ends the command with nothing changed and exit status 3, and
the command says which. A challenge that the host stops listing, that it lists unanswered until it
ends, or whose end cuts a read short, is said to have run out: exit status 8 with
`OWNER_CONFIRMATION_REQUIRED`, and nothing was handed over. A host whose release cannot read the
request for the list ends the command with exit status 8 and `UNSUPPORTED_CAPABILITY`.

## `kr plugin`

| Command | What it does |
| --- | --- |
| `kr plugin list` | Lists the plugins installed in the environment, and why the host leaves any of them out of new sessions |
| `kr plugin install <repository> <plugin> <version> --digest <hash> [--grant <capability>]...` | Installs a package from an enrolled repository, at exactly the hash named |
| `kr plugin remove <plugin>` | Removes an installed plugin and closes its live bindings |
| `kr plugin pin <plugin> [--digest <hash>]` | Holds it at one exact hash, or releases the pin when no hash is given |
| `kr plugin enable <plugin>` and `kr plugin disable <plugin>` | Enables it, or disables it without removing it |
| `kr plugin integration enable <plugin>` and `kr plugin integration disable <plugin>` | Turns its command integration on or off for the sessions created from now on |
| `kr plugin repo list` | Lists the enrolled repositories with their roots, generations and budgets |
| `kr plugin repo add <repository> --root <file> --metadata-url <url> --targets-url <url>` | Adds a repository once an owner device confirms its root |
| `kr plugin repo sync <repository>` | Fetches its newest generation inside the trust it already has |
| `kr plugin repo pin <repository> [--generation <n>]` | Holds it at one generation, or releases it |
| `kr plugin repo remove <repository>` | Stops trusting its root; what was installed from it stays installed |

`kr plugin list` reports “not admitted: this host does not allow it” for both policy and tester
exclusions. Check `kr doctor` for the [tester repository
notice](../plugins/runtime.md#the-tester-catalogue).

Adopting a repository's trust root is a decision for the owner, and section 10 says this account's
own identity is not the owner's confirmation. So when you run `kr plugin repo add`, the command does
not add the repository right away. It asks the host for a challenge that names this exact request,
says that an owner device has to confirm it, and prints what that device is shown: the repository's
name and metadata location, the root's digest and key identifiers, and any capability its packages
may hold beyond the default. Then the command sends the same request again, once per second, with no
proof, until the host spends the owner device's answer. The request carries a copy of the trust
root, which is read from the file you name and never fetched from the repository itself. If the
location has the `file:` scheme, the repository is added as a local repository, otherwise as a
community repository. In both cases it asks for the budgets the host says it allows, as
`catalogue.list` reports them, and for no capability beyond the default. If no owner device answers
before the challenge ends, the command exits with `OWNER_CONFIRMATION_REQUIRED` and says that
nothing was changed. A host that does not answer the repeated request, or a connection that ends
after it was sent, leaves the outcome unknown: the command says so, with `OUTCOME_UNKNOWN`, and
exits 1, because the host refused nothing. A host that says it cannot take the request now, with a
transient code, has not refused it either: the command asks again at the next second, and if the
challenge ends first, exits with that code. The host spends the owner device's answer before it
performs the request, so a request can be refused for now after the spend; the next request is then
told that the owner has to confirm, and when the host no longer lists the challenge, or does not say
what it lists, the command ends at once with the earlier refusal instead of waiting for the end of
the challenge. A host that
answers `OUTCOME_UNKNOWN` ends the wait with that answer, and the request is not made again, because
it may have been performed. A host that does not answer one of the requests before it, for the
budgets, for the challenge and for what the owner device is shown, within thirty seconds, or for
what the owner device is shown before the challenge ends if that comes first, changed nothing, and
the command exits 3; so does a connection that fails before the host answers the read of what the
owner device is shown. A host whose release cannot read that request has not failed a connection:
the command says the request was not sent, changes nothing, and exits 8 with
`UNSUPPORTED_CAPABILITY`. A challenge that has ended when it arrives exits with
`OWNER_CONFIRMATION_REQUIRED` and says that it ran out and that nothing was changed. If the host
has no owner device yet, it says so at once and
names `kr pair invite --owner`. A host that is not on the network has no owner device to ask and
returns `HOST_NOT_CONFIGURED`: select a network and restart it.

The second decision is an installation that may do more than the one it replaces or, with none to
replace, more than its repository permits by itself, and every release that installs a native bridge
or declares a command integration. When you run `kr plugin install`, it first tries to install
without an owner confirmation, which is all an installation inside what is already permitted needs.
If the host responds that this one needs the owner, the command asks for a challenge and waits for
the owner's confirmation in the same way as `kr plugin repo add`. It prints what the owner device is
shown: the release, its package hash and its grant. For a native bridge it also prints the host's
own notice that the bridge runs outside the plugin sandbox, followed by what the publisher says the
bridge does, set apart from the host's words. For a command integration it prints the host's notice
that the package changes how a command starts, then what the publisher says the integration does,
set apart from the host's words, then the host's exact reading of what it declares: the command,
each flag and variable, and the arguments of the application server it names. The
reading follows a label that marks it as the host's, on a line of its own, apart from the
publisher's words. Each answer is spent once, and only by the request it was given for. With
`--json` the document carries the challenge's identifier and its expiry.

A command integration the owner confirmed at installation applies only once the environment's
configuration turns it on. `kr plugin integration enable <plugin>` adds the package to the host's
`command_integrations` list in the configuration document, as a validated edit, and `kr plugin
integration disable <plugin>` takes it out; either applies to the sessions created afterwards, and a
session keeps the integrations it was created with. The command then asks the daemon for its
diagnostics, which puts the document in force, and prints what a new session applies and what it
gets of this package's integration: on or off, the flags and variables it adds, and the executable
the daemon's search path resolves its command to. A profile that names its own list decides over the
host's, and the command says when one does.

## `kr host network`

```sh
kr host network                                  # what the document selects, and nothing fetched
kr host network --join                           # join the KalaReach service
kr host network --join --service <origin> --key <key>   # join a service you run, verified under its key
kr host network --join --service <origin> --unsigned    # the same, on the connection alone
kr host network --join --replace                 # also take the service's values over differing ones
kr host network --clear                          # take out what --join writes
```

A host joins no network until its configuration document says so. `--join` reads the description a
service publishes of itself, at `/.well-known/kalareach-service.json` on its origin, and writes what
it describes as one validated revision of the document, through the same writer every other edit
uses: the relay map, the Pkarr publisher and resolver, the DNS origin, and the origins of the
authority feed, the mailbox and the relay lease service. These eight settings are `network.enabled`,
`network.relay_urls`, `network.pkarr_publisher_url`, `network.pkarr_resolver_url`,
`network.dns_origin`, `authority.origin`, `mailbox.origin` and `relay.origin`. The `level` member is
whatever the sections the document then holds need, so no one writes it. Nothing else changes: the
machine's own choices in `network` (`bind_address`, `relay_trust_anchors`, `relay_only`,
`local_discovery`, `mainline_dht` and `proxy_url`) and every other section stay as they are. The
settings apply when the control daemon next starts, and `kr doctor` then reports each with the
source `host_configuration`. Run it before `kr host startup --set standalone` and `kr new`, or on a
host that already runs, and restart the daemon.

Without `--service` the command joins the KalaReach service, the origin this build pins. The managed
service signs its description with the key that signs its release matrix and that every build pins,
under a context of its own, and the command refuses a description of it that is unsigned or signed
by another key; `--key` and `--unsigned` are refused for it. A service you run is named with
`--service`, an `https` address with no path (an `http` address is read only on this machine), and
the command wants one of two things from you. `--key` gives the public key the service signs its
description with, as 43 characters of unpadded base64url, and the description is read only when it
verifies under it. The signature covers the origin the description is served at, which the command
takes from the `--service` you give: name the service by the origin it is configured with
(`PUBLIC_SITE_ORIGIN` for the KalaReach Worker), because a signed reply read at another address of
the same service does not verify there, and a static copy of one is read with `--unsigned`.
`--unsigned` takes the description on the connection alone, so it is as trustworthy as that
connection and the service that answered, and the output says so. With neither, the command
refuses. The key that the service publishes beside its release matrix proves nothing and is not
read.

The request is made through the proxy `network.proxy_url` names, and directly when it names none; it
never goes round one. A document that this build must not rewrite, or cannot read, ends the command
before any request is made. The command makes the request with nothing held, and takes the writers'
lock only to write, over the document it read: a document that moved since is not written over.

The command refuses, with nothing written, a service that cannot be reached, answers with a status
other than 200, answers more than 16 KiB or publishes no description; a description with a
`schema_version` this build does not read, a member of the wrong type, a member within two edits of
a name it reads (a misspelling), a plain `http` address where it was not read from this machine,
or that names no relay and no discovery server; and a value the document's validator refuses. Members
it does not know are ignored and counted, and named only for a description taken on the connection
alone, since a signature does not cover them. No refusal repeats what the service said: a value the
document refuses is named by its setting and withheld, and the values that a differing document
shows are said as `kr doctor` says a configured address.

A join never replaces a value the document already holds with another one. When the document holds a
different value for any of the eight settings, including `network.enabled: false` and a setting the
service leaves out, the command names those settings, shows the document's value and the service's
for each, and writes nothing; `--replace` takes the service's values for all eight. A document that
already holds exactly what the service describes is left as it is, and the revision does not move.
`--clear` takes out the eight settings. A document where that would leave `network.relay_only` with
no relay is refused as the document refuses it, with the setting named, because `relay_only` is the
machine's own; so is a `--replace` with a description that names no relay.

A backup restore never applies the services a host selects, so a host restored from a backup runs
`kr host network --join` again.

## `kr host startup`

```sh
kr host startup                        # what is chosen, where it was chosen, and the definition
kr host startup --set service          # your own service manager starts the control daemon
kr host startup --set standalone       # kr new starts the control daemon itself when none runs
kr host startup --clear                # choose nothing; kr new says what to set up instead
```

The choice is the `startup.controller` selection of the versioned per-user host configuration
document, and `--set` and `--clear` each apply one validated revision of it, making the
environment's own directories first on a host where no daemon has run yet. No daemon is asked,
started or ended: `kr new` reads the choice the next time it finds no daemon running, which is why
`kr doctor` reports it as applying at the next start. Neither choice enables lingering or obtains a
privilege.

`service` is for a host whose own per-user service manager should start the daemon. `--set service`
writes that manager a definition of the daemon, records exactly what it wrote in the environment's
state directory, and has the manager load it. From then on, `kr new` asks the manager to start the
daemon when none answers, and the manager is the daemon's parent. It starts one process however
many commands ask at once. `kr new` itself installs nothing: a definition that has gone, that kr did
not write, or that was changed after kr wrote it stops the command with `HOST_NOT_CONFIGURED`, names
the file, and says to run `kr host startup --set service`. The command never writes it again. The
same goes for a definition in the domain the environment's default execution profile no longer
implies, which the setup, run again, rewrites; and for a manager that would run anything but that
definition. On macOS that is a job launchd holds under the definition's label from another file or
in an earlier form. On Linux it is a unit the user manager loads from another file or has not
reloaded since it changed; a drop-in for the unit, wherever it is, with a line that sets a key
starting with `Exec` or the key `Type`; or a command the manager prints other than the
definition's. So the daemon's command comes from kr's file alone. A drop-in that sets the daemon's
environment, limits or timeouts is the host's or yours, and the manager applies it; `--set
service` names each drop-in the manager reads for the unit. kr leaves what a manager holds to the
person: it names the remedy, `launchctl bootout <domain>/<label>` or the drop-ins to look in, and
the setup takes the definition once it has been applied. kr ends no daemon, so it never runs
`launchctl bootout` itself.

Such a failure says what differs in kr's own words and the manager's fixed names for load states,
start types and settings. It never repeats what the manager printed, a file the manager names, a
drop-in's name or what the drop-in holds, or a path read back from kr's record. Instead it names
the commands that show them: `launchctl print <domain>/<label>` for a job, and for a unit `systemctl
--user cat kr-controller-<environment>.service`, which shows the files the manager reads for it,
and `systemctl --user show kr-controller-<environment>.service`, which shows what it holds.

| Platform | The definition | Where it is loaded |
| --- | --- | --- |
| macOS | a launchd job, `~/Library/LaunchAgents/kr-controller-<environment>.plist` | your graphical domain when the environment's sessions are desktop-bound by default, your background domain when they are headless |
| Linux | a systemd user unit, `kr-controller-<environment>.service` in `$XDG_CONFIG_HOME/systemd/user`, `~/.config/systemd/user` by default | the user manager, with no `[Install]` section, so nothing enables it |

On Linux, kr asks the user manager everything through `systemctl --user`, from the same
environment with the runtime directory set, so every question and every request makes the same
choice of manager and, while the managers stay as they are, reaches the same one. A host whose user
manager does not answer has no service start.

kr's definition runs the `kr-controller` installed beside `kr`, told this installation's runtime
and state roots, working in the environment's state directory and writing to its `controller.log`,
and has the manager start it only when a command asks: never at login, and not again after it ends.
Those are the definition's settings. On Linux a drop-in you or the host add can change the working
directory, where output goes and whether the daemon is restarted; kr checks the command and how it
is started, not those. The daemon runs in the manager's environment rather than the command's, as
every service the manager starts does.
A launchd domain is a login context, so the daemon of a desktop host runs in the graphical login,
keychain and all, and ends with it; a headless host's daemon runs outside that login and outlives
it. `--set service` refuses a definition already under that label that kr did not write, or one
changed since kr wrote it, and leaves it exactly as it is.

`--clear` and `--set standalone` remove exactly what `--set service` wrote, the definition and its
record, and end nothing. Setup, removal and `kr new` take turns: each holds the environment's
`controller-service.lock` while it looks at or changes the definition or the manager's job, and
`kr host startup` holds it until the configuration document is written too. A daemon the manager is
running keeps serving. launchd keeps the job until its domain ends: the graphical domain ends at
logout, and the background domain can outlive it. kr asks it to start nothing more, though a start requested just before
may still complete. The user manager forgets the unit once the daemon stops. A definition changed
after kr wrote it is no longer kr's to remove, so it stays where it is and the command says so. `kr doctor` reports whether the definition matches
what kr wrote.

`standalone` is for a host with no service manager set up to start the daemon: `kr new` runs the
`kr-controller` installed beside it, detached from the command, as
[When no control daemon is running](#when-no-control-daemon-is-running) describes.

On Windows `service` is refused, since this build writes service definitions for launchd and systemd
only, and `standalone` registers this user's scheduled task for the environment. A task under its
name that belongs to another account or another environment is refused, and nothing is changed; the
environment's own task that an earlier installation left, or that was changed, is registered again
as this installation registers it; and a missing one is registered, to log on where you are signed
in, with no password and no elevation. The choice is written after the task, and no other kr command
changes the task in between; a choice that cannot be written leaves the task and the choice as they
were. `--clear` removes only the environment's own task, reports a task under the name that it left
in place, and clears the choice; a daemon or a worker the task started keeps running. `kr host startup` reports
the task apart from the choice: whose it is, whether it is the one this installation registers,
where a start can use it (the login session the command runs in), its last result, which is one for
all of its runs, and that the daemon it starts ends when you sign out. `kr doctor` reports the same
as its `startup-task` check.

## `kr host stop`

```sh
kr host stop           # ask this installation's control daemon to stop, and wait for it to end
kr host stop --json    # the same, as a document
```

The command asks the control daemon of this installation's own environment to stop, and then waits up to 30 seconds for it to end. It stops no session: a session's worker keeps running, a local attach keeps working, and the next daemon finds the sessions again. Paired devices' connections close, and commands that need a daemon fail until one runs.

The daemon closes its gate to new sessions, waits up to ten seconds for the session creates that are under way, and goes on with its stop whether they settled or not. It stops when its answer has been written, has failed to write or has reached its write bound, so the answer can be missing. A daemon that ends for another cause gives none. A daemon that cannot show its result to the caller, because the caller's registration lapsed or a fence is owed, answers with an unknown-outcome error in its place. A missing, cut or unknown answer is an unknown outcome and never "not stopped": the command waits for the daemon as for one that took the stop.

The count of creates that were still under way after those ten seconds is known only where the answer arrived. Where the daemon is then seen to end, the command gives the count when it is above zero. Each of those creates finished or ended with the daemon, and the next daemon resolves one that ended as after a crash.

The command refuses where `KR_SESSION` or `KR_ATTACHMENT` is set, and where a live session's worker says the process is inside its session; it asks every worker at once. This stops an accident and is no boundary: code that runs as your account can end the daemon with the platform's own tools. A worker that does not answer lets the command go on, because a host whose daemon has to be stopped may hold a worker that does not answer. Run the command in a terminal that is not a KalaReach session, such as a window of another profile of your terminal program, or an SSH login; the refusal names the way to a window of another profile for each terminal program that has the KalaReach profile. The refusal exits 8 and says that nothing was stopped.

Once the request has left, the command writes a line on standard error, not under `--json`, that says what the daemon waits for. An interrupt after that does not cancel the stop: the command says what may be so and exits 1, and a hangup is ignored. The interrupt's result is `maybe_asked` while no answer has come, `told` after the daemon's answer and `refused` after a refusal. Where the daemon was told, the words end with the advice to run `kr host stop` again to see. Before the request is written, an interrupt ends the command with nothing asked and no record of its own.

Before it asks, the command writes a small record of its attempt: one file, named by a new identifier, in the `host-attempts` folder of the environment's state directory. It removes its record when it has seen the daemon end, when the daemon refused the request, when the request could not be made, and when an interrupt comes before the request is written. It leaves the record where the request was written, or may have been, and the daemon was not seen to end after 30 seconds, where an interrupt comes after the request has left, and where the command is killed.

Every message of the other commands that says no control daemon runs gives each record's last phase and its time, as a record and not as a claim of what happened after it. `kr host stop` says the records of attempts whose process has gone in the lines it writes at its start (in the `records` member under `--json`), and a record whose process still lives in its own message that no daemon runs. An attempt is under way only while a live process has the start identity that the record names. A control daemon that has bound its endpoints removes the records that do not name it as the daemon to stop, among the first 64 entries of the folder, and leaves the rest.

The command removes the records of earlier attempts whose process is gone only after its own result has been written and has put them out: in the `records` member of the document under `--json`, and otherwise in the lines it wrote at its start. A command that ends with an interrupt, a refusal, a daemon that had not ended or a failure removes none of them, and neither does one whose result could not be written. Repeated failed or interrupted stops can leave records while the daemon stays up, and a write that was killed before its rename leaves a temporary file that nothing removes; a later command shows a left record as a record.

<!-- the end of a stop: start -->

The command ends with one of these results, which `--json` keeps apart as `stop`: `ended` (the daemon was seen to end), `told` (the daemon took the stop and was not seen to end after 30 seconds, exit 1), `maybe_asked` (the request may have left, neither its answer nor the daemon's end was seen, and the daemon was not seen to end after 30 seconds, exit 1), `refused` (the request left and the daemon refused it) and `not_asked` (no request left). A request that could not be made left nothing: it could not be composed, or the level's check refused the frame at the write, before any byte went. A write that fails after that may have sent a part of the frame, and the result is then `maybe_asked`. A frame that this side cannot encode fails before any byte is written, but the command does not tell that failure from a write that failed, so its result is `maybe_asked` too. The command reads where the failure comes from. A failure of the connection that a daemon wrote (a refusal of the connection in its own words, a version it does not take, a message of another kind) shows that a daemon answers: the result is `not_asked` and the exit is 3, with no look and no wait. The command's own read of the daemon's state, once the connection is made, ends before any stop is asked: a refusal of that read exits 8 and a result that does not decode exits 1, and both are `not_asked`. A failure that is this side's own (the check of the peer's credentials or of the endpoint's access list, a fault of this side's files or socket, a request that is not in the level) says its own words with exit 3 and no look, since no daemon's end causes it. A failure that a daemon's end can cause (a closed connection, a stream cut short, a frame that cannot be read, nothing listening) is decided by the daemon's end: the command takes at most 30 seconds, counted after it has read the process that holds the environment, to find out what became of the daemon. Where the daemon closed the connection or cut the stream, the command does not first look at the endpoint; it waits for the daemon's end for the 30 seconds. After any other failure of that kind it first looks once at the endpoint, for as long as the 30 seconds leave and no longer than a second. Where a daemon answers that look, the command waits no longer: it sent nothing, so the daemon that answers stays, the result is `not_asked` and the exit is 3. An answer counts when its generation matches the daemon that the command asked, and when it proves no generation. After a failure at the greeting or at the read of `host.info` the command knows no generation to match, so every answer to the look counts there, whatever its kind. An answer of another generation, which the command can tell only where it knows the generation that it asked, does not count, and the wait goes on. Where no answer counts, it waits for the end for the rest of the 30 seconds, and a daemon that answers the last look of that wait, at its bound, stays too: the result is `not_asked` and the exit is 3. Where the daemon has ended, the result is `ended`, the exit is 0 and `unsettled` is null; the text says that the daemon ended, why the request could not be made and that the command sent nothing. Where another daemon now holds the environment, the result is `ended`, the exit is 0 and the text is the one that every end with a successor gets. Where the end is not shown by the deadline and the last look did not show a daemon answering, the exit is 1 and the text says that no stop was requested: where the lock is held, that a control daemon holds the environment and does not answer, so that it may be starting or stopping; where the lock is free, that the daemon listening for the environment accepted the connection and did not answer within 30 seconds. Where the failure was a connect that found nothing listening, no connection was accepted: with the lock free the exit is 3 and the text is that of a request that could not be made, which says that nothing was sent and nothing was stopped, and a lock that is held keeps the sentence that a control daemon holds the environment and does not answer. A second `kr host stop` meets the first of these when the first one's stop has taken effect.

"Ended" means, where the command read the process that held the environment before it asked and a reply on the connection that carried the request named the same process (the daemon's answer to the stop, or, for `kr host restart`, its earlier answer to the request for how the daemon was started), that this process has gone and that the lock is free or another control daemon holds it. Where no such reply did (always on Windows; where the lock file cannot be read; where it names no process whose start the command can read; where the stop's answer is an unknown outcome and names no process, since the lock file was read before the connection was made and may name a daemon that another has replaced; or where a reply names another process than the lock file does), it means that the lock is free and nothing answers at the daemon's endpoint, or that a daemon of another generation answers, which is the successor below. The text then names no process of the daemon that was asked, except where it says how to end the lock's holder (below), and the command cannot wait for that process. The `--json` member `pid` may still carry the number that the daemon's answer named. Where a daemon of another generation answers, the text names the process that the lock file names, where that is a live process named `kr-controller`; on Windows the lock file cannot be read while a daemon holds the lock, so the text says another control daemon, with no number. Where it read the process and the system does not say whether it runs, the process is still named in the words that name one, and it counts for neither a sign of life nor an end. With the lock free, the endpoint decides as it does where no process could be read: nobody listening is the end, a daemon of another generation is a successor, and anything else shows no end. With the lock held, the command reads neither the lock file's process nor the endpoint: it shows no successor and no daemon that answers, and at the bound it says that the environment was still held and that it could not show what holds it (exit 1). A lock that another command's look holds for a moment is waited through. Where the old process was read, a lock file that names a live process named `kr-controller` other than the old one shows that something started the daemon again, and so does a daemon of another generation that answers once the old process has gone or was not read. The command says so and exits 0. Where the old process has gone and something that is not shown to be a daemon still holds the environment after 30 seconds, the command says that and exits 1, whatever the last look answered without a proved generation; where the lock cannot be looked at and no process is shown to run, it says that instead, with the reason: a start lock of the store that stayed held, or the failure of the look in its own words. Where the lock is free, no process could be read and the last look showed nothing, or an answer with no proved generation, the text says that the command could not confirm the end. Where the lock is held, no process could be read, no look showed a daemon of another generation and no look showed the daemon asked answering, the text says that the environment was still held and that the command could not show what holds it, and that it could not confirm the end (exit 1); the reading is the environment's own lock, and what holds it can be the daemon that was told, a daemon that is starting, or another command's look. The text says that the daemon has not ended only where the last round of the wait proved that the daemon asked is alive: a look that showed a daemon of its generation answering, or a process that runs. An answer with no proved generation is any answer that came within the look's bound and proves no generation of the daemon asked: a reply that the command cannot use (a refusal of the connection or of the read of `host.info`, a version that does not fit, a message of another kind, a result that does not decode), or an answer where the generation asked is not known. It shows that something answers at the endpoint and nothing of which daemon it is. A look that gets nothing within its bound is no answer and shows nothing. A look whose link fails is read the same way, also where the greeting was acknowledged before the link failed: it gives no reply that the command could weigh. Where the daemon is seen to end after a stop that it answered, the text says that the command stopped it. Where the request's outcome is not known (`maybe_asked`), it says that the daemon did not show whether it took the stop, with the reason, and that it has ended. The exit is 0 for both.

<!-- the end of a stop: end -->

A message that tells how to end a holder names a process only where it is a process named `kr-controller`: the one the command waited for, or the one the lock file names. `kill -KILL` with that number ends it, and the next daemon recovers as it does after a crash. On Windows the lock file cannot be read while a daemon holds the lock, so these messages then name no process and point to the Task Manager. Where the last look finds the lock free and the lock file names a live process named `kr-controller`, they name it with `taskkill /F /PID` and its number. A message about a record of an earlier attempt names the `kr host stop` that wrote it, on every platform, with its number and the time of its last record. The number can belong to another process now, and no message tells you to end it. Where no control daemon runs, the command says so and exits 0. A daemon that accepts the connection and does not answer within 10 seconds is a holder that does not answer: the command asks for no stop and exits 1. A daemon of another build that takes no stop request is not stopped; the command says that and how to switch this host to another release.

`kr host stop --json` returns `{"ok": true, "stop": "ended", "pid": 4242, "unsettled": 0}`. In a result that follows the wait for the end, `pid` is the process in the daemon's answer, or, where no answer arrived, the process the lock file named before the request, where that process could be read; `unsettled` is the answer's count, and is null where the answer did not arrive. In every other result both are null, except that an `ended` result of a request that could not be made carries as `pid` the process the lock file named, where that process could be read. A failure carries `ok` false, the failure's code, message and exit code beside the same members. `records` lists, as sentences, what earlier attempts recorded that the command said, where there were any.

## `kr host restart`

```sh
kr host restart           # stop the control daemon, start one the way `kr new` does, and say what answers
kr host restart --json    # the same, as a document
```

The command stops this installation's control daemon as `kr host stop` does, starts one the way `kr new` does under the start that `kr host startup` shows, and reads what answers. Where no daemon runs it starts one. It stops no session: a session's worker keeps running, a local attach keeps working, and the new daemon finds the sessions again. Paired devices' connections to the old daemon close, and their pairings stand. The command refuses where `KR_SESSION` or `KR_ATTACHMENT` is set, and where a live session's worker says the process is inside its session, as `kr host stop` does.

Nothing is stopped where no start is chosen, where the program the start runs or its log cannot be used, or where the daemon was started with arguments, or with other values of the variables that name where it looks for files, than this command's start gives. The refusal says what differs, and `kr host stop` still works.

The standalone start gives the new daemon this shell's whole environment, and later sessions take their search path, home, user name, language, time zone, temporary folder and locale from it; a service manager gives its own.

Every text says what the command read and what it did, and none says whose start the daemon that answers is. Where the daemon took the stop, the text says that it stopped the daemon. Where the request could not be made and the daemon ended, or the request was written and the daemon did not show whether it took it, the text opens with `kr host stop`'s own words for that state and goes on to what the start did. A result then gives three facts.

- A control daemon of another generation than the stopped one answers. Each start of the control daemon has a generation of its own, which the daemon states when it answers. The command applies this test to every answer it reports, also where it started nothing. Where the generation of the stopped daemon was never read, the stop's seen end and the later answer stand, and the command compares nothing.
- The process of the daemon that answers, where its own answer to the request for how it was started states one. A refusal that completed leaves the process empty, and an answer that was cut or withheld is an exchange that is not whole.
- What this command started or asked for: the standalone program with its child's process, the service manager, or this user's scheduled task, or that it started none.

The text does not say whether the daemon that answers is the one this command started, and it offers no comparison of the process that answered with the process that this command started as a proof.

Each wait of the command and each attempt of the start to reach the daemon writes what it read into one record: whether any read gave a usable greeting, whether any gave a reply that the command cannot use, what the last read gave (a whole exchange with its generation, a greeting with no whole exchange, a reply, nothing listening, no answer in time, or a failure of the command's own check), and the state of the environment's lock, read after the last read of the endpoint. A read writes each step as it takes it, so a time-out or a failure that comes later discards nothing it saw. The text is a function of that record and of what the command did before. A phrase in the present tense comes from the last read, and a phrase about the whole wait from the reads of any kind. The text says that no control daemon answered only where no read gave a usable greeting or a reply, and that no control daemon gave a whole answer within 30 seconds where one did and no whole exchange followed. A held lock alone lets the text say that the environment is held, and not who holds it; the text says that a control daemon holds the environment only where the last read greeted or replied and the lock was read as held after it. A failure of the command's own read is said as a failure to check. The text says that paired devices cannot connect only where the old daemon was seen to end and the last read found nothing listening, and that their connections to the old daemon closed wherever the old daemon was seen to end.

Each wait has one deadline of 30 seconds, and each read inside it is bounded by the lesser of its own bound of 10 seconds and the time left, so no wait runs past its deadline. Where a daemon answers but does not complete the exchange that gives its generation and the answer to the launch-only request, the command starts nothing more, waits up to 30 seconds for a whole exchange, and says that no control daemon gave a whole answer when none did. A held environment whose daemon does not answer is waited for within the same bound. Where a daemon then answers, this command stops none and starts none; where the holder lets go and no daemon runs, it starts one as it does where none ran.

Where a control daemon answers, `kr host restart --json` returns the members `stop` (`ended`, `told`, `maybe_asked`, `refused`, `not_asked`), `pid` and `unsettled` of `kr host stop`, and two of its own. `serving` is the process that the daemon's answer to the launch-only request states, or null where it states none. `launched` is what this command started or asked for: `{"start": "standalone", "pid": 4242}` for the standalone child, `{"start": "systemd", "pid": null}` for a service manager (the member names the manager), `{"start": "task", "pid": null}` for the scheduled task on Windows, and null where the command started and asked for nothing. Neither member says that the two processes are one daemon. Where a holder that did not answer gave way to a daemon, `pid` is the process of the daemon that answers, and nothing was stopped. A failure carries `ok` false, `code`, `message` and `exit_code` beside `stop`, `pid` and `unsettled`, carries no `serving`, and carries `launched` too, as every result does once the command has found this installation's environment and the daemon's endpoint address: null where the command started and asked for nothing, `{"start": "standalone", "pid": null}` or the manager's or the task's name where the failed start had started a daemon or asked for one (no process is read for a failed start), and `{"start": "unknown", "pid": null}` where an interrupt came while the start ran and the command cannot tell whether its request left. A failure to find either carries `ok` false, `code`, `message` and `exit_code` only. A script never reads `unknown` as leave to start another daemon: the lock lets one daemon take the environment, and the one that was asked for may still come up. Where this command started or asked for a daemon and no read gave a greeting or a reply, the message says that the requested daemon may still start, unless that daemon is known to have ended for good: the standalone child was seen to end, or the process that the service manager named wrote the log's refusal of a bind and the manager reported, when it was asked, that it holds no restart for the job (systemd's `Restart=no` with an empty `RestartForceExitStatus=`, or a launchd job that is not kept alive).

Exit 0: a control daemon answers after the old one ended (the text says that it is of another generation where the stopped generation was read) or where none ran, or a holder that did not answer gave way to a daemon, with nothing stopped or started. The result says what this command started or asked for, or that it started none. Exit 3: the host is not set up for the restart, the daemon's launch differs from this command's start, the daemon could not be reached, or the request could not be made (nothing was stopped in each of these); or the start could not be set up (after the stop, or where no daemon ran, or where a holder gave way). Exit 8: the refusal inside a session, or the daemon's refusal of the host read or of the stop request, in the daemon's own words. Exit 1: every other failure, among them a daemon or a holder that does not answer or gives no whole answer, a daemon of another build, a start that failed after the stop, a daemon of the generation that was stopped that still answers, and an interrupt; the message says what was stopped and what was started. An interrupt after the stop request has left does not cancel the stop.

## `kr host power`

Automatic sleep is the machine's own policy, and `kr` changes it only when you ask:

```sh
kr host power                     # the setting, and what it is doing right now
kr host power --set mains_only    # stay awake for admitted work, on mains power
kr host power --set battery_too   # the same on battery, which is a separate choice
kr host power --set off           # the default
```

The setting is one section of the versioned per-user host configuration document, and `--set`
applies one validated revision of it. Writing it installs no service, obtains no privilege and
changes nothing else about the machine. `docs/host/README.md` has the document's schema, where it
lives and what decides a value when a request, a profile and the document disagree. With it on, the host holds the platform's own assertion
against automatic sleep while it has verified foreground work or a request it has accepted and not
answered, and releases it when that ends:

```text
sleep inhibited (mains_only): the host has requests it has not answered, held as
[name withheld, 87 bytes] on mains power
```

Two kinds of work count. The host knows the first from its own bookkeeping: a request it has
accepted and not answered, which is a create it is still starting a worker for or a closure that is
still stopping processes and draining their output. The second is what a session's worker reports
about itself: an agent at work, or a decision waiting to be answered. A session whose worker reports
neither of those contributes neither, and an idle shell is not work however much output it has
produced.

That line appears in `kr status` and `kr doctor` too. While the setting is on and no assertion is
held, the line says why, in words of its own: the power source the setting does not cover, no work
that justifies one, or a platform that held nothing for work that does. The assertion's name
carries what the platform's own listing said of it, and what the platform said about holding none
can carry what its facility said, so the line says each as its class and its length;
`pmset -g assertions` on macOS lists the assertion itself. `docs/host/platforms.md` has the
facility each platform uses and what an assertion does not promise.

## `kr host desktop-checks`

The desktop checks take a screen image, read the accessibility tree and start an application, so
the host never performs them when its capabilities are read: you ask, and the worker of one of its
sessions performs them. `docs/host/platforms.md` says what each check does and why it runs there.

```sh
kr host desktop-checks                       # the read check reads nothing, and says so
kr host desktop-checks --file ./notes.txt    # the read check reads this file
kr host desktop-checks --json                # the same, as one document
```

The command asks the control daemon to run the checks and waits for the run to end, and it stops
five minutes after it started, whether it waits for the host to answer or for the run: a host that
does not answer is a failure that says so. It prints `Disclosed desktop checks` and then one line
for each check, the line `kr doctor` prints for the same record. `--file` names the file the read check reads, as a full path or a path
from the directory the command runs in; the command makes it a full path before it sends it. The
worker reads that file in this run and in no other. With no file the read check reads nothing and
says so. A run that is already going is not started again. With `--file` the command reads what the
host holds before it asks: a run that was going then, and is the same one in the host's answer, was
going already, so the command fails and says that the file was not read, because the findings the
host holds are of a run that this command did not ask for. A run that had ended when the host was
read is not taken for it. The host tells runs apart by when each began, in milliseconds of its
clock, and by its session, and checks no more: a run that was going when the host was read and ends
before the request, and a run the request then begins in the same session in the same millisecond,
which a clock set back can repeat, cannot be told apart, and the command then fails and says that
the file was not read. Any other run in the answer is the one the command's request
began, and the command reports it as the read of your file only where the read check's record shows
a path as long as your file's path, in bytes: the record holds the path as its class and its length
and not the path itself. A record that shows another length, or none, makes the command fail and say
that another run may have started at the same moment and that it is not known whether the file was
read. A run another caller began at the same moment, for a file whose path is as long as yours,
cannot be told from your own. Without `--file` the command follows the run that is going and
reports it.

The command runs outside every session: where `KR_SESSION` or `KR_ATTACHMENT` is set, where a
session's worker says the command runs inside its session, and where a worker cannot say whether it
does, it refuses with `PERMISSION_DENIED` and runs no checks. This stops an accident and is no
boundary: code that runs as your account is not stopped by it. Where the command is inside a
session, run it in a terminal that is not a KalaReach session, such as a window of another profile
of your terminal program, or an SSH login.
Where a worker cannot say, another terminal gets the same refusal: the command says that it is not
known whether the terminal is inside a session, and to run the checks again when that session
answers or has ended. Where the host's own records cannot be read (its directories, this boot or
its environments, an environment's sessions, a session's descriptor, or whether a session's worker
is running, which the kernel would not say and so the worker is not asked), no worker is waited
for: the command says that it is not known whether the terminal is inside a session, and to
repair or remove what its reason names and then run the checks again. It does not send you to
`kr doctor`, which does not see every such fault: a folder of the host's records that this program
cannot read, another installation's environment, a descriptor that became unreadable after the
daemon started, or the boot identity.

A run that ends without findings is a failure, exit 1, and the message says why in the words the
setup page uses: no session of the kind the host creates is running, or the session's worker
answered with an error, did not answer in time, or answered with something the host cannot use.
A run that is still going when the wait ends, a result the host holds as stale, a host with no run
to report, and a run that another caller replaced while the command waited are failures too: the
command reports the run it asked for and no other, and a refusal that the host's first answer gave
stays the command's answer. With `--json` the document has `checks`, which holds `state`,
`failure`, `started_at_ms`, `finished_at_ms` and `session_id` as `environment.capabilities` states
them, and `desktop`, the desktop and its capability records as `kr doctor --json` states them under
`environment`. A failure carries `ok` false, `code`, `message` and `exit_code` beside them.

## `kr host shell-mode`

`kr new` without `--shell-mode` creates the session in the mode this host defaults to, and this
command shows and chooses it:

```sh
kr host shell-mode                      # the mode in force, and where it came from
kr host shell-mode --set native_compat  # a stock shell, for sessions created from now on
kr host shell-mode --set managed        # the qualified shell package
kr host shell-mode --clear              # the product default, managed
```

The choice is one section of the versioned per-user host configuration document, and `--set` and
`--clear` each apply one validated revision of it. The command asks the running control daemon what
is in force, so it needs one, and it reaches the daemon before it writes: with none running it says
so and changes nothing. It takes effect for the sessions created afterwards; a running session
keeps the mode it was created in. A request outranks it
(`kr new --shell-mode`, the companion's new-session form), and it outranks the product default,
`managed`. The answer names the rung it came from: `host_configuration` or `default`. With
`--json` the answer is `{ "ok": true, "environment_id": "...", "shell_mode": { "mode": "...",
"source": "..." } }`. `native_compat` is a stock shell chosen on purpose and never an automatic
fallback; `docs/host/README.md` has the document's schema and the order a request, the document and
the default are taken in.

## `kr host push-gateways`

A host delivers notifications through the official gateway and through the gateways listed here,
and through no other. An independently signed app registers with its own gateway, and a host reaches
it only once its owner lists it:

```sh
kr host push-gateways                                   # the gateways in force
kr host push-gateways --set https://push.builder.example  # allow this gateway
kr host push-gateways --set https://push.a.example http://127.0.0.1:8788
kr host push-gateways --clear                           # the official gateway only
```

`--set` replaces the list with the origins it names; each is an `https` origin, or an `http` origin
on a loopback address, with no path and no trailing slash. The official gateway is always allowed and
cannot be listed. The command applies one validated revision of the host's configuration document, which
states level 7 while the list is not empty. It refuses an origin that is not one, by the name
`push.gateways`, and writes nothing. It asks the running control daemon before it writes: with none
running it says so and changes nothing, and a daemon that does not report the setting, as one of an
earlier release does not, is refused with nothing written, because it would ignore the list. It asks
the daemon again after it writes, and says the list is in force only when the daemon reports it so.
A gateway taken out of the list is then retired: the host stops using and renewing the credentials it
holds for that gateway, forgets them, and asks the gateway to revoke each authorisation, again until
it has or the gateway says it holds no such authorisation (`docs/delivery/README.md`). A request that
was already waiting for its connection to that gateway when the list changed can still leave the
host for up to about ten seconds, which can be after the command has returned; no request that
starts later does. When the daemon cannot put the change into force, because it cannot write down
the revocation it owes, for one, the command fails and says why, and names the gateways in force
(below); `kr doctor` says the same. With neither `--set` nor `--clear` the command shows the
gateways the daemon reports in force. It fails in the same way, with a non-zero exit status,
when the daemon reports that it cannot use the document, and says why. It also fails when the
daemon reports that it has not finished putting the document into force. The message names the
gateways in force. For a document the host loaded that is the document's list, because the host
moves the list for every document it loads, whatever failed before, and ahead of the retirement of
a removed gateway's credentials. The message then gives the daemon's reason for what is
unfinished: that retirement, the record that the document was applied, or an effect that has
nothing to do with gateways. A list shown on its own would suggest that the host has acted on the
whole document.

The daemon reads its routes once, when it starts. A host that started over a document it could not
use sends nothing to any gateway until it starts again, though it reports the document as usable
once it is put right, and a network selection edited after the start likewise applies at the next
start. When the `configuration-network` check in the daemon's doctor answer (`kr doctor --json`)
warns that the routes differ from the document, the command writes a line on standard error, with
or without `--json`, saying that a restart is needed and naming that check. When the command
succeeds it writes the line after its answer. It writes the line before the error when the
daemon has not put the document all into force, when it does not know the setting, or when it
reports other gateways than the ones written. It writes none when the command fails to take the
lock, to write the document or to read the daemon again, and none for a document the daemon cannot
use, which the command says on its own. In text, the last line of the answer then says which
gateways are in force and not that the host delivers through them. The answer on standard output
in `--json`, and the exit status, are the same as for a host with open routes. The check compares
what the document selects with what the daemon started with, not how the document spells it: a
document that says `network.enabled` is `false` where it said nothing selects nothing new.

Devices paired through a gateway taken out stay paired and are not sent notifications until their
app registers with a gateway the host allows. With `--json` the answer is
`{ "ok": true, "environment_id": "...", "push_gateways": ["..."] }`, listing the gateways besides the
official one that the daemon reports in force.

## `kr host machine`

A machine group is a random grouping of environments that the owner approves. It grants nothing, and each environment records its own group and changes it only by its own step. `kr host machine` shows the group an environment records and takes those steps at the owner's own command line:

```sh
kr host machine                                         # the group, its revision and how it last changed
kr host machine join <group> --expect <group>@<revision>
kr host machine merge <into> --expect <group>@<revision>
kr host machine split --expect <group>@<revision>
kr host machine merge <into> --from <group> --environment <id> --environment <label>
kr host machine plan                                    # the merge plan this client keeps
kr host machine finish                                  # send each step that has no result
kr host machine undo                                    # put the environments the plan moved back
```

Without a step the command prints the environment's group and its revision, how the record last changed, the group the environment left by that change, and the `--expect` text that names the record. Every step takes `--expect <group>@<revision>`, written as that output prints it, because a step is approved against the record the owner saw. A step against any other record is refused with `DRAFT_CONFLICT`, exit status 8, and changes nothing. `join` takes the group to enter, any identifier, including one that nobody is in. `merge` takes the group the environment's group is merged into, and `split` takes none, since the environment mints a fresh group of its own. A step prints the group the environment records now and the action it was taken under.

`--environment` names the environment. Without it the command acts in this installation's own environment. It takes the identifier of one of this host's own environments, or the identifier or label of an environment enrolled for a process bridge. A group is always what that environment reports of itself, read from its own `host.info`, through its bridge where it has one. An enrolment records no group and is never where one is read from. Steps, like every owner action, are taken as the owner at this machine, and no step reaches an environment other than the one named. For an enrolled environment the command opens a bridge that starts nothing: a distribution or container that is stopped is reported as `ENVIRONMENT_UNAVAILABLE`.

### A merge over several environments

Merging two groups of independent environments takes one step on each environment that is in the group being merged away, and each is taken over that environment's own connection. So `merge --from <group>` with one `--environment` for each of them is a plan, and this client keeps it. The command reads each environment's own group first and refuses the plan, and records nothing, unless every one reports `<group>` and `<group>` is not the group being merged into. Each step is recorded against the record that environment reports, with an action identity of its own, and the plan is written before the first step is sent. A step is composed on the connection that first sends it, because the action window it quotes belongs to that connection.

The plan is written to a file `machine-merge-plan`, readable only by the owner, in this user's state directory (not the environment's). The result of each step is recorded in this file when it is received. Each step is marked as either `unsent`, `sent`, `done` or `refused`. `unsent` means that the step has not yet been sent to any environment under any identity. When all steps in a plan are `done` or `refused` the plan is removed. If a plan is lost for any reason, it is not reconstructed from the environments' reports, and the owner has to select the environments again. While a plan is being kept, a new plan cannot be recorded, and an attempt to do so is refused and says so. A save that the current release's manifest refuses after a step was sent leaves the step `sent`; `kr host machine finish` of the current release's `kr` settles it.

The `kr host machine merge --from`, `kr host machine finish` and `kr host machine undo` commands all take an exclusive lock on the file `machine-merge-plan.lock`, adjacent to the plan file, for the duration of the command. If a second command tries to take this lock while the first is running, it will report that another command is working on the plan and will exit with status 1. `kr host machine plan` does not take this lock, since the file it reads will always be complete. Neither `kr host machine plan`, `kr host machine finish` nor `kr host machine undo` takes an `--environment` option.

`kr host machine plan` prints the plan and shows what each step has come to. `kr host machine finish` takes each step that has no result. It composes a step that was never sent and sends it under its own identity. A step that was sent is sent again exactly as it was composed, so an environment that took it answers from its receipt, and one that did not refuses it, because its window belongs to the connection that first sent it. Where an environment answers no receipt, the command reads its group, except after an `INVALID_ARGUMENT` refusal, which the environment decides against the request itself: that is final, whatever the environment reports or can read, and the step is refused with it. If the group is still the record the step was approved against, nothing was applied. A step that was sent before is composed again under a new action, against the same record, so at most one of its actions applies, with two exceptions. A step refused with `RESOURCE_UNAVAILABLE` stays sent, because the environment refused it before it dispatched anything, and the next `finish` sends the same action again. An answer of `OUTCOME_UNKNOWN` is what an environment tells a repeat that meets a first action still running, and equally one whose first attempt ended without recording what it did, so the command does not tell the two apart: it exits with 1 and `OUTCOME_UNKNOWN`, names the action and the record the environment shows (its group and revision), leaves the step sent under that action, and sends nothing new. The next `finish` sends the same action again, which a first action that has finished answers from its receipt. `kr host machine finish --after-unknown <action>` is the person's later request: it asks about the step again, and if the environment still cannot say, it shows the action and the record on standard error and sends the step as a new action. That new action names no earlier action: the step's own guard, the group and revision of the record it was approved against, is what the environment checks, so the environment takes the step only while its record is still that one, and the two actions cannot both apply (the environment takes one step at a time, so the new action waits behind a first one that is still running). An action that no waiting step was sent under is refused, with nothing sent. So is an action whose environment refuses it in its definite word and does not leave its outcome unknown: the command exits with 2, names the action, sends nothing new for it, and a plain `kr host machine finish` asks the step again. If the new action's outcome is not known either, the command stops again and names it. A step composed now is refused for what the environment refused it for, unless the environment could not write, answer or finish it, or refused it for now with another transient code, which stays sent; its `OUTCOME_UNKNOWN` stops the command in the same way. If it shows the step taken (the group the step enters, one revision on from the record it was approved against), the step is taken once the environment has confirmed that the record survives a crash. An environment confirms that before it claims any step, so a step it refuses with `DRAFT_CONFLICT` after claiming it, for the record it now holds, is taken. An answer it kept for an action sent again was made earlier and confirms nothing. A step refused any other way may have been refused before that confirmation: if it was sent before, it is composed again under a new action to ask, and if it was composed now, it stays sent. Where the record shows the step taken, a step the environment answers with `OUTCOME_UNKNOWN` (it could not say whether its change survives a crash, or its action is still running) or with `RESOURCE_UNAVAILABLE` is not called taken on the record alone: it stays sent, whichever action it was sent under, and so does the plan. Where the record is neither the one the step was approved against nor the one that shows it taken, for example because the group is another one or the revision is a later one, the step can never apply, and it is refused with `DRAFT_CONFLICT` whatever the environment refused it for. An environment that cannot read its own record takes no step, and what it refuses a step for says nothing of an earlier action of that step, which it may have taken. The first action sent for a step that the environment refuses in its definite word is refused with `STORAGE_UNAVAILABLE`; one it refuses for now, with a transient code, stays sent. A step that was sent before stays sent, under any action, until the environment can read its record, as does one it could not answer or whose action is still running. A step the plan saved before sending it counts as sent. To abandon a plan, move `machine-merge-plan` aside, in this user's state directory: each environment keeps the group it reports, and `kr host machine join` moves one back. An environment that cannot be reached stays pending, and the command exits with 1 and `ENVIRONMENT_UNAVAILABLE`.

`kr host machine undo` puts each environment the plan moved back into the group it left, by a step of its own against the record the first step left, each composed by the connection that sends it. A step that was never sent is given up. Where one was sent and what the environment did is not known, `undo` refuses and asks for `finish` first, because moving the others back while that one could still move would leave the merge half undone the other way round. Where a step was refused and the plan is gone because every step has a result, the output says how to put each environment the merge moved back, as a `kr host machine join` command to type, and the command exits with 1 and `DRAFT_CONFLICT`.

If a single step is taken with `join`, `merge` or `split` and its answer does not arrive, usually because the connection failed after the step was sent, the command says that it is not known whether the environment took the step, and gives the action the step was sent under. `kr host machine` shows the record.

`--json` prints `{ "ok": ..., "environment_id": ..., "machine": { "machine_id", "revision", "change", "previous" } }` for the group and for a step, with `"machine": null` for an environment that reports none, and a step adds `action_id`. A plan prints `{ "ok": ..., "kept": ..., "into": ..., "from": ..., "steps": [ ... ], "undo": [ ... ] }`, each step with its `environment_id`, `action_id`, `state`, which is `unsent`, `sent`, `done` or `refused`, and `machine`, which is the group the environment records for a `done` step and null otherwise. A refused step adds `code` and `reason`, which is `environment`, `moved` or `given_up`. `plan --json` where no plan is kept prints `{ "ok": true, "plan": null }`.

## `kr privacy`

Privacy mode is one switch for the whole environment, and only this host turns it on or off:

```sh
kr privacy on        # stop retaining content, and clean up what this host kept
kr privacy status    # where it stands, and what is still owed
kr privacy off       # retention starts again, once the cleanup is complete
kr privacy delete <reference>   # ask the service to delete a copy that left this host
```

Turning privacy mode on records a new privacy generation before anything else happens, and then
stops, takes back and removes what the host's own services and each session hold. In a session that
includes the terminal's rows above the live screen: a scroll can no longer reach them, and rows
printed while the mode is on are not kept. The screen itself is not cleared, and its rows are given
up as they leave it. The answer says
whether that has finished. Until it has, `kr privacy on` prints what is still owed and exits with 1
and `RESOURCE_UNAVAILABLE`, as a revocation still pending does, and `kr privacy status` reports how
far it has got: work that had already left this host and has not been answered, and each session
whose worker has not yet said its own cleanup is complete. `kr privacy off` is refused while a
service of this host or a session whose worker is running or still starting owes cleanup, and says
what. A session whose worker has ended does not hold it back, because nothing resumes in its store;
its obligation stays recorded, and `kr privacy status` keeps reporting it, until the daemon has
removed what the session kept. Nothing privacy mode removed comes back when it is turned off.

Use `kr privacy status` to also show what the services that privacy mode takes through the steps
keep on this host while in privacy mode (and why; a session's worker keeps more, which the host
guide names), and what has left this host (backup archives, notifications, external messages,
possible copies on viewers' devices and this computer's entry in the account's list of computers,
which it shows as "account list", each with whether this host holds any way to ask for its
removal, and for a copy it can, the command that asks). This command does not change anything. Other devices paired with this host that are granted `host.manage`
can read the same report, but no device can enable or disable privacy mode. Other devices that are
not granted `host.manage` will see only whether the host is in privacy mode, what generation it is
at, and whether the host indicates it is changing privacy mode, as part of `host.info`. For more
information on what each step does, and what privacy mode does not affect, see
`docs/host/README.md`.

`kr privacy delete <reference>` asks the storage service to delete one backup generation that
`kr privacy status` lists as deletable. Write the reference as the status shows it, for example
`kr privacy delete 7c1e2d90-0b0e-4f6e-9d6a-1f2b3c4d5e6f generation 3`. It runs outside every
session, whose worker keeps its output and whose agent could read what it prints, and it is refused
inside one, with or without `--yes`. It prints what is asked, including that nothing restores from
the generation afterwards and that, if it was the newest, no restore works until this host makes its
next backup (which it does once privacy mode is off), and then waits for you to type `delete` at the
terminal. `--yes` skips that question and is the form for a script outside a session. The host
reads its list again and refuses a reference that is not listed as deletable. Privacy mode does not
stop the command. When the service confirms every object, the command prints that and exits with 0.
When it has not, the command exits with 1 and `RESOURCE_UNAVAILABLE`: the request is written down,
and running the same command again asks again, or this host sends it once privacy mode is off.
`--json` prints `{ "ok": ..., "deleted": ..., "report": ... }`, the report in the shape
`kr privacy status --json` prints.

`kr privacy delete` also takes a notification that `kr privacy status` lists as deletable. It asks
the push gateway to delete what it still holds for that one notification, under the authorisation
the notification was sent under, and it prints what that does in place of the backup generation's
warnings. This host writes nothing down for it. When the gateway answers, the command prints that
the gateway holds no record of the notification now and exits with 0; a notification a provider
accepted or a device holds stays where it is, the status keeps listing it, and running the command
again asks the gateway again. When the gateway does not answer, refuses the credential or refuses
the request, the command fails with `STORAGE_UNAVAILABLE` and the notification stays listed, so run
the command again later. When the gateway takes no more deletions from this host for now, it fails
with `RATE_LIMITED`. The command reads the list itself first, and a copy the list shows as not
deletable, such as a notification whose device was unpaired, is refused there, without asking the
host: the command exits with 2 and `INVALID_ARGUMENT`. The host's own `PERMISSION_DENIED` reaches
you when the flag changes between the command's read and the host's, and when the host holds no
credential or no transport to ask the gateway under, or the registration the command was admitted
under is withdrawn. `--json` prints the same document as for a backup generation.

## `kr destination`

A paired device is a place this host sends notifications because the device registered itself.
`kr destination` is how you add the others: a webhook, a Slack, Discord or Telegram chat, or an
email address. It goes through the control daemon on your own socket and nowhere else. A paired
device cannot list, make or remove a destination, whatever rights its grant carries.

```sh
kr destination list
kr destination configure ops --kind webhook --endpoint https://hooks.example.com/in/ops \
    --grant <grant-id> --idempotency-header Idempotency-Key
kr destination configure chat --kind slack --endpoint '#alerts' --grant <grant-id> \
    --credential-file ./slack-address
kr destination remove ops
```

`configure` takes the identifier you want, `--kind` (`webhook`, `slack`, `discord`, `telegram` or
`email`), `--endpoint` and `--grant`. The endpoint says where a message goes: a webhook's HTTPS
address, the name of the channel a Slack or Discord webhook posts to, a Telegram chat, or an email
recipient. It is never a credential. The grant decides what the destination is told: the sessions,
rights and history it reaches, and only while it stands, so a destination whose grant is revoked or
has run out is told nothing. `--rule-name` labels the rule and defaults to the identifier; nothing
selects a rule by its name. `--idempotency-header` is for a webhook that deduplicates by an
identifier, and the host then sends each message's identifier under that header. Without it the
host never retries a webhook after an outcome nobody knows, because the retry could be a second
message. Configuring under an identifier already in use replaces that destination, and a paired
device's identifier is refused.

Every kind but a webhook sends with a credential, and `--credential-file` names the file that holds
it: a Slack or Discord webhook address, a Telegram bot token, or for email a JSON document with
`server`, `port`, `security` (`implicit_tls` or `starttls`), `username`, `password` and
`from_address`. The command reads the file once and hands it to the daemon in the same request as
the configuration, and the daemon keeps it in its secret store together with the destination: a
configuration the daemon refuses asks nothing of the secret store and leaves the credential kept
before it as it was. If the secret store itself refuses the credential after the destination is
written, the command fails and says the destination may send nothing until you run it again. The
credential is never an argument, because the process list and the shell's history would keep
it, and the command never prints it: not in its text, in `--json`, in `list`, or in an error. A file
that holds no credential of its kind is refused with its name and what it should hold, and nothing is
configured. Every message to an external destination says that whoever can read the destination can
read the message, and `configure` says it back to you.

`remove` takes the destination away with the credential kept for it, and takes back what was queued
for it and not sent. It says how many notifications that was, how many had been sent once so that
what became of them cannot be settled, and how many attempts were under way, which finish and may
still arrive. A paired device's destination is named by the device's identifier in `list`, and
removing it ends delivery to the device without unpairing it. Removing an identifier nothing is
configured under says so and exits with 0.

`list` shows each destination this host sends to: its identifier, its kind, where it sends, the
grant it is told under, and whether it is in force. A destination whose push token the gateway
rejected is out of force until its device registers again or you remove it, and one you removed is
not listed. A webhook's address is shown without any query or fragment it carries. `--json` prints
`{ "ok": true, "destinations": [ { "destination_id", "kind", "endpoint", "idempotency_header",
"rule_name", "grant_id", "in_force", "configured_at_ms" } ] }`, with `endpoint` and
`idempotency_header` null where the destination has none. `configure --json` prints
`destination_id`, `kind`, `in_force` and `recipients_can_read`, and `remove --json` prints
`destination_id`, `found`, `revoked`, `unresolved` and `fenced`. A refusal exits with a failure and
is the daemon's own.

## `kr account`

Managed voice spends an account's balance and managed storage keeps an account's backups, so the
host signs an account in on its own, and the control daemon alone holds the sign-in:

```sh
kr account sign-in    # print the address to open in a browser, and open it
kr account sign-out   # remove the account and ask the service to end the sign-in
kr account show       # signed out, waiting for the browser, signed in, or ended
```

`kr account sign-in` asks the daemon to listen on `127.0.0.1:8765`, the loopback address the desktop
client is registered with, and prints the address to open with the port to forward for a host with
no display (`ssh -L 8765:127.0.0.1:8765 <host>`). It opens the address in the default browser where
there is one and always prints it. The command ends when the daemon is listening; the browser's page
says how the sign-in ended, and `kr account show` says it again, with how the last attempt that
ended ended. Nothing any of the commands prints is a token. When signing in, the system asks for the
scope of each service that the host presents its account to. That is, it asks for scope `voice`, if
`voice.broker_origin` is the managed account service, it asks for scope `backup.write`, if
`storage.origin` has been set, and it asks for scope `relay.lease`, if `relay.origin` is the managed
account service. If a host selects storage after having signed in already, it holds a
grant without that scope. In that case, a person needs to sign in again. The command `kr doctor`
will tell when that is needed for storage. The same holds for `voice` when the broker is selected
after a sign-in made for storage alone; then a call is refused with a message that says the sign-in
was not granted the voice scope, and `kr account show` lists the scopes it holds.
`docs/host/README.md` has the rest, and `docs/voice/README.md` what a call does with the account.

`kr account sign-out` has the daemon end a sign-in that is waiting, remove the account and ask the
service to end it. When the service cannot be told, the account is gone from this host all the
same, the command says so, and the daemon sends the revocation again at a later start that can
reach the service. It is refused while a voice call is open.

`--json` prints `{ "ok", "opened", "authorise_url", "redirect_address", "expires_at_ms" }` for
`sign-in`; when the attempt had already ended by the time the command looked, it prints the `show`
document instead. `sign-out` prints `{ "ok", "was_signed_in", "service_told" }`. `show` prints `{
"ok", "state", "service", "unavailable", "email", "scopes", "last_attempt" }`, where `state` is
`signed_out`, `waiting_for_browser`, `finishing`, `signed_in` or `ended`, and the other fields are
present only when they apply: `service` is the account service the host keeps its account for, and
`unavailable` (`no_managed_service`, `broker_is_another_service` or `not_usable`) says why it does not sign
in or present an account. A host that selects no storage service and whose broker is not the account
service refuses `sign-in` with `HOST_NOT_CONFIGURED`, shows a grant it still keeps, and signs it
out; so does a host that started over a configuration document it cannot use, and the revocation
then waits for the next start over one it can use. A host that cannot reach the account service at
all for another reason refuses both. One with a voice call open refuses both with
`RESOURCE_UNAVAILABLE`.

## `kr host paths`

`kr host paths` prints the directories this user's environment gives this installation: the runtime
directory, where a daemon keeps its sockets and locks, and the state directory. It reaches no daemon.
`--json` prints `{ "ok", "runtime_root", "state_root" }`.

## `kr organisation`

A host can opt into an organisation's policy. `docs/host/README.md` has what that means for the
host; this is about the owner's side of it.

```sh
kr organisation enrol chain.json     # pin the keys that sign an organisation's policy
kr organisation list                 # what this host holds for each organisation
kr organisation present lease.json   # present the lease signed for this host's own key
kr organisation policy policy.json   # apply the policy the organisation signed
kr organisation withdraw <id>        # leave an organisation's policy
kr organisation exclusive on         # make this host exclusively organisation-managed
kr organisation exclusive off        # end that
```

`kr organisation enrol` reads the organisation's policy-signing chain from a JSON file that a member
exported from the organisation's service. The host does not contact the service. The file must be no
bigger than a control frame, and on Unix a regular file: a link or a pipe is refused. The host
verifies the whole
chain before asking anyone. It refuses a chain that does not verify, and a host that distrusts its
clock, with nothing asked or changed. An owner device has to confirm the enrolment: `kr` says so,
says what that device is asked to trust, and asks the host again every second until the confirmation
arrives or the challenge times out after two minutes, as `kr pair invite` does. The owner device is
shown the organisation and, for its first key and the key signing now, the whole key identifier, the
revision and the moment it took over signing, and confirms exactly those. `kr` prints the same
identifiers and moments, so a person can compare them with what the organisation's administrator
reads out. If there is no owner device, `kr` refuses at once and names `kr pair invite --owner`: an
enrolment is not confirmed at the host's own terminal. With `--json`, the command returns the
organisation, the enrolment revision, the highest key revision accepted and the identifier of the
first key.

`kr organisation list` is read-only. The host serves the same report to a paired device that manages
it. For each organisation the host is enrolled in, it shows the identifier of its first key, the key
rotation is followed from, the highest key revision accepted and the enrolment revision that a grant
requiring the organisation names. It shows the revision of the policy applied for the organisation
and the adapters it allows, or that none is applied. It shows the devices bound to member accounts
of that organisation, and the lease last recorded for each. After the organisations, it shows the
adapters their policies allow together and the adapters the host admits now. The two lists are the
same once the host has put the first in force, and they differ while a change waits for a
synchronisation that holds the catalogue or for the admission revision to be written, which the
output then says. It also shows whether the host is exclusively
organisation-managed, and whether it trusts its clock. It shows each time exclusive management was
turned off. It prints the device identifier, authorisation key and key identifier that a lease for the host's
own local owner is signed for, and names each session whose worker cannot be told what that owner may do. A
member's account name is shown as the organisation signed it.

`kr organisation present` reads a membership lease from a JSON file and presents it to the host as its local owner's. The organisation signs that lease for the host's own key, which `kr organisation list` prints beside the host's device identifier. `--chain` names a file that holds the organisation's policy-signing chain, for when it has moved since the host last accepted one. On a host that is exclusively organisation-managed, the lease serves the owner until it ends, at the daemon and at each session's worker; without one, the owner reaches only the session's own tooling and what recovers or ends access. A host that is not exclusively organisation-managed refuses the lease and says so. With `--json` it returns `ok`, `organisation_id`, `account_id`, `key_revision`, `expires_at_ms` and `exclusive`.

`kr organisation policy` reads the policy an organisation signed from a JSON file that a member exported from the organisation's service, and applies it. The adapters its allowlist names are then the only ones this host admits, so `kr plugin list` says a package the list leaves out is "not among the adapters the organisation allows", and its bindings end. When more than one organisation states a list, the host admits the adapters every list names. An organisation that has rotated its key since this host last followed it needs `--chain`, which names a file that holds its policy-signing chain; without it, a policy signed under the new key is refused, and a policy signed under the old key is refused once the host has followed the new one. The command needs no confirmation, because the owner confirmed the organisation's keys when enrolling, and a policy never enlarges what the host allows without one. The host refuses a policy that is not signed under the key its chain ends with, one at or below the revision it holds, and one for an organisation it is not enrolled in; each refusal names its rule in parentheses, and the same policy again is a repeat that changes nothing and puts the list in force again. A chain that shows a lease still in force was signed after its key was succeeded is refused until that lease, which lasts at most fifteen minutes, has ended. If the catalogue is busy and the list cannot be put in force, the command fails, the host keeps the policy, and the list is put in force at the host's next admissions pass; the same command completes it sooner. `docs/host/README.md` has what the host checks, keeps and does with the list. The command prints the organisation, the revision applied, the adapters that policy allows and the adapters the organisations' policies allow together. With `--json` it returns `ok`, `organisation_id`, `organisation_policy_revision`, `adapter_allowlist` and `effective_adapter_allowlist`; a list is an array of adapter identifiers, or null where no list is stated (the policy names none, or no organisation does).

To withdraw a host from an organisation, use `kr organisation withdraw <id>`, where `<id>` is the identifier `kr organisation list` shows. This operation, being only a restriction, does not need any confirmation. It is also the way past a refused `kr host rollback` when the organisation's policy states an adapter list that the release being rolled back to would not apply; it ends every grant that requires the organisation and every lease, and a later enrolment needs an owner device again. The host refuses an organisation it is not enrolled in, and its last one while exclusive management is on. The command reports the authority revision the host is fenced at and how far each affected session's worker has got, and it fails with a pending result when a worker has not fenced it yet. With `--json` it returns the revocation result: `authority_revision`, `revoked_grants`, `revoked_grants_total` and the `barrier`.

`kr organisation exclusive on` makes the host exclusively organisation-managed, and `kr organisation exclusive off` ends that. An owner device confirms either, as it confirms an enrolment: `kr` says so, says what that device is asked to confirm, and asks the host again every second until the confirmation arrives or the challenge times out. The host refuses `on` when it is enrolled in no organisation, or when no owner device is left that could confirm for it, and it refuses `off` when exclusive management is not on, in both cases before anyone is asked. It also refuses `on` while a session worker cannot be told what the local owner may do, as a worker the host has not reached cannot; `kr close` ends that session.

When exclusive management is on and no owner device is left that could confirm for the host, the host tells `kr organisation exclusive off` that the terminal can confirm it. `kr` then asks the person to type `end` at the controlling terminal, which must be interactive and outside every KalaReach session, as for `kr host clock --establish`. The terminal confirms nothing else in that state. With `--json`, `on` and `off` return `ok`, `exclusive`, `authority_revision` and, for `on`, `barrier_workers_total`.

`kr pair invite --guest --organisation <id>` fills in the requirement from the host's enrolment in
that organisation. The host refuses a proposal that requires an organisation it is not enrolled in,
names another enrolment revision, or carries a right above what an owner of an organisation may
hold. The owner device that is asked to confirm the invitation is told that it answers to the
organisation's membership where the prompt's line has room, with the organisation and the enrolment
revision or without them. A line with no room says nothing of it, and the companion always lists
both in full.

The requirement covers what the guest asks for under its pairing, such as accepting an offered
session. A share is personal, and answers to a lease only on an exclusively organisation-managed
host.

## `kr host repair-grants`

A grants row that this build cannot read gives no authority, and the owner's revocation of a device
marks each such row revoked. This command removes them while the host is stopped. `kr doctor` names
the damage in its `grants-readable` check, by each row's place and what is wrong with it.

```sh
kr host repair-grants                          # lists the rows and the live grants it would withdraw; changes nothing
kr host repair-grants --apply                  # copies the registry, removes the rows, withdraws the grants below them
kr host repair-grants --json                   # writes one document for the run in place of the lines
kr host repair-grants --undo <copy>            # lists what putting the copy back would make live; changes nothing
kr host repair-grants --undo <copy> --apply    # puts the copy back
```

It works on the environment's own files, so it runs only while the control daemon is stopped: it
holds the environment's lock, and is refused while the daemon, an update, an import or another
repair holds it. It reads the registry as it is and never migrates it: a registry of another schema
version, or with a grants table of another shape, is refused and left as it was.

`--apply` first writes a copy of the registry in a new private folder beside it, and makes the copy
durable before it changes the registry. It then removes every row that cannot be read, revokes every
live grant that traces to no root (each hangs below a row that cannot be read or is missing, or its
chain of parents forms a loop), cancels the open invitations of the rows it removes, and writes one
fence debt, which the host pays when it starts. It never re-keys a row, rewrites a record or widens
a grant. The copy stays until the person removes it.

With `--json`, each run writes one document that states what its lines state. A preview, or a run
with nothing to repair, holds `ok`, `applied`, `nothing_to_repair`, `unreadable_rows` (each with
`place`, `cause` and `key`, which is null when the key is not a grant identifier) and
`grants_to_withdraw`. A repair that changes the registry holds `copy`, `folder`, `removed_rows`,
`withdrawn_grants` and `fence_owed` in place of those two lists. `--undo` holds `grants_live_again`,
and `--undo --apply` holds `ok` and `applied`. A refusal is the usual failure document.

`--undo <copy> --apply` puts the copy back as the registry. Everything written to the registry after
the copy was made is lost. It is refused when the copy cannot be read as a registry of this build,
when the host has run since the copy was made, when the copy was not made from this environment's
registry, when the registry's write-ahead log cannot be taken in, when a file from an earlier undo
stands in the way, and when the registry cannot be replaced. If the registry was replaced and its
folder could not be synced to disk, the command says so and fails: the registry is the copy, and the
earlier registry may come back if the computer stops before the disk writes the folder.

## `kr host import-journals`

The worker creates each new journal with the current schema. Once no worker can still own a
session, the daemon’s archive can migrate its existing journal under the session’s recovery
lock. A read of a closed session migrates nothing while a worker may still own the journal. This
happens only from the oldest version this build's migrations cover.
A journal older than that is refused wherever it is opened, and the refusal names
this command. It imports every such journal in this installation's environment once, forward only,
each in one transaction, and leaves every other journal alone:

```sh
kr host import-journals           # one line per journal: imported, left alone, or not imported and why
kr host import-journals --json    # { "ok": ..., "journals": [ { "session_id", "outcome", ... } ] }
```

It works on the environment's own files, so it runs only while the control daemon is stopped: it
takes the environment's singleton lock first, which a running daemon holds, and is refused while the
daemon or another import holds it. A worker can outlive its daemon, so a journal is not opened while
anything this host can read says its worker may still be there, or while what would say so cannot be
read: the environment's registry is read as it is, never brought forward, repaired or written, so an
environment whose registry is missing, is a link, is at another schema version, has lost the table
its workers or its closures are read from, or still holds writes in its write-ahead log imports
nothing. A session whose closure lists a worker that never had its end confirmed is imported only
when the kernel says that the process its launch ran has ended. The registry's reservation for the
session records that process. If the kernel does not say so, or the reservation is missing or cannot
be read, the journal is left as it was. Start this build's daemon once and stop it again to bring
an older registry, or one whose log holds writes, up to date. What is left of a
worker whose end is confirmed is removed first, its endpoint before its descriptor, and a journal is
not opened while any of it is still there. A journal the importer cannot read is refused by name and
left exactly as it was, and the command then exits with a failure.

## `kr host install`, `kr host update` and `kr host versions`

A host installed with `kr host install` keeps its releases side by side in a store of this user's
own, and `kr host update` moves it to a newer one without touching a live session:

```sh
kalareach-<target>-<release>/bin/kr host install   # run as the unpacked release's own kr
kr host update --archive kalareach-<target>-<release>.tar.gz
kr host update --archive <archive> --check          # checks, and changes nothing
kr host update                                      # reads the update channel
kr host update --policy automatic --source <address>
kr host update --policy manual
kr host versions
```

On Windows the archive is a `.zip`, `kr host update --archive kalareach-<target>-<release>.zip`, the
store is `%LOCALAPPDATA%\KalaReach\host` on an NTFS volume, and each control daemon is started again
by the environment's scheduled task (`kr host startup --set standalone` registers it); see
`docs/host/updates.md`, "Windows".

Only the current release's `kr` updates the host, and a `kr` of another release, or one outside a
store, says so and exits with 3. An update checks the release, hands each control daemon over,
switches the store's `current` in one step, and starts each daemon again from the new release; every
live session goes on running the release it started from. When a live session runs at a
compatibility level the new release's daemon does not speak, or anything else holds the update, it
waits, starts again whatever it stopped, and exits with 9, naming what holds it:

```text
kr: the update to 0.3.0+9f1c2b3a4d5e waits: session 7 runs kr-worker/0.2.0+4254aa6e62e5 with protocol 0.45.0, which the control daemon of 0.3.0+9f1c2b3a4d5e does not speak; run kr host update again once that has changed
```

A control daemon the update stopped that does not start again, from either release, makes it exit
with 1 and name the daemon; the update stays recorded. If the update did not switch and went on
past no earlier failed one, the next run starts the daemon from the release still current.
Otherwise `kr host update --archive` of the release now current starts it, and any other run asks
whether it answers.

Without `--archive`, `kr host update` reads the update channel that `updates.source` of the default
environment's configuration document names, and takes the newest release it signs for this system
with the checks an archive gets, and the checks of the channel's signed metadata besides. With
`--check` it reads and checks and installs nothing. A channel that cannot be reached, or whose
metadata has expired, is a failure of the command that a person runs, and exits with 1.
`kr host update --policy automatic --source <address>` writes `updates.policy` and `updates.source`;
it asks for a terminal outside every session and a typed word, refuses on a host whose releases a
package manager installed and on Windows, and installs no timer. `--policy manual` takes the
section out and asks for neither.

`kr host update --automatic` is the automatic form of the update, for a scheduler of the owner's
own to run: this release installs no timer and no scheduler. It reads the document first and does
nothing, with exit 0 and the reason said, unless the policy is `automatic`; a manual policy ends
the run that way on every host, a Windows host and one whose releases a package manager installed
among them. A `kr` that a package manager put on the search path runs it as the `kr` of the release
that is current, without admitting its own release first. It then takes only a release that
carries the root this host holds, lists every public major the current release lists, and is above
the release this host rolled back from. Exit 0: switched, already current, the policy is manual,
another update is running, this `kr` is not the current release's, the update waits (it exits 9
when a person runs it), the channel could not be reached, its metadata has expired or this host's
clock is behind the last read of it. Exit 1: a release the guard refuses, a release that is not
what the channel signed or not the one its entry lists, metadata the held root did not sign, that
is older than before or that is longer than allowed, a channel whose root has moved on, a proxy
that asks for a login, a disk with no room for the release, a release over 2 GiB, a record of the
channel or a manifest of the release rolled back from that cannot be read, a document that cannot
be used (`kr doctor` shows why), and, where the policy is `automatic`, a Windows host or one whose
releases a package manager installed. A failure that the update has an exit of its own for keeps
it: 2 and 3. Each run appends one line to `automatic-update.log` in the store. See
`docs/host/updates.md`, "Updating from a channel".

An environment whose daemon has not run since an earlier schema step does not stop an update: the
update brings its registry forward before it classes it, and says so. An environment that is no
longer present, such as one whose container has been removed, is named by its recorded roots and
skipped. See `docs/host/updates.md` for details.

`kr host rollback [--to <release>]` goes back to an older release which is still available in the store. By default it rolls back to the release that the host was running on before the most recent time that the host switched to a new release. Alternatively the `--to` option can be used to select a specific release to roll back to. In the case where an update has been performed but the control daemon of the new release failed to start, the rollback target will be the release that the update was performed from. After a chain of such updates, it is the release the first of them was performed from, or, when that is the release now current, the one the last of them was performed from. The roll-back process will hand each control daemon over as for an update. It does not move an existing session, and it exits with status 9, without switching, when a session runs a worker at a compatibility level the rolled-back release's control daemon does not speak. Prior to rolling back, all stores mentioned in the release being rolled back to are checked to see if they are available in a version that can be read by that release. If they are not, then no attempt is made to switch to the new release or to bring any stores forward, and the command will exit with exit status 1 having reported which stores could not be read by the release being rolled back to. The same exit follows when an organisation's policy states an adapter list and the release being rolled back to has no store for it, because that release would admit every adapter: the report names the organisation, and `kr organisation withdraw <id>` for each one, after `kr organisation exclusive off` on a host that is exclusively organisation-managed, is the way through. A policy that states no list does not stop a rollback. When the release being rolled back to reads the transfers journal below schema version 6, the rollback first brings each environment's journal that is at version 6 back to version 5, keeps the binding revisions of its drafts in `draft-revisions.sqlite3` beside it, and names each journal in its output. A refusal that follows leaves those journals at version 5 and says which ones it had brought back. See `docs/host/updates.md` for the rules that are used.

With `--json`, `kr host update` returns JSON with the keys `source`, `target`, `checked_only`
(whether it only checked), `skipped` (only when `--automatic` did nothing, with exit 0: the reason), `restarted` (the environments whose daemons it started again), `carried`
(the registries it brought forward, each a map with the keys `environment`, `from` and `to`, where
`from` is the schema the registry was at and `to` the schema the migration brought it to), `not_reached` (the
recorded environments it could not reach, each a map with the keys `runtime_root`, `state_root` and
`reason`) and `removed` (the releases it removed) and `not_removed` (what it could not remove for a reason no running
program gave, each a map with the keys `release`, which is null when the failure is not one release's (what an earlier removal left in the store's trash, the failure to read which releases exist or which one is current, which keeps the update from removing any, or the directory the update unpacked the archive into), and `reason`)
`brought_back` (the transfers journals a rollback brought back, each a map with the keys `environment`, `from` and `to`, the schema versions the journal was at and was brought to; empty for an update), `draft_limit` (whether the release a rollback went to records a prompt that names a draft under the binding revision in force at the prompt, not the one the draft was written under, so that the rollback ended no draft; false for an update)
and `rolled_back` (whether it went back to an older release, which is what
`kr host rollback` returns). `kr host versions` returns `releases`, one object per
release, with the keys `release`, `sequence`, and whether it is `current`, `previous`, `staged` or
`held` by a running program; `policy` (`automatic` or `manual`, and null when the configuration
document cannot be used); `source` (the update channel's address, or null); and `unsettled` (null,
or a map with the keys `source` and `target` of an update that stopped part way and that the next
update settles first). `docs/host/updates.md` has the store, how a release is checked, the
handover and what happens when an update stops part way.

## `--json` shapes

`kr list --json` returns `{ "sessions": [ ... ] }`; `kr new --json` and `kr status --json` return one
session object:

```json
{
  "session_id": "d6d64b2b-f6f1-4617-a07a-bb89a08cd3fd",
  "display_number": 1,
  "environment_id": "70a528be-be60-4cfb-870e-e3d3ba30344d",
  "state": "live",
  "shell_mode": "native_compat",
  "shell": "/bin/zsh",
  "cwd": "/home/example",
  "dimensions": { "columns": 120, "rows": 40 },
  "attachments": 1,
  "application": null,
  "worker_profile": "headless_user",
  "desktop": { "desktop_session_id": null, "login_generation": null },
  "created_at_ms": 1789484611722,
  "closure": null
}
```

`kr wait --json` returns the document of five members that the `kr wait` section describes.

`application` is the name of the program in the session's foreground, as the session's worker reports
it, and `null` at a shell prompt, for a closed session and for a session whose worker does not report
one. In the lines `kr list` and `kr status` print it is the column after the attachment count, with a
dash where there is none.

A session in a desktop context names the desktop it is bound to, and `kr status --json` adds what
the host's sleep setting is doing:

```json
{
  "worker_profile": "desktop_bound",
  "desktop": {
    "desktop_session_id": "macos_security_session:uid=501:session=100019:generation=1788258227274902:boot=3239...",
    "login_generation": 1788258227274902
  },
  "power": { "setting": "off", "active": false, "description": "sleep policy unchanged (off)" }
}
```

`kr status --json` also carries `terminal_attachments`: each terminal attachment of the session as
its worker reports it, with how it is presented and why. `presentation` is `direct` or `viewport`,
and `presentation_reason` is null for a direct attachment, which needs no reason, and for a
viewport whose worker was built before reasons existed. It is null as a whole for a session read
from the control daemon, which has no live worker to ask; when the worker answered the session read
and not the question about its attachments, within 10 seconds of being asked,
`terminal_attachments_unread` says why.

```json
{
  "terminal_attachments": [
    {
      "attachment_id": "0f8e2a64-9b1d-4c3e-8a57-2b6d9e1f4c70",
      "presentation": "viewport",
      "presentation_reason": "size_mismatch",
      "dimensions": { "columns": 100, "rows": 30 },
      "terminal_profile_id": "xterm-256color"
    }
  ]
}
```

The text form prints one line per terminal attachment, and a viewport's line names its reason and
what it means:

```text
attachment 0f8e2a64-9b1d-4c3e-8a57-2b6d9e1f4c70: viewport (size_mismatch): its size is not the session's
```

The reason is the first of these that holds, in this order:

| Reason | What keeps the attachment off the live stream |
| --- | --- |
| `no_terminal_profile` | its client declared no terminal profile, as `--no-probe` does |
| `unqualified_terminal_profile` | the profile its client declared is not one this build has qualified |
| `size_mismatch` | its size is not the session's |
| `history_window` | its window is above the live screen |
| `stream_not_carryable` | the session's output is no longer something a terminal can be handed as it is |
| `restoration_incomplete` | the screen it was last given could not carry everything the application addresses, such as a pending wrap |
| `awaiting_parser_boundary` | forwarding waits for the session's output to reach the end of a sequence |

The first three last as long as the attachment stays as it is, the window until the person
returns to the live screen, and the others pass by themselves.

An attachment kept off the stream by `restoration_incomplete` is handed it again, unless another
reason in the list holds, when the session's output goes quiet on a screen a restoration can carry,
for example once the line that wrapped has been cleared, when the session's size changes to one that
screen can be carried at, or when a window report comes from a terminal whose window changed or that
the session has told to begin again, and the screen it is then drawn can be carried. A client
attached under a grant is never drawn the buffer that is not showing, so it never has such a
screen: its restoration stays incomplete, and its attach says `restoration_incomplete` unless an
earlier reason in the list above holds.

`kr status` also asks the session's worker whether a launch could be made at the session's root
editor now, and prints one line for the answer:

```text
launch surface: verified at prompt 12 (buffer 3, directory 5); input held elsewhere; offers claude, gemini, qodercli
launch surface: not verified (no_fence); input free; offers claude, gemini, qodercli
```

A verified editor is named by the prompt generation, the buffer revision and the working-directory
revision the worker holds for it. One that is not verified is named by the first reason that holds,
in the protocol's words (`LaunchUnverified` in the protocol reference). `kr status` holds no
attachment, so it never reads the input as held here: it is `held elsewhere` when another
connection's attachment holds the session's input and `free` when none does. The offers are the
commands the host has an admitted package for, in the order of the command; nothing says the
program is installed.

`kr status --json` carries the worker's answer as `launch_surface`, with `session_id`, `editor`,
`input`, `shell` and `offers` as the worker wrote them. Like `terminal_attachments`, it is null for
a session read from the control daemon. When the worker answered the session read and not this
question within 10 seconds of being asked, `launch_surface_unread` says why, and the text form says
the launch surface was not read from the session's worker. The question is asked only of a worker at this `kr`'s
compatibility level. `kr status` refuses a worker at another level of its own public major before it
asks anything. A worker of another public major refuses the hello, so `kr status` reads the session
from the control daemon and this member is null.

```json
{
  "launch_surface": {
    "session_id": "6f1c1d0e-2b0a-4a5e-9d0f-3d1f7a2b8c44",
    "editor": {
      "state": "verified",
      "prompt_generation": "12",
      "buffer_revision": "3",
      "cwd_revision": "5"
    },
    "input": "held_elsewhere",
    "shell": "zsh",
    "offers": [
      {
        "plugin_id": "kalareach/claude-code",
        "label": "Claude Code",
        "command": { "arguments": ["claude"] }
      }
    ]
  }
}
```

A closed session carries its record instead of a null: whose it is, how it closed, the owned
processes the closure terminated and anything that survived it.

```json
{
  "session_id": "d6d64b2b-f6f1-4617-a07a-bb89a08cd3fd",
  "session_epoch": "1",
  "terminated": [
    {
      "pid": 48213,
      "start": { "pid": "48213", "source": "macos_proc_bsd_info", "start_value": "1789484600112233" },
      "name": "zsh",
      "forced": false
    }
  ],
  "surviving": [],
  "reason": "close_requested",
  "exit_code": null,
  "signal": null,
  "ownership_coverage": "incomplete",
  "durability": "durable",
  "closed_at_ms": 1789484611722
}
```

A record that was held to a size limit lists some of its entries and counts the rest. Its
`terminated` and `surviving` then list only the entries the record names, and the document gains
one text member, `not_listed`, that says how many of the ended processes and how many of the other
entries are not listed. The member is absent when the record counts nothing.

`kr new --json` adds four members to the session object. `presentation` is `attach`, `terminal` or
`invisible`. `presentation_error` says why the session could not be shown that way, and is null
when it was. `execution_context_chosen` says whether `--desktop` or `--headless` was given. `outcome`
is the line the attachment of this terminal ended with, and null when there was no attachment. When
that attachment ended with the session's closure, `state` is `closed` and `closure` is the record,
so the document describes the session as the command leaves it.

`kr attach --json` returns how the attachment ended, with the record when the session closed:

```json
{
  "ok": true,
  "session_id": "d6d64b2b-f6f1-4617-a07a-bb89a08cd3fd",
  "outcome": "the session closed: its shell exited with status 0",
  "closure": {
    "reason": "root_exit",
    "exit_code": 0,
    "signal": null,
    "ownership_coverage": "incomplete",
    "durability": "durable",
    "closed_at_ms": 1789484611722
  }
}
```

`ok` is false whenever the exit status is not 0. `closure` is null unless the attachment ended with
a record it could read.

`kr doctor --json` returns
`{ "host": { ... }, "doctor": { ... }, "environment": { ... } }`, and exits non-zero when a check
did not pass. The host object carries `default_worker_profile` and the same `power` object. The
environment object is what `environment.capabilities` answers: the desktop and one record per
capability, the profile new sessions get, what a logout does to each profile on this platform, and
the power state. Each capability record carries the facility it is about and that facility's
identity, which is what to compare after installing a new version of a tool. In text form those become a line for the desktop, a line per profile and the same
inhibition line.

`kr host power --json` returns `{ "ok": true, "environment_id": "...", "setting_declared": false,
"power": { ... } }`. `setting_declared` is true where the host's configuration declares a power
setting, `off` included, and false where the setting is the default: `power.setting` reads `off`
for both. It is `null` where the configuration cannot be read (a file this user cannot use, a
document that is not valid, or a version this build does not know): the setting may then be any
value, and `kr setup` leaves it as it is. The power object holds the setting, whether an assertion is held, its reason, the facility holding it,
the power source, the counts behind the decision, and either the holder or the reason nothing is
held, each as its class and its length.

`kr host startup --json` returns what is chosen and where it was chosen. `controller` is
`standalone` or null, `source` is `host_configuration` or `default`, `document_state` is the
document's condition as `kr doctor` names it, and `revision` is the document's revision as text:

```json
{
  "ok": true,
  "environment_id": "70a528be-be60-4cfb-870e-e3d3ba30344d",
  "startup": {
    "controller": "standalone",
    "source": "host_configuration",
    "document": "/home/example/.config/kalareach/environments/70a528be/config.json",
    "document_state": "loaded",
    "revision": "4"
  }
}
```

On Windows `startup` carries a `task` object: `name`, `ownership` (`own`, `absent`, `foreign` or
`unknown`), `valid`, `differences` in kr's own words, `program_present`, `session` and whether it is
`interactive`, `last_result` (`not_run`, `running` or the code in hexadecimal) and
`ends_at_sign_out`. A command that changed the choice adds `task_change`, whose `change` is
`registered`, `repaired`, `removed` or `unchanged`, and whose `left` says whether `--clear` left a task
under the name.

`kr pair invite --json` returns the invitation:

```json
{
  "ok": true,
  "invitation_id": "0b8a1c3e-4d5f-4a6b-8c7d-9e0f1a2b3c4d",
  "expires_at_ms": 1789484911722,
  "mode": "code",
  "code": "4XkP-Qm7-Zr2",
  "rendezvous_origin": "https://reach.kala.to",
  "qr_text": "..."
}
```

A direct invitation has `"mode": "direct"` and no `code` or `rendezvous_origin`. `kr pair status
--json` and `kr pair cancel --json` return the host's status of the invitation, with `ok` and
`invitation_id` beside it; the issuing owner also gets `owner`, what it may approve:

```json
{
  "ok": true,
  "invitation_id": "0b8a1c3e-4d5f-4a6b-8c7d-9e0f1a2b3c4d",
  "status": { "open": { "remaining_confirmations": 5, "expires_at_ms": 1789484911722 } },
  "owner": { "mode": "code", "grant_kind": "personal_owner", "remaining_confirmations": 5, "...": "..." }
}
```

`kr pair confirm --json` returns `ok`, `invitation_id`, `device_id`, `grant_id`, `device_name` and
`platform`.

`kr organisation enrol --json` returns `ok`, `organisation_id`, `enrolment_revision`,
`accepted_head` and `root_key_id`, the identifier of the organisation's first key in hexadecimal.
`kr organisation list --json` returns `ok`, `exclusive`, `clock_trusted`, `effective_adapter_allowlist`
(the adapters the organisations' policies allow together, as an array of identifiers, or null while
no organisation states a list), `adapter_allowlist_in_force` (the adapters the catalogue admits
under now, in the same form), `host_device` (with `device_id`, `authorisation_key` and
`authorisation_key_id`), `workers_without_local_enforcement`, `enrolments` and `exclusive_events`.
Each enrolment has `organisation_id`, `root_key_id`, `anchor_revision`, `anchor_key_id`,
`accepted_head`, `enrolment_revision`, `organisation_policy_revision` (null while no policy is
applied), `adapter_allowlist` (an array of adapter identifiers, or null) and `members`; a member has `device_id`,
`account_id`, `device_key_id`, `bound_at_ms` and, when the host recorded one, `lease` with
`issued_at_ms` and `expires_at_ms`. Each event has `sequence`, `at_ms`, `channel` and
`organisation_ids`.

`kr project`, `kr workspace`, `kr changeset`, `kr diff`, `kr device` and `kr plugin` print the
host's answer in the shape it sent it, with `ok` beside it: each value of the protocol's own
vocabulary, each identifier and each number as the protocol encodes it; what the command was asked
for, such as a repository's path, a change's paths or a device's name, as it arrived, and a
location as its scheme, host, port and path, never a user name, a password, a query or a fragment;
a Git revision or a file mode only when it is one; and any other text the host wrote as its class
and its length. `kr project list --json` is
`{ "ok": true, "projects": [ ... ] }`, and `kr workspace create --json` carries `workspace`, which
is null for a preview, beside `preview` and `unapplied`. Identifiers are strings, and so are 64-bit
counts, which the host writes as decimal text.
