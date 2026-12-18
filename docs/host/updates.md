# Updating a host

A host installed with `kr host install` keeps each release it runs in a directory of its own and
never changes one in place. An update adds the new release beside the old one, makes it current in
one step, and replaces the control daemons. It never replaces a worker: a session keeps running the
release it started from, with that release's shell package and module tree, until it closes. Going
back to an older release is a switch of the same kind (see "Rolling back").

## The store

Each user has one store of releases:

| Platform | Store |
| --- | --- |
| macOS | `~/Library/Application Support/KalaReach/host` |
| Linux | `$XDG_DATA_HOME/kalareach/host`, `~/.local/share/kalareach/host` by default |
| Windows | `%LOCALAPPDATA%\KalaReach\host`, on an NTFS volume (see "Windows") |

| Path | What it is |
| --- | --- |
| `versions/<release>/` | One release: `bin/`, `shells/`, `share/` and `release.json`, read-only once it is there |
| `current` | A relative symbolic link to the release new processes start from; on Windows a directory junction to its directory |
| `staging/` | A release being unpacked and checked before it is renamed into `versions/` |
| `trash/` | A release being removed, moved out of `versions/` before anything of it is deleted |
| `roots/` | The runtime and state roots each control daemon of the store has served, those a command of the store has worked in, and the configuration documents either has read or written |
| `install.json` | The store's record: the release current before the last switch, a release staged for a later update and an update under way |
| `installer` | One line naming the package manager that put the releases there, when one did; a file of its own so that the record reads as it always has |
| `update.lock`, `install.lock`, `writers.lock` | The locks an update, a starting control daemon and a command that writes a stored record take |

A release is named by its version and the first twelve hexadecimal digits of its commit, as its tag
names it: `0.2.0+4254aa6e62e5`. Every program of a release states that name in its build identifier,
`kr-worker/0.2.0+4254aa6e62e5`, in its answer to a hello, so `kr doctor`, a support bundle and every
refusal name the release a program runs.

## Which release a process runs

A program finds its release from the kernel's record of its own image, never from the path it was
started through, and holds that release for as long as it runs: a shared lock on its release's
`release.json`. A release is removed only once nothing holds it. A program whose release is being
removed does not start, and neither does one anywhere under `staging/`, whose release is still
being installed, or one inside a release but outside its `bin/`, which would run it unheld:

```text
kr: ~/Library/Application Support/KalaReach/host/trash/0.1.0+aaaaaaaaaaaa-… is being removed from this host, so this program of it does not start
```

A hook an application runs is the one exception: it answers neutrally with `{}` and exits
successfully, and prints that line on standard error.

What a program starts, it starts from its own release: a control daemon starts its own release's
worker with its own release's shell packages, and opens a window with its own release's `kr`; `kr`
starts its own release's restoration guard; a worker launches through its own release's forwarder.
A daemon of an installed release refuses `--worker` and `KR_SHELL_PACKAGES`, which would name
programs or packages the store does not hold for it.

What has to follow an update names its path through `current` instead, so it is written once:

- the directory to put on the search path, `current/bin`;
- the service definition `kr host startup --set service` writes, which starts `current/bin/kr-controller`;
- the command an agent's configuration runs to reach the contact tools, `current/bin/kr`;
- the forwarder a native bridge's registration starts, `current/bin/kr-hook`;
- the command a terminal application's profile runs, `current/bin/kr`;
- the file each shell's startup entry sources, `current/shells/<shell>/<entry>`, which only calls
  the running shell's own bridge builtin, so a shell of any release the host keeps reads it and runs
  its own release's integration.

