# Remove KalaReach from a computer

This page lists the steps that take the host, and what `kr setup` and you added, off a macOS or a
Linux computer. It does not cover Windows. You do the steps by hand, in order. Each command acts on
its own, so you are the check between them. The page does not promise that nothing is left: its
last section, "What stays", says what stays.

**One rule:** stop at a step that fails or that names something it left. Keep the programs and
their records until you have resolved it, because the later steps need them.

Before you start:

- Run every step in a terminal that is not a KalaReach session, as the user that set the host up,
  not as root. The entries are in that user's home folder and service manager.
- The `sh -c` lines work typed into bash, zsh or fish, because `sh` runs them.
- A removal of a link removes the link alone, never what it points to.
- If you set `XDG_DATA_HOME`, `XDG_STATE_HOME` or a `KR_` folder variable, a folder is not at its
  default place. The guarded lines in steps 11 and 12 then find nothing and remove nothing. Look into
  each folder that `kr host paths` printed, and remove it by hand.

## 1. Print where the data is

```
kr host paths
```

It prints the runtime folder and the state folder. Keep the answer: the later steps name those
folders, and `kr` itself is gone at the end.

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
`kr list` again and repeat until it lists none.

```
kr list
```

## 4. Take the agents' entries out

`kr setup` connects `claude-code` and `codex`, for your user. Run the pair for each one:

```
kr skill status --agent claude-code --scope user
kr skill remove --agent claude-code --scope user
kr skill status --agent codex --scope user
kr skill remove --agent codex --scope user
```

`kr skill remove` takes out the skill, the tool server entry and the hook elements that the
installation recorded. It asks the running host to do it, which is why this step comes before the
host stops. It names every element that it leaves, such as a hook element that you changed or wrote
yourself. Open each agent's settings file and look for an entry that still runs `kr agent hook` or
names the product's server. Take that entry out by hand and change nothing else there.

You may have connected another agent (`opencode`, `gemini-cli`, `kimi-code-cli` or `qoder-cli`), or
connected an agent for one project with `--scope project`. Use the same pair with that agent's name;
for a project, run it in the project's folder.

## 5. Sign out

```
kr account sign-out
```

It signs this host out of the managed account service. It needs the running host. Where you also
signed in at a storage service that you run, `kr account sign-out --storage` does the same for it.

## 6. Stop the host

```
kr host stop
```

It refuses inside a KalaReach session; this is why you run these steps outside one. It stops the
host's control daemon. It does not end sessions, so step 3 comes first. A stop can report a
successor daemon: run it again until it does not. Then run `kr list` once more: it must say that no
host is running.

## 7. Take the start at login or at boot out

```
kr host startup --clear
kr host login-item remove
kr host linger --disable
```

- `kr host startup --clear` removes the service definition that `kr` wrote and, on Linux, the link
  that started it at boot. It leaves a definition or a link that was changed since `kr` wrote it, and
  says so.
- `kr host login-item remove` removes the login item that `kr` wrote (a launch agent file on macOS,
  an autostart entry on Linux) and only that file. Run it where you installed a login item.
- `kr host linger --disable` is for Linux, where setup turned lingering on. It turns lingering off
  only where the host's own record says that it turned it on and nothing has changed it since.
  Otherwise it changes nothing and says so. Where lingering is on and the record cannot say who
  turned it on, `loginctl disable-linger` is your own decision, and it holds for the whole account.

Read the last lines of each command and resolve what they name before the next step.

## 8. Take the shell entries and the terminal profile out

```
kr shell remove
kr host terminal-profile remove
```

`kr shell remove` deletes the marked entry from each shell's startup file, and nothing else. It
leaves an entry that it has no record of, and says so. `kr host terminal-profile remove` takes out
the profiles that `kr` wrote, and only those. It leaves a profile that was changed and a profile
that is the terminal's default, and says so. On macOS it refuses while Terminal runs: quit Terminal
and run it from another terminal program or an SSH login. Both take `--dry-run`, which shows what
would change and writes nothing. Read the last lines of each and resolve what they name before the
next step.

## 9. Log out and in again

The system's service manager keeps a job that it already loaded until the account's next logout.
Log out and in again, or restart the computer, before the programs go. This page gives no command of
the service manager.

## 10. Take the search path lines out

`kr setup` added one block to the startup file of your shell, so that `kr` is on the search path.
No command removes it. The start files that setup writes are `~/.zshrc` (inside `ZDOTDIR` where that
is set) for zsh, `~/.bashrc` and the login file (the first of `~/.bash_profile`, `~/.bash_login` and
`~/.profile` that exists) for bash on Linux, the login file alone for bash on macOS, and
`~/.config/fish/config.fish` for fish. This search shows each block with the line after it:

```
grep -n -A2 -F '# >>> kalareach: kr on the search path >>>' ~/.zshrc ~/.bashrc ~/.bash_profile ~/.bash_login ~/.profile ~/.config/fish/config.fish
```

"No such file" for a file that you do not have is expected. Any other error means that the file was
not read. A start file under an earlier `ZDOTDIR` or an earlier `XDG_CONFIG_HOME` is not in the
list: look there too.

The product's part of a block is three lines: the opening mark, one line that adds the folder of
`kr` to the search path, and the closing mark. In bash and zsh the block reads as follows, where
`/FOLDER` stands for the folder that holds `kr`:

