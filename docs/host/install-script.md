# The install script and `latest.json`

`scripts/install.sh` installs the host for the signed-in user on macOS 14 or later and on Linux with
glibc 2.35 or later, on x86_64 and arm64. A tester runs it with one command, which the tester page
gives:

```sh
curl -q --proto '=https' --proto-redir '=https' --tlsv1.2 --max-redirs 1 --max-time 120 -fsSL <site>/install | sh
```

`-q` comes first so that curl reads no configuration file of the person's: such a file can turn the
certificate check off or send the body to a file. The command also names its protocols, its
redirect limit and its time limit; every `curl` call in the script does the same.

## What it trusts

A first install trusts the site that serves the script and that site's TLS connection: the same site
serves the script, the digest of the update channel's root inside it, and the file `latest.json`.
The script catches a damaged or swapped archive. It does not protect against a hostile site. On a
first install the digest in `latest.json` is what binds the archive, and it must also be the digest
that the release's `SHA256SUMS` (on GitHub) lists. Only a host that is already installed treats
`latest.json` as a hint: its own updater checks each archive under the root it holds.

- The archive's SHA-256 has to match both `latest.json` (the site) and the release's `SHA256SUMS`
  (GitHub), and the archive's length has to match `latest.json`.
- The archive's `share/update-root.json` has to match the digest committed in the script, which the
  self-test compares with `release/tester-channel/root.json`. This vouches for the root file only.
- The archive may hold no symbolic link and no name with a line feed. One `find` for each looks in
  the whole unpacked tree before anything of it is read or run, and its failure refuses.
- On macOS, before any program of the archive runs, `codesign --verify --strict -R` holds every
  Mach-O file of the tree to the requirement of `scripts/check-macos-signatures.sh`: Apple's
  Developer ID chain and the release team. The script finds those files by their bytes, not by what
  a program says about them: for every regular file it reads the first four bytes with
  `od -An -tx1 -N4` and compares them with the thin and the fat Mach-O magic numbers, in both byte
  orders (a fat header counts whatever the number of its slices). A file of fewer than four bytes
  matches nothing and is not refused. `find` hands each file to the checking shell as an argument,
  so no name is split. A missing `od`, an `od` that fails on any file (a file that cannot be read is
  refused, never skipped), a failed `find`, a `bin/kr` that is not a Mach-O file and a file that does
  not satisfy the requirement each refuse.
- On Linux the next step runs the archive's own `bin/kr host install`, which checks the signed
  manifest and every file itself.

## What it does

1. It refuses, in words and before any download: a processor, a system or a C library that is not
   supported; a missing program (`curl`, `tar`, `gzip`, `awk`, `grep`, `head`, `mktemp`, `mkdir`,
   `wc`, `find`, `rm`, `chmod`, `id`, `sh`, a SHA-256 program, and on macOS `od` and `codesign`);
   an `id -u` that gives no number; root; an unwritable home; a relative `XDG_DATA_HOME`; and, on a
   Mac that `uname -m` calls x86_64, a processor key that cannot be read (see below).
   - Root: it says first to run the command again without `sudo`. On macOS that is all. On Linux it
     then gives the commands that make a user, and a login that gives that user a session of its
     own (`ssh <user>@<host>` or `machinectl shell <user>@`), because `su -` gives no runtime
     folder and the user's service could not start.
   - A relative `XDG_DATA_HOME` is refused because `kr` takes the value whenever it is not empty,
     and the script and `kr` would use two different places.
   - Which Mac: `uname -m` that says arm64 is arm64. Where it says x86_64, the script asks
     `sysctl -n hw.optional.arm64`: 1 is an arm64 Mac with a translated shell (Rosetta), 0 is Intel,
     any other value is refused. An Intel Mac has no such key, so where the query fails the script
     takes the Intel archive only when the failure's own words say `unknown oid` and a control query
     (`hw.ncpu`) answers; every other failure is refused with a line that names it.
