# Remove KalaReach from a computer

This page lists the steps that take the host, and what `kr setup` and you added, off a macOS or a
Linux computer. It does not cover Windows. You do the steps by hand, in order. Each command acts on
its own, so you are the check between them. The page does not promise that nothing is left: its
last section, "What stays", says what stays.

**One rule:** stop at a step that fails or that names something it left. Keep the programs and
their records until you have resolved it, because the later steps need them. A command that fails
twice also stops you: report what it printed and go no further.

Before you start:

- Run every step in a terminal that is not a KalaReach session, as the user that set the host up,
  not as root. The entries are in that user's home folder and service manager. Where the KalaReach
  profile is your terminal program's default, each new window is a session: use a window of another
  profile of the program, or an SSH login.
- The page gives no command that removes a folder. Steps 11 and 12 name the two folders and say
  how to know each one; you remove them with your own tools.
- A variable can move a folder from its default place. The state folder follows `KR_STATE_DIR` and,
  on Linux, `XDG_STATE_HOME`. The runtime folder follows `KR_RUNTIME_DIR` and, on Linux,
  `XDG_RUNTIME_DIR` (on macOS it lies under `TMPDIR`, and where that variable is not set it is
  `/tmp/kalareach-` followed by your user number). The store of programs follows `XDG_DATA_HOME` on
  Linux, and no variable on macOS.
- Where your computer has a second installation, or a folder that a variable moved, follow the
  folders that step 1 gave you, in the environment that you are removing, and no other folder.

## 1. Read and keep what the later steps need

```
command -v kr
kr host paths
```

These commands read and change nothing. Write down every answer below: `kr` itself is gone at the
end, and later steps name these answers.

- `command -v kr` prints the path of the `kr` that you run.
- `kr host paths` prints the runtime folder (after "Runtime files:") and the state folder (after
  "State:").
- The store of programs: no command of `kr` prints it. Where the path from `command -v kr` ends in
  `current/bin/kr`, the store is the folder above `current`. Otherwise it is at its default place:
  `~/Library/Application Support/KalaReach/host` on macOS, and on Linux `kalareach/host` in your
  data folder (`XDG_DATA_HOME`, else `~/.local/share`).
- The identity of this host: open the file `environment-id` at the top of the state folder and
  write down its text. This host's items in the key store begin with it (step 12).
- The files that hold the search path lines: open `setup.json` in the state folder, where it
  exists, and write down the files that it lists after `path_files`. Setup changed those files
  (step 10).

## 2. Make sure the host runs

```
kr list
```

The steps that ask the host (3, 4 and 5) need a host that runs. Where `kr list` says that no host is
running, start one:

```
kr host restart
```

Where `kr host restart` says that no start is chosen, run `kr host startup --set standalone` first.

## 3. Close the sessions

`kr list` shows the open sessions. Close each one with `kr close` and its number from the list: type
the number that `kr list` shows for it. A close can answer before the session has ended, so run
`kr list` again. Do this up to three times; if a session is still listed after the third run, stop
and report what `kr list` printed. A window that a terminal profile opened is a session too: `kr
close --idle` closes each one that has no window attached, sits at its shell's prompt with nothing
running under it, and is at least a minute old, so run it before the list. A session it leaves, such
as one still attached to a window, is closed with `kr close` and its number.

```
kr close --idle
kr list
```

## 4. Take the agents' entries out

`kr setup` can connect `claude-code` and `codex`, for your user. Run the pair for each one:

```
kr skill status --agent claude-code --scope user
kr skill remove --agent claude-code --scope user
kr skill status --agent codex --scope user
kr skill remove --agent codex --scope user
```

`kr skill remove` asks the running host to remove the recorded entries, which is why this step
comes before the host stops. It has no record of an entry that you wrote yourself.

Check what the removal command kept. Hooks you changed or that the host cannot account for may
still run. If the outcome is unknown, check the status before trying again. If the removal was
interrupted, run the command again while the host is running.

Open each agent's settings file and look for an entry that still runs `kr agent hook` or names
the product's server. Take that entry out by hand and change nothing else there.

You may have connected another agent (`opencode`, `gemini-cli`, `kimi-code-cli` or `qoder-cli`), or
connected an agent for one project with `--scope project`. Use the same pair with that agent's name;
for a project, run it in the project's folder.

## 5. Sign out

```
kr account sign-out
```

It signs this host out of the managed account service. It needs the running host. It ends the
sign-in, which takes this computer off your account's list. If it says that the service could not be
told, the computer can stay on the list until the daemon tells the service at a later start: remove
the computer in an app. Where you also signed in at a storage service that you run,
`kr account sign-out --storage` ends that sign-in; only the managed account lists computers.