```
# >>> kalareach: kr on the search path >>>
case ":$PATH:" in *":/FOLDER:"*) ;; *) export PATH="/FOLDER:$PATH" ;; esac
# <<< kalareach: kr on the search path <<<
```

In fish the middle line is this one:

```
contains -- "/FOLDER" $PATH; or set -gx PATH "/FOLDER" $PATH
```

These are lines of a start file, not commands to run. Delete those three lines from each file that
holds them, and nothing else. A line of your own between the marks stays.

## 11. Remove the programs

Where you installed `kr` with a package manager, remove the package first, with the manager's own
command. A package manager's `kr` also made your own store at its first command, so the store goes
too, after the package; a `kr` command that you run between the two makes the store again. No line
on this page is ever pointed at a package manager's own folders.

The store is the folder above `current` in the path that `command -v kr` printed before you removed
anything, where that path ends in `current/bin/kr`. By default it is
`~/Library/Application Support/KalaReach/host` on macOS and `~/.local/share/kalareach/host` on
Linux. Every release folder in the store is sealed against writing, so `rm` alone stops half way.
Each line below stops, and removes nothing, unless all of this holds: you are not root; `HOME` is an
absolute path and not the root folder; the folder is not a link; and it holds `install.json`, which
only `kr` writes there. The `find` gives you write access to the folders first.

On macOS:

```
sh -c 'd="$HOME/Library/Application Support/KalaReach/host" && [ "$(id -u)" -ne 0 ] && [ "${HOME#/}" != "$HOME" ] && [ "$HOME" != / ] && [ ! -L "$d" ] && [ -f "$d/install.json" ] && find "$d" -type d -exec chmod u+w {} + && rm -rf -- "$d"'
```

On Linux:

```
sh -c 'd="$HOME/.local/share/kalareach/host" && [ "$(id -u)" -ne 0 ] && [ "${HOME#/}" != "$HOME" ] && [ "$HOME" != / ] && [ ! -L "$d" ] && [ -f "$d/install.json" ] && find "$d" -type d -exec chmod u+w {} + && rm -rf -- "$d"'
```

A store that is not at its default place gets no line: look into it, and remove it by hand.

## 12. Remove the data

Do this only if you want the data gone. It removes what the host kept in its state folder, among
it the host's identity and the records of your sessions, and it cannot be undone. Read the state
folder that step 1 printed. On macOS the default is `~/Library/Application Support/KalaReach`, which
held the store; step 11 comes first. On Linux it is `~/.local/state/kalareach`. Each line below stops
and removes nothing unless the same four things hold as in step 11, with `environment-id` as the
file that only `kr` writes there.

On macOS:

```
sh -c 'd="$HOME/Library/Application Support/KalaReach" && [ "$(id -u)" -ne 0 ] && [ "${HOME#/}" != "$HOME" ] && [ "$HOME" != / ] && [ ! -L "$d" ] && [ -f "$d/environment-id" ] && rm -rf -- "$d"'
```

On Linux:

```
sh -c 'd="$HOME/.local/state/kalareach" && [ "$(id -u)" -ne 0 ] && [ "${HOME#/}" != "$HOME" ] && [ "$HOME" != / ] && [ ! -L "$d" ] && [ -f "$d/environment-id" ] && rm -rf -- "$d"'
```

A state folder that is not at its default place gets no line: look into it, and remove it by hand.

**The runtime folder** gets no line. It holds sockets and locks, and the system clears it. On macOS
it lies under the temporary folder, not under your home folder. `kr host paths` named it.

**The configuration folder** gets no line. On Linux it is `~/.config/kalareach`, and its documents
are in `environments` below it. Look into it and remove it by hand. On macOS the configuration
document is in the state folder, and goes with it.

**The keys.** On a Linux host without a system keyring, the keys are files in a `secrets` folder
below the state folder, and go with it. Where the host kept its keys in the system's key store, they stand
there as items under the service name `KalaReach`. The commands below remove the items of every
KalaReach installation of this account, not only this host's. Run one of them only if this host is
the only KalaReach installation that ever ran as this user, test copies included. The keys are of no
use without the state, so where you are unsure, leave them.

On macOS, run this until it says that it found none:

```
security delete-generic-password -s KalaReach
```

On Linux, run this:

```
secret-tool clear service KalaReach
```

To remove one key and leave the others, open the system's key manager and search for `KalaReach`.
On macOS the account of an item is the key's name; on Linux the `username` attribute is. `kr`
prints no list of the names, and `secret-tool search` prints the secrets themselves, so this page
gives no command for it.

## What stays

- The phone keeps this computer in its "Computers" place until you forget it there.
- The service keeps the account's record of this computer and its feed. No `kr` command removes them.
- An agent that runs now keeps its helper process until the agent stops.
- The runtime folder, as step 12 says.
- On Linux, empty folders may stay: `~/.local/share/kalareach`, `~/.cache/kalareach` and
  `~/.config/kalareach`.
- The folder of shell packages stays, with any package built there: `~/.cache/kalareach/shells` on
  Linux (under `XDG_CACHE_HOME` where that is set) and `~/Library/Caches/kalareach/shells` on macOS.
  `kr` removes nothing from it. Look into it and remove it by hand.
- Anything that a step named as left.