2. It reads `latest.json` and takes the entry for this target. Under Rosetta that is the arm64 Mac
   archive.
3. It builds the address of the archive and of `SHA256SUMS` from a GitHub base that is fixed in the
   script, and refuses an archive address in `latest.json` that is not the one it built.
4. It downloads with `curl -q --proto '=https' --tlsv1.2`. A download follows at most one redirect,
   only to `https`, to any host: the hashes and the signed manifest vouch for the bytes, not the host
   that serves them. Every download is bounded by size and time, and each of the three (the
   pointer, the checksum file, the archive) has a cut of the script's own: it keeps at most the
   limit plus one byte and refuses the excess. Curl before 8.4.0, which Ubuntu 22.04 and Debian 12
   ship, does not stop a body that declares no length. The limits are 65,536 bytes for the pointer
   and for the checksum file, and the length that `latest.json` gives for the archive.
5. It compares the hashes, then, where a store already exists, hands the archive to that store's
   `kr host update --archive`. Otherwise it unpacks the archive, refuses a link and a name with a
   line feed, compares the root file, checks signatures on macOS, and runs `bin/kr host install`. It adds
   no listing of the archive before `tar`: the digest binds the archive, and a party that can change the digest can
   change the script too.
6. At a failure it says what it knows. After a failed update it points to the message of `kr` and
   to the recovery words in it; it does not say that the host is unchanged, because an update can
   fail after the store has switched. Status 126 from the archive's program means that the
   temporary folder forbids running programs: set `TMPDIR` to a folder in your home directory.
   Status 127 means that the program cannot run on this system.
7. It removes the temporary folder that its own `mktemp -d` made, also after a failure, and nothing
   else. It makes the folder's entries writable first (an archive can hold a folder of mode 0555),
   checks the removal, and where the removal fails it names the path and keeps the folder.
8. It starts `kr setup` only where a terminal is there (a probe of `/dev/tty`); with no terminal it
   says `run kr setup in a terminal` and quotes the path of `kr`, which on macOS holds a space.
   Setup then prints the list of what it will do and asks once for an Enter; keys that were typed
   while the script ran do not answer it. After that it asks nothing of its own: the one value that
   it waits for is the one that the phone shows at the pairing.

The whole script after its header comment is one brace group, which opens on the line after the
comment and closes on the last line, and the body is one function inside it. The shell reads to the
closing brace before it runs anything, so every prefix of the script is an unfinished command: a
download that stops at any byte runs nothing, not even a program that has the name that a cut
leaves (a cut inside `kr_install` leaves `kr_inst`, a cut after `kr` leaves `kr`). The self-test cuts
the script at every byte of its first 1,500 and its last 120 bytes, at the middle and the end of
every line and at every 13th byte, with a stand-in program on `PATH` for every part of a word at
those places. The one cut that is not a partial run is a cut that drops only the final line feed
after the closing brace: it leaves the whole script, which runs whole, so the cuts start one byte
shorter, at the closing brace.

## `latest.json`

`scripts/make-tester-latest.py` writes it. The tool takes the update channel's root from
`release/tester-channel/root.json` of the repository it stands in, and refuses a root whose SHA-256
is not the digest that `install.sh` holds. For each archive it:

1. copies the archive once into a private folder, and takes the SHA-256, the length and the
   unpacked tree from that one copy;
2. reads the entries before it unpacks anything, and refuses more entries or expanded bytes than its
   bounds: at most 4 GiB expanded and 20,000 entries per archive. These bounds, and the listing that
   step 4 compares, are the only checks of entries that the tool keeps for itself;
3. runs the repository's own archive check (`scripts/check-release-archive.py`, its function
   `check`) on that copy, so that a link or a special file, a sparse entry, a name with a backslash
   or a NUL, an absolute path, a parent or current-folder component, an entry outside the one top
   folder, an entry twice, two names that differ only in case and a manifest that does not match the
   files are refused as every installed host refuses them;
