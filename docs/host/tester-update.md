# The tester update

A host from a tester build updates with one command, `kr host update`, and hears that a newer
release exists from one line after a command. This page says where the host looks, what it checks
and what it never takes on trust. The update's own steps, and the signed manifest they check, are
the ones [Updating a host](updates.md) describes.

## The pointer

A tester release publishes one small file, `latest.json`, beside the install script. It names the
newest release, its sequence, and for each target the address, the length and the SHA-256 of the
archive. The file is a hint with no signature: it can hide a newer release, and it cannot make a
host take code that the release keys did not sign.

A build holds the address of the pointer only when `KR_TESTER_POINTER_ADDRESS` is set while it is
built. The release workflow, `release-tree.yml`, sets it for every tree it builds: the four targets
of each run, and the release that the run makes after the first one. That is right for the first
tester drop. The workflow reads the address from the file `release/tester-channel/pointer-address`,
which holds `https://reach.kala.to/tester/latest.json`, and stops where the tree has no such file.
Two steps set the variable, each for its own commands only: the step that builds the host
executables, and the step that runs the library case
`the_address_this_build_holds_makes_a_place_to_read_from` of `kr-cli`. The second step also sets
`KR_TEST_EXPECTED_POINTER_ADDRESS` to the same line. The case asks `locations()`, the function that
`kr` reads its place through, and holds the place it keeps to that line. It runs on Linux x86-64
only, in a build with debug assertions, which is the form of `locations()` that tests use.

The checks on the built program each show one thing. The compiler's record gives the value it took
in for the crate that reads the variable. The stamp shows that the record and the program are not
older than the build step. The bytes show that the address is in the program. None of the three
shows which address the program reads. The record, the bytes and the case together do: the case
shows that the place `locations()` keeps is the line of the file. It runs the debug form of the
function. The release form has no override variables, and its arm for the built-in value is the
same expression as the debug form's. Reading the two forms side by side in
`crates/kr-cli/src/update/pointer.rs` shows that, and no check runs the release form against the
line of the file.

The installed program's own doctor shows that the build holds a pointer, on every target, and not
which address. The step that installs and starts the tree sets
`KR_HOST_START_EXPECTS_UPDATE_POINTER`, which makes `scripts/check-host-start.sh` run
`kr --json doctor` while its daemon is up and refuse a build whose `update-check` gives the
sentence `this build holds no update pointer, so the daily read does not run`. The step prints one
line when the installed program holds a pointer. This is the only test that runs the shipped
program's own reading.

The text guards of the workflow checks guard against an accident. The guard of the workflow reads
the lines of three steps and nothing of the job around them, so a line added to a step, a condition
on the job or a matrix without the target is not seen. The rule for the install script reads text
as well. It refuses an address outside its two constants and any use of the site variable other than
the constant and a plain read, and it does not see a function that replaces a tool, an address put
together from pieces, `eval` of built text, or a line that gives a fetching tool a host and a path
with no scheme written, which holds no `://` and does not name the variable. The case holds the
address, in the debug form of `locations()`; the installed program's doctor holds only that the
program holds a pointer; and the log of each run is read at each cut.

A build made without the variable holds no address: it reads nothing, prints no notice, and
`kr doctor` says that the build holds no update pointer. The programs of the Windows run are such
builds. Nothing tells two kinds of release apart today, and a second kind would need the tree job to
read its kind from the tree before the build step.

The cut checks the value it builds in. Its step builds the test program with the address from
`release/tester-channel/pointer-address` and runs the library case
`the_address_this_build_holds_makes_a_place_to_read_from` with the expected line set from that same
file. A cut whose build lost the address, or holds another one, fails the case, so it cannot pass as
a build that reads nothing. A build that holds no address, run with no expected line, has nothing to
check, and the case says so on a line that the report reads as a skip.

The reader is strict. It refuses a file longer than 65,536 bytes, a member that is not `schema`,
`release`, `sequence` or `targets`, a release name that is not `<version>+<twelve hexadecimal
digits>`, a target that is missing, repeated or out of its place, a length outside 1 to
1,073,741,824 bytes, a digest that is not 64 lower-case hexadecimal digits, and an archive address
that is not exactly the one the release has under the fixed base,
`https://github.com/kalapowered/kalareach/releases/download`.

## `kr host update`

With no `--archive`, and no `updates.source` in the configuration document, a tester build reads
the pointer. A document that names a channel keeps reading that channel, and an automatic update
takes only a channel.

