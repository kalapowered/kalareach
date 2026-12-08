# `kr host uninstall`: taking the host out of the system

`kr host uninstall` removes this host's entries from the system and stops its daemon. It deletes no
folder. When it ends, it lists the programs and the data that stay, and prints the commands that
remove them: you run those. Without `--yes` it shows its plan and changes nothing.

## What it never does

- It does not run as root. Run as root, it says so before it inspects the release, starts the
  security library or looks for any path, and nothing is made.
- It does not run on a system without a host. The host runs on macOS and on Linux.
- It deletes no folder and no file of your data and of the programs. It prints a command for each,
  and you run it.
- It removes only what a record says kr wrote, and keeps what a person changed since. Each remover
  replays the record of the integration it undoes: the agents' installation's, the login item's, the
  service definition's, the shell entries', the terminal profile's and setup's.
- It checks a record before it hands it to a remover. A login item's or a service definition's file
  has to stand in this account's own folder for such files, with the name the product gives it; a
  shell's startup file and a terminal profile's file have to stand inside your home folder, and a
  home folder of `/` is refused. A record that names anything else is refused with words, that step
  stays as it was, and the run goes on with the steps that do not depend on it.
- It never turns lingering off without a yes, asked on a terminal. It offers, and only where
  setup's record says that setup turned it on. Without a terminal, under `--json`, or with no
  answer within two minutes, the answer is no. What was typed before the question is not an answer.
- It ends no session unless you give `--end-sessions`. A session is live while its worker's process
  runs, whether or not the worker answers. A process that cannot be read stops the command, as an
  unreadable session list does, before anything is removed.
- It acts on this host's own environment. Another environment that the store records is named, and
  its daemon, sessions and entries are left alone.

## The order

| Step | What it does | How |
| --- | --- | --- |
| 1 | The live sessions | Only with `--end-sessions`: each is closed with `kr close`, under this host's own roots. Without it, a live session stops the command before anything is removed. |
| 2 | The agents' hook entries | For each agent whose user-scope installation this host records, through the running daemon, as `kr skill remove --agent <agent> --scope user` does: the hook elements that the record names, and the skill and the tool server entry with them. An element that you wrote or changed stays, and the line says so. If the daemon does not run, the step stays as it was and the line gives the command. |
| 3 | The login item | By its record: `kr host login-item remove`. |
| 4 | The service definition | By its record, with the boot start it carries. The service manager's own job is not asked to do anything. |
| 5 | Lingering | Offered, never taken without a yes: `kr host linger --disable`, which acts only where the host's own record says that it turned lingering on. |
| 6 | The control daemon | `kr host stop`. Afterwards the sessions are read again: none may still run. |
| 7 | The shell entries | By the record `kr shell install` keeps: `kr shell remove`. |
| 8 | The search path block | The block that setup writes for the folder this `kr` runs from, in each startup file that setup's record names. A file whose block is not that block, changed by hand or written for another folder, stays as it is, and the line says so. The files' other lines stay, and so do the files. |
| 9 | The terminal profiles | By their record: `kr host terminal-profile remove`. |

Each step says at once what went and what stays. A step that is refused (the terminal profile while
that terminal program runs, a login item that the system holds) is a line that begins `Stays`, with
what to do later, and the run goes on. The run stops after a step only where the next steps depend
on it: the sessions, and the daemon's stop. The command ends with one line of its own: done, done
with what stays, or stopped after step N. Because nothing is deleted, the command can run again at
any time, and a second run removes only what is still there.

Before step 1 the command asks the stop command's own question: inside a KalaReach session it
refuses, and nothing has been removed.

## What stays, and the commands that remove it

The command lists, after the steps:

- The programs: the release store, with `rm -rf -- '<the store's folder>'`. A `kr` outside the
  store, such as one a package manager put on the search path, is named and is not removed: remove
  it with that package manager.
- Your data: each environment's state folder and runtime folder, on Linux its configuration
  folder, and the files of the state root (the environment's identity, setup's record, the kept
  answers, the claims' folder, the markers and the records of the shell entries and the terminal
  profiles). Each item has one `rm -rf -- '...'` line. The data of another environment that the
  store records is listed as its own.
- The keys in the system's key store.

A line is printed only for a path that a shell reads as one name: its characters are letters,
digits, `/ . _ - + @ , : =` and the plain space; it is absolute, has no `.` or `..` and no trailing
separator; it is not `/`, not your home folder and not a parent of it; and it is a directory or a
regular file, never a link. For any other path the command prints the path and says that you remove
it by hand. State and runtime folders get a line only where they stand under the root that their
own environment's records name. `--json` gives the same list as data, each item with a `command`
that is `null` where none is printed.

Without any command: the keys of this host stand in the system's key store, as items under the
service name `KalaReach`. On macOS run `security delete-generic-password -s KalaReach`, and run it
again until none is left; on Linux run `secret-tool clear service KalaReach`. Those commands also
remove the items of every other installation of this account. The command does not list the items
by name, because the key store has no call that lists them.

Other things stay too, and the command cannot print a command for them: metadata that the system
keeps for a login item or a unit and that only the system's own tools remove; lingering, where you
declined to turn it off (`kr host linger --disable` turns it off); and an agent's hook element that
you wrote or changed, which step 2 leaves where it is. Such an element calls a program inside the
store, so remove it before you remove the programs.
