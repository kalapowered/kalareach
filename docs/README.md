# KalaReach documentation

These documents describe the code in this repository: the host, the clients, the protocol between
them and the rules each part keeps. Each one says what the code does, and where it stops.

## The documents

The protocol and the connection:

| Document | What it covers |
| --- | --- |
| [protocol/README.md](protocol/README.md) | The protocol reference: KR-CBOR-1, version negotiation, framing, envelopes, receipt states, relay leases, error codes, the method and authority table, the root integration, and the account, service-credential and push objects |
| [protocol/methods.md](protocol/methods.md) | Every method in the registry, generated from it, with its effect, its ingress, its summary and the section that describes it |
| [protocol/method-reference.md](protocol/method-reference.md) | What the calls that no other guide describes take, answer and refuse: host and environment reads, pins, session reads, attachments, interrupts, the agent calls, review, actions, events and history, and the managed service's methods |
| [protocol/glossary.md](protocol/glossary.md) | The terms the protocol relies on |
| [transport/README.md](transport/README.md) | How a client reaches a host: endpoint configuration and self-hosting, the connection handshake, streams, reconnection, actor envelopes, action windows and the remote dispatch lease |
| [pairing/README.md](pairing/README.md) | The short-code and direct QR pairing flows, their budgets, grants and owner confirmation |
| [crypto/README.md](crypto/README.md) | Purpose-separated keys, domain separation, encrypted objects and backup generations, envelopes, recovery and secret storage |

The host and what runs on it:

| Document | What it covers |
| --- | --- |
| [host/README.md](host/README.md) | The control daemon and the workers: directories, configuration, supervision, the terminal, input and size, action windows, journals, closure, recovery, grants and revocation, and the services the daemon hosts |
| [host/platforms.md](host/platforms.md) | Desktops, logout, reboot and sleep on each platform |
| [host/remove.md](host/remove.md) | Remove KalaReach from a computer: the commands that take out the host's entries, in order, and the folders and keys to remove by hand |
| [host/restore.md](host/restore.md) | What the host records so that a restore can start sessions again, and what it does not record |
| [terminal/README.md](terminal/README.md) | The terminal engine: the `kr-vt/1` profile, the sequence class table, the byte policy, the canonical grid, the query broker, snapshots and probes |
| [shell-integration/README.md](shell-integration/README.md) | The root-editor contract a managed shell package implements |
| [shell-integration/host.md](shell-integration/host.md) | The worker's side of that contract |
| [shell-integration/packages.md](shell-integration/packages.md) | What each managed shell package changes, and how it is built, identified and licensed |
| [shell-integration/qualification.md](shell-integration/qualification.md) | How the packages are qualified against the startup customisations people run |
| [shell-integration/upstream.md](shell-integration/upstream.md) | Each package's upstream source, its security triage and its update target |
| [transfer/README.md](transfer/README.md) | Uploads, verified downloads, attachments and drafts, filesystem authority and previews |
| [project/README.md](project/README.md) | Project repositories, authorised locations, workspaces, the restricted Git execution profile and change sets |
| [automation/README.md](automation/README.md) | Workflows: definitions, the grant a workflow acts under, causal budgets, admission limits and durability |
| [describe/README.md](describe/README.md) | Local session names and descriptions |
| [delivery/README.md](delivery/README.md) | Notification delivery: what is sent, rate limits, external destinations and privacy mode |
| [contact/README.md](contact/README.md) | Agent contact: the skill, its four tools, the question ledger and installing it |
| [voice/README.md](voice/README.md) | Voice on the host: what a call may read and send, the voice grant, and what is never authority |

Plugins:

| Document | What it covers |
| --- | --- |
| [plugins/README.md](plugins/README.md) | The package contract: the manifest, capabilities, effect classes, the document, the connector table, the component interface, limits and findings |
| [plugins/catalogue.md](plugins/catalogue.md) | Repositories and the catalogue: enrolment, synchronisation, payloads, activation, budgets, revocation and native bridges |
| [plugins/runtime.md](plugins/runtime.md) | Where a plugin component runs, what bounds it, its faults and its compiled-code cache, and the signed catalogue generation that ships with the host |
| [plugins/sdk.md](plugins/sdk.md) | Answering an application's approval from a declarative package |
| [bridges/claude-code/README.md](bridges/claude-code/README.md) | The Claude Code bridge |
| [bridges/gemini-cli/README.md](bridges/gemini-cli/README.md) | The Gemini CLI bridge |
| [bridges/qoder-cli/README.md](bridges/qoder-cli/README.md) | The Qoder CLI bridge |

