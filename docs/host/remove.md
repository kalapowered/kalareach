# Remove KalaReach from a computer

This page takes the host, and everything that `kr setup` and you added, off one computer. Each step
is a command and a sentence about it, and each command removes only what `kr` wrote. Run every
command as the user that set the host up, not as root: the entries are in that user's home folder
and service manager.

## What stops and what stays

Stopping the host ends its control daemon. It ends no session: a session's worker keeps running
until you close the session, so the steps close the sessions first and stop the host after them.
Nothing that the host or setup wrote goes away by itself. Each entry goes in its own step, the
programs go in step 8, and the data goes last, in step 9, only if you want it gone.

## 1. Print where the data is

```
kr host paths
```

It prints the runtime folder and the state folder. Keep the answer: `kr` itself is gone after
step 8, and step 9 needs the two folders.

## 2. Close the sessions

```
kr list
kr close <session>
```

`kr list` shows the open sessions. Run `kr close` once for each, naming the session by its display
number or its identifier.

## 3. Take the agents' entries out

```
kr skill status --agent <agent> --scope user
kr skill remove --agent <agent> --scope user
```

`kr skill remove` takes out the skill, the tool server entry and the hook elements that the
installation recorded, and it asks the running host to do it, which is why it comes before the host
stops. The agent is `codex`, `claude-code`, `opencode`, `gemini-cli`, `kimi-code-cli` or
`qoder-cli`; `kr skill status` shows whether one is installed. Run the pair once for each agent you
gave the skill to. An installation made for one project is removed with `--scope project`, run in
that project's folder. A hook element that you changed or wrote yourself stays, and `kr skill remove`
names it: take it out of the agent's own settings file.

## 4. Stop the host

```
kr host stop
```

It refuses inside a KalaReach session. Run it in a terminal window that was not opened through the
KalaReach profile, or in an SSH login.

## 5. Take the start at login or at boot out

```
kr host startup --clear
kr host login-item remove
kr host linger --disable
```

`kr host startup --clear` removes the service definition that `kr` wrote and, on Linux, the enable
that started it at boot. Run `kr host login-item remove` where you installed a login item: it
removes the login item that `kr` wrote (a launch agent file on macOS, an autostart entry on Linux)
and only that file. Run `kr host linger --disable` on Linux where setup turned lingering on: it turns
lingering off only where the host's own record says that it turned it on and nothing has changed it
since, and otherwise it changes nothing.

## 6. Take the shell entries and the terminal profile out

```
kr shell remove
kr host terminal-profile remove
```

`kr shell remove` deletes the marked entry from each shell's startup file, and nothing else.
`kr host terminal-profile remove` takes out the profiles that `kr` wrote, and only those. On macOS it
refuses while Terminal runs: quit Terminal and run it from another terminal program or an SSH login.
Both take `--dry-run`, which shows what would change and writes nothing.

## 7. Take the search path lines out

`kr setup` adds one block to the startup file of your shell, so that `kr` is on the search path. No
command removes it. The block starts and ends with these two lines, written exactly so:

```
# >>> kalareach: kr on the search path >>>
# <<< kalareach: kr on the search path <<<
```

Delete the opening mark line, the closing mark line and every line between them. The lines between
the marks are kr's. This lists the files that hold a block:

```
grep -l 'kalareach: kr on the search path' ~/.zshrc ~/.bashrc ~/.bash_profile ~/.bash_login ~/.profile ~/.config/fish/config.fish
```

A file that the list does not show holds none. If you set `ZDOTDIR` or `XDG_CONFIG_HOME`, look in the
folders they name.

## 8. Remove the programs

The programs are in the store of releases. `command -v kr` prints the `kr` that your shell runs; for
the store's copy the path ends in `current/bin/kr`, and the store is the folder above `current`. By
default it is `~/Library/Application Support/KalaReach/host` on macOS, and
`$XDG_DATA_HOME/kalareach/host` on Linux, or `~/.local/share/kalareach/host` where `XDG_DATA_HOME` is
not set. A `kr` that is not in the store, such as one a package manager put on your search path, is
removed with that package manager.

Every release folder in the store is sealed against writing, so `rm` alone stops half way and leaves
a store that no `kr` finds. The first command gives you write access to the folders only, and the
second removes the store.

On macOS:

```
find "$HOME/Library/Application Support/KalaReach/host" -type d -exec chmod u+w {} +
rm -rf "$HOME/Library/Application Support/KalaReach/host"
```

On Linux:

```
find "${XDG_DATA_HOME:-$HOME/.local/share}/kalareach/host" -type d -exec chmod u+w {} +
rm -rf "${XDG_DATA_HOME:-$HOME/.local/share}/kalareach/host"
```

## 9. Remove the data

Do this only if you want the data gone. It removes what the host kept in its folders, among it the
host's identity and the records of your sessions, and it cannot be undone.

Remove the runtime folder and the state folder that step 1 printed. They are the host's own folders
unless you set `KR_RUNTIME_DIR` or `KR_STATE_DIR` to a folder that holds other things: look inside a
folder you chose before you remove it. On macOS the default state folder is
`~/Library/Application Support/KalaReach`, which also held the store. On a Linux host without a
system keyring, the keys are a file in the state folder and go with it.

```
rm -rf '<the runtime folder>'
rm -rf '<the state folder>'
```

On Linux the configuration document is in `${XDG_CONFIG_HOME:-$HOME/.config}/kalareach`, unless the
host ran with `KR_STATE_DIR` set; that folder goes too.

Where the host kept its keys in the system's key store, they stand there as items under the service
name `KalaReach`. On macOS run this, and run it again until none is left:

```
security delete-generic-password -s KalaReach
```

On Linux run this:

```
secret-tool clear service KalaReach
```

Caution: those commands remove the items of every other installation of this account that uses the
service name `KalaReach`, not only this host's.
