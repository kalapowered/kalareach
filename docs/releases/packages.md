# KalaReach package releases

`@kalareach/protocol` and `@kalareach/plugin-sdk` are generated from the Rust types in this
repository and published as immutable archives attached to a GitHub release. A consumer pins one
archive by its URL and its integrity, so its lockfile records exactly which bytes it installs and
where they came from. A pin is never a registry entry, a path dependency on a neighbouring checkout
or a Git dependency on a branch. The archives are public downloads, so installing a consumer needs no
credential for this repository.

What these digests establish is byte integrity: that an archive is the one the release published.
They are not signatures, and they say nothing about who published it. Release signing and its keys
belong to the signed host and client packages, which are a separate release path.

The Windows half of that path, and the identity behind every signature on it, is in
[docs/releases/windows-signing.md](windows-signing.md).

## What a release carries

| Asset | What it is |
| --- | --- |
| `kalareach-protocol-<version>+<commit>.tgz` | The protocol package: the generated types, the type declarations, the JSON Schema, the KR-CBOR-1 codec, the conformance vectors under `fixtures/` for the `accounts`, `cbor`, `crypto`, `metrics`, `pairing`, `protocol`, `push`, `relay` and `service` areas, and a `provenance.json` naming the commit it was packed from |
| `kalareach-plugin-sdk-<version>+<commit>.tgz` | The plugin SDK package: the manifest types, the package contract as data, the JSON Schema and the published WIT file |
| `SHA512SUMS` | The sha512 of each archive, in the format `sha512sum -c` reads, and above it the same digest in the `sha512-<base64>` form a lockfile records as an integrity |

`<commit>` is the first twelve characters of the commit the archives were packed from. Both packages
carry the same version, because one release publishes one version of both.

