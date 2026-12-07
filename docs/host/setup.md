# `kr setup`: the host's guided first run

`kr setup` takes a host that has just been installed to a host that is ready to use. It runs a fixed
list of steps. Each step says in one line what it does before it does it, reads what is already
done, and says what it did. Setup runs the program's own commands (`kr shell install`,
`kr host startup`, `kr host network`, `kr skill install`, `kr host terminal-profile install`) as
children of the same `kr`, each with one fixed argument list. It changes nothing a command of its
own would not change.

## What it never does

- It does not run as root. Run as root, it says so, changes nothing, and fails. The refusal comes
  before a `kr` that a package manager installed is admitted to its store. The files it writes are
  the files of the account that runs it.
- It does not run on a system without a host. The host runs on macOS and on Linux.
- It starts nothing by itself at login or at boot, turns lingering on and changes the sleep policy
  only after a yes. Every one of those questions has the answer no for a bare return, and `--yes`
  gives the same answer.
- It never suggests automatic login. A Mac host serves only while someone is signed in, and setup
  says so.
- It never writes a file outside the person's home folder, and it follows no link that leaves it. A
  link whose target is missing is refused, not followed.
- It writes nothing before a yes. A run in which every question is declined or skipped, on a host
  with no record, creates no file and no directory. A status command that would create the host's
  identity (`kr host startup` and `kr skill status` do) is not run where no identity is recorded
  yet.
- It runs only as a program named `kr`. Outside a program store, a `kr` puts its own directory on the
  search path, and no update keeps that directory.
- On Linux, `kr` writes the unit that starts the host (at login or at boot) only where no other account can change what it
  starts: the program, every folder above it, and every folder the unit goes into up to your home
  folder must belong to you or to the superuser and must not be writable by a group or by others, and
  a link on the way is followed and its target held to the same rule. Otherwise the command names the
  first place that fails and writes nothing. The login item on macOS has no such check.

## The steps

| Step | Name for `--skip` | What it does | Question | Default |
| --- | --- | --- | --- | --- |
| 1 | `check` | Reads the system, the program store and whether Git is installed. On a Mac without Git it names `xcode-select --install`. It never blocks. | none | |
| 2 | `path` | Appends one marked block to the startup files of the shell in `$SHELL` so that a new terminal finds `kr`. Skipped when the `kr` that the search path finds is this installation's own. | yes | yes |
| 3 | `shell` | Runs `kr shell install`. Skipped when `kr shell status` shows every entry in place. | yes | yes |
| 4 | `startup` | Runs `kr host startup --set standalone`. A start you chose before, `standalone` or `service`, stays as it is. | yes | yes |
| 5 | `network` | Runs `kr host network --join`. When the command does not finish, it prints the command to run later and goes on. | yes | yes |
| 6 | `start` | Runs `kr host restart`, which starts the host's daemon with no session. No session is stopped: the workers keep running, the new daemon finds them again, and a phone's connection closes until it is up. A daemon that already answers is left as it is, and setup says so. Over SSH on a Mac it first says that the Keychain fails from a remote shell. | yes | yes |
| 7 | `login` | On macOS and on a Linux desktop, runs `kr host login-item install`: the host starts when you sign in. | yes | **no** |
| 8 | `boot` | On Linux, where the first start recorded the owner-only directory as the key store, runs `kr host startup --set service --boot`: the user's service manager starts the daemon when it starts itself. A host whose keys are in the system's keyring is not offered it. | yes | **no** |
| 9 | `linger` | After a boot start, reads the lingering setting and, where it is off, runs `kr host linger --enable`: the daemon then starts at boot, not at your next login. It never uses `sudo`; where the system refuses it prints the administrator's command. | yes | **no** |
| 10 | `power` | On a computer with a battery, runs `kr host power --set <choice>`: `mains_only` or `battery_too`, whichever you choose, so that the computer stays awake while an agent works. | yes | **no** |
| 11 | `agents` | For `claude` and `codex` found on the search path, runs `kr skill install --agent <agent> --scope user`. | one for each agent | yes |
| 12 | `terminal` | For each supported terminal program that is installed and has no profile, runs `kr host terminal-profile install <terminal>`. | one | **no** |
| 13 | `pair` | Says how to get the phone app, waits for Enter, then runs `kr pair`. See below. | Enter | |

