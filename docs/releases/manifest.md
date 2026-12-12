# The release manifest and the release record

A release is a tree of regular files: `bin/` with the host's programs, `shells/` with the qualified
shell packages, `share/` with the update channel's root, the release record, the terminal's
capability manifest and its terminfo database, the third-party notice, and `release.json`.
`release.json` is the release's manifest in the signed envelope of
[the update documents](../host/updates.md#what-a-release-is-and-how-it-is-checked). This page says
what each member of the manifest states, where its value is read from, and what stops a release
from being written or signed. `kr-release` (`crates/kr-release`) writes the manifest and the record
and signs the manifest, and the host verifies it with the same code, so a signature that verifies
for one verifies for the other.

A tree holds no link, no file with a second name, no device and no empty directory: an archive
writes a second name as a link, and a host refuses an archive that holds one. `kr-release` checks
this for the trees it reads: a link and a device are refused wherever it runs, and a file with a
second name is refused when `kr-release` is built for a platform that reports link counts (macOS
and Linux), for every file but `release.json`. The Windows archive is a ZIP that
`scripts/pack-release-zip.py` writes as independent entries, after it refuses a link, an empty
directory and anything that is not a regular file, so it holds no link. A file is a program
when it is one of the host's programs in `bin/` (`scripts/release-programs.json` lists them) or a
file in a shell package's own `bin/`; the file system of the machine that built the tree is not
asked.

## The members

| Member | What it states | Where it is read from |
| --- | --- | --- |
| `release`, `sequence`, `commit`, `target`, `os_floor` | What the release is, where it stands among releases, the commit it was built from, its target and the oldest system it runs on | The command's arguments, which the release workflow gives it |
| `protocol_version` | The protocol package version the programs were built from | The version `kr-release` was built with, which is the commit's |
| `public_majors` | The public protocol majors the host accepts from a device | The table of public majors of the same build: every major that is not retired. The major the control daemon states is in it |
| `retained_levels` | The compatibility levels the control daemon speaks to a worker at | The levels the same build retains, its own first |
| `shells` | What each shell package is made of | The package in the tree and the repository's pins for the shell (below) |
| `agents` | The executable builds of supported agents the release is qualified against, with the capabilities each opens | The bundled signed plugin index (below) |
| `dependencies` | The cryptographic libraries the release is built with, as resolved, and for a Windows MSVC release the prebuilt libsodium archive that the placing script fixes for its build | `Cargo.toml`, `Cargo.lock` and `scripts/place-libsodium-archive.sh` (below) |
| `stores` | Every store the programs read, with the version each writes, the lowest it brings forward and, for a store that has one, the newest version above its own that it reads without writing | `stored-formats.lock` |
| `files` | Every file but the manifest, with its length, SHA-256 digest and whether it is a program | The tree |

A reader reads past a member it does not know, and the signature covers the manifest whole, so a
member a later release adds is checked by the host that reads past it. A reader also takes a
manifest that lacks what a later release added, since `kr host rollback` and the helpers' pins read
the manifest of an earlier release: `agents`, `dependencies` and the members of a shell entry beyond
its `shell`, `identity` and `patch_revisions` may be absent. The rest is required, except `reads_through` of a store entry. `kr-release`
writes every member and refuses to sign a `release.json` that is not what the tree makes, so a tool
that forgets what a release owes its readers cannot sign one.

## Shell packages

On macOS and Linux, `shells/<shell>/<identity>/` holds a package as `scripts/build-shells.sh`
installed it, with the identity record the build wrote, and `shells/<shell>/current` names the
identity. A Windows release is different: its `shells` member is empty, because the PowerShell
package changes no upstream reader and carries no patch. The tree holds `shells/psreadline/` as
plain files, with no identity directory and no `current`, and `shells/psreadline/manifest.json`
states the qualified PowerShell and PSReadLine version ranges. The tree carries that file, so
`files` lists its digest, and the release record cites it. For each package on macOS and Linux the
manifest states:

- `patch_revisions`: the revision of each patch, in the order they are applied. The release before
  package managers requires this member and reads a shell package by it, so every entry keeps it. It
  repeats the revisions of `patches` and is refused when it does not.
- `upstream`: the shell's version, the upstream revision the patches apply to, the archive and its
  SHA-256 digest, from `shells/<shell>/manifest.json`.
- `patches`: each patch in the order it is applied (the reader patches and the shell's other small
  changes, such as the Zsh patches that resolve a command and the module paths), with its own revision, the upstream
  revision it was applied to (`base_revision`, the package's own), the digest of the patch file
  and, where the patch is a published upstream change, the upstream commit or patch it was taken from
  (`source_commit`). The two upstream revisions are kept apart: the official patches of the Bash
  package are each named by the patch they are (`bash53-011`, for one) and applied to `bash-5.3`.
- `sources`: the bridge sources the package adds to the shell, each with its digest.
- `modules`: each module the shell loads, the directory it searches for it, relative to the
  release, and the editor ABI the module was built for. A package that loads no module lists none.
- `profile_order`: for a login shell and for an interactive one, the arguments the host starts the
  shell with and the startup files that hold the package's marked entry, each with where in the
  file the entry goes and the lines that open and close it.

The patches are published in this repository, at the manifest's `commit`, in
`shells/<shell>/patches/`; the release tree holds only the built package, and the manifest states
each patch's digest, its own revision and the upstream revisions it is kept with. The member states
what the host does and no more: the arguments, which name no option that skips or
replaces a startup file of the person's (`-f`, `--no-rcs`, `--norc`, `--noprofile`, `-noprofile`,
`--rcfile`, `--init-file`, `--no-config`, `-N`; the check compares without regard to case, except
for `-N`, which it compares exactly, and also refuses each of the others with `=` and a value), and the files the host puts its entry in. The order the shell reads its own
startup files in is the shell's, and a login Bash reaches `.bashrc` only where its login file
sources it, which is why the host also puts an entry in the first login file. A person who moves a
startup directory moves the entry with it, and the location says so in the shell's own words
(`${ZDOTDIR:-$HOME}/.zshrc`). The arguments are the package's own: its identity record states them
under `flags`, copied from `shells/<shell>/manifest.json`, and a record that states none, or states
others than that file does, stops the manifest. The files are made from the host's own tables of
where it puts an entry, so a change to one is a change to the other. The qualification corpus drives each shell
through its startup files and holds the order they ran in, which the member does not restate.

## Agents

The signed plugin index at the commit the bundled catalogue was taken from names, for a release
whose qualification record passed every part of the version qualification, each executable build by application,
distribution, version, operating system, architecture and digest. The manifest lists the builds
for its own target with the capabilities of the entry that names them. A named build opens every
capability its release declares. The schema hash is the manifest's optional member `schema_hash`:
no input fills it today. An index entry for a build (`QualifiedBuild`) has no schema member, and
`kr-release` always leaves the hash out, even for the connectors whose qualification notes pin a
vendor schema, so a build named in the index reaches the manifest without one. The bundled index names
one build, Codex 0.155.1 for macOS on arm64, so the manifest of an `aarch64-apple-darwin` release
lists it in `agents` and the manifest of every other target leaves `agents` empty. The plugins
repository's build list, `fixtures/agents/builds.json`, covers only the `macos-aarch64` target, so
no other target can list an agent. `kr-release` reads the index only when it is the one the bundled
metadata pins, by the lock of the selected bundle (below) and by the digest in the targets metadata.
It checks no signature of its own on the index, and the production selection's generation is the
development one.

The index is the bundle of the cut's kind. A tester cut, which the checkout's
`release/tester-channel` folder makes, reads `bundled-plugins-tester/` and its lock; a production
cut, which `release/production-channel` or a Windows target makes, reads `bundled-plugins/` and its
lock.

## Dependencies

| Library | Pinned in `Cargo.toml` |
| --- | --- |
| `libsodium-sys-stable` | `=1.24.0` |
| `hkdf` | `=0.13.0` |
| `hmac` | `=0.13.0` |
| `sha2` | `=0.11.0` |
| `subtle` | `=2.6.1` |
| `zeroize` | `=1.9.0` |
| `keyring` | `=4.2.0` |
| `spake2` | `=0.4.0` |

The manifest states each library's version and registry checksum, every crate the lock resolves it
to with its version and checksum, the digest of `Cargo.lock`, and the digest of each pairing vector
under `fixtures/pairing/`. The versions are read from `Cargo.toml` and the lock, and must be the
versions [the cryptography reference](../crypto/README.md#release-manifest) and
[the pairing reference](../pairing/README.md#release-manifest) name: a pin that moves without its
documents stops the manifest. A crate in a pinned library's graph without a registry checksum
stops it too.

The Windows MSVC jobs that test and release the product link libsodium's prebuilt archive of the
release tag the crate bundles, `libsodium-1.0.22-msvc.zip`, and not the archive that upstream
replaces in place. `scripts/place-libsodium-archive.sh` fixes it and its signature by size and
SHA-256, for a test job and a release job alike, and names the directory in `SODIUM_DIST_DIR`.
[The cryptography reference](../crypto/README.md#release-manifest) names both digests, the rule for
moving them, and what a Windows MSVC build links when its environment names no such directory. A
Windows release job that is handed other bytes stops before it builds. The manifest of a Windows
MSVC release names that archive as upstream publishes it, and its SHA-256, in
`dependencies.prebuilt_archive`, read from the script and held to the cryptography reference, which
must name the same. It records what the script fixes, not what a build linked: a release built where
the script did not run still names that archive. The manifest of every other target leaves the
member out, and a reader takes a manifest that lacks it.

## The release record

`share/release-record.json` lists what the release was qualified against, by digest, and the
manifest lists the file, so its signature covers the record. `docs/releases/records.json` is where
the classes are written down. The vendor routes cite the plugins repository at the commit
`bundled-plugins.lock` names, so synchronising the bundled catalogue to another commit moves the
citation too, and the record is refused until `records.json` says the new commit and digest.

The record carries the kind of the cut as `cut`, and cites the lock of that kind's bundle in the
place of `bundled-plugins.lock`. Where both locks stand, their `source.commit` values must be equal,
and a checkout whose locks name two plugins commits is refused.

| Class | Cited |
| --- | --- |
| Vendor routes | The plugins repository's qualification notes at the commit the bundled catalogue was taken from, which are the research behind the connector tables that `bundled-plugins.lock` pins. The record cites no change log, and these notes are not the specification's qualification notes |
| Dependency and runtime revisions | `Cargo.toml`, `Cargo.lock`, the toolchain file, each shell's pins, the stack pins, the bundled catalogue's lock and the lock of stored formats |
| Model assets | Each model profile with its model, conversion and runtime revisions and the digest of each asset |
| Provider event schemas | The voice and reasoning providers' profiles and their digests, in the web repository at a pinned commit |
| Service limits | The managed service's limits, in the web repository at a pinned commit |

A class is recorded, unavailable or pending. A recorded class lists each record with the
repository, revision, path and digest. A record in this checkout is read and digested when the
record is made, and carries its path and digest; the manifest's `commit` is its revision. A record in another repository is checked against its digest when that repository
is at hand (`--plugins`, `--web`) and cited by it when it is not, and the record says which. The
release workflows pass `--plugins` and not `--web`, so a release cites the web records without
reading them. An
unavailable class names the capability the release leaves off and why. A pending class is allowed
in a run that proves the pipeline and refused in a release: `kr-release` stops a record that has
one unless it is told it is a development run.

Every capability of a listed build cites the qualification results of the plugin that declares
it: the `qualification` list of the plugin's entry in the signed index. The record reads the results
by plugin identifier and not by release or build, so when the index holds two entries of one plugin,
the last in the index's order supplies the results that every build of that plugin cites. It refuses
an index in which a result claims `qualified_available` or has a source other than `signed_record`.
Those are the only conditions on a result: a result in any other state, `not_tested` and
`incompatible` included, counts as evidence, no result is matched to the capability that cites it,
and a capability entry names its plugin, version and application but not the build. A listed build
whose plugin cites no result stops the record for the build's platform. The check covers the
capabilities of listed agent builds only. The shell packages, the model profiles and the voice and
reasoning providers are cited as pins, by digest, and not by evidence. A record cited in `records.json` that is missing, or is not the one cited, stops the
record; for another repository that holds only when the repository is at hand. The bundled index
names one build, Codex 0.155.1 for macOS on arm64, and the entry of its plugin cites seven results,
each `version_qualified` and from a `signed_record`, so the release record of an
`aarch64-apple-darwin` release is made and cites those results for each of the build's seven
capabilities. The release record of any other target lists no build and needs no result.

## The terminal's capability manifest and database

A release for every target carries two things about the terminal it ships, both written by
`kr-release terminal` and listed in the manifest like any other file, so the signature covers them.

| Path | What it is |
| --- | --- |
| `share/terminal-capabilities.json` | The manifest of the terminal fixtures: for each of the six things the specification gives it (sequence classes, terminfo, worker responses, width, wrap and geometry, input encodings, and renderer fixtures), the fixture files that pin it and the SHA-256 digest of each. It is the checkout's `fixtures/terminal/capabilities.json` |
| `share/terminfo/x/xterm-256color` and `share/terminfo/78/xterm-256color` | The compiled `xterm-256color` database the worker supplies to a managed session, under both names a terminfo library looks for it by |

They are the statement of what the release ships. The worker still writes its own copy of the
database at the start of a session, from its own engine, and nothing reads the tree's copy. The
tree layout is the same for every target: a Windows release carries the database too, as evidence.

`kr-release manifest`, `check` and `sign` refuse a tree that lacks any of the three files or whose
copy is not what the checkout makes: the manifest is made from the checkout's fixtures, and the
database is compiled by the engine in the build. They also refuse a checkout whose own
`capabilities.json` is not what its fixtures make, or in which a fixture belongs to no category.
Releases published before these files existed do not carry them, so the check is on a tree being
built and not on a release being installed.

## The third-party notice

A release for every target carries `share/THIRD-PARTY-NOTICES.txt`: the licence texts and notices of
the third-party crates that its programs and its fish package are built from, as each crate's
package states them, the licence texts of the libraries that some of those crates bundle, and fish's own
licence file `COPYING` and `doc_src/license.rst`, the file that `COPYING` names for the licences of
the rest of fish's code. The manifest lists it like any other file, so the signature covers
it. The checkout commits the text as `docs/releases/third-party-notices.txt`, and
`scripts/build-release.sh` copies it into the tree.

`python3 scripts/generate-notices.py write --kr-release <a built kr-release>` makes the text. It
takes the crates that a release compiles from `cargo tree`, over normal and build edges, for the
packages in `scripts/release-programs.json` on every platform a release is built for, and for the
fish source that `shells/fish/manifest.json` pins with the features its build selects. cargo-about,
pinned to one version and run offline, says which licence each crate is recorded under.
askalono, pinned to one version and run offline over the SPDX licence list at one pinned revision, says
which licences each licence file holds: it reads a text without regard to case, punctuation and line
breaks.
`about.toml` names the licences a dependency may be used under. A crate that is offered under
several is recorded under the first of them that `about.toml` lists, and a crate under a licence it
does not list stops the run until a person has read that licence and added it.

The text of a crate is the licence files of its own package, without a file that is the text of an
alternative of a dual licence (a file that holds only the header of one stays, as a statement), and
every notice file the package ships. A crate under several
licences that all apply has the text of each. Where a package holds no text of a licence it is
recorded under (a file that only names the licence is not a text of it), `scripts/notice-texts.json`
names the upstream file kept in `docs/releases/notice-texts/`, with its address, its commit and its
digest, beside the package's own files, and the entry names that file. A kept text for a crate from a
Git repository names the package's source and revision, so a crate that moves to another revision
stops the run until a person has read its licence file again. A text that holds a template's
placeholder in place of a copyright line stops the run. Each block lists the crates that use a text
and then gives it, under the licence it is. The entry of a crate under the Mozilla Public License
2.0, or taken from a Git repository, names where its source is. The text covers every platform a
release is built for, so the list for one archive is a subset of it.

The lock also names crates that no release build compiles. They are listed last, each with the
reason, so that `kr-release manifest`, `check` and `sign` can hold the committed text to the lock:
they refuse a tree that carries no notice or a copy that is not the committed text, and a committed
text that has no entry for a crate the lock takes into the release programs or that holds a
template's placeholder. The release-checks workflow makes the text again and refuses a committed
one that differs. The crates of the fish source are covered by that comparison alone, since their
lock is inside the pinned archive and not in this checkout.

## The companion's third-party notice

The companion application has a notice of its own, `docs/releases/companion-third-party-notices.txt`:
the licence texts and notices of the Rust crates that its native program is built from and of the
production JavaScript packages that its interface is built from. It does not yet list the native
libraries that the Android and iOS builds link: the libraries Gradle resolves and the Swift packages
Xcode resolves.

Every installer and store bundle carries the text. The interface's bundle holds it, and the account
panel opens it under "Third-party notices" on every platform. The desktop installers also place it as
`companion-third-party-notices.txt` among the application's resource files: `tauri.macos.conf.json`,
`tauri.linux.conf.json` and `tauri.windows.conf.json` in `apps/companion/src-tauri` name it as a bundle
resource, and the shared `tauri.conf.json`, which the mobile builds read, names none. A resource's
target carries the file name of its source: the Windows Installer bundler of the Tauri command line
names a file after its source whatever the target says, so a renamed target would be placed under two
names, and `apps/companion/test/third-party-notices.test.tsx` refuses one.

`pnpm install --frozen-lockfile --prod --filter "@kalareach/companion..."` and then
`python3 scripts/generate-notices.py write --product companion --kr-release <a built kr-release>` make
the text. `scripts/companion-notice.json` names the package, its features and its platforms: the six
desktop targets and the mobile targets that `scripts/check-mobile-graph.py` reads. The crates are made
as the release archives' are (`cargo tree`, cargo-about, `about.toml`), and an entry of
`scripts/notice-texts.json` says which notice it is for. The JavaScript packages are the ones
`pnpm licenses list --prod` gives, which is the production dependency closure of the interface and not
only the part that the bundler keeps; the generator refuses a package that `apps/companion/src` imports
and `apps/companion/package.json` does not list under `dependencies`. Each is recorded under the first
of its licences that `about.toml` lists, and its texts are chosen as a crate's are: the licence files of
its installed package, or, where the package holds no text of that licence, the text that
`scripts/notice-texts.json` keeps for it, with `npm` as its package.

`kr-release companion-notice` holds the committed text to the lock: it refuses a text that has no entry
for a crate the lock takes into the companion application, or that holds a template's placeholder. The
release-checks workflow makes the text again, for the crates and for the production packages of the
lockfile, and refuses a committed one that differs. The companion-bundle workflow compares the notice
that each Windows installer places with the committed text.

## Building and signing a release

```sh
kr-release terminal --tree T --checkout C
kr-release record   --tree T --checkout C --target TRIPLE [--plugins DIR] [--web DIR] [--development]
kr-release manifest --tree T --checkout C --release R --sequence N --commit SHA --target TRIPLE --floor macos=14.0
kr-release check    --tree T --checkout C [--plugins DIR] [--web DIR] [--development]
kr-release sign     --tree T --checkout C --key KEY... [--plugins DIR] [--web DIR] [--development]
kr-release verify   --tree T --root ROOT
kr-release dev-keys --out DIR [--signers N]
kr-release cut      --checkout C --target TRIPLE
kr-release plugins-commit --checkout C --target TRIPLE
kr-release channel  --tree T --checkout C --target TRIPLE
```

The tree is complete, and every step that changes a file has run, before the manifest is written:
the platform's signature changes the bytes the manifest's digests cover. `sign` assembles the
manifest again, refuses a `release.json` that is not what the tree makes, and signs it with each
key. The channel's root names the keys that may sign and how many must; a release signed by one
key of a two-key threshold, or by one key described twice, does not verify. A release key is an
Ed25519 key of 32 bytes, the one spelling of a key; a root that names a key of another kind or
size, one key under two identifiers in a role, or one key for two roles, is refused: no role
(root, targets, snapshot or timestamp) shares a key's bytes with another, which is what the tool
and a host check, and a key derived from another, such as its negation or its sum with a
small-order point, is not found. The tool and a host refuse such a root in the same place. A host
that holds one, which a root made by an older `kr-release dev-keys` is, is installed again in a new
store.
`check` refuses a tree whose `release.json` is not what the tree now makes, without signing.
`--development` lets the record keep a pending class, which a release does not. `verify` is a host's
own check of a release: the signatures against the root, then every file against the manifest.

`cut` prints the kind of release a checkout makes and `plugins-commit` the plugins commit of its
bundle.

Both `check` and `sign` scan all files in both kinds of release, including `release.json`, for the
presence of the key identifiers from the root role of the tester catalogue. For a production tree,
they must not be present in any file. For a tester tree, `bin/kr-controller` must contain them all
and no other file may contain any of them.

Each key identifier must be exactly 64 lower-case hexadecimal characters. Both commands will
reject a tester root file that contains key identifiers that do not follow this format. The scan
compares exact bytes. If the key identifiers are present in another form (e.g. as raw binary or
upper-case hexadecimal), they will not be detected by the scan and the check of a tester
controller file with only those forms of key identifiers will fail.

For both kinds of cut, if a JSON escape interrupts a key identifier in a manifest path, `check`
will not detect that occurrence. For both kinds of cut, `sign` also scans the new manifest after
serialising the paths in plain text and including the key identifiers of the signers. If any
tester root-role key identifiers are found, the original manifest will not be modified.

Both commands require the root file of the tester bundle, even for a production cut. The scan uses
no production root keys. As the production catalogue key set is empty, the production controller
will not seed the default bundle and `scripts/sync-bundled-plugins.sh --verify --release` will not
work.
No workflow runs that form. The two steps of `core-ci.yml`
that call the script run `--verify` and `--verify --flavour tester`.

`channel` refuses a tree whose update root is a root that the checkout commits for a channel other
than the cut's own. The cut that a target other than a Windows one makes has exactly one channel
folder in its checkout, so only a Windows tree can meet this there. A root that the checkout does
not commit is not judged.

`kr-release dev-keys --out DIR` makes a root and the keys for it (`--signers N` sets how many keys
must sign and how many are made, two by default): `root-key.pk8`, `snapshot-key.pk8`,
`timestamp-key.pk8` and one `targets-<n>.pk8` for each signer, with a root that names each role's own
key. A host that reads an update channel checks its timestamp, snapshot and targets metadata
against the root it holds ([updating from a channel](../host/updates.md#updating-from-a-channel)),
so a root has a key for each role, and each is a key of its own. A host that updates from an archive
checks only the release's own manifest. A run that proves the pipeline
signs with those and throws them away with the run. The macOS and Linux releases are signed with the
keys of the channel committed in `release/tester-channel/root.json` instead ([signing keys](keys.md)),
which are never in a tree, an archive or a repository.

## Publishing

The macOS and Linux releases are made in four steps, and [the procedure](macos-signing.md) says what
each does and checks. `release-tree.yml`, run by hand on `main`, builds the four trees on runners of
their own platforms, proves each with a root and keys made for the run, and keeps the tree as it
stands before that run's signature, with its digest. `scripts/sign-macos-release.sh` signs and
notarises the two macOS trees on the machine that holds the Developer ID. `release-host.yml` seals
all four trees, which is to write each manifest again over the files as they now are (a signature
changes the bytes the digests cover) and sign it with the update channel's two release keys, checks
each archive on its own platform against the root committed in `release/tester-channel/root.json`,
and publishes the four archives and one `SHA256SUMS` as a pre-release `host/v<version>+<commit>`
that is never marked the latest. A person approves the use of the release keys once, and that
approval decides the publication.

Every job after the first settles the commit by its identifier and not by the ref, so a branch that
moves while the trees build, or while an approval waits, cannot change what is built or signed. The
tag is made by publishing the release at the commit, and a tag made that way starts no workflow.
A release that has been published is never changed except in its notes: a correction is a new commit
under its own tag.

`release-windows.yml` builds and checks the two Windows trees, on a `host/v*` tag pushed to the
repository and on a run started by hand. Its `release` job, which signs them behind its own
environment, runs only for a tag or the default branch (the environment admits only `host/v*` tags and
`main`) and only when the repository variable `WINDOWS_HOST_RELEASE` is `true`; otherwise it is skipped
and asks for no approval. It signs the files that carry a signature. Its step that
writes each manifest again and signs it takes no key and ends the job with an error, so the job publishes
no release.

## Package managers

`scripts/package-managers.py render` writes a Homebrew cask for macOS, a Homebrew formula for Linux
and a winget portable manifest for Windows from the archives of one release. Each file carries the
address of the archive it installs and the archive's SHA-256, which the script reads from the archive
and never takes from a person. The cask also names the macOS the release's files are built to, the
floor `scripts/check-release-floors.py` holds them to, so Homebrew refuses an older system at the
install and not at the first command. A family renders only when both of its architectures are given.

None of them runs anything after it unpacks the release: Homebrew's `post_install` runs sandboxed,
and a winget portable package has no hook. On macOS and Linux the `kr` that Homebrew puts on the
search path admits its own release instead. Its first command checks the release against the
channel's root as `kr host install` does and puts it in the user's store of releases. Where the
store holds no release yet, that root is the one the release carries, so the first install rests on
the package manager's checksum of the archive; once a release is current, a new one is checked
against the newest of that release's root, the one the host recorded at its last switch and the roots of an update still recorded or one that failed. The
command then runs as the store's copy, so the daemon, the workers and the helpers never run from the package manager's directory.
When another release is current, the first command packs the new one as a release archive and hands
it to the current release's `kr` as an update, which switches to it or waits for a live worker as
any update does, and the command goes on with the release that is current. The current release may
be one from before package managers, and it takes an archive as it takes any update, since the
manifest keeps the member that release requires of a shell package. An update that waited leaves its
release staged, and the next command offers it again; one that failed after it staged the release
is not offered again, unless an earlier failed update is still recorded, which `kr host rollback`
settles. A release the store keeps already, and no update left staged, or one no newer than the current
release, is not offered again, so a rollback stands. `kr host rollback`, `kr host versions` and
`kr doctor` admit nothing: they run as the store's copy of the release that is current (as the
package manager's `kr` where the default store has none), so a release that one refuses never holds
them back, and a refusal of any other command names that copy.
The store names the package manager in a file of its own, `installer`; the file only records who
admitted the releases, and `current` says which one runs. A release from before the file does not
know it and treats the install as its own. Removing the package removes the package manager's
directory and never touches `versions/`. A Windows host admits nothing from a package manager's directory, so the
winget package's `kr` runs from the directory winget unpacked the release in; `kr host install` puts a
release into the store when a person asks. The winget manifest asks for that directory
to go on the search path, because the programs of a release are found beside the one that starts
them, and a link to `kr` in winget's links directory would hide them.

`scripts/check-homebrew-install.sh` installs a release with Homebrew itself from a tap of the run's
own, upgrades it to the next release and removes it, and holds each of those to what the store says.
The tree job runs it for the cask on the macOS runners, and the `formula` job runs it for the formula
on an x86_64 Linux runner of a newer image than the floor-checked build, since Homebrew on an older
one builds a toolchain of its own to install anything. The hosted Arm Linux image carries no Homebrew,
so the formula for Arm Linux is rendered by the same code from the same archives and installed by no
run. A Homebrew in a directory of its own runs the check on a machine that has none to spare. Opening a tap repository and submitting to winget's community
repository are the project owner's to do.
