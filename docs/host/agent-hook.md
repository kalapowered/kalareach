# `kr agent hook`

`kr agent hook <claude-code|codex>` is the command that an agent runs from its hooks. The agent
gives it one event on standard input. The command tells the worker of the session it runs in one
small fact: this agent works, waits for something, or has ended a turn. It writes `{}` and a
newline and exits with status 0.

It carries no decision. `{}` is what an agent reads as "no opinion", so the command never allows,
denies or holds a tool call.

The command's contract holds for the plain line alone: the program's path, then `agent`, `hook` and
the hook's own options, which is the one form that the host's installer writes. On the plain line
the command ends within half a second of its first line, and at 0.6 seconds at the latest on every
path, writes nothing to standard error and exits 0, and it writes `{}` and a newline at most once,
and not always. That holds for a refused call, a worker that is gone or does not answer, input that
cannot be read, an event it does not know, a missing or unknown agent name, a release that is being
removed, an output that nobody reads or that is closed, and a fault of the command itself.

The answer is whole on a pipe, which is what an agent gives a hook: its three bytes go in one write,
and a pipe takes such a write whole or not at all. On another kind of output, a file or a terminal
for instance, a write can be cut, and the agent then reads less than `{}`. On a Unix system the
command writes only where the output has room at the moment of a poll that waits for no time. Three
ways end with status 0 and no answer. The first is that the thread that took the answer is held
past the grace of 0.1 seconds after the deadline. The second is an output with no room at the moment
of the poll: a pipe that is full then, also one that a slow reader would have drained a moment
later, or one whose reading end is closed. The third is an output that the system cannot ask about,
the null device on macOS, where nothing is written because nobody reads. Where the thread that
bounds the command cannot be started, nothing would bound a write: the command then writes nothing
and exits 0. Off Unix the thread of the deadline writes nothing, so a writer that is late there
still gives status 0 and no answer, and the installer writes no hook element there. An empty output
with status 0 is a hook with no opinion for both agents of the table below, by each agent's own hook
documentation; no live run drove it.

A line that reaches the parser first can do more than the plain line promises: it can wait at the
release hold, admit a package manager's copy and hand over to it, end with status 2 on a bad agent
name, which Claude Code reads as an answer that blocks, and lose the answer at a full output. "How
it ends" says which steps those are.

One line is a person's question and not an agent's call: a line with `--help` or `-h` after `hook`
(before a literal `--`) goes to the command parser, which prints the usage and exits 0.

## When it does anything

- Without a `KR_SESSION` that parses, it writes `{}` and exits before it opens a file, reads input
  or builds anything. This is all that a call does where no session runs. `KR_ATTACHMENT` alone
  names no worker.
- With one, it takes its release's hold, reads the event, finds the worker, makes one connection
  and sends one call. It never searches for a session: a variable that names no worker sends
  nothing.
- It reads at most 4 MiB of input and waits at most 400 ms for it, inside the half second. A larger
  or later input sends nothing.

Only a `KR_SESSION` that parses selects a worker. Any process of the account can name a session, so
the command's choice is a hint and nothing more: the worker decides from the operating system
whether the caller is inside the session and close to the agent, and it refuses a caller that is
not. What the command sends is never proof that a prompt exists and never an approval.

## What it opens, what it sends

On the plain line the command is taken over by its own entry before `kr` parses its arguments, so
nothing that can wait, read or refuse stands in front of it. Inside a session it opens its release's manifest and
takes the hold on it first, in a form that never waits: a manifest that another program holds, a
release that is being removed or replaced, a copy of `kr` in a package manager's prefix and any
error in this give the answer `{}` and nothing else. A copy in a package manager's prefix never
sends, admitted or not, so a hook's line must name the path of the store's own `kr`, which the
installer writes. The command admits nothing, recovers nothing and writes nothing, and it never
shows the notice of a newer release.

Inside a session the worker receives, in this order:

1. The hello of a client: the client's kind and its build.
2. The worker's check, in which the worker proves that it is the one the session's descriptor
   names. The descriptor is read from the session's own directories and made nowhere.
3. One call, `agent.signal.set`, with the session's id, the agent's kind, the state, `source`, and,
   for a wait, `key`. Nothing else: no tool name, no command, no message, no folder.

| State | Meaning |
| --- | --- |
| `working` | A turn is running. |
| `blocked` | The agent waits. Carries a `key`. |
| `clear` | One wait ended. Carries the `key` of that wait. |
| `done` | The turn ended. |
| `idle` | The turn ended with nothing to review: an interrupt, a failed stop, or the end of the agent's session. |

## The digests

Both are SHA-256 over length-prefixed fields, and neither has a secret.

- `source` covers the agent's kind and the agent's own conversation identity. It is on every call.
- `key` covers the agent's kind, the kind of wait, and, for a tool call, the tool's name and the
  tool's input, with the object's members in the order of their names and without the input's
  `description` member. For an elicitation it covers the name of the server that asks, and nothing
  else.

A conversation identity is random, so `source` cannot be found again from a list of likely values.
A `key` can: a likely tool name with a known or empty input, or a server's name, is a short list.
For that reason the key stays in the worker's memory and goes nowhere else, and a later part that
stores a key or sends it on must key it first.

A key never covers an identity of the call. A live run of both agents showed that the request of a
permission carries none (the events around the tool do), so the request and the end of a call share
only what both carry: the name and the input. Claude Code gives the input's `description` at the
request and at the end. Codex gives it at the request and not at the end, so the key leaves that
member out for both agents.

