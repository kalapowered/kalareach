# Hook elements in an agent's settings

`kr skill install` adds one element to the user hook file of Claude Code, and one to that of Codex,
for each event in the agent's table below. Each element runs `kr agent hook` when the agent reaches that event, so that the host learns
whether an agent waits, works or has finished. `kr skill remove` takes the elements out again, and
`kr skill status` reports each one. This page says what is written, what a removal gives back and
what it leaves, when this host writes nothing, and what the elements let the person's own account
do.

## What is written

The file is `~/.claude/settings.json` for Claude Code and `~/.codex/hooks.json` for Codex, at user
scope only. A project's settings file is shared with other people, so this host never writes a path
of this machine into one. No other agent gets an element, and a system that is not a Unix one gets
none. Both files go through the one writer that this page describes: the table and the agent's word
in the line are all that differ.

The elements sit under `hooks.<Event>`, each as one element of that event's array:

```json
{"hooks":[{"command":"/bin/sh -c \"'/path/to/kr' agent hook claude-code >/dev/null 2>&1; echo '{}' 2>/dev/null; exit 0\"","timeout":5,"type":"command"}]}
```

| Event | Time limit | Seen to fire in a live run |
| --- | --- | --- |
| `PermissionRequest` | 5 seconds | yes |
| `PostToolUse`, `UserPromptSubmit`, `Stop`, `Interrupt` | 5 seconds | yes |
| `PermissionDenied`, `PostToolUseFailure`, `StopFailure` | 5 seconds | not driven yet |
| `Elicitation`, `ElicitationResult` | 5 seconds | not driven yet |
| `SessionEnd` | 1 second | yes |

The table holds exactly the events that the hook command maps to a state. A notice is not one, so no
hook runs for it. The five events marked "not driven yet" are ones the agent lists and that no run
has made fire; they stay in the table so that a person's agent that does fire them reaches the host.

Codex gets a table of its own, and a live run made each of its events fire:

| Event | Time limit | Seen to fire in a live run |
| --- | --- | --- |
| `PermissionRequest`, `PostToolUse`, `UserPromptSubmit`, `Stop`, `Interrupt` | 5 seconds | yes |

The Codex elements have the same form as the one above, and their line names the agent as `codex`.
Codex runs a new or changed hook only after the person trusts it. At its next start it shows "Hooks
need review", and the person reviews the hooks and then chooses "Trust all and continue"; until then
no Codex hook runs, and the phone hears nothing of Codex's waits. So after an installation that
wrote or changed a Codex element, the install result's `next_steps` list carries one line that says
exactly this to do, and that a later change of the line asks for the trust again, and
`kr skill install` prints it under "One step is yours:". The line is not a gap and does not leave
the installation unfinished: `unresolved` stays empty and `finished` is true, and the status reads
the Codex elements as written when they stand in the file, because the trust is Codex's own record
and this host does not read it. A second run that changes nothing says nothing more.

### The line

