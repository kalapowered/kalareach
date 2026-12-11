# `kr setup`: the host's guided first run

In a few words, `kr setup` is meant to get a just installed host ready to be used. It runs almost
unattended. In a terminal, setup reads what is already done, prints the list of what this run will
do, and asks once: `Press Enter to go on, or Ctrl-C to stop.` The answer to that question is used
for every item of the list of things it will do, which it prints before reading. Only an empty line
goes on, and after that setup asks no more questions of its own. If there's nothing to do, no list is
printed, nothing is asked and nothing is done, but a read that failed and hides a line is said in one
line. Each step that changes something says so in one short line, except the start choice and the
network join, which say nothing when done. A step that found its work done, or had none, says nothing. Setup runs the program's own commands
(`kr shell install`, `kr host startup`, `kr host network`, `kr skill install`,
`kr account sign-in`, `kr pair`) and changes nothing that a command of its own would not change.

## The opening

The list contains a line for each step that the run needs to take in order to do the work that this
system has and that is not done yet; some steps share a line (the path and the shell, the start
choice and the starts, the boot start and lingering, the sign-in and the pairing). The run takes
only the steps that the list names, in the order of the steps: a start choice that the start line
names is made before the network is joined, which the list names first. The lines are:

```
KalaReach setup will:
  - put kr on your search path and into your shell
  - join the network, so that your phone can reach this computer
  - start KalaReach now, and each time you sign in
  - keep this computer awake while an agent works (mains power only)
  - connect Claude Code and Codex (adds KalaReach's hooks to their settings)
  - sign this computer in, then pair your phone (it can then control this computer's terminals)
Press Enter to go on, or Ctrl-C to stop.
```

The first line names only the half that the run does: `put kr on your search path` or `put kr into
your shell`. The start line names each start that this run makes: now, each time you sign in, and each time this
computer starts. It reads one of these:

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

The agents line names only the agents that are left to connect: `connect Claude Code (adds
KalaReach's hooks to its settings)` or `connect Codex (adds KalaReach's hooks to its settings)`. The
last line names the sign-in only where this computer has to sign in, and the pairing only where no
device is paired or the devices are read only after this run starts the host. It reads `sign this computer in`, or `pair your phone (it can then control this
computer's terminals)`, or both as shown above.

Where setup cannot read which devices are paired, the list has no pairing, and the line `Setup could
not read which devices are paired, so it starts no pairing.` stands under it, also where there is no
other line. Where a daemon answers and the account cannot be read, `Setup could not read this
computer's account, so it starts no sign-in.` stands too. The first error line of the failed read
comes before each. Where this run starts
the host, the devices are read after the start, and the list keeps the pairing.

Queued keys do not answer it. Keys that you typed while the installer ran stay in the terminal's
queue; setup discards them directly before the prompt and reads its one line from the controlling
terminal, never from standard input. You should type a blank line; anything else will result in the
last line of the prompt being re-displayed. At the end of the input or after a read error setup
changes nothing and says `Nothing was changed. Run kr setup when you are ready; kr setup --help
names each step's own command.` At any moment during a setup, you may type a Ctrl-C to end the setup
and the command that it is running. Whatever has already been done stays done. A run without `--yes`
needs a controlling terminal for its Enter and a terminal for its output; standard input need not be
a terminal. Without them setup does nothing and says `setup waits for your Enter before it starts,
so it needs a terminal: run it in one, or add --yes`.

A step whose work an earlier run of setup did, and which is absent now, was turned off by you: the
run does not do it again and the list has no line for it. This covers the path, the shell, the
login item, the boot start, lingering and the power step. An agent that was installed later is
connected by a later run. The power step does not act where your own command set a value, whatever
the value.

## What it never does

- It does not run as root. Run as root, it says so, changes nothing, and fails. The refusal comes
  before a `kr` that a package manager installed is admitted to its store. The files it writes are
  the files of the account that runs it.
