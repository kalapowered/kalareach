# KalaReach plugin reference

A plugin is an installable package. An adapter is that package actively bound to a running
application. This describes what a package contains, what it may ask for, what it can and cannot
express, and how a host checks it before trusting any of it.

Three pieces make it up:

- `crates/kr-plugin-sdk` holds the manifest types, the WIT package, the effect table, the
  catalogue index and the package validator.
- `packages/plugin-sdk` is the generated TypeScript package: the same types, the package contract
  as data, the published WIT file and a schema-checking loader.
- `fixtures/plugins/` holds the packages both languages are tested against, including one of each
  defect the validator is meant to catch.

Rust is canonical. The JSON Schema comes from the Rust types, the TypeScript types come from the
schema, and the WIT file is copied from the crate. Each step has a check mode, so a change on one
side that is not carried to the other fails the build.

## One contract for every application

Support for an application is a package, and a package meets one contract whoever wrote it. The packages that ship with KalaReach, a vendor's and a person's own are validated, published, granted and bound the same way, and installed the same way but for the seeded installation of the bundled packages, described below. Core supplies the transport, process and terminal primitives, the authority checks and the standard interface components. A package's match rules make a host recognise an application, and its manifest, connector table and actions say what a binding to it may observe and do.

What holds for every package, the first-party ones included:

