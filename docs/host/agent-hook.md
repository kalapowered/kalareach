# `kr agent hook`

`kr agent hook <claude-code|codex>` is the command that an agent runs from its hooks. The agent
gives it one event on standard input. The command tells the worker of the session it runs in one
small fact: this agent works, waits for something, or has ended a turn. It prints `{}` and exits
with status 0.

It carries no decision. `{}` is what an agent reads as "no opinion", so the command never allows,
denies or holds a tool call, and an agent that runs it is never slowed or stopped by it. Whatever
goes wrong, the command prints `{}` and exits 0: a refused call, a worker that is gone or does not
answer, input that cannot be read, an event it does not know. It writes no file, logs nothing and
starts no process.

## When it does anything

- With neither `KR_SESSION` nor `KR_ATTACHMENT` set, it prints `{}` and exits. It reads no input,
  opens no file and makes no connection.
- With `KR_SESSION` set, it reads the descriptor that the session published, makes one connection
  to that session's worker and sends one call, `agent.signal.set`. The connection and the call
  share a bound of half a second. It never searches for a session: a variable that names no
  worker, or only `KR_ATTACHMENT`, sends nothing.
- It reads at most 4 MiB of input, and waits at most 400 ms for it. A larger or later input sends
  nothing.

The worker decides from the operating system whether the caller is inside the session and close
to the agent. What the command sends is a hint. It is never proof that a prompt exists and never an
approval.

## What it sends

The call carries the session, the agent's kind, a state and two digests, and nothing the agent
wrote: no tool name, no command, no message, no folder.

| State | Meaning |
| --- | --- |
| `working` | A turn is running. |
| `blocked` | The agent waits. Carries a `key`. |
| `clear` | One wait ended. Carries the `key` of that wait. |
| `done` | The turn ended. |
| `idle` | The agent shows its idle prompt, or the conversation ended. |

`source` is a digest of the agent's own conversation identity, sent on every call. `key` is a digest
of the tool's name and the tool's input, or of an elicitation's own identity, so that a wait and its
end give the same key. Two identical calls in flight give the same key, and the worker counts them.
The host keeps the digests and nothing of what they cover.

## The events

One table in the command maps each event to a state. An event that the table does not name changes
nothing.

| Agent | Event | State |
| --- | --- | --- |
| Claude Code | `PermissionRequest` | `blocked` |
| Claude Code | `PermissionDenied` | `clear` |
| Claude Code | `PostToolUse` | `clear` |
| Claude Code | `PostToolUseFailure` | `clear`; `idle` when the agent says an interrupt caused it |
| Claude Code | `Elicitation` | `blocked` |
| Claude Code | `ElicitationResult` | `clear` |
| Claude Code | `UserPromptSubmit` | `working` |
| Claude Code | `Stop` | `done` |
| Claude Code | `StopFailure` | `idle` |
| Claude Code | `Notification` of kind `idle_prompt` | `idle` |
| Claude Code | `Notification` of kind `permission_prompt` | nothing |
| Claude Code | `SessionEnd` | `idle` |
| Codex | `PermissionRequest` | `blocked` |
| Codex | `PostToolUse` | `clear` |
| Codex | `UserPromptSubmit` | `working` |
| Codex | `Stop` | `done` |

The permission request sets a wait and the permission notice sets none. The notice arrives after a
pause, the request when the agent first asks.

The command reads the agent's JSON leniently: a member it does not know is ignored, and a member of
another type than the one it expects counts as absent.
