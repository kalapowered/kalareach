# `kr setup`: the host's guided first run

In a few words, `kr setup` is meant to get a just installed host ready to be used. It runs almost
unattended. In a terminal, setup prints a short list of what it can do, and asks once unless you use `--yes`.
The list reads no record and runs no `kr`
command. The answer to that question is used for every item of the list. Only an empty line goes on,
and after that setup asks no more questions of its own. Each step then decides at its own time
whether its work is done already or was turned off. Outside the agents step, each step that
changes something says so in one short line, except the start choice and the network join, which
say nothing when done. A step that found its work done, or had none, says nothing. A step that
could not read what is done says so and changes nothing for that item. The agents step is "partly
done" where this run connected one agent and another agent could not be read or did not finish.
The agent that was connected stays connected. Setup respects recorded removals. Setup runs the
program's own commands
(`kr shell install`, `kr host startup`, `kr host network`, `kr skill install`,
`kr account sign-in`, `kr pair`) and changes nothing that a command of its own would not change.

## The opening

The list names every change that such a run can make, in the order of the steps, each with its
effect outside KalaReach. It is chosen from what you said (`--skip` and `--yes`) and from four facts of
this computer. Setup reads these four with no command of `kr`: the system, whether you are in a
desktop session, whether the computer has a battery, and whether setup runs inside a KalaReach
session. The list reads no record, so nothing that a step finds later can make it false. On a Mac the
battery fact comes from `pmset -g batt`, the one outside program that setup runs before the Enter.
Where that read fails, the computer counts as one with a battery. A step that you skipped has no
line, and a run in which every step is skipped shows no list and asks nothing. Some steps share a
line (the path and the shell, the start choice and the starts, the boot start and lingering, the
sign-in and the pairing). The run takes only the steps
that the list names, in the order of the steps: a start choice that the start line names is made
before the network is joined, which the list names first.

Here is an example run of the setup program, for a first installation on a Mac with a battery.
This run uses no `--skip` options. The example omits the optional update notice.

```
Where it can, KalaReach setup will:
  - put kr on your search path and into your shell
  - join the network, so that your phone can reach this computer
  - start KalaReach now, and each time you sign in
  - keep this computer awake while an agent works (mains power only)
  - new terminal windows open as sessions; output is kept up to 7 days and your phone can open them
  - connect Claude Code and Codex where they are installed (adds KalaReach's hooks to their settings)
  - sign this computer in, then pair your phone (it can then control this computer's terminals)
It skips what is done already, and what was turned off.
Press Enter to go on, or Ctrl-C to stop. To resume, run "$HOME/Library/Application Support/KalaReach/host/current/bin/kr" setup
```

The first line names only the half that the run does: `put kr on your search path` or `put kr into
your shell`. The start line names each start that this run can make: now, each time you sign in, and
each time this computer starts. It reads one of these:

```
start KalaReach now, each time you sign in, and each time this computer starts (your user services then start at boot)
start KalaReach now, and each time this computer starts (your user services then start at boot)
start KalaReach each time you sign in, and each time this computer starts (your user services then start at boot)
start KalaReach each time this computer starts (your user services then start at boot)
start KalaReach now, and each time you sign in
start KalaReach now
start KalaReach each time you sign in
```

The start at boot names the boot start and lingering together, and the run takes both or neither. It
is possible to have the boot start without lingering: where the system refuses lingering, the next
run takes lingering again. Where the run chooses how the host starts and no
start line stands, the line `let KalaReach start on its own (not as a system service)` follows the
line for the search path.

The stay-awake line reads `keep this computer awake while an agent works (mains power only)` on a
computer with a battery. On one with none it reads `keep this computer awake while an agent works`.
The step reaches every computer where no power value is declared. The terminals line is one fixed
line: it says what changes for a person who opens a window. The agents line is one fixed line,
and each agent that is installed is read when the step runs. The last line names the sign-in and
the pairing, and neither inside a KalaReach session. It reads `sign this computer in`, or `pair
your phone (it can then control this computer's terminals)`, or both as shown above. The list
never says that a step has nothing to do: each step decides that when it runs, from what it reads
then, and the line under the list says so.

If you are running it from a store and the store's `current/bin` directory is not in your search
path, the prompt shows the path to `kr`, and says to use that to run `setup` to resume.
(If it cannot quote the path safely, it says `Press Enter to go on, or Ctrl-C to stop. To resume, use the full path to kr followed by setup.`)

If the directory is in your search path, or if you are not using a store, the prompt is shorter.

```
Press Enter to go on, or Ctrl-C to stop and run kr setup later.
```

Queued keys do not answer it. Keys that you typed while the installer ran stay in the terminal's
queue; setup discards them directly before the prompt and reads its one line from the controlling
terminal, never from standard input. You should type a blank line; anything else will result in the
last line of the prompt being re-displayed.

Setup changes nothing if it encounters end-of-file or an error while reading the
answer to the opening prompt, and it stops with a different message depending on which form of
prompt it would have displayed. Of course, you can interrupt it with Ctrl-C without seeing either stop message.

| Prompt | Stop message |
| --- | --- |
| Full path or instructions to use it | `Setup changed nothing.` |
| Short prompt | `Setup changed nothing. Run kr setup when you are ready.` |

`Setup changed nothing.` speaks of setup's own changes: what every `kr` command does at its start
is not setup's. At any moment during a setup, you may type a Ctrl-C to end the setup
and the command that it is running. Whatever has already been done stays done. A run without `--yes`
needs a controlling terminal for its Enter and a terminal for its output; standard input need not be
a terminal. Without them setup does nothing and says `setup waits for your Enter before it starts,
so it needs a terminal: run it in one, or add --yes`.

A step that uses the setup record leaves work off when that record shows it was set up before
and it is absent now. A step
decides this at its own time, from the record as it stood before this run and from a successful
read of the work that the record names; a read that failed is never "left off". The path is judged
by the files that the record names: a file of a shell that you changed to is new work. The path's
line names no command, only the directory to put first on your search path. Where one run writes
a file and leaves another off, each file has its own line. The
shell entry is judged by a successful status read. The login item is judged only where it reads
`none` or `gone` and an identity is recorded. The boot start and lingering are one decision on two
reads, both made at the boot step before either changes. A half that the record holds and that is
absent now leaves both. A half that failed before and was never recorded is completed. The
power step is judged by a successful read that says that no value is declared.
A later run can connect an agent you installed since the last run. The controller will check each
agent’s own record for a removal.
A shell package that a later release adds reads as
left off: `kr shell install` makes it. The power step does not act where your own command set a
value, whatever the value, and says nothing of it.