When the host starts a program itself, it reads `current` once, holds the release it names, and
starts the program of that release by the release's own path, which has no link in it. The hold is
the one a program of the release takes for itself, and it keeps the release on disk at least until
the program has a hold of its own, so a start that waits while two updates switch and collect
releases still finds its program. It does not read the release's manifest, so a `kr` that cannot
read a newer release's manifest still hands its command to that release. A program started from its
own release, such as the worker a control daemon launches, uses that release's own path and reads no
link. The starts that read `current` once and hold the release are, on Linux and macOS, a `kr` that
hands its command to the store's `kr`, a `kr` that takes in a package manager's release, and the
standalone start of the control daemon. The start of a daemon again after an update reads the
release under the update lock, which no switch or collection passes. `kr shell` reads the packages
the same way and holds the release until the command ends, so the packages one read finds are all of
one release and the PowerShell package's executable, which the command starts to ask where a profile
is, is still there. On Windows the scheduled task starts the starter by
`current\bin\kr-controller.exe`, through the junction, and the starter starts the daemon by its own
path. A switch points the junction at the new release in place and replaces nothing, so a start
through it finds the old release or the new one. A start of the starter during a switch has not
been measured there; opens of a program through the junction during switches have, and none was
refused. The paths in the list above are written for something else to start later, so they keep the
link. Where the host checks that a program or a file is there before it writes a path (an agent's
command and a shell's entry, and the forwarder when the control daemon opens its catalogue), it asks
the release it read, and it writes the registration of a native bridge from that answer without
asking again.

A worker admits a bridge only when the connecting process is the forwarder the registration starts.
A registration through `current` starts the `kr-hook` of whichever release `current` named when the
application started it, and an update can switch before the forwarder's hello, so the worker admits
the `kr-hook` of any release the store keeps and does not read the link. A registration that names
one release's `kr-hook` by its own path admits that one. The `kr-hook` of the worker's own release
is admitted beside either.

On Linux, a path walk through a link that a rename replaces rarely answers that the path does not
exist: a few walks in tens of millions, whichever way the link is replaced. A program that an
application, a terminal, a shell or the service manager starts through `current` at the moment of
a switch can therefore fail to start with a missing program, and starting it again works. When it
is the service manager's start of the control daemon, the refusal is said as any refused start is,
no daemon is running for it, and the next command that needs a daemon asks again.

A control daemon of a store holds the install lock, shared, while it takes its environment, and
exits when `current` names another release: that release's daemon serves the host. It records the
roots it serves in the store, which is how an update finds every environment.

## Installing the first release

Unpack the release archive and run its own `kr`:

```sh
tar -xzf kalareach-aarch64-apple-darwin-0.2.0+4254aa6e62e5.tar.gz
kalareach-aarch64-apple-darwin-0.2.0+4254aa6e62e5/bin/kr host install
```

`kr host install` copies the release into a new store, checks it as an update checks one, except
that a first installation has no earlier root to check against: the manifest has to be signed by
the release keys that the release's own update channel root names, and a release that carries no
root is taken on its own word. It then makes the release read-only and current, and says where its
programs are: put `current/bin` on your search path.
`--store <directory>` names another store. A store that already has a current release takes another
release through `kr host update`, which hands its daemons over first. The search path and the
shells' profiles are yours, or your installer's, to change.

An install holds the update lock throughout, so it waits, exit 9, while another install or update
of the store runs. It writes the store's record before any program of the release is in the store,
so each program started from there holds its release from its first moment, and it puts the
release in `versions/` and makes it current under the install lock, so a control daemon of it
started meanwhile waits for `current` to name it. An install that stopped between the two is
finished by installing the same release again. What the stopped install left is never trusted in
place: when its manifest is, byte for byte, the one just checked, it is removed and the copy this
install checked takes its place, so nothing it was short of, changed in, linked to or left
writable survives, and nothing outside the store is touched. A release a running program holds is
not removed, and the install waits, exit 9. Another release under the same name is refused, and so
is a directory whose manifest is a link or a pipe, which is not read: the install names the
directory and says to make it writable, as a release in the store is not, remove it, and run the
command again.

An install or an update waits for a control daemon that is starting, which holds the install lock
while it starts, for at most thirty seconds, and an update does so before it stops anything. A
daemon that takes longer makes the run exit with 9 and name the store, with nothing stopped: every
control daemon the update had prepared resumes. Every wait of an install or an update on the
store has a bound: a release's files and an environment's lock file are opened without following a
link or waiting for a writer, the release archive without waiting for one (a link a person names it
by is followed), and an environment's registry is read by the controller's own reader, as it is
and with nothing made beside it, which refuses a link, and what is not a regular file, before it
opens anything, so a pipe in any of these places is refused; a registry that records an earlier
schema is opened for writing only after the same checks, and a `-shm` file beside a registry that
is not a regular file is refused too, and a program other than this host's that has the registry
open is waited for at most five seconds for each statement; the system's own tool that says
its version is given ten seconds and is ended if it prints more than 4096 bytes, whatever a
program it starts does; and a program that starts in a release that is being removed or replaced
waits for that removal for at most thirty seconds.

## A release a package manager keeps

A package manager unpacks the signed release under a prefix of its own (Homebrew's `Cellar` or
`Caskroom`) and puts that release's `kr` on the search path. The prefix is never what the host runs
from, because the store keeps every release a live worker runs from and a package manager's upgrade
deletes the one before it. So the first command of such a `kr` admits its release into the store,
and the command then runs as the store's own copy of that release.

With no release in the store, the release is installed as `kr host install` installs one. With
another release current, and this one newer and not in the store yet, the release is packed as a
release archive and the current release's `kr` is asked to take it in as an update
(`kr host update --archive <archive>`, which every release takes, one from before package managers
included, since the manifest keeps the member that release requires of a shell package), so the
release is checked against the update channel's root, the daemons are handed over and `current` is
switched under the same rules. An update that waits for a live worker, exit 9, is not a failure: its
reason is said on standard error and the command goes on with the release that is still current,
and the release the update left staged is offered again at the next command. An update that fails
after it staged the release is refused once, with its reason, and the release is not offered again,
unless an earlier failed update is still recorded: `kr host rollback` settles that one, and the
release can always be taken with its archive and `kr host update --archive`.
A release that is already in the store and not staged, as one is after a rollback, or that is no
newer than the current one is not offered again: the command goes on with the release that is
current, and a rollback stands. The notice that says so goes to standard error. Where that stream
refuses it, the command goes on and the notice is lost. So is the reason an update waits, which the
current release's `kr` writes to the same stream: a current release of this version or a later one
still ends 9, and the command goes on. A
release that carries no update channel root, or cannot be checked, is refused with the reason, and
the command does not run. Two first commands at once take the store's locks in turn, and the one
that does not get them goes on with the release that is current.

`kr host rollback`, `kr host versions` and `kr doctor` admit nothing. They run as the store's copy
of the release that is current, so a release that the current one refuses cannot hold back the
commands that recover from it. `kr host update --automatic` and `kr host update --policy` admit
nothing either, and run the same way: they read this host's policy before they change anything, and
admitting a newer release first would switch the host to it under a manual policy. Where this
user's store has no current release they run as the package manager's `kr`, which keeps no
releases, and those that need a store say so. Any other command that stops because its release was
refused names the store's own `kr`, which runs the release that is current.

The store names the package manager in its `installer` file. The file only records who admitted
the releases; `current` says which one runs. It is not part of the store's record, so a release
from before the file, which a rollback may bring back, reads the record as it always has. It does
not know the file, so a host rolled back to it treats the install as its own: nothing then reads the
file, and the package manager's next release is admitted again by the first command of its `kr`, by
the same rules. Removing the prefix leaves `versions/` as it is. `kr --help`, `kr --version`
and a mistake in the arguments read nothing of the host and admit nothing, and neither does a `kr`
of the store, an unpacked release that no package manager keeps (which `kr host install` installs
on request) or a build outside a release. A Windows host admits nothing from a package manager's
directory: the winget package's `kr` runs from the directory winget unpacked the release in, and
`kr host install` puts a release into the store when a person asks for it.

## Updating

```sh
kr host update --archive kalareach-aarch64-apple-darwin-0.3.0+9f1c2b3a4d5e.tar.gz
kr host update --archive <archive> --check   # check the release and what holds an update, change nothing
kr host versions                             # the releases this host keeps
```

Only the current release's `kr` updates the host. An update, in order:

1. takes the update lock, so one update runs at a time and `current` stays as it is, checks under
   it that it is still the current release's `kr`, and finishes or undoes an update an earlier run
   left part way;
2. stages the release and checks it, as below;
3. asks every worker the store's environments describe what it is, and stops nothing: a live
   worker at a compatibility level the new release's control daemon does not speak holds the
   update;
4. asks each control daemon to prepare, and records how each was started before any is told to
   stop;
5. takes the install lock, waiting up to thirty seconds for a control daemon that is starting;
   reads the store's environments again, so an environment whose daemon started after the first
   look is found; looks at every environment no prepared daemon serves, where a daemon that
   holds one holds the update, with nothing stopped and each prepared daemon resumed; and reads
   what the store's commands registered, where a registration that cannot be read refuses the
   switch the same way. Only then
   does it tell each prepared daemon to stop, one after the other. The first that answers that it
   does not stop, because its attempt is over, holds the update: the daemons not yet told resume,
   and those already told are waited for to have gone, up to thirty seconds from the last telling,
   before anything is started again. Once every daemon has stopped, it holds every environment's
   lock and the writers' lock (see "The writers' lock"), reads every store the new release lists and
   refuses the switch, naming each, when one is at a version the new release does not read (see
   "Rolling back"), brings forward any registry that records an earlier schema (see "Environments
   whose daemon did not run"), and reads every environment's registry as it is. A log that a daemon ended by a
   signal left beside the registry is taken into its file first, as the daemon's own stop would
   have; a registry that is a link, or is not a regular file, is refused before anything is opened,
   and the run then starts again what it stopped and exits with 1. A worker at a level the new
   release does not retain, a worker that does not answer its challenge and has not ended, and a
   session still being started each hold the update;
6. switches `current` in one step (a rename, and on macOS an exchange of the new link with
   `current`), records the switch, lets go of the locks, starts each daemon as it was started
   before, now from the new release, and waits for each to answer as a daemon of it (for a daemon
   of another public major than the `kr`'s, see below);
7. removes the releases nothing needs: not the current one, not the previous one, not one staged
   for a later update, and not one a running program holds.

On macOS the switch exchanges the new link with `current` instead of renaming it over `current`,
because a reader that resolves `current` while a rename replaces it can find no link there for a
moment (about 2% of the reads of three readers that never stopped, while a loop switched). The
exchange leaves the old link beside `current` as `.current-<uuid>`, and the next switch takes it
away: removing it at once failed a reader that had resolved `current` just before, while keeping it
failed none of about 1.2 million reads. The kept link names a release's directory and holds
nothing, so the release it names is removed as any other.

On macOS a read of `current` can still outlast the exchange. One that looked the link up before an
exchange, and is held up (by a machine with more runnable threads than processors) until the next
switch has taken that link away, answers that `current` is no link or is not there, though it was a
link at every moment. With twelve readers in the background scheduling class and a loop that
switched with no pause, that was 47 to 72 of about 3.2 million reads; in use the next switch is that
of the next update, rollback or install, so a read meets it only if it stays in one call for that
long. A read that starts again finds the link unless it too is held up as long, and the store's own
read of `current` starts again, up to three times in all, before it gives its answer. A program that
reads or walks `current` some other way (a shell, a service manager) can meet that answer, rarely,
and nothing starts it again.

An update that is held waits. It starts again every daemon it stopped, from the release still
current, keeps the new release staged for the next attempt, which replaces it by the copy it checks
then, and exits with 9. When a daemon it stopped does not start again, it exits with 1 instead,
says which, and keeps the update recorded, as below:

```text
kr: the update to 0.3.0+9f1c2b3a4d5e waits: session 7 runs kr-worker/0.2.0+4254aa6e62e5 with protocol 0.45.0, which the control daemon of 0.3.0+9f1c2b3a4d5e does not speak; run kr host update again once that has changed
```

A daemon whose configuration document chooses the service start is started again by the service manager; any other is started from the release `current` names, read once, with the arguments it was started with, in the directory it was started in, with the variables it had that decide its paths, writing to the environment's `controller.log`. A live session is never stopped, restarted or moved: its worker, its shell and its agents go on running the release they started from, and that release, its module tree among it, stays in the store until nothing holds it.

## Updating from a channel

```sh
kr host update                               # read the update channel and update to the newest release it signs for this system
kr host update --check                       # read it, check the release, change nothing
kr host update --policy automatic --source https://updates.example.net/kalareach
kr host update --policy manual               # take the choice back
kr host update --automatic                   # what a scheduler of your own runs
```

With no `--archive`, `kr host update` reads the update channel that `updates.source` in the
default environment's configuration document names, and updates to the newest release the channel
signs for this system, with every check an archive gets. A document with no `updates.source` has no
channel: the command says so and names `--archive`, except in a tester build, which reads the
pointer that [The tester update](tester-update.md) describes. The channel is a folder of The Update
Framework's signed metadata (`metadata/`) and the releases it lists (`targets/`), served over
`https`, or over `http` on this machine. This host reads it with the root it already holds, so a
channel can offer a release only if the keys of that root signed it.

The read is bounded, and it changes nothing of the host until the release is whole:

- The metadata is checked as a client of that framework checks it: signed by the keys of the held
  root, not expired, and not older than the metadata the channel served this host before. This host
  keeps what it last read in `channel/` beside `versions/`, and keeps it only after the channel's
  root has been compared with the held one. A channel whose own root has moved on is refused before
  any release is asked for: `kr host update --archive <file>` takes a release that carries the next
  root, and a person decides that.
- Each answer to a request for metadata is at most 64 KiB. A connection is given ten seconds to
  open, a channel may be silent for thirty, the metadata has two minutes in all, and one release
  has forty-five minutes and at most 2 GiB, whatever the channel signs. The request goes through
  the proxy `network.proxy_url` names or, when `network.platform_proxy` is true and
  `network.proxy_url` names none, through the proxy this machine's own settings name, and through
  none otherwise; a setting this host cannot follow ends the command before any request is made, as
  it does for `kr host network`; a redirect is not followed. A proxy that asks for a login is said
  to, whether it answers the request or refuses the tunnel that an `https` channel needs, and the
  command names `--archive`: the login lives in the control
  daemon's store, and an update outside the daemon cannot give it. Where such an answer ends the
  read, that is a refusal, and it exits 1 for an automatic run as well. An answer with status 407
  counts as a proxy's whoever sent it, so a channel that answers 407 itself is named in the same
  way. The library goes on past a 407 at its request for a next version of the root, and the
  request for the release starts afresh: a login that was passed over decides neither the words
  nor the exit of a later failure at the release. A release that is not what the channel signed is
  refused with its own words and exit 1; a channel that does not serve the release gives its own
  words, and an automatic run exits 0. An answer to a request for metadata that is longer than
  that, though its signed length allows it, is a refusal too: it is a fault of the channel, and the
  next run does not cure it.
- The deadlines count the time this host is awake. A host that sleeps in the middle of a read
  wakes to a connection that has died, which fails, or to a channel that is silent for thirty
  seconds, which ends the read; nothing here promises that the limits include the time asleep on
  every system.
- An entry of the channel is a release for this host when its file's name is
  `kalareach-<target>-<release>.tar.gz` and the release, the sequence and the target the channel
  signed for it say the same, the target is this system's, the release is not the current one, and
  its sequence is above the current release's. Of those entries the highest sequence is taken. A
  channel that offers none is an update that finds the release already current, and no release is
  read.
- The free space is checked first: the signed length and 64 MiB to spare. The release is written
  to a file in the staging area, and is handed to the checks of an archive only when the stream
  ended with exactly the length and the SHA-256 digest the channel signed. A release that is
  longer, shorter or different is refused, and nothing of it is kept.
- A refused read, or one that ended part way, leaves the staging area as it was. The kept metadata
  moves forward once the channel's root has been compared with the held one, before the release is
  asked for, so a read that fails after that (the release does not arrive, is not what the channel
  signed, or is not the one its entry lists) leaves the newer metadata in place, and the next read
  is held to it. What an earlier read left in the staging area, and a temporary file that a
  write to `channel/` left, is removed only by an update that reads the channel, which holds the
  update lock; an update of an archive removes none of it. An automatic run that does nothing
  because the channel gave no release says each part of the staging area it could not remove, in
  its words and under `not_removed` in its `--json` document.
- The expiry and the order of the metadata are judged by this host's clock and by the time the
  library kept from the last read, and nothing else tells the time. A clock far ahead makes the
  channel's metadata look expired: an automatic run then does nothing and exits 0, the update a
  person runs fails with exit 1, and the words name the clock as well as the channel's metadata. A
  clock a little ahead keeps a later time, and each run after the clock is put right says that the
  clock is behind until real time passes the kept time. A kept time finds a clock that moves
  backward and does not correct one that stays behind real time: such a clock goes on accepting
  metadata that has expired in real time, with a kept time as without one. A channel over `https`
  that is read with a wrong clock usually fails its certificate first, and is then said not to
  answer. Set this host's clock right, or take the release with `--archive`.

`--check` reads the channel, takes the release and checks it as an archive is checked, and
installs nothing; the only thing it keeps is the channel's metadata.

### The policy

`updates.policy` in the same document is `automatic` or `manual`; absent it is `manual`.
`kr host update --policy automatic --source <address>` chooses `automatic`, and
`kr host update --policy manual` takes the whole section out. Choosing `automatic` gives this host
the power to switch itself to a release nobody named, so it is done where a person can be asked:
at a terminal, outside every session, with a word typed that no flag stands for. That is a guard
against an accident, and not against other code that runs as the same account: such code can write
the document itself. Choosing `manual` is a restriction, and asks for neither. It also lets the
document's level fall to what its other sections need, so a rollback to a release that predates
the section leaves a document that release can edit. A host whose releases a package manager
installed refuses `automatic`, and so does a Windows host in this release.

This release builds no timer and no scheduler: nothing in it runs `kr host update --automatic`.
That command is the automatic form of the update, the one a scheduler of the owner's own runs, and
the only thing that changes the release by itself. A Linux service manager ends the daemon that an
update restarted when the unit that ran the update ends, so this release does not promise that a
systemd timer works.

`kr host update --automatic` first reads the document. If the policy is not `automatic`, it does
nothing and exits 0, however it was asked to find the release, `--archive` included, and on a
Windows host or one whose releases a package manager installed as well: `manual` is read before
the host's kind is, and only the words that say what to do instead depend on it. On a Windows host
they name `kr host update --archive`, on a host a package manager installed they name that package
manager as the way to update `kr`, and elsewhere they name `kr host update --policy automatic`. A
document that cannot be used, one that chooses `automatic` and names no channel among them, is a
refusal with exit 1: the run cannot know what the host chose, so it does nothing, and says so again
until the document is put right. Nothing in the host's update commands
repairs that document: `kr doctor` names what is wrong with it, and a person edits the document.
A `kr` that a package manager put on the search path does not admit its release first when it is
asked for `--automatic` or `--policy`: it runs as the `kr` of the release that is current, so the
policy is read before any release is switched to. A `kr` of an earlier release does not know
`--automatic`: it refuses the flag as a usage error with exit 2, which a scheduler that runs the
command after a rollback to such a release finds in its own log each time, and which changes
nothing. `kr host update --policy manual` ends no running cycle: a run that has read the policy
finishes, except that a channel run reads the document again where it names the channel, and ends
with exit 2 and nothing done if the document no longer names one (below); the next run reads
`manual` and does nothing. Otherwise the run updates as above, with these changes:

- It takes a release only if that release carries the root this host holds, lists every public
  major the current release lists, is for this system, and has a sequence above the release this
  host rolled back from, if it did. The root and the majors are a guard for compatibility and not
  a limit on what the release may do. An explicit `kr host rollback` holds the release it left:
  the automatic update will not take it, or any release not above it, again. A release the guard
  refuses is refused with its reason and exit 1, and stays out of `versions/`; a person decides it
  with `kr host update --archive <file>`.
- It does nothing and exits 0, naming the reason, where another update is running, where this
  `kr` is not the current release's, where the update waits (a live worker that the new release
  does not speak to, a process that does not answer, a session or a create not yet settled, a
  lock or a check of the stores each hold an update), where the channel could not be reached, or
  where its metadata has expired or this host's clock is behind the last read. A release that
  waits stays staged, as it does for an update a person runs, and the next run starts again. The
  update a person runs exits 9 when it waits and 1 when the channel cannot be read.
- Where a release is not what the channel signed or not the release its entry lists, or the
  channel's metadata is not signed by the held root, is older than before, is longer than it is
  allowed to be, or names another root, or the guard refuses the release, or a proxy asks for a
  login, or the disk has no room for the release, or the release is over 2 GiB, or the channel's
  record in the store or the manifest of the release this host rolled back from cannot be read, it
  exits 1. Nothing was stopped or switched.
- A failure of the update itself keeps its own exit: 2 when the document stops naming a channel
  between the run's first read of the policy and its second read, which names the channel, and 3
  when a local failure stops it: a path, the runtime or state directory, or the store's record of
  releases cannot be used. A change between the two reads ends the run with exit 2 and nothing
  done; a change after the second read does not. A control daemon that does not answer is no exit
  3: before the switch the run waits, which is exit 0 for an automatic run as above, and after the
  switch the run ends with exit 1.

Nothing changed here means that no release was switched and no daemon was handed over. The
channel's kept metadata, the log below and the recovery of an earlier update can change.

An update that is switched restarts this host's control daemon. A new session is refused while the
gate is closed, a paired device reconnects when the new daemon runs, and every live session keeps
the release it started from. The release before stays in the store for `kr host rollback`, where
its stores permit it. On macOS the system asks again for the permissions a program holds, once
for each release.

Each automatic run appends one line to `automatic-update.log` in the store: the time in UTC, an
outcome word (`updated`, `current`, `skipped`, `waits` or `failed`), the release that was current
and the release it went to or `none`, and the reason. The release that was current is the release
of the `kr` that ran, so a stale `kr` records the older release, and a run that fails after a
switch records `none`: neither says what is installed now, which `kr host versions` says. The file
is emptied before a run writes to it once it is longer than 1 MiB, as `controller.log` is. The
update lock does not cover the log, so a line is lost when two runs overlap and the second empties
the file after the first wrote. Nothing reads it back: the document, the store and the record
decide what an update does. A line that cannot be written is said on standard error. So is a log
that is not a regular file or that a link replaced: on every system the log is opened as itself,
never through a link. `kr host versions` says the policy and the channel, and
lists the unsettled update the record holds, if there is one. Where the policy is `automatic` on
a host that refuses an automatic update, a Windows host or one whose releases a package manager
installed, it says that no automatic update runs there, and why.

## What a release is, and how it is checked

A release archive is `kalareach-<target>-<release>.tar.gz`: one top directory holding `bin/`,
`shells/`, `share/` and `release.json`. `release.json` is the release's manifest in The Update
Framework's signed envelope: its release name and sequence, its commit, the target and the oldest
operating system it runs on, the protocol package version its programs were built from, the public
protocol majors it accepts, the compatibility levels its control daemon speaks to a worker at, its
shell packages with what each is made of, the agent builds it is qualified against, the
cryptographic libraries it is built with, the stores its programs read with the versions of each it
reads (see "Stored formats"), and every file with its length, SHA-256 digest and whether it is a
program. [The release manifest](../releases/manifest.md) says what each member states and where its
value is read from.

A release is taken in only whole and checked:

- The archive is refused at the first entry that is a link, a device, a sparse file or anything
  but a file or a directory, whose path is absolute or climbs out of the top directory, or that
  repeats a file. A file is written whole: an archiver that leaves the holes of a sparse file out,
  in GNU's form or in the POSIX form that carries `GNU.sparse` keys, writes an archive this host
  does not take. An archive that is not a regular file, a pipe among them, is refused at once. The
  reader also refuses a size field that is not spaces, octal digits and then spaces or NUL bytes,
  and a file whose name ends with a slash. It reads an extended header by its records' lengths and
  refuses a key that begins with a blank or holds a NUL byte, a second `path`, a `path` in a global
  header, a long name and an extended header's `path` for one entry, and the keys `size`,
  `SCHILY.realsize` and `SUN.holesdata`. A release's archive has none of these forms.
- The manifest is signed by a threshold of the release keys the update channel's root names for
  its targets role. The root the host trusts is the newest of the one the current release carries,
  at `share/update-root.json`, the one `install.json` recorded when the host last switched to
  a release (see "Rolling back") and the roots of an update that is still recorded or that failed; a release carries that root or the one that follows it, the next
  version, signed by a threshold of the current root's root keys as well as its own. A root that
  names one key for two of its roles, or one key under two identifiers in a role, is refused
  wherever the host reads it, the root it kept included; a host that kept such a root (a root made
  by an older `kr-release dev-keys` is one) is installed again in a new store.
- Every file the manifest lists is there with its length and digest, and nothing else is.
- The following programs must all be listed as programs of `bin/` in order for a release to be
  accepted, regardless of who signed it: `kr`, `kr-attach-guard`, `kr-open-link`, `kr-controller`,
  `kr-worker`, `kr-describe-inference`, `kr-hook`, `kr-plugin-host`. The one exception is
  `kr-describe-inference` for Arm Windows (`aarch64-pc-windows-msvc`), where it is not built and
  not required. If any of those are missing, the entire release will be refused, and the refusal
  names each one it lacks.
- It is for this host's target, and this host's operating system is at or above its floor
  (the macOS release, or the GNU C library's version on Linux).
- It is newer than the current release.

Only then is it made read-only, flushed and renamed into `versions/`. What an archive says about a
file's mode or owner is not read: a file is a program when the manifest says it is.

There is a list of programs (`scripts/release-programs.json`) that the release builds and the
Windows release workflow read as well. A host holds a release that is being taken in to the list its
own build carries, and holds nothing already in the store to it. A release installed from a previous
build with fewer programs in its manifest can still be started, is still shown by `kr host
versions`, and can be updated to a release with all the programs that the host now needs. A program
is added to the list in the release that starts needing it. It's trickier to remove programs from
the list though: a release that stops carrying a program is refused by every host whose current
release was built with that program in its list.

A release that carries no update channel root can be installed with `kr host install`, which takes
the release's own word for what it is, and a host whose current release carries none, and that
recorded none at an earlier switch, has no key to check any other release against: `kr host update`
refuses every archive there, and says so.

## The handover

A control daemon is replaced by the release that updates the host, through
`host.update.handover`, which only the owner's own socket may call. A handover is an attempt: it
takes one of three steps, and only `prepare` begins one.

| Step | What the daemon does |
| --- | --- |
| `prepare` | Begins an attempt under a new identity. Closes its gate to new sessions, waits up to 45 seconds for the creates it has already started to settle, and answers with the attempt, its process, the arguments it was started with and the directory it was started in. The gate stays closed for five minutes unless the attempt ends first. An attempt already open is over. A daemon that cannot say how it was started, because its working directory was removed, refuses before it changes anything. |
| `stop` | Stops, when it names the attempt `prepare` answered and that attempt is the one the gate is closed for, within its five minutes. Refused for any other, so a daemon that was never prepared, one whose preparation lapsed and one whose attempt was ended or superseded are never stopped by it. |
| `resume` | Ends the attempt it names, or whichever is open when it names none, and opens the gate: the update is not going ahead. Naming an attempt that is already over changes nothing. Refused, `ENVIRONMENT_UNAVAILABLE`, once the daemon has been told to stop. |

An attempt ends at its first stop or resume, when its five minutes lapse, and when a later
`prepare` begins another. Every decision is made under the lock the gate is under, and a stop
names its attempt, so a stop that arrives late, after the update it belonged to gave up and
whatever came after, finds its attempt over and ends nothing. A daemon told to stop takes no other
step: it refuses to resume and to prepare, and one that has resumed refuses a stop, so an updater
that sees a daemon resume knows no stop of any earlier attempt will end it. A stop or a resume is
taken whatever the daemon can say of how it was started, and a step that answers an error is a
step that was not taken. Each step is claimed under its action identifier. A repeat whose answer was
lost gets that answer and begins no second attempt, and an identifier reused for another step is
refused with `ID_CONFLICT`.

A create that arrives while the gate is closed is refused with `RESOURCE_UNAVAILABLE`, naming the
release the host is being updated to; the caller creates the session again once the new daemon is
running. Every create the daemon had already started is finished before it answers `prepare`:
whichever release it launched, that worker has taken its own hold on its release by then. A create
that does not settle within the 45 seconds makes the daemon refuse the step, and the update waits.
Nothing a session is doing stops at any step: a worker belongs to the service manager, and the next
daemon finds it again.

An update that starts a stopped daemon again, or settles one an earlier run left, and finds a
daemon already holding the environment asks it to resume, naming no attempt, before it takes it
for the environment's daemon. One that resumes goes on serving, and no stop of any earlier attempt
can end it; one that has been told to stop is waited for until it has gone, and then the daemon is
started again as it was recorded. One that does not listen is either starting or on its way out:
it is waited for until it answers, or until it has gone and the recorded daemon is started. Where
another daemon of the store is starting meanwhile and holds the install lock for more than thirty
seconds, the environment cannot be looked at: the update says that, and names no process to stop.
A daemon that answers as the release asked for by the time it is looked at is serving, and is not
named either.

A release can be of another public major than the `kr` that updates to it, and a control daemon
admits clients of its own major only. The updater's looks at the daemon of the release it makes
current (the wait for it to answer, the look that names a holder, the service manager's start)
therefore also offer the majors that release's manifest lists in `public_majors`, admit a control
daemon's answer of one of them, and read from it only the hello's answer, which names its build.
Nothing else is sent to a daemon of another major, and one that answers another major than the
updater's is not asked to resume. A rollback to a release of an earlier major looks the same way,
from the later release's `kr`. A `kr` that has no such look switches `current` to a release of the
next major and then reports that the daemon did not start from it; `kr host update --archive` of
that release, run by its own `kr`, finishes the update.

The control daemon supports communication with a worker both at its current compatibility level and at each level it retains, which is the level of the newest release at the highest level below its own. The control daemon detects the level of each worker from the hello exchange and then reads and writes frames for that worker at the given level. Its hello offers its own public protocol and the protocol each retained level records, and a worker answers with its own, so a worker of an earlier public major at a retained level is reached as a worker of that major. If the control daemon meets a worker at any other level, it refuses to exchange anything but the hello with it (using the `UNSUPPORTED_SCHEMA` error) and logs which session it left running unreached, and why. If the daemon is started with a release whose manifest names a level it does not retain, it will not start up and prints that level.

## Stopping the daemon on its local socket

`host.stop` ends a control daemon at a request on its local socket. It is served on the host
account's own socket and asks for the right to manage the host; no device, paired party, plugin or
workflow method has a way to ask for it, and it asks for no confirmation. The daemon knows that a
stop was requested on its local socket, and no more: code that runs as the host's account can end
the daemon with the platform's own tools, and this request adds no power to it. A request that
carries a process bridge's origin is refused with `PERMISSION_DENIED`. The daemon keeps no record of
the request, and serves it while the host owes a fence and while the local owner's membership lease
has lapsed. `kr host stop` sends this request.

A stop closes the daemon's gate to new sessions and waits up to 10 seconds for the creates it has
already started, then goes on whether they settled or not. It never refuses for a create that does
not settle. It answers the daemon's process identifier, how many creates had not settled and how the
daemon was started: the arguments, the variables that decide where it keeps what it keeps, and its
working directory, which are null where the daemon cannot say. The daemon stops once that answer has
been written, has failed to be written or has waited five seconds for a client that reads nothing. A
create that was cut is resolved by the next start as after a crash, and the next start does not
launch it again. Nothing a session is doing stops: a worker belongs to the service manager, and the
next daemon finds it again.

While the gate is closed for a stop, a create is refused with `ENVIRONMENT_UNAVAILABLE`, and so is
an update's `prepare`, `resume` and `stop`; an attempt that was open when the stop came is over. A
`prepare` that arrives after the stop is refused at once. One that was already waiting for its
creates to settle when the stop came is refused in the stop's words when it ends, whether its
creates settled or not, and the gate it closed does not open again: the stop holds it. A second stop
finds the gate closed for a stop, waits beside the first and is taken. The answer to any
other request, a request for the launch alone included, does not stop the daemon.

With `launch_only` set, the request stops nothing, closes no gate and answers only how the daemon
was started. A request states `launch_only`; one that leaves it out is refused and stops nothing.
Under an owed fence the answer to either request is withheld as `OUTCOME_UNKNOWN`, as the answer to
any write is, and a stop still stops the daemon.

## A session that runs the release before

An update to a release that retains the level of the release before does not wait for a session whose worker runs that release. The new control daemon finds that worker and publishes its descriptor in the shape the worker reads. It sends it frames suitable for the worker's level. The session's worker, shell and agents are preserved. If the worker asks for its plugin runtime or for a draft before the daemon has found it, the daemon tells it to ask again; the draft steps `facts` and `begin`, which an agent makes before then, are answered unavailable and are not asked again. A mutation a paired device makes reaches the worker of the release before with the remote dispatch lease: before the daemon forwards a mutation other than a close, it takes the lease, bounds the deadline the worker is given by it and sends it with the mutation. The worker admits the mutation only with the lease, and holds that deadline and the revision the device's grant was checked at. A session created after the update has a worker of the new release.

Workers at the same protocol level can differ in how they handle an
[unreadable plugin index](../plugins/runtime.md#while-an-index-cannot-be-read).
Check the terminal for pending approvals even if an older worker clears a revocation warning.

The plugin host does not follow the level of a worker: every level the daemon retains records `kr-plugin-host/3`, which a host of this release serves beside `kr-plugin-host/4`, so one host serves the workers of every release, and the host the release before started is neither stopped nor replaced by the update. The new daemon adopts it when it runs, and the sessions of both releases bind their components in it. When none runs, because it crashed or because a worker first needs a runtime after the update, the new daemon starts its own `kr-plugin-host`. That needs no release store, so a build outside one starts a host in the same way. A plugin host takes no hold on its release: one whose release the store retires runs on from its open program until it ends, with the login session or a restart. A host that survives an update or a rollback serves the sessions of both releases until it ends, so a change to the plugin host (a fix, its engine, its bounds or its component interface) reaches the sessions of the other release only after that. A rollback leaves the host running, the older daemon adopts it, and an update after it adopts it again. A worker restores a component's checkpoint and replays what the component missed only from a host of the fourth protocol whose writer is open, which it is when every worker level its build retains speaks that protocol. A worker whose host speaks the third protocol alone, as one the release before started does, or whose writer is closed, rebuilds a restarted component from the broker's requests and says what it passed over. The checkpoint a worker holds does not depend on its connection: when a host ends and the next one, with its writer open, is started or adopted, the worker restores it there.

The new `kr` does not read a worker of another level in the shape it has. It accesses the worker using the worker's release if that release is available in the store, and a release is kept in the store while any worker is running using it. The new `kr-hook` does the same for a worker that admits the forwarder of its own release, and talks directly to one that does not.

- `kr attach`, `kr detach` and `kr agent-tools --stdio` replace themselves with the `kr` of the worker's release before they touch the terminal or read any input. `kr attach` and `kr detach` pass the session identifier and the options they were given, except `--environment`; `kr agent-tools --stdio` passes only `--stdio`. The new `kr` is started already holding the worker's release so an update cannot remove it before it starts.
- `kr status`, `kr share invite --live`, `kr close` when it reaches the worker itself, and all `kr question` commands don't replace themselves. Instead they do not read a worker at another level, and report which session they did not read, which release it is running and the command to run with that release's `kr`. `kr question list` prints this after printing all the questions it has found. When called with `--json` it includes this information under the `unread` key.
- `kr-hook` starts the `kr-hook` of the worker's release if its registration names a release that is different from its own, that release is in the store and its level is not the hook's own (every worker a release retains accepts a forwarder from its own release). The hook has half a second to complete, counted from its start across the hand-over. If less than a tenth of a second is left it goes on directly instead. If it takes over after the half second has passed it answers neutrally.

If a worker is at another level and `kr` runs outside a store, or the worker's release is not in the store or an update is removing it, `kr attach` and `kr detach` are refused with exit code 8 and `UNSUPPORTED_SCHEMA`, and each call of the contact tools is refused with that code. The refusal names the worker's release and, where the store holds that release's `kr`, the command that reads it. A `kr-hook` in the same case talks to the worker directly. The `kr` commands above offer a worker the `kr`'s own public major only, so a worker of another public major refuses the hello: no `kr` hands over to it or names its release ([the support window](../releases/support-window.md#sessions-that-outlive-an-update)). `kr status` then asks the control daemon, `kr share invite --live` and a `kr close` that reaches the worker itself exit with 3, `kr question list` leaves the worker out, the other `kr question` commands report that the session cannot be reached, and each call of the contact tools answers `NOT_IN_KR_SESSION`. `kr-hook` offers no public major, so its hand-over does not depend on one. A worker of another public major cannot answer that guard. While one runs on the host, `kr share invite` without `--yes`, `kr privacy delete`, `kr backup setup`, `kr backup restore` and the terminal confirmation of a ceremony on a host with no owner yet are refused with exit code 8, whichever session they name.

## Environments whose daemon did not run

When a control daemon starts, it migrates its registry if needed to the schema it reads for its
release. This migration does not run for all environments of a host, for instance if a second user
account, container or WSL distribution with a control daemon has not had its daemon run since an
earlier schema step. The update command only reads the registry at the schema for its release.

When a registry is at an earlier schema, the update command migrates it. It does this once every
daemon has stopped and it has taken the install lock and the lock for each environment, for each
environment whose registry records an earlier schema. It runs the registry migration for the
environment, the same as the control daemon does when it starts, and then it classes the registry
the same as other registries at the schema for the release for the command. It does not migrate a
registry at the same schema as the running release. The migration commits for each step,
so if the update command fails part way through, the registry will be at the version for the last
step that completed and the current release will continue from that point. With `--json`, it
includes in the `carried` list in the output the details for each registry it brings forward: the
environment, the schema it was at and the schema the migration brought it to.

The update command carries forward a registry to the schema of the release that runs it, because
that is the only release whose migration code the running program has. The registry will remain at
this schema until the control daemon for the environment runs for the new release the first time, or
until a later update carries it on. Changes in the registry's rows that a schema after the running
release's makes will not apply to the environment until that time.

If the update command cannot carry forward a registry, for instance because the registry is at a
later schema than the release reads, is missing a table or the command fails to carry forward the
registry for a step, it exits with status 1. It reports the environment and schema of the registry
it failed to carry forward, then starts again every daemon it stopped from the release still current
and does not switch the release. It never makes a table again, empty, for a registry that is missing
one, because the command would then not detect any running worker when it reads the empty registry.
An update that waits or fails after it carried a registry says in its message which registries it
had carried, which were then at the schema this release reads, and names any recorded environment it
could not reach, as below. A check carries nothing. An update to the release that is already
current, once it has settled any update an earlier run left part way, looks at no environment. So
neither lists a carried registry.

The update command does not fail if it cannot find the state for an environment. The store will list
the roots served by a previous control daemon for the environment, but the update command cannot
look at the identity for the environment because what holds it is not there, perhaps because the
container or distribution has stopped or a directory has been unmounted. It reports the roots and
reason in the outcome of a finished update or of a check, or as `not_reached` with `--json`, and
continues with the other environments. If a control daemon is running for the environment, it is
not handed over and keeps the release it runs. The update command does stop, before it stops anything, if
it fails in any other way to look at an identity; a link, or a file that is not a regular file, is
among those failures.

A state root that only a command registered is never handed over: the update does not prepare, stop or restart anything for it, and a root it cannot look at is named as not reached. A root that is not there holds nothing and is not named.

## When an update stops part way

The store's record says how far an update came, and each daemon's restart is recorded before that daemon is told to stop. The update stays recorded until every daemon it stopped answers again. The next `kr host update` or `kr host rollback` looks at what `current` actually names. Naming the release the update started from, the switch did not happen: every daemon the update recorded is started again from it, and the new release stays staged. Naming the new release, the switch happened. `kr host update --archive` of that same release starts every recorded daemon that is not running from it, and one that runs and does not answer as its daemon is named with how to stop it. Any other run asks each recorded daemon whether it answers as a daemon of the release now current, and starts none: a daemon of a release that failed may hold its environment and answer nothing, and every run that started it again would find the environment held again. Each look at an environment, before a daemon is started in it, waits up to thirty seconds for a control daemon that is starting; when that runs out, the daemon is not started. A daemon that still does not start leaves the update recorded, and the run exits with 1:

```text
kr: an update an earlier run left part way is not settled yet: a control daemon it stopped did not start again: the control daemon of environment 7c9e… (process 4242) is still running and does not answer; stop it with `kill -KILL 4242` and run kr host update or kr host rollback again; try kr host update --archive of the release now current to start it again, or kr host rollback to go back to 0.1.0+aaaaaaaaaaaa; if kr itself cannot run the command, get help at reach.kala.to/support
```

If an update that has switched leaves a daemon that cannot start, there are two ways out. `kr host rollback` goes back to the release the update began from (see "Rolling back from an update whose daemon did not start"), when that release reads every store as the failed release left it. `kr host update --archive` of a release that does not have the fault goes on past it: the archive is checked before any daemon is started, the daemons the failed update owed are started from the new release, the release that failed becomes the previous one, and nothing stays recorded. If the archive is of the release that is already current, the daemons owed are started from it and the update is settled, or, if one does not start, the situation is reported as above. An update that has not switched cannot be rolled back; if its daemon does not start from the release that remains current, it holds every update and rollback until it does.

## Rolling back

```sh
kr host rollback                                # to the release this host was on before its last switch
kr host rollback --to 0.1.0+aaaaaaaaaaaa        # to another release the store keeps
```

Like `kr host update`, `kr host rollback` switches to a different release by surveying the workers of all live sessions and handing each control daemon over to the target release's. Like `kr host update`, `kr host rollback` records what it has done, so that a run which stopped part way is settled by the next run. Like `kr host update`, `kr host rollback` does not affect any live session. The session's worker, the session shell, and all its agents continue to run the release they were started in, and that release remains in the release store as long as anything holds it.

`kr host rollback` can be run only using the `kr` binary of the current release. The release to roll back to, either given with `--to` or the release that was current before the host was last switched, must already be in the release store (`kr host versions` lists the releases it holds) and must be older than the current release. (To go to a newer release, use `kr host update --archive`.) The target release’s manifest is read from the release store; it is not checked against the update channel’s root again, as it was checked when the release was accepted into the store, and the root may have changed since. If no release is given with `--to` and there is none to roll back to, `kr host rollback` exits with exit code 2 and says to name one with `--to`.

If the target manifest lists the transfer journal, `kr host rollback` will find the maximum version number readable by the target version. That maximum version number will be the value of `reads_through` in the manifest, if present, or `version`.

If that value is less than 7, then any version 7 transfer journal will be modified to be version 5 before examining any of the stores. Any `paste_settlements` table and any rows in that table will be preserved. A version 8 transfer journal, which holds the columns of an offered file, is not modified, and the rollback is refused for it. If the target version reads through version 6, the version 6 transfer journal will be left as is.

If that value is less than 6, then any version 6 transfer journal will be modified to be version 5 before examining any of the stores. This will be accomplished by writing out the binding revisions of the drafts table to a `draft-revisions.sqlite3` file next to the transfer journal and attempting to open a `prompt-markers.sqlite3` file (writing an empty version if it doesn't exist). (The target version will ignore these files if they don't correspond to a store in the target version's list.)

If writing a version 6 or 7 transfer journal fails, it will be left at its original version. Any transfer journal which was successfully modified to be a version 5 transfer journal will be listed. If the overall process was successful, these will be included as a list of records with `environment`, `from` and `to` in the `brought_back` field of the `--json` output. If the overall process was not successful because another journal or store prevented the switch, the error message will include a list of transfer journals which were successfully modified to be version 5. The rollback does not undo those changes. A journal stays at version 5 until a daemon migrates it again, which can happen when the current daemon restarts after a refused switch.

When the release it goes to reads the transfers journal below version 6 and lists no store named `draft-revisions`, that release keeps no binding revision for a draft: it records a prompt that names a draft written for an application under the binding revision in force at the prompt, not the one the draft was written under. The rollback ends no draft and says so, in its lines and in the `draft_limit` member of `--json`. No release carries the text of a draft to an agent on such a prompt, so what it makes is a record, not a delivery. When the host is updated again, the draft is kept as the record of what that session was sent, and the record is not repaired. A release that reads the journal at version 6, whether it writes that version or reads it through, refuses a draft that holds no binding revision, so the rollback says nothing of this for it.

When the release a rollback goes to lists no store named `prompt-markers`, that release never opens `prompt-markers.sqlite3`. A prompt it records writes no marker, and a restart-bound start of it raises no fence. The markers the file already holds stay, and a file that has one keeps it. The update that follows adds no marker for the prompts the older release recorded: a file of such a prompt gets its first marker from the next successful record of a draft that names it, and has none until then. The rollback prints no line for this.

If a live session’s worker is running at a compatibility level that the target release’s control daemon will not speak, `kr host rollback` waits: it exits with exit code 9 and names the session. This is true both if the session was found during the first survey, when no daemon has been stopped, and if it was found later, after some daemons had been stopped; each daemon that was stopped is started again in that case.

```text
kr: the rollback to 0.1.0+aaaaaaaaaaaa waits: session 7 runs kr-worker/0.2.0+bbbbbbbbbbbb with protocol 0.48.0, which the control daemon of 0.1.0+aaaaaaaaaaaa does not speak; run kr host rollback again once that has changed
```

### Rolling back from an update whose daemon did not start

An update can switch `current` and then find that a control daemon it stopped will not start from the new release. That is the case a rollback is for. It goes back only to a release that reads every store as the failed release left it. Once the registry is at version 28, which the update to this release or its daemon brings it to (through version 18, the first schema whose device table an earlier release cannot read), a release before the one that wrote version 27 refuses it, so a rollback to one is refused; the way forward is `kr host update --archive` of a release that fixes the fault. The update stays recorded as switched. `kr host rollback`, run with the `kr` of the release now current, goes back to the release the update began from. It does not take the release before that, which is what a rollback takes when nothing is left recorded. After two updates that each left a daemon that did not start, it takes the release the first began from, which is the last whose daemon ran. `--to` still names any older release.

The rollback does not start the daemon of the release that failed. It asks each daemon the update recorded whether it answers as a daemon of `current`. If every one does, the update is settled and the rollback goes back from there as it does after any update. If not, it takes the same survey, hands over the daemons that run, checks the stores, takes the locks and switches, as for any switch. After the switch it starts, from the older release and in the way the record says each was started, every daemon it stopped and every daemon the failed update still owed. Where the failed update and the rollback both recorded a daemon for an environment, the rollback's record, which is the newer, is used. The release that failed becomes the previous release and stays in the store.

The check of the stores is the one every switch makes, against the stores as they stand. A control daemon of the release that failed may have changed a store before it ended, so the older release can find a store at a version it does not read. The rollback is then refused, naming the store, and the failed update stays recorded. The same holds when the host keeps an adapter list that an organisation's policy states and the older release applies no such list: the rollback is refused, naming the organisation. Where the list is in the environment of the control daemon that did not start, `kr organisation withdraw` cannot be run. In both cases `kr host update --archive` of a release that fixes the fault goes on past the refusal, so a store the older release cannot read, or a list it would not apply, does not leave the host with no way forward.

A rollback, or an update that goes on past a failed one, that stops before its own switch leaves the failed update recorded, with the daemons it had stopped added, and the next run takes it up again. One that stops after its switch is finished by `kr host update --archive` of the release now current, which starts what it and the failed update owed from that release, whatever state the record shows, because the run goes by what `current` names. A `kr host rollback` after it starts none of them: it asks, as above. The trust the host holds is never lowered on the way: the root the failed update recorded is kept even if the root file of the release that failed is gone, and a root file that is there and cannot be read refuses the switch, as it does for any switch.

A daemon of the release that failed that holds its environment and does not listen is not stopped by the updater, as no daemon it did not stop is. The rollback, or an update to a release that fixes the fault, waits with exit code 9 and names the process in its message, with the `kill -KILL` command that stops it. A daemon that listens and does not answer holds the update with exit code 9 as well, and the message names the environment only. Run the command again after stopping the daemon with the given `kill -KILL` command. A daemon that is still starting holds the store's start lock, and the message then names the process that holds each environment no daemon answered for, where one does; where none is named, run the command again once the daemon has started or stopped.

Four limits. A rollback without `--to` takes the release the chain of failed updates began from, or, when that is the release now current, the one the last of them began from. When the release it takes is not older than the current one, it is refused as not older: name an older release with `--to`, or update to a release that fixes the fault. That is so after a rollback whose daemon did not start, when no earlier failed update is recorded, because the release it left is then the one a rollback would take. The registry of an environment is copied to the temporary directory to be classed, so a registry too large for that directory refuses the rollback, naming the environment. An archive of the release now current is checked against the root the host trusts. After a rollback across a change of that root, it is refused, so the daemon the rollback could not start is started by hand or by an update to a later release. And the `kr` used to run a rollback must be from the current release. It is therefore not possible to run a rollback from a release whose `kr` cannot run.

### What a daemon started again keeps

A control daemon that an update, a rollback or the undo of a refused switch starts again is started with the variables that decided its paths in the daemon it replaces, and with none of those that the `kr` which starts it has and the daemon did not. When a daemon makes way it states the value of each of `HOME`, `TMPDIR`, `XDG_RUNTIME_DIR`, `XDG_STATE_HOME`, `XDG_CONFIG_HOME`, `KR_RUNTIME_DIR`, `KR_STATE_DIR`, and on Windows `LOCALAPPDATA` and `USERPROFILE`, that it has, and which it has none of, together with the directory it reads its configuration document in. The store's record keeps both, and the daemon is started again with exactly those variables, whatever the `kr` that starts it has. It inherits all other environment variables from `kr`, as before. A daemon that cannot state one of them as text does not make way, and the update waits with a message that names the variable. A record that a release from before 0.66.2 left holds no variables, and its daemon is started as it always was, with the environment of the `kr` that starts it.

Whether a daemon is started again by the service manager is decided by the configuration document it reads, at the directory it said: where that document chooses the service start, the manager starts it, with the manager's environment, and any other daemon is started as above. So a daemon a person started by hand whose document chooses the service start is started again by the manager, and a daemon the manager started whose document chooses nothing is started again as above. The manager is asked through the definition `kr host startup` wrote, which is found from the `HOME` and `XDG_CONFIG_HOME` of the `kr` that asks it: a `kr` run with other values for them cannot start the daemon that way, and says so.

The configuration document is looked for where a daemon that made way said it reads it, as well as where the `kr` that runs the update puts it, and wherever a daemon of the store or a command recorded that it reads or writes one. The first is where the restarted daemon reads it; the second is where a daemon started later by a command of the same account would; the records cover a daemon that has stopped and a command that wrote under variables of its own. A document that a person writes by hand where no program recorded a path is not looked at. A daemon of this release that meets a document it cannot use fails closed, changes nothing and creates no new session; `kr doctor` reports it and says how to put it right. A daemon from before the first release that holds that rule (0.69.0) uses the defaults and changes nothing.

### What the older release has to be able to read

Rolling back is only safe if the stores on disk are in a format that the target release can read (see "Stored formats"). After stopping all control daemons and locking all environments, but before anything is brought forward, `kr host rollback` opens each store the target release’s manifest specifies, at the path that manifest gives, and reads the policies applied for organisations whether or not the manifest names them. If a store is at a version that is not in the range of versions the target release reads for it, `kr host rollback` does not switch to the target release or bring any store forward, starts again each daemon it stopped, and exits with exit code 1, naming the stores that cannot be read, the environments they are in, the versions they are at and the range of versions that the target release reads for them:

```text
kr: the switch to 0.1.0+aaaaaaaaaaaa was not made, and no store was brought forward, because the stores cannot be checked, or are not ones it reads, as they are: registry of environment 7c9e… at …/registry.sqlite records schema version 7, and 0.1.0+aaaaaaaaaaaa reads versions 1 to 6
```

`kr host update` performs this same check before it switches to a new release. In performing this check, `kr host update` and `kr host rollback` follow these rules:

- A store that is not mentioned in the manifest of the target release is not checked; the target release does not read it. The one exception is the host's policies applied for organisations (see the next rule). Similarly, a store that does not exist yet is not checked; the target release will create it and write it at whatever version it will write it, and any subsequent release which reads that version will be able to read it.
- If a record does not have a version, it is taken to have the version specified by the manifest of the target release for that case (which will be 0 unless the manifest says otherwise).
- If a database lacks a version number, or has more than one version number, a record is not JSON (or is not a map in canonical encoding when the containing store is recorded as being a member of a CBOR map), a store has a version number that is not a whole number, or a store is not a regular file, it is refused by name as not having a version number that can be shown to be in range.
- As always, a configuration document that can’t be read, or whose version is not a whole number (so also a number above 18446744073709551615, which cannot be read as one), is not refused by the check. A daemon of this release that cannot use it fails closed instead, and one from before the first release that holds that rule (0.69.0) takes the defaults. If the document can be read and has a whole number as version, it will be treated like the other stores. So if the version is not within the range specified in the manifest of the target release, it will be refused (so also if it’s too small or if it’s larger than the version of any release that will read the store). The configuration document will be looked for in the directory its daemon said it reads it in when the daemon made way, in the state directory of the environment, where this `kr`'s own environment variables put it, and in the home directory of the account under which `kr` is run. A daemon that made way is started again with the variables it had, so it reads the first of these. The others are where a daemon started later by a command of this account would read it. An environment with no running daemon says nothing, and a document that only a daemon started later with other variables would read is not looked at.
- A registry that is behind the version the running `kr` reads is brought forward by an update before the target release meets it, so the check uses the version that the running `kr` reads and the refusal says so. A rollback brings no registry forward: the release it goes to reads a registry no newer than its own or than the version it reads through, and the schema of the running `kr` may be beyond that, so the check uses the version the registry has. A registry behind the schema of the running `kr` was not opened by a daemon of that release, so the workers it records are classed from a private copy brought forward to that schema; a worker that holds the switch still holds it. The registry is not migrated and no record of it changes; the check takes into the file what a daemon that ended by a signal left in its log, as an update's does. Nothing is brought forward before the check.
- The names of any stores, specified by the release to be switched to, that have a scope or a way of recording their version that the running `kr` doesn't know about will be listed as stores the release to be switched to won't be able to read.
- A host that found its policy restored from an earlier state keeps a record of it, `restored-policy.cbor`, in a store of its own that a release from before it does not name. That release neither reads nor writes the record, so a rollback to it is not refused and drops the wait the record holds: it serves the restored policy to remote devices as it always did. The record stays on disk with the list it holds of the devices and shares the wait owes, and the update that follows reads both and waits again until the person at the machine has revoked what is still live on that list and confirms the policy with `kr host policy --confirm`. A record that the update check cannot read as a canonical map with a whole-number version refuses `kr host update` to a release that lists the store, until that confirmation removes it. A record that the check passes and the daemon cannot read (a member missing or unknown, permissions wider than the owner's) makes the host wait and does not stop the update.
- A release whose manifest lists the `configuration` store below the version where the owner's limits arrived (version 5) refuses a configuration document that has a `limits` member in `ceilings`, whatever the member holds, and a registry that records such a document as the one it accepted: its control daemon would refuse either one whole. The check reads each configuration file it finds, in the places named above, and the accepted copy in each registry it finds, after taking into the registry file what a daemon that ended by a signal left in its log. The member counts as set in any form: a value, `null` or an empty object. The switch is refused, in the same way as for a store that cannot be read, naming the environment, the file or the registry, and the way through: remove the member from the file and run `kr doctor` while the control daemon runs, which accepts the file and records it. Unlike the version rule above, a file or a copy that cannot be read, or is not JSON, is refused here, because whether it sets limits is not known. A release that lists version 5 or later is not refused for the member.
- A release whose manifest lists the `configuration` store below the version where the platform proxy switch arrived (version 6) refuses a configuration document that has a `platform_proxy` member in `network`, whatever the member holds, and a registry that records such a document as the one it accepted: its control daemon would refuse either one whole. The check reads the same files and registries as for the owner's limits, and the member counts as set in any form: a value, `null` or an empty object. The switch is refused in the same way, naming the environment, the file or the registry, and the way through: remove the member from the file and run `kr doctor` while the control daemon runs, which accepts the file and records it. A file or a copy that cannot be read, or is not JSON, is refused here too, because whether it sets the switch is not known. A file or copy that sets both members is refused once, for the limits, by a release that lists the store below version 5, and the switch is refused again for the platform proxy switch when the limits are gone; a release that lists version 5 reads the limits and refuses the platform proxy switch alone. A release that lists version 6 or later is not refused for the member.
- A release whose manifest names no `organisation-policy` store ignores the file in which the host keeps the policies applied for organisations, so a switch to it would lift every adapter list those policies state. The check reads the file in each environment it surveyed, with the daemons stopped and the environment locked, and refuses the switch, in the same way as a store that cannot be read, when the file states an adapter list for an organisation. The refusal names the environment, the file and each organisation. The way through is `kr organisation withdraw <id>` for each of them, after `kr organisation exclusive off` on a host that is exclusively organisation-managed; a policy that states no list lifts nothing. A file that cannot be read is refused, because the lists it states are not known. The check names an entry of an enrolment the host no longer holds as well, because it reads the file and not the enrolment: such an entry is not listed by `kr organisation list`, and starting the control daemon of that environment drops it, after which the rollback goes on. An environment the survey could not reach is not read, and a control daemon that starts there later from the release the host went back to applies no list.
- A workflows journal is made and kept at schema version 8. One that holds a revision with an `apply_diff` node when a daemon of this release first opens it, or that is given one later, is raised to version 9. The first re-arm that moves a chain's budget to its next generation raises the journal to version 10, in the transaction of the re-arm. The re-arm writes the record that ends the chain's attention item, and a release that does not know that record cannot read it. Version 10 has no table or column that version 9 lacks. A refused re-arm, a repeat and a re-arm that fails later leave the version as it is. When a re-arm raises a journal from below version 9, the hold on its stored `apply_diff` nodes is made first, in the same transaction, so version 10 says the hold was made, as version 9 does. The hold leaves a journal at version 9 or 10 as it is. A journal in which no re-arm of this release moved a chain stays below version 10. The release before writes version 7 and lists no read-through for the store, so it reads none of these versions: a rollback to it is refused for a workflows journal at version 8, 9 or 10, naming the workflows store.
- A transfers journal is made and kept at schema version 8. A daemon of this release raises a journal at version 5, at version 6 once the draft binding revisions it holds are kept beside it, or at version 7, to version 8 when it first opens it. Version 8 adds the columns that a snapshot of an offered file needs to the table of snapshots, and one index; it changes no row, and a snapshot that an earlier release made belongs to no offer and keeps its own expiry. The release before writes version 5 and reads through version 6, so it reads no journal above that: a host that this release started cannot go back to the release before it, and a rollback to it is refused for a transfers journal at version 8, naming the transfers store. No step brings a journal back from version 8.

### Agent installations and rollback

If you have already attempted to connect to the agent at least once, the host may refuse a
rollback even if you do not remove the integration. The host checks two different stores
separately for each environment. If the target release lists either store and can only read it up
to version 2, a version 3 file in that store prevents the switch to that release.

The `agent-tools` store records a user removal at version 3 even if there was nothing to
uninstall. The installation record stays at version 3 during a protected reinstall, after it
finishes and through later repairs. An ordinary first installation uses version 2 for this
record.

The `agent-tool-actions` store records results from the current user installation method at
version 3, including a skip or an unfinished change. A user removal, a reinstall after removal
or a setup request that leaves a protected connection unchanged uses version 3 for both the
dispatch marker and the result. An interruption can therefore block rollback before the host
records a result.

The version of the dispatch marker will be 2 for an ordinary first installation. A project
installation or removal uses version 2 for both the marker and the result.

Make sure you are using a release that can read both stores. You can use
`kr host update --archive <file>` to update the host with a compatible archive. Keep the records
and receipts. Without them, the host can mistake a removal for a first installation.

### A package that needs a newer SDK

The check of the stores does not look at installed packages, so a rollback can leave a package installed that the release it goes to will not run.

Each release implements one version of the plugin SDK, and each package states the SDK versions it was written for in the `sdk_range` of its `plugin.json`. A release refuses a package whose range does not admit its own SDK version. A build that tests the range first reports the range and nothing else. A build released before that reports the connector table it cannot read first and the range after it; both refuse the package.

A refused package stays installed and is not activated, and sessions start without the integration it carries. For the Codex package that means Codex runs as typed, with no gateway, until a package that the release admits is active again: a version of the package whose range admits the release's SDK, or an update of the host to a release whose SDK the package admits. A session that started while the package was refused keeps the integrations it started with, so Codex runs without the gateway in that session after a package the release admits is active too: start a new terminal session. A release's bundle does not put an older package back, because the seed installs a bundled package once and never replaces an installation.

The same holds wherever an older release meets the package: a worker that outlives an update of the controller, a second host of an older release on the same store, and a package installed by hand. A build released before the check of the range fetches and stages a package for a newer SDK and then refuses it, and that refusal leaves the installed release in place. That holds for the fetch path only. Where a host of a later SDK has extracted the package into the same store, a released build installs it by its digest with no range test, the installation record changes to the newer release, and the worker then refuses the package: the person installs the older release of the package again, or updates the host to a release whose SDK the package admits. A build from this one on refuses a package for a newer SDK before anything is fetched, and keeps the installed release. It also gives the package check that the worker runs on an installed package to every package that it takes from the store: one that it installs by its digest or through its entry, and one that it enables after its repository was removed. A package that the worker would refuse, for its range or for any other finding, is refused with the words of the check, and the installed release stays. So an installation never records a package that the same build's worker refuses.

### What is kept, and what does not go back

A host signs in as `kalareach-host` when the account service offers the scope that lists computers,
and as `kalareach-desktop` when it does not. A host that signed in before this release is signed in
as `kalareach-desktop`. After a host signs in as `kalareach-host`, roll back only to a release that
can read that client identifier in both saved sign-ins and queued revocations: this release and
later ones can, and an older one cannot refresh or revoke that sign-in. If you cannot tell which
client the host signed in as, sign out before you roll back. (A release that cannot read it starts
new sign-ins as `kalareach-desktop`.)

A host that signed in as the desktop client will continue to refresh and revoke using the
desktop client identifier. The daemon uses the desktop client identifier for older queued
revocations that don’t include a client. Similarly, the separate storage sign in will always use
the desktop client identifier.

Before rolling back below that release, run `kr account sign-out` while the host is running.
Check that the revocation reached the service. If the revocation does not reach the service, you
will need to end the sign in through your [account page](https://reach.kala.to/account). (The
older version of the daemon will try to do the queued host revocation with the desktop client
identifier. The service acknowledges the request without ending the host grant, and the daemon
discards the queued revocation.)

If you have already rolled back to a release that is too old, the older daemon cannot read the
host sign-in. End any affected sign ins from your account page, then return to a compatible
release and sign out locally. If you cannot return to a compatible release, follow the [removal
guide](remove.md#12-the-state-folder-and-the-keys) to identify the item ending in
`account/session` for this environment and account service. Only remove the one sign in, then
sign in again.

The release that a rollback leaves becomes the previous release and stays in the store. The store keeps the current release, the previous one, one staged for a later update, and any release a running program holds. A session started under the newer release keeps that release in the store, and `kr host versions` shows it as held.

Rolling back will not decrease the root the host will trust. A release contains the root with which the release was built (a first release that carries no root adds none). The host stores the newest root of any release it has been switched to. When `kr host update` or `kr host rollback` is run, before the environments will be surveyed or any daemon will be stopped, the root the switch will settle on will be calculated: the newest of the root stored on the host, the roots of an update that is still recorded or that failed, the root of the release the host is currently switched to and the root of the release to which the host will be switched. That root will be stored when the update is recorded, before any daemon will be told about the update. When the update is settled, the root the host will trust will be taken from the recorded update. No releases will be read when the update is settled. So the root stored on the host is never replaced by an older one. (If an update was recorded by an earlier build of `kr`, the update doesn’t contain the root. When that update will be settled, the root will be calculated from those roots of its two releases that can be read, as they stand.) When `kr host update` is run, the new release will be checked against the newest of the root stored on the host, the root of the release the host is currently switched to and the roots of an update that is still recorded or that failed. So after rolling back to a release with the first root, archives signed with a key the newer root retired are refused. If a root can’t be read or if two roots have the same version but are different, an error will occur when `kr host update` or `kr host rollback` is run, before any environments will be surveyed or any daemons will be stopped (after an unfinished update will be settled).

To move forward again, give `kr host update --archive` an archive of a newer release. An archive of the release just rolled back from can be given just like any other archive, except that the copy of it in the store can't be replaced while a session of that release is live, and the update then waits, exiting with exit code 9. This does not hold for a release that carried a rotation and whose manifest only the retired key signed: after a rollback to the release before it, that archive is refused like any other signed with a retired key, and the way forward is a later release signed with a key the newer root names.

When a host is rolled back, the control daemon of the release the host is rolled back to is started with the arguments of the control daemon it replaces and the variables that decided its paths, or, where its document chooses the service start, by the service manager from the definition that was created when `kr host startup` was run. If for some reason it cannot be started, the rollback is still recorded, and `kr host update --archive` of the release that is now current will check the archive and then try to start it. (`kr host rollback` after that, however, will not try; it asks. Where no earlier failed update is recorded, the release it would take by default is the one the rollback left, which is not older than the current one, so it needs `--to` to go further back. See "Rolling back from an update whose daemon did not start".) It can also be started manually, by running it with whatever arguments it needs. (The service definition that `kr host startup` created runs the control daemon through `current`, so it always runs the control daemon of the release to which the host is switched.)

When `kr host update --check` is run, the stores will not be checked. But if a store is listed in a way this version of `kr` doesn’t know, the store will still be refused and a release without a store in its manifest cannot be rolled back to. Stores that are mentioned in the manifest of the release the host will be rolled back to but that are not present on the host, and environments that can’t be reached, will not be checked. A `kr` command that writes a stored record between the check and the switch is held off by the writers' lock (see "The writers' lock"). The registry stores session create requests, closure records and the configuration it accepted, and most changes to those raise the version of the registry, so a rollback across such a release is refused unless the release it goes back to reads the raised version through. On Windows the stores are checked as on every platform.

## Stored formats

Every database or JSON record that a program keeps under a state root and reads back is a store, and every store has a version. The lock names what is not a store, and why: for example the per-session journals, which keep the archive's own rule, locks, markers and logs. A store's version is the version of all its tables and all the values kept in them (for the registry, that includes the create request recorded for a session, the record made when a session closes, and the configuration document an environment accepted). That version is recorded in the store, as the one row of a table, as SQLite's own `user_version`, or as a member of the record. Changing any of those, a table or the kind of value kept in one, raises the store's version, and the release carries the step that takes an earlier store forward. Note that these migrations increase the version number. Rolling back versions can involve lowering the version number of the transfer journal. A release reads stores from the lowest version it brings forward up to the version it writes, and refuses a store that is above that.

A release may also read through the next version of a store without writing it: its manifest lists the store with `reads_through`, the version up to which it opens the store as it finds it and migrates nothing, and the update check and the rollback check accept a store at any version up to that one. This is how a store moves in two releases. The release that reads version N+1 while it still writes N is retained before a later release writes N+1, so a rollback to the retained release is not refused for a store at the new version. A release lists `reads_through` only for a store whose next version a change already defines, and never for a change to what the release itself writes. Four kinds of change qualify: a removal; a rule its own rows already satisfy; members added to a row, where a row that holds none of them means at the next version what it means at the version the release writes, and the rows the release writes stay valid at the next version; and a word added to the values a column of a row holds, where the release knows the word, writes none of it, and the next version's tables are exactly those of the version the release writes. The release reads a row that holds none of the added members as a row of the version it writes, and refuses a row that holds one, whole. Refusing whole means reading nothing of such a row: not as no row, and not without the member, since either could lift a restriction the row holds. A host that cannot read the configuration document fails closed and keeps the restrictions it accepted before. The control daemon does not start over a copy of the accepted configuration document in its registry that it cannot read, because that copy holds those restrictions. Sections of a higher level are another rule, in "Configuration levels". Any other change to a store takes its own version. When checking a transfer journal against the target version, the relevant journal version is the one as modified by the above steps. For other stores, rolling back across a version change requires that the earlier version read through the later version.

The delivery store was the first: the release before and this release both write version 11, which is version 10 without the payload type `signed_authority_object` (a type nothing produced) and nothing else. This version reads through the next version of the backup store, the registry, the configuration document and the login items record. The attention store is written at schema version 16, which is version 13's tables with three more words among the rules an item holds, `attention.automation_notice`, `attention.agent_waiting` and `attention.quiet_item`; this release raises an item of the second when an agent in a session tells the host that it waits for the person, and an item of the third when a program of a session offers a web address to the owner's phone. No release wrote version 14, which the release before this reads through as version 13's tables with the first word: a store at 15, at 14, at 13 or below is brought forward when the daemon opens it, with no table changed, and a store at 17 is refused whole and left as it is. A row that names a rule a release does not know is refused whole by that release. The release before this refuses a store at 16 by its number, and the rollback check refuses a rollback to it first. The configuration document is written at version 6 and read through version 7, which is version 6 with members added to `ceilings`. A document at version 7 that holds no member of `ceilings` this release lacks, in any form, is read as a document at version 6, and the next edit writes it at version 6, unless the document's level is above this release's, which no edit rewrites. One that holds such a member is refused whole, in the file and in the copy the registry keeps of the document it accepted. The registry is written at schema version 28 and read through 29. Version 16 adds one nullable column, `reads`, to the table of kept action answers. It holds what the entries of a revocation's answer read, so that a repeat of the revocation after a restart can tell which of the names the answer owed are listed now. An answer kept without it, as every answer of an earlier release is, reads as one whose reads are not known. Version 18 lets a device that was paired with a host be paired with it again: the table of paired devices no longer holds an endpoint identity unique for ever, and an index allows one record of an endpoint identity that has been neither revoked nor expired, while an ended record stays under its own device identifier. The same version adds the device that answered an owner confirmation to the table of confirmations, and the device an invitation was refused for to the table of invitations. The step from 16 to 18 rebuilds the device table and writes the version in one transaction. A registry at 16 or earlier, at 18, at 19, at 21, at 22, at 23, at 25 or at 27 is brought to 28 when the daemon opens it. No release writes version 17, 20, 24 or 26, and a registry at one of them is refused as a version no release wrote, with nothing brought forward in it. Every release before the one that wrote version 27 refuses a registry at 27 or above, and a rollback to one is refused on every host, whether or not it enrolled a presence signer, because the file records 28 once this release's daemon has opened it. The release that wrote version 27 reads a registry at 28 as found, so a rollback to it is not refused for the registry. A failed update goes forward with `kr host update --archive` of a release that fixes the fault, as "Rolling back from an update whose daemon did not start" says. Version 19 is schema 18 whose copy of the accepted document can be at version 4, with no table or column added, and the step from 18 to 19 writes the version and nothing else. Version 21 adds two tables, `boots` and `grant_starts`: the first holds, for each boot this host started in, its place in the order of boots, the highest reading of the host's order counter recorded in it and whether the host can still tell it from another boot, and the second holds, for each grant that has one, the host's reading of that counter where the grant's access began. A grant has none when it was written in a boot the host could not tell from another, when it is a voice grant, when it is a proposal whose point a start deleted, or when the host's order counter read zero at the decision that began its access, which is a counter that failed to answer. Version 22 is schema 21 whose copy of the accepted document can be at version 5, with no table or column added, and the step from 21 to 22 writes the version and nothing else. Version 23 is schema 22 whose kept answers can name one more refusal code, which no program of this release puts into a kept answer, with no table, column or row changed, and the step from 22 to 23 writes the version and nothing else. Version 25 is schema 23 with the answers of `voice.credential.set` and `voice.credential.remove` kept for a retried call; the step from 23 to 25 adds no table or column and writes the version. It is not compatible with the release before it: the answer kept for a started `voice.start` holds how the device reaches the call as one union, and an answer that an earlier release kept with the broker's three members is rewritten to it, so that release does not decode an answer so rewritten. Version 27 adds the table of enrolled presence signers, a unique index that gives a signer's key one live row, and a column of the table of owner confirmations that names the signer row that gave each answer. It also lets the stored proof of an owner confirmation hold an optional authenticator member, which changes the schema of that proof; a proof stored before holds no member and reads as it did. The step from 25 to 27 writes the version and nothing else, because the pairing tables' own open has made the table, the index and the column by then. An earlier daemon would also refuse a stored proof that holds the member, since the proof's schema admits no member it does not know. Version 28 is schema 27 whose copy of the accepted document can be at version 6, with no table or column added, and the step from 27 to 28 writes the version and nothing else. A registry at schema version 29, whose copy of the accepted document can be at version 7, is opened as found, with no table migrated and no version written. The backup store is written at schema version 8 and read through 9, which is schema 8 with the one rule that admits a deletion of an object widened to a generation whose production was cancelled after a service acknowledged its ciphertext and before a descriptor was published; no table, column or row changes shape. A store at schema version 9 is opened as found, with nothing migrated and no version written, and only when its schema is version 9's exactly: a store that records 9 with any other schema, and one at 10, is refused and left as it is. This release writes version 9's rule nowhere. Over a store at version 8, which it writes, it never asks for the deletion of such a generation and lists one as a generation it cannot delete; over a store at version 9, which a later release wrote, it accepts a person's deletion of one and sends a deletion that a later release asked for. A daemon of this release does not start over a backup store that a later release wrote and this release refuses; the remedy is to return to that release, which reads it as it is, with `kr host update --archive` of that release's archive. The record of the login item (`desktop-host-login.json`) is written at version 1 and read through 2, which is version 1 with a kind of login item added to the record's `kind`: a record at version 2 that names a launch agent or an autostart entry is read as a record at version 1, the next write of it stamps version 1, and `kr host login-item status` writes nothing. A record at version 2 that names another kind is refused whole: the commands read nothing of it, and they leave the record and the login item as they are. This version writes version 8 of the transfer journal. The `migrates_from` field of the manifest entry for the transfer journal is 1 and there is no `reads_through` field. An earlier release wrote version 5 of the transfer journal and read through version 6. This version migrates version 6 of the transfer journal when it is opened. The binding revisions from the drafts table are written to a `draft-revisions.sqlite3` file next to the transfer journal before the transfer journal is updated to be a version 8 transfer journal. If the binding revisions from the drafts table cannot be written to a `draft-revisions.sqlite3` file, the transfer journal remains version 6 and the daemon will fail to start. `kr host rollback` can be used to roll back to the version which wrote version 6 of the transfer journal, which can read that journal as it stands. The terminal preference is loaded as empty when it cannot be read, and so is the configuration document by a release before the fail-closed rule; a host that holds the rule fails closed over a configuration document it cannot use. The merge plan is written at format 2, which is format 1 whose recorded step failures can name one more refusal code; a plan at format 1 is read as it is and written as format 2 the next time it is saved. A `kr` outside an installed release takes no writers' lock, and a `kr` of another store takes that store's lock, which does not hold this store's update off; so, whatever release of this store is current, such a `kr` can write the plan at format 2 into this user's state directory. A release before the one that writes format 2 then refuses the file with "the merge plan this client keeps cannot be read", reads nothing of it and leaves it as it is, and a release that writes format 2 reads it again whole. While the older release refuses the file, `kr host machine plan`, `finish` and `undo` stop, and so does a new merge over several environments (`merge --from`). Each environment still reports its group and the group it left, and `kr host machine join` moves a moved environment back. What only the plan holds is the merge as one record: the environments it takes, the state of each step, the identity of each step's action, the request as it was sent, the record each environment was approved against and the steps that undo the merge. Selecting the environments again cannot recover that record, because a new plan takes only environments that still report the group being merged away, and so refuses one that the first plan already moved. A person whose merge is unfinished keeps the file when moving it aside, so that a release that writes format 2 can finish or undo the merge as a whole. The plugin catalogue starts at version 2, which is version 1 whose recorded refusals can name one more code that no program of this release puts into a receipt, and the control daemon brings a catalogue at version 1 to 2 by writing the version and changing no table, column or row; a release before this one reads no catalogue above version 1 and refuses version 2, so a rollback to one is refused, and a host goes forward with `kr host update --archive` of a later release.

Note that a version of at least 3 is required for a tester mark or a removal recorded for one environment in a shared catalogue, and version 4 is required for a pending claim for package setup. A shared catalogue also needs at least version 3 to record that the seed installed a package or left an existing installation unchanged in one environment. An existing catalogue never acquires a claim. When allocating a new environment ID, the host tries to create an owner-only file named `environment-new-<id>` in the state root, containing `1 <id> allocated` followed by a newline. If the host cannot confirm that it saved the file, it will pick a different ID. This will however prevent automatic package setup in that environment.

The only way of replacing the `allocated` flag with a new checkpoint UUID, is by creating a new catalogue, with a matching allocation file for the environment. In one transaction it then records the full environment ID in a `setup:pending` key, records the UUID in `setup:checkpoint`, creates the history table and triggers, and sets the version to 4. This allows the claim to be resumed after a restart.

The claim is consumed by the first enrolment or installation it sees. Only a bundle that makes the first enrolment in the environment can start package history. It records the environment in `setup:origin` , the enrolment key in `setup:key` , and either `1` or `tester` in `setup:lineage` . It then records the package digest (prefixed with `0:` before installation or `1:` after installation by the seed) in a `setup:decision:<environment>:<plugin>` key. A change by the owner to the installation replaces the decision with `changed` . The host attempts to save the new checkpoint outside the catalogue before committing the decision, but if it is unable to confirm publication, it will roll back any grant from that setup attempt and then attempt to remove the recognised file from outside the catalogue. Other changes, including withdrawals, can still commit. Note that interruptions at this stage that leave the records out of step can lead to a permanent end of automatic package setup, as the host will not attempt to re-create the checkpoint if it is missing.

Switching to a release that can only read up to version 3 of the catalogue will stop if it finds any setup settings or history objects, even if a previous writer had lowered the version number. When the catalogue successfully reconciles a downgrade, it retires the evidence and raises the version back to 4.

When removing a tester enrolment from a catalogue at version 3 or 4, if an installation or retired release still uses the enrolment key, the host will set `tester_origin:<EnrolmentKey>=1` and will not allow admission under that key. If the seed is replacing the tester root in the catalogue it will also record `tester_left:<EnrolmentKey>=1`. These settings are removed when the last installation and retired release for that key are removed. If the repository was removed by the owner the host will keep their decision in `removed:<EnrolmentKey>=1` even after the last installation and retired release are removed.

Releases from before the tester mark will only understand up to version 2 of the catalogue and will refuse to open a version 3 or 4 catalogue. They leave it unchanged, so it is not possible to roll back to one of those releases. Use `kr host update --archive` to update to a later release.

The change-set store is written at schema version 4, which is version 3 whose recorded refusals can name one more code that no program of this release records, and the control daemon brings a store at version 3 to 4 by writing the version and changing no table, column or row; a release before this one reads no change-set store above version 3 and refuses version 4, so a rollback to one is refused, and a host goes forward with `kr host update --archive` of a later release. The workflow journal is written at schema version 8, which is version 7 whose recorded refusals can name one more code that no program of this release records, and the control daemon brings a journal at version 7 to 8 by writing the version and changing no table, column or row; a release before this one reads no journal above version 7 and refuses version 8, so a rollback to one is refused, and a host goes forward with `kr host update --archive` of a later release. The journal is raised to version 9 when it holds an `apply_diff` node, and to version 10 by the first re-arm that moves a chain's budget to its next generation, as the workflows item of the list under "What the older release has to be able to read" says. Neither raise changes a table or a column. Version 10 adds one kind of record that a release before this one cannot read, and that release refuses a journal at either version.

The registry file is opened for writing by the registry, the grant store, the device store and the pairing tables. Each of these creates and migrates its own tables when it opens the file. The file has a single version number, which any change to the tables or kept values of these four parts raises, with a step in the registry's chain that is empty when the writer's own open does the work. A migration opens the other three before it writes the version, whether it is a daemon starting or an update carrying the file forward. A file that a migration brought to a version therefore has all four writers at least at the shape that version stands for. A file whose version an earlier build recorded before the other writers had opened it is not covered by that: each writer brings its own tables to the current shape the next time it opens the file.

Note that the version number may not be present in records written to other stores by older releases. In that case the records are treated as if their version number was 0. For example, the record used by the `kr` client to record answers not yet sent and the plan to merge two machines are both recorded in KR-CBOR-1. The version is stated for the record in the current release but not for older releases. The version will be written when a release next gets a chance to write the records. For the enrolment record and the machine group this is when the daemon next opens them; for terminal preference it is when the daemon starts; for shell entries it is when `kr shell install` or `kr shell remove` holds them; for the action record that the agent's installation uses it is when a client requests that action again, and the result will be converted to the latest record shape at the same time. Failure to write the stamp doesn't cause an error for the agent action record or when reading terminal preference; it does cause an error when opening the enrolment record, the machine group, or when holding the shell entries, and the message names the file. Any of these records that this doesn't reach will continue to have version number 0 and will continue to be read as the version the manifest gives for a record that states none. The agent installation record has its own version number and is converted when reading. A catalogue database an earlier build wrote has no version number and will be read as though it were version 0, and `user_version` will be set to the version this release writes when it is next opened.

### Configuration levels

The configuration document is the only store that can have a new section added without the version being raised. To do this, the section must be considered optional: if the section is absent, then the setting is not used. The section must have a level; the configuration document records the highest level of any section present in `level`. A release that supports levels will read the document strictly if its level is equal or less than the release; if the level is higher, then it will read the document ignoring sections it does not know about (and counting them, as the host guide describes for the configuration document). It will not, however, edit the configuration document, since it would not be able to rewrite it without losing the sections it does not know about.

A section can change what a release does about something it already holds, and then rolling back needs more than reading what the older release knows. The `push` section lists the push gateways a paired device's credential may name besides the official one. Taking a gateway out of the list writes a debt to ask that gateway to revoke each authorisation the host held for it, in the delivery journal's table of owed revocations, and forgets the credentials. A release that a rollback can go to reads that table: it does not load a credential that an owed revocation names, removes the item from the secret store, and asks the gateway at the recorded origin to revoke, so a rollback does not bring the credential back. That release ignores the section, registers a credential from the official gateway only, and gives a debt up after thirty days and a few asks, which this release does not for a gateway taken out of the list. A removal that no release knowing the section has put into force is not carried to the older release.

Raising the level raises neither the version of the configuration document nor the registry's. A rollback to a release that supports levels is not stopped: that release reads what it knows and ignores the rest. A release from before levels behaves differently. If it holds the fail-closed rule, it takes a document at version 3 for a version it does not know, and the host fails closed until the document is rewritten or the host moves to a release that reads it. A release from before that rule takes such a document for no document at all, uses the product defaults, keeps the ceilings the registry accepted and refuses every edit. Raising the version of the configuration document does raise the version of the registry, since the copy of the configuration document stored in the registry will have the version of the release that wrote it. A rollback across that raise is refused, as it is for any store the earlier release cannot read, unless that release reads both raised versions through. Such a release then refuses whole a document or a copy that holds a ceiling it lacks: the host fails closed, and the control daemon does not start over the copy.

A restriction is never a level. Anything that narrows what a host may do stays in the ceilings and raises the version, so that no release ignores a restriction it does not know. The stored-format lock reads the schema of a section, not the checks the code runs on what the section holds. A change to what a section accepts raises the version even when the schema does not show it.

### The writers' lock

Some records are written by commands, not by the daemon. These are the configuration document, the service start’s record, the startup entries, the terminal profiles an install wrote, the saved terminal preference, the answers kept on a device, the record of the sends each of those answers went out under, and the plan for merging two machines. These all exist at particular versions. A switch is refused when a store is at a version the release switched to does not read, but that check runs once, and a command could write a version after it and before the switch.

To prevent a command from writing one of these records between the check and the switch, a command that would write one must register where it works and hold a shared lock on `writers.lock` in the store while it writes. It registers by writing records to the store: the runtime and state roots it works in, and, if it writes the configuration document, the environment and the path of that document. The control daemons also register themselves when they start. When the update checks the stores, it reads these records under the writers' lock. It looks at each document path in them, and in each state root a command registered it looks at the eight records that commands write, and at nothing else. This finds, for example, a command that writes in a state root that no daemon served, or in a configuration home that its own variables chose. The update stops, holds and restarts nothing for such a root. It names a root it cannot look at as not reached, and it does not refuse the switch for that. A registration that cannot be read, or that names no roots, does refuse the switch before anything is stopped, naming its file. A registration stays until its file in `roots/` is deleted. The commands register themselves under `install.lock`, which the update holds from before it stops anything. This means a command either registers before the update looks, or waits until the update has switched and is then judged by the release now current. The commands also request permission to write their record before they make any changes. The update takes `writers.lock` exclusively after it has taken all the environments' locks but before it checks the stores, and releases it once it has switched `current` and recorded the switch. If a command cannot take either lock at once, it says so once on standard error and waits for up to thirty seconds in all. If the update has not let go after that time, the command exits with 9 and does not make the write it waited for. Run again once the update has finished, it is judged by the release now current. If a command has not released the writers' lock after thirty seconds, the update starts again every daemon it stopped and exits with 9, or with 1 if a daemon it stopped does not start again.

A command writes a record while holding this lock by first reading the manifest of the release that is the current release in the store. It can then write a record that is not mentioned in the manifest as the current release will not read it. It can write a record that is mentioned in the manifest if the manifest mentions it at the same version that this `kr` will write it at. Otherwise it will not write the record and will output the version that the manifest has the record at and the version that it would have written the record at. This prevents a `kr` that was running when a switch was performed and which is now out of date, or is newer than the current release, from writing a record that the current release cannot read. The user will need to run the command again with the `kr` of the current release. A command will read the saved terminal preference or kept answers, under their respective locks, before replacing them. If it can’t read these records, either because they are at a later version or because they cannot be read at all, it will not write a new record. The record of the sends of a kept answer is read the same way. If it cannot be read, is of a later format, or holds contents this release did not write, the answer beside it is closed, and a command that cannot record the send it is about to make sends nothing. When the current release lists the kept answers or the records of sends at a version other than the one this `kr` writes, the answer command sends nothing and says so.

An update to a release that lists the records of sends is refused when a record is not a canonical map or its `version` is not an acceptable number, and the refusal names the record. A record with no `version` member passes that check as version 0, and a record of version 1 whose contents are invalid passes it too; the reader of this release closes the answer beside either. A release that lists the kept answers alone replaces or removes an answer and leaves the record, which then names no answer. This release ignores that record and removes it at the next reading of the kept answers, also after an update again. After a rollback, that release offers an answer that this release holds as waiting or taken. If it sends the answer, the worker may answer that the question is already answered. A send that release makes of an unchanged answer is not in the record. If that send ended with an outcome the worker could not establish, the next send from this release lacks the quote the worker needs and is refused, and the answer stays kept with the refusal shown. The command `kr host terminal --clear` can be used to delete the saved terminal preference. The user will need to manually move aside a damaged kept answers record. A manifest that lists no stores, as a release from before 0.66.2 did, cannot be read, so a `kr` of another release writes nothing while it is the current release's.

One way past the lock remains. A `kr` that is not from an installed release, for example a development build or one from an archive that has been unpacked, takes no lock and registers nothing, and a `kr` of another store registers in that store, whose update does not hold this store's off. For the configuration document this is an accepted limit: such a `kr` can write the document at its own version whatever release of this store is current. A release that holds the rule to fail closed, and cannot read what was written, then creates no new session until the document is put right. Each release before the first that holds it reads the document with the product defaults: descriptions on, the platform's worker profile, no proxy and no network. A restriction that only the unreadable document holds is not applied by any release. A control daemon of an environment the update could not reach is the configuration document's other accepted limit: it keeps its release and, after a rollback, writes the configuration document of that release. The update does not look at a document that a person writes by hand where no program recorded a path. The merge plan is accepted in the same way: such a `kr` can write it at format 2, which a release before the one that writes format 2 refuses and leaves as it is. The terminal profiles are accepted in the same way. The record is written at version 2, which gives each entry the keys of the default it made and the change that waits for its program, and a release before this one reads no version 2 record. The update refuses a rollback across this release while a terminal profile is recorded, and `kr host terminal-profile remove` takes the profiles out first. A `kr` outside the lock can still write the record at version 2 under an older release. That release refuses the record as one of a later format, and a default that the profile made opens a command that its `kr` does not take. For the six other records, the update suite keeps their versions at what every release that mentions the stores can read (version 1) while a `kr` outside the lock can reach them. A release that does not have this lock holds nothing off, so the oldest release this host can be updated from sets the highest version that a release with the lock may require its programs to read.

### What a release says about its stores

A release's manifest lists each store its programs read. For each store it gives the version which will be written and the lowest version from which that release brings the store forward:

```json
{ "store": "registry", "scope": "environment", "path": "registry.sqlite",
  "recording": { "kind": "sqlite_table", "table": "schema_version" },
  "version": 7, "migrates_from": 1 }
```

The scope says where the path starts: `install` for the store of releases, `state_root`, `environment` for an environment’s state directory, or `configuration` for the configuration document, which is sought where “What the older release has to be able to read” says. If the path ends with `/*.` and an extension, such as `/*.json` or `/*.answer`, it names a directory in which multiple records of that extension may be stored. The version is recorded in a table (`sqlite_table`), in SQLite's own `user_version` (`sqlite_user_version`), or in a member of a JSON object (`json_member`) or of a map in KR-CBOR-1 (`cbor_member`). If a release is offered that does not list any stores, the host refuses that release.

Each store mentioned here must be maintained for as long as the data stored within it needs to be maintained. This means that each store's name, scope, path, and recording method must be maintained for as long as that store is maintained. If a release intends to move the location of a store then it must mention the new store in this listing; the old store will still exist but will have a higher version number than previous releases will know how to read. When an older `kr` that doesn't know how to interpret the scope or recording method of a store is asked to switch to a release that does include a store using that scope or recording method then it must refuse and name that store. This means that a release that adds a scope or recording method must understand those new features but not use them - it must not include any stores using those features in this list. The next release can then use those features, and when an older `kr` checks whether it should switch to that release it will already know how to interpret those features.

### The lock

The file `stored-formats.lock`, at the root of the repository, maps each store to its manifest entry, to a digest of what its version stands for, and to the names of the types it keeps. The digest includes the definitions of each database a store keeps, as a running daemon creates them. For each type a store keeps, in a database or in a JSON record, it includes the schema the protocol generates for that type (omitting any type definition names or prose in the type, but including the name given to the type in the table definitions), or, for a kept type that belongs to one crate and has no such schema, its source code. Where the table declares them, it includes the words the code matches stored text against by hand. It includes the names each store owns, and the files and directories within them. A list of words the table does not declare is not in the digest.

The update suite checks this by starting a daemon, running a session and checking that the code generates the same digest as the lock. If the digest has changed but the version has not then it fails, asking for the version to be raised and the lock to be written. The lock can be written by running the ignored test `write_the_lock`. This refuses if the digest has changed and the version has not, if the version is lowered, if a store is moved to another place or if a store is dropped. This is to ensure that changes are given a new version; it can be avoided by editing the lock by hand, but that will be checked by whoever reads the change to the lock. If the lock already exists and can’t be read then writing the lock also refuses, to make sure that any refusal isn’t lost.

A store that a release reads through also carries a `promise`, beside its entry: the digest of each item that the store's digest covers (its tables, each kept type or list of words, and the names it owns), and, for the configuration document, its `level`, its `near_miss` and the digest of each section's row. The promise is about the version that the entry's `reads_through` names, the one after the version the release writes; an entry that names none is about its own version. Writing the lock makes the promise the first time the store is listed as read through, and keeps it as it is while the store's version is at most the version it is about; an entry that reads through further keeps the promise the lock has, now about the further version. Up to the promised version a lock is refused when an item has gone, when an item differs or is new, when the `level` or the `near_miss` is lower, and when the entry would read through less than the promise is about. The one exception is the item that the lock's `permitted` names, which may take the digest `permitted` gives; the `permitted` of the code is the one the lock holds, and a lock whose `permitted` is not the code's is refused. The table states no `permitted` for any store, and the lock holds none. Each refusal says what to do: keep the item, or the entry's `reads_through`, up to the promised version, or raise the version above it, where the lock promises again. Above the promised version the pin stops: a raise past it may change any item of the promise, for example by declaring a type that the store keeps and the table did not name, and writing the lock then makes the promise that the code has at that raise. The rules of the levels still keep the level, the distance and the level of each section at every version. A new section is not held by the promise. The rules of the levels hold it, to a level above the one the lock records for the store and no higher than the store's level now.

The lock also names everything else under the state root, along with the reason it has no version: locks, markers, logs, directories containing content, leftovers from crashes, and the per-session journals, which keep the archive's own rule. After a daemon has run, every entry of the state root and of each environment's directory must be a store or be named, and a database found anywhere which is neither fails the check. The names in the source and those in the lock are compared, so an exception that is not in the committed lock fails the check.

Note that this does not check the lock against the one on the main branch, so if the lock changes it is up to the person to look at it and see if it is valid. It also does not find a type that a store keeps and that no declared type holds, words that the code matches by hand and the table does not declare, or a different encoding of a value (such as a JSON vs CBOR encoding for a UUID or 64 bit number). However, there is a second test in the test suite that finds the types a declared item holds: a type that the table names nowhere for the store fails it, unless the type is listed as known with a digest that fails it again when the type changes. It follows each type to the file that defines it, so two types of one name are two types, and it reports a type it cannot follow. It does not see a serde attribute or a hand-written `Serialize` that changes how a field is stored without changing its type. It accepts the protocol's identifier and scalar types as one kind, and keeps only the crate and the name of a type of another crate. It takes a name that an external glob might bring in for a type of that crate, and a capitalised word in a macro call at the top of a file for a type the file defines. A word the code matches by hand is found when the table lists it, by two things: how often each listed word occurs as a quoted literal in the file where most of the code that writes it is, and the definition of the enum the words stand for. So a listed word changed in that file moves a digest, and so does a variant added to the enum. It does not see a writer in another file, a word written in an SQL statement, or a word added to a set that has no enum (the keys of a queued message, which the shapes of its document pin instead); and a set no one listed is not found by a test.

## Windows

A Windows host installed with `kr host install` keeps a store and installs, updates and rolls back
as the rest of this page describes. A Windows host that runs from the directory a package manager or a
person unpacked keeps no store. These are the differences.

### The store

The store is `%LOCALAPPDATA%\KalaReach\host`, with backslashes for the slashes in the tables above.
It has to be on an NTFS volume: `kr host install` and `kr host update` refuse a store anywhere
else and name it. A release archive is a `.zip`, `kalareach-<target>-<release>.zip`, with the same
top directory and the same `release.json` as the other platforms' archive.

### The current link

`current` is a directory junction, which any account can make. An update points the junction that
is there at the new release in place. It opens the junction itself, checks through that handle that
it is a junction, sets its target through the same handle with `FSCTL_SET_REPARSE_POINT`, flushes
that handle, and checks that the name still names the object it changed; if it does not, the switch
fails and says so. The junction is never replaced, so a program that reads `current`, or walks a
path through it, at any moment of a switch finds the old release or the new one whole. Renaming a
new junction over it would replace the object, and an open that met the old one on its way out
would be answered with access denied. A junction that this account cannot open to change makes the
switch fail, and it is not replaced.

Where no `current` exists, as at a first install, or where what is there is not a junction, an
update renames a new junction over the name with `SetFileInformationByHandle`, the `FileRenameInfoEx`
class, and the flags that replace an existing name and give the rename POSIX semantics. Microsoft
documents `FileRenameInformationEx` from Windows 10, version 1709 (OS build 16299), so an older
Windows cannot make that rename: its first switch fails with the system's error, after the release
is in the store. A symbolic link that a person put at `current` is replaced the same way, and a
program that reads it during that switch can still be refused.

A junction names an absolute path. A store that is moved or copied has a `current` that still
names the place it was made for, and `kr` refuses it as naming something other than a release of
this store. A Windows store is not moved: install again where it should be.

### Which release a process runs

A program finds its release from the system's record of its own image, never from the path it
was started through. The hold is the open `release.json`. The file is opened for reading with a
share mode that lets others read it and nothing more, and while it is open neither the file nor
any directory above it can be renamed or deleted. Whether a release is held is asked by opening the
file with no sharing at all, which a holder refuses; a program that starts at that moment waits out
the question, for at most the thirty seconds a start waits for a removal.

A running image does not hold its directory on Windows, so only the manifest does. A program whose
release was renamed away reads its image under `trash\` and does not start. A program whose working
directory is inside a release stops that release being renamed out of `versions\`: the update keeps
the release, as it keeps a held one, and removes it at a later update. The plugin host and the
description process take no hold. A release they run from is renamed into `trash\` and deleted as far
as the running image allows; what is left stays in `trash\`, is never started, and is deleted by the
next update.

### Sealing a release

Each file of a release is read-only by attribute. Each file and directory also carries an entry
that denies its owner the rights that write it (adding a file or a subdirectory, writing,
appending, writing extended attributes or attributes, deleting, deleting a child), because the
read-only attribute of a directory does not stop new names. A release is removed by moving it into
`trash\` and deleting the tree there.

What the removal holds. Each time a release is moved into `trash\` and each time the trash is swept,
`trash\` is opened, without following a link, and is refused unless it is a plain directory; the
release is moved into it, and what is removed from it (that release, or everything the sweep lists)
is listed and removed through that open handle, so a link in the place of `trash\` is refused and
what it names is never listed. Each directory of a release is held open with a share mode that lets
nobody rename or delete it, its names are read through that handle, and each is opened as a name
inside the handle with reparse points not followed. A link found inside a release, a junction above
all, is opened as itself and deleted as a name: what it names is not followed. So is a name that
another process of the account swaps for a link after it was listed, and an empty directory that it
turns into a junction after it was checked, which has a listing of its own, empty. The share mode
does not stop that change of an empty directory, and the removal does not need it stopped. A name is
deleted through a handle that lets nobody rename or delete the name while it is open, and a file
whose access list is reset is reset through such a handle, so neither can be moved out of the
release between the open and the act.

What it does not hold. The store does not defend a removal against the account's own programs: no
account boundary lies between them and the store, and a program of the account can change or delete
what the store keeps without racing anything. The removal is closed against a link it meets where it
works, not against an account that rewrites its own store. In particular it reaches `trash\` (to
open it), the release's place in `versions\` and the directory an update unpacked the archive into,
in `staging\`, by their paths, as the system follows paths, so a program of the account that
replaces a directory above any of them leads the removal where it likes.

A file is deleted as a name, through a handle, and nothing else about it changes: a file of the
release that is a second name for a file outside it goes as a name, and the file outside keeps its
contents, its attribute and its entries. The one exception is a file whose whole access list is the
seal's own, every entry of it. Deleting a read-only file needs the right to change attributes, which
the seal's first entry denies the owner, so the removal resets the list first; a file outside that
is a second name for such a file has its list reset with it. Any other list that denies the right,
whatever it begins with, is somebody else's: it is left as it is, the removal reports it, and the
release stays in `trash\`.

A program that runs from a file keeps it: the rest of the release is deleted, and what is left
stays in `trash\` until an update finds the program ended. A refusal that no program caused, such as
entries the owner cannot reset, is not taken for a program: `kr host update` says it in its words
and lists it under `not_removed` in its `--json` document. An update that fails after it unpacked
the archive says, after its own failure, the directory it could not remove.

### The archive

The archive is read before any signature is checked, so it is held to bounds first and nothing is
written until every entry has been looked at: at most 50,000 entries, 8 GiB of file contents in all
and 2 GiB for one file. The archive itself is in the 32-bit zip form, which makes it under 2 GiB:
above that the packer writes the 64-bit end record, which a host does not read, so
`scripts/pack-release-zip.py` refuses a tree that would need it and
`scripts/check-release-archive.py`, which gates publication, refuses an archive that ends in it.
The reader is given the archive's directory only after it has been judged here: the end record is
the last 22 bytes of the file, with no comment and no 64-bit form, and the directory is exactly the
bytes before it (at most 64 MiB), holding that many entries one after another, each with a name of
at most 1,024 bytes, no extra data, no comment and a method a release uses (stored or deflated). The
checker applies the same rules. An entry has no extra data because the parser gives up on an entry
whose extra data it cannot take (a Unicode path field whose checksum is not the name's is one), falls
back to an earlier end record found by its signature anywhere in the file, and sizes what it keeps
for the entries that record counts before anything is checked. The fixed fields of a directory (a
checksum, a size, an offset) can spell the records it falls back to, and a file's checksum can spell
a signature, so those fields are not searched, an archive that spells one is read, and no entry the
parser can give up on is let through. The reader is shown those bytes and zeros for the rest of the
file until it has its list of entries, and the directory it parsed must start where the end record
says, or the archive is refused. A name
has at most 32 parts. An archive is refused whole when it has an entry that is a link or a device,
that is encrypted or compressed in a way a release is not, or that is named twice, or whose name
Windows would read as another (an absolute, drive or UNC path, a `..`, a device name such as
`CON`, an alternate data stream, a trailing dot or space, or two names that differ only in case). A
file is read for no more than its entry says it holds. Every member is then held to the manifest,
as for any archive.

### Starting a daemon again

A Windows control daemon is created by the environment's scheduled task and by nothing else. The
task runs `current\bin\kr-controller.exe --starter`, so it finds the release `current` names, and
`kr host startup --set standalone` registers it. An update never changes it.

An update records every daemon as started again by the service, which on Windows means that task,
and stops none until it has checked that the task starts each one again as it is. The update waits
with exit 9, before it stops anything, and names the one that fails, unless all of these hold:

- the configuration document the daemon read chooses the standalone start;
- the daemon was started with the environment's two roots as its arguments and no other
  (`--secret-store file` and `--worker` each make it another daemon), in the environment's state
  directory;
- the variables the daemon states as deciding where it keeps something, `HOME`, `USERPROFILE` and
  `LOCALAPPDATA`, are each what the system gives the account (read from the account's own
  environment, not from the command that runs the update), or absent where the account has none, so
  a daemon started by hand with another home is not replaced by one that keeps an agent's tool
  configuration somewhere else;
- the task is the one this installation registers and runs `current`'s daemon. A missing task or a
  stale one defers, and the message names `kr host startup --set standalone`, which registers or
  repairs it. A task that belongs to another environment or account defers too, and the message says
  so; that command refuses to replace it, and it has to be removed first.

Of the variables a daemon states, those three are the ones that decide where a Windows daemon keeps
something: its roots are its arguments, and the others it states (`TMPDIR` and the `XDG_` variables)
are read on Unix only. Nothing else of its environment is stated, so those three are the only ones
held to the account's. The rest of a replacement's environment is the account's, as it is the
starting command's on the other platforms: `PATH`, `APPDATA`, the proxy variables, `SystemRoot` and
the session variables. They move what a capability probe finds, where a relay check goes and what a session
starts with, and a daemon started by hand with a different one of them is replaced by one without
it. `KR_SHELL_PACKAGES` makes a daemon of an installed release refuse to start, so a daemon the
update replaces never has it.

A task that does not start the new release's daemon leaves the update recorded as owing it, as on
the other platforms, and `kr host rollback` or an update to a release without the fault goes on from
there. A message that names a daemon's process gives `taskkill /F /PID <pid>`, as the messages of
the other platforms give `kill -KILL <pid>`. Both are forced. A Windows daemon has no window to
ask, and on the other platforms a plain `kill` asks for a graceful end that a daemon stuck in its
stop does not complete. A daemon that holds the environment and does not listen cannot be
named: it holds its lock file with no sharing, so the message says that a daemon holds the
environment and to run the command again, and `Get-Process kr-controller` lists the daemons.

### The first install over a build run in place

A host that ran as a build in some directory has a task that names that build's daemon, and may
have that daemon running. `kr host install` leaves the task alone. The store's `kr` finds the task
is not this installation's, says so and names `kr host startup --set standalone`. Once the task is
repaired, a daemon of the old build refuses to launch workers for a task that is not its own, so
the order is: stop the old daemon, install, repair the task.

### A session that runs the release before

`kr attach`, `kr detach` and `kr agent-tools --stdio` hand over to the `kr` of the worker's release.
Windows cannot replace a process by another, so the first `kr` starts the other as a child, keeps
that release held, and ignores Ctrl+C and Ctrl+Break while the child runs, so that they reach only
the program the person sees. A console close, a log-off or a shutdown ends it, and its hold with it.
It exits with the child's status. The child takes a hold of its
own on starting. If the first `kr` is ended before the child has done so and the release is then
removed, the child finds its release gone and does not run. On the other platforms the hold passes
to the replacing process unbroken.

### The launch exchange

A daemon asks the environment's task for each worker it needs, and the task's starter creates
it. The exchange has a protocol number, and the daemon refuses a starter that speaks another,
naming both numbers. The starter belongs to the release `current` names and the daemon to the
release it started from. A daemon that outlives a switch, in an environment the update could not
reach, keeps working only while the two speak the same exchange. Each message accepts the fields it
knows and no others, so every change to the exchange, an added field included, raises the number.

### What a Windows host does not do yet

The forwarder hand-off to the forwarder of an older release and the gateway are not there on a
Windows daemon. A package manager's release is not
admitted into the store from the package manager's directory; `kr host install` puts a release into
the store when a person asks.
