# What the host records for a restore

A restart ends every session. A restore starts new sessions in the folders where the old ones
started. This page says what the host keeps so that it can, and what it does not keep. The
restore itself is a separate feature and is not described here.

## The list

The host keeps one small file, `restore`, in the environment's state directory. It lists the
sessions that a shell started, in the order they were made. A session on a workflow's node is not
listed, and neither is a session of a host that runs as the superuser: that host writes no list.

Each entry holds the session's identifier, its place in the order, its folder, its last folder
(once the shell has been read somewhere else), when it closed (once it has), when it was offered
(once it has), and where the entry stands: listed, offered, restored
or dismissed. The folder is the folder's real path with the identity of its volume and its number
on that volume, or the path that the create asked for where the host could not check it (see
below). The list holds the boot's stamp beside the entries. It holds nothing else. It holds no command line, no environment, no shell, no terminal output and no
conversation of an agent. How a session was launched is read from the host's record of its create
when a restore needs it, so a changed list cannot change how a session is started.

A session is listed when its worker reports itself, whether the create that asked for it was still
waiting, had stopped waiting, or was asked again. A session that closes before the worker's report
has made its entry has its closure held for the entry, but only for a shell's create that is in
flight: the host marks at most 256 such creates, a create that never reports keeps its mark until
newer ones push it out, and the oldest goes first. A closure of any other session, such as a
workflow node's, is not held.

A session leaves the list in one of three ways:

- At once, when a person or a client asked it to close.
- Ten minutes after any other close (the shell ended, the worker crashed, the desktop was lost, a
  signal), counted on the boot's continuous clock, so setting the wall clock moves nothing. A host
  that starts again in the same boot removes at its first sweep what fell due while it was not
  running, so a crash long before a reboot is not offered by what that boot's last start finds, and
  a shell that ends in a shutdown's last minutes is. The ten minutes belong to an entry that has a
  close time: a session that was alive when the boot ended has none and is offered by the next boot.
- Seven days after it was offered, by the wall clock.

At the first start of the host in a new boot, after it has recorded the earlier boot's closures,
the sessions on the list that no longer live become the offer. The list's own stamp says that the
boot is new, so a missing or damaged boot file of the host does not hide an earlier boot's sessions.
A session lives only where the kernel says that its worker runs: a worker's row in the host's record
is no evidence. Before the list is frozen, every closure that the host's record holds for a listed
session reaches the list, so a session that a person or a client closed is not offered even if the
host stopped before it told the list. A second start in the same boot offers nothing new. An offered
entry stays until it is marked restored or dismissed, and goes after seven days either way.

## The folder

For each session the host saves the folder's real path, the identity of the volume it is on, and
the folder's number on that volume. The volume's identity is its UUID on macOS and the UUID of its
file system on Linux. The device number is not saved: the kernel can number a volume differently
after a restart.

On macOS the host asks for the volume's identity at the volume's mount point, because the system
answers a volume's attributes only there, and it finds that mount point from the folder first. On
Linux the host finds the folder's mount by the identifier that the kernel gives the mount (the first
field of a line of the table of mounts) where the kernel gives one, because a file system with
subvolumes gives each subvolume a device number that the table never shows; it falls back to the
device number where the kernel gives no identifier. Only a mount whose source is a device (a name
that begins `/dev/`) has an identity: a memory file system, a network share and an overlay have none.

A part of the identity that the host cannot read in a short time is left out, and the entry says so.
A check of that entry then answers "cannot check". The read never holds up the creation of the
session.

An entry holds one of three things as its folder. Where the read answers in time and finds the
folder, it holds the folder's real path with its volume and its number. Where the read answers in
time and finds that the path is not a folder (it is not there, or it is a file), the entry holds no
folder, because the session started somewhere else. Where no read answered in time (it was late, it
could not read the path, or no thread was free to start it), the entry holds the path that the
create asked for, with no volume and no number. That form means the folder that the session was
asked to start in, which this host could not check; it does not say where the session ran, because
the worker's own report does not say which folder it used.

Comparing an entry with the folder as it is now gives one of five answers:

| Answer | Meaning |
| --- | --- |
| the same | The path holds the folder that was saved. |
| not there yet | The folder's volume is not mounted, or the session needs a desktop and the host has none. |
| gone | The volume is mounted and the path is not there. |
| replaced | The path holds another folder. |
| cannot check | A part of the identity is unknown, or the answer did not come in time. |

On Windows the host reads no volume identity, so an entry there has none and a check of it answers
"cannot check". The one exception holds on every platform: an entry for a session bound to a desktop,
on a host with no desktop, answers "not there yet" before any look is made.