## What it never does

- It does not run as root. Run as root, it says so, changes nothing, and fails. The refusal comes
  before a `kr` that a package manager installed is admitted to its store. The files it writes are
  the files of the account that runs it.
- It does not run on a system without a host. The host runs on macOS and on Linux.
- It starts nothing by itself at login or at boot, turns lingering on and changes the sleep policy
  only in a run at a terminal, where the Enter at the opening is the yes. So does the step that makes
  each new terminal window a session: it depends on the start at sign-in, which a run with `--yes`
  does not take, so it would only say that it needs it. Under `--yes` and `--json` the answer to each
  of those five steps is no. A step that the run does not take changes nothing
  and prints nothing at a terminal. Under `--json` its outcome reads `skipped` for a step that you
  skipped, and `declined` for the five that `--yes` answers no to. It reads `nothing to do` for a
  step that does not apply on this system (a login item on a server, the boot start on a Mac). The sign-in and the
  pairing say a line of their own, and an entry in the closing list where they are not done.
- It never suggests automatic login. A Mac host serves only while someone is signed in.
- It writes the startup file's block only in the person's home folder, and it follows no link that
  leaves it. A link whose target is missing is refused, not followed. The one other file it writes,
  the record, is in the host's state folder, which `KR_STATE_DIR` or `XDG_STATE_HOME` can put
  outside the home folder; the record is checked for its owner and for links, not for the home
  folder.
- In fact, it writes nothing before the Enter at the opening, with one exception that is not
  setup's own: a `kr` that a package manager installed is admitted to its store by its first
  command, before setup starts. The opening runs no command of `kr`, reads no record and reads no
  identity file: the record is read once, after the Enter. A stop at the opening, or a run in which
  every step is skipped or already done, on a host with no record, creates no file, no directory
  and no record. The record is kept only when at least one step ran in this run. A status command
  that would create the host's identity (`kr host startup`, `kr skill status` and `kr host power`
  do) is not run where no identity is recorded yet. A step reads the identity file when it runs,
  never before the Enter, so a choice that you make in another terminal meanwhile stands. On Linux
  the boot step reads `kr host startup` and `kr host linger` before it changes either, and the
  lingering step reads again when it runs.
- The steps that need a running host are the boot start, the stay-awake, the agents, the sign-in and
  the pairing. Each of them that the run takes goes on where the start step of this run left the
  host running. Where that step did not run, it goes on where an identity is recorded (it reads the
  identity file then, when it runs).
  Otherwise it reads nothing, changes nothing and says `<step>: not done yet: it needs a running
  host`. That holds after a start that failed (it is not known whether a daemon runs), after a
  skipped start with no identity, and where the identity file cannot be read. The closing list
  names `kr host restart` and then `kr setup` once for all of them. The other status command, `kr
  shell status`, reads the manifest of the release and the startup files without creating anything.
- Outside a program store, it runs only as a program named `kr`, with `kr-controller` and
  `kr-worker` beside it. Such a `kr` puts its own directory on the search path, and no update keeps
  that directory.
- On Linux, `kr` writes the unit that starts the host (at login or at boot) only where no other account can change what it
  starts: the program, every folder above it, and every folder the unit goes into up to your home
  folder must belong to you or to the superuser and must not be writable by a group or by others, and
  a link on the way is followed and its target held to the same rule. Otherwise the command names the
  first place that fails and writes nothing. The login item gets the same check on both systems,
  for the program that it names and for the folder that it is written into; on macOS a folder that
  the group `admin` can write is accepted, because a member of that group can already act as the
  superuser.

## The steps