The clients:

| Document | What it covers |
| --- | --- |
| [cli/README.md](cli/README.md) | The `kr` command line: commands, exit codes and the `--json` shapes |
| [client/README.md](client/README.md) | The shared native client library: failures, diagnostics, drafts, settings sync, pairing, managed services and recovery |
| [companion/README.md](companion/README.md) | The desktop companion application and its boundary |
| [client/mobile.md](client/mobile.md) | The companion application on a phone |
| [client/voice.md](client/voice.md) | The voice client's architecture |
| [voice/client.md](voice/client.md) | Voice on the client: capture, playback, the capture gate and the device-owner confirmation |
| [voice/media-stack-survey.md](voice/media-stack-survey.md) | The native media stack chosen for the voice client, and why |
| [voice/phone-checks.md](voice/phone-checks.md) | The steps a person takes to check a voice call on a phone: the provider choice screen, the lock screen, no network |

Conformance and performance:

| Document | What it covers |
| --- | --- |
| [conformance/README.md](conformance/README.md) | The conformance report: running it, how a test names the identifiers it proves, outcomes and verdicts, the result it writes and the application matrix |
| [performance/README.md](performance/README.md) | The reference host and the two configurations the performance targets are measured in, how each figure is taken and recorded, and where a release's figures come from |

Releases:

| Document | What it covers |
| --- | --- |
| [releases/packages.md](releases/packages.md) | How the generated protocol and plugin SDK packages are released and pinned, and the managed shell packages' update target |
| [releases/manifest.md](releases/manifest.md) | What a release tree and its signed manifest state, the record of what a release was qualified against, how a tree is built, signed and installed by a package manager, and how the macOS and Linux releases are published |
| [releases/macos-signing.md](releases/macos-signing.md) | How the macOS and Linux host is built, signed, notarised, sealed with the update channel's release keys and published, what each step checks and holds, and how its keys are replaced |
| [releases/windows-signing.md](releases/windows-signing.md) | How Windows executables and PowerShell packages are signed, and the identity behind the signatures |
| [releases/independent-builds.md](releases/independent-builds.md) | What an independently signed build of the companion app supplies for push (its own Firebase project, APNs key and gateway origin), and the scan that looks for official credentials in the repository, a release tree and an archive, with the forms it finds and does not find |
| [releases/platforms.md](releases/platforms.md) | The platforms and oldest releases a release runs on, where each executable is built, how each one's floor is read back, and the Linux distributions tested |
| [releases/evidence-gates.md](releases/evidence-gates.md) | The seven gates a release is made against, the evidence that closes each and the commands that produce it, and the pairing review exception |
| [releases/support-window.md](releases/support-window.md) | The public protocol majors a host negotiates and how long each is supported, the retained levels, and how a running session keeps working across an update |
| [releases/keys.md](releases/keys.md) | The signing keys of a release, the plugin catalogue, the relay service and each organisation: what each signs, where it is held and pinned, who rotates it and how it is recovered |
| [releases/app-store-privacy.md](releases/app-store-privacy.md) | The answers App Store Connect's privacy questions need for the iOS companion, tied to its privacy manifest, the required reason APIs its bundle uses and the packages that ship manifests |
| [releases/mobile-stores.md](releases/mobile-stores.md) | How the Android bundle for Google Play's testing tracks and the iOS build for TestFlight are built, signed and checked, where the signing material is read from, and how a build number is chosen |

The [repository README](../README.md) says how to build and test this repository, how it is
released and how a host recovers.

## Three repositories

KalaReach is built in three repositories. They are separate release and trust boundaries, not three
implementations of one protocol.