Before the first step, setup says that an interactive `kr` command reads the update pointer once a
day, where it reads it, what the site sees (the address the read comes from, the time of the request
and a fixed program name), and the two ways to stop it: the configuration value `updates.check`
set to `off`, or `KR_NO_UPDATE_CHECK=1` for one command.

A step that fails does not stop the run. The run ends with a failure status and each failed step
names the command to run by hand. A step that cannot read what is already done (a status command
that failed) does nothing: it is "not done yet" and names the command to run when you can. The
network step that did not finish is "not done yet" too, and does not fail the run. The summary
lines of each command that changes something are shown as the command writes them.

## The pairing step

The step prints one line, "Install the KalaReach app on your phone: open
`https://reach.kala.to/tester` on the phone.", and waits for Enter. Only an Enter starts the
pairing: the end of the input (Ctrl-D), a read error and an interrupt leave the step "not done yet"
and start nothing. Then it runs `kr pair` as one child that holds this terminal's own input, output
and errors, and reads only how the child ended. The word you type and the value the phone shows are
typed in `kr pair`, never in setup: nothing is piped, no pseudo-terminal stands between, and no
output is captured. With `--yes` or `--json`, and inside a KalaReach session (`KR_SESSION` or
`KR_ATTACHMENT` is set), setup stops before the step and prints `kr pair` as the command to run.

A command that outlasts its limit gets a request to end, by its own process number, then five
seconds, then an end by force. Setup keeps the first megabyte of what a command writes and waits for
its output no longer than for the command.

## After a restart: login, boot and sleep

A host that a phone can find after a restart has to start by itself, and the way depends on the
system.

- **macOS.** The login item is a launch agent. It starts the daemon when you sign in, and a Mac host
  serves only while someone is signed in. Setup does not suggest automatic login. macOS keeps the
  host's keys in the login keychain, which a remote shell cannot use: over SSH the daemon's start
  may fail at its first key, and setup says so before it starts the daemon. There is no boot start on
  macOS.
- **Linux with a desktop.** The login item is an autostart entry, which only a graphical login runs.
- **Linux, at boot.** The boot start is the service start with one more choice: the unit that
  `kr host startup --set service` writes gains an install section (`WantedBy=default.target`), and
  the user's service manager is asked to enable it. The enable makes one link, and `kr` records it
  only where it is new and points at the unit's file. `kr host startup --clear` takes the choice
  back by removing that one link, never by `systemctl disable` (which removes every link of the
  unit, also one that someone else added), and only while the unit file is still what `kr` wrote and
  the link is still the recorded one. `kr host startup` asks the manager whether the unit is
  enabled and says so: enabled, chosen but not enabled (with the command that enables it), or not
  chosen; setup counts the boot start as done only when the manager says enabled, and asks again
  where the record has the choice and the manager does not. The choice is offered only where the
  first start of the host recorded the owner-only directory as the key store: a keyring opens only
  while someone is signed in, so a host whose keys are in one gets no boot start, and a host that
  has not started yet is told to start once first. A home folder that opens only at sign-in (an
  encrypted home) holds the unit and the keys back until then. Where no user service manager
  answers (a container, or a system without systemd) setup says there is nothing to do and asks
  nothing. The choice is refused for root, before anything is written. The unit ends the daemon
  alone when it stops or restarts (`KillMode=process`): a worker in the unit's own control group
  keeps running.
- **Lingering.** Without lingering the user's service manager, and so the unit, starts at your next
  login rather than at boot. After a boot start, setup reads the setting with
  `loginctl show-user <uid> --property=Linger --value` and, on a yes, runs `kr host linger --enable`,
  which runs `loginctl enable-linger <uid>` as your own user. It never uses `sudo`. Where the system
  refuses, it changes nothing and prints `sudo loginctl enable-linger <uid>` for an administrator.
  The command records a change from off to on that it made itself in the file `host-linger` in the
  state root, together with which file the login manager made for you (its device, file number and
  change time). `kr host linger --disable` turns lingering off only while lingering is on and that
  file is still the recorded one: if you or an administrator turned lingering off and on again
  since, the record is removed and nothing else changes. A setting that cannot be read changes
  nothing. `kr host startup --clear` leaves lingering on and says so.