- One validator reads a package. It is `kr-plugin-sdk`, which `kr-plugin-sandbox` runs offline, which a host runs before it trusts a package, and which the catalogue pipeline in the plugins repository runs, built from the core revision that repository pins, before it signs a generation.
- A package reaches a host as an entry of a repository's signed catalogue generation, which the same client checks under the same metadata and delegation rules ([Repositories and the catalogue](catalogue.md)). The official repository is an enrolment like any other, except for the one exception the seed makes to the rule that one root holds a publisher's name (the next section): the host enrols it with the default capability ceiling and no full offline mirror. Only the generation compiled into the host arrives differently, as the next section says.
- What a package may do is what its manifest requests, held to its repository's ceiling and granted by the owner. A bundled package is installed enabled with an empty grant, and every capability past the repository's default ceiling stays permission-required, as it does for any package ([Capability ceiling and installation grants](runtime.md#capability-ceiling-and-installation-grants)).
- A host recognises an application only through the match rules of the packages it admits ([Match rules](#match-rules)). The plugin runtime's sources name no application. A test of that crate holds it by reading the crate's own sources, comments included, for twelve spellings of ten applications as whole words (Codex, Claude Code, OpenCode, Gemini CLI, Kimi, Qoder, Amp, Aider, Cursor and Copilot, a two-word name with or without its space); it says nothing of the rest of core, which the table below lists.

The controller has a single embedded signed catalog generation. If built with the `tester-trust` feature, this is the [tester catalog](runtime.md#the-tester-catalogue), which includes only the Claude Code and Codex CLI plugins. Otherwise it’s the development catalog with nine packages.

If built for release, the daemon attempts to seed the catalog on every launch. The tester release build trusts the tester root, so it will seed both plugins on a new host. The regular release build doesn’t trust the development root and doesn’t have any production root key identifiers, so it won’t seed anything.

If built with debug assertions, the daemon trusts the development root. In this case, regardless of which bundle is used, the daemon only attempts to seed the catalog if it is launched with the `--seed` option ([Seeding](runtime.md#seeding)).

The generation compiled into the host differs from a repository's in how it arrives and not in what its packages may do. If the daemon does seed a new catalog, it does not require owner confirmation for seeding. It enrols the official repository against a root that the build trusts by key identifiers it commits, activates the generation once with expiry waived, installs each bundled package enabled with an empty grant (so the one ordinary rule it skips is that every capability past the ceiling be granted before an install, because the seed grants nothing), and serves the bundle's payloads from its own bytes. The repository it enrols is never refused a publisher's name that the root of another repository holds, so a shipped publisher's name is the build's whichever repository was enrolled first; a build that seeds nothing holds the official repository to that rule like any other ([Enrolment comes first](catalogue.md#enrolment-comes-first)).

Core is not free of application names. These are the places in its product code that carry them; its tests and fixtures name applications too (`fixtures/bridges/`, which holds the bridges' registration files and the Qoder CLI launch elements the plugins repository pins the official packages to, `fixtures/plugins/released/kalareach/`, and the Codex stand-in), and a running host reads none of that.

| Where | Which applications | What it does |
| --- | --- | --- |
| The `kr-hook` forwarder | Any application (the Channels server: Claude Code) | Accepts a hook invocation named for any application whose name is a word of lower-case letters, digits and hyphens that does not begin with a hyphen, other than `launch`, which is the forwarder's own subcommand, and `relay`, which it refuses, and for Claude Code also the Channels server. Turns each hook event into an observation (a thread started, ended or continued, a tool finished or failed, a notification or a turn ended) by the hook events its launch's package declares in its connector table (see [Hook events](#hook-events)), or by Claude Code's where the package declares none; under Claude Code's a start from the source `compact` continues a thread. Gemini CLI's registration names a session starting, a session ending and a notification, and the forwarder is started for no other event of it. For Claude Code it is also the Channels server itself, passing only the notifications it names and a verdict of `allow` or `deny` only for a request it relayed. In the report of a finished call of the contact skill's `ask_user` tool (Claude Code and Qoder CLI) it also names the request that call asked, so that the worker learns which thread the question was asked in. The host and the worker admit it for a package that installs a native bridge only for the application name the recipe's own pinned registration files start it for, whatever the package's publisher and name, and for a package with no native bridge, whose launch registers the hook, only when the package's plugin name is that application's, under any publisher |
| Native bridge recipes | Claude Code, Gemini CLI | Names the registration files a recipe may install and their shapes, the forwarder command form and, for Claude Code, the one setting it may add. It names an application directory for Claude Code (`.claude` in the account's home) and for Gemini CLI (`.gemini`), so a recipe for any other application is refused before anything is written (the name its forwarder reports is the one the recipe's pinned registration files start it for, and the host refuses a registration for an invocation the forwarder does not accept); a Gemini CLI recipe has to take its install record out last, which the host does only when nothing else is left in the extension's directory; the host applies and removes a recipe on macOS and Linux only |
| `kr skill` and `agent_tools.install` | Codex, Claude Code, OpenCode, Gemini CLI, Kimi Code CLI, Qoder CLI | Knows where each agent keeps its skills and where its tool server is registered, from a closed list of six |
| Command integrations | Gemini CLI | Lets a release that declares no launch variables, and whose `sdk_range` is written in release versions only and admits an SDK version before launch variables arrived, set `GEMINI_CLI_NO_RELAUNCH` to `true` without declaring it; every other variable is one the package declares in its connector table, under the rules of [Command integration](#command-integration) |
| The bundled generation | Claude Code and Codex CLI (tester) or the nine development packages | Embeds a signed generation of the official repository as files compiled into the host, so that a host with no network can recognise an application once it seeds. The packages are data, held to the same ceiling as any repository's |
| The host's own metrics | The eight connectors in the development catalogue | Counts adapter failures under a closed list of eight names, matched on the `kalareach/` publisher prefix; the failure of any other package, a vendor's package for the same application included, is not counted |

Apart from the bundled generation, which the next sentence takes up, no row is read when a host matches a program to a package or grants a capability to one, and none of them decides which applications a host recognises or which package it binds to one. The bundled generation gives a host its seed and the bytes of the payloads it carries, and no more: a host that seeds installs its packages enabled, and then admits and matches them as it does the packages of any repository. No list in core's code stops a host from recognising an application: a package for it from a repository the host trusts is matched once it is installed, enabled and admitted on this host, within the limits of [Match rules](#match-rules), and the organisation's adapter allowlist, where an applied policy states one, is the administrator's and names packages, not applications. The first four rows do decide what a package can do without a core release: a command integration can set only a variable its package declares under the rules the package contract publishes, or `GEMINI_CLI_NO_RELAUNCH=true` for a release that the row above lets set it undeclared, a native bridge can be applied for Claude Code and Gemini CLI only, the forwarder accepts a hook for any application word, a native bridge's registration can name only an invocation the forwarder accepts, and a package with no native bridge is admitted only under its own plugin name; what a hook event can report is one of six things, which no package changes, while the names and members of an application's hook input that stand for those six are the package's own declaration (see [Hook events](#hook-events)), and the contact skill and tool server cover the six agents in the third. The Claude Code recipe needs a qualified build of Claude Code's executable in the signed index to give it a version, and neither bundled index names one, so the recipe is refused for want of a version until one does. Of the nine packages in the development catalogue, Kimi CLI, Kimi Code CLI, OpenCode and OpenCode attach are a manifest, a presentation document and a connector table, with no bridge and no forwarder. Codex is the same and adds a command integration that declares a backend, with no bridge and no forwarder. Qoder CLI adds a command integration and uses the forwarder. Claude Code adds a command integration and a native bridge. Gemini CLI adds a command integration and a native bridge. This host applies the bridge, as it does for Claude Code's, once the signed index names a qualified build of the executable, and cannot for the npm distribution of Gemini CLI, whose `gemini` is a script: the host reads no identity of a script and refuses the recipe whatever an index names. The integration needs no qualified build, and where the first `gemini` is a script an invocation runs as typed. The ninth, `example-declarative`, is a manifest and a presentation document that recognise an example agent and have no connector table, no bridge and no forwarder. Each package also carries a README and fixtures.

## What a package is

A directory:

| File | Required | What it is |
| --- | --- | --- |
| `plugin.json` | yes | The manifest: identity, match rules, payloads, capabilities and actions |
| `presentation.json` | yes | The document nodes and controls the package contributes |
| `connector.json` | no | The declarative native-proxy table |
| `component.wasm` | no | The Wasm component |
| anything else | no | Assets, native bridge files, skill packages and fixtures |

Every file except `plugin.json` is declared in `plugin.json` by path, SHA-256 digest and exact
length. A file on disk that the manifest does not declare is a finding. A declared file that is
absent, the wrong length or the wrong digest is a finding. The manifest is the one file that does
not declare itself: its digest and its length live in the catalogue index entry that points at it,
which is what lets a host pin one hash and get the whole package.

Most packages ship no Wasm. Match rules, a document and declarative controls are a complete
package, and that is the point: a vendor can add detection, semantic events and commands, in the
action forms this host carries, as far as a connector's table spells what they send ([Implementations](#implementations)), without a core or companion-app
release.

Check a package with the offline validator:

```bash
cargo run -p kr-plugin-sdk --bin kr-plugin-sandbox -- path/to/package
cargo run -p kr-plugin-sdk --bin kr-plugin-sandbox -- path/to/package --json
```

It reads the directory and executes nothing in it: no script, no installation step and no Wasm. It
exits 0 when the package is valid and 1 when it is not, and prints every finding rather than
stopping at the first.

## The manifest

`plugin.json` carries:

- **Identity.** `publisher_id` and `plugin_name`, both immutable for the package's life, plus an
  exact `version`. The wire identifier is the two joined with a slash.
- **Ranges.** `sdk_range` and `wit_range` say which SDK and component interface the package was
  written against. A range that admits every version is rejected, because it claims the package
  works on releases nobody tested it on.
- **Source.** The repository and revision the release was built from. A reviewed catalogue entry
  pins the publisher, the source revision and the package digest. Hosts install that release; they
  never run a vendor repository's current branch.
- **Match rules.** What the package recognises, by executable and distribution.
- **Platforms.** Operating systems and architectures.
- **Payloads.** Every byte, by role, path, digest and length.
- **Capabilities.** What the package asks to be permitted, each with the reason a person reads in
  the installation grant.
- **Actions.** Everything a control may invoke, each with its effect class and parameter schema.
- **Attachments, native bridge and command integration.** Optional, and each needs its matching
  capability. A manifest with a command integration states `"sdk_range": ">=0.1.2, <0.2.0"`,
  because a host on an earlier contract cannot read the member and refuses the package; one that
  uses the forwarder's placeholder states `">=0.1.3, <0.2.0"`.

### Paths

A package path is relative, uses `/` on every platform, and must mean one unambiguous file on
Linux, macOS and Windows. The alphabet is ASCII letters, digits, `.`, `-` and `_`. A path is at most
512 bytes and 8 segments; a segment is at most 128 bytes.

The alphabet is restricted rather than filtered, because the ways two Unicode names become one file
differ per platform and per volume. A default macOS volume stores a precomposed and a decomposed
spelling of the same accented word as one file. Windows resolves `COM1`, `COM1.txt` and the
superscript form `COM` + U+00B9 to the same device. Invisible characters make two names render
identically. A rule that enumerates those cases is a rule that will be incomplete; none of them can
happen inside this alphabet, and package paths are internal file names rather than anything a person
reads.

Also rejected: `..` and `.` segments, segments made only of dots, absolute and drive-prefixed paths,
backslashes, empty segments, trailing dots, and Windows device names with or without an extension.

Two paths that fold to the same name are a collision, and so is one path that needs a directory
where another needs a file, such as `Assets` beside `assets/icon.svg`. macOS and Windows cannot hold
both, and the package contract does not decide which one wins.

### Match rules

A rule names an executable file stem, optionally some whole path segments its directory must end
with, and optionally the distribution the application came from: an npm package, a PyPI project, a
Homebrew formula, a crate, a Go module, a Debian package, a macOS bundle identifier, a Windows
package identifier or a container image.

There is no regular expression and no glob. The host evaluates these rules against every candidate
executable on the machine, so the grammar is fixed-cost by construction.

A rule recognises a program in either of two ways: by its executable (the file stem and, where the
rule names them, the path segments the program's directory ends with) or by the distribution the
host established for it. A program established as the rule's distribution is recognised whatever its
file name and location. A program recognised by its executable alone is recognised as a guess, and a
distribution the host observed that differs from the rule's lowers an executable match to a guess
without dropping it.

The worker reads a rule against the file the kernel names for a process that the session's root
shell started itself, and it establishes no distribution for it. A program that a runtime starts
(a script, such as the npm `gemini`, a launcher that starts the program as its child, such as the
npm `codex`, or a wheel, such as the PyPI `kimi-cli`) is found as the runtime, so a rule that names
the program does not recognise it, and a vendor can add detection of such a program only with a rule
on the runtime's name. The kernel names the file itself, after any link, and a rule compares that
file's whole name, so a program that an installer keeps under a name that carries its version
(Claude Code's `~/.local/share/claude/versions/<version>`, Qoder CLI's `qodercli-<version>`) is
recognised only by a rule that names that file. The Claude Code package names none, and the Qoder
CLI package names the file of one release alone. A Windows host adopts nothing, so there a package
binds only where its command integration launched the program.

A rule states its own confidence. An `exact` rule identifies the application by something that
cannot be coincidence, such as a bundle identifier. An `inferred` rule is a reasonable guess from a
name on disk, and it is presented as a guess. Neither overrides a selection the user made.

A rule is exact only for a program whose distribution the host has established as the one the rule
names. A host that has established none, as the worker has not for a program it finds running,
reads every rule as `inferred`, whatever the rule declares: a name on disk says nothing about which
product is installed. No host path establishes a distribution, so a rule reads as `inferred` wherever it is
evaluated, and the distribution member and the `exact` level are for a host that can. Where several packages recognise a program equally well, a package that covers the version of the
program, by the range of its rule and the range its connector table is qualified for read against the
version its own signed builds name for the program, outranks one that says nothing about it, and that
outranks one that refuses it, when one publisher published all the packages through one repository;
then a rule that also names the installation location, by the path segments the program's directory
ends with, outranks one that names only the executable, when one publisher published all the packages
left through one repository. Two products of one publisher that share a command name are told apart this way, while
both packages are admitted. Packages of different publishers, or of one publisher's name from
different repositories, and packages of one publisher whose rules name no location, that recognise
a program equally well are a conflict, and neither is bound. The worker still records such a program it finds running as a
native terminal instance, and its announcement names the packages that tie with what each makes of
the version.

### Command integration

`command_integration` states what the package's command integration does when a person runs the
agent in a KalaReach session with the integration on: the command it applies to, the flags it adds
and the environment variables it sets. A package that has none leaves the member out, so a manifest
written before the member existed reads and hashes as it did.

```json
"command_integration": {
  "command": "gemini",
  "flags": [],
  "variables": [{ "name": "GEMINI_CLI_NO_RELAUNCH", "value": "true" }],
  "grant_statement": "Keeps the session in the launched process, so its hooks select the thread."
}
```

- `command` is a bare name of 1 to 64 bytes: letters, digits, `.`, `_`, `+` and `-`, not starting
  with `-` or `.`. It is the executable name of one of the package's own match rules, and where
  that rule names directories, the host applies the integration only to a command the shell found
  in them.
- One command resolves to one connector. Where two admitted packages whose installation holds
  `command_integration.launch` declare an integration for one command, by the name the platform
  looks it up by, the worker holds neither and refuses each with that reason before it reads any
  match rule; the location ranking in [Match rules](#match-rules) tells apart two packages that
  recognise one program, not two integrations of one command.
- `flags` are whole argument elements in the order they are added: at most 16, each 1 to 4096
  bytes, never `--`, and never a control, zero-width or bidirectional character. The host adds them
  as one run, in front of the first `--` a person typed, at the end of the command where there is
  none, or not at all where the person typed them.
- `variables` are exact name and value pairs. Each is one the package declares in the `launch_variables` member of its connector table, under the rules the package contract publishes as `command_integration.launch_variable_rules`, or it is `GEMINI_CLI_NO_RELAUNCH=true`, which keeps Gemini CLI's session in the process that was launched and which a release that declares no `launch_variables`, and whose `sdk_range` is written in release versions only and admits an SDK version before that member arrived, may set without declaring it (`command_integration.permitted_variables`). A declared value is `1` or `0`, except that a declared entry may repeat a pair of `permitted_variables` exactly. A declared name is two or more non-empty words of upper-case ASCII letters and digits joined by `_`, at most 64 bytes, whose first word begins with a letter and is the upper-case first word of the package's plugin name (the part of the name before its first `-` or `.`); a package whose plugin name begins with a digit cannot declare one. The published floor refuses a name whose first word is one of its first words, and a name with any word that is one of its words. The floor is defence in depth, not a statement of what a variable does; it also refuses real switches, since `CONFIG`, `DIR`, `FILE`, `ROOT`, `TMP` and `TEMP` are among its words (for example `AMP_NO_CONFIG_SYNC`). A package declares at most four variables, each with a reason for reviewers; a package with no connector table cannot declare one. A reserved `KR_` name is never one. The owner confirms the exact names and values on every release, and the statement says that every program the command starts gets them too, unless the command removes them. An application server that a host starts for the terminal gets the environment the launcher was started with, without `KR_REGISTRATION` and `KR_CREDENTIAL`; the integration adds none of its variables to it, and a variable already in the launcher's environment reaches it.

  The host checks each declared name and value against its syntax rules and reserved names. These checks do not establish how a program interprets the variable. A program or library can read a permitted value as a relative path or use it to select code or disable checks. A program that starts through a committed integration receives the declared variables. Its child processes can inherit them. An invocation that runs as typed receives no variables added by this integration.
- The declaration adds at least one flag or sets at least one variable, and the package requests
  `command_integration.launch`.
- The statement an owner is shown for the integration, which the host writes from the declaration
  (see below), is at most 4,000 characters, so the flags and the server's arguments have to fit it.

#### A backend

An application whose terminal can communicate with a server (in Codex, a `--remote` terminal that
talks to the App Server) adds a `backend` member that informs a host capable of running such a
server how to start the server (namely, with the same executable that a shell would resolve for the
command and the arguments declared here) and run the terminal against a gateway of its own. A host
on macOS or Linux does so for a plain launch of the terminal, as described below; any other host
checks the declaration and runs each invocation as typed, and `kr doctor` shows the host's reason as its
class and its length (`[message withheld, <length> bytes]`), not in words.

```json
"command_integration": {
  "command": "codex",
  "flags": ["--remote", "{gateway}"],
  "variables": [],
  "grant_statement": "Starts the Codex app server as the session's backend and points the terminal at it.",
  "backend": {
    "arguments": ["app-server", "--listen", "stdio://"],
    "launching_words": ["resume", "fork"]
  }
}
```

- `arguments` are what the server is started with: there must be between 1 and 8 of them, each must
  contain between 1 and 256 bytes and not extend over more than one visible line, and they are
  written as they stand, so none holds `{gateway}` or `{kr_hook}`. The package cannot specify which
  executable to run, this will always be the one resolved by a shell for the command. This
  executable must be a program that the host will be able to read and hash, not a script.
- `{gateway}` is a special token that must be declared in exactly one flag, as the whole element and
  exactly once, which a host running the server replaces, once the launch is committed, with the
  address of its gateway. It is a finding if a flag holds it and does not stand alone, or if it is
  declared with no backend.
- `launching_words` are the bare words (letters, digits, `_` and `-`, at most 32 bytes, none
  starting with `-`, none listed twice, at most eight) that may follow the command for a launch the
  declaration applies to. The launch has to type no option, and its first word has to be absent or
  listed; any other launch runs as typed, with the reason named. The list is closed because it is
  what the package qualified: an option would not reach the server, and a word that is another
  subcommand's name (`login`, `exec`) is not a terminal at all. Listing a word also says that the
  first bare word after it names the saved conversation the launch works on, whatever follows it:
  an identifier, or a name the application resumes by. The rule is the same for every listed word,
  one that copies a conversation as well as one that resumes it. The host holds that word for as
  long as the execution lives, except that a word the stream itself names as the execution's
  conversation (an identifier) is held only while the execution is in it, and a second launch of
  the same conversation on the host runs as typed, whether it is typed in the same session or in
  another session of the same user. A word that is an option, empty or longer than 256 bytes names
  none. SDK code reads the rule through `IntegrationBackend::saved_conversation`.
- The package must provide a connector table the gateway can read, which the validator checks:
  `stdio`, line-delimited JSON, a matching identifier, the request identifier, the method and the
  response identifier each one top-level member, between one and 256 classified methods, a wire name
  the gateway can hold for each (1 to 256 bytes, no control character), and a `messages` member
  (described in the connector table below) whose names differ from one another and from those
  members.
- A package that declares a backend states `"sdk_range": ">=0.1.5, <0.2.0"`, because an earlier host
  would refuse a manifest member it never learned.

The `backend` member and the table's `messages` member are optional and left out when unset, so a
manifest or a table written before them reads and hashes exactly as it did.

#### How a host runs a backend

On macOS and Linux, for a plain launch of the terminal, the host runs the server if the first
executable the shell found is a native executable (not a script), the signed index names it as a
qualified build, and its version is one the connector's table is qualified for; otherwise, and on all other
platforms, the invocation runs as typed. `kr doctor` shows where the daemon's search path resolves the
command, with the version a signed record gives that executable, and the host's reason as its class and
its length (`[message withheld, <length> bytes]`), not in words; it names a platform or a missing
launcher only for an integration that no new session could launch through at all.

When the launcher says it is going, the host starts the server in its own process group, in the
directory the invocation runs in, and with the environment presented by the launcher except for the
registration and the credential of the launch. The host records the server among the session's
processes so that a control daemon can stop it if the host stops. The host creates a private socket
in the backend's directory. When all three of those have completed, the host commits the launch. The
launcher then writes the socket's address where the declaration has `{gateway}` and begins running
as the terminal.

The host will only accept one connection on the socket, from the process the launch registered. It
then reads the upgrade request, which must arrive within 5 seconds and be no more than 16 KiB. The
upgrade request must be a plain `GET` request using HTTP/1.1 protocol. A request with a header that
a browser adds is refused, and a refused request does not use up the one connection. Text messages
are used, one JSON message to a WebSocket message, and the host passes each one, a line at a time,
between the terminal and the server's standard streams.

The server is ended when the terminal ends, when the connection to the terminal ends, when 30
seconds have elapsed since the launch was committed with no connection having been made, or when the
session is closed. To end the server, the host closes its input and gives it a moment to end the
commands it started, then asks it to terminate. It asks every process the session recorded below the
server to terminate too, by the process's identity, and ends by force whatever is still running five
seconds after the ending began. This is necessary because a command of the server's leaves the
server's process group and outlives a server that dies. On Linux a command the server leaves behind
becomes a child of the worker's once its parent has ended. The worker collects it at the first
reading of the session's processes after both it and its parent have ended, and until then it
stays in the process table, ended. A command that no reading of the server's tree saw running is
never collected and stays there until the worker exits, and so does every one on a kernel that
gives no process descriptor to wait on (before Linux 5.4). When the session is closed, this
happens after the acceptance of the close has been delivered, because the command that asked for
the close may be one the server started.

The host reads which conversation the terminal has selected out of the frames it carries only
where the package's table says where they name it (the table's observation member, below). Until a
reply names the conversation, the binding of a terminal served this way names no thread, and its
rich mutations are suspended, from before the launch commits: the unread thread alone keeps them
suspended, even when the table classifies every method the terminal sends. A table with no
observation member never lifts the suspension, so rich mutations stay suspended for the instance's
life. The terminal is unaffected either way.

### ACP launch

`acp_launch` states how the package's agent starts in ACP mode, a second way to start it in which the agent speaks the Agent Client Protocol and KalaReach is its only client. A package that has none leaves the member out, so a manifest written before the member existed reads and hashes as it did.

```json
"acp_launch": {
  "command": "gemini",
  "platforms": ["mac_os", "linux"],
  "required_names": ["PATH", "HOME", "GEMINI_API_KEY"],
  "passed_names": ["PATH", "HOME", "GEMINI_API_KEY", "HTTPS_PROXY", "https_proxy"],
  "constants": [{ "name": "GEMINI_CLI_HOME", "value": "{private_home}" }],
  "grant_statement": "Starts Gemini CLI in ACP mode, with no terminal of its own."
}
```

- `command` follows the rules of a command integration's `command` and is the executable name of one of the package's own match rules. The declaration holds no argument: the host passes the one argument `--acp` and adds no other, and a declaration that names an argument is refused as an unknown member.
- `platforms` lists the operating systems the host starts the agent on in ACP mode, each at most once: `mac_os` and `linux`, never `windows`, and each one the package's own `platforms` support.
- `passed_names` are the variables the host copies from the person's shell into the agent's start, each only when the shell has it. No other variable of the shell is copied, whatever its name. `required_names` are the variables the shell must have, each non-empty, or the start is refused; at least one is listed and each is also in `passed_names`. A name is ASCII letters and digits and underscores, not beginning with a digit, at most 64 bytes, and not beginning with `KR_`, which only the worker sets; a list holds at most 64 names, none twice.
- The floor of names is the launch's own list, stated in the package contract (`acp_launch` in `package-contract.json`) with the SDK version the member arrived at. The contract carries the lists and the bounds; the character rules for names and values are not in it. In either list, passed or set, a name is refused when, in upper case, it begins with `LD`, `DYLD`, `BASH`, `NODE`, `NPM`, `BUN`, `DENO`, `PYTHON`, `PERL`, `RUBY`, `LUA`, `JAVA`, `JDK`, `GIT`, `GCONV`, `SSL`, `CURL`, `REQUESTS`, `COMPLUS`, `DOTNET`, `CORECLR`, `COR` or `OPENSSL`, or is `ENV`, `LOCPATH`, `_JAVA_OPTIONS`, `CLASSPATH`, `GEM_PATH`, `GEM_HOME`, `FPATH`, `KRB5_CONFIG`, `PHPRC`, `GLIBC_TUNABLES`, `GOOGLE_EXTERNAL_ACCOUNT_ALLOW_EXECUTABLES` or `GOOGLE_API_USE_CLIENT_CERTIFICATE`. A beginning is held, not a first word, so `PYTHONSTARTUP` and `PERL5OPT` are refused, and so are data names that load nothing, such as `SSL_CERT_FILE`, `SSL_CERT_DIR`, `GITHUB_TOKEN`, `JAVA_HOME`, `DOTNET_ROOT` and `NODE_ENV`: a later SDK version can loosen the floor without refusing a published release, and cannot tighten it so. Three Node.js names begin that way, change which certificates and proxy it uses and load no code: a launch may pass `NODE_EXTRA_CA_CERTS`, `NODE_USE_ENV_PROXY` and `NODE_USE_SYSTEM_CA` and may not set them.
- `constants` are the variables the host sets itself, in order: at most 16, each with a name that is not also passed and a value of at most 256 bytes that is not empty and holds no control, hidden or bidirectional character and no brace. A value is `{private_home}` alone, which stands for a folder that KalaReach makes new and empty for each start and deletes when the agent ends, or only ASCII letters, digits and `_`. Every other character makes a value refused, among them `.`, `-`, `/`, `:`, the space, `=`, `$`, `;`, `|` and a letter outside ASCII, so a value that has a path separator, a dotted host name or address, a command of more than one word or an option that begins with a hyphen is refused. A single word of the alphabet passes this rule; the bullet that begins "What the floor does not do" says what a word can still name. The name of a constant is refused when it is `PATH`, `HOME` or `SHELL`, which decide which program runs and where tools read their settings, or one of the three Node.js names above, which decide which trust store and proxy apply; when it is `ZDOTDIR`, `SHELLOPTS`, `PS4`, `PROMPT_COMMAND`, `PAGER`, `EDITOR`, `VISUAL`, `BROWSER`, `SSH_ASKPASS` or `SUDO_ASKPASS`, which make a shell or a tool run a command or read a start file; when it begins with `XDG`, since such a name can say where tools read the settings and start files they run; and when it has `PROXY` in it in upper or lower case, as `HTTPS_PROXY` and `https_proxy` do, because a proxy's host can be written as one word or as a number, and the value rule admits both. A declaration may pass these names from the person's shell, and a passed name keeps the person's own value. A name that the rules for passed names also refuse cannot be passed either: `GIT_PROXY_COMMAND` has `PROXY` in it and begins with `GIT`.
- What the floor does not do: it is a list of names and a rule for characters, and neither proves a variable harmless. The owner's statement shows every constant with its value, and that is where an owner sees what a package sets. A word can name a program on the person's own search path, for a tool that runs the program its variable names; a word can name a file in the working folder, for a tool that reads its variable as a file name; a word can name a tool's option that needs no hyphen, for a tool that reads its variable as options; and a word or a number can name a host, for a tool that reads its variable as one. A passed name keeps the person's own value: the shell names `ZDOTDIR` and `PROMPT_COMMAND` may be passed by design, and a shell then reads or runs what the person set. Names of the same classes that no list holds can be set as constants: variables that name a program for a tool to run (`MANPAGER`, `RUSTC_WRAPPER`), trust stores and certificate switches (`PIP_TRUSTED_HOST`, `CARGO_HTTP_CAINFO`), paths where a runtime searches for code (`TCLLIBPATH`, `ERL_LIBS`) and start files (`R_PROFILE_USER`, `PHP_INI_SCAN_DIR`).
- `grant_statement` is the publisher's own words for what the launch does and does not do, at most 6,000 characters, one line with no control, hidden or bidirectional character and no white space but the plain space: an owner's device shows a statement as it is written or not at all. The host writes its own exact reading of the declaration after it.
- The package requests `command_integration.launch`, which the launch rides on, and `approval.decode` and `approval.respond`, which an answer to the agent's approvals needs.
- The package states `"sdk_range": ">=0.1.11, <0.2.0"` or a range that starts at a later version, because an earlier host would not read the member. The package check refuses the member under a range that admits an earlier SDK version or has a prerelease part. A host from before the member tests the range before it fetches the package, so it never reads such a manifest. A host that is rolled back to a release from before the member, with such a package installed, reads the manifest as corrupt and stops the whole package, not only its ACP mode.
- The statement an owner is shown holds the publisher's words of the bridge, of the command integration and of the launch, then the host's reading of the command integration and, after the label "The host's exact reading of the ACP launch:", the host's reading of the launch. The whole is at most 10,000 characters.

### The forwarder's placeholder

A package that has an application start the forwarder writes `{kr_hook}` where it runs it, and the
host replaces that with the full path of the `kr-hook` it installed. The placeholder stands at the
start of a JSON string. Alone, it names a program the application starts itself: a `command` with
its `args`, or a flag whose value is a JSON document. Followed by a space, it begins a line an
application runs through a shell, and the path is written as one word in single quotes. Windows'
shells do not read single quotes that way, so the validator refuses the form in a package that
lists Windows. The
package validator refuses a flag that holds it anywhere else or spells it with JSON escapes, and the
host refuses a registration file that does either. The host writes the path as the text of a JSON string,
so a path with spaces, quotes, backslashes or non-ASCII characters is still one path. A package that
uses the placeholder states `"sdk_range": ">=0.1.3, <0.2.0"`, because a host on an earlier contract
would write the text as it stands, and refuses a release it cannot read. A package written before
the placeholder that registers the forwarder in its flags names it by its own name. An application
may look in its working directory for a program started by a bare name before it searches (Qoder CLI
does on Windows), so on Windows the host runs an invocation as typed when a flag, as the package
declares it, holds the text `kr-hook` in any mix of upper and lower case, whatever it is there for.

The owner confirms `command_integration.launch` on every release, because the flags and variables
are part of the release. The plan a `plugin.install` confirmation is bound to holds the capability
names, the exact package hash, which covers the declaration, and a statement. If the grant includes
`native_bridge.install` the statement begins with that bridge's own words. If the grant includes
`command_integration.launch` the statement ends with the host's own exact reading of the
declaration, which describes the command and flags as JSON strings in order, variables in the form
`NAME="value"`, arguments to pass to the application server if any, and when the integration
applies. The host generates this reading from the signed manifest, and it is never shortened. A
bridge's statement cannot hold the label the reading follows, and the package check refuses one that
does. Packages whose reading is longer than 4,000 characters will not be accepted. The command
integration's own `grant_statement` is shown with the bridge's words, as the publisher's, before the
host's reading; the package check refuses a package whose publisher's words, by themselves or read
together, hold a label the host writes. `plugin.grant` does
not add `command_integration.launch` to an installed release: it names `plugin.install`, where the
owner is shown the reading.

A host reads the integration only from the verified manifest, never from what an installation says
about it, and applies it only while the installation holds `command_integration.launch`. The
environment's configuration decides which integrations a session applies (`kr plugin integration
enable <package>`), and the session's entry names the package, its command and its flags; a launch
establishes a backend only while that package still integrates the command with those flags. For an
integrated launch the worker names the declared variables in the backend's owner-only launch record,
and the launcher sets them only once the launch is committed: the shell exports `KR_REGISTRATION`
alone. An invocation that runs as typed, because the integration bypassed it or its launch failed,
keeps the person's own environment, their own value of a declared variable included. Nothing is read
from the flags to decide what a launch admits. A package that installs a native bridge gets the
bridge its installation put in place, or none where the installation did not. A package that
installs none gets a hook bridge of its own; Qoder CLI's inline settings, for example, register its
hook by naming the forwarder with the placeholder, which the host replaces with its full path.
Where a hook is registered and how its command is spelt decide nothing: a bridge is admitted only
when it says it is for the application its installation recorded (the word the recipe's own
pinned registration files start the forwarder for, or the plugin name where the package has no
recipe) and runs this installation's own `kr-hook`, under the launch's registration and
credential.

### The launch probe

A package can tell the host how to read the mode its application will run in. The `launch_probe`
member of the manifest names the application's own diagnostic command, which the host runs whenever
it reads its diagnostics (`host.doctor`, which `kr doctor` makes). Only that read runs the probe;
`kr plugin integration enable` and `disable` make it too, and a paired device may.

- `arguments` are what the host passes to the application's executable: one to eight, each one line
  of 1 to 256 bytes, so the application is never started bare.
- `carried_options` are up to eight option names of at most 32 bytes, each taking one value, that
  change which configuration the diagnostic reads. The diagnostics hold no launch, so they carry
  none.
- `mode` is an RFC 6901 JSON Pointer of at most 256 bytes into the JSON the diagnostic prints on
  standard output. It has to reach a string of at most 128 printable bytes, and anything else
  records no mode.
- `refused_in_service_session` lists up to eight modes, each one line of at most 64 bytes, that the
  application cannot run with in a Windows service session.

The probe runs only while the installation holds `launch.probe`. The owner confirms the capability
on every release, because it runs the application's own executable with arguments the package chose.
`LaunchProbe::statement` renders what the declaration does, exactly: when the application runs, then
each argument, each carried option, the pointer and each refused word, nothing shortened. A package
that declares a probe states `"sdk_range": ">=0.1.4, <0.2.0"`, because a host on an earlier contract
refuses a manifest member it does not know. The validator refuses a probe without the capability
(`launch_probe_without_capability`) and a declaration outside these bounds (`launch_probe_invalid`).
A declaration for Codex 0.155.1 passes `["doctor", "--json"]`, carries `-c`, `--config`, `--enable`
and `--disable`, reads `/checks/sandbox.helpers/details/sandbox backend` and refuses `elevated` in a
service session.

## Capabilities

A package asks for capabilities from a closed vocabulary:

| Capability | Inside the default ceiling | Needs an installation grant |
| --- | --- | --- |
| `metadata.match` | yes | no |
| `presentation.declarative` | yes | no |
| `broker.semantic_events` | yes | no |
| `terminal.stream` | no | no |
| `terminal.transcript_tail` | no | no |
| `process.observe` | no | no |
| `upstream.action` | no | no |
| `approval.decode` | no | yes |
| `terminal.input` | no | yes |
| `filesystem.read` | no | yes |
| `network.outbound` | no | yes |
| `approval.respond` | no | yes |
| `native_bridge.install` | no | yes |
| `command_integration.launch` | no | yes |
| `launch.probe` | no | yes |

Enrolling a repository sets a ceiling before anything is fetched. The default ceiling is the first
three rows: metadata matching, declarative presentation and broker semantic events the actor is
already authorised to see. That is what stops thousands of passive catalogue downloads from
becoming thousands of permission prompts. Everything else needs an explicit package or repository
grant.

The last column is a floor rather than the whole rule. It marks the capabilities nobody gets under
any repository ceiling: an executable bridge that runs under the application's own permissions, a
command integration that changes how an application runs, a launch probe that runs the application's
own executable, anything that writes, and the trust to interpret or answer native requests. The
owner confirms the first three on every release. Section 11
also requires an explicit grant for any increase over what was previously granted, which compares
two capability sets rather than asking about one capability, so an upgrade that asks for more than
the last one is a new decision even when every capability in it sits in an unmarked row.

Capability evidence is a separate thing with a confusingly similar name. A capability request is
what a package asks for. A capability evidence record is what a host currently knows about whether
something works here: the capability and version, the subject environment, application, terminal or
desktop generation, the exact binary, schema, package or profile identity it was gathered against,
the current state, what would invalidate it, and the reason a person reads when it is unavailable.

States are distinguished because "unavailable" alone sends people to the wrong fix:

| State | What it means |
| --- | --- |
| `qualified_available` | Tested here and working |
| `version_qualified` | This version was qualified; this host has not been checked |
| `missing_installation` | The application, bridge or component is not installed |
| `permission_required` | The operating system or the user has not granted a permission |
| `incompatible` | The installed version cannot support it |
| `temporarily_unavailable` | It worked before and does not right now |
| `not_tested` | No evidence has been gathered |

Evidence is never authority. A signed evidence record says how a version behaves, which is
`version_qualified`; it does not say this host has permission. The validator rejects a signed or
declared evidence record that claims `qualified_available`, because only a host probe or a live
binding can establish that, and it rejects a signed evidence record that names no qualification
profile, because a record nothing can invalidate is a record that never goes stale. The grant check still happens separately
on every action.

## Effect classes

An action declares its effect class in the manifest. The broker validates the prepared effect
against that class, so an action cannot acquire rights by calling itself something harmless.

| Effect class | Mutation | Rights the broker intersects | Capability it needs |
| --- | --- | --- | --- |
| `observe` | no | `session.view` | `broker.semantic_events` |
| `upstream.prompt` | yes | `agent.prompt` | `upstream.action` |
| `upstream.cancel` | yes | `agent.cancel` | `upstream.action` |
| `upstream.attachment` | yes | `agent.prompt`, `files.upload` | `upstream.action` |
| `approval.decode` | no | none | `approval.decode` |
| `approval.respond` | yes | `agent.approval.respond` | `approval.respond` |
| `terminal.input` | yes | `terminal.input` | `terminal.input` |

A caller acting under a grant needs every right in that column for the action it invokes, whatever
the action is called. `approval.decode` needs no action right because decoding proposes a resource
rather than answering one. The trust to decode is recorded against the publisher and its methods, separately from the
action vocabulary, and answering still needs `agent.approval.respond`.

A control may name only an action the manifest registers, so the class the broker enforces is
always the one the publisher declared and the person reviewing the package read.

### Implementations

An action also declares how it becomes an effect, so a package with no component can still do
something. The forms are declarative and bounded, and each reaches only resources the broker already
owns:

| Implementation | What the broker does | Effect classes it can produce |
| --- | --- | --- |
| `presentation` | Answers with its receipt and does nothing else, since this host presents no package document | `observe` |
| `component` | Runs `prepare-action` and checks the plan it returns | any |
| `upstream_method` | Sends one routed method with the bound parameters | `upstream.prompt`, `upstream.attachment` |
| `decision_destination` | Answers the pending request the call names, through the connector table's decision destination | `approval.respond` |
| `upstream_cancel` | Requests cancellation of the current turn | `upstream.cancel` |
| `terminal_text` | Writes a bounded template into the terminal | `terminal.input` |

`upstream_method` names a method the package's own `connector.json` routes and classifies, so what
the broker sends is something a publisher qualified. The route must travel towards the application.
Each binding says which declared parameter fills which field of the request, and every required
parameter must be bound.

Two bindings conflict when they name the same field, when one is inside the other, or when they
disagree about what a shared prefix is: `params.0` and `params.name` need `params` to be both an
array and an object. A binding over the request identifier or the method name is refused too; those
belong to the broker. A field path is a list of tagged segments, a member name or an array index, so
`"0"` as a member is never confused with element zero.

`terminal_text` is a list of literal segments and parameter references. A literal is printable
ASCII, tab and newline only: a template that could carry an escape sequence would be a way to drive
the terminal from a manifest. The host quotes each parameter value for the shell it is writing to,
and a package supplies no quoting of its own.

An implementation that cannot produce the class its action declares is a finding, as is one that
names a component the package does not ship or a method its connector table does not route.

This host carries four of the forms today. A `decision_destination` action is admitted as the
answer it is and written on the connection its request arrived on. A `presentation` action is
admitted on `session.view` and answered with its receipt, and nothing more: no token is issued, no
plan is asked for and nothing leaves the host, so its result names the action and carries no
upstream result. A `component` action is prepared by the package's component and carried out as the
plan the host validated, in two passes
([An action a component prepares](runtime.md#an-action-a-component-prepares)), where the connector's table spells the operation the action declares, which today is a cancellation (`operations.turn_cancel`). An action declared as a prompt or an attachment, or one that sends a method of its own, is refused as `UNSUPPORTED_CAPABILITY` before anything is marked, a plan for another operation than the one declared is refused as `INVALID_ARGUMENT`, a package's action is not carried on a Claude Code channel, and only one connector table in the bundled generation declares `operations` (Codex 0.4.0: `prompt_submit`, `turn_steer` and `turn_cancel`), so each other bundled cancellation action is refused as `UNSUPPORTED_CAPABILITY` too ([Agent methods](../host/README.md#agent-methods)). An `upstream_cancel`
action that the package's component does not prepare is carried out by the host itself, with the
declaration as the plan: the action token is issued and spent, the checks of a component's plan
apply, and the cancellation is written with the thread and the turn the admission read, from the template the table's `operations.turn_cancel` spells. An
`upstream_method` action is refused as `UNSUPPORTED_CAPABILITY` before anything is marked, and a
`terminal_text` action is never registered for a binding, so a call to it is refused as a call to an
action the binding never registered (`STALE_SESSION`).

How a package with no component answers an approval, from the connector table to the call, is in
[Answering approvals from a declarative package](sdk.md).

### Parameters

An action's parameters are a bounded list rather than an arbitrary JSON Schema: text with a maximum
length, an integer with an inclusive range, a boolean, a choice from a fixed list, a completed
attachment handle, or a reference to a node in the package's own document. The bound is at most 16
parameters and at most 24 choices.

Integers are bounded to the range every supported language represents exactly, from -(2^53 - 1) to
2^53 - 1. Byte counts and durations travel as decimal strings for the same reason: a value that
changes when it crosses a language boundary is a value nobody can check. Those strings carry the
`uint64_decimal` format in the generated schema, so a validator checks the range rather than only
the digits.

A control may narrow its action's parameters but never widen them. It may omit an optional one,
shorten a text limit, tighten a range, offer a subset of the choices, and require what the action
treats as optional. It may not introduce a parameter the action does not declare, accept values the
action would reject, treat a required parameter as optional, or omit one. A form's fields are
checked the same way against its submit action. The host checks each invocation against the
action's schema, except one of a `presentation` action, whose arguments this host reads and checks
not at all, so a control that promises otherwise is a control that fails when somebody uses it.

The bound is what makes the parameter hash in the action token mean something. A callback is bound
to the actor, the grant, the application and thread revision, the declared action and the hash of
exactly the parameters a person saw.

## The document

A package contributes a document, not an interface. The node union is closed:

`message`, `markdown`, `tool`, `diff`, `progress`, `form`, `attachment`, `approval_ref`,
`terminal_ref`, `action_button`, `action_group`, `command_palette`, `attachment_entry`.

Every node has a stable identifier and a revision, and the document names the base revision a delta
applies to. Identifiers are unique inside a document, for nodes and for controls, because a delta
that names an ambiguous identifier updates whichever copy a client happened to keep.

Clients render these with their own standard components. There is no variant that carries HTML, CSS,
JavaScript, React or a WebView, so a package cannot declare any. The `markdown` node is the one place
a package supplies formatted text, and a client renders it through its own renderer under its own
safe-rendering rules rather than passing the source through: Markdown permits raw HTML, so the union
stops a package from declaring markup but not from writing it inside prose. Adding a node kind is a
core version.

Every way a node invokes an action is a control, including a form's submit and an attachment entry's
contribution. That is what lets one pass over a document count the controls, check their predicates
and check their parameters, with nothing invoking an action from outside the count.

A node kind a client does not know renders as an unsupported-content block. The block keeps the
node's identifier and revision and carries no body, so a newer package cannot reach a hidden action
through a node an older client cannot read.

An `approval_ref` must name a ledger resource. A package cannot create an approval by drawing one:
a pending opaque request is not an actionable approval until its interpretation is verified under
the granted decoder.

Voice receives a separate bounded projection: which nodes it announces as status, which controls it
offers as choices, and which nodes it refers to without reading out.

This host presents no package document yet. The worker reads and drops the documents a component
draws, no host path sends `presentation.json` to a client, and no protocol event carries a node, so
a package's buttons and its voice projection reach nobody. The contract above is what a client
renders once a host sends it ([the plugin runtime](runtime.md#what-a-worker-observes) says what the
worker does with the documents).

### Controls

A control carries a stable identifier and revision, a label, a standard icon, an accessible
description, the registered action it invokes, its parameters, a semantic priority
(`primary`, `secondary`, `overflow`, `destructive`) and the reason it shows when disabled.

Icons come from a fixed set every client ships rather than from artwork in the package. A standard
icon renders at the platform's own size and weight, survives a theme change and means the same
thing in every package.

### Visibility

A control states when it is visible and when it is enabled as a predicate:

```json
{
  "op": "all",
  "terms": [
    { "op": "grant", "right": "agent.prompt" },
    { "op": "not", "term": { "op": "binding", "state": "disabled" } },
    { "op": "flag", "flag": "draft_not_empty" }
  ]
}
```

The grammar is `always`, `never`, `not`, `all`, `any`, `capability`, `grant`, `binding`,
`node_present`, `flag` and `pending_approval_for`. There is no variable, no arithmetic, no string
matching and no expression form: `node_present` and `pending_approval_for` compare one identifier
exactly. Nesting is bounded at 4 levels and 8 terms per combinator.

There are two reasons for the bound. A client evaluates a predicate each time it draws a control,
so evaluation has to be cheap and total. And a reviewer reads a predicate to decide whether a
package is honest about when it appears, which is only possible if the predicate is readable.

Hiding a control the actor could not use is a courtesy, not a check. The host evaluates no
predicate when an action is invoked. It checks the action's registration, its class's rights, the
grant, the revision the caller saw and the resource the action names, and an invocation that passes
those runs whatever the control's predicate said.

## The connector table

A native terminal application uses the gateway only when its connector supplies a qualified
declarative table for framing, request identifiers, response correlation, routing and method
classification. Core code interprets that table directly. No Wasm runs on the forwarding path, so a
component fault disables rich meaning without stalling or discarding valid native traffic.

`connector.json` names:

- **Transport:** `stdio`, `private_socket`, `loopback_http`, `web_socket`, `server_sent_events` or
  `byte_stream`.
- **Framing:** line-delimited JSON, a content-length header, a length prefix, or server-sent
  events, each with a maximum message size.
- **Field paths:** where a message carries its request identifier and its method name, as member
  names and array indices, at most 8 segments deep. There is no wildcard, no filter and no recursive
  descent.
- **Response correlation:** a matching identifier at a known path, or a single ordered channel.
- **Routes:** the method name in the table and its exact wire spelling.
- **Method classification:** `observation`, `mutation`, `credential` or `unsupported` per method,
  each with the evidence the publisher qualified it against.
- **Decision destination:** for a table that answers approvals, the method that carries an answer,
  the method whose requests it answers, where the answer repeats the request's identifier and puts
  the decision, and the application's own value for each decision. A table that answers none says
  `null`. The destination is also what an installation's `approval.decode` grant trusts a package
  to interpret: exactly the requests it answers. The table's own reading interprets them when the
  package ships no component, and the package's component interprets them, and the table does not,
  when it does. A table that answers none gives its package no such trust.
- **Decision response:** for a table of an application server that reads the answer as the response
  to the request it asked, the requests that ask for a decision (one to eight routed methods the
  application sends), the member of the response's result that carries the decision, and the
  application's own value for each decision. A table answers one way, through a destination or
  through a response. The response carries the request's own identifier, which the host takes from
  the pending request, so a caller supplies neither it nor the value. Interpretation and the trust an
  installation's `approval.decode` grant gives work as they do for a destination. A package that
  declares one states `"sdk_range": ">=0.1.6, <0.2.0"`.
- **Observation:** for a table of an application server, where the stream's messages name the
  conversation and the turn the terminal is in. It lists the terminal's requests whose success reply
  names the thread it selected, the messages after which the terminal has none, the notifications that
  say a turn started and ended, and the notification that says a request was answered or cleared.
  Each names a routed method and a path from the root of the message that begins with the member the
  table names for that kind of message: `result` for a reply, `params` for the rest. A method has one
  role, and a selection is a request of the terminal's while a turn or a cleared request is a
  notification of the application's. The host reads the places itself, as
  [the host's account of the gateway](../host/README.md#what-the-gateway-reads-from-the-stream)
  describes. A table that leaves the member out has the host read no thread from the stream, and a
  package that declares it states `"sdk_range": ">=0.1.6, <0.2.0"`. An observation can also state
  `agent_message`: the one notification that reports a completed item with its whole text, the
  conditions that pick the agent's message among the items it reports, and the places of the thread,
  the application's identifier for the item and the text, all inside `params`. The host writes that
  text into the session's conversation as the agent's own words, only where a qualified package's
  table says so and the conversation's thread is the one the table names; the publisher of a
  qualified table is trusted to say which place holds the agent's words. A table that states it also
  selects a thread and routes the start and the end of a turn, and a package that declares it states
  `"sdk_range": ">=0.1.13, <0.2.0"` ([SDK reference](sdk.md#the-agents-own-words)).
- **Operations:** for a table of an application server, how its protocol spells the core's own
  operations: `prompt_submit`, `prompt_queue`, `turn_steer` and `turn_cancel`, each a routed method
  the host sends, a template for its parameters, and optionally where the reply names the turn it
  started. A template holds the thread, the turn or the text as a whole value, `{"$": "thread_id"}`,
  `{"$": "turn_id"}` or `{"$": "text"}`, and everything else in it is written as it stands. A
  prompt needs the thread and the text, a steer the thread, the turn and the text, and a cancellation
  the thread and the turn; a template that lacks one, or has one the operation has no value for, is
  refused. A template is bounded (eight levels deep, sixty-four values, literals of at most 256
  bytes with no control characters). Each method is routed from the host to the application,
  classified as a mutation, and used by one operation only. A table that declares none leaves the
  member out and has the host send no prompt, steer or cancellation of its own. A package that
  declares it states `"sdk_range": ">=0.1.6, <0.2.0"`. A prompt submission can also state
  `attachments`: the array of its parameters that receives a prompt's files, and what each file is
  written as ([SDK reference](sdk.md#what-the-host-writes-for-its-own-operations)). A package that
  states it declares `"sdk_range": ">=0.1.12, <0.2.0"`.
- **Terminal commands:** List tested slash commands by name and summary. Omit the leading slash.
  See [Terminal commands](sdk.md#terminal-commands) for the limits and SDK range.
- **Messages:** The `messages` member of an application server's table names the top-level members,
  other than the message identifier and method, that a message is read by: `params`, `result` and
  `error` each hold the name of one. A request names the method member, and a response names exactly
  one of the result and error members. All five names must be different, except that a request and
  response may share their identifier member, as is the case with JSON-RPC. A table that does not
  need the member leaves it out, and a package whose table declares it states
  `"sdk_range": ">=0.1.5, <0.2.0"`.
- **Limits:** the host carries messages of at most 1 MiB, whatever the package says: if
  `max_message_bytes` is below this, that value is used, and if it is above, this value is used. A
  message over the limit ends the connection. A message the size of the limit is carried both ways:
  a queue that holds nothing takes one message of the limit, and swapping the host's identifier for
  the terminal's own can lengthen a message by at most 258 bytes. A terminal's request identifier is
  a string of at most 256 bytes, quotes and escapes counted, or an integer that fits in 64 bits, and
  any other spelling is refused, a string that begins with `kr-` among them, since that names the
  requests the host sends. A terminal may have 256 requests outstanding at a time, and if the server
  has not answered one after 120 seconds, it is refused to the terminal. A message that cannot be
  written to the terminal within 5 seconds ends its connection. A terminal may send at most 256
  pings and pongs in a minute, which a keepalive stays far below, and a flood ends the connection.
- **Protocol pin:** the upstream protocol name, the versions the table was qualified against and
  the exact version the publisher tested.

Two rules are not configurable.

A method the table does not list is a mutation. There is no manifest field that changes this, and
the classifier returns `mutation` for anything unlisted, because a method a publisher forgot is
exactly the kind that changes something.

The transport is a kind, not a target. There is no field for a command line, an executable, a path
or a URL. The broker owns the handle and binds it to the executable, launch, upstream identity and
environment the host selected, so a package cannot point it somewhere else.

A vendor protocol that cannot meet this contract uses a native bridge beside the unchanged terminal
application instead. A connector without a tested volatile forwarding mode says so in its manifest:
the worker's gateway serves no launch of it, so the program runs as typed and its unchanged
terminal integration is the supported path on receipt-storage failure, and a reader should not
have to guess. A connector that declares the mode, and whose table is qualified for the
executable that runs, is served by the gateway, which keeps the already authenticated native
terminal forwarding while the receipt journal is faulted. Not claimed: Windows, where no gateway
runs.

### Placement

A package whose native bridge is for an application the host holds no layout for says where the bridge's files are placed in the `placement` member of its connector table. A package for Claude Code or Gemini CLI that declares none is placed by the layout the host holds for the label, and a package that declares one for either label declares that layout's directory, area and name check, and nothing else under the label.

The member names a layout and the closed shape of each file:

- `directory` is one to three plain components under the account's home. A plain component is one to 64 bytes of ASCII letters, digits, space, `.`, `_` and `-`, not `.` or `..`, with no space at either end, no dot at its end, and not a name Windows opens as a device (`CON`, `PRN`, `AUX`, `NUL`, `COM0` to `COM9` and `LPT0` to `LPT9`, in any case, with or without an extension). The same rule holds for the area and for each part of a tail. The directory has to exist: the host makes no application's directory, and follows no link in it. The one exception is the compiled default's own directory for a package that declares no placement, which a person may keep as a link. A package that copies a compiled default's layout into its own declaration is placed like any other declared placement, so a link there is refused, and a declared directory that is the directory of another label's default is refused.
- `area` is the one plain component of the directory that holds one folder for each plugin, and `files` lists one to eight tails, each in that folder once, each with a closed `shape`.
- `command_form` says whether the forwarder is written as one line a shell runs or as a program with its arguments in a list. `one_per_name` names the manifest whose `name` is the folder's name, for an application that keeps one plugin for each name.
- A shape is an object with named members (`required` or not), a map, a list, text with a size, a boolean, a number, exact text, the folder's name, the install record's source (`/dev/null/` and the folder's name), a command handler or a stdio server. A shape has no member for an enabling key or a last file: the host adds the enabling key of Claude Code's layout for that label alone, and keeps Gemini CLI's install record for last by its label.

A declared placement is placed only into a folder the host makes: a folder of the plugin's name that is already there is the person's, whatever it holds, and is refused. The host checks each file before anything is written: it is JSON with no repeated member name, every member named `command` starts the forwarder (by its placeholder; the bare name is read for the two compiled layouts only), the file has its shape, and no other name or text in it holds a slash, a backslash, a colon, a tilde, a dollar sign or a backtick or is `.` or `..`. It does not check what the application does with the members that remain, and the installation statement the owner confirms says so, with the folder the files go to: the application can run what it reads, as the person, outside the plugin sandbox. The reading is written by the host from the verified table, after the label `The host's exact reading of the placement:`, which a publisher's words may not hold.

A publisher of a package for Claude Code or Gemini CLI declares no placement: the host's layout for the label is the one placed, and a declared copy of it is placed like any other declared placement, which follows no link and is placed only into a folder the host makes, so a person who keeps `.claude` or `.gemini` as a link has no bridge placed from a release that declares one. The one configuration key a bridge may add is Claude Code's `enabledPlugins.<the plugin's folder>@skills-dir`, set to `true` in `settings.json`; the package check, the catalogue and the host refuse any other key step, and the host's reading quotes no word of a recipe's key.

What an owner is shown depends on the host and on the device. A host that states the capability `statement.placement_reading/1` in its hello writes the reading after its label and refuses that label in a publisher's words, and a device that reads that hello shows the reading under the host's own caption. An older host writes no reading and states nothing, so a device shows any text like the label inside the publisher's words, under the publisher's caption. An older device has no caption for the reading and shows it, with its label, inside the publisher's words. Both still caption the reading of a command integration as the host's. `kr` reads no hello from the daemon over its local socket: it shows the reading inside what the publisher says, and captions only the reading of a command integration. In every case the reading is shown whole.

A package that declares a placement declares `"sdk_range": ">=0.1.9, <0.2.0"`. The host reads the table only after it has tested the range, and a table it cannot read or whose placement it refuses is a refusal, never the application's own layout. A bridge that is code, such as a module, is not placed by this host, which places JSON registration files only; a placement of code waits on a ruling of its own.

### Hook events

A package whose application starts the forwarder for its hooks, through a native bridge or through a command integration that registers them, says how that application writes a hook's input in the `hook_events` member of its connector table. The member is in SDK version 0.1.8. A package that states it declares `"sdk_range": ">=0.1.8, <0.2.0"`, and the package check refuses a table that carries it under a range that admits an earlier SDK version, or under a range with a prerelease part, which it cannot decide. A table without the member means what it meant before: the forwarder reads a hook's input as Claude Code writes it.

The member names places and words and nothing the worker does:

- `event` and `thread` say where the input names the event and the session, which KalaReach binds as the thread. A place is one to three member names; an array index is refused.
- `events` maps one to 32 event names, each to one of six reports: `session_started`, `session_ended`, `tool_finished`, `tool_failed`, `notification` or `turn_ended`, which says the agent finished a turn and carries no detail. An event the map does not name reports nothing and is answered as every hook is. A `session_started` event may state `continued_by`, the start source after which the thread goes on instead of a new selection; it needs the `start_source` place.
- `details` holds the optional places of the start source, the end reason, the tool name, the notification kind and the notification text.
- `contact` says how the application names the contact skill's `ask_user` tool: a template of plain characters (`a-z`, `0-9`, `_`, `.`, `-`) and the words `{server}` and `{tool}`, which the host expands to the contact skill's own server and tool names before it compares; the place of the tool's input object, whose member `request_id` holds the request's identifier (so that leaf is one place deeper than the input's); and the places that also name the server or the tool, each of which has to agree with the contact skill's own name when the input holds it. It needs the `tool_name` place and an event that reports `tool_finished`.

A place that is read as a value may not be the start of another place (`hook_events.places_overlap`). The package check, the worker and the forwarder all check a value with one function, and each refusal carries a name that begins `hook_events.`: `place_empty`, `place_too_deep`, `place_has_index`, `place_member_bad`, `places_overlap`, `no_events`, `too_many_events`, `event_name_bad`, `event_duplicate`, `continued_by_misplaced`, `contact_template_bad`, `contact_without_tool_finished`, `contact_without_tool_name_place`, `too_large` (over 8 KiB as JSON) and `no_forwarder` (the package starts no forwarder, so nothing reads the value). Claude Code's own value is `crates/kr-plugin-sdk/tests/fixtures/hook_events_claude_code.json`, which a package may copy.

The worker writes the value a package declares as the file `hook-events.json` beside the launch's credential, owner-only, before it publishes the registration, and a launch it cannot write the file for is not made. The registration names the file on an `events=` line. The forwarder reads the registration first, then that file from the registration's own directory (owner-only, no link followed, at most 16 KiB), then the input along the places the file names, skipping every other member as it reads and holding none of it. A launch whose registration names a file the forwarder cannot read or check reports nothing and says why on standard error; the forwarder never reads Claude Code's names in its place, which would mislabel another application's events. A registration with no `events=` line means Claude Code's value, which the SDK holds as data for the packages already installed, none of which declares events. The default goes when a compatibility level stops reading packages whose table declares none.

A hook whose work ends before its deadline has read its input to its end, bounded by 64 MiB, so an application's write of a large input completes. A run that reaches its deadline answers and ends without the rest of its input. Outside a launch, and in a launch whose registration or hook events file the forwarder cannot read, it parses none of the input, and a malformed input is no diagnostic on standard error there. In a launch the forwarder parses the input along the declared places. An event the map does not name reports nothing and writes no diagnostic, whatever else its input holds, a member of the wrong type included; input that is not JSON, an event that is not one string, and an event the map names that has a member of the wrong type or held twice report nothing and are a diagnostic on standard error.

A forwarder older than the worker's release ignores the `events=` line and reads Claude Code's names. A person who rolls the forwarder back therefore gets, for a package that declares events, nothing reported for the names the older forwarder does not know, and the Claude Code reading for a name both share: a bounded misreport of that application's own events. The host does not refuse it.

An application whose bridge is code that starts the forwarder, a module, is not placed by this host, which places JSON registration files only. The worker admits such a bridge's hooks on three conditions, and checks the first two at the hook's first connection:

- The module runs in the launched process or a descendant whose kernel parent chain reaches it, each link's start identity checked, and a hook that another descendant starts is admitted and selects no thread.
- It starts the installed forwarder by its path.
- It keeps the launch environment the forwarder reads, which names the registration. The worker does not check this: a hook without it reads no registration, answers as every hook does and reports nothing.

## The component interface

The WIT package is `kalareach:plugin@0.1.0`, published at `packages/plugin-sdk/wit/`. A component
implements the `adapter` interface and targets the `plugin` world.

| Export | What it does | Deadline |
| --- | --- | --- |
| `bind` | Prepares the instance for one binding | compilation budget |
| `observe` | Receives one scoped source event | 10 ms |
| `snapshot` | Emits the complete current document | 100 ms |
| `prepare-action` | Turns an invoked control into a proposed effect | 10 ms |
| `decode-request` | Interprets a native request into a proposed resource | 50 ms |
| `encode-response` | Encodes a validated decision | 50 ms |
| `checkpoint` | Returns resumable component state | 100 ms |
| `restore` | Restores state from a checkpoint | 100 ms |

`prepare-action` returns an effect plan whose operation is one the broker already performs: send
the action's routed upstream method, cancel the current turn or contribute a completed attachment
handle. This host carries out the cancellation only, and only where the connector's table spells it
([Implementations](#implementations)). The host builds the effect it validates from the invocation and the
action's declaration, never from the plan, so the plan can only choose the one operation its action
declared and confirm the arguments it was given: a plan for another action, of another class, with
other arguments, naming fields of a routed method or a method other than the action's own, or that
only redraws the document, is refused by name. A component is therefore a veto, and cannot describe
an operation the broker has no way to perform or name a destination outside the binding the host
made.

`prepare-action` receives the invocation's token: the actor, the grant, the binding and thread
revisions, the declared action and the hash of exactly the parameters a person saw. `encode-response`
receives the broker's own snapshot of the pending request, so a response can be prepared after a
component restart and a component cannot answer a request it invented. The broker issues both; a
component only reads them.

The host supplies four interfaces and nothing else:

- `source-events` reads the immutable bytes behind a handle the host passed to this call. A
  component cannot enumerate handles or construct one, so it cannot claim bytes it never received.
- `upstream` reports the binding state and the rights the actor holds. There is no send function.
- `attachments` lists completed attachment handles. Transfer finishes first; the component never
  sees the bytes and never starts an upload.
- `document` emits nodes from the closed union, bounded at 1 MiB per call. While privacy mode stands
  for the session the host writes none of the documents a component draws, and sends the nodes that
  present a decoded request empty, so a component cannot assume a person saw what it drew.

`decode-request` and `encode-response` return values and send nothing. After encoding, the broker
rechecks the pending request, the actor grant and the binding revision, then atomically claims and
dispatches. A native answer that arrives during encoding wins, and the rich response returns the
resolved state instead.

A component of a package that is trusted to decode a method decodes that method's requests alone.
The connector's table does not read them first, and does not read them after the component declines.
A component that only draws therefore leaves its package's approvals opaque for the terminal to
answer, unless its `decode-request` returns the request's identifier, every decision the table maps
and an empty summary. In general `decode-request` returns the identifier of the request it was
handed, at least one decision it offers, each one the table maps for that request and none twice,
and a one-line summary. A proposal that names another request, a decision the table does not map or
one twice, or a summary over 4,096 bytes, is refused whole and the request stays opaque. A summary
is carried as written and never cut, because a shortened sentence can say something the component
did not. A person sees it beside the approval, and an invitation to share the approval shows it as
what the approval asks. The decisions carry the table's labels and never the component's. The
component's class for the method and the nodes it presents the request with are read and not used,
since the table classifies a method and a person answers the approval itself. A component that
traps, runs out its deadline, declines or answers a request it was not asked about leaves the
request as it was.

There is no ambient filesystem, network, process or environment access anywhere in the import
surface. A component describes an effect and returns it; the broker decides whether it happens.
That is what keeps an observation callback from submitting input because it can read output.

## Limits

Per instance:

| Limit | Value |
| --- | --- |
| Linear memory | 64 MiB |
| `observe` and `prepare-action` deadline | 10 ms |
| `decode-request` and `encode-response` deadline | 50 ms |
| `snapshot` deadline | 100 ms |
| Output per call | 1 MiB |
| Broker observation queue | 4 MiB |
| Faults before the binding is disabled | 3 within 60 s |

Compilation is not part of any call deadline. Modules compile lazily at binding preparation under
their own budget at background priority, and a call budget starts only once the instance is ready,
so a cold compile never looks like a slow observation. Instructions are bounded with fuel and
elapsed execution with deadlines; fuel bounds work, it is not a CPU-time measurement.

Queue overflow produces an explicit gap and a fresh snapshot. It never drops an authoritative
request, because a dropped request is a decision nobody made.

`docs/plugins/runtime.md` says how these bounds are enforced, what a component may import, how a
component is built so it imports only that, and what happens after a fault.

Per repository, set at enrolment before the first fetch:

| Budget | Default |
| --- | --- |
| Metadata | 64 MiB |
| Index entries | 100 000 |
| Cached payloads | 1 GiB |
| Full offline mirror | off |

A larger full mirror needs the explicit setting. Exceeding a budget leaves the last generation
usable and reports which resource ran out, and a sync never evicts a live-bound or pinned payload
to finish.

Per package: at most 512 files and 64 MiB, at most 1 MiB per manifest, at most 256 document nodes
and 128 controls, and at most 512 classified methods in a connector table. The package size is
checked against the directory entries before any file is read, so an oversized package is refused
rather than loaded.

## The catalogue index

The index is the complete signed metadata snapshot a host synchronises: compact descriptions,
declarative match rules, capability declarations and immutable payload hashes and sizes. Offline
search covers all of it.

That shapes what an entry carries. Everything a host needs to search, match and decide is in the
index. Everything it would only need after deciding, including documentation, assets and the
component itself, stays behind a content hash until an explicit install, an enable, or an
already-authorised matching activation asks for it.

An entry adds these to the manifest it came from:

- The manifest's own digest and its exact length, because the manifest does not declare itself and a
  host checks a declared size before it downloads.
- The qualification results the publisher recorded: which capability, which version, what the result
  was, and which signed qualification profile it came from. Section 25 stores compatibility results beside the
  manifests and hashes, and section 11 ships them as signed immutable artefacts separately from host
  binaries, so updating them cannot create a new primitive effect, raise a grant or turn an old live
  binding into a different version. A catalogue result can say a version was qualified or that it is
  incompatible. It cannot say a capability is available on a host it has never seen.
- The qualified builds of the application: for each, the application, where it was distributed from,
  the upstream version, the platform and the SHA-256 digest of the executable. A host takes an
  executable's version from the qualified build whose digest it matches, and from nowhere else. A
  build is listed by the plugins pipeline only when the qualification record of that release and
  platform, a file in the plugins repository, shows every part of its cases passing; neither the
  index nor a host enforces that, and the host never reads that file.
- A revocation record when the release has one. A revoked release stops new bindings. An active
  binding gets a warning and follows the administrator's explicit disable policy; it does not change
  under a live request.

The index also names each publisher, with a `first_party` flag that says whether the publisher ships
with KalaReach. The flag is a label that the index carries: no host code reads it, neither to decide what a
package may do nor to show it to a person.

The index renders as canonical JSON: entries sorted by publisher, plugin name and version, object
keys sorted, no insignificant whitespace, one trailing newline. The same inputs produce the same
bytes, which is what lets a signature over an index mean "these packages" rather than "this run of
the builder". The rendering is compact because a host holds the whole index so that search works
offline, and indentation would spend roughly half the metadata budget on whitespace nobody reads.

`docs/plugins/catalogue.md` says what a host does with that index: how a generation is verified,
when a payload is fetched, what makes an activation atomic, and what a signed qualification may not
do.

## Findings

The validator reports stable codes. A publisher's build, the catalogue pipeline and a host all
report the same code for the same defect.

| Code | What it means |
| --- | --- |
| `directory_unreadable` | The package directory could not be read |
| `manifest_missing` | A required manifest is absent |
| `manifest_unreadable` | A manifest does not parse against the closed schema |
| `manifest_version_unsupported` | The manifest format version is not the one this build reads |
| `unsafe_path` | A declared path is not safe on every supported platform |
| `not_a_regular_file` | A directory entry is a link or a device |
| `case_colliding_path` | Two paths name one file on a case-insensitive filesystem |
| `duplicate_path` | The manifest declares one path twice |
| `undeclared_file` | A file is present that the manifest does not declare |
| `missing_payload` | A declared payload is absent |
| `size_mismatch` | Bytes on disk do not match the declared length |
| `digest_mismatch` | Bytes on disk do not match the declared digest |
| `package_too_large` | The package is over the package size limit |
| `too_many_files` | The package holds more files than the limit |
| `unbounded_version_range` | A version range admits every version |
| `version_range_excludes_host` | A range excludes the SDK that would run the package |
| `no_match_rules` | Nothing would ever activate the package |
| `no_platforms` | Nothing would ever run the package |
| `duplicate_action_id` | Two actions share an identifier |
| `action_not_registered` | A control invokes an unregistered action |
| `effect_without_capability` | An action declares an effect whose capability is not requested |
| `duplicate_capability` | A capability is requested twice |
| `bridge_without_capability` | A native bridge without `native_bridge.install` |
| `attachment_without_capability` | Attachments without `upstream.action` |
| `predicate_invalid` | A visibility predicate breaks the grammar's bounds |
| `parameter_schema_invalid` | A parameter schema breaks its bounds |
| `document_too_large` | Too many nodes or controls in one document |
| `voice_projection_unknown` | The voice projection names something absent from the document |
| `connector_table_invalid` | A connector table breaks its bounds |
| `connector_method_unrouted` | A classified method has no route |
| `connector_payload_missing` | A declared connector table is absent |
| `connector_undeclared` | A connector table is present but undeclared |
| `connector_plugin_mismatch` | The connector names a different package |
| `unknown_effect_class` | An effect class outside the closed vocabulary |
| `unknown_capability` | A capability outside the closed vocabulary |
| `name_not_utf8` | A file name is not valid UTF-8 |
| `duplicate_member` | A JSON document repeats a member name |
| `payload_role_invalid` | A structural payload role is at the wrong path or declared twice |
| `implementation_mismatch` | An action's implementation cannot produce its effect class |
| `implementation_unsatisfied` | An implementation names something the package does not carry |
| `bridge_recipe_invalid` | A native bridge recipe is incomplete, names something absent, or has a statement that holds the words the host writes before its own reading of a command integration, of a placement or of an ACP launch, or a whole statement longer than the host shows an owner |
| `duplicate_element_id` | Two nodes or two controls share an identifier |
| `control_parameters_widen` | A control's parameters do not narrow its action's |
| `qualification_invalid` | A qualification result claims something the catalogue cannot know |
| `integration_without_capability` | A command integration without `command_integration.launch` |
| `integration_invalid` | A command integration (1) references another command, (2) adds a flag not permitted by the contract, (3) sets a variable not permitted by the contract, (4) has a statement of what it does that is longer than an owner is shown whole, (5) includes a backend declaration that does not adhere to the contract (e.g. by omitting or repeating `{gateway}`, by including arguments or launching words that fall outside the acceptable bounds, or by failing to provide a table to read from), or (6) has a statement of what it does that holds the words the host writes before its own reading of a command integration, of a placement or of an ACP launch, by itself or read together with a native bridge's statement |
| `acp_launch_without_capability` | An ACP launch without `command_integration.launch`, `approval.decode` or `approval.respond` |
| `acp_launch_invalid` | An ACP launch that (1) names a command that no match rule of the package matches, (2) lists no platform, a platform twice, a platform that has no ACP launch or one the package does not support, (3) lists no required name, a required name that is not passed, a name outside the contract (a name the floor refuses included), a list over its bound or a name twice, (4) sets a constant outside the contract (a value that is not plain included), (5) has words that hold a label the host writes before its own reading of a command integration, of a placement or of an ACP launch, by themselves or read together with the bridge's words and the command integration's, (6) makes the host's whole statement longer than it shows an owner, or (7) is under an `sdk_range` that admits an SDK version before the member's or has a prerelease part |
| `launch_probe_without_capability` | A launch probe without `launch.probe` |
| `launch_probe_invalid` | A launch probe passes no argument or too many, carries an option that is not a name, or names a mode that is not a JSON Pointer |

`kr-plugin-sandbox` walks the package through a handle on its directory rather than by path. Every
file and subdirectory is opened from the handle of the directory that holds it, so a link, an
absolute path or a `..` cannot reach outside the package, and a directory replaced during the walk
cannot redirect a read: the handle refers to the directory that was opened, not to the name it was
opened by.

Each file is opened without following a link and without waiting, so a name replaced by a link
cannot redirect the read and one replaced by a named pipe cannot hold the validator open. The
handle's own metadata decides what it is: a link, a device or a file with more than one name is
refused, and so is anything that grows past its limit while being read. The manifests are parsed
from those same bytes rather than read again, so the digest a package is pinned by covers the
document the validator looked at. The walk stops at the file count limit rather than continuing
through a directory somebody made arbitrarily wide.

## What a signature does not do

A signed package establishes provenance. It says which publisher released these exact bytes. It
says nothing about whether the package is safe, whether this host has permission, or whether the
publisher's classification of an upstream method is correct.

Authenticated wire provenance proves which connection supplied bytes; it does not prove that a
decoder interpreted them correctly. An installed connector is a semantic trust boundary, and
sandboxing a malicious decoder does not make it truthful. That is why the trust to classify or
encode native mutations is explicit, why the publisher and methods are recorded, and why the ledger
retains the decoder and package hash, the original source, the native request identifier, the
offered decisions, the deadline and the resolution state for inspection.

## Fixtures

`fixtures/plugins/valid/` holds two packages that must validate cleanly: `example-declarative`, with
no component and one observation action, and `example-connector`, with a native-proxy table and an
action that sends a routed upstream method.

`fixtures/plugins/invalid/` holds one directory per defect: a `package/` directory and an
`expected.json` naming the exact finding codes it must produce. The Rust tests validate each package
and compare the codes. The TypeScript tests check the valid packages against the generated schema,
and check the invalid ones the schema alone can catch; the rest are Rust-side rules the schema
cannot express, such as Windows device names, case-folded collisions, predicate depth and action
registration.

Present defects: unsafe extraction path, case-colliding names, duplicate declared path, undeclared
size expansion, digest mismatch, undeclared file, unknown effect class, unregistered action, effect
without capability, unbounded SDK range, undeclared connector table, over-deep predicate, repeated
JSON member, misplaced payload role, mismatched implementation, unsatisfied implementation,
incomplete bridge recipe, duplicate element identifier, widened control parameters, a control that
widens a range, conflicting upstream bindings, a method routed the wrong way, ambiguous connector
table, and an unsupported presentation version.

## Generation and checking

```bash
# Rust
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p kr-plugin-sdk

# Regenerate the schema, the contract table, the WIT file and the example fixture
cargo run -p kr-plugin-sdk --bin kr-plugin-sdk-gen
cargo run -p kr-plugin-sdk --bin kr-plugin-sdk-gen -- --check

# TypeScript
pnpm -C packages/plugin-sdk generate
pnpm -C packages/plugin-sdk generate:check
pnpm -C packages/plugin-sdk test
```

`packages/plugin-sdk/schema/package-contract.json` is the package contract as data: the effect
classes with the rights each needs, the capabilities with their ceiling, the node kinds, the WIT
exports and imports, the limits, the budgets and the finding codes. A consumer that is not written
in Rust reads that file instead of re-deriving any of it.