The line is fixed. It runs the absolute stable path of `kr` (`<store>/current/bin/kr`, the path
through the store's `current`, which an update keeps valid) through the absolute shell `/bin/sh`,
and it takes no word from the environment. It sends the program's output and error stream to
`/dev/null`, prints the fixed text `{}` itself and ends with `exit 0`, whatever the program did: a
program that is missing, one that is an older release that does not know the subcommand (after a
rollback), and one that exits with any code or prints anything.

The line prints a fixed text because an agent reads what a hook prints. At a prompt's submit it
takes plain output as context for the model; at a permission request, an elicitation and the end of
a turn it takes a JSON object as an answer, which can allow, deny, answer or hold what the agent was
doing. The line never lets the program speak, so the agent reads `{}` and status 0 and nothing else.
If a signal ends the shell itself, the agent decides what that status means.

The line lives in the person's own file, so a later release that changes it replaces its own older
elements as described below, and nothing else.

### The path

This host writes elements only for a path that an installed release's store accepts as the stable
path of `kr`. A build that runs outside a store writes none, and says so. Before it writes, it
checks that the program, and every folder above it up to the person's home or the root, can be
written by the person alone: no group or other write bit, and no owner but the person or the
superuser. It reads the mode and the owner of each step and no access list, because the system
puts one entry on the folders that hold the store on every Mac. A list that lets another account
write the program or a folder of its path is therefore not seen. The check does not look at the
person's home folder or the folders that a link's hops pass. The line runs inside every tool call
of the person's agent, so a program that another account could replace is not named. The path holds only letters, digits and `/ . _ + @ -` and the
space, so a shell reads each character as itself.

## What stays as it is

The settings file is the person's. An installation or a removal reads the file once and makes every
edit on that text. It keeps every other hook, matcher and time limit, the file's formatting and its
access mode, byte for byte. An element is added at the end of its event's array, with the
separation the array's last element has. A file this host creates is readable by its owner only.

Just before it replaces the file, this host reads the file again through a handle that refuses a
link and compares it with the text it edited, and the file's identity, owner and access mode too. It
runs the same access check as at the first read, and looks at the path once more by its identity
directly before the replacement. If the agent or the person saved the file in between, nothing is
written: this host reads and plans again, three times at most, and then writes nothing and says so.
One limit stays: a save of the same file by another program in the instant of this host's write or
delete can be lost. This host writes when a client asks it for an installation, as
`kr skill install` does. A file that this host made is deleted only when its bytes are still exactly
what was read and nothing but the host's own elements was in it.

## What a removal gives back

A removal takes out each recorded element that is still there once and unchanged, the last one
written first. It also takes out an event's array and the `hooks` object when the installation made
them and they are empty afterwards. An array or a `hooks` object that was already there stays, empty
or not, because it is the person's. An installation followed by a removal gives back the first bytes
of a file whose `hooks` object and arrays this host made; where they were already there, the removal
leaves them in the state the person had them.

A removal checks every recorded event before it writes: if an event's value is not an array, if its
element has changed, or if more than one element equals the recorded one, nothing is removed for
that event, the others are removed, and the removal names each element that stays with its reason.
`kr skill status` lists the removal in the order the removal uses.

Stopping the host or removing its programs does not run this removal: `kr skill remove` does, and
[remove.md](remove.md) puts it before `kr host stop`. An element that stays after the programs are
gone calls a program that is missing, and each line still ends with status 0 at its event.

## Finding its own elements again

An agent rewrites its settings file, so this host does not look elements up by position or by the
command text. The record of an installation holds, for each element, the digest of its canonical
value (the element read as JSON, keys sorted, spacing ignored). The record also holds how many
members the element made (its array, the `hooks` object); that count is kept apart from the order of
the elements and is the larger of the old count and the new one while the `hooks` object stands, so
that an array the person emptied or deleted and this host added back still goes with the removal.

- A complete installation answers "already installed" only when every recorded digest equals the
  one this release would write, and no hook gap is open.
- A later release finds an older element by its recorded digest and replaces it in place. This is
  the version step of the elements: it replaces nothing that is not recorded.
- An element of an event that this release no longer hooks is taken out by the next installation
  when it is unchanged. An element that the person changed stays until the person removes it, and
  `kr skill status` reports it for as long as it stands.
- Before it plans, an installation resolves what an installation that stopped left: a note whose
  element stands in the file is adopted with the members it made; a note whose element does not is
  dropped. A stop between the write and the record therefore never leaves a second element.

## When this host writes nothing

Every refusal of the hook layer stops the hooks alone. The skill's files and the server entry are
written as on a computer where no hook is asked for. No hook element is written, changed or removed;
the reason stands in the install's `unresolved` list and in the status, in words about the hooks:
what was not written, why, and that the phone then hears nothing of this agent's waits where no
element of this host stands. Where earlier elements stand, the words say that they stand and keep
running and that none is changed or added. A status never reads complete without the hooks.

- the settings file is a link, is not a regular file, is larger than 4 MiB or cannot be read;
- the settings file is under that bound but would pass it with the elements added: this host does
  not write a file that it would then refuse to read. Where no element of this host stands in the
  file, the status gives the same refusal as an installation;
- the file starts with a byte order mark, or carries an access control list or another owner that a
  replacement would not carry;
- the file is not a JSON document this host can edit exactly (invalid JSON, a comment, a name
  repeated in an object, or a `hooks` member that holds something other than an object of arrays);
- an element of any event runs `kr agent hook` and this host did not write it. An element that reads
  exactly like the ones this host would write, in a tree whose record does not name them, counts as
  one it did not write. An element that this host wrote and the person changed is named as that;
- more than one element of an event equals an element this host wrote (this host never picks);
- the path of `kr` is not an absolute stable path, or another account could replace it;
- the file changed under this host on each of three tries.

A folder or a file of the hooks that this account cannot write, or an access refusal while the file
is read, compared or replaced, is a refusal of the same kind. Each of these comes before the
settings file is replaced, so nothing of the hooks is written and the command goes on. A removal
follows the same rule for a refusal: it removes the rest, removes each recorded unchanged element
and names each element that stays, with the path of its file. This host keeps no record of an
element that stays, so a later installation does not know that it wrote it: remove it by hand. The
next steps that are the person's own, such as trusting Codex's hooks, are listed apart from what is
unresolved, and an installation that has only those is finished.

One failure comes after the replacement and is not a refusal. Where the settings file was replaced
and this host could then not make its folder durable, the command fails with that error. The file
holds the elements of that run, and this host keeps its notes of them. Run the installation again:
it finds those elements by the notes, records them and writes none twice. A removal can end the same
way after it changed or deleted the settings file: the elements that it removes are then out of the
file. Run the removal again: it reports each of those elements as already gone.

## What the elements let an account do

An element is a command that the agent runs with the agent's own rights at each of its events. An
update or a rollback changes the program that the line runs, with no new consent from the person.
Code under the same account that can replace that program, or edit the settings file, decides what
the hook does. Nothing here changes that: the elements add no privilege, and a person who does not
want them runs `kr skill remove`.
