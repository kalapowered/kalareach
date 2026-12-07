# The install script and `latest.json`

`scripts/install.sh` installs the host for the signed-in user on macOS 14 or later and on Linux with
glibc 2.35 or later, on x86_64 and arm64. A tester runs it with one command, which the tester page
gives: `curl --proto '=https' --tlsv1.2 -fsSL <site>/install | sh`.

## What it trusts

A first install trusts the site that serves the script and that site's TLS connection: the same site
serves the script, the digest of the update channel's root inside it, and the file `latest.json`. The
script catches a damaged or swapped archive. It does not protect against a hostile site.

- The archive's SHA-256 has to match both `latest.json` (the site) and the release's `SHA256SUMS`
  (GitHub), and the archive's length has to match `latest.json`.
- The archive's `share/update-root.json` has to match the digest committed in the script, which the
  self-test compares with `release/tester-channel/root.json`. This vouches for the root file only.
- On macOS, before any program of the archive runs, `codesign --verify --strict` holds every Mach-O
  file to the requirement of `scripts/check-macos-signatures.sh`: Apple's Developer ID chain and the
  release team. On Linux the next step runs the archive's own `bin/kr host install`, which checks
  the signed manifest and every file itself.

## What it does

1. It refuses, in words and before any download: root (it prints the commands that make a user), a
   processor, a system or a C library that is not supported, a missing program, an unwritable home.
2. It reads `latest.json` and takes the entry for this target. Under Rosetta that is the arm64 Mac
   archive.
3. It builds the address of the archive and of `SHA256SUMS` from a GitHub base that is fixed in the
   script, and refuses an archive address in `latest.json` that is not the one it built.
4. It downloads with `curl --proto '=https' --tlsv1.2`. A download follows at most one redirect,
   only to `https`, to any host: the hashes and the signed manifest vouch for the bytes, not the host
   that serves them. Every download is bounded by size and time.
5. It cuts the archive's download at the length that `latest.json` gives and refuses a longer
   archive, whatever the server declares, before anything is unpacked. It compares the hashes, then,
   where a store already exists, hands the archive to that store's `kr host update --archive`.
   Otherwise it unpacks the archive, compares the root file, checks signatures on macOS, and runs
   `bin/kr host install`.
6. It deletes its temporary folder, also after a failure. It starts `kr setup` only where a terminal
   is there (a probe of `/dev/tty`); with no terminal it says `run kr setup in a terminal`.

The whole body is one function that the last line calls, so a download that stops early runs nothing.

## `latest.json`

`scripts/make-tester-latest.py` writes it. It writes a hash only for an archive that
`kr-release verify --tree <archive's tree> --root release/tester-channel/root.json` accepts, and the
release, the sequence and the target come from the manifest that `verify` accepted. The file carries
no digest of the root.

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

Every field is bounded, and a reader refuses a file outside the bounds:

| Field | Bound |
| --- | --- |
| the file | at most 65,536 bytes, UTF-8, line feeds, no other member than those shown |
| `schema` | the number 1 |
| `release` | `<version>+<twelve lower-case hexadecimal digits>`, at most 64 characters |
| `sequence` | a whole number below 10^18; a later release has a larger one |
| `targets` | exactly the four targets above, in that order |
| `url` | exactly the address that the release and the target make under the fixed GitHub base; no other address is accepted |
| `length` | a whole number from 1 to 1,073,741,824 |
| `sha256` | 64 lower-case hexadecimal digits |

The file is written with two spaces of indentation and one field to a line, in the order above,
because the install script reads it with `awk` and refuses a file in any other layout. A reader in
another language parses it as JSON and holds it to the same bounds; `make-tester-latest.py --check
<file>` does this. The pointer is a hint outside any signature: it can hide a newer release, and it
cannot make a host take an archive that the release keys did not sign, because `kr host install` and
`kr host update` check the manifest against the channel's root.

Write it with:

```sh
python3 scripts/make-tester-latest.py --archives <directory of the four archives> \
    --sums <SHA256SUMS> --root release/tester-channel/root.json --kr-release <kr-release> \
    --output latest.json
```

## Tests

`scripts/install-selftest.sh [--shell dash|bash|sh] [--script <file>] [--list | --exact <case>]` runs
a copy of the script against a local HTTPS server that stands in for the site and for GitHub (it
redirects the archive as GitHub does), with a `HOME`, a store and a temporary folder inside the
test's own folder, and stand-ins on `PATH` for the programs that ask the system and for `kr` and
`codesign`. The copy differs from the script in four constant lines, and the test stops before the
first case if the copy names any address but the stand-in. The real signature check runs only on a
Mac. `python3 scripts/make-tester-latest.py --self-test [--list | --exact <case>]` runs the tool's
cases.