- It does not run on a system without a host. The host runs on macOS and on Linux.
- It starts nothing by itself at login or at boot, turns lingering on and changes the sleep policy
  only in a run at a terminal, where the Enter at the opening is the yes. Under `--yes` and `--json`
  the answer to each of those four steps is no. A step that the list did not name changes nothing,
  and says so: ``this run did not list it, so nothing was changed; run `<the step's own command>`
  to do it``. The sign-in and the pairing name their own command in words of their own.
- It never suggests automatic login. A Mac host serves only while someone is signed in.
- It writes the startup file's block only in the person's home folder, and it follows no link that
  leaves it. A link whose target is missing is refused, not followed. The one other file it writes,
  the record, is in the host's state folder, which `KR_STATE_DIR` or `XDG_STATE_HOME` can put
  outside the home folder; the record is checked for its owner and for links, not for the home
  folder.
- In fact, it writes nothing before the Enter at the opening, with one exception that is not
  setup's own: a `kr` that a package manager installed is admitted to its store by its first
  command, before setup starts. Furthermore, a stop at the opening, or a run in which every step is
  skipped or already done, on a host with no record, creates no file, no directory and no record:
  the record is kept only when at least one step ran in this run. A status command that would create
  the host's identity (`kr host startup`, `kr skill status` and `kr host power` do) is not run where no identity is
  recorded yet. On Linux the boot and lingering steps read `kr host startup` too. But if no identity
  has been recorded yet and if the start step has not yet been run in the current run, the boot step
  will say that the host has not started yet and neither step will read anything. However, the other
  status command, `kr shell status`, will read the manifest of the release and the startup files
  without creating anything. Where no identity is recorded and this run starts no host, the list has
  no boot start, lingering or power line, and the power step reads nothing.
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
| 2 | `path` | Appends one marked block to the startup files of the shell in `$SHELL` so that a new terminal finds `kr`. Already done only when the chosen startup files hold exactly this installation's block: this terminal's search path is no evidence for a new terminal. | runs | runs |
| 3 | `shell` | Runs `kr shell install`. Skipped when `kr shell status` shows every entry in place. | runs | runs |
| 4 | `startup` | Runs `kr host startup --set standalone`. A start you chose before, `standalone` or `service`, stays as it is. | runs | runs |
| 5 | `network` | Runs `kr host network --join`. When the command does not finish, it prints the command to run later and goes on. | runs | runs |
| 6 | `start` | Runs `kr host restart`, which starts the host's daemon with no session. No session is stopped: the workers keep running, the new daemon finds them again, and a phone's connection closes until it is up. A daemon that already answers is left as it is, and the step says nothing. Over SSH on a Mac it first says that the Keychain fails from a remote shell. | runs | runs |
| 7 | `login` | On macOS and on a Linux desktop, runs `kr host login-item install`: the host starts when you sign in. A status that cannot be read is no work: the step says so and installs nothing. | runs | **no** |
| 8 | `boot` | On Linux, where the first start recorded the owner-only directory as the key store, runs `kr host startup --set service --boot`: the user's service manager starts the daemon when it starts itself. A host whose keys are in the system's keyring does not get it. | runs | **no** |
| 9 | `linger` | Reads the setting after a boot start, and if not set, uses `kr host linger --enable`. This will cause the daemon to start when the computer boots, as opposed to when you log in. It never uses `sudo`. Where the system refuses, it prints the administrator's command. The list names this step and the boot start together, and the run takes both or neither. | runs | **no** |
| 10 | `power` | On a computer with a battery, runs `kr host power --set mains_only`, so that the computer stays awake while an agent works, on mains power only. It is never set to `battery_too` during setup, but it is set by `kr host power`. Once you set it, it stays set. If it cannot be read during setup, it is left alone and a message is given saying it could not be read. Where no host has started and this run starts none, it reads nothing and says so. | runs | **no** |
| 11 | `agents` | For `claude` and `codex` found on the search path, runs `kr skill install --agent <agent> --scope user`. An agent is "already connected" only where its status says installed and lists nothing that no longer matches (a hook element that is missing, an older skill); otherwise the install runs again. For Claude Code the run says `Claude Code is connected.`; for Codex it says `Codex is connected. Open Codex once and trust its hooks.` The installer's own lines show only where it fails; under `--yes` they show as it runs. If the setup command is run with `--json`, the installer will not report a next step, but `kr skill install --json` will. | runs | runs |
| 12 | `account` | Reads `kr account show --json`, but only after the host has started. A computer that is signed in and holds the relay's right is "already done"; so is one whose host uses another service as its relay, which needs no account. An account that the configuration withholds is never "already done". Where the sign-in would fail until something else is put right, the step is "not done yet" and names that. Where a daemon answers and the account cannot be read, the opening says so and the step starts no sign-in. Otherwise it starts `kr account sign-in` with no question and waits until you are signed in, up to ten minutes. See below. | runs, waits | stops |
| 13 | `pair` | Only where no device is paired: says how to get the phone app and runs `kr pair` at once. Where the list of devices cannot be read, it starts no pairing. Where no daemon runs and this run starts none, it reads no list and says so. See below. | runs | stops |