"The same" never rests on weak evidence. An identity of all zeros reads as no identity, in a saved
entry too: the entry stays on the list with no volume. Where the platform reads the identity of each
mounted volume itself (macOS), an identity that two mounted volumes show (a disk that was cloned)
answers "cannot check" while both are mounted. A table of mounts that was cut at its limit or read
in part also answers "cannot check" where no mount shows the identity, since it never proves that a
volume is absent. A table is read in part where a line of it could not be read, and
where the read of a mount's identity failed. A mount that has no identity to give (a memory file
system, a network share, a device with no UUID, a volume that offers none, a device that is
gone) leaves nothing out of the table. From a table read in part a check takes a volume only
where one mount shows it; where none shows it, the answer is "cannot check", never "not there yet".
A check only answers: it changes no entry. These limits stay, each as a person meets it:

- A cloned disk that is mounted alone has the identity of the original, so its folder reads "the
  same".
- A file system can give a folder's number again to another folder at the same path, so the other
  folder reads "the same".
- On Linux the system names one device for each file system identity, so a clone that is mounted
  beside its original reads "the same" on the device that the system's link names and "cannot check"
  on the other.
- Another btrfs subvolume at a saved path reads "the same", because the subvolumes share the file
  system's identity and the number of their roots.
- The folder's identity is read by separate calls, so a folder that is replaced between them can
  give one folder's number with another folder's volume.
- A table of mounts that was not read whole answers "the same" where exactly one mount shows the
  identity, though a mount that the table did not show may hold a clone. The other way would make
  every check "cannot check" after one failed read.
- A check can end late by the length of a suspension of the machine, because its wait runs on the
  runtime's clock. An answer that returned after the limit by the boot's clock is still refused.
- While every place for a look is taken, an entry answers "cannot check" with no look of its own.

A set of checks runs under one time limit. A folder on a mount that has stopped answering holds one
thread until the mount answers, so the number of threads that looks at folders may hold is bounded.
A set takes as many of them as are free, up to one for each entry, and each takes the next entry
when its look returns: an entry is looked at whenever a thread is free to take it, however many
entries there are. The limit is read when a look is given out and again when an answer returns. No
look is given out after the limit, and an answer that returned after it is not taken. An entry that
has no answer by the limit answers "cannot check", and so does every entry of a set that found no
free thread, because every one is held by a look that has not returned. No thread is started once
every entry is taken or the limit has passed. A session whose folder could not be read at its
creation for want of a free thread keeps the path that was asked for, with no volume and no number,
and the host's notice says so while its entry stands.

On macOS the host reads the identities of local volumes only. A network share or a user-space file
system can hold the call for as long as its server stays silent. The host asks again with more room
where the table of mounts filled every place it was given, and says that the table was read in part
where it never stopped filling.

## The last folder

Beside an entry's folder, and never in its place, the list keeps the last folder that the session's
root shell was read in. It has the same form as the folder (real path, volume identity, number) and
is absent from the file where the entry has none. The source is one for every shell, integrated or
not: the system's own record of the root process's working folder, which the host reads through the
process's identity (its identifier with its start value, so a reused identifier gives nothing). The
identity comes from the worker's report at the create and, after a host restart in the same boot,
from the description that an adopted worker gave when the host reached it. The host keeps it in
memory only, and a session with none is not read.

The read is made by the host's sweep, every thirty seconds, and nowhere else: nothing is read at the
host's stop. Each sweep takes the entries that are listed and have no close time. A read asks the
system for the folder, and takes a look at it only where the path, the device or the folder's number
differs from what the sweep last looked at for that session; the first reading of a session is
always looked at. A look that could not be made is made again at the next sweep. The reads run on
the same bounded threads as the other looks, under one time limit for the sweep; a session has one
read at a time, and the sweep takes a place only while fewer than half of the places are held, so a
share that has stopped answering holds one place and cannot starve the look at a new session's
folder. The results of a sweep are applied under the list's lock and make one write, and none where
nothing moved.

The list keeps a folder only where the look found the folder that the system names: the same device
and the same number, and a path that the list keeps. The numbers decide, not the spelling of the
paths, and the list keeps the real path that the look found. A path that the system gives can name
another folder than the one it holds (a folder removed under the shell, a path cut short, a
detached mount), so a folder that disagrees is not read. A look that agrees sets the last
folder, and sets none where the folder is the one the session started in. A missing or unreadable
folder and a disagreement leave the earlier last folder, and no sweep changes the folder itself. A
mark clears the last folder.

