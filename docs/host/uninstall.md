# `kr host uninstall`: removing the host

`kr host uninstall` takes away what the host added, with one command, and keeps your data unless
you ask for it to go. Without `--yes` it shows its plan and changes nothing.

## What it never does

- It does not run as root. Run as root, it says so before it reads or removes anything.
- It does not run on a system without a host. The host runs on macOS and on Linux.
- It removes only what a record says kr wrote, and keeps what a person changed since. Each remover
  replays the record of the integration it undoes: the login item's, the service definition's, the
  shell entries', the terminal profile's and setup's.
- It refuses a path outside the recorded installation and a link that would redirect a removal. A
  profile file that is not inside your home folder, or leads out of it, is left as it is, and said.
- It never turns lingering off without a yes. It offers, and only where setup's record says that
  setup turned it on. No answer is no.
- It ends no session unless you give `--end-sessions`.

## The order

| Step | What it removes | How |
| --- | --- | --- |
| 1 | The live sessions | Only with `--end-sessions`: each is closed with `kr close`. Without it, a live session in any environment that uses the store stops the command before anything is removed. A session list that cannot be read stops it too. |
| 2 | The login item | By its record: `kr host login-item remove`. |
| 3 | The service definition | By its record, with the boot start it carries. The service manager's own job is not asked to do anything. |
| 4 | Lingering | Offered, never taken without a yes: `kr host linger --disable`, which acts only where the host's own record says that it turned lingering on. |
| 5 | The control daemon | `kr host stop`. Afterwards the sessions are read again: none of any environment that uses the store may still run. |
| 6 | The shell entries | By the record `kr shell install` keeps: `kr shell remove`. |
| 7 | The search path block | The two marked lines setup wrote, in the one profile file setup's record names. The file's other lines stay, and so does the file. |
| 8 | The terminal profiles | By their record: `kr host terminal-profile remove`. |
| 9 | The state folders | Only with `--purge` and the typed word: see below. |
| 10 | The release store | See below. |

The agents' hook entries join the list between step 1 and step 2: they are removed while the daemon
still runs.

## The release store

The `kr` that runs holds its own release, so it cannot take that release away. It copies its own
program into a new folder of its own, owner only, in the temporary folder, checks the copy against
itself by a digest, and replaces itself with the copy. The copy holds nothing of the store and reads
nothing else. It takes the store's update, install and writers' locks anew, removes each release
through the store's own retire call, and removes what the store keeps beside its releases, the
store's record last. A release that another process holds stays and is named: end that process and
run the command again. At its end the copy removes its own file and folder.

A folder that forbids running programs makes the copy fail to start. The command then says so,
removes the copy, and leaves the store whole, with everything else already removed. Make a folder in
your home folder, set `TMPDIR` to it, and run the command again: the second run finishes the store.

A `kr` that a package manager put on the search path runs the command as itself. It holds no release
of the store, so it takes the store's locks and removes the releases without a copy.

## What stays, and `--purge`

Your data stays: the state directory with your pairings, your keys and the records of your
sessions. The command says where it is. Any other file stays, and the command names it.

`--purge` deletes the data. After the steps before it, the command lists the state folder and the
runtime folder of each environment that uses the store, each by its exact path, and asks you to type
the word `purge`. Any other answer, or none, keeps the folders. With the word, exactly the listed
folders go, with everything in them, and nothing else: a file in the state root that no listed
folder holds stays, and so does the folder of an environment that the host does not serve. Keys that
the host keeps in a folder of its own are in the state folder and go with it.

`--purge` does not touch the system's key store, because that store cannot list its items. Key items
of the host may remain in it under the service name `KalaReach`. The command says so before the word
and again at the end. On macOS, open Keychain Access, search for `KalaReach` and delete the items
under that name. On Linux, open your keyring application, search for `KalaReach` and delete the
items under that name.

A second run finds nothing to do and says so. A first run that was cut short after the shell
entries, and before the store, is finished by the second run.