The terminal profile is not a step of setup. `kr host terminal-profile install` stays a command for
you to run. A `setup.json` of an earlier run that names the `terminal` step is still read.

In a build that holds the address of the update pointer, setup says the notice's own words: under
the list, above the prompt, and in a run with no list before the first step. They say that `kr` reads one small file once a day from the site that served its install
script, what the site sees (the network address the read comes from and the time of the request,
and no other identifier), and the two ways to stop it: the configuration value `updates.check` set
to `off`, or `KR_NO_UPDATE_CHECK=1` in the environment. Where at least one step ran, setup then
records that you were told, and only then may the daily read happen. A run in which every step was
skipped or already done records nothing. Under `--json` setup says none of it and records nothing.

A step that fails does not stop the run. The run ends with a failure status. The failed step will be
indicated, along with the command needed to run it manually. A step that cannot read what is already
done (a status command that failed) does nothing: it is "not done yet" and names the command to run
when you can; the first line that the command wrote on its errors comes before those words. The network step that did not finish is "not done yet" too, and does not fail the run.
Output from commands that alter state will be suppressed, unless the command fails. (In that case,
its output and its errors will be printed, up to the first megabyte of each, and a failure document
as its message.) If the command completes successfully, nothing will be printed. Instead, setup will
print a single line summarizing what it did, except for the start choice and the network join. If the `--yes` option
is given, the command's output will be printed as it is produced.

## Signing the computer in

From another network the phone reaches this computer through the KalaReach relay, and the relay
serves a computer that is signed in to a KalaReach account. The `account` step starts that sign-in.
You can skip it with `kr setup --skip account`. Without an account your phone reaches
this computer only over a direct connection, when both are on the same network. The phone needs no
account of its own.

The step reads `kr account show --json` first, but only where the host has started: where an
identity is recorded, or where the start step of this run started the host. A record of an earlier
run is no evidence. On a computer where no host has started, that read would make the host's
identity, so the step runs no account command and is "not done yet".

A computer that is signed in and holds the relay's right is "already done", and setup starts
nothing. Each of the following leaves the step "not done yet" and starts nothing: a daemon that does not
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
  is "already done", and setup says nothing.
- Setup cannot read the network configuration. The words still say first that the computer is signed
  in, and then name `kr host network` and `kr account show`.

Setup starts the sign-in with no question. On a computer with no display, or in a remote shell, it
first says the sentence for that case: forward the port from the machine that has the browser, and
open the address there. It then runs `kr account sign-in` with its input closed and the bound of any
command, two minutes. What the command prints is held, as for every command that changes something:
it shows only where the command fails, with both of its streams, and a failure shows its own
sentence. The command will launch a browser, or print the address, and terminate; setup holds what
it prints and gives you the address itself. Simply enter your email address in the browser, and you will receive an email with a
code that you can enter. Note that the email will not be sent until you press the button on the
page.

Setup then says one of these, and waits unless the last says otherwise:

- Where a page opened and you can see it: `Sign in on the browser page that opened. Setup goes on
  when you are signed in.`
