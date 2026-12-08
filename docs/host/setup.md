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
- It writes the startup file's block only in the person's home folder, and it follows no link that
  leaves it. A link whose target is missing is refused, not followed. The one other file it writes,
  the record, is in the host's state folder, which `KR_STATE_DIR` or `XDG_STATE_HOME` can put
  outside the home folder; the record is checked for its owner and for links, not for the home
  folder.
- It writes nothing before a yes, with one exception that is not setup's own: a `kr` that a package
  manager installed is admitted to its store by its first command, before setup starts. A run in
  which every question is declined, skipped or already done, on a host with no record, creates no
  file, no directory and no record: the record is kept only when at least one step ran by a yes, or
  by `--yes`, in this run. A status command that would create the host's identity (`kr host
  startup`, `kr skill status` and `kr host terminal-profile status` do) is not run where no
  identity is recorded yet: with none recorded, the terminal question is asked without a count and
  the status is read only after a yes, and under `--yes` the terminal step is declined. On Linux
  the boot and lingering steps read `kr host startup` too: where no identity is recorded and the
  start step did not run in this run, they say that the host has not started yet, ask nothing and
  read nothing. The other status command, `kr shell status`, reads the release's manifest and the
  startup files and creates nothing.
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

| Step | Name for `--skip` | What it does | Question | Default |
| --- | --- | --- | --- | --- |
| 1 | `check` | Reads the system, the program store and whether Git is installed. On a Mac without Git it names `xcode-select --install`. It never blocks. | none | |
| 2 | `path` | Appends one marked block to the startup files of the shell in `$SHELL` so that a new terminal finds `kr`. Already done only when the chosen startup files hold exactly this installation's block: this terminal's search path is no evidence for a new terminal, so the question says in one clause whether this terminal already finds this `kr`, and `--yes` writes the block. | yes | yes |
| 3 | `shell` | Runs `kr shell install`. Skipped when `kr shell status` shows every entry in place. | yes | yes |
| 4 | `startup` | Runs `kr host startup --set standalone`. A start you chose before, `standalone` or `service`, stays as it is. | yes | yes |
| 5 | `network` | Runs `kr host network --join`. When the command does not finish, it prints the command to run later and goes on. | yes | yes |
| 6 | `start` | Runs `kr host restart`, which starts the host's daemon with no session. No session is stopped: the workers keep running, the new daemon finds them again, and a phone's connection closes until it is up. A daemon that already answers is left as it is, and setup says so. Over SSH on a Mac it first says that the Keychain fails from a remote shell. | yes | yes |
| 7 | `login` | On macOS and on a Linux desktop, runs `kr host login-item install`: the host starts when you sign in. | yes | **no** |
| 8 | `boot` | On Linux, where the first start recorded the owner-only directory as the key store, runs `kr host startup --set service --boot`: the user's service manager starts the daemon when it starts itself. A host whose keys are in the system's keyring is not offered it. | yes | **no** |
| 9 | `linger` | After a boot start, reads the lingering setting and, where it is off, runs `kr host linger --enable`: the daemon then starts at boot, not at your next login. It never uses `sudo`; where the system refuses it prints the administrator's command. | yes | **no** |
| 10 | `power` | On a computer with a battery, runs `kr host power --set <choice>`: `mains_only` or `battery_too`, whichever you choose, so that the computer stays awake while an agent works. | yes | **no** |
| 11 | `agents` | For `claude` and `codex` found on the search path, runs `kr skill install --agent <agent> --scope user`. An agent is "already connected" only where its status says installed and lists nothing that no longer matches (a hook element that is missing, an older skill); otherwise the install is offered again. The step says nothing of what the person does next: `kr skill install` says it, once, under "One step is yours:" where it wrote Codex's hook elements (Codex runs them only after you trust them). A run of setup with `--json` reports no next step of the installer; `kr skill install --json` does. | one for each agent | yes |
| 12 | `terminal` | For each supported terminal program that is installed and has no profile, runs `kr host terminal-profile install <terminal>`. | one | **no** |
| 13 | `account` | Reads `kr account show --json`, but only after the host has started. A computer that is signed in and holds the relay's right is "already done" and is not asked; so is one whose host uses another service as its relay, which needs no account. An account that the configuration withholds is never "already done". Where the sign-in would fail until something else is put right, the step is "not done yet" and names that. Otherwise it says what the sign-in is for and asks; on yes it says that the sign-in finishes in the browser, runs `kr account sign-in` without waiting for it, and goes on. After the last step it reads `kr account show --json` once, and that read is the step's outcome. See below. | yes | yes |
| 14 | `pair` | Says how to get the phone app, waits for Enter, then runs `kr pair`. See below. | Enter | |

Before the first step, in a build that holds the address of the update pointer, setup says the
notice's own words: that `kr` reads one small file once a day from the site that served its install
script, what the site sees (the network address the read comes from and the time of the request,
and no other identifier), and the two ways to stop it: the configuration value `updates.check` set
to `off`, or `KR_NO_UPDATE_CHECK=1` in the environment. Where at least one step ran by a yes, or by
`--yes`, setup then records that you were told, and only then may the daily read happen; a run
in which every step was declined or skipped records nothing. Under `--json` setup says none of it
and records nothing.

A step that fails does not stop the run. The run ends with a failure status and each failed step
names the command to run by hand. A step that cannot read what is already done (a status command
that failed) does nothing: it is "not done yet" and names the command to run when you can. The
network step that did not finish is "not done yet" too, and does not fail the run. The summary
lines of each command that changes something are shown as the command writes them.

## Signing the computer in

From another network the phone reaches this computer through the KalaReach relay, and the relay
serves a computer that is signed in to a KalaReach account. The `account` step offers that sign-in.
You can skip it: answer no, or run `kr setup --skip account`. Without an account your phone reaches
this computer only over a direct connection, when both are on the same network. The phone needs no
account of its own.

The step reads `kr account show --json` first, but only where the host has started: where an
identity is recorded, or where the start step of this run started the host. A record of an earlier
run is no evidence. On a computer where no host has started, that read would make the host's
identity, so the step runs no account command and is "not done yet".

A computer that is signed in and holds the relay's right is "already done", and setup asks nothing.
Each of the following leaves the step "not done yet" and starts nothing: a daemon that does not
answer, a configuration that allows no sign-in, a signed-in host that presents no account (an
account that the configuration withholds is never "already done"), an account without the relay's
right, and an answer that setup cannot read. The closing words of the run name what to put right
first, or `kr account sign-in` where that command can work next.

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
  is "already done", and setup says so.
- Setup cannot read the network configuration. The words still say first that the computer is signed
  in, and then name `kr host network` and `kr account show`.

Setup then says in three short sentences what the sign-in is for, and asks. On a computer with no
display, or in a remote shell, it adds the sentence that `kr account sign-in` itself prints for that
case. If you answer yes, setup says in one line, before anything starts, that the sign-in finishes in
the browser and that you come back to this terminal for your phone: setup reads where the sign-in
stands after the pairing, or where the run ends if you skipped the pairing. It then runs `kr account
sign-in` with its input closed and the bound of any command, two minutes. Every line the command
prints reaches the terminal as it writes it: the address to open and, in a remote shell or on a
computer with no display, the sentence with the port forward. The command asks the host's daemon,
which holds the sign-in open and listens for the browser's answer; it opens a browser, or prints
the address to open, and ends. There you type an email address and the code that the mail brings.

Setup waits for nothing and reads nothing from the terminal while the sign-in is open, so a line
that you type goes to the pairing's pause. The step is "not done yet" at that point, with the words
that the sign-in was started and finishes in the browser, or that `kr account sign-in` did not
finish and a sign-in may be open anyway.

After the last step, where setup started a sign-in, it reads `kr account show --json` once. That
holds where the pairing was skipped, stopped or failed, and where `kr account sign-in` itself ended
without success. The read has a line of its own, the step's title with "(read again)", and its
outcome replaces the step's first one, and goes into the record. No read follows a step that was
skipped, declined, blocked or already done, or that `--yes`, `--json` or a session stopped. The
words say only what that read found:

- Signed in, with the relay's right: "signed in", and the step is "done". If the account lacks the
  right, the words above for the configuration stand.
- The sign-in still waits for the browser: finish it there. `kr account show` says where it stands,
  and `kr account sign-in` starts it again. The step is "not done yet".
- The host is finishing the sign-in now: `kr account show` says when it is done. "Not done yet".
- The sign-in ended with no account: `kr account show` says how it ended, and your phone reaches
  this computer only over a direct connection, when both are on the same network. "Not done yet",
  and the closing words name `kr account sign-in`.
- The daemon did not answer: setup cannot tell where the sign-in stands, and the words say to run
  `kr host restart` and then `kr account show`. "Not done yet".
- An answer that setup cannot read: `kr account show` says where it stands. "Not done yet", and the
  closing words name `kr account sign-in`.
- An account that the configuration withholds, and a host that signs in nowhere: the words of the
  first read. "Not done yet".

No sentence depends on a clock, and none promises that the page in the browser still works. A
sign-in that is still open when setup ends stays open until the host ends it.

With `--yes` or `--json`, and inside a KalaReach session, setup stops before the question and
starts nothing: it never opens a browser for nobody. A skipped, declined or "not done yet" step
adds one line to the closing words where `kr account sign-in` can work next: to use your phone from
another network, run `kr account sign-in`. Where another step comes first, the step's own words
are the closing words. Run the sign-in at any time.

## The pairing step

The step prints one line, "Install the KalaReach app on your phone: open
`https://reach.kala.to/tester` on the phone.", and waits for Enter. Only an Enter starts the
pairing, and an Enter is a whole line, one that ends with a line feed. Text that the end of the
input follows with no line feed (a lone `y`, or a space), the end of the input itself (Ctrl-D), a
read error and an interrupt leave the step "not done yet" and start nothing. A question counts an
answer the same way: text with no line feed is no yes and not the default answer, and gives no.
Then it runs `kr pair` as one child that holds this terminal's own input, output and errors, and
reads only the code it exited with: 0 is done; 10 (you cancelled) and 11 (the invitation ended and
you asked for no new one) mean nothing is paired and the step is not done yet, with `kr pair` as
the command to run later; 1 means the outcome is not known, so the phone may be paired, and the
words say to run `kr pair status` to look; every other code is a failure. The word you type and the
value the phone shows are typed in `kr pair`, never in setup: nothing is piped, no pseudo-terminal
stands between, and no output is captured. With `--yes` or `--json`, and inside a KalaReach session (`KR_SESSION` or
`KR_ATTACHMENT` is set), setup stops before the step and prints `kr pair` as the command to run.