| Repository | What it holds | What it releases |
| --- | --- | --- |
| `kalareach`, this one | The host (the control daemon, the workers and `kr`), the shared protocol, transport and client library, the Tauri companion application for desktops and phones with the native code it keeps for each platform ([client/mobile.md](client/mobile.md)), the plugin runtime and SDK, `kr-hook`, the forwarder the agent bridges use, the managed shell packages (the terminal integrations), the contact skill and the conformance fixtures | Signed host and client releases, and the canonical protocol and plugin SDK releases. The generated `@kalareach/protocol` and `@kalareach/plugin-sdk` packages are released as immutable archives on GitHub releases, and `@kalareach/plugin-sdk` is published to the npm registry once a person approves the publication ([releases/packages.md](releases/packages.md)). The macOS and Linux host releases are built, signed, sealed and published as pre-releases of the tester channel by `release-tree.yml`, `scripts/sign-macos-release.sh` and `release-host.yml` ([releases/macos-signing.md](releases/macos-signing.md)). A `host/v*` tag pushed to the repository starts the workflow that builds the Windows host executables and PowerShell packages and, when the repository variable `WINDOWS_HOST_RELEASE` is `true`, signs them; its step that signs the manifest takes no key and ends the job with an error, so no Windows host release is published ([releases/windows-signing.md](releases/windows-signing.md), [releases/manifest.md](releases/manifest.md)). The companion application is built here too: `scripts/store-android.sh` and `scripts/store-ios.sh` make the Android bundle and the iOS build for Google Play's testing tracks and for TestFlight and upload nothing ([releases/mobile-stores.md](releases/mobile-stores.md)), and no script or workflow signs or publishes a desktop build. A pre-release of the tester channel and a build on a store's testing track are not client releases, so no signed client release exists yet; the first one, on the production update channel or in a store's public release, freezes public 1.0 ([the public contract](releases/packages.md#the-public-contract)) |
| `kalareach-web` | The website at [reach.kala.to](https://reach.kala.to) and its public documentation, the account console, the managed service APIs and the jobs the Cloudflare Worker runs (its scheduled and queue handlers), the Stripe billing integration, and the infrastructure configuration, the relay and discovery deployments among it | Deployments of the website and the service backend, and the operation of the infrastructure and the services: the setup, provisioning and deploy scripts, the relay and discovery installation scripts and the Worker's operations code (`workers/api/src/ops`) |
| `kalareach-plugins` | The plugin catalogue for first-party and community plugins (today only the first-party publisher `kalareach` exists): package sources, declarative manifests, fixtures, publisher records, revocations, and the pipeline that validates packages and builds and signs catalogue generations | Signed catalogue generations and the immutable plugin packages each one names, built by its pipeline; no production generation exists yet, since its keys are not made ([releases/keys.md](releases/keys.md)). The generation this repository ships with the host is copied, by digest, from the catalogue's signed development generation, and `bundled-plugins.lock` names the generation, its commit and its trust root |

The other two pin what they take from this one. The website service pins a `@kalareach/protocol`
release archive by URL and digest, and the catalogue pipeline pins `kr-plugin-sdk`, the validator a
host runs before it trusts a package, by Git revision in its lockfile.

No repository uses a Git submodule, holds a second copy of another repository's server, or depends
in production on a path in another repository's checkout. Every dependency between them is by
released archive digest or by Git revision, as is each dependency on the project's forks of WezTerm,
iroh and noq. The website's relay crate takes `kr-protocol`, `kr-cbor` and `kr-crypto` by revision, and
this repository takes its bundled plugin packages from a signed catalogue generation by digest, which
`bundled-plugins.lock` records. The catalogue's `scripts/with-local-core.sh` points one command's
fetch of the pinned revision at a local checkout; it changes neither the revision nor the lockfile.

## What KalaReach includes

KalaReach is a host that owns durable terminal sessions on a person's own computers, the clients
that reach them, and a set of optional services around them. This list says what the product
includes and where each part is described. Each document states what the code does and where it
stops, so a limit that a part has is written in that part's own document.

- **Durable sessions.** A worker process for each session owns the pseudo-terminal and the terminal
  state, and the control daemon can restart without ending a session: [host](host/README.md),
  [terminal](terminal/README.md) and [cli](cli/README.md).
- **Agent interfaces.** The official plugin packages for Codex, Claude Code, OpenCode, Gemini CLI, Kimi
  and Qoder CLI recognise those agents in a session where the worker finds running a file that one of their rules
  names (a build that a runtime starts, such as the npm `codex` and `gemini` or the PyPI `kimi-cli`,
  is found as the runtime, and a build kept under a versioned file name is recognised only by a rule
  that names that file; neither is recognised otherwise), a package of any publisher recognises
  another application the same way, and the broker in each worker holds each binding,
  the evidence for what it can do, and the approvals. Typed requests to submit or queue a prompt,
  steer or cancel a turn and answer an approval act only where a binding has evidence for them, so
  what an agent offers depends on its package and its build. A bundled agent always runs in its own
  terminal, as the agent draws it. Its command starts as typed unless all of the following criteria
  are met: its package declares a command integration, its installation holds the
  `command_integration.launch` grant that the owner confirms when installing it, and the package has
  been included in the session's list of command integrations. The host keeps that list, and a
  package can be added to it either with the command `kr plugin integration enable` or by directly
  modifying the configuration document. Note that neither of these methods gives a grant, and that
  each bundled package is seeded with an empty grant. A profile that names a list of its own
  replaces the host's. Of the
  bundled packages, Claude Code, Gemini CLI, Qoder CLI and Codex declare a command integration.
  OpenCode and Kimi do not. The Codex integration starts the Codex App Server as the session's
  backend and serves the terminal through a gateway, for a launch that types no option and whose
  first word, if it has one, is `resume` or `fork`. A launch that types an option anywhere, or a
  first word that is anything else, a prompt included, runs as typed. It applies only on macOS and
  Linux, and only to a Codex executable
  whose SHA-256 digest is a build that the signed index lists for that system and architecture. The
  bundled index lists one, Codex 0.155.1 on macOS with an arm64 processor. Any other Codex, the
  `codex` script that npm installs included, runs as typed in its own terminal. On macOS and
  Linux, a program started another way is adopted as a
  native terminal, with no gateway afterwards, only where the session's own shell started it, it
  holds the terminal and a package recognises the file it runs. Where two packages recognise a
  program equally well, as the two OpenCode packages do for `opencode`, the worker adopts it bound
  to neither, and its announcement names both.
  The Claude Code and Gemini CLI
  bridges are applied only where a signed index names a qualified build of the agent's executable,
  and no index names a build of either yet. The host applies no bridge to an executable that is a script, and the
  `gemini` that npm installs is one, so a signed index cannot make the Gemini CLI bridge apply to that
  distribution. Where a bridge applies, Claude Code's approvals are answered over its bridge channel and
  Gemini CLI's hooks reach the worker. The Qoder CLI package reports an agent's hooks to the worker,
  with no bridge, in a session its command integration launched. No bundled package declares an
  attachment path. An uploaded file is bound for the manual terminal workflow: the host gives its
  path, the person gives that path to the agent, and nothing is inserted into the agent's composer.
  An approval is only ever created from the agent's own protocol: [the
  broker](host/README.md#the-broker), [the bridges](bridges/claude-code/README.md) and
  [plugins](plugins/README.md).
- **Attaching from elsewhere.** `kr attach` in an ordinary terminal, and the companion application
  on Linux, macOS, Windows, iOS and Android: [cli](cli/README.md), [companion](companion/README.md)
  and [mobile](client/mobile.md).
- **Diff review.** Projects, workspaces and immutable change sets, with the diffs between versions
  and a review state bound to an exact version: [project](project/README.md) and
  [host](host/README.md#attention-review-and-what-changed-since-a-visit).
- **Voice.** A coordinator on the host decides what a call may read and send, under a voice grant
  that a device holds apart from its ordinary grant, with an unlocked-screen confirmation for the
  actions that need one: [voice](voice/README.md) and [client voice](client/voice.md). The daemon
  attaches the managed voice broker when its configuration document names one, and starts no call
  otherwise.
- **Encrypted push.** The host composes each notification, and a preview travels sealed to the
  receiving device's own preview key, so a service that carries it cannot read it:
  [delivery](delivery/README.md). On phones the receivers open a sealed preview in one Rust
  function. A generic alert is shown if the preview cannot be opened, if the host is unknown, or for
  anything a session itself said, which the seal never holds: [mobile](client/mobile.md).
- **Attention.** One inbox for every session and workflow of an environment, with escalation rules,
  quiet hours and review state, and a view of what changed since an actor's last visit, which no
  shipped client reads yet. The view is the host's own record of changes. The host will also
  respond to requests for a summary of what has changed since the last visit, written by its own
  local model and kept apart from the changes themselves, although no shipped client currently asks
  for these:
  [host](host/README.md#attention-review-and-what-changed-since-a-visit) and
  [descriptions](describe/README.md).
- **Sharing and control.** Grants scoped to environments and sessions, and a narrower grant that a
  holder can delegate. `kr share invite` offers one session to a paired device for a bounded period
  of time. The owner is shown the role and rights that will be offered before the invitation exists,
  except under `--yes --json` for an invitation that carries no consequence and no live screen,
  which prints a document after it creates the invitation, naming the role and, when the host's
  reply to the creation arrives, the actions. A phone accepts the invitation, in the Offers view of
  the companion application. There is no accept command in `kr share`, and the desktop companion
  does not have an Offers view. `kr share transfer` hands control of a session to another device
  once an owner device has confirmed the plan the host describes. A revocation completes through a
  barrier per worker. To take control of typing, a controller must explicitly take an input lease:
  [grants](host/README.md#grants-sharing-and-revocation),
  [pairing](pairing/README.md), [who may type](host/README.md#who-may-type) and
  [cli](cli/README.md).
- **Automation.** Versioned workflows that react to verified events, under causal budgets and a
  declared grant: [automation](automation/README.md).
- **Sync, recovery and backup.** Encrypted settings sync and the recovery kit are inside the shared
  client library. Once the owner has run `kr backup setup` on a host, the host encrypts one backup
  of its closed sessions and its configuration, at most once a day, and uploads it to the storage
  service. The owner can run `kr backup restore` to open a backup with the recovery kit and write it
  out as files in a folder, without bringing back keys, grants or devices. Setup needs a chosen
  storage service and a signed-in account, and it makes nothing on native Windows:
  [client](client/README.md), [cli](cli/README.md),
  [the backup service](host/README.md#the-backup-service) and [crypto](crypto/README.md).
- **The plugin catalogue.** A signed catalogue of adapter packages that can be searched offline.
  Each release in the catalogue states which range of SDKs it is compatible with and which
  executable builds it was qualified against. Free and commercial vendors can run a repository that
  an owner device confirms with `kr plugin repo add`. The catalogue takes no payment and checks no
  entitlement; a vendor can charge for its own service or support. If a host is enrolled
  in an organisation and the applied policy states that only a list of adapters can be used on that
  host, then only those adapters can be used: [catalogue](plugins/catalogue.md) and
  [organisation policy](host/README.md#organisation-policy).
- **Teams.** Signed leases of membership and the signed chain for the organisation's policy, which a
  host verifies without contacting the service
  ([account authority objects](protocol/README.md#account-authority-objects)). The owner enrols a
  host in an organisation with `kr organisation enrol`, which pins the keys that sign the
  organisation's policy, and applies a policy the organisation signed with `kr organisation policy`.
  The host applies that policy's adapter allowlist, and the owner can make the host exclusively
  organisation-managed ([host](host/README.md#organisation-policy)). The roles, single sign-on and
  SCIM that issue the leases and the chain run in the website's account system.
- **External notification destinations.** Webhook, Slack, Discord, Telegram and email destinations,
  each with its own recipient and content policy, and a stored credential for the four that need
  one: [delivery](delivery/README.md#external-destinations).
- **Environments and diagnostics.** WSL, container, SSH and paired environments can be enrolled by
  the owner with `kr bridge`, which can name the attached terminal as an environment's clipboard
  destination. `kr doctor` reports diagnostics and writes a support bundle that carries content only
  when the person passes `--include-content` and approves its preview. `kr export` writes a closed
  session's retained output to a file as a JSON document or an asciicast recording:
  [host](host/README.md#wsl-and-containers) and [cli](cli/README.md).

## What is open source, and what is a service

This repository holds the host and every client, and it is open source under the BSD 3-Clause
License; the managed shell packages under `shells/` carry their shells' own licences. It works
without a KalaReach account: without one, a host creates sessions, pairs devices by direct QR or by
short code, runs plugins and workflows, and asks and answers questions.

Managed services are resources a client reaches over HTTPS at a service origin, through
authenticated service APIs. The clients for them are in `crates/kr-client/src/services` (account
sign-in, relay leases, the authority feed, the encrypted mailbox, settings sync and the voice
broker) and, for push delivery, in `crates/kr-controller/src/push`. Every method of the `Services`
group is proven by one signed service credential, and a request for something an account owns also
carries an account token. The service decides what to supply from those.

The boundary is documented on this side so another implementation can serve it:

- [The service credential](protocol/README.md#the-service-credential): what a service request's
  signature covers and how a service checks it;
- [The two representations](protocol/README.md#the-two-representations): JSON as the managed HTTP
  representation;
- [the `Services` methods](protocol/methods.md#services) and their authority entries, and the
  vectors under `fixtures/service/` and `fixtures/push/` that both languages are tested against;
- [Relay leases and receipts](protocol/README.md#relay-leases-and-receipts) and [Push
  objects](protocol/README.md#push-objects);
- [the client library's managed services](client/README.md), and the relay and discovery fields a
  host points at a deployment of its own ([transport/README.md](transport/README.md)).

### The commercial model

The commercial model is the managed services, and nothing that runs on a person's own computer is
sold. The hosted service sells relay bandwidth beyond a free allowance, encrypted storage, and
metered voice and reasoning. It authenticates each request and enforces payment, reservations and
limits before it supplies the resource. Basic managed push stays free within its abuse limits. The
clients carry no payment check of their own: each managed service sits behind a replaceable client
in `kr-client`, a client with none configured still has every local capability, and what a client
shows about entitlement explains availability and protects nothing. A fork can run a service of its
own with its own credentials, and it cannot obtain KalaReach's provider keys.

## Where work runs

A session, the agents inside it, its repositories and workspaces, its transfers and its automation
all run on a host: in the environment the host runs in, or in one its owner enrolled with
`environment.enrol`, which records a WSL, container, SSH or paired environment. KalaReach has no
hosted environment to run work in. The managed services relay, store and deliver encrypted data and
broker calls to a provider; none of them runs a session.

## What KalaReach does not do

There is no public browser terminal. The website serves pages, the account screens and the service
API, and none of its pages opens or shows a session. A session is shown by `kr attach` in an
ordinary terminal, or in the companion application, whose bundled interface reaches a host through
the native client library and only through the commands its native side names
([companion/README.md](companion/README.md)).

KalaReach does not adopt a terminal it did not start. Every session is a new pseudo-terminal its
worker created, with a new root shell, made by a create request from `kr new`, the companion
application or a paired device. A shell or terminal window already running elsewhere is
never taken over.

## How the repositories are kept

None of the three repositories holds an instruction file for a coding assistant. `AGENTS.md`,
`CLAUDE.md`, `GEMINI.md` and their lower-case and suffixed forms, and the configuration files and
directories of the common assistants, are ignored at any depth by the first section of each
repository's `.gitignore`, and no commit in any of the three has tracked one. Product files that
look similar, such as the installable `skills/kalareach-contact/SKILL.md`, are tracked.

Text in this repository describes the product and the change, and a commit message is one line with
no body and no trailer. `scripts/check-clean-checkout.sh` refuses a tracked file that names a task
or a decision identifier, a numbered review or another record kept outside the repository, a commit
message longer than one line and a broken relative link. It also creates each assistant instruction
name in its clone and refuses a `.gitignore` for which `git check-ignore` does not name one ignored,
and the `release-checks` workflow runs it on every change. The website's `pnpm records:check` refuses
coding-assistant instruction files, local work records and key material by path, and three
credential shapes by content, in the commits it is about to send, the packages it publishes and the
deployment bundle, and makes the same proof of its `.gitignore` in a repository of its own. The
catalogue's `scripts/check-local-names.sh` makes that proof for the catalogue repository.

Core and the catalogue check their locks against the RustSec advisory database on every push to
main and every pull request, and the `advisories` workflow in each repeats the check daily on main.
A finding fails the run.

The check does not cover a crate that the lock takes from Git, because `cargo audit` matches an
advisory only to a crate from the advisory's own source, which is crates.io unless the advisory
names another. Core's lock takes these crates from Git:

- from the project's WezTerm fork: `filedescriptor`, `termwiz`, `vtparse`, `wezterm-bidi`,
  `wezterm-blob-leases`, `wezterm-cell`, `wezterm-char-props`, `wezterm-color-types`,
  `wezterm-dynamic`, `wezterm-dynamic-derive`, `wezterm-escape-parser`, `wezterm-input-types`,
  `wezterm-surface`, `wezterm-term`
- from the `no_std` branch of the `wez/finl_unicode` repository, which the WezTerm crates take:
  `finl_unicode`
- from the upstream noq repository, in place of the registry crate through `[patch.crates-io]` in
  the root `Cargo.toml`: `noq-udp`
- from the project's noq fork, in place of the registry crates through the same table: `noq`,
  `noq-proto`
- from the project's simple-dns fork, in place of the registry crate through the same table:
  `simple-dns`
- from the project's iroh fork, in place of the registry crates through the same table: `iroh`,
  `iroh-base`, `iroh-dns`, `iroh-relay`

An advisory filed against a crate's crates.io release does not reach its Git copy. No workflow or
script in this repository reads advisories against the upstream repositories of these crates; that
watch is kept outside it.

The `patched_crates` test in `tests/conformance` holds the lock to the manifest and to this list.
It fails when the lock records a `[patch.crates-io]` entry as unused (cargo then takes the registry
crate, warns and writes a `[[patch.unused]]` table, and the test names the entry), when the lock
holds a second package of a patched crate or takes it from a source other than its entry's, and
when the list above differs from the packages that the lock takes from Git.

There is no second specification hierarchy. The protocol reference, its generated method index and
glossary, and the generated schemas and vectors live beside the code they describe, in
`docs/protocol/`, `packages/protocol/` and `fixtures/`, and each part's reference lives under
`docs/` beside its crate. No repository holds a plan, a requirements register or a decision log.

Setup, build and test work from a clean checkout. `scripts/check-clean-checkout.sh` clones one
commit into an empty directory, gives the run a home directory, Cargo home, pnpm store and temporary
directory of its own, and runs the lists in the README's "Build and test" section, so nothing a
machine has collected can stand in for what the repository provides. The website's README lists its
commands from `pnpm install --frozen-lockfile`, and the catalogue's lists its own from its pinned
toolchain. Deploying the website needs the operator's credentials, which `pnpm setup:check` names
and which are never in a repository.

Each part that has a wire format, a stored format or a package contract keeps the fixtures that test
it with its code, and generates them: `kr-protocol-gen`, `kr-crypto-vectors`, `kr-pairing-vectors`,
`kr-plugin-sdk-gen`, `kr-term-fixtures`, `kr-shell-fixtures` and the TypeScript generators each
write theirs, and each has a `--check` mode that the README's list runs. A change to one of those
contracts is committed with its regenerated outputs and with every consumer in the repository, so
the check fails when one is left behind. The other two repositories take released packages, vectors
and revisions, pinned by lockfile.

Internal interfaces change in one commit with every caller in the repository, and the old form is
deleted. The code keeps no deprecated alias and no versioned copy of an interface that all its
callers have left. Compatibility is kept at the boundaries where something outside the commit still
runs or exists. A worker outlives an upgrade of the control daemon
([host/updates.md](host/updates.md)). A worker's journal that an earlier build wrote is brought
forward when it is opened, or refused: it migrates through a ladder with a stated window and an
explicit importer for what is older ([Migrations](host/README.md#migrations)). A host and a client
of different versions negotiate a protocol version ([Version
negotiation](protocol/README.md#version-negotiation)). A plugin package is built for an SDK and
component interface range ([plugins/README.md](plugins/README.md)).