- If that is not the case, a message like the following will be displayed: `Open this address in a
  browser to sign this computer in: <address>` Then it says `Setup goes on when you are signed in.`
  This form of operation is also chosen if there is no display on the computer where you are trying
  to sign in (e. g. when you are operating a remote shell), or if the attempt to start a browser
  does not give a positive answer (e. g. because there is no display).
- Where the command failed, was ended at its limit, or its answer is not the one that setup
  expects, setup has no address. Once a read shows the sign-in waiting for the browser, setup says
  ``A sign-in is open, but setup has no address for it. Run `kr account sign-in` for a new one, then
  `kr setup` again.`` and does not wait. Once a read shows it finishing, setup says `Setup goes on
  when you are signed in.` and waits.

The first two lines are displayed prior to the first read. While the sign-in is open, the setup
reads the output of the command `kr account show --json` with two seconds between reads. The setup
continues when either the sign-in is no longer open or ten minutes have elapsed. No read starts
with less than one second of the ten minutes left. A read that is still open then is ended, and
setup waits no more than two seconds for that. Where the sign-in is still open after ten minutes, setup goes on to the next step, and the
closing words say once that the sign-in is still to do. The pairing code is not displayed while the
setup is waiting for the sign-in. When you are signed in setup says `This computer is signed in.` No
read of setup's own follows the last step; the daily update read can follow a run that took a step. The words say only what the last read found:

- Signed in, with the relay's right: "signed in", and the step is "done". If the account lacks the
  right, the words above for the configuration stand.
- The sign-in still waits for the browser after the ten minutes: finish it there. `kr account show`
  says where it stands, and `kr account sign-in` starts it again. The step is "not done yet".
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

None of these sentences promises that the page in the browser still works. The sign-in is the
host's: `kr account sign-in` has ended by the time setup waits, and setup only reads where the
sign-in stands. A sign-in that is still open when setup ends, at the end of the ten minutes or by
Ctrl-C, stays open until the host ends it.

With `--yes` or `--json`, and inside a KalaReach session, setup stops before the sign-in and starts
nothing: it never opens a browser for nobody. A skipped or "not done yet" step adds one line to
the closing words where `kr account sign-in` can work next: to use your phone from another network,
run `kr account sign-in`. Where another step comes first, the step's own words are the closing
words. Run the sign-in at any time.

## The pairing step

This step will only be run if no devices are paired with the host. Setup reads the host's devices
with `kr device list --json` once, when it makes the list; where this run starts the host, it reads
them after the start. Where a device is paired the list has no pairing line, except where this run
starts the host: there the step is "already done" after the read that follows the start. More
devices are paired by `kr pair`. Where no daemon runs and this run starts none, setup reads no list:
the step says so and starts no pairing. Where the list cannot be read (the command fails, or
its answer is not the list of devices), the opening says `Setup could not read which devices are
paired, so it starts no pairing.` No pairing starts, and the step is "not done yet". A read after
the start that fails says the same, with `kr pair` as the command to run.

If you don't already have a device paired, instead of waiting for you to press enter, setup will
print `Get the app on your phone: reach.kala.to/tester` and then run `kr pair` at once. It comes
after the sign-in's wait. The wait ends as soon as the sign-in is no longer open: you are signed in,
it ended without you, or setup cannot tell where it stands. It ends after ten minutes too, when the
sign-in may still be open. The pairing follows each of them. `kr pair` will read from the same
terminal that setup would have read enter from (falling back to standard input if it cannot open the
terminal). `kr pair`'s output and errors will go to setup's own output and error streams. Setup reads only the code
that `kr pair` exited with: 0 means `kr pair` completed successfully and you're done. 10 means you
cancelled `kr pair`, or 11 means the pairing invitation ended and you chose not to create a new one;
in either case, you don't have a device paired yet, so you're not done with this step of setup. You
can run `kr pair` later to pair a device. 1 means `kr pair` was not able to determine its own outcome,
but it's possible your phone is now paired. You can run `kr device list` to see. Any other
exit code means `kr pair` failed. setup will not capture `kr pair`'s output, nor will it interpose a
pseudo-terminal between you and `kr pair`.