A command that outlasts its limit gets a request to end, by its own process number, then five
seconds, then an end by force. Where waiting for a command fails, the command may be collected
already and its number may belong to another process, so setup treats it as ended, says so, and
sends it no signal. Of the output that setup captures to read a status, it keeps the first
megabyte and waits for the end of the pipe for two seconds after the command ended, and not at all
after it was ended by force; an answer whose pipe did not end in that time is a failure, never a
done. The summary lines of an action and the
pairing stream are the command's own and are not limited by setup.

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
  The command turns lingering on only from a setting that it read as off, and records that change
  in the file `host-linger` in the state root, together with which file the login manager made for
  you (its file number and change time; the file also holds the device's number for you to read,
  and it is never compared, since it can change at a reboot). Where the record cannot be made, or
  where the setting cannot be read after the request, the command turns lingering off again, which
  returns it to the state before, says so and fails. Where it cannot do even that, it says that
  lingering may be on with no record and prints `loginctl disable-linger <uid>`. With `--json` the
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

Setup says to open a new terminal only where it wrote a file that a new terminal reads.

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
the block's. `kr host uninstall` removes the block in another part and has to agree on these bytes.

## Options

- `--skip <step>`, repeatable, leaves a step out. A name that is not a step is refused.
- `--yes` asks nothing and gives every question its default answer. A step whose default is no (the
  login item, the boot start, lingering, the stay-awake choice and the terminal profile) does not
  run under `--yes`.