1. The pointer names a release that is not above the current one: the command says that the host is
   current, asks for no archive and changes nothing. A pointer cannot take a host back.
2. Otherwise the host downloads the archive for its own target. The address is `https` and under
   the fixed base. The download follows exactly one redirect, to any `https` host, because the
   digest and the signed manifest vouch for the bytes and not for the host that serves them. It
   keeps the limits of the update channel's reads: the time of the whole download and the silence
   inside it, the free space, and the proxy that the configuration document names.
3. The download stops at the length that the pointer gives. An archive that is longer is cut where
   it passes that length and refused, and nothing of it is unpacked. One that is shorter is refused
   too.
4. The archive's SHA-256 is compared with the pointer's before anything is unpacked.
5. The archive goes through the steps of `kr host update --archive`, which check the signed
   manifest against the update root this host holds, every file, the system and the programs.
6. Once the manifest is verified, its release, sequence and target must be the ones the pointer
   named, or the update is refused before the store admits anything.

`kr host update --check` takes the same steps as far as the check and installs nothing.

## The daily notice

After a command that a person ran at a terminal, a tester build reads the pointer at most once a
day, in the command's own process and for at most two seconds, and prints one line when the pointer
names a release above the one that runs:

```text
A newer KalaReach host is out (0.2.0+0123456789ab). Run: kr host update
```

The read happens only when both standard output and standard error are terminals, and never with
`--json`, for a protocol command, or after `kr host update` or the call that an agent's hook
makes. It also makes no read and says nothing where `kr host update` would not take the release
from the pointer: on a host whose configuration document names an update channel or cannot be
used, and on a system that the pointer has no archive for. A host that rolled back to an older
release still reads, and the line is held back for a release at or below the one it rolled back
from, which the automatic update does not take either; `kr host update` run by hand takes it. A
script that inherits both terminals counts as a person. A failed read is not tried again until the next
day, and the day is recorded before the request is made, so a record that cannot be written means
no request, and of several commands at once one asks. A clock that goes back makes one read, and
the record then holds the present time. The line comes after every such command for as long as the
record names a newer release. The notice's record is a file in the `update-notice` folder of the
host's state directory, with the marker that setup writes and a lock, and no update decision reads
any of them.

The read tells the site two things: the network address the request comes from, and the time of the
request. It sends a fixed `User-Agent`, `kalareach-update`, with no version and no other
identifier. Nothing is read before the person was told, and only `kr setup` tells them: it prints
these words and then records that it did. A host that was installed without setup has no such
record, so `kr` reads nothing there and prints no notice.

Two things stop the daily read, and neither stops `kr host update`, which reads the pointer
whenever a person runs it and the host names no update channel:

- `updates.check` set to `off` in the configuration document, which reads `daily` when it is
  absent. `kr host update --policy` leaves it as it is, and `--policy manual` keeps a set `check`.
- `KR_NO_UPDATE_CHECK` set in the environment to anything but nothing or `0`.

`kr doctor` has one line, `update-check`, with the state of the daily read: no pointer in the
build, the read stopped by the variable or turned off by the value, the read not made because the
configuration document names an update channel or cannot be used, the person not yet told, no read
yet, a read that was asked for and has given no answer yet, or the last ask, by its second since
1970, with what the pointer named. A release above the one that runs is a warning, and the remedy
is `kr host update`. A release above the one that runs but at or below the one this host rolled
back from is not a warning: the line says that the daily line is held back for it and that
`kr host update` run by hand takes it. Where this host's own release cannot be read, the line says
that it is not known whether the named release is newer. Where the pointer named no release above
the one that runs, it says that none is newer. The line asks no one, and it cannot tell why a read gave no answer.

A host of another release reads the `updates` section of the configuration document as follows. A
release that reads configuration level 9 or lower ignores the whole section. A level-10 release
that does not know the `check` member finds `updates.check` an unknown member and refuses the
document, which fails closed, so the first tester cut is the first release that knows `check`.

## Limits

The two seconds of the daily read cover the machine's proxy settings and the request. The making of
the client between them is a plain call, which the two seconds can cut only at the next wait, and
the write of the notice's record is outside them: on Windows the writer may retry a rename for
several seconds, and on the other systems the write is one local file. The cases of the silence run
`kr` with its output in pipes and as the agent's hook; none runs it at a terminal, so the two
terminal checks and the reads of the variable and of the hook's arguments on the real path are held
by the rule's own case alone, because in a pipe the pipe silences the notice first.

An answer that comes while another command holds the record's lock is not kept, and the next day's
read brings it.