`kr pair` asks for no word. On a host with no owner yet it issues the invitation at once, draws the
QR picture first and prints, directly above the code line, `This computer has no owner yet. The
device that you approve becomes its owner, with full control until you revoke it.` The one value
that you type is the verification value that the phone shows, typed in `kr pair`, never in setup; a wrong value is
refused, and four wrong values deny the device.

With `--yes` or `--json`, and inside a KalaReach session (`KR_SESSION` or `KR_ATTACHMENT` is set),
setup stops before the step and prints `kr pair` as the command to run.

A command that outlasts its limit gets a request to end, by its own process number, then one
second, then an end by force. A command's limit is two minutes, and the pairing's is thirty minutes. The
time-limit is a deadline: setup returns within two seconds of it, with the output that it has read
by then. A command that is still there after the end by force is left to a thread that collects it
when it ends, and setup goes on. A program that cannot start, and a reader that cannot be made,
are failures that say the system's reason. Where waiting for a command fails, the command
may be collected already and its number may belong to another process, so setup treats it as ended,
says so, and sends it no signal. Of the output that setup holds or captures, it keeps the first
megabyte of each stream (of a read's errors, only their first line, cut at 200 characters, and only
where the read failed); after the command has ended on its own it will wait for two seconds, at
most, for its pipes to close, both together, but after an end at the limit it will not wait at all;
if, when it gives up waiting, the output pipe has not closed, setup will consider the answer to have failed and not to have been done. Under `--yes` the
lines of an action are the command's own, as are the pairing's lines at a terminal, and setup does
not limit them.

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
  `loginctl show-user <uid> --property=Linger --value` and, in a run at a terminal, runs `kr host linger --enable`,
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
  awake. In a run at a terminal, setup runs `kr host power --set mains_only` once the daemon runs:
  awake on mains power only. This will set your computer to stay awake only when plugged into mains
  power. A value that you set with `kr host power` stays, whatever it is. Where setup cannot read
  the power setting, it leaves the setting as it is and says that it could not read it.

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
the block's. [remove.md](remove.md) shows how to take the block out by hand.

## Options

- `--skip <step>`, repeatable, leaves a step out. A name that is not a step is refused.
- `--yes` shows no opening and asks nothing. It keeps the answer no for the four steps that start
  by themselves or change power (the sign-in start, the boot start, lingering and the stay-awake
  choice). It stops before the sign-in and the pairing. A run at a terminal takes each of them that
  its list names. A run without `--yes` requires a controlling terminal to press Enter, and a
  terminal to write to.
- `--json` is not a dry run but a form of output. It requires `--yes`, and without `--yes` refuses
  to run (`--json` alone is refused, before a `kr` that a package manager installed is admitted to
  its store). With `--yes`, it does what `--yes` does, and additionally prints a single JSON document
  of the form `{"ok": ..., "steps": [{"step", "outcome", "detail"}], "record": {...}}`.

## The record

Setup keeps `setup.json` in the host's state directory: the steps whose work stands, each with the
word of its outcome, and the files that hold the block. It is a summary for the person and for
"already done". Nothing removes by it: each integration keeps a record of its own, and a removal
finds the search path block by its two marker lines.

A step that was declined, skipped or failed adds no entry and keeps the one it had, and the check
leaves none. The record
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

A status answer that lacks a field which its step needs, or that is an empty object, is not
"nothing chosen": the step is "not done yet" and changes nothing, also under `--yes`. The startup
step also reads the state of the host's configuration document, and a state that cannot be read
leaves the step "not done yet".

## Limits of this build

These limits are nevertheless present in this first tester build. A folder that a process of the
same account swaps between the check and the creation can direct where the first, empty file is
made. The opened file is refused before any block is written, and no other account can do it in a
home with the usual access modes. The same holds for the directory of the record: handles for every
step are a rework. A host identity that disappears during a run is not noticed. A command that is
still there after the end by force is left, and setup goes on: it collects the command when it ends.
A reader thread that holds a command's output stays until its pipe closes, and setup ends soon
after. No check starts a real new login shell.