- `--json` is a form of output, not a dry run. It needs `--yes` (`--json` alone is refused, before a `kr` that a package manager
  installed is admitted to its store: a script cannot answer questions) and then does the default-yes steps and prints one document,
  `{"ok": ..., "steps": [{"step", "outcome", "detail"}], "record": {...}}`. Without `--yes`, setup
  needs a terminal to ask in.

## The record

Setup keeps `setup.json` in the host's state directory: the steps whose work stands, each with the
word of its outcome, and the files that hold the block. It is a summary for the person and for
"already done". Nothing removes by it: each integration keeps a record of its own, and a removal
finds the search path block by its two marker lines.

A step that was declined, skipped or failed leaves no entry, and the check leaves none. The record
is written only when at least one step ran by a yes, or by `--yes`, in this run, and holds
something that the record read did not: a run in which every question was declined or every step
was already done writes no record and makes no directory. The record is written through a
temporary file with a name of its own, made exclusively and owner only, synced and then renamed,
and the directory is synced. A state directory that is a link, also where its path ends in a
separator, or that belongs to another user is refused; one that others can use is tightened to
owner only, and setup says so. A record of a newer format, and a record larger than 64 KiB whose
format cannot be read, are never rewritten: setup says so and keeps them as they are. A record that
cannot be used otherwise (damaged, a link) is said with its path and treated as absent. Only a
success word of a step counts as done. A record that could not be written is said, with its path
and the cause, in the closing words, and the closing line "Setup is done." is held back. Each step
has already said its own outcome by then, "done" included. Under `--json` the same failure is in
`record.failure`, and `ok` is false.

A status answer that lacks a field which its step needs, or that is an empty object, is not
"nothing chosen": the step is "not done yet" and changes nothing, also under `--yes`. The start
step also reads the state of the host's configuration document, and a state that cannot be read
leaves the step "not done yet".

## Limits of this build

These limits stay in the first tester build. A folder that a process of the same account swaps
between the check and the creation can direct where the first, empty file is made; the opened file
is refused before any block is written, and no other account can do it in a home with the usual
access modes. The same holds for the directory of the record: handles for every step are a rework.
A host identity that disappears during a run is not noticed. After the end by force setup waits for
the command with no bound of its own: if the end cannot take effect, setup waits. A reader thread
that holds a command's output stays until its pipe closes, and setup ends soon after. No check starts a real new login
shell. The terminal and the process runner of setup have no case beyond the reader of answers.