4. unpacks the copy with the system's `tar`, as `install.sh` does, and refuses a tree on disk that
   is not exactly what the entries list;
5. compares the tree's `share/update-root.json` with the root, and accepts the tree only if
   `kr-release verify --tree <tree> --root <copy of the root>` accepts it. The root file is read once,
   held to the digest in `install.sh`, and copied once into the private folder; every
   verification reads that copy, never the repository's file again.

The release, the sequence and the target come from the manifest that `verify` accepted, and the
archive must be the one that `SHA256SUMS` lists. The file carries no digest of the root. The bounds
on bytes and entries are the tool's, chosen from the archive's own limit and not from a measured
tree: the tool prints the expanded bytes and the entries of each archive that it accepts, and the
bounds may be made smaller once the real numbers are known.

```json
{
  "schema": 1,
  "release": "0.1.0+0123456789ab",
  "sequence": 7,
  "targets": {
    "aarch64-apple-darwin": {
      "url": "https://github.com/kalapowered/kalareach/releases/download/host/v0.1.0%2B0123456789ab/kalareach-aarch64-apple-darwin-0.1.0%2B0123456789ab.tar.gz",
      "length": 12345678,
      "sha256": "<64 lower-case hexadecimal digits>"
    },
    "x86_64-apple-darwin": { "...": "the same three fields" },
    "aarch64-unknown-linux-gnu": { "...": "the same three fields" },
    "x86_64-unknown-linux-gnu": { "...": "the same three fields" }
  }
}
```

Every field is bounded. The shell reader and the tool's reader both refuse a file outside these
bounds, and the self-test shows each refusal in both:

| Field | Bound |
| --- | --- |
| the file | at most 65,536 bytes; no carriage return anywhere in it |
| `schema` | the whole number 1 (not `1.0`, not `"1"`) |
| `release` | `<version>+<twelve lower-case hexadecimal digits>` as a whole string, at most 64 characters |
| `sequence` | a whole number from 0 to below 10^18 |
| `url` | exactly the address that the release and the target make under the fixed GitHub base |
| `length` | a whole number from 1 to 1,073,741,824 |
| `sha256` | 64 lower-case hexadecimal digits |
| every field | present once, at the indentation shown |

The file is written with two spaces of indentation and one field to a line, in the order above,
because the install script reads it with `awk`.

The shell reader refuses a carriage return anywhere in the file, in one check of the whole file
before it reads any line, also on a line that it does not otherwise read. The two readers differ in
what they read. The shell reader takes only the fields that it uses (the
three at the top and, for its own target, `url`, `length` and `sha256`) and accepts a file that
holds more members, or that lacks the entries of the other three targets; the self-test shows both.
The tool's reader refuses both. It also refuses what the shell reader does not look at: bytes that
are not UTF-8, a member written twice anywhere, a number that is not a whole number anywhere, a
target that is missing or out of order, and any layout but the one shown.
`make-tester-latest.py --check <file>` is that reader, and the tool reads what it writes with it
before it writes.

Write it with:

```sh
python3 scripts/make-tester-latest.py --archives <directory of the four archives> \
    --sums <SHA256SUMS> --kr-release <kr-release> --output latest.json
```

## Tests

`scripts/install-selftest.sh [--shell dash|bash|sh] [--script <file>] [--list | --exact <case>]` runs
a copy of the script against a local HTTPS server that stands in for the site and for GitHub (it
redirects the archive as GitHub does), with a `HOME`, a store and a temporary folder inside the
test's own folder, and stand-ins on `PATH` for the programs that ask the system, for `curl` (which
notes its calls and can ignore its size option), for `kr` and for `codesign`. The server's
certificate reaches `curl` through `CURL_CA_BUNDLE`, never through a configuration file. The copy
differs from the script in four constant lines, and the test stops before the first case if the copy
names any address but the stand-in. The real signature check runs only on a Mac.
`python3 scripts/make-tester-latest.py --self-test [--list | --exact <case>]` runs the tool's cases.