| Step | Name for `--skip` | What it does | At a terminal | `--yes` and `--json` |
| --- | --- | --- | --- | --- |
| 1 | `check` | Reads the system, the program store and whether Git is installed. On a Mac without Git it names `xcode-select --install`. It never blocks. It is the first step and changes nothing. | runs | runs |
| 2 | `path` | Appends one marked block to the startup files of the shell in `$SHELL` so that a new terminal finds `kr`. Already done only when the chosen startup files hold exactly this installation's block: this terminal's search path is no evidence for a new terminal. Setup says `kr is on your search path in <file>.` for a file that it wrote. Where your shell reads no startup file that setup writes, the line says what to put on your search path yourself. Setup can never see that fix, so the step says "by hand" and is no unfinished step: it names no command and takes the ready line away from no run. A startup file that holds another block of the search path, or that could not be read or written, ends the step "not done yet" or "failed". Its words say to run `kr setup` again, and the closing list holds `kr setup`. Where the directory of kr has a character that a profile line cannot hold, the step ends "by hand" and names no command. A file that was right already is not called written. Where every file stays off, the one line names the files. The record is brought up to date after each write, and keeps the files of other shells. A run that wrote a file and failed at the next still counts as a step that changed something. | runs | runs |
| 3 | `shell` | Runs `kr shell install` and says `Your shell has the KalaReach entry.` Already done where `kr shell status` shows every entry in place. Left off where the record shows it done and an entry is gone. | runs | runs |
| 4 | `startup` | Runs `kr host startup --set standalone`. A start you chose before, `standalone` or `service`, stays as it is. A service start is "already done" only where the word for its definition's file is `matches`. For any other word the step installs nothing, and it reads the word only for a service start. It leaves the word to the boot step only where the reads of this step show that the boot step will cure the file or say what is wrong with it. Where the boot step would read lingering and the start choice cannot, the start choice says the word itself. The keys must be in the owner-only directory (or in the keyring, where the word needs your hand). In every other state the step is "not done yet" and says `the service definition needs a fix. Run kr host startup to see why`. A word that setup does not know ends "could not read". | runs | runs |
| 5 | `network` | Runs `kr host network --join`, once: where the record shows it done, the step does nothing. When the command does not finish, it says `network join did not finish. Run kr host network --join`, the closing list holds the command, and the run goes on. | runs | runs |
| 6 | `start` | Runs `kr host restart`, which starts the host's daemon with no session. No session is stopped: the workers keep running, the new daemon finds them again, and a phone's connection closes until it is up. A daemon that already answers is left as it is, and the step says nothing. Over SSH on a Mac it first says `Over SSH, the login keychain may be unavailable.` and, if the start fails, to run `kr setup` in Terminal on the Mac. A restart that fails ends "failed" with `kr host restart did not finish. Setup cannot tell whether KalaReach runs. Run kr host restart to see why.` | runs | runs |
| 7 | `login` | Runs `kr host login-item install` on macOS and on a Linux desktop, so that the host starts when you sign in. It says `Login item installed.` A status that cannot be read ends "could not read" and installs nothing. Each state of the item ends as its writer says: `none`, `gone` and `unrecorded` run the install, except that `none` or `gone` where the record shows the item set up before, and an identity is recorded, is left off. The states `changed`, `foreign` and `outdated` are "not done yet", with words that say what is wrong and `kr host login-item status`. The state `elsewhere` is "not done yet" with `the recorded login item is elsewhere. Run kr host login-item status`. No install runs that cannot cure the state. | runs | **no** |
| 8 | `boot` | On Linux, where the first start recorded the owner-only directory as the key store, runs `kr host startup --set service --boot`: the user's service manager starts the daemon when it starts itself. A host whose keys are in the system's keyring does not get it. The step reads `kr host startup` and, where a boot start is chosen or can be made, `kr host linger`, before it changes either. It ends "could not read", with nothing changed, where a read of the command, the unit's definition, the record of where the keys are, or lingering failed. It ends so too where the question to the user's service manager gave no answer in time (its member `manager` is null, with `manager_unread` beside it). It ends so too where the manager did not say whether the unit is enabled (`boot_enabled` is null, with `boot_enabled_unread` beside it). Where the host has not chosen where it keeps its keys, the step waits for the host and says `it needs a running host`. Where the keys' record was read and names another place than the owner-only directory, the step ends "not done yet", since an install cannot cure that, even where the manager gave no answer about the unit. A boot start that the record says setup set up before and that is off now is left off, whatever the word of the unit's file is, where the keys are in the owner-only directory. Where the keys are not in the owner-only directory, no line of the run names the boot command. Off means that the choice is gone, the unit is not enabled, or the file is missing. The check comes before every install. The start choice reports the word where its own reads show this state. A changed file beside a boot start that is still on is not left off: it needs your hand. Setup does what the writer's remedy says for each of the seven words of the unit's file. Where the keys are in the keyring, the line for a file that needs your hand names `kr host startup` alone: the boot install is refused there. | runs | **no** |
| 9 | `linger` | Follows the boot step. If lingering is off and the record does not show that setup turned it on before, it runs `kr host linger --enable`. If the record shows that, the step is left off and runs no enable. This will cause the daemon to start when the computer boots, as opposed to when you log in. It never uses `sudo`. Where the system refuses, it says so and names the administrator's command, then `kr setup`. A setting that the system does not say (`unknown`) ends "could not read", never "off". After a boot start that was made in this run, a read that fails says `nothing further was changed`. The list names this step and the boot start together, and the run takes both or neither. | runs | **no** |
| 10 | `power` | On every computer, with or without a battery, where no power value is declared, runs `kr host power --set mains_only`, so that the computer stays awake while an agent works, on mains power only. It is never set to `battery_too` during setup, but it is set by `kr host power`. A value that you declared stays, `off` too; it is neither "done" nor "not done", and the step says nothing of it. The success line says `Set to stay awake while an agent works (mains power only)`, or, on a computer with no battery, `Set to stay awake while an agent works`. If the setting cannot be read during setup, it is left alone and the step ends "could not read". Where no running host is known, it reads nothing and says `it needs a running host`. | runs | **no** |
| 11 | `terminals` | For each terminal program that this platform has a profile for and that is installed (iTerm2 and Terminal on macOS; GNOME Terminal, Ptyxis and Konsole on Linux), runs `kr host terminal-profile install <program>`, which writes the KalaReach profile and makes it the program's default where its gates hold, so that each new window opens as a session. The step reads `kr host terminal-profile status` first. It needs the host to start at sign-in (the login item stands) or at boot (the boot start stands; a `kr host startup` choice of `service` alone is neither) and your shell to have its startup entry: where one is missing, it installs nothing, says one line (`needs the start at sign-in or at boot`, or `needs the startup entry of your shell: run kr shell install`) and ends "nothing to do". Once it has made the change it says `New terminal windows open as sessions; output is kept up to 7 days and your phone can open them.` A program that is running keeps its settings until it quits: the install is recorded as pending and the host applies it when the program has quit (it looks every 5 seconds, so keep the program closed for at least 10 seconds; a default is made only after a trial session of your shell, which takes more time), so the step ends "by hand" with the changed flag, takes no ready line away and names `kr host terminal-profile status`. A profile that is written and is not the default, because a gate of the install failed, ends "by hand" with the gate's words and the program's install command. A default that you moved to another profile stays: the step ends "kept". Profiles that stand as the default end "already done". Where the record shows the step done before, a program that has no profile now is left off, whatever the other programs hold: the step installs nothing for it and names its install command, and it ends "left off" where that is every program it had to install. Where the status cannot be read, it ends "could not read" and installs nothing. | runs | **no** |
| 12 | `agents` | To check for Claude Code and Codex in your path, run `kr setup`. If you have a running host, the setup command will attempt to connect new agents for the account and repair incomplete connections, unless the controller has a record of removal. See [Agent connections](#agent-connections) for details. | runs | runs |
| 13 | `account` | Reads `kr account show --json`, but only where a running host is known. A computer that is signed in and holds the relay's right is "already done". So is one that is signed in without that right, where the host's configuration names another service as its relay, which needs no account. An account that the configuration withholds is never "already done". Where the sign-in would fail until something else is put right, the step is "not done yet" and names that. Where the first read gives no answer or an answer that setup cannot read, the step ends "could not read", shows the first line that the command wrote on its errors, names `kr account show` and starts no sign-in. Otherwise it starts `kr account sign-in` with no question and waits until you are signed in, up to ten minutes. See below. | runs, waits | stops |
| 14 | `pair` | Only where no device is paired: says how to get the phone app and runs `kr pair` at once. It reads the list of devices when it runs, before `--yes`, `--json` or a session stops it, so a host with a paired phone is "already done" in each. Where the list cannot be read, or an entry of it lacks `grant_expired`, it ends "could not read", names `kr device list` only, and starts no pairing. Where a paired device's access has ended, it is "not done yet", says to run `kr pair` and starts none. Where no running host is known, it reads no list and says `it needs a running host`. See below. | runs | stops |

The step `terminals` runs the profile's own command, `kr host terminal-profile install`, which you can
also run by hand: it follows the same gates there. `kr host terminal-profile remove` puts each
program's earlier default back, and a later `kr setup` leaves the step off.

In a build that holds the address of the update pointer, setup says the notice's own words: under
the list, above the prompt, and in a run with `--yes` before the first step. They say that `kr` reads one small file once a day from the site that served its install
script. They say what the site sees: the network address the read comes from and the time of the
request, and no other identifier. They also give the two ways to stop it: the configuration value
`updates.check` set to `off`, or `KR_NO_UPDATE_CHECK=1` in the environment. Where at least one step ran, setup then
records that you were told, and only then may the daily read happen. A run in which every step was
skipped or already done records nothing. Under `--json` setup says none of it and records nothing.

A step that fails does not stop the run. The run ends with a failure status. The line of the failed
step names the command to run by hand, with one exception. The agents step ends "failed" with its
word alone, and the line of each agent that failed names that agent's command. A failed status read stops changes
for that item. Its line says "could not read" and names the status command to run. The first line that the command wrote on its errors comes
before those words. The network step that did not finish is "not done yet", and does not fail the run.

The closing starts with an empty line. After the lines of the steps, it says `Not done yet. Run:`
and the list where a step is unfinished. It says `KalaReach is ready.` only where no step is
unfinished. Where the record could not be kept, the closing says why, and it never says that
KalaReach is ready.

A step is unfinished where it is "not done yet", "could not read", "partly done" or failed. That
includes a step that waits for the host, an unfinished sign-in and an unfinished pairing. A record
that could not be kept also takes "ready" away. A step that was skipped, kept, done by hand or does
not apply never does. The path is done by hand: setup can never see that fix, so the step says "by
hand", its line names no command, and `--json` gives the outcome `by hand`. The terminals step ends
"by hand" too, where a program runs or a gate held the default back, and its line names `kr host
terminal-profile status` or the program's install command.

The list holds the commands of each unfinished step, in the order of the steps and of the lines
that name them. A command that several steps share is given once. The steps that wait for a
running host share one entry, `kr host restart` and after it `kr setup`. A step that you skipped
has no entry. Every unfinished step has at least one command, so the list is never empty.

Output from commands that alter state will be suppressed, unless the command fails. (In that case,
except for the agent installation manifest, its output and its errors will be printed, up to the
first megabyte of each, and a failure document as its message.) If the command completes
successfully, nothing will be printed. Instead, setup will print a single line summarizing what it
did, except for the start choice, the network join and the agents step.
If you use `--yes` without `--json`, commands that print their own summary write to standard
output. setup will still read the installer's JSON and print its own summary, but never the full
manifest.

## Agent connections

The setup command, whether you pressed Enter at the opening prompt or ran `kr setup --yes`, will
look for `claude` and `codex` on your path, unless you use `--skip agents`. Without `--yes` you
need a controlling terminal for Enter and a terminal for output. For a script, use
`kr setup --yes --json`. This runs the step and returns a summary.

The agents step installs the tools for your user account only. It leaves project installations
alone. The controller requires local host management rights. Even if your paired device has those
rights, it cannot install or remove the tools through the remote API. (The hooks you install will
run with the agent's rights, but they only report on what happens, they cannot approve things.
Installing them does not give the plugin the ability to control your terminal or run programs.)

The agents step will check for each agent separately. For each installed integration, if all of
its recorded files match and the status says there is no drift, setup will skip that integration.
If files or hooks are missing, setup can attempt a repair unless a recorded removal protects the
agent. If there is any problem reading the status, or if the fields of the status are
inconsistent, setup will skip that agent and recommend that you check its status by running
`kr skill status --agent codex --scope user` or
`kr skill status --agent claude-code --scope user`, as appropriate.

If you want to remove an agent connection, run `kr skill remove --agent codex --scope user` or
`kr skill remove --agent claude-code --scope user`, as appropriate. The controller will remember
that you want the agent off, even if there was no installation to remove.

If removal stops, check the status before you try again. You can try again by running the remove
command again while the host is running - it can undo only the changes it still knows it owns.

A completed user removal prevents automatic reinstallation in this environment, even if you
restart and lose `setup.json`. If the host loses the installation record, it can still recognise
a removal from the remaining [action records](../contact/README.md#installing-the-skill).
Without evidence, setup can reconnect the agent. If
you want to leave the agents alone, you can skip this step with `kr setup --skip agents`.

To reconnect the agent, run `kr skill install --agent codex --scope user` or
`kr skill install --agent claude-code --scope user`, as appropriate. If the reinstall stops or the
installation is unable to resolve a hook, correct the problem before you run that command again.
Setup will not complete that reinstall. Only a completed explicit installation clears the removal
decision.

An explicit reinstall can report success even if the controller doesn’t manage to mark it as
installed - you can check the status to see if the reinstall isn’t confirmed. The setup won’t
touch the connection in that case.

If the running daemon does not recognise the user installation method, the current command will
not try the old method. If you have already updated the host, restart it with `kr host restart`.
Otherwise, update the host and use a matching command line.

If the controller finds conflicting installation records, or cannot read the evidence it
needs, it will not install the integration.

A successful exit from `kr skill install` alone does not mean the work finished. Setup must be
able to read a consistent result for the requested agent and user scope before it reports a
connection. If the installation result is unreadable, contradictory or incomplete, or the command
failed, setup will fail, even if it wrote some files. Check the reported problem before you retry.
The agent, such as Codex, may ask you to trust its hooks after completing the installation
command. Setup will determine that the installation succeeded if the result indicates that it
completed successfully (`finished` is true) and there were no unresolved changes (`unresolved` is
empty).

If this run connected one agent but was unable to read the status or finish the installation of
the other agent, setup will consider the agents step to be `partly done`. The connection stands.
Otherwise, if setup did not connect an agent in this run but an installation failed, setup will
consider the agents step to have `failed`. Otherwise, if setup did not connect any new agents and
did not fail to install any agents, but it was unable to read the status of an agent, setup will
consider the agents step to `could not read` and not be done, but will not make setup fail. In the
JSON output of `kr setup --yes --json`, setup will list the agents it tried to install but was
unable to in the agents step detail. If you explicitly install the tools with `--json`, the
installer reports its `next_steps` list, which the setup summary omits.

If setup leaves an agent unchanged after a recorded removal, check the agent's settings. Hooks
may still be active. If there are no other problems, the step reports `left off` even if it
connected the other agent this time. That result alone does not leave setup unfinished.

If the host reports an unfinished removal or reinstallation, or it cannot confirm the
installation state, setup leaves the agent's files alone and exits with status 1, without saying
that KalaReach is ready. In the JSON report from `kr setup --yes --json`, `ok` is false, the
agents step will be marked as `failed` (or `partly done` if it connected the other agent this
time), and the detail will tell you the problem, and the command you need to run to deal with
it. (If setup cannot read the status before requesting installation, the separate rule above
applies.)

If the outcome is unknown or setup cannot confirm the installation, check the status first. For
Codex, run `kr skill status --agent codex --scope user`. For Claude Code, substitute
`claude-code` for `codex` in these commands.

If you want to keep it removed you can just run `kr skill remove --agent codex --scope user`. If
you want to connect it you can fix the conflicts and then explicitly run
`kr skill install --agent codex --scope user`.

Check if there are skill files or a tool server entry present and whether there are hooks in the
agent settings, as hooks may still run even if the skill is not marked as installed. If you’re
unsure who added them, it’s safest to leave them alone.

## Signing the computer in

From another network the phone reaches this computer through the KalaReach relay, and the relay
serves a computer that is signed in to a KalaReach account. The `account` step starts that sign-in.
You can skip it with `kr setup --skip account`. Without an account your phone reaches
this computer only over a direct connection, when both are on the same network. The phone needs no
account of its own.

The step reads `kr account show --json` first, but only where a running host is known: where the
start step of this run left the host running, or, where that step did not run, where an identity is
recorded. A record of an earlier run is no evidence. On a computer where no running host is known,
that read would make the host's identity, so the step runs no account command and says `it needs a
running host`.

A computer that is signed in and holds the relay's right is "already done", and setup starts
nothing. Each of the following leaves the step "not done yet" and starts nothing: a configuration
that allows no sign-in, a signed-in host that presents no account, an account without the relay's
right. The last of these holds unless the configuration names another service as its relay: the
step is then "already done". An account that the configuration withholds is never "already done". A first
read that gives no answer (the daemon does not answer), or an answer that setup cannot read, ends
"could not read": the step shows the first line that the command wrote on its errors and starts
nothing. For each "not done yet" of the others, the step's own line says what to put right first,
and the closing list holds that line's commands. It names `kr account show` in each of these cases
except the host that names no relay.

The daemon asks for the relay's right only where the host's configuration names the account service
as its relay, and it reads its configuration only when it starts. So for an account without the
relay's right, setup reads `kr host network --json` and says what fits the configuration:

- The configuration names the account service. The words say to run `kr host restart` and then
  `kr account sign-in`, and that, if you did both since the host's network settings last changed,
  the service did not grant this account a relay, and `kr account show` says what it granted. After
  a sign-in that this run started on a host that this run started, only the second part stands: the
  service granted fewer rights than the host asked for, and `kr account show` says which it granted.
- The configuration names no relay. The words say first to run `kr host network --join`, which
  reads the KalaReach service's description and writes its network settings into the configuration
  without replacing a setting that the configuration holds, then `kr host restart`, then `kr account
  sign-in`.
- The configuration names another service as its relay. That service needs no account, so the step
  is "already done", and setup says nothing.
- Setup cannot read the network configuration. The words say that the computer is signed in but
  setup could not read it, and name `kr host network` and `kr account show`.

Setup starts the sign-in with no question. On a computer with no display, or in a remote shell, it
first says the sentence for that case: forward the port from the machine that has the browser, and
open the address there. It then runs `kr account sign-in` with its input closed and the bound of any
command, two minutes. What the command prints is held, as for every command that changes something:
it shows only where the command fails, with both of its streams, and a failure shows its own
sentence. The command will launch a browser, or print the address, and end. Setup holds what it
prints. It gives you the address itself where no page opened that you can see. Enter your email
address in the browser, and you will receive an email with a code that you can enter. Note that the email will not be sent until you press the button on the
page.

Setup then says one of these, and waits unless the last says otherwise:

- Where a page opened and you can see it: `Sign in on the browser page that opened. Setup waits up
  to ten minutes.`
- Where no page opened that you can see, setup shows the address. That is also the case where the
  computer has no display, for example in a remote shell, and where the attempt to start a browser
  did not give a positive answer. The line reads `Open this address in a browser to sign this
  computer in: <address>`. Then setup says `Setup waits up to ten minutes.`
- Where the command failed, was ended at its limit, or its answer is not the one that setup
  expects, setup has no address. Once a read shows the sign-in waiting for the browser, setup does
  not wait. The step's line is ``a sign-in is open, but setup has no address for it. Run
  `kr account sign-in` for a new one, then `kr setup` again``. Once a read shows it finishing,
  setup says `Setup waits up to ten minutes.` and waits.

The first two lines are displayed prior to the first read. While the sign-in is open, the setup
reads the output of the command `kr account show --json` with two seconds between reads. The setup
continues when either the sign-in is no longer open or ten minutes have elapsed. No read starts
with less than one second of the ten minutes left. A read that is still open then is ended, and
setup waits no more than two seconds for that. Where the sign-in is still open after ten minutes,
setup goes on to the next step. The step's line says that the sign-in is still to do, and the
closing list holds the commands of the words below. The pairing code is not displayed while the
setup is waiting for the sign-in. When you are signed in setup says `This computer is signed in.` No
read of setup's own follows the last step; the daily update read can follow a run that took a step. The words say only what the last read found:

- Signed in, with the relay's right: "signed in", and the step is "done". If the account lacks the
  right, the words above for the configuration stand.
- The sign-in still waits for the browser after the ten minutes: finish it there. `kr account show`
  says where it stands, and `kr account sign-in` starts it again. The step is "not done yet", and
  the closing list names `kr account show` and then `kr account sign-in`.
- The host is finishing the sign-in now: `kr account show` says when it is done. "Not done yet",
  and the closing list names `kr account show`.
- The sign-in ended with no account: `kr account show` says how it ended, and your phone reaches
  this computer only over a direct connection, when both are on the same network. "Not done yet",
  and the closing list names `kr account show` and then `kr account sign-in`.
- The daemon did not answer: setup cannot tell where the sign-in stands, and the words say to run
  `kr host restart` and then `kr account show`. "Not done yet", and the closing list names both.
- An answer that setup cannot read: `kr account show` says where it stands. "Not done yet", and the
  closing list names `kr account show`.
- An account that the configuration withholds, and a host that signs in nowhere: the words of the
  first read. "Not done yet". The closing list names `kr account show` for the first. For the
  second it names `kr account show`, `kr host restart` and `kr account sign-in`.

None of these sentences promises that the page in the browser still works. The sign-in is the
host's: `kr account sign-in` has ended by the time setup waits, and setup only reads where the
sign-in stands. A sign-in that is still open when setup ends, at the end of the ten minutes or by
Ctrl-C, stays open until the host ends it.

With `--yes` or `--json`, and inside a KalaReach session, setup reads the account first, where a running
host is known. A computer that is signed in with the relay's right is "already done". A first read
that shows an account without the relay's right, a withheld account, a configuration that allows no
sign-in, or no answer that setup can read ends as the sections above say. Where no account is
signed in, setup stops before the sign-in and starts nothing: it never opens a browser for nobody.
The step then ends "not done yet" with `run kr account sign-in
when you want your phone to reach this computer from another network`, and the closing list names
`kr account sign-in`. A step that you skipped has no entry in the list. Where the first read finds
something to put right first, the step's own line says so and the list holds that line's commands.
Run the sign-in at any time.

## The pairing step

This step will only start a pairing if no devices are paired with the host. Setup reads the host's
devices with `kr device list --json` once, when the step runs, after the start and before any stop
of the run. Where a device is paired and its access has not ended, the step is "already done", also
under `--yes`, under `--json` and inside a session. A device whose access has ended
(`grant_expired`) is not paired: the step is "not done yet", says `a paired phone's access has
ended. Run kr pair` and starts no pairing by itself. More devices are paired by `kr pair`. Where no
running host is known, setup reads no list: the step says `it needs a running host` and starts no
pairing. Where the list cannot be read (the command fails, its answer is not the list of devices,
or an entry of it lacks `grant_expired`), the step ends "could not read". It shows the first line
that the read wrote on its errors, starts no pairing and names `kr device list` only.

If you don't already have a device paired, instead of waiting for you to press enter, setup will
print `Get the app on your phone: reach.kala.to/tester` and then run `kr pair` at once. It comes
after the sign-in's wait. The wait ends as soon as the sign-in is no longer open: you are signed in,
it ended without you, or setup cannot tell where it stands. It ends after ten minutes too, when the
sign-in may still be open. The pairing follows each of them. `kr pair` will read from the same
terminal that setup would have read enter from. `kr pair`'s output and errors will go to setup's own output and error streams. Setup reads only the code
that `kr pair` exited with: 0 means `kr pair` completed successfully and you're done. 10 means you
cancelled `kr pair`, or 11 means the pairing invitation ended and you chose not to create a new one;
in either case, you don't have a device paired yet, so you're not done with this step of setup. You
can run `kr pair` later to pair a device. 1 means `kr pair` was not able to determine its own outcome,
but it's possible your phone is now paired. You can run `kr device list` to see. Any other
exit code means `kr pair` failed. The closing list names `kr pair` where you cancelled it and where
it failed. setup will not capture `kr pair`'s output, nor will it interpose a pseudo-terminal
between you and `kr pair`.

`kr pair` asks for no word. On a host with no owner yet it issues the invitation at once, draws the
QR picture first and prints, directly above the code line, `This computer has no owner yet. The
device that you approve becomes its owner, with full control until you revoke it.` The one value
that you type is the verification value that the phone shows, typed in `kr pair`, never in setup; a wrong value is
refused, and four wrong values deny the device.

With `--yes` or `--json`, and inside a KalaReach session (`KR_SESSION` or `KR_ATTACHMENT` is set),
setup reads the list and, where no phone is paired, stops before the pairing. The step ends "not
done yet" with `run kr pair when you are ready to pair your phone`, and the closing list names `kr
pair`.

A command that outlasts its limit gets a request to end, by its own process number, then one
second, then an end by force. A command's limit is two minutes, and the pairing's is thirty minutes. The
time-limit is a deadline: setup is done with a command at most two seconds after it (the polite
wait and the end by force both stop there), with the output that it has read by then. A command
that is still there after the end by force goes to a thread of its own, which waits for it and so
collects it whenever it ends, and setup goes on. A program that cannot start, and a reader that cannot be made,
are failures that say the system's reason. Where waiting for a command fails, the command
may be collected already and its number may belong to another process, so setup treats it as ended,
says so, and sends it no signal. Of a read's errors it keeps only their first line, cut at 200
characters, and only where the read failed. After a command has ended on its own it will wait for its pipes to
close, both together, for two seconds at most, and never past the deadline and the two seconds
after it. After an end at the limit it will not wait at all. If the output pipe has not closed when
setup gives up waiting, setup will consider the answer to have failed and not to have been done.
The output limit does not apply to commands that print their own summaries with `--yes`, or to
pairing at a terminal.

## After a restart: login, boot and sleep

A host that a phone can find after a restart has to start by itself, and the way depends on the
system.

- **macOS.** The login item is a launch agent. It starts the daemon when you sign in, and a Mac host
  serves only while someone is signed in. Setup does not suggest automatic login. macOS keeps the
  host's keys in the login keychain, which may be unavailable over SSH: there the daemon's start may
  fail at its first key. Before it starts the daemon, setup says `Over SSH, the login keychain may
  be unavailable.` and, if the start fails, to run `kr setup` in Terminal on the Mac. There is no
  boot start on macOS.
- **Linux with a desktop.** The login item is an autostart entry, which only a graphical login runs.
- **Linux, at boot.** The boot start is the service start with one more choice: the unit that
  `kr host startup --set service` writes gains an install section (`WantedBy=default.target`), and
  the user's service manager is asked to enable it. The enable makes one link, and `kr` records it
  only where it is new and points at the unit's file. `kr host startup --clear` takes the choice
  back by removing that one link, never by `systemctl disable` (which removes every link of the
  unit, also one that someone else added), and only while the unit file is still what `kr` wrote and
  the link is still the recorded one. `kr host startup` asks the manager whether the unit is
  enabled and says so: enabled, chosen but not enabled (with the command that enables it), or not
  chosen. It also reads the unit's file as one of seven words, and setup does what the command's
  own remedy says for each. With `matches` the work is done already, only where the record has the boot choice and the manager
  says enabled. The writer refuses an install, whatever the word is, where its record names another
  file than the one it would write. The step then ends "failed" and shows the writer's reason. A
  boot start that is off, where the record shows it set up before, is left off whatever the word
  is, where the keys are in the owner-only directory. A word that setup does not know ends "could not read". Setup counts the boot
  start as done only when the record has the choice, the manager says enabled and the word is
  `matches`. The choice is offered only where the
  first start of the host recorded the owner-only directory as the key store: a keyring opens only
  while someone is signed in, so a host whose keys are in one gets no boot start, and a host that
  has not started yet is told to start once first. A home folder that opens only at sign-in (an
  encrypted home) holds the unit and the keys back until then. Where no user service manager
  is there (a container, or a system without systemd), the step does nothing and says nothing. Where
  the question to the manager gave no answer in time, the step ends "could not read". The choice is refused for root, before anything is written. The unit ends the daemon
  alone when it stops or restarts (`KillMode=process`): a worker in the unit's own control group
  keeps running.
- **Lingering.** Without lingering the user's service manager, and so the unit, starts at your next
  login rather than at boot. It never uses `sudo`. Where the system
  refuses, it changes nothing and prints `sudo loginctl enable-linger <uid>` for an administrator.
  The command turns lingering on only from a setting that it read as off, and records that change
  in the file `host-linger` in the state root, together with which file the login manager made for
  you (its file number and change time; the file also holds the device's number for you to read,
  and it is never compared, since it can change at a reboot). Where the record cannot be made, or
  where the setting cannot be read after the request, the command turns lingering off again, which
  returns it to the state before, says so and fails. Where it cannot do even that, it says that
  lingering may be on with no record and names `loginctl show-user <uid> --property=Linger` and
  `loginctl disable-linger <uid>`. With `--json` the
  command names the end that it reached in the field `end`: `turned_on_and_recorded`,
  `already_on_and_left_alone`, `refused_by_the_system`, `taken_back_record_not_written`,
  `taken_back_value_unreadable` or `taking_back_failed`; setup says one sentence for each, and says
  that the system refused only for the true refusal. A command that is ended by force between the
  enable and the record can leave lingering on with no record: `kr host linger --disable` then says
  that kr did not turn it on, and `loginctl disable-linger <uid>` turns it off.
  `kr host linger --disable` turns lingering off only while lingering is on and the login manager's
  file is still the recorded one: if you or an administrator turned lingering off and on again
  since, the record is removed and nothing else changes. A setting that cannot be read before a
  change changes nothing. `kr host startup --clear` leaves lingering on and says so, while the
  record still fits what stands now.
- **Staying awake.** A computer sleeps while an agent works unless a power policy keeps it awake: a
  laptop on battery power, and a desktop computer too. In a run at a terminal, setup runs `kr host
  power --set mains_only` once the daemon runs, on every computer where no power value is declared:
  awake on mains power only, never on battery power. A value that you set with `kr host power`
  stays, whatever it is, `off` too. Where setup cannot read the power setting, it leaves the setting
  as it is and says that it could not read it.

## The startup files

The `path` step writes one block into each file that a new terminal of your shell reads, once:

```sh
# >>> kalareach: kr on the search path >>>
case ":$PATH:" in *":<directory of kr>:"*) ;; *) export PATH="<directory of kr>:$PATH" ;; esac
# <<< kalareach: kr on the search path <<<
```

The directory is the store's `current/bin`, which an update keeps pointing at the newest release.
For zsh and bash the files are the ones `kr shell install` writes, so the choice is the same; for
fish it is `config.fish`, which is not the file that `kr shell install` writes:

- zsh: `.zshrc`, inside `ZDOTDIR` where that is set.
- bash on macOS: the login file that bash reads now, the first of `.bash_profile`, `.bash_login`
  and `.profile` that exists, because Terminal starts login shells. `.bash_profile` is made only
  where none of the three exists.
- bash on Linux: `.bashrc` and that login file. The line leaves the path alone where it already
  names the directory, so a shell that reads both has it once.
- fish: `fish/config.fish`, inside `XDG_CONFIG_HOME` where that is set, with
  `contains -- <directory> $PATH; or set -gx PATH <directory> $PATH`. It holds for the session
  only, works on fish 3.0, and leaves nothing behind when the block is removed.
- sh, dash, ash, ksh, ksh93, mksh and pdksh: setup writes nothing and prints the one line to add by
  hand, `export PATH="<directory of kr>:$PATH"`.
- any other shell (tcsh, csh, nu, xonsh, and a host with no `$SHELL`): setup writes nothing,
  prints the directory alone and says that it knows no line for that shell.

After setup has written the block successfully, it tells you `Open a new terminal to use it.`
because if you run it again in the same terminal, the block may be in place but the shell may
still be unable to find `kr`. The wording of the ready message varies depending on how you ran setup.

| `path` result | Ready message without `--json` |
| --- | --- |
| `already done`, interactive, `kr` missing from `PATH` | `KalaReach is ready. In a new terminal, type kr to start a session.` |
| `done`, or `already done` with `kr` on `PATH` or with `--yes` | `KalaReach is ready. Type kr to start a session.` |
| `skipped`, `by hand` or `left off` | `KalaReach is ready.` |

Where the `terminals` step is `done` or `already done`, the line says what a window does instead:
`KalaReach is ready. Open a new terminal window to start a session.`

A startup file is read by one bounded reader (up to 1 MiB, regular files only: a FIFO, a folder or
a larger file is refused with words). A file whose size plus the block would pass that limit is
refused too, so that the next run can still read it. A path that is not absolute, or that has a `.`
or `..` part (`ZDOTDIR` and `XDG_CONFIG_HOME` can bring one), is refused before any folder is made.
A new file is made exclusively; where a second run made it first, the file is opened as one that
was there. An existing file is opened without following a link at its last name; the open file must
be a regular file, the same one the name leads to, and inside the home folder by its real path. It
is locked from the read to the append, so that two runs write one block. The write only appends: no
earlier byte changes, and the file keeps its mode, its owner and its identity. A write that fails
half way is cut back to the earlier length only where the file is now exactly that length plus what
setup wrote; if another program appended meanwhile, the file is left, and setup says that it may
hold a partial block, with its path. A second run finds the block and writes nothing. The block
counts as this installation's only when it equals the block that setup would write for this
directory. A block for another directory, or other lines between the marks, gets no write: setup
names both directories and the one line to put there. A block for this directory whose line ends
were changed (a carriage return before each line feed, as some editors make them) gets no write
either: setup says that the line ends were changed, and that they go back to a line feed alone or
the block comes out. A file with one mark alone, two marks, or
marks in the wrong order gets no write either, and setup says why. A profile that is a link into
the home folder is followed. A profile, or a folder above it, that is a link out of the home
folder, or a link whose target is missing, is refused, and nothing is created below it. A directory
name that a quoted line cannot hold safely (`"`, `$`, a backtick, a backslash, `!`, `:` or a line
break) is refused too.