The file's size limit is the one it always had. Where a list would not fit, the host leaves last
folders out of the bytes it writes, longest path first, and keeps them in memory.

These limits stay:

- A shell inside a program (tmux, ssh, a second shell) restores the root shell's folder.
- A link is restored by its real path, and the prompt may show another name.
- A folder that the list cannot keep (not UTF-8, relative, a control character, over 4096 bytes)
  leaves the earlier folder, with no sentence.
- A volume with no identity (a share, an overlay) answers "cannot check", so a restore gains nothing
  there.
- Windows keeps no folder, since a kept path needs a leading `/`.
- A move in the last thirty seconds before a crash is lost, and the loss can be longer, because the
  wait before a sweep begins after the one before it ends, and the writer may lag.
- After a host restart in the same boot, a session whose worker gave no description is not read, and
  neither is a worker that the host describes only after its start.
- The sweep takes a place only while fewer than half of the places are held, so four reads that a
  silent mount holds (of eight places) stop the reads of every session until one of them returns;
  the host gives no notice of it, and the last folders of all sessions stay as they were.

## What a restore tries, and what it says

A restore tries the entry's last folder first, then the folder it started in, then the home folder.
Each saved folder goes through the five-answer check above, and only "the same" starts there; every
other answer goes on to the next. The home folder is not saved and has nothing to check: one rule
names it (the worker's own: the shell's environment first, then the account database, then the root
folder), and where that gives none there are two candidates at most. An entry written before last
folders existed restores from its folder. A restore that starts somewhere else says one sentence, for
any reason: "Started in `proj`, not `src`." It names the two folders by their last component and
says no path, volume or number. A folder whose path is the home folder's path is "the home folder"
and the root "the root folder", so the account's name is not said there; the list keeps real paths,
so a home folder that the host reaches by a link is named by its last component. Where the two last
components are equal, each is given with the components above it until they differ ("Started in
`a/src`, not `b/src`."). A component over 40 characters is cut there and ends in an ellipsis; two
paths that differ only after the cut give "Started in another folder of the same name."

## The start

A folder can be replaced between the host's check and the start of the shell, so the worker can
hold the start itself. The host does not ask for it yet: no create sends an expected start today.
A worker that is given one, the identities, as this boot numbers them, of the folder to start in and
of every directory above it, nearest first, opens the folder, reads the same chain from what it
opened before the admission and the start lock, and starts the shell in the folder it opened, never
in one that has since taken its name. If the folder does not open, if its chain differs from the
expected one, or if the worker cannot read its own chain to the top, the create ends with a reason
of its own and no shell starts. A remount can give a folder new numbers; a start after one is then
refused as changed. With an expected start the worker never falls back to the home folder, and it
reports the chain it read from the folder it opened. A move of a folder above the start after that
reading is not seen: the shell starts in the folder it opened, wherever its parents now stand. The
chain ends at the root of the worker's own process. On Linux a second view of that root, a mount of
it that lies below it or inside another view of it, stops the climb, and the worker reads no chain.
A Linux kernel older than 5.8 does not report the mount, so every climb that reaches the top stops
there and a start held to a chain is always refused. A system that names a mount by its device
alone cannot tell such a view from the root when its parent has the root's identity, and reads it
as the top; that layout needs the right to mount, and the host and the worker read the same chain
of the same objects from it. A create with no expected start is unchanged. A reader of an older
release refuses a launch or a report that carries a chain, so the member is additive only because a
chain is sent where a create carried an expected start, to a worker of this release. A Windows
worker cannot hold a start to a chain, so it refuses a create that carries one.

## Where it is kept, and privacy mode

The file is owner-only and replaced durably. The host reads it with the owner-checked reader and
refuses a file that is a link, a file that another account can read or write, a field it does not
know (at the top, in an entry or in a folder), an over-long file, a boot value longer than the host
makes (64 bytes) and a path it does not keep. In each case the host starts with an empty list and
says why. A volume's identity is kept in the form the check read it in, trimmed and in lower case.
The write puts a new file in place of a link at the list's name and never writes through it.

The reason a file was refused is kept apart from the error of a write. It stays as the notice until
the host stops, whatever the first write after the start does to the file, and the host's log says
it once, at the start.

A file with a version higher than this release's, or with a member that this release does not know
at its own version, may come from a newer release, and it is the one refusal that keeps the file.
The host leaves such a file as it is: it takes nothing from it, writes nothing while it stands,
offers a restore nothing, and gives the reason as the notice. A session made meanwhile is listed in
memory only. Every other file that cannot be used (a read that fails, a size over the limit, a
version lower than this release reads, a list of version 1 that is damaged or has a member that
version never had, a list of this version that fails a limit, bytes that are no list) is replaced by
the first write of the start; while privacy mode is on, the clear of the last folders writes that
replacement at once, so that the file does not keep them. A person then loses the offer of the sessions of the boot
before, once. The list is written whole through a temporary file named after the list, so a stop in the
middle of a write leaves the old list or the new one, and a list that still cannot be read is damage
from outside that the next write mends. A release that raises a limit of the list raises its
version, so that an older release keeps the newer file. The shared writer makes that temporary name
with an exclusive create, so nothing planted at the name is written through; that guard is the
writer's own, and the list's tests do not plant anything there.

No change to the list waits for the disk. The host changes the list in memory, and one writer thread
writes the newest state to the file with no lock held; a state that a newer one overtakes before the
writer takes it is never written. When the host stops, the writer writes the newest state and ends
before the host lets go of its environment, so a host that has stopped writes nothing more, and a
look at a folder that finishes late changes nothing on disk.

A write that fails is tried again, so that a change the disk refused (the freeze at a new boot above
all, which the host makes once) reaches the file when the disk takes it. The first new try comes a
second after the failure and each wait after it doubles, to a minute at most. A newer state ends the
wait at once and is written in place of the one that failed, and a stop ends it at once and gives
the state that waited one last try; a write that fails after the stop is not tried again. The log
says it once when a run of failed writes begins, with the reason, and once when a write succeeds
again; the tries between say nothing. A host that stops with the freeze still unwritten leaves the
file as the earlier boot had it, and the next start in the same boot freezes it again and dates the
offers anew.

Three limits follow. The host reads the file once, when it starts: one file of at most about 4.5
million bytes in the state directory, read the same way as the host's boot file beside it, and the
start waits as long as that disk takes. The file can lag behind the list while the disk is slow, and
a crash of the host loses the changes that the writer has not yet written. A stop waits for a write
that the disk holds and has no bound of its own for it; the system ends the process at its own stop
deadline.

Two limits come with the ten minutes. A host that starts again in the same boot reads the time of
each close from the file, which is the wall clock's time, so a wall clock that was set while no host
ran moves the end of that entry's ten minutes by what it was set. A host that did not run at all
between a close and a reboot offers the entry, because it cannot say how long the machine ran after
the close.

The list's version is 2. A file of version 1 is read as it is (it has no last folders) and written
again as version 2 at the start. A higher version, or a member that this release does not know at
its own version, may come from a newer release: the file is left as it is. A version lower than
this release reads, and a damaged file of version 1, are replaced. An older host that is given a
version 2 file keeps it and offers nothing, so a downgrade loses the offer for a time. The updater
refuses a switch of a store outside the versions it migrates and a file that is no object, so a
return from a later version is refused before the host's own rule applies.

Privacy mode stops the reads and clears every last folder. The start folders stay, as a session's
summary keeps the same folder, and the host lists them among what it keeps with the rest of what an
entry holds (each session's identifier, its place in the order, where its entry stands, the times it
closed and was offered, the real path, the volume's identity and the folder's number). The list is
driven by privacy mode as the descriptions are. The clear is owed until the writer has written the
cleared list and the disk took it: a refused write keeps it owed with the store's reason and the
host asks again, and a retry that finds nothing left to clear asks for no new write. A shell that
did not move through privacy mode is looked at again at the first sweep after it goes off, because
the clear forgets what the sweep remembered. A result that began under another generation of
privacy mode is dropped. A sweep that is under way when privacy mode takes effect begins no
further read of a shell's folder and makes no look at a path that it was given, even where a read
or a look of the same sweep was held while the change came; and a read that waits keeps no folder
of an earlier reading. A host that writes no list (the superuser's, or one that stands on a newer
release's file) has nothing to write, so the clear answers done there and the file keeps its last
folders; an older host in privacy mode does the same. A file that a crash left with last folders is
cleared at the next start while privacy mode is on. A stop between the flush of a write and its
rename leaves the temporary file, with the whole list in it, beside the file. The start removes such
files, and so does the clear of privacy mode once the cleared list is written: it stays owed, with
the reason, while a file cannot be removed or a write is under way. Only names that the write
makes are removed (the list's name, an identifier and the ending `.tmp`), never another writer's
temporary file. A file that an earlier release left under a name that did not carry the list's is
not found.