Three limits stay, and each is the cost of a key made of what both events carry:

- An identical call that did not wait can clear a wait early: its end has the key of a wait that
  is still open. The host counts the waits of each key, and two identical waits take two clears.
- A call whose input changed between its request and its end leaves its wait open until the turn's
  end. `Stop` or an interrupt clears every wait of the conversation.
- Two calls that differ only in the input's `description` have one key. The host counts them in the
  same way.

## The events

One table in the command maps each event to a state. An event that the table does not name sends
nothing, with no lookup and no connection. A row that no live run of the agent drove stands on the
agent's documentation and is marked.

| Agent | Event | State | Live run |
| --- | --- | --- | --- |
| Claude Code | `UserPromptSubmit` | `working` | seen |
| Claude Code | `PermissionRequest` | `blocked` | seen, in the ask mode only |
| Claude Code | `PostToolUse` | `clear` | seen |
| Claude Code | `PostToolUseFailure` | `clear` | not driven |
| Claude Code | `PermissionDenied` | `clear` | not driven |
| Claude Code | `Elicitation` | `blocked` | not driven |
| Claude Code | `ElicitationResult` | `clear` | not driven |
| Claude Code | `Stop` | `done` | seen |
| Claude Code | `StopFailure` | `idle` | not driven |
| Claude Code | `Interrupt` | `idle` | seen |
| Claude Code | `SessionEnd` | `idle` | seen |
| Claude Code | `Notification`, every kind | nothing | seen |
| Codex | `UserPromptSubmit` | `working` | seen |
| Codex | `PermissionRequest` | `blocked` | seen, after the person trusts the hooks |
| Codex | `PostToolUse` | `clear` | seen |
| Codex | `Stop` | `done` | seen |
| Codex | `Interrupt` | `idle` | seen |
| Codex | `SessionEnd` | `idle` | never came |

A dismissed permission dialog sends one event, the interrupt, and no event for the tool: only a
turn-level event clears it. In its default mode Claude Code runs what it judges low-risk with no
dialog and no `PermissionRequest`, so the only push of a turn there comes at its end.

A permission request sets a wait and a notice never does: a notice arrives after a pause, and a
signal that clears waits cannot depend on one that may not come while a dialog is open. The start of
a session and the event before a tool call send nothing.

The end of a conversation's record is the worker's own: it follows the agent's program leaving the
foreground or ending. The command removes nothing, and the session's end only says `idle`.

The command reads the agent's JSON leniently: a member it does not know is ignored, and a member of
another type than the one it expects counts as absent.

## How it ends

One deadline of half a second, counted from the command's first line, covers the release hold, the
input, the lookup of the worker, the connection and the call. Three threads share the end, and the
thread that started the command only waits for them. The thread of the deadline sleeps and then
ends the process, so a read or a lock that blocks cannot hold it. The writer thread writes `{}` and
a newline through its own copy of the output's descriptor, never through the shared one's flags,
and ignores a failure: a closed output is not an error, and an output that nobody reads costs the
answer and not the deadline. Each of the two takes the right to write the answer first, and the one
that takes it writes it, so the answer is written at most once. When the writer is late, so that
the deadline comes before it has taken the answer, the thread of the deadline writes the answer
itself. The thread that did not take the answer has the other one behind it: it waits until 0.1
seconds after the deadline, counted from the one deadline, and then ends the process with status 0.
So a write that waits (another writer took the room after the poll, or a file on storage that
waits) holds the command no longer than 0.6 seconds from its first line, and the command ends then
on every path. The answer of a thread that took it and is held past that end is lost. On a system
that is not a Unix one the thread of the deadline writes nothing and ends the process at the
deadline. The thread of the deadline is started after the writer and only when the writer started,
so it writes only with a writer behind its write. The thread that does the work is a new thread
that no runtime drives, so the command can start its own runtime there on every path, including a
line that reaches the parser, which runs inside the command's runtime. The work runs under a
boundary that turns a panic into the same answer.

The deadline holds for the plain line alone. A line that puts a word before `agent hook`, such as
the option `--json`, reaches the parser first, and the steps that every command takes before its own
run are not under the deadline there: the release hold waits for a release that another program
holds, for at most 30 seconds; a copy in a package manager's prefix is admitted, and the command
hands over to it; a bad agent name ends with status 2, which Claude Code reads as an answer that
blocks; and a full output loses the answer. The deadline counts from the command's own start. The
plain line, the program's path and `agent hook` with the agent's name, takes the early entry and has
none of those steps. When the thread of the deadline or the writer cannot be started, the command
writes nothing and exits 0. On a parsed line the security library is already started, and the
command does not start it a second time.

## What a call costs

Observed by the case `the_cost_of_a_call`, which times the command from the start of its process to
its end, over 20 runs each, in a debug build on Ubuntu 26.04 with an AMD EPYC 7502P processor
(median, then largest):

| A call | Median | Largest |
| --- | --- | --- |
| with no session variable | 6.8 ms | 8 ms |
| in a session whose worker refuses the call | 27.4 ms | 52 ms |
| in a session whose worker never answers | 488.1 ms | 493 ms |

These are observations of one method on one system, not a promise for another. With no session
variable the command ends before it opens a file. In the last row the command writes its answer 20
ms before the deadline of half a second, which is why the median is a little under it.