The block is these bytes: one line feed, the opening mark's line, the line of the search path and
the closing mark's line, each ended by a line feed. The line feed is written also into an empty
file. A removal takes out exactly the block with that one line feed, so the file is what it was, also
where lines were added above the block since, or where the file has CRLF line ends. It refuses, with
words, a mark alone, a mark twice, marks in the wrong order and lines between the marks that are not
the block's. [remove.md](remove.md) shows how to take the block out by hand.

## Options

- `--skip <step>`, repeatable, leaves a step out. A name that is not a step is refused.
- `--yes` shows no opening and asks nothing. It keeps the answer no for the five steps that start
  by themselves, change power or make each new window a session (the sign-in start, the boot
  start, lingering, the stay-awake choice and the terminals step). It stops before the sign-in and the pairing. A run at a terminal takes each of them that
  you did not skip. A run without `--yes` requires a controlling terminal to press Enter, and a
  terminal to write to.
- `--json` is not a dry run but a form of output. It requires `--yes`, and without `--yes` refuses
  to run (`--json` alone is refused, before a `kr` that a package manager installed is admitted to
  its store). With `--yes`, it does what `--yes` does, and additionally prints a single JSON document
  of the form `{"ok": ..., "steps": [{"step", "outcome", "detail"}], "record": {...}}`.