- **A computer with a battery.** A laptop sleeps while an agent works unless a power policy keeps it
  awake. Setup asks, and after a yes runs `kr host power --set <choice>` once the daemon runs.

## The startup files

The `path` step writes one block into each file that a new terminal of your shell reads, once:

```sh
# >>> kalareach: kr on the search path >>>
case ":$PATH:" in *":<directory of kr>:"*) ;; *) export PATH="<directory of kr>:$PATH" ;; esac
# <<< kalareach: kr on the search path <<<
```

The directory is the store's `current/bin`, which an update keeps pointing at the newest release.
The files are the ones `kr shell install` writes, so the choice is the same:

- zsh: `.zshrc`, inside `ZDOTDIR` where that is set.
- bash on macOS: the login file that bash reads now, the first of `.bash_profile`, `.bash_login`
  and `.profile` that exists, because Terminal starts login shells. `.bash_profile` is made only
  where none of the three exists.
- bash on Linux: `.bashrc` and that login file. The line leaves the path alone where it already
  names the directory, so a shell that reads both has it once.
- fish: `fish/config.fish`, inside `XDG_CONFIG_HOME` where that is set, with
  `contains -- <directory> $PATH; or set -gx PATH <directory> $PATH`. It holds for the session
  only, works on fish 3.0, and leaves nothing behind when the block is removed.
- any other shell (tcsh, csh, nu, xonsh, sh): setup writes nothing and says to put the directory on
  the search path yourself.

Setup says to open a new terminal only where it wrote a file that a new terminal reads.

A startup file is read by one bounded reader (up to 1 MiB, regular files only: a FIFO, a folder or
a larger file is refused with words). A new file is made exclusively. An existing file is opened
without following a link at its last name; the open file must be a regular file, the same one the
name leads to, and inside the home folder by its real path. It is locked from the read to the
append, so that two runs write one block. The write only appends: no earlier byte changes, the file
keeps its mode, its owner and its identity, and a write that fails half way is cut back. A second
run finds the block and writes nothing. A file with one mark alone, two marks, or marks in the wrong
order gets no write, and setup says why. A profile that is a link into the home folder is followed.
A profile, or a folder above it, that is a link out of the home folder, or a link whose target is
missing, is refused, and nothing is created below it. A directory name that a quoted line cannot
hold safely (`"`, `$`, a backtick, a backslash, `!`, `:` or a line break) is refused too.

A removal takes out only the exact block, with the one line feed that set it apart, so the file is
what it was. It refuses, with words, a mark alone and lines between the marks that are not the
block's.

## Options

- `--skip <step>`, repeatable, leaves a step out. A name that is not a step is refused.
- `--yes` asks nothing and gives every question its default answer. A step whose default is no (the
  login item, the boot start, lingering, the stay-awake choice and the terminal profile) does not
  run under `--yes`.
- `--json` is a form of output, not a dry run. It needs `--yes` (`--json` alone is refused: a script
  cannot answer questions) and then does the default-yes steps and prints one document,
  `{"ok": ..., "steps": [{"step", "outcome", "detail"}], "record": {...}}`. Without `--yes`, setup
  needs a terminal to ask in.

## The record

Setup keeps `setup.json` in the host's state directory: the steps whose work stands, each with the
word of its outcome, and the files that hold the block. It is a summary for the person and for
"already done". Nothing removes by it: each integration keeps a record of its own, and a removal
finds the search path block by its two marker lines.

A step that was declined, skipped or failed leaves no entry, and the check leaves none. A run with
nothing new to keep writes no record. The record is written through a temporary file with a name of
its own, made exclusively and owner only, synced and then renamed, and the directory is synced. A
state directory that is a link or belongs to another user is refused; one that others can use is
tightened to owner only, and setup says so. A record of a newer format is never rewritten: setup
says that a newer `kr` wrote it. A record that cannot be used (damaged, too large, a link) is said
with its path and treated as absent. Only a success word of a step counts as done. A record that
could not be written is said, with its path and the cause, before the run says anything is done.
