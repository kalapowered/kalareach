# Hook elements in an agent's settings

`kr skill install` adds one element to Claude Code's user settings file for each event in the table
below. Each element runs `kr agent hook` when the agent reaches that event, so that the host learns
that an agent waits, works or has finished. `kr skill remove` takes them out again, and
`kr skill status` reports each one. This page says exactly what is written, when this host refuses
to write it, and what the elements let the person's own account do.

## What is written

The file is `~/.claude/settings.json`, at user scope only. A project's settings file is shared with
other people, so this host never writes a path of this machine into one. No other agent gets an
element, and a system that is not a Unix one gets none.

The elements sit under `hooks.<Event>`, each as one element of that event's array:

```json
{"hooks":[{"command":"/bin/sh -c \"'/path/to/kr' agent hook claude-code >/dev/null 2>&1; echo '{}' 2>/dev/null; exit 0\"","timeout":5,"type":"command"}]}
```

| Event | Time limit |
| --- | --- |
| `PermissionRequest`, `PermissionDenied` | 5 seconds |
| `PostToolUse`, `PostToolUseFailure` | 5 seconds |
| `Elicitation`, `ElicitationResult` | 5 seconds |
| `UserPromptSubmit`, `Stop`, `StopFailure`, `Interrupt` | 5 seconds |
| `Notification` | 5 seconds |
| `SessionEnd` | 1 second |

The line is fixed. It runs the absolute stable path of `kr` (the path through the store's
`current`, which an update keeps valid) through the absolute shell `/bin/sh`, and it takes no word
from the environment. It sends the program's output and error stream to `/dev/null`, prints the
fixed text `{}` itself and ends with `exit 0`, whatever the program did: a program that is missing,
one that is an older release that does not know the subcommand (after a rollback), and one that
exits with any code or prints anything. An agent reads what a hook prints as context at a
prompt's submit, and as an answer at a permission request, an elicitation and the end of a turn, so
the line never lets the program speak: the agent sees `{}` and status 0, and never reads a failure
or a word of this host as a request to allow, deny, answer or hold what it was doing. If the shell
itself is ended by a signal, the status is the agent's own matter. The line lives in the person's
own file, so it is a stable interface: a later release that changes it replaces its own older
elements as described below, and nothing else.

Where this host has no absolute path for `kr`, or the path holds a character that a shell reads as
more than itself (anything but letters, digits and `/ . _ + @ -` and the space), it writes no
element. It never writes the bare name `kr`.

## What stays as it is

The settings file is the person's. Installing and removing keep every other hook, matcher and time
limit, the file's formatting, and its access mode, byte for byte. An element is added at the end of
its event's array, with the separation the array's last element has. A file this host creates is
readable by its owner only. Removing the last element this host added also removes the array, the
`hooks` object and, for a file this host created, the file, so an installation followed by a
removal gives back the first bytes.

## Finding its own elements again

An agent rewrites its settings file, so this host does not look elements up by position or by the
command text. The record of an installation holds, for each element, the digest of its canonical
value (the element read as JSON, keys sorted, spacing ignored). The record also holds whether
the element made its array or the `hooks` object, so a removal takes only what the installation
added.

- A complete installation answers "already installed" only when every recorded digest equals the
  one this release would write.
- A later release finds an older element by its recorded digest and replaces it in place. This is
  the version step of the elements: it replaces nothing that is not recorded.
- A removal takes only elements that are recorded and unchanged. An element that was edited stays,
  and the removal names it with the reason.

## What this host refuses

Each refusal comes before anything is written, with words, and leaves the file and the rest of the
agent's tree as they were:

- the settings file is a link;
- the file cannot be read, or carries an access control list this host does not evaluate;
- the file is not a JSON document this host can edit exactly (invalid JSON, a name repeated in an
  object, or a `hooks` member that holds something other than an object of arrays);
- an element of any event runs `kr agent hook` and this host did not write it. An element that
  reads exactly like the ones this host would write, in a tree whose record does not name them,
  counts as one it did not write.

## What the elements let an account do

An element is a command that the agent runs with the agent's own rights at each of its events. An
update or a rollback changes the program that the line runs, with no new consent from the person.
Code under the same account that can replace that program, or edit the settings file, decides what
the hook does. Nothing here changes that: the elements add no privilege, and a person who does not
want them runs `kr skill remove`.