## The record

Setup keeps `setup.json` in the host's state directory: the steps whose work stands, each with the
word of its outcome. It also keeps the files of the path step: those that hold the block, and those
that the record names and that stay off. It is a summary for the person and for
"already done". Nothing removes by it: each integration keeps a record of its own, and a removal
finds the search path block by its two marker lines.

If setup connects one agent and leaves the other off, it can record the agents step as `done`. The
summary will never override the controller’s record of your choice.

A step that reported a change and did not finish (partly done, or failed after a recorded file
change) is recorded as `done`: what it made stands. A step that was declined, skipped, left off
without a change, kept, not done yet or could not read, or that failed having changed nothing,
adds no entry and keeps the one it had, and the check leaves none. A step reads the record as it stood before
the run, so what a run notes into it is never evidence in the same run. The record
is written only when at least one step ran in this run, and holds something that the record read
did not: a run in which every step was skipped or already done, or that stopped at the opening,
writes no record and makes no directory. The record is written through a
temporary file with a name of its own, made exclusively and owner only, synced and then renamed,
and the directory is synced. A state directory that is a link, also where its path ends in a
separator, or that belongs to another user is refused; one that others can use is tightened to
owner only, and setup says so. A record of a newer format, and a record larger than 64 KiB whose
format cannot be read, are never rewritten: setup says so and keeps them as they are. A record that
cannot be used otherwise (damaged, a link) is said with its path and treated as absent. Only a
success word of a step counts as done. A record that could not be written is said, with its path
and the cause, in the closing words, and the line "KalaReach is ready." is held back. Each step
has already said its own outcome by then, "done" included. Under `--json` the same failure is in
`record.failure`, and `ok` is false.

Outside the agents step, a status answer that lacks a field which its step needs, or that is an
empty object, is not "nothing chosen": the step ends "could not read" and changes nothing, also
under `--yes`.
The
startup step also reads the state of the host's configuration document, and a state that cannot be
read leaves the step "could not read".

## Limits of this build

These limits are nevertheless present in this first tester build. A folder that a process of the
same account swaps between the check and the creation can direct where the first, empty file is
made. The opened file is refused before any block is written, and no other account can do it in a
home with the usual access modes. The same holds for the directory of the record: handles for every
step are a rework. A host identity that disappears during a run is not noticed. A command that is
still there after the end by force goes to a collector thread, and setup goes on: the thread waits
for the command and collects it when it ends. A reader thread that holds a command's output stays
until its pipe closes and goes with the process at the latest, and setup does not wait for it past
the deadline and the two seconds after it. A shell package that a later release adds reads as
"left off" until `kr shell install` makes it. No check starts a real new login shell.