## 6. Take the terminal profile out, then stop the host

```
kr host terminal-profile remove
```

It puts each terminal program's earlier default back first, then takes out the profiles that `kr`
wrote, and only those. It leaves a profile that was changed and a profile that you made the default
yourself, and says so. A program that rewrites its settings when it quits (Terminal, iTerm2 and
Konsole) makes the removal wait while it runs: quit it, and the host, which still runs, makes the
change. The host looks for a quit every 5 seconds, so keep the program closed for at least 10
seconds: one that starts again before the next look is not seen to have quit. A host that runs with
folders of its own (a variable moved its state or runtime folder, see the start of this guide) makes
no such change: `remove` says so and records the removal, and once the program has quit you run `kr
host terminal-profile apply` in the same environment. Then check that it did, from a terminal
program that has no change waiting or from an SSH login, since a window of the program that is
waiting would start it again:

```
kr host terminal-profile status
```

Repeat it until no program shows a `pending:` line. A program whose profile is still its default
after the keys were put back (a default that you made yourself) keeps the profile and shows no
`pending:` line. A removal that you ran and that was not made later said so; one that the host made
after a wait wrote that to the host's log. Choose another default in the program, then run `kr host
terminal-profile remove` again. Where `remove` refused because no host runs, it
recorded the removal: run `kr host restart`, and the host makes it when the program quits, or quit
the program and run `kr host terminal-profile apply` in another terminal application or an SSH
login, and check again.
Do not go on while a change is pending, because a default that names a deleted `kr` breaks every
new window. `remove` takes `--dry-run`, which shows what would change and writes nothing. A window of the profile
that you opened after step 3 is a session that step did not close: run `kr close --idle` again once
the profile is out, and close a session it leaves with `kr close` and its number.

A person whose profile is broken and who has no `kr` left has another way back. `kr host
terminal-profile install` and `kr host terminal-profile status` print, for each program whose
default the profile is, the command that puts the earlier default back with no `kr` (`undo` in the
JSON documents). Quit the program first, because a program that runs writes its settings again when
it quits and would make the profile its default again. Then run the command in an SSH login or on a
text console. The key each one sets:

| Program | Command | Domain or schema | Key |
| --- | --- | --- | --- |
| Terminal | `defaults write` | `com.apple.Terminal` | `Default Window Settings` and `Startup Window Settings` |
| iTerm2 | `defaults write` | `com.googlecode.iterm2` | `Default Bookmark Guid` |
| GNOME Terminal | `gsettings set` | `org.gnome.Terminal.ProfilesList` | `default` |
| Ptyxis | `gsettings set` | `org.gnome.Ptyxis` | `default-profile-uuid` |
| Konsole | a line to set | `[Desktop Entry]` of `konsolerc` | `DefaultProfile` |

A key that held nothing before is deleted (`defaults delete`) or its line is removed.

Then stop the host:

```
kr host stop
```

It refuses inside a KalaReach session; this is why you run these steps outside one. It stops the
host's control daemon, and says when a terminal profile change is still pending. It does not end
sessions, so step 3 comes first. A stop can report a successor daemon: run it again, up to three
times; if the third run still reports one, stop and report what it printed. Then run `kr list` once
more: it must say that no host is running.

## 7. Take the start at login or at boot out

```
kr host startup --clear
kr host login-item remove
```

- `kr host startup --clear` removes the service definition that `kr` wrote and, on Linux, the link
  that started it at boot. It leaves a definition or a link that was changed since `kr` wrote it, and
  says so.
- `kr host login-item remove` removes the login item that `kr` wrote (a launch agent file on macOS,
  an autostart entry on Linux) and only that file. Run it where you installed a login item.

On Linux only, run these two commands where setup turned lingering on; a Mac has no lingering, and
`kr host linger` stops there with an error:

```
kr host linger --disable
kr host linger
```

`kr host linger --disable` turns lingering off only where the host's own record says that it turned
it on and nothing has changed it since. Otherwise it changes nothing and says so. Where lingering is
on and the record cannot say who turned it on, `loginctl disable-linger` is your own decision, and
it holds for the whole account. `kr host linger` then shows whether lingering is still on: keep that
answer for step 9.

Read the last lines of each command and resolve what they name before the next step.

## 8. Take the shell entries out

```
kr shell remove
```

It deletes the marked entry from each shell's startup file, and nothing else. It leaves an entry
that it has no record of, and says so. It takes `--dry-run`, which shows what would change and
writes nothing. Read its last lines and resolve what they name before the next step.

## 9. Restart, then check that nothing runs

The system's service manager keeps a job that it already loaded until the manager itself ends, and
a logout does not always end it. Restart the computer where lingering is still on (step 7 showed
it): the user manager outlives a logout. Restart it on a Mac too: a host with headless sessions
loads its entry into the background domain, which a logout does not end. On Linux where lingering
is off, log out of every login of this user and in again; one login that stays open keeps the
manager. A logout alone never clears the way to step 11. This page gives no command of the service
manager.

After the restart, or the logout, run this in a new terminal:

```
kr list
```

It must say that no host is running. Step 3's last `kr list` showed that no session was open, and a
restart ends every program of this user that still ran. Run it in each environment that you used
with these programs: a login with its own `KR_STATE_DIR`, a container, and any other. If a host
shows, stop here, end it with steps 3 and 6, and run this check again; if it still shows after the
second try, stop and report what it printed. Do not go on to step 11 until nothing runs anywhere.

## 10. Take the search path lines out

`kr setup` added one block to the startup file of your shell, so that `kr` is on the search path.
No command removes it. Setup recorded the files that hold it: they are the files that step 1 wrote
down from `path_files`. The files that setup writes by default are `~/.zshrc` (inside `ZDOTDIR`
where that is set) for zsh, `~/.bashrc` and the login file (the first of `~/.bash_profile`,
`~/.bash_login` and `~/.profile` that exists) for bash on Linux, the login file alone for bash on
macOS, and `~/.config/fish/config.fish` (inside `XDG_CONFIG_HOME` where that is set) for fish. Where
`ZDOTDIR` or `XDG_CONFIG_HOME` is set in your terminal now, look in that folder too, and in the one
that it named before. This search shows each block with the line after it; add every file from
step 1 and from those folders to its list:

```
grep -n -A2 -F '# >>> kalareach: kr on the search path >>>' ~/.zshrc ~/.bashrc ~/.bash_profile ~/.bash_login ~/.profile ~/.config/fish/config.fish
```

"No such file" for a file that you do not have is expected. Any other error means that the file was
not read.

The product's part of a block is three lines: the opening mark, one line that adds the folder of
`kr` to the search path, and the closing mark. In bash and zsh the block reads as follows, where
`/FOLDER` stands for the folder that holds `kr`. These are lines in a file, not commands:

```text
# >>> kalareach: kr on the search path >>>
case ":$PATH:" in *":/FOLDER:"*) ;; *) export PATH="/FOLDER:$PATH" ;; esac
# <<< kalareach: kr on the search path <<<
```

In fish the middle line is this one. It is a line in a file, not a command:

```text
contains -- "/FOLDER" $PATH; or set -gx PATH "/FOLDER" $PATH
```

Delete those three lines from each file that holds them, and nothing else. A line of your own
between the marks stays.

## 11. The programs' folder

Before this step, quit the KalaReach desktop application and stop every agent that still runs a
KalaReach helper. Each makes the state folder again, with a new identity, if it runs after step 12.

While `kr` is still there, check once more that no terminal profile change is pending, because a
default that names a deleted `kr` breaks every new window:

```
kr host terminal-profile status
```

No program may show a `pending:` line or a profile that `kr` wrote. Where one does, run
`kr host terminal-profile remove` again and, once the program has quit,
`kr host terminal-profile apply`, then check again.

Where you installed `kr` with a package manager, remove the package first, with the manager's own
command. A package manager's `kr` also made your own store at its first command, so the store goes
too, after the package; a `kr` command that you run between the two makes the store again. This page
names no folder of a package manager.

The store is the folder that step 1 kept. It holds `install.json` at its top, written by `kr`, and
`current`, `versions` and `roots` below it. You know that a folder is the store when it holds
`install.json`; where the folder that step 1 kept does not, it is not the store, and you remove
nothing. Every release folder in the store is sealed against writing: give yourself write access
to those folders first, with your own tools. Remove this folder with your own tools if you want it
gone, and only if it is the folder that step 1 kept.

The store serves every installation of this user. A second installation, such as one with its own
state folder, runs its programs from it, loses them with it, and then has start entries that call
programs that are gone. Remove the store only where no installation of this user is to stay.

## 12. The state folder and the keys

Do this only if you want the data gone. The state folder holds what the host kept, among it the
host's identity and the records of your sessions, and its removal cannot be undone. It is the
folder that step 1 printed after "State:". By default it is `~/Library/Application Support/KalaReach`
on macOS, which also held the store, so step 11 comes first, and `~/.local/state/kalareach` on
Linux. You know that a folder is the state folder when it holds `environment-id` at its top, the
file that only the product's own programs write there; where the folder that step 1 printed does
not, it is not the state folder, and you remove nothing. Remove this folder with your own tools if
you want it gone, and only if it is the folder that step 1 printed.

A state folder that was moved into a folder that holds other things, your home folder for one, is
never removed whole. This page cannot list the files and folders that the host writes in a state
folder: several parts of it write there, and a later release can add more. Leave such a folder as
it is.

**The runtime folder** gets no removal here. It holds sockets and locks and no data of yours. On
macOS it lies under `TMPDIR`, or is `/tmp/kalareach-` followed by your user number where that
variable is not set, and the system empties it over time. On Linux it lies
under `XDG_RUNTIME_DIR`, which the system clears; where that variable is not set, and under WSL, it
is `~/.cache/kalareach/run`, which nothing clears. `kr host paths` named it. Remove it with your
own tools if you want it gone.

**The configuration folder** gets no removal here. On Linux, for an installation at its default
place, the configuration documents are in `environments` below `kalareach` in your configuration
folder (`XDG_CONFIG_HOME`, else `~/.config`). Where `KR_STATE_DIR` is set, and on macOS, they are in
the state folder and go with it. Look into the configuration folder and remove it with your own
tools.

**The keys.** On a Linux host without a system keyring, the keys are files in a `secrets` folder
below the state folder, and go with it. Where the host kept its keys in the system's key store,
they stand there as items under the service name `KalaReach`. This host's items begin with the
identity that step 1 kept, the text of `environment-id`, so that you can choose them by name. The
store can also hold a key that you gave the host for voice calls at a provider. Removing the state
or an item does not take that key back at the provider: revoke it there too. The two commands below
remove the items of every KalaReach installation of this account, not only this host's, test
copies included. Run one of them only if this host is the only KalaReach installation that ever
ran as this user. Where you are unsure, leave the items, or choose them by name as the last
paragraph says.

On macOS, this command removes one item for each run. Run it until it says that it found none. A
host can hold more than ten items; if the twentieth run still finds one, stop, and remove the rest
by name in the key manager, as the last paragraph says:

```
security delete-generic-password -s KalaReach
```

On Linux, run this:

```
secret-tool clear service KalaReach
```

To remove one key and leave the others, open the system's key manager and search for `KalaReach`,
or for the identity that step 1 kept. On macOS the account of an item is the key's name; on Linux
the `username` attribute is. `kr` prints no list of the names, and `secret-tool search` prints the
secrets themselves, so this page gives no command for it.

## Where you stand after each group of steps

- After steps 1 to 3 nothing is removed. A host runs, perhaps one that step 2 started, and the
  sessions that you closed are closed. Nothing needs to be put back.
- When you have performed steps 4 through 6, the host is signed out and the daemon is stopped.
  The terminal profile is out, and each terminal program's earlier default is back.
  Setup respects a recorded user removal. If you want to reconnect, start the host and [install
  the tools explicitly](setup.md#agent-connections) for each agent that you want to use. Then,
  sign in again. If you have not done step 7, the login item or service starts the host at the
  next login.
- After steps 7 to 10 nothing starts the host, the shell has no entries from `kr`, and `kr` is off
  the search path, though its programs are still in the store. `kr setup` puts these back; call
  `kr` by its full path to run it.
- After step 11 the programs are gone and the state stays. A new install, before step 11, refuses
  while the store has a current release; after it, it puts the programs back and finds the old state
  and identity. It does not put back setup, sign-in or what you removed.
- After step 12 the state is gone. A new install is a new host with a new identity, and `kr setup`
  starts again.

## What stays

- The phone keeps this computer in its "Computers" place until you forget it there.
- The service keeps the account's relay records of this computer and its feed. No `kr` command
  removes them. This computer's entry in the account's list of computers ends with the sign-in, as
  step 5 says.
- The desktop application and an agent's running helper each make the state folder again, with a
  new identity, if either runs after step 12. Quit the application and stop the agent before
  step 11.
- A key that you gave the host for voice calls stays valid at the provider until you revoke it
  there.
- The items of the key store that a step left: those that you chose to keep, and any that remain
  after the twentieth run in step 12.
- The runtime folder, as step 12 says.
- On Linux, empty folders may stay: `~/.local/share/kalareach`, `~/.cache/kalareach` and
  `~/.config/kalareach`.
- The folder of shell packages stays, with any package built there: `~/.cache/kalareach/shells` on
  Linux (under `XDG_CACHE_HOME` where that is set) and `~/Library/Caches/kalareach/shells` on macOS.
  `kr` removes nothing from it. Look into it and remove it with your own tools.
- Anything that a step named as left.