The protocol package carries the nine areas that the "Fixtures" section of
[the protocol reference](../protocol/README.md#fixtures) names. Only this repository's own tests and
tools read the other folders under `fixtures/`: they hold scenarios and recordings for parts of the
product, files in the formats of the coding agents and the plugin SDK, and answers recorded from
third parties. `packages/protocol/scripts/fixture-areas.json` lists the areas the package carries
and, for each folder it leaves out, the reason, and a test of the package fails for a folder under
`fixtures/` that is on neither list.

## How a release is cut

A release is one commit's output. Fetch the release tags and run the two checks of
[a level is one surface](#a-level-is-one-surface) on that commit, then tag it and push the tag:

```bash
git fetch --force --prune origin '+refs/tags/packages/v*:refs/tags/packages/v*'
cargo run --locked -p kr-protocol-gen -- --in-level
cargo run --locked -p kr-protocol-gen -- --public-contract
commit=$(git rev-parse HEAD)
version=$(node -p "require('./packages/protocol/package.json').version")
git tag "packages/v${version}+${commit:0:12}" "$commit"
git push origin "packages/v${version}+${commit:0:12}"
```

The version comes out of the package rather than being typed, so a bump cannot leave this naming
the version before it.

`.github/workflows/package-release.yml` runs on a tag matching `packages/v*`. It runs the two checks
above first, packs the archives
with `scripts/release-packages.sh`, refuses to go on if that tag already has a release or a draft,
creates a draft, attaches the archives and `SHA512SUMS` to the draft that creation returned, and
publishes it only once GitHub's record of every asset, down to the sha256 GitHub computed over the
bytes it stored, matches what was packed. Publication then confirms that the tag resolves to the
release it just published and that the release cannot be replaced, and the last step fetches each
asset back from the URL GitHub serves it at, holds it to the packed sha512, and writes those URLs
into the notes.

From a tag whose commit has this workflow, one publication runs at a time, whatever its tag. (A run or a re-run of an
older tag uses that tag's own workflow, which serialises per tag and runs no check; the first tag
that has this one is the first to be held to it.) A second run waits for the first to finish
rather than running beside it, and the run already under way is never cancelled for the one
waiting; when the waiting run's turn comes, it finds whatever the run before it made and refuses to
go on if that is a release or a draft of its own tag. A first run that failed before creating
either leaves the tag as it found it, and the run that follows releases it. What is guaranteed is
that two runs never overlap, not that every run gets its turn: GitHub holds one run waiting, so a
third arrival takes the waiting one's place and cancels it. Nothing is lost when it does, because a
run that has not started has created nothing. Start that run again by hand, with `gh run rerun`,
once the run under way has ended. Do the same for a run that stopped at its second check
because a tag arrived while it packed, and for a `package-npm` run that gave up waiting for its
release, which it does after fifty minutes.
Reading a release moments after writing to it can reach a copy of GitHub's records
that has not caught up, so each of the three reads that follow is attempted up to five times, three
seconds apart, before its answer is taken as the release's state. Repeating them changes nothing:
they are reads, and an answer that is wrong rather than late is still wrong on the last attempt. The
notes are written the same way, and writing the same notes twice leaves the same notes.

The script is what makes the release that commit's output rather than a working tree's:

- it refuses a tree with uncommitted or untracked changes, and refuses a tag that does not name this
  commit at this version;
- it asks each generator whether the committed schema, TypeScript types, WIT package and
  conformance vectors are still what it produces, so an archive never carries output that has
  drifted from the Rust types it came from;
- it packs from a fresh checkout of the commit, taking the committed bytes with no line-ending
  conversion from a setting or from an attribute file outside the commit, because a working tree
  also holds files Git ignores, pnpm packs what is inside a published directory whether Git ignores
  it or not, and it packs the bytes it finds;
- it refuses a configured `pack-gzip-level`, which changes the compressed bytes, `ignore-scripts`
  set to anything but `false`, which would skip the step that generates most of what the protocol
  package publishes, `skip-manifest-obfuscation` set to anything but `false`, which changes the
  manifest written into the archive, and a configured `pnpmfile` or `global-pnpmfile`, which can
  rewrite that manifest from outside the commit;
- it packs each archive twice and compares the two, then asks each archive what it contains, against
  what the package in the checkout publishes rather than against the archive's own manifest: a file
  under every published path, the file behind every entry point, those declarations unchanged, a
  manifest naming that package and version, and a provenance file naming this commit;
- it names each archive after the commit and writes `SHA512SUMS` beside them, and nothing reaches
  the output directory until all of that has passed.

Run it before tagging to see exactly what a release would carry:

```bash
bash scripts/release-packages.sh --output /tmp/kalareach-packages
```

It needs the pinned Rust toolchain for the generators, and pnpm for the install and the pack.

A published archive is never replaced. Turn on the repository's immutable-releases setting before
cutting the first release, so that GitHub holds to that rather than a convention holding to it: a URL
a consumer pinned then keeps resolving to the bytes its lockfile recorded, whoever has write access.
The workflow fails right after publishing when the release it published turns out to be replaceable.

Immutability is about replacement and not about availability: a whole release can still be deleted,
and the tag of a deleted immutable release cannot be used again. So a published release stays where
it is, and a mistake is corrected by releasing a new commit under its own tag. A run that failed
before publishing is the other case: it leaves a draft, and once that draft is deleted the same tag
can be released again by re-running the run that failed, because pushing a tag that is already on
the remote produces no event at all.

### The release matrix

A release is published only if the signed release matrix the managed service publishes lists a tier
for the package version the release carries. The package release, the Windows host release and the
macOS and Linux host release each run `kr-release-matrix-check --origin https://reach.kala.to` after
they build it. The package release and the Windows host release run it in the job that publishes or
signs, before it publishes or signs anything. The macOS and Linux host release runs it in two jobs of
`release-host.yml`. `matrix` holds no key and no write access, builds the program and is waited for
by the job that uses the update channel's release keys. `publish` runs the same program, held to its
sum, in every attempt and before it writes anything, since the approval between
the two can come days after the first answer. The program
verifies the matrix under the key the commit pins, as a host's daemon does, and exits 0 when a tier
serves the release, 1 when it is refused (in no tier, a reply that does not verify, a service that
publishes no matrix (a 501), or any status other than the ones below), and 2 when the service did
not answer, answered 408, 429 or a 5xx other than 501, or answered with more than a matrix is; the
job asks again twice, a minute apart, only after a 2. A release served only by a later tier passes
with a warning, because the network half of that rollout is the operator's to have deployed first.

A revision covering each new level is live before any release of it. The package version moves at a
cut, and a host built at a version no tier lists is refused new leases on the managed relay service,
so the matrix revision that lists the next level is published, with a client range that reaches past
it, before the release or the build that carries it. A revision number that was published too high
cannot be lowered: the next revision has to exceed it, within 18 digits. A Worker rollback is not a
way to correct a matrix, because hosts keep the newer revision and ignore the older. The cut also
sets `PRODUCTION_FIRST_REVISION` in `crates/kr-client/src/services/matrix.rs` to the first revision
that lists the release. A host refuses any revision below that constant, held copy or not. With a
lower value, a host with no copy would take a rolled-back revision that lists no build of the
release.

The installed-client window is the least number of days that the managed service keeps serving the
package version of a host release after a newer host release replaces it. The table below gives it,
and a case holds it to the newest saved reply. Today the service keeps every such version with no
end: its deployment refuses a matrix that serves the package version of a published host release
worse than an earlier revision did, out of the compatible tier or out of every tier, and nothing
retires a version yet; a cut that raises the package version removes none of them. The same holds
for each release this build retains and for this build's own version. A version that none of these
carries has no window. At or below this build's own version it may be left out, as revision 2 left
out 0.1.0 to 0.4.99, but a version that an earlier revision served from the compatible tier is never
served from a later tier. A version above this build's own is served at least as well as any earlier
revision served it, because a later release of this build can carry it. A revision may narrow a
tier's relay or discovery range. A range that grows for a protected version needs a recorded
exchange test of the builds it adds, and only of the builds the new range holds that the earlier one
did not. Before a revision is deployed, the matrix readers of every host release, of each retained
release that has one and of this build read it, each under a test key in place of its own, and each
must find the tier the deployment computes for its version. A deployment that publishes a matrix
with the same signed fields as the one the service serves changes nothing that a host is served;
when the service's route answers, it needs no new reader evidence and no register row for a host
release published since. A key change does not invalidate historical evidence, and it gives an
installed host no new trusted key.

<!-- installed-client-window:begin -->
| Setting                    | Days |
| -------------------------- | ---- |
| installedClientWindowDays  | 90   |
<!-- installed-client-window:end -->

## A level is one surface

A compatibility level is `0.<minor>` below `1.0.0` and the major number from it, and every build at
a level reads and writes the same frames. A host's control daemon meets workers of any release at
its own level across an update and a rollback, and `kr` and `kr-hook` talk to a worker of their
level directly, so the first release of a level fixes what the level is. A later change to that
surface moves the level, in the train that makes it, with its cut
([support-window.md](support-window.md#cutting-a-release)). It is never made at the same level under
a new tag.

Every landing on main is tagged and published, except the landings of a level that has no tag yet.
Those go on untagged, so the branches that change the surface of a new level may land in several
trains, and the level's first tag is made on purpose, once the whole surface is on main. After that
tag, every landing is tagged and published.

The first tag of a level freezes its surface. A release from that tag cannot be replaced. After
that tag, each landing on the level is compared with every release of the level, and any
difference in surface is deferred until the next level is cut.

The surface is these four things:

- the types of the retained surface, `SURFACE_ROOTS` in `crates/kr-protocol/src/retained.rs`;
- the parameters and result of each method a worker serves, the payload of each notification it
  sends, and the frames of `kr bridge`. `crates/kr-protocol/src/worker_surface.rs` holds the first
  two as tables: the worker refuses a method that has no row, and `kr-protocol-gen` writes the
  tables to `crates/kr-protocol/worker-surface.json`;
- the protocols the plugin host serves, `PLUGIN_HOST_PROTOCOLS`, which hold every name a retained
  level recorded;
- the table of public majors.

The shell bridge's `root.*` methods are not in it, and neither are the hook's registration, its
`kr_hello` line and its private exchange: their peers are the shell package and the forwarder that
a session launched, which have releases of their own. Nothing checks that a hook of one release
works with a worker of another at the same level; the upgrade suite does not drive one yet.

A worker's input rule that refuses more than the retained release's rule did is recorded in the
narrower table, and [Retaining a level](support-window.md#retaining-a-level) says what a cut does
with it.

A level is also the public contract of the protocol package: a client built from the package meets
a host of its own level, and the Rust types refuse a member or a value they do not know. Three
statements say what moves the level:

1. A new method with its own parameter and result types, served by the daemon, keeps the level. A
   host of the same level answers a method it does not list with `PERMISSION_DENIED`. A client that
   gets that refusal for a method that is new in its level therefore asks a method the host's level
   has, under the same right, as `kr export` does for `history.times`. If that is answered, the
   host is too old for the new method. Only if it is refused too does the client show the refusal
   as a lack of rights. A new method that a worker serves is a row in the worker tables and moves
   the level.
2. A new member or value of an existing type moves the level, in a request as in an answer, and in a
   closed enumeration an answer can carry. The exception is an optional member added to an object
   that carries `x-kalareach-read-only-metadata`. A member, a variant or a definition that is
   removed moves the level too. A new section of the host configuration document is the other
   exception, and its rule is below.
3. A store of its own at version 1, and a store that reads the next version without writing it,
   move no level.

A section of the host configuration document (`ConfigurationDocument`) is a member added to a
stored file that a release reads by level ([Configuration levels](../host/updates.md#configuration-levels)):
a release that lacks the section ignores and counts it, applies the rest and refuses to edit the
document, so the section keeps the level. The check passes a member added to that document when the
build lists it as a section that arrived with a level above the level the earlier release's
`stored-formats.lock` records for the document, when it is not required, and when the document is a
plain closed object in both schemas, as defined for the SDK's arrivals below. Neither schema may use
the document. No definition and no keyword of either root refers to it, but for one entry among the
root's `properties`, which is the bundle's own name for the type. A lock that is absent, does not
read, lists no document or records no level fails the check, and the member added stays in the
failure. A change to an existing member of the document, to a default, to `required` or to the ceilings, a member added to
the ceilings, and a section the build does not list above that level still move the level. The run
says each section it passes. Three limits hold.

1. The published schema of the document stays closed, so a validator built from an earlier package
   rejects a document that holds the new section. No answer a host gives carries the document; the
   file and the registry's copy of it are read by the host.
2. From the freeze, `kr-protocol-gen --public-contract` fails on the section as on any other
   difference, so the exemption keeps the level and does not keep the public contract.
3. The comparison cannot tell a section from a restriction filed as one, and a restriction is never
   a level. Only the review of the change that adds the section sees that it is not one. That review
   checks that a release which ignores the section does less than the owner asked and never more
   than the owner allowed (what narrows a host stays in the ceilings and raises the version);
   that nothing the code does with the section's values narrows what a host may do; that the
   section has the form `LEVELLED` states (`crates/kr-protocol/src/hostinfo/configuration/levels.rs`), with a test of
   the downgrade and a round trip of an active value through the file and the registry's copy; and
   that `LEVELLED`, the level and the stored-format lock change in the same commit.

`kr-protocol-gen --in-level` holds a commit to it. It lists the release tags on origin with
`git ls-remote`, requires this checkout's tags to be origin's, each at the same commit, and compares
the commit with every release at its level, whether or not the commit's history reaches it. It fails
naming the release and each difference, in the schema (cut over both revisions' roots, so that a
root that was dropped cannot hide a change), in the tables of what the worker serves (renaming an
event, or serving a method no longer, changes no definition of the schema), in the plugin host
protocol and in the table of public majors. It also compares the protocol schema as a whole, every
definition a root, with the same rule as the public contract below, and fails on each
difference except a new method, a definition that is new, an optional member added to an object
the earlier release marked read-only metadata, and a new section of the configuration document. It
compares the plugin SDK schema
(`packages/plugin-sdk/schema/kalareach-plugin-sdk.schema.json`, read from the committed file of the
commit and of each release) in the same way, but only a definition that is new and an optional
member that the SDK's arrival table lists pass there, and the read-only marker means nothing in it.
A new method is a name that this commit's `Method` adds to the earlier release's. Both are a list
of plain string constants and nothing else, each name stands once in the shape of a method name
(lower-case words of letters, digits and underscores, with single dots between), and the earlier
names are all still there. Every use of `Method` in the schema must also be one that a wider
`Method` only widens: a property, an item, an `anyOf` or an `allOf`, and not a `oneOf`, a `not` or
an `if`. Descriptions and titles are ignored. Every exception but a new definition reads both
schemas whole. Both roots have to name the 2020-12 dialect (`https://json-schema.org/draft/2020-12/schema`), every
`$ref` has to be `#/$defs/NAME` with a NAME of letters, digits and underscores, and every keyword
of every definition and of the root has to be one that the check knows: the applicators, the
validation keywords with plain values and the annotations. A schema with another dialect, another
form of reference, a scope keyword (`$id`, `$anchor`, `$dynamicRef` and the like),
`unevaluatedItems`, `unevaluatedProperties` or an unknown keyword leaves the difference in the
failure, since such a keyword can change what a place accepts in a way that the check does not
read. A release from before `worker-surface.json` has no table to compare, so its tables are left
out and its schema, plugin host protocol and table of public majors are compared. A release of the
level without the SDK schema file or the SDK's `package-contract.json`, or whose file does not
read, fails the check. When no release is at the commit's level, the commit moves it, and the check
runs `scripts/check-retained-release.sh` in the same run.

Both comparisons also read the members of each schema's root `properties`, the bundle's entries, by
name, because a consumer reads a type through its member: the plugin SDK's TypeScript reader
compiles each validator from `kalareach-plugin-sdk#/properties/<root>`. A member that moves to
another definition, gains a keyword or is removed is a difference at `$root.<member>`. An entry
that is a reference is compared by its text and is not followed, so a definition that is renamed
with its member following it is a difference at the member although the definition itself is the
same. An inline member (`identifiers` in the protocol schema, `vocabulary` in the SDK schema) is
compared as any other schema is: a change to its own keywords or members is a difference at the
member, and a reference inside it is followed to its definition, where a change is a line at the
definition and not at the member. Every reference inside a member has to be
`#/$defs/NAME` with a NAME of letters, digits and underscores that the schema defines, and a schema
with another one is refused. A member that only the commit has is not a difference. A recorded
surface of a retained level holds no root, so this comparison does not reach it.

The plugin SDK schema has one more exception, for a member that the SDK's own arrival table lists.
The table is `arrivals` in `packages/plugin-sdk/schema/package-contract.json`, generated from
`crates/kr-plugin-sdk/src/arrivals.rs`: for each member, its definition, its name and the SDK
version it arrived at. The check passes an optional member added to a definition, and says each one
it passes with both versions, when all of these hold: the definition is a plain closed object in
both SDK schemas (`type` is `object`, `additionalProperties` is `false`, the definition's own
keys are among `type`, `properties`, `required`, `additionalProperties`, `description` and
`title`, `required` is a list of distinct texts, and `description` and `title` are texts), one that
neither release's protocol schema has, that the connector table's root (`ConnectorManifest`) reaches
and that the package manifest's root (`PluginManifest`) does not, in the earlier release's SDK
schema and in the commit's; every use of the definition, in both schemas, is one where a wider
definition only widens the place (the uses that a new method allows); the commit's table lists the
member at an SDK version above the `sdk_version` that the earlier release's contract states; and
the commit's own `sdk_version` is above that version too. A
required member, a member the table does not list, a member listed with no rise, a member of a
definition the protocol schema shares or the package manifest reaches, a nested member, a new
variant, a changed type, default or bound, a removal, a lower SDK version, and an entry of an
earlier release's table that the commit's table changes or lacks all still fail. So does every
arrival when a definition that both SDK schemas have points a reference at another definition than
it did, since the comparison goes by where a definition is used and not by its name; that holds for
a reference to an equal definition and for `oneOf` branches in a new order too. A release from
before the table has an empty one, and a release whose contract file is missing, states no SDK
version or has a table that does not read fails the check with a message of its own. The table
lists a member only where a package that lacks it means what it meant before. The comparison
cannot prove that a member's absence keeps the earlier meaning, so each entry of the arrival table
is a review item for the member's own schema: the comparison sees neither, and the review of the
change that lists a member must. The package check refuses a connector table that
carries a listed member under an `sdk_range` that admits an SDK version below the member's arrival,
so a package that uses the member states a range that an earlier host does not admit. It refuses
the table under a range with a prerelease part as well (`>=0.1.7-alpha, <0.2.0`,
`>=0.1.7, <0.2.0-rc.1`), because it cannot decide such a range: the package states the range with
release versions only, as in `>=0.1.7, <0.2.0`.

The `acp_launch` member of `plugin.json` is held to the same rule by a finding of its own, since an earlier host parses the manifest and not only a connector table: the package check refuses the member under a range that admits an SDK version below 0.1.11 or has a prerelease part.

The check fails when it cannot list origin's tags, when this checkout's tags are not origin's, when
a release's tree cannot be read and when a source is in a form it does not read, and it never leaves
a release out. A tag that only one side has at the commit under test is left out of the comparison,
because a release tags a commit after it lands. Fetch the tags first with the command in the
procedure above, which also removes a tag that origin no longer has; delete a tag that only this
checkout has with `git tag -d`.

The check does not see the frames of `kr-plugin-host/3` and `kr-plugin-host/4`, which have no schema, the types a
daemon-served method names only in its description, rules that live in code, the hand-written
TypeScript exports, the rest of `package-contract.json` (it reads the SDK version and the table of
arrivals) and the component interface. A difference it fails on
that is harmless, such as a tighter bound in an answer, a read-only marker added to an object, a
renamed type or a new generated form of the schema, takes a cut, or a reviewed change of the
comparison in `crates/kr-protocol-gen/src/public_contract.rs` in a commit of its
own.

core-ci runs the check in its `rust` job, and `package-release.yml` runs it before it packs and
again, after a new fetch, just before it publishes. Run it before the tag too, as the procedure above
does. A tag the check refuses stays in every list until it is deleted. Delete a refused tag that was
never published from origin and from every clone, and tag the corrected commit.

`kr-protocol-gen --in-level` and `kr-protocol-gen --public-contract` stay in core-ci, and
`kr-protocol-gen --guard --head <commit>` runs beside them there. For each release at the commit's
level it runs the census from the release's tag to the commit, once for each distinct set of inputs
that the releases hold, and it reads every line. It does not crawl the command line and prints
`== input command-line not seen`. A line passes when one of ten classes of change admits it: a new
definition, a new method, an optional member of an object that the release marked as read-only
metadata, a raised `reads_through`, a new store at version 1, a new section of the configuration
document, an arrival of the plugin SDK, a new `named` entry, a new limit, and an added plugin host
name. A new store also prints a note, because the register of what a host loses on a return to an
earlier release is not in this repository and a person has to read it. A `definition changed` line
passes only when the two raw definitions are equal once the annotation texts and what the admitted
classes add are taken out of the commit's, and a line of kind `text` passes. Every other line fails
as `fail none <line>`, among them any line of the worker table, a removed plugin host name, every
line of the pin on a store's promise and a change of the worker surface's root lists. The guard also
runs the comparison that `--in-level` makes against each release and fails on each line it returns,
as `fail level <line>`. It ends with `== guard <passed|refused> releases <n> runs <m>` and exits 0
when everything passed, 1 when a line failed and 2 when an input could not be read. A commit with no
other release at its level prints a note and exits 0. The guard reads git and writes nothing.

### The public contract

The package publishes every type of the schema, and a client built from one release meets a host of
another across a level move. Until public 1.0 freezes, which happens at the first client release
(a host, command line, desktop or mobile build published for people to install on the production
update channel or in a store's public release), the public contract may change with a level move.
A pre-release on the tester channel, such as the `host/v*` pre-releases of the macOS and Linux
hosts, and a build on a store's testing track (TestFlight, or a Google Play internal, closed or
open testing track) are not client releases and freeze nothing.

`kr-protocol-gen --public-contract` compares the commit's whole schema, every definition a root,
with the releases a client may have been built from, and reports what an earlier reader cannot read.
A definition that is new is not a difference. A member that is added is not one either when it is
optional and the earlier release's object carries `x-kalareach-read-only-metadata`, because that
object's reader drops a member it does not know. The object has to be an open plain object in both
schemas: `type` is `object`, there is no `additionalProperties`, and its keys are among `type`,
`properties`, `required`, `description`, `title` and the marker. Every use of it has to be one where
a narrower object only narrows the place (a property, an item, an additional or pattern property, an
`anyOf` or `allOf` branch, or a whole definition), because under a `oneOf`, a `not` or an `if` the
new member can widen it. The report reads both schemas whole for this, as the check of a level does
(see [A level is one surface](#a-level-is-one-surface)): the dialect, the form of every `$ref` and
the keywords that the check knows have to be as stated there, and the object's `required` is a list
of distinct texts, and its `description` and `title` are texts. Every other difference is reported:
a member or a variant added to a closed object, a member, a variant or a definition removed, and
any change.
`SessionSummary.root` is one: an earlier strict reader cannot read the summary of a command session.
No client was released, so no shim carries it. `InputWriteResult.provenance` and
`InputLeaseResult.provenance` are the same kind: a strict reader built from an earlier package cannot
read the answer to a write or an interrupt on a worker that sends it. The action has happened; only
its answer is unreadable. No 0.78 product reader decodes those two results, and no client was
released, so no shim carries them. The answer to a launch press, `ShellLaunchResult`, keeps its
earlier shape until a client release carries the member. A new section of the configuration
document is one too, though the check of a level passes it
([A level is one surface](#a-level-is-one-surface)): the report names what a validator built from an
earlier package would reject, and from the freeze it fails on it.

Until `crates/kr-protocol/retained/PUBLIC_FREEZE` exists, the references are the releases at the
commit's level, and the check reports and does not fail. That file,
`release=<tag>`, is made at the first client release. From then the references are that release and
every later one that shares a public major that is not retired with the commit, and a difference
fails the check. It fails at all times when it cannot read what it compares.

## Publishing the plugin SDK to the npm registry

Publishing to the npm registry happens at the same time that archives are published, and is
triggered by the same tag. The workflow `.github/workflows/package-npm.yml` is triggered by a tag of
the form `packages/v*`, the same as for the release, and so it will run alongside the release
workflow. It publishes the plugin SDK archive that the release workflow attached to the release,
rather than building a second one. Only the plugin SDK is published, as `@kalareach/plugin-sdk`; the
protocol package is not published to the npm registry. A consumer that pins the release URL, as
described below, still takes its archive from GitHub.

The `package-npm` workflow has two jobs, `check` and `publish`. The `check` job fetches the plugin
SDK archive and `SHA512SUMS` file from the release, and performs a number of checks. Because the
release workflow will be running at the same time, and the release may not be published yet, the job
will wait up to 50 minutes for the release to become available. The job requires the release to be
immutable. The checks confirm that the archive in the release matches the hash listed in
`SHA512SUMS`, and that it matches an archive created by `npm pack` from the same commit. When npm
does not already have the version, it also runs `npm publish --dry-run` on the archive to see what
npm would publish. Finally, it records the sha512 of the archive so that it can be checked again in
the `publish` job. The `publish` job runs only if the `check` job succeeds and npm does not already
have the version, and it waits until someone has approved the deployment. It downloads the release
again, and refuses any archive whose sha512 is not the recorded value. It then publishes the archive
to the npm registry, using `npm publish --provenance --access public` to attach provenance
information identifying the workflow and the commit from which it was published. It authenticates to
the npm registry using the workflow's own identity, via OpenID Connect, so this repository holds no
npm token.

It is possible to run the workflow on a branch to test the `check` job. In that case, it will not
use an archive from a release, but will use the `scripts/release-packages.sh` script to pack the
checked-out commit, and then run the same checks, with the dry run if npm does not already have the
version. A version npm does not have then reaches the `publish` job, which will fail, due to the
deployment policy on the environment it uses, but it will not run any of its steps, so will not
publish anything.

### The `npm-publish` environment

The `publish` job uses the `npm-publish` GitHub environment, so that a person has to approve the
deployment. The environment has a required reviewer, so that a deployment to it requires approval
from someone, and a deployment policy that only allows it to be used from tags of the form
`packages/v*`. It is separate from the `release-signing` environment used in the Windows release
workflow, which only allows the `main` branch and tags of the form `host/v*`, and which has access
to the signing identity used for signing Windows binaries. An npm publish does not need that signing
identity, and `release-signing` would refuse a `packages/v*` tag anyway, so the npm publish has an
environment of its own. The repository administrator owns `npm-publish` and its reviewers.

### Configuring the package as a trusted publisher

Publishing to the npm registry requires the package to have a trusted publisher configured for the
workflow. The package needs to already exist to add trusted publishers for it, which is why its
first version, `0.0.0`, was manually published by an owner of the `@kalareach` organisation. This
version is a placeholder containing only a manifest and a README, no code is included. Note that no
release is numbered `0.0.0`, and a release numbered `0.0.0` would fail the registry check, since npm
already has that version with another archive. To add a trusted publisher for the workflow, go to
the package's settings on npmjs.com and add a new trusted publisher, selecting GitHub Actions as the
provider and filling out the fields as follows:

| Field | Value |
| --- | --- |
| Organisation or user | `kalapowered` |
| Repository | `kalareach` |
| Workflow filename | `package-npm.yml` |
| Environment name | `npm-publish` |
| Allowed actions | `npm publish` |

The `npm stage publish` action will always be allowed, but the `npm dist-tag` action should not be
allowed, because the workflow does not run that command. Trusted publishing needs npm 11.5.1 or
later and Node 22.14.0 or later on a GitHub-hosted runner, and the workflow installs versions that
meet both. Unfortunately, the npm website does not check these details, and there is no way to edit
the trusted publisher, only to remove it and add it again. If any of the details are wrong, the
publish will fail with an authentication error, and the trusted publisher will need to be removed
and added again with the correct details. All of the details are case-sensitive, and the workflow
filename should be the filename only, including the extension.

### Configuring the package to disallow publishing with tokens

Once a trusted publisher has been configured and used to publish a version, the package can be
configured to disallow publishing with tokens. This can be done from the package settings on
npmjs.com, by changing the "Publishing access" option to "Require two-factor authentication and
disallow tokens", and selecting "Update Package Settings". This will prevent anyone from publishing
a version using a token, but will still allow someone to publish a version if they have two-factor
authentication enabled on their account. However, the trusted publisher will still be able to
publish versions, because it uses a short-lived token that is specific to the workflow. Any token
used for the first publish should be revoked.

### A version npm already has

npm accepts a version only once, and a tag names a commit as well as a version, so two releases
can carry the same version. The `check` job therefore asks npm whether it already has the version
before the run reaches manual approval, so that nobody approves a publish that then fails at its
last step, `npm publish`. It runs
`npm view @kalareach/plugin-sdk@<version> dist.integrity --json` for the version in the archive and
compares the returned value to the archive's own sha512 integrity. There are three outcomes:

- The version doesn't exist on npm. In this case, the process continues as described above (the run waits
  for manual approval in the `publish` job).
- The version exists on npm with the same integrity. That archive is already published, so the whole
  run is terminated with a notice and the `publish` job is skipped. Nobody is asked to approve
  anything.
- The version exists on npm with a different integrity. The `check` job fails and outputs both
  integrities in the message. This archive cannot be published under that version, so the release
  needs a version npm does not have.

A registry that cannot be reached or read also fails the `check` job. It is never taken to mean that
the version is absent.

### Approving a deployment to the npm registry

Once a tag of the form `packages/v*` has been pushed, the workflow will run. When the `check` job
passes and npm does not already have the version, the `publish` job waits, and GitHub asks the
environment's reviewer to approve it. A run waits at most 30 days for an approval. The reviewer:

1. Opens the run from the repository's Actions tab and confirms that `check` passed, which means the
   archive matches the release's sums and what `npm pack` makes.
2. Reads the tag, which names the version and the commit, and decides whether that version should go
   on the registry. npm accepts a version number once, so a published version cannot be published
   again with another archive; a version npm already has never reaches this step.
3. Chooses Review deployments, selects `npm-publish`, and chooses Approve and deploy. Choosing
   Reject ends the run with nothing published.
4. When the job finishes, runs `npm view @kalareach/plugin-sdk version` and checks that the package
   page shows the provenance for that version.

If, for some reason, the reviewer rejects the deployment, go back to the run's page and click
"Re-run" to ask the `publish` job for approval again. GitHub offers "Re-run" for 30 days after a run
starts, which is as long as a run waits for approval, so a run whose approval expired cannot be
re-run. In that case a new run can be started by hand, with the tag as its ref, using the command
line tool: `gh workflow run package-npm.yml --ref <tag>`.

Whether re-running the existing run or starting a new run, the action will run the version of the
workflow as it was at the tagged commit. This means if a problem occurred because the workflow was
incorrect, then a new tag is needed to fix it. If, however, the problem was with the package's
settings on npm (e.g. the trusted publisher field has a typo), then fix the problem and run
the action again.

## How a consumer pins a release

Each asset URL is the one the release notes list, and the one GitHub reports for that asset. It
takes this shape, with parts of the tag percent-encoded:

```
https://github.com/kalapowered/kalareach/releases/download/packages/v<version>+<commit>/<asset>
```

Ask for that URL in the dependent package's `package.json`:

```json
{
  "dependencies": {
    "@kalareach/protocol": "https://github.com/kalapowered/kalareach/releases/download/packages/v0.2.0+0123456789ab/kalareach-protocol-0.2.0+0123456789ab.tgz"
  }
}
```

Then install so the lockfile records the resolution:

```bash
pnpm install --no-frozen-lockfile
```

pnpm writes the URL and the archive's digest into the lockfile as
`resolution: {integrity: sha512-…, tarball: <the URL>}`. Every later `pnpm install
--frozen-lockfile` installs that resolution and nothing else: it refuses to change the lockfile, and
an archive it has to download is refused unless it hashes to the recorded integrity. An install
whose store already holds that archive does not download it again, which is why the integrity is
recorded rather than checked once at pin time. The URL says where, and the integrity says what.

Check the integrity the lockfile recorded against the release's `SHA512SUMS` before committing it.
The two must agree; when they do not, the lockfile was written against something other than the
release it names.

## Verifying an archive

From the directory holding the downloaded assets, with GNU `sha512sum` or with `shasum -a 512`:

```bash
grep -v '^#' SHA512SUMS | sha512sum -c -
```

The `grep` drops the header lines, which carry the `sha512-<base64>` integrity forms as comments;
some implementations report a comment line as improperly formatted rather than skipping it.

The protocol archive also names its origin from the inside:

```bash
tar -xzOf kalareach-protocol-<version>+<commit>.tgz package/provenance.json
```

`core_commit` there is the commit the archive was packed from. It is an unsigned statement the
archive makes about itself, so what it gives a consumer is a consistency check between the archive,
its file name and the commit that consumer pinned, not independent proof of where the archive came
from. The plugin SDK archive carries no such file; its commit is the one in the release tag and in
its own name.

## Reproducing a release

The archive layout is pnpm's: members in a fixed order under a fixed timestamp, with fixed
permissions and no machine identity. What is left is the environment, and the script narrows it: the
checkout takes the committed bytes with no line-ending conversion, and a pnpm setting the script
lists is refused rather than packed under when it is configured: `pack-gzip-level`, `pnpmfile` and
`global-pnpmfile` in any value, `ignore-scripts` and `skip-manifest-obfuscation` in any value but
`false`. The double pack inside one
run catches something that varies from moment to moment; it says nothing about another machine, which
is what the pinned Node and pnpm versions are for.

To reproduce a release, use a fresh checkout of its commit, the pnpm version in the root
`package.json`'s `packageManager` field, and the Node version the release workflow installs. Where
the digests differ, compare the two archives member by member before concluding anything about the
release: the record of what a release published is the `SHA512SUMS` attached to it, which is what a
consumer verifies against.

## The shell packages' update target

The managed shell packages are upstream releases with KalaReach's own patch sets, so a security
update to one of those upstream projects is a release of ours.

Each is triaged within one working day of the advisory, an advisory published from 2026-09-20 against a crate, repository or PCRE2 that the fish build compiles included, and an earlier advisory whose affected range includes what a package pins. A daily workflow reads the upstreams' advisories and fails when one has no row in the register; it
reads none for the three git repositories in fish's lock. The package it affects is rebuilt against
the fixed upstream release, requalified, and published within fourteen days of that release, or of
the advisory when that came later. A requalification runs the corpus under `tests/shells/`, and
which part runs where is set out in the register. No shell binary goes into a macOS or Linux release tree
before its contract suites pass on the bytes that were built, and no package is swapped into a session that is
already running: a session keeps the package identity it started with until it ends. Each target
of a macOS or Linux release tree runs the contract suites of the Zsh, Bash and Fish packages it
built before the tree is assembled; the core workflow runs the whole corpus on x86-64 Linux. A
Windows release tree carries the PowerShell package as plain files that `kr-release` holds to the
repository's, and no step of its workflow requalifies it. No macOS or Linux release tree carries the PowerShell package, and no Windows host release is published, so no published release carries it. No release workflow reads the core
workflow's result for the commit it builds.

A package whose fourteen days pass with no published release that carries a requalified build is flagged in the register, a row of
`docs/shell-integration/upstream.md` that no code reads, and the flag names the choices rather than
leaving a stale package as a silent default: keep the pinned package, which a session does when the
person selects nothing, run that
shell in `native_compat` without the managed empty-prompt Ctrl-D and fenced launch, or run a
different managed shell. `docs/shell-integration/upstream.md` is the register of the sources each
package tracks, the triage record and those choices.

## What a version bump requires

Both packages carry one version, and one tag publishes both.

Bump the version when the generated output changes in a way a consumer cannot take without changing
its own code. That includes a type or export that was removed or renamed, a field whose shape
changed, an optional field that became required, and a new variant in a closed union, which breaks
any consumer that handles the previous variants exhaustively. While the version is below `1.0.0`
that is a minor bump. A change that only adds an independent type keeps the version, and so does a
new method that the daemon serves, with parameter and result types of its own: its variant in
`Method` is the one new variant in a closed union that does not bump, because a client tells a host
that does not know the method from a grant that lacks the right (statement 1 of "A level is one
surface"). The commit in the tag and in each archive's name already tells two releases apart.

A new member of an existing type takes that bump too, an optional member included. The Rust types
refuse a member they do not know, those of a session's local path among them, so a build without
the member cannot read a frame that carries it. The exception is an object whose schema carries
`x-kalareach-read-only-metadata`: its reader drops a member it does not know, so an optional member
added to one changes nothing an earlier public reader can read, and the public-contract report
accepts it. A member of a type on a level's surface moves the level whatever its kind. The version is compiled into every host process,
which states it in its answer to a hello, and `kr attach` relies on this rule: it reads a worker's
screens only when the worker's version has the same minor number as its own below `1.0.0`, or the
same major number from `1.0.0`, and a patch number never decides. A member released without the
bump would let it attach to a worker whose frames it cannot read.

Counting exported names does not establish compatibility: the names can be identical while a union
or a field beneath them has changed. Read the diff of `packages/protocol/src/generated/protocol.ts`
and `packages/plugin-sdk/src/generated/plugin-sdk.ts`.

A bump is one commit that changes the `version` in `packages/protocol/package.json` and
`packages/plugin-sdk/package.json` together. A consumer then moves its URL, its lockfile integrity
and the commit it names in its own documentation, in one commit of its own.
