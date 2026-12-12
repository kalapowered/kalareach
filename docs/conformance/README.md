# KalaReach conformance report

The conformance report answers one question per identifier of the specification: which tests prove
it, and what each of them came to on this platform, in this run. It writes the answer as one JSON
result keyed by identifier, with the command that reproduces each test and the exact versions the
run was taken at.

There is no index of identifiers anywhere in the repository. A test says which rows it proves, in a
comment, in its name or in a case table, and the report reads those at run time. Moving or renaming
a test moves its key with it, and a row nobody keys shows up as one with no test.

## Running it

```sh
scripts/run-conformance.sh                    # every group this platform runs
scripts/run-conformance.sh --group rust       # one group; repeat --group for several
scripts/run-conformance.sh --all-terminals    # every group, and then section 27's terminal matrix
```

The script fetches what the applications group needs, installs the TypeScript packages when that
group runs, builds the `kr-conformance` binary in `tests/conformance`, copies it into a new folder
under the temporary directory, runs the copy and removes the folder when it ends. A kill that
cannot run the removal leaves that folder and its copy of the program under the temporary
directory. The report never runs from the file the build wrote, because a step of the plan builds
the report's own package again and Windows does not let a running program be replaced. On Windows
the report is started from PowerShell instead, because a POSIX shell's runtime enables privileges
in the token of everything it starts and changes how the console's interrupt reaches it. It runs
from a copy there too, in a folder with a new name for each run, and the block stops where that
folder cannot be made:

```powershell
pnpm install --frozen-lockfile
cargo build --locked -p kr-conformance --bin kr-conformance
$folder = $null
$folder = Join-Path (Get-Item $env:TEMP).FullName "kr-conformance-start-$([guid]::NewGuid())"
if (New-Item -ItemType Directory -Path $folder -ErrorAction Stop) {
    Copy-Item target\debug\kr-conformance.exe $folder -ErrorAction Stop
    & "$folder\kr-conformance.exe" run --root . --evidence <a directory under %TEMP%>
}
```

Remove that folder when the run ends. The result is
`<evidence>/conformance/result.json`, and each step's log is under `<evidence>/conformance/logs/`.
Beside the log of a `cargo test` step is a directory named for it with `.records` in place of `.log`.
It holds `binaries.txt` and, for each test binary under the standard harness, what the harness wrote.

The evidence directory is `KR_TEST_ARTIFACTS_DIR`, or a new directory under the platform's temporary
directory when that is not set. The report refuses a value that is not an absolute path inside one
of the platform's temporary roots (`/tmp`, the folder `TMPDIR` or the user's temporary directory
names, and the folder `RUNNER_TEMP` names) before it creates anything, because section 21 keeps test
artefacts there. It refuses a relative path, an empty one, one with `..` in it and a root itself as
well, and resolves what it made to check it again. Every language that reads the variable (Rust,
shell, PowerShell and TypeScript) reads it through one reader that refuses the same values where
the value is used. A Rust test program of a run that has not set it makes a directory of its own
under the temporary directory and says where, so the programs of one run do not share one. Every
step of the report runs with `KR_TEST_ARTIFACTS_DIR` naming the same directory, so what a test
records beside its verdict, such as a performance figure, lands with the result.

Each run takes an evidence directory of its own. The report makes `<evidence>/conformance/` new for
the run, and refuses a directory that already holds one, so no log, test report or result of an
earlier run can be read as this run's.

On Linux, the `typescript` group includes a set-up step, after the unit steps, that installs the
system packages of the end-to-end browsers. The step runs `scripts/apt-install.sh`, which runs
`apt-get` through `sudo`, so a run of `scripts/run-conformance.sh` on your own machine does the
same. With a `sudo` that asks for nothing, the step installs packages on that machine. No `sudo` of
the script asks for a password: each takes `-n` and refuses where it would ask. In the calls that
update the package lists, plan the install and download the packages, a `sudo` that wants a
password, or a program of the call that is not installed (`sudo`, `timeout`, `env` or `apt-get`: a
machine with another package tool has no `apt-get`), ends the script at once with status 3 and words
that say why, and the step fails, since another attempt would meet the same refusal. The final
install call returns its own status: a `sudo` that refuses there ends the script with that status,
which is not 3, and the step fails all the same. When a call that reaches the network is cut or
fails, as a slow mirror makes it, the script tries again until its deadline of 1,800 seconds and
then fails. From a terminal, the plan gives the step neither a `timeout` nor a budget, so the report
sets no deadline for it, and the step runs in the report's own process group. No password prompt
appears on your terminal. To keep the step from running, name the other groups with `--group` and
leave out `typescript`.

The exit status is 0 when the run passed, 1 when it ran and did not, and 2 when it was refused
before running anything. A plan file that is missing or refused, and a `--plan` with no path, are
refused with status 2 and their reason; the report never falls back to another plan. A run passes when no identifier failed, every step exited 0 and its output
could be read, no test failed that names no identifier, and every record a test wrote for the report
could be read.

`run` takes two options that say where the program came from. `--tool-release <text>` records the
text as given in `run.tool.release`, and `--tool-source tree` records `tree` in `run.tool.source`,
which says the program was built from the tree it tests. Both are a caller's declaration: the
program cannot check either, and a reader of the result takes them as the caller stated them. `run`
refuses, with status 2 and its usage line, the two together (a release and a tree are two answers to
where the program came from), a source other than `tree` and an empty release. `scripts/run-conformance.sh`
and the Windows step of the conformance workflow build the program from the tested tree and pass
`--tool-source tree`. `map` reads the two options as it reads `--part` and does nothing with them.

```sh
kr-conformance summarize --result <evidence>/conformance/result.json --out <summary.json>
```

`summarize` writes the public summary of a result, which "The summary" below states. It takes no
repository, reads no file but the result and starts no program. It exits 0 when it wrote the
summary, whatever the summary says about the run, because a failed run has a summary too. It exits 2,
with its reason and no file written, when the result is missing, cannot be read, is not JSON, has
another schema, lacks a member that a result of this program holds (a result of an older program
has no `run.tool` and no `run.plan`), or holds a part that is not `<number>/<parts>`. It also
exits 2 when `--out` exists (nothing is overwritten), when its directory does not, or when an option
is missing.

### Groups

Each repository keeps its plan at `conformance/plan.toml`, or names another file with `--plan`. The
plan names the groups and the steps of each; the table is core's.

| Group | Linux | macOS | Windows |
| --- | --- | --- | --- |
| `rust` | `cargo test --locked --no-fail-fast` in three steps, by the groups of the landing workflow's Linux test division: `-p kr-controller`; `--workspace`, leaving out the packages of the other two groups; and `-p kr-cli -p kr-worker` | The same tests in five steps, by the landing workflow's macOS division (see A plan run in parts), each leaving out by name the cases the landing workflow's macOS job leaves out (podman, a second filesystem), each with its reason | The suites qualified on Windows, one command each, as the landing workflow's Windows job runs them, after building the control daemon and the worker they start; the host tests run once, under Cargo. The case that writes the credential store runs with `--ignored` and needs `KR_TEST_PLATFORM_SECRET_STORE=1`, which the conformance workflow's runner sets; a run without it fails that step, naming the variable |
| `end-to-end` | The suites `scripts/end-to-end.sh` runs, one test at a time, the network suite with its ignored tests | As on Linux | Not run: these drive Unix pseudo-terminals |
| `performance` | The measurements `scripts/performance.sh` takes, and the release-build terminal and transport measurements | As on Linux | Not run: these drive Unix pseudo-terminals |
| `typescript` | Each package's `test` script with vitest's JSON report, the report's own TypeScript reading test, and the companion's end-to-end tests: two set-up steps install the browsers' system packages, under a deadline, and then the browsers, and Playwright runs through the companion's wrapper | As on Linux without the end-to-end tests, which run in the Linux report; a keyed test that no step of the run executed reads not run, and its reason says where the unit tests and the end-to-end tests run | Not run |
| `applications` | The application matrix | As on Linux | Not run: each program is recorded with its reason |
| `phones` | `scripts/android-unit-tests.sh`: the Android application's Kotlin unit tests, run by Gradle on a JDK; the Android SDK is not needed | `scripts/ios-unit-tests.sh`: the iOS application's Swift unit tests, run by Xcode in an iPhone simulator; `scripts/ios-session-tests.sh`: the unit tests of the Swift package that holds the application's session, call link and QR reading code, run by Xcode on the Mac itself | Not run: the Kotlin tests run in the Linux report and the Swift tests in the macOS report |

The report's own tests check the `end-to-end` and `performance` lists against the two scripts, and
the macOS and Windows plans against the landing workflow's jobs, so the report cannot drift from
them unnoticed.

`.github/workflows/conformance.yml` runs the report on each platform every night, with every group
the platform runs; the Windows plan runs as two parts and the Linux and macOS plans as four, one in each job of a matrix. A
run started by hand takes a `groups` input, written as `--group` names separated by spaces, and the
switches `linux`, `macos` and `windows`, which leave a job out. The macOS parts of a nightly run wait, for at most 340 minutes, while a `core-ci` run is in progress, so that they do not hold runners the landing run needs; a run started by hand does not wait.

Every `cargo test` step that keeps each test's output captured runs with `--show-output`, which
prints what every passing test wrote under its name. A step that shows the output as it is written,
with `--nocapture`, keeps its script's command. Before a step runs, its tests are built and listed
by the step's own command, so the build and its features are the step's, with `kr-conformance` as
Cargo's runner, which frames each binary's list with the binary's own path. Cargo hands the same
runner to rustdoc, and the programs rustdoc builds of a crate's documentation tests are none of the
build's and are keyed nowhere, so the listing passes over them; a test binary whose list overlaps
another program's cannot be read and is the step's error. Every test binary the build made then has
to be run and read: a listing that fails, a binary the log never ran, and a log that cannot be read
are each the step's error, and the tests of a target the step built with no run of it that can be
read are not run, with that error as the reason. A target whose manifest gives it a harness of its
own (`harness = false`) is a program that prints neither a list nor verdicts: the runner does not
run it while the tests are listed, it is run with the step, its exit status is the step's, and a
comment on it is a reference.

A test that no selected group runs on this platform is reported as not run, with the reason. It is
never reported as passed.

### The terminal matrix

`--all-terminals` runs every group this platform runs, and then takes section 27's terminal matrix:
iTerm2, Terminal.app, Ghostty, WezTerm, Windows Terminal, a VTE-based Linux terminal and the VS Code
terminal. Those terminals are qualified on the terminal matrix hosts and virtual machines, not by
this report, so the result records each one as not run, with that reason, the report names each on
its output, and the run exits 1. `--all-terminals` takes no `--group`.

### A plan run in parts

`--part <number>/<parts>` runs one part of the platform's plan, for a plan that one job cannot hold.
Every part runs the build steps that open the plan, and then its share of the other steps, cut in
order into parts of nearly equal time when every step that is cut states its seconds, and into
parts of nearly equal count when one does not; the opening builds are in every part and need no
seconds. A step states
its seconds in the plan file as `weight`, for each platform it runs on, with `weighed`, the run and
the date it was measured at, which a later reader refreshes it from; the cut puts the steps in
order into the fewest-second longest part. A plan that does not state them and holds the workspace's
tests, a single `cargo test --workspace` step that takes most of a plan's time, puts that step alone
in part 1 with the opening builds, and cuts every other step into the remaining parts by count; a
plan without that step is cut by count alone. Each part writes its own result: a
test that another part runs is recorded as not run, with the reason saying that this run is one
part of the plan, and the result's `run.part` names the part. A group with no step in a part leaves
that part with nothing to run. The Windows job runs its plan as two parts, cut by count. The Linux
and macOS jobs run theirs as four parts each, cut by time: on Linux the workspace's tests are three
steps by the groups of the landing workflow's Linux test division (kr-controller; kr-cli with
kr-worker; the rest, which names the other two groups' packages as the ones it leaves out) and the
companion's end-to-end tests are one step for each engine; on macOS the workspace's tests are
kr-controller; companion-tauri with kr-worker; the first leg of the landing workflow's macOS division
besides kr-controller; its second leg besides kr-worker; and the rest. Every step's weight is the
seconds it took in a run, which its `weighed` names, and a case holds the groups' packages to the
workflow's lists. A suite starts programs that its own package does not build, and a `cargo test -p`
builds only the programs of the packages it names, so each of the five macOS steps names a set-up step
in `after` that builds the programs the suites start, by the form of the landing workflow's macOS
legs: `cargo build --workspace --examples` with each program named, which gives them the features
of the whole workspace. A set-up step has no weight and is not cut: it runs, in its own place, in
each part that holds a step naming it, and a part that holds none does not build the programs.
Each part is one job of its platform's matrix, and a part that fails does not stop
the others.

### The report's own program

Cargo runs each test binary of a step through the report's program, once to list the binary's tests and once to run it, and the steps that build the workspace link that program again. Before its first step the report copies its program into a new directory under the temporary directory, compares the bytes of the copy with the original, and gives Cargo the copy. A step that writes a damaged file at the original's path cannot break a later listing or run.

The directory is named `kr-conformance-runner-<time>-<process number>-<count>`, where the time is when the report makes the directory, after it reads the map. The report removes only its run's scratch directory (see "How a step runs"), and a source check holds that. So each run leaves one folder in the temporary directory. It holds a copy of the program, about 10 MB in a debug build, with the runner's records beside the copy. The system or the person clears it.

The report refuses before it runs a step, with the reason on its standard error and exit status 2, when it cannot read its program, cannot write the copy, finds the copy unequal to the original, or finds the temporary directory inside the repository or inside the target directory the steps build in. It refuses the same way when the copy's path holds a space, because Cargo takes its runner as one word: set `TMPDIR` (`TMP` on Windows) to a directory whose path holds none. It never falls back to the original.

### A program a step could not run

Each step runs once, and a failed step stays failed. The case `a_step_that_could_not_run_a_program_fails_once_and_keeps_the_file_as_it_was_seen` (in `tests/observation.rs`) counts the runs of the failed step it sets up, so it shows the rule for that step and does not prove it for every step. The report's program replaces no file, and it sends a signal to two targets only. The first is the process group of a step with a time limit: it gets `TERM` and then `KILL` when the step's time is spent, and, when the report is sent `INT` or `TERM` while the step runs, that signal and then `KILL` when the two seconds that follow are spent. The second is the report's own process: when the run ends by a signal it was sent, the report sets that signal's default action and raises it on itself (`ended_by` in `src/main.rs`). It removes only the scratch directory its own run made. It starts no program of its own that removes or replaces a file, signals a process, reads the system's logs or reads its signatures. A source check refuses these names in the report's own sources, apart from the items under `#[cfg(test)]`. A `#[cfg(test)]` skips an item and nothing else: one inside a macro's input, or on anything that is not an item (a match arm, an argument, a field, a `let` or expression statement), skips nothing (a block statement that begins with `unsafe`, `async` or `const` counts as an item, and is skipped); a field, an argument or an assignment that a raw identifier such as `r#type` names is not an item either. The check reads every source file under `src` as Rust tokens and fails on a string that names `kill`, `pkill`, `killall`, `taskkill`, `ps`, `codesign`, `log`, `sudo`, `rm`, `unlink` or `rmdir` as a command or as the last part of a path, or that starts a shell command with one of them, and on any token named `remove_file`, `remove_dir`, `remove_dir_all`, `rename`, `unlink`, `rmdir`, `waitpid`, `waitid`, `wait4`, `process_group`, `Signal`, `SIGKILL`, `SIGTERM` or `TerminateProcess`, or that begins with `kill` (`kill`, `killpg`, `kill_process_group`), whatever follows it (a call, a function value, a type argument, an import), and on nothing else. There are three exceptions. The first is `rename` followed by `=` inside an attribute, as in `#[serde(rename = "x")]`, which is the attribute's key. `rename` anywhere else is refused, and so is `rename(` inside an attribute. The second is the one call `std::fs::remove_dir_all(&self.path)` in `impl Drop for Scratch` in `src/scratch.rs`. It removes the directory that `Scratch::make` made new for the run. The same call in another file is refused, and so are a second call, another operand, an import and a function value. The third is six runs of words, each written once in the block of `impl Group` in `src/tree.rs`: the start of a step's command as the leader of a group, the calls that send that group `TERM` and `KILL`, the list of the two signals that are sent on (`INT` and `TERM`), the conversion of the number of the signal received into the signal's type, and the call that sends it. Three send a signal to the group led by the child the report started, and to no other process: `TERM`, `KILL`, and the signal the report was sent. One starts a command as the leader of a group of its own. Two name no process: the list of the two signals that are sent on and the conversion of the number of the received signal into the signal's type. Another operand, signal, form or place, a second copy, and the same text in another file are refused. It cannot see a name that a macro builds, a file that is taken in from outside `src`, or a program that is started under a name that is not on the list. It does not read the programs the steps run, which are the plan's. The report's program removes no file of the repository and none of the evidence. Other parts of a job do: the Linux job's first step removes software that the runner image preinstalls and prunes its container images, the macOS job's step that frees the disk removes simulator runtimes the job does not use, and `scripts/run-conformance.sh` removes its own fetch files (partial downloads, work directories and the target directory it replaces) and its own list of collected files.

A step failed because a program could not be run when its log holds Cargo's `could not execute process`, the runner's `could not start` for a path, or the shell's `cannot execute binary file` for a path together with exit status 126. Lines inside a test's captured output do not count. A test that ran and failed is a test failure, whatever it printed.

For each such program, up to eight for a step, the report records in the step's `observation`, at the moment the step ends, the path, the log's own lines about it and what the path is. A link, or any object that is not a regular file, is named and not read. A regular file is opened without following a link at its name, so a link put there after the look is named and not read, and it is read once, for at most 64 KiB, and only if it is the file that was examined first (checked on Unix; Windows gives a file's identity from an open handle, and this implementation does not use it, so another regular file put there is not told apart). On Windows, a regular file that is itself a link or another reparse point is recorded as a link and not read. The report waits at most 10 seconds for the read of a program's file, and at most 10 seconds for the read of the step's log together with the runner's records of the programs it names; a read that does not end in time is recorded as not read, and is left to end by itself. The look at a path before a read is not under that limit. The record holds its size, its first 32 bytes, when it was last written and when it was made where the system says, and its damage: a length under a page (4096 bytes), a first page of zeros, a head that is no executable header (its first bytes are none of a script's, an ELF, PE, universal or 64-bit Mach-O header, as when a linked program's first page holds bytes from elsewhere in the file), load commands that are malformed or run past the end of the file, or a segment that does. Where none of these shows, the report says "no damage seen". A script, an ELF or PE file and a universal binary are never shown as damaged. What the report cannot read it records as not read, with the reason. The step's log is read the same way: a link or another object that is not a regular file at its path is named in the observation's `log` and not read, and no program is named from it. A read of the log that fails part of the way keeps the programs read before the failure and records the failure in `log`. It scans no directory.

The observation changes no exit status: a run with a failed step ends with failure, and a refusal before the first step ends with status 2, whatever the observation shows. The summary lists the failed steps whose observation shows damage (`failed_with_damage_seen`) and the other failed steps (`failed_otherwise`), and the report's last line gives both counts. A step counts for the first list only when its log was read whole, shows no failed test and no failure that a refused program does not account for, names no more than the eight programs an observation holds, and shows damage for every program it names. A failed target is accounted for only when Cargo's first line about it (`error: test failed, to rerun pass`, and the same for a doctest or a bench) is followed by a cause: Cargo's `could not execute process`, or a `process didn't exit successfully` line whose command runs a refused program, matched by the program's whole path as the command's first word or as the word after the runner's `run-one` or `list-one`, and whose status is 1, which the runner ends with for a program it could not start, or 126, which the shell does, written as Cargo writes it on the platform (`exit status: N` on Unix, `exit code: N` on Windows); any other status, 101 included, is not accounted for. A target that exits with status 101 has no cause line, so it is never accounted for. A build that did not compile, and a failed command of any other program, are not accounted for either. A test of a binary is `not_run` with that reason, never `passed` or `not_built`, only when the runner recorded that it could not start a program with the binary's file name and no test of it failed. The runner's record is a numbered file, a regular one, in a folder named for the step's number under `refusals` beside the copy, with the program's whole path on its first line. The runner learns the step's number from the variable `KR_CONFORMANCE_STEP`, which the report sets for each step, and records at most 64 programs for a step. The report looks for a program in its own step's folder only and matches the whole path, so a record of another step, or of a program at another path, is not that program's. The pairing of a refused program with a test binary of the plan goes by file name, which carries Cargo's hash, and not by path: a program that a test starts through the inherited runner and that has the same file name can make that binary's tests `not_run`. The report reads the lines outside the standard harness's captured output whoever wrote them: a target with a harness of its own, a child process of a test or a direct write to a standard stream can add a cause line, or open a captured section that does not end, and this is not guarded against. The log's lines decide which programs the report looks up and which failures it counts, and the runner's record alone makes a test `not_run`; the shell's words and a line that a running program printed never do. Two things lie outside this model: a program of the plan that sets out to write the runner's record, and another process that races the report on purpose. The report does not guard against either.

### A night whose failed steps all carry the observation

A hosted macOS runner's data volume has returned I/O errors in bursts while a build ran. The linker writes its output through a memory map, so a program written in a burst can read as zeros or end early with no error from the linker, and Cargo takes it for built. A damaged program does not show who damaged it. When every failed step of a night carries an observation with damage seen, the night fits that fault, and the person runs the failed job once more by hand. That run gets a new runner and a new disk, and its result is the night's. The report starts no such run, and no workflow does. A night with a failed step that carries no such observation is read as the repository's.

Each part of the macOS job also keeps two diagnostics, each with its times: the log's lines about reads and writes to storage that failed over the job's window, in `disk-faults.txt` in the evidence directory, and the free-space samples, which its closing step prints as the lowest in each interval and as one reading every ten minutes. The log's lines are the kernel's lines about an I/O error or a failed page-in or page-out, and the line of any process but `sudo` that says SIGBUS. A sound disk can give SIGBUS too, for a file that was cut short. `sudo` is left out because it logs the command of the read, and that command holds the whole predicate, the word SIGBUS among it. The file is never empty: it ends with the line that says the kernel's log was read and how many lines matched, or it holds the line that says the log was not read, and why, below the matching lines that the reads gave before they ended, and a file of that second kind is no evidence that the disk was sound. Where the file cannot be written, the step's output says that and does not name it as the place of the reason. They decide nothing in the report. The report's program starts no program of its own that signals a process or reads a log. `scripts/disk-report.sh` takes the samples and reads the kernel's log, and it signals no process: its sampler ends when a stop file holds its token, and its read of the log runs under `sudo -n`, which never asks for a password, and sets its own alarm, which ends the read after 90 seconds when `log` keeps the default action for the alarm signal, and the step's own limit of four minutes ends it otherwise. Where `sudo -n` is refused a plain read follows, and the file keeps the lines that either read gave; where neither reads, the script says so in its output and in that file. The Linux job keeps the same free-space samples, with no fault file: its opening step reports the disk once the image is cleared, and its closing step prints the lowest in each interval and a reading every ten minutes.

### The classes of test in the landing workflow

Section 21 names a tool for each class of test and asks for the tests' screenshots to be kept in
`KR_TEST_ARTIFACTS_DIR` and collected into the CI artifact store. The landing workflow
(`.github/workflows/core-ci.yml`) runs each class on a hosted runner that has its tool:

| Class | Job | Runner | What runs |
| --- | --- | --- | --- |
| Browser behaviour | `companion-e2e` | `ubuntu-24.04`, `macos-15` | Playwright, in Chromium and WebKit, over the built interface, in four shards on each runner |
| Native controls of the desktop application | `companion` | `macos-15` | `scripts/desktop-controls-macos.sh` starts the release executable and, through System Events, chooses Minimize from the Window menu and Quit from the application menu, holding Minimize and the restore to the state the window reports and Quit to the end of the process; it runs only on a GitHub-hosted runner |
| The iPhone | `ios` | `macos-15` | Xcode builds the application for the iOS Simulator with no signing identity, certificate or profile; `simctl` boots an iPhone, and the native library's cases and the application's start run in it |
| The Android phone | `android-app` | `ubuntu-24.04` | Gradle packages the debug application; the SDK's emulator runs the native library's cases and the application's start; the application's Kotlin unit tests run on the runner's JDK and keep their JUnit files |
| Windows, Linux and macOS machines | `windows`, `rust`, `rust-tests`, `macos` | `windows-2025`, `ubuntu-24.04`, `macos-15` | each platform's own tests, the Linux ones in `rust` and in the two legs of `rust-tests`; the Windows job also links the desktop application's release executable and loads a fixture page in a real WebView2 window, where the application's event publisher reaches it; the WSL2 acceptance has a workflow of its own, `wsl-acceptance`, started by hand |

A job that drives a browser, a desktop or a phone writes its screenshots under
`KR_TEST_ARTIFACTS_DIR` and uploads that directory: `companion-e2e-evidence-<runner>-<shard>-<attempt>`
for each shard of the browser run, `companion-evidence-<runner>` for the desktop controls on macOS
and for the record of slow phone-session waits that the native backend's tests keep on Linux (an
empty directory is no failure there), `test-evidence-ios` and `test-evidence-android` for the
phones.
`scripts/check-test-evidence.sh` fails each browser shard when it kept no screenshot there or left one
named `kr-*.png` in the temporary directory.

The browser run is cut into four shards on each runner. The `companion-e2e` job runs
`playwright test --shard=<i>/4` for each i from 1 to 4, one shard on a runner of its own with the
configuration's single worker, and keeps Playwright's JSON report of the shard's cases as
`companion-e2e-record.json` in the shard's evidence. Shard 1 of each system also makes the whole
list of cases on its own runner, with `playwright test --list` and no shard before its browser
run, and keeps it as `companion-e2e-whole.json` beside its record. The `companion-e2e-check` job,
one for each system and both on the Linux runner, makes no list and installs nothing: it runs
`scripts/check-e2e-shards.py` over the artifacts of its system's shards and reads the list from
the newest attempt of shard 1. A case that only one system defines is in that system's list, so it
fails that system's check when no shard ran it, and the other system's check does not know it. A
case is its project, its file and the sequence of its titles. The script fails when a case of the
whole list ran in no shard or in two, when a shard's record is absent, unreadable or empty, when a
record holds a case that the list does not, and when the list is absent from shard 1's artifact,
cannot be read, holds no case or holds one case twice. It also fails for a case of a record that is
no pass, by Playwright's own fields: the outcome `unexpected` (a failure, a time limit, or a pass of
a case that is marked as known to fail), the outcome `flaky`, and the outcome `skipped` with an
expected status other than `skipped`, which is a case that did not run because the run stopped or
was interrupted; a case that the test skips itself has the expected status `skipped` and is no
fault. The gate's
configuration allows no retry, so a flaky case cannot occur and that line is a guard. The script
prints each shard's counts of passed, failed, skipped and flaky cases and their sum. No count of
cases stands in a file, because the list is made in every run. A shard that is run again keeps its
record under the number of its attempt, and the check reads the highest attempt of each shard. The
check job runs unless the run is cancelled, and it fails when a leg of the shard job did not
succeed. The evidence check runs in each shard over that shard's own pictures. A shard that fails
it with every case green either kept no picture, or left one where the run loses it. If it kept
none, it was given no case that writes a screenshot, which is rare: the cure is a test that writes
one, so that the division gives every shard one. If a picture named `kr-*.png` lies in the
temporary directory, a test wrote it outside the evidence directory: the cure is to write it under
the evidence directory. The check stays as it is in both cases.

The opted-in terminal profile's windows run apart from the landing workflow, in `.github/workflows/window-legs.yml`: on a hosted `macos-15` account it installs a published host release, writes the profile into Terminal's real preferences and opens a window, a tab and a second window through Terminal's Shell menu, and each `check=<name> ok=<0|1>` line of its log is one decision: about a set-up step, a menu click, the session list, the application's windows and tabs, the shell startup files or Terminal's profiles, and a read that fails (a window count, a tab count, the session list) fails its decision. The leg runs the windows twice, in the release's default store and in a store with no space in its path, because Terminal splits a command at a space: for the pinned release, the first pass's decisions about sessions are a named known red (`check=known-red-...`, also printed as a warning) until a release carries the fix, and do not fail the job; every menu click, window count, tab count and other decision is a gate, and a decision of the first pass that fails counts as the finding only when the session list answers with no session. It runs when its own files change and once a week, shows that release's writers and `kr new` on that image's account, and does not show a person's own Mac.

Three things stay outside the hosted workflow. Peekaboo's tests drive a person's own macOS desktop
and the permissions it has granted, so they run on the machines of the people who qualify a
release. Parallels virtual machines run there too, since the hosted macOS runners offer no nested
virtualisation; the hosted Windows and Linux runners stand in for those platforms in the workflow.
The physical devices that section 21 requires for final push, background-audio and
network-transition acceptance are the person's own, and no workflow starts them.

The phone jobs run the x86_64 emulator and the arm64 simulator. The `android` and `ios` jobs
compile and lint the other Android architectures and the iOS device architecture, and do not run
them.

### What the plan names to read

The plan says where the report looks. The report takes no default from this repository: `[rust] manifests` and `[ignored_runs] held` are required, and each of the five optional keys below names nothing when it is absent.

`[rust] manifests` lists the manifest of each Rust workspace, relative to the repository. An empty list turns Rust discovery off. Each entry is a workspace's own manifest: the manifest of one of its members is a problem of the map that names the workspace's, and a manifest named twice, with or without a `.` in its path, is refused when the plan loads. The report runs one `cargo metadata` for each manifest and reads the lock from the workspace root that Cargo reports. An absent lock is a problem of the map. So is a package name that two workspaces hold, which names both manifests, because a target is named by its package, its kind and its name. `[ignored_runs] held` is `true` for a tree held to its `[[ignored_run]]` entries and `false` for one that is not.

These five keys are optional, and each names nothing when it is absent:

- `scripts` lists the directories whose files are read for the rows they name.
- `lane_directories` lists the directories whose Kotlin, Swift and Java files are read for the lanes.
- `[typescript] compiler_from` lists the directories whose own `node_modules` holds the compiler.
- `[typescript] skip_directories` lists the names of directories that no TypeScript file is read below, at any depth. An entry is one name, with no `/` or `\`.
- `[terminal_profile] path` names the file that holds the terminal profile the result records. The table is optional and `path` is required when it is present. A plan without the table leaves the profile out of the result, and a field that the file lacks, or a file that is not JSON, gives `unknown`.

`scripts` and `lane_directories` sit at the top of the plan, so a repository with lanes and no TypeScript can name them. `[typescript] packages` is required when that table is present, and an empty list turns TypeScript discovery off. The scripts, the lanes and the case tables still supply their entries when `manifests` and `packages` are empty.

The loader refuses a path in each of seven keys (`[rust] manifests`, `scripts`, `lane_directories`, `[typescript] packages`, `[typescript] compiler_from`, `[terminal_profile] path` and the `config` of a Vitest step, which is read as the plan file gives it and then relative to the step's package), and a script that a step runs, when it:

- is empty, is absolute, or holds `..` or `\`;
- holds a pattern character (`*`, `?`, `[` or `]`), which is refused on every platform before any file is looked for;
- is absent, or is the other kind of place: a manifest, a script, a Vitest `config` and the profile are regular files, and every other key names a directory;
- is a link, or reaches a place outside the repository through a link.

The `covers` patterns of a Vitest step are patterns and not paths, and the loader refuses one when it is empty, is absolute, holds `..` or `\`, holds `?`, `[` or `]`, or holds a component other than `**` with more than one `*`. A component matches by the text before its first `*` and the text after it, so a second `*` would stand for itself.

The paths of `[applications] lock`, of the `file` of an `[[ignored_run]]` entry and of the `package` of a Vitest step, and the patterns in the `files` of `[[case_table]]` and `[[lane]]`, are older keys that this check does not reach.

The files that the map names are relative to the tested root, with one exception: Cargo names a Rust source by its absolute path, and the map shows it relative only when `--root` is an absolute path with no `.` or `..` part. The suffixes of the files read stay constants of the program, because they are the suffixes its parsers read. Two sets of directory names are constants too, because build tools write their output there: a walk never enters a child directory named `node_modules` or `target` (a directory that the plan names itself, such as `scripts = ['target']`, is still read), and the walk of the lanes also leaves out `build`, `.gradle`, `Pods`, `DerivedData` and `gen`, whatever the plan says.

A group that no step uses is refused. The identifier grammar is compiled into the program and holds three bounds only (30 sections, 35 acceptance rows, 10 performance rows), so a tool release does not prove which revision of the specification a repository cites.

### How a step runs

A step runs in its `directory`, a path relative to the repository, or in the repository's root when
the plan names none. The build of a `cargo` step, the listing of its tests and its run all use that
directory, and a script the step runs is looked up there. A `cargo` step runs in the root of a
workspace that `[rust] manifests` names, whether it names its directory or takes the repository's
root, and the loader refuses any other. A directory is a literal path. It is not absolute, it holds
no `..` and no placeholder, it is not a link, no link on its way leads out of the repository, and it
is a directory of the repository when the plan loads.

A step runs with the plan's `[env]` and its own `env`, and its value of a name replaces the plan's.
Every name in `env`, in `[env]` and in `needs` has to be a variable name. On Windows, names that
differ only by case are one variable, so a step's `PATH` replaces the plan's `Path`, and the loader
refuses two names of one table that differ only by case, in `env` and in `[env]`, on every platform.
The loader refuses the names the report sets for each step, in any case, in `env` and in `[env]`:
`KR_TEST_ARTIFACTS_DIR`, `CARGO_TERM_COLOR`, `KR_CONFORMANCE_STEP`, `KR_CONFORMANCE_RECORDS`,
`KR_CONFORMANCE_OWN_HARNESS` and `CARGO_TARGET_<triple>_RUNNER`. A step's command inherits none of
the variables the report sets for its own listing and run (`KR_CONFORMANCE_STEP`,
`KR_CONFORMANCE_RECORDS` and `KR_CONFORMANCE_OWN_HARNESS`), so a report started inside a step of
another report reads none of that report's.

The placeholders are `{evidence}` (the evidence directory), `{root}` (the repository, as an absolute path), `{scratch}`
and `{output}` (the step's own output). `{scratch}` is a directory the run makes under the directory
it keeps its own files in, outside the evidence directory, and removes when the run ends; one that
cannot be removed stays where it is. A placeholder is filled in a step's `command`, in the values of
`env` and `[env]`, and in the `{evidence}` that opens an `output`. Nowhere else: a reason or a
witness line stays as written, and a `directory` holds none. `{output}` belongs to one step, so
`[env]` may not hold it, and a step gives it in its own `env`. A path that a placeholder stands for
has forward slashes on every platform. A `{` with no `}` to close it, or a name in braces that is
not one of the four, is refused when the plan loads. The command of a step that reads Node also
takes `{node_reporter}`, the reporter module that the tool embeds (see "What a Node step reports"),
and no other place takes it.

A step that writes a file for the report to read names it as its `output`, below
`{evidence}/conformance/` (a directory, for a JUnit lane), and passes it to its tool as `{output}`
in its command or in one of its variables. A step that names an `output` has to hold `{output}`, and
a step that holds `{output}` has to name an `output`. A Vitest step, a Playwright step, a Node
step and a lane step each name one, and the report reads that file and no word of the command. The run makes the
directory that holds the output before the step runs, and the tool makes the output. Two outputs
may not be equal or nested, and an output may not be in `logs` or be `result.json`, which are the
report's own. Each part of an output holds only ASCII letters, digits, `.`, `-` and `_`, is not
empty, `.` or `..`, does not end with a dot or a space, and is not a name Windows keeps for a
device: `con`, `prn`, `aux`, `nul`, `com1` to `com9` and `lpt1` to `lpt9`, in any case, with or
without an extension. The loader compares the parts without case, because the file systems of macOS
and Windows take `Logs` and `logs`, and `x` and `x.`, for one file. A step whose output is there
before it runs is not run: another step or command wrote it.

A set-up step (`setup = true`) reads `exit`: the report records its exit status and nothing else. A
step names the set-up steps it needs in `after`. Each is an earlier step of the plan that runs on
every platform the step runs on. The loader refuses an `after` that names no step, a later step or
a step that is not a set-up step, and a set-up step that reads anything but `exit`. A selection that
holds a step holds its set-up steps too, whatever their groups, in the plan's order. When a set-up
step does not exit 0, or cannot be run, each step that names it is not run. It has no log and no
exit status, its error says `not run because its set-up step <number> (<what>) ...`, the tests it
would have run are not run, with those words in their reasons, and the run fails because the set-up
step failed. A step whose set-up step was itself not run, because a set-up step of its own
failed, has an error that ends `was not run, because its set-up step <number> did not succeed`. A
set-up step writes nothing back to the environment: the plan fixes every `env` before any step
runs, and a set-up step leaves what the next steps need in `{scratch}`.

In a plan run in parts, a set-up step that a step names is not cut by count. It goes into every
part that holds a step naming it, directly or through another set-up step, so it runs once in each
of those parts. A set-up step that no step names is cut by count like any other step.

The result's record of a step does not name its `directory` or its `env`. A test's `command` does:
it begins `cd <directory> && ` for a test of a workspace that is not the root, and it repeats the
step's variables whose value holds no placeholder (see "Which tests a step covers"). The result's
toolchain is read in the root with the report's own variables, so a step whose `directory` has its
own `rust-toolchain.toml`, or whose `env` holds `RUSTUP_TOOLCHAIN` or `PATH`, can run a toolchain
that the result does not name.

### Time limits

A step may name a `timeout`, and a plan may name `[[budget]]` tables that steps share. Each is a whole
number of seconds from 1 to 86400. A budget has an `id`, made of ASCII letters, digits, `-` and `_`,
and a step joins it with `budget = "<id>"`. The loader refuses a time outside that range, two budgets
with one `id`, a `budget` that names no `[[budget]]`, a `[[budget]]` that no step names, and a step
that runs on `windows` with either field, because the report cannot end a step's processes there.
Core's plan uses neither field.

A step's time starts with the step, before Cargo's preparation. One deadline covers the build of a
`cargo` step, the listing of its tests and its run. Steps that name a budget spend it in plan order,
by the time they take. A step with both a `timeout` and a budget is out of time at the earlier
deadline, and at a tie the error names the `timeout`. A command whose time is already spent when it
is due to start is not started.

When the time is spent, the report asks the step's process group to end, waits two seconds, then
kills whatever is left of the group, whether or not the step's own process has gone. The step fails
with the error `ran out of its time limit: <n> s`, where `<n>` is the seconds of the limit that was
spent, the `timeout` or the budget. The report's last line in the log has the same words. The step
has no exit status, and the run fails.

When the budget is spent, each later step that names it is not run. It has no log and no exit status,
and its error is `not run because its budget was spent by step <number>`. A failed set-up step comes
first: a step that names in `after` a set-up step that failed, timed out or was not run is not run,
whatever its budget has left. When the budget stopped that set-up step, the error ends
`was not run, because its budget was spent by step <number>`. A step that is not run takes no time
from its budget. A step that its own `timeout` ends spends the time it took, with the two seconds
the kill waits, and stops the later steps of the budget only when that time takes the budget to its
end. A `timeout` alone does not stop them.

A budget is spent in one run, and `--part` runs one part of a plan, so the steps of a budget must
fall in one part. A plan cut into parts that puts them in more than one part, or gives a budget to a
build that opens the plan (every part runs it), is refused before any step runs, with
``the steps of budget `<id>` fall in more than one part: a budget's steps run in one part``.

On macOS and Linux a step with a limit runs each command as the leader of a process group of its own;
a step without a limit runs as before. When the time is spent, the report sends both signals before
it reaps the leader, so they go to the step's group and to no other. A process that holds open a
pipe the report reads after the command has ended (the output of the build, and the output and
error output of the listing and of the call that asks `rustc` for the host), whether it is in the
group or not, keeps the step waiting while it holds the pipe. If it still holds the pipe at the
deadline, the step runs out of time and the report closes the pipe. The kill does not reach:

- a process that leaves the group by starting a session or a group of its own, or that joins another
  group (a daemon, a job-control shell, Node's `detached`, Python's `start_new_session`); when the
  step's own process joins another group, the report waits for it to end;
- a process that the command leaves in the group when it ends in its time and that holds no pipe the
  report reads, because the kill comes only at the deadline;
- a process that the report has no permission to signal (one that runs as another user, for
  example), and a process that a service starts for the step (launchd, systemd, a simulator, the
  adb server);
- a process in uninterruptible sleep: it outlives the kill until its I/O ends, and when it is the
  step's own process, the report waits for it, and a further `INT` or `TERM` does not end the report
  while it waits (`QUIT`, `HUP` and `KILL` still do).

On macOS and Linux, Ctrl-C (INT) and a termination request (TERM) that reach the report while a step
with a limit runs are sent on to the step's group; the report waits two seconds, kills what is left of
the group, records the step as stopped by the signal, starts no later step and ends by the same
signal. A closed terminal (HUP) and every other signal still reach the report only, and a signal that
reaches the report outside a step's wait ends it at once, as before. The step's error is
`stopped by signal INT` (or `TERM`), the log's last line says the same, and each later step is not
run, with the error `not run because the run was interrupted by signal INT`; the result is written as
for a failed run. A report that starts with INT ignored (for example as a background job of a
non-interactive shell) loses that ignore on macOS and Linux from the first command of a step with a
limit, because the report then sets its own handlers for INT and TERM. From then on it takes INT as
described above. A signal that reaches the report while it ends the group of a step that ran out of
its time leaves that step's error, and the last line of its log, as the time limit. Each later step
is not run, with the error `not run because the run was interrupted by signal INT` (or `TERM`), and
the report ends by the signal after it writes its result. A signal that the report finds only after
a command has ended and been reaped stops the step as one that it sends on does: the step's error is
`stopped by signal INT` and no later step runs. The report sends that signal to no process, so a
process that the command left in its group and that holds no pipe stays. An interactive command in the step's group that reads the
controlling terminal, for example to ask for a password, can stop the group, because the group is
not the terminal's foreground group, and the group can stay stopped until the deadline if no signal
resumes it. The read fails at once instead when the group is orphaned (no process of the group has a
parent in another group of the same session, as when the step's own process has ended), or when the
command ignores or blocks the stop signal.

Playwright 1.63.0 starts each browser in a session of its own, so the kill does not reach a browser.
Playwright's test workers are in the step's group. On the request to end they start to close their
browsers, and when they exit they kill them. A browser stays when the kill, two seconds after the
request, ends a worker before that close is complete.

### Which tests a step covers

A `cargo` step that reads the output of `cargo test` covers the targets its command selects in its
workspace, the one whose root its directory is. The report reads the command's flags the way Cargo
does. A target is covered when its package is in the step's set and its kind and name pass the
step's target flags. A run selects the targets its steps cover; a target that ran or was built
without any step covering it stays unselected, and the result reports it as a problem.

A command that gives neither `-p` nor `--workspace` takes the workspace's default members: the root
package, the manifest's `default-members`, or, in a virtual workspace without them, every member.
`-p` or `--package` takes the members whose names match. It may be repeated, written with `=`, and
given a pattern of `*`, `?` and `[...]`. `--workspace` or `--all` takes every member, and `--exclude`
removes the members that match. Cargo ignores `-p` beside `--workspace`, and so does the report. A
plain `-p` name that no member has selects a package of the dependency graph, whose targets the
report does not read.

With no target flag, a step covers each selected package's targets that the manifest says `cargo
test` builds: the library, the binaries and the integration tests, and an example or a benchmark that
sets `test = true`. A test name with no target flag makes Cargo build the library whatever its `test`
key says, then the same targets. `--tests` selects every target that is tested, of any kind.
`--benches` selects every target that is benchmarked: the library, the binaries and the benchmarks
unless their manifest says `bench = false`, and a test or an example that sets `bench = true`.
`--all-targets` selects the library, every binary and every example, and what `--tests` and
`--benches` select. It ignores `--bin`, `--example`, `--test` and `--bench`, as `--tests` ignores
`--test`, and so on for each plural flag; the report reads no pattern that a plural flag supersedes.
`--lib` selects the library. `--bins`, `--examples`, `--bin`, `--example`,
`--test` and `--bench` select targets whatever their manifest says, and the singular flags take a name
or a pattern of `*`, `?`, `[...]` and `**` as a whole path component. A test of the report builds 229
commands in five workspaces with `cargo test --no-run --message-format=json` and requires the covered
set to equal the targets Cargo builds.

A target with `required-features` is covered only when the command turns on each one: with
`--all-features`; with `--features` naming it, or a feature that enables it, as `f` or
`<package>/f`; through the package's `default` feature, unless `--no-default-features` is given; or
through a dev-dependency of the package on itself. Cargo can turn a feature on in other ways, such as
through another workspace member. The report does not read those, and a target that Cargo then
builds shows as a problem of the result. A target that `--bin`, `--example`, `--test` or `--bench`
names stays covered when its features are off: Cargo then refuses the command, and the step's
failure is the reason of the target's tests. The report selects targets as if `--target` were not
given; a test's command repeats each one.

The loader refuses a step that reads the output of `cargo test` and gives a command the report
cannot read. These are a command that is not `cargo test`, which includes `cargo +nightly test` and
any other program, `--manifest-path` (the directory is the workspace), `-Z`, `--exclude` without
`--workspace`, a flag that `cargo test --help` does not list, a flag without its value, `--timings`
with a value, `-h` and `--help`, `--doc`, a package given with a version, a URL or a path, and a
pattern that Cargo refuses: a `[` that no `]` closes, or a run of `*` that is neither one `*` nor
`**` as a whole path component. The refusal names the step and the word.

A Rust test with the standard harness that no step ran is not run, and its reason is the first of
these that applies. A target that has a harness of its own has a reason of its own, and this list does
not apply to it:

- the plan's text for its package, when the platform leaves the package out;
- `<step> built this target, and no run of it can be read from that step (<why>)`, when a step
  stopped after it built the target;
- `no step that ran listed this target; <step> did not build (<why>)`, or `... was <why>`, when a
  step that covers the target failed before it listed anything;
- `no step that ran listed this target, though <step> selects it`, when a step covers the target and
  no listing returned it;
- `no step of this selection covers this target`, when the target's workspace holds a selected step,
  and `no step of this selection covers this workspace`, when it holds none. A benchmark reads the
  plan's text for benchmarks, then `, and` and that sentence. Any other target reads that sentence
  and, after a `;`, the reason of a group that runs nothing on the platform. A benchmark never
  reads both.

A step in a directory is named `cd <directory> && <command>` in these reasons.

A target that a step built or ran and that no step of the selection covers is a problem of the
result: `step <number> built or ran <target>, but no step of this selection covers it: the selection
rule and Cargo disagree`. The run does not pass.

A Rust test's `command` is a POSIX shell line that runs the test with the build its step made. It
comes from one step. Where several steps ran the test, that is the first step whose run failed, else
the first whose run passed, else the first with any run of it; where none ran it, the first step
that covers its target. The test's `needs` come from the same step, so a record never names a command
without the variables that command reads. The command begins `cd <directory> && ` when the test's
workspace is not the root, and it repeats the step's variables whose value holds no placeholder,
written `NAME=value`. Then come `cargo test` and
the words of the step's command before `--`, as the step wrote them and in the same order, less
`--no-run` and, where the test's own flag takes their place (see below), its target flags and its
test names. Those words decide which packages Cargo builds and with which features, platforms and
profile, so the command builds the test's program as the step did. It never narrows the step's
package flags: a command for fewer packages can build the test's package and its dependencies with
other features.

In place of the step's target flags the command gives the test's own: `--lib`, or `--bin`,
`--example`, `--test` or `--bench` with the target's name. Cargo applies that flag to every package
the step selects, and refuses it for a target whose features are off. The command gives it only
when every `-p` name is a member of the workspace, because the report does not read the targets of
another package, and when the step's build made every target the flag names in the selected
packages. Otherwise it keeps the step's target flags and test names, and Cargo runs every program
the step ran. After `--` come the options the step passes the test programs, with their values,
except the filters, `--skip`, `--exact`, `--list`, `--show-output` and `--logfile`, then `--exact`
and the test's name. A test that no step covers gets `--locked`, `-p <package>`, its target's flag
and, for a target whose manifest gives `required-features`, `--features` with them.

The name does not always select one test. A program of the standard test harness runs the tests
whose name is exactly the test's, so a test of the same name in another program that the command
starts runs too. A test name that the command keeps from the step is one more exact name, and its
tests run as well. A program with a harness of its own (`harness = false`) reads its own arguments:
it can ignore `--exact` and the name, and run everything it holds.

The command does not give what the report gives the step: `KR_TEST_ARTIFACTS_DIR`,
`CARGO_TERM_COLOR=never`, the runner, and the option that makes each test program write its record.
A word whose value holds a placeholder is left out, because the run gives a placeholder its value,
and each variable whose value holds one is named in the test's `needs`; such a command can build or
run differently. The command is for the platform of the result: another host builds other programs.
The command of a Vitest test is not changed. The command of a Playwright test is the step's own,
narrowed to the test (see "What a Playwright step reports"). The command of a Node test is the
step's options with the test's name pattern and file (see "What a Node step reports").

## How a test names what it proves

### The identifiers

The report accepts three forms, and only these:

| Form | What it names |
| --- | --- |
| `KR-REQ-SS.II` | A requirement row: a two-digit section of the specification, 01 to 30, and a two-digit row, 01 or later |
| `KR-ACC-NNN` | A row of section 21's acceptance table, `KR-ACC-001` to `KR-ACC-035` |
| `KR-PERF-NNN` | A row of section 27's performance table, `KR-PERF-001` to `KR-PERF-010` |

A requirement row can be followed by more rows written short, joined by a comma, "and", "or" or a
slash: `KR-REQ-09.12, 09.13` names two rows. Nothing else continues a list.

Anything else that starts like an identifier is refused, and a refused mention stops the report
before it runs anything, naming the file and the line. That covers a bare section (`KR-REQ-09`), a
number of the wrong length, a row past the end of its table (`KR-ACC-036`), a bare family name and
any other family written the same way. Read loosely, an almost-right key would count a test for a
row that does not exist.

### Rust

| Form | What it keys |
| --- | --- |
| A documentation comment on a test function, or a plain comment directly above it with no blank line between | That test |
| A comment inside a test function's body | That test |
| A test function whose name spells an identifier in snake case: `kr_req_11_07_...`, `kr_acc_004_...` | That test. A name that spells no accepted form is only a name |
| A module comment (`//!`) of test code | Every test in that module and the modules inside it |
| In test code, a comment block with a blank line after it | Every test from there to the next such block, or the end of the module |
| In test code, a comment on a function | Every test of the same target whose body calls that function, inside the boundary below and where the report proves from the target's own source that the compiler resolves the call to it |
| A `covers` field of a `const` or `static` case table | Every test of the same package whose body names the table |

Test code is a test or bench target, or a module compiled under `cfg(test)`. A comment on product
code (a module's documentation, a function, a constant) is a reference: it is listed with the
identifier and it is never a test.

A test is keyed by its name, so a target defines each test name once. Two definitions of one name,
each under its own `cfg`, are a problem that names both: a build has at most one of them, and the
report does not work out `cfg`, so it cannot say which one ran. The report stops before it runs
anything.

#### Helper keys and their boundary

A function of test code whose comment names identifiers is a helper: the tests that call it are
keyed to them. The report reads those calls from the source, not from the compiler, so it keys a
helper only inside a boundary that it checks. A target outside the boundary stops the report; it
never earns a key.

These conventions hold in every file of a target that has a helper, which is every file the target
compiles:

- A helper's name is written only as a function's name among a module's items, as a call
  (`helper(...)` or `path::helper(...)`, with or without a turbofish), or as the last name of a
  plain `use` among a module's items that the report follows to a function of that name. Anywhere
  else is a problem: a binding or a parameter, a field, a method or a value, a rename with `as` to
  or from the name, a type, trait, module, constant, static, macro or enum variant of that name, a
  function of that name inside a function, a block, an implementation, a trait or a macro, a path
  through the name (`helper::...`), a `use` of it anywhere but among a module's items or one the
  report does not follow (`use ::name::helper` names another crate), or the name after `dyn`,
  `impl` or `?`.
- No helper is named like a keyword or like one of the traits a type writes like a call (`Fn`,
  `FnMut`, `FnOnce`, `AsyncFn`, `AsyncFnMut`, `AsyncFnOnce`).
- The names the report trusts keep their meaning: `std`, `core` and `alloc`; `serde`, `tokio`,
  `rustfmt` and `clippy`; the standard library's macros the report reads through (`assert`,
  `assert_eq`, `assert_ne`, `dbg`, `debug_assert`, `debug_assert_eq`, `debug_assert_ne`, `eprint`,
  `eprintln`, `format`, `format_args`, `matches`, `panic`, `print`, `println`, `todo`,
  `unimplemented`, `unreachable`, `vec`, `write`, `writeln`) or passes over (`cfg`, `column`,
  `compile_error`, `concat`, `env`, `file`, `include_bytes`, `include_str`, `line`, `module_path`,
  `option_env`, `stringify`); the attributes `test` and `derive`; the standard library's derives
  (`Clone`, `Copy`, `Debug`, `Default`, `Eq`, `Hash`, `Ord`, `PartialEq`, `PartialOrd`) and serde's
  (`Serialize`, `Deserialize`). No file declares one of them: no `mod`, `macro_rules!` or `macro`
  of that name, no `as` that gives the name to something else, and no `use` that brings in
  anything else by it. A `use` of the standard library's own item (`use std::fmt::Debug`), of
  serde's derive from `serde`, or of one of the crates by itself (`use tokio;`) is fine. No item,
  `use`, `extern crate ... as` or generic parameter declares a crate root (`std`, `core`, `alloc`,
  `serde`, `tokio`, `rustfmt`, `clippy`): a path starting at that name would find it instead. A
  value, a field or a later name of a path declares nothing such a path could start at. The
  package names no dependency `std`, `core` or `alloc`.
- Everything outside comments, literals and lifetimes is ASCII, identifiers included: the compiler
  compares identifiers once it has normalised them, and the report compares them as written.
- The report reads every file the target compiles, as the compiler does: no module file is
  declared anywhere but among a module's items (inside a function, say, where the report does not
  follow it), no module's files are chosen by a `cfg_attr`, no module's own file carries a `path`
  attribute (or a `cfg_attr` that may set one) among its inner attributes, which moves where the
  compiler looks for its modules, every `path` attribute's value is a string of printable ASCII
  written without an escape, no file's first line starts `#!` without `[` right after it (the
  compiler reads such a line as a shebang or as an attribute by rules on whitespace and comments),
  and every declared module has its file.
- The target is of the 2018 edition or later.

The report checks the names on tokens, with no regard to what the compiler would make of them, so
it errs towards a problem: text inside `stringify!` counts, as does a macro's definition; only a
plain `use` of a helper's name is followed further, through the report's reading of the modules.
Each problem names the file and the line. A target with one keys no test through a helper, and the
report stops before it runs anything.

A macro's body is read like any other code, but where a macro's definition or arguments hold a
metavariable or a repetition (`$name`, `$( ... )*`), its tokens do not show the code it writes: a
metavariable stands for whatever the macro is handed, a keyword or a `.` included, and a repetition
for any number of copies of what it holds, none included. So inside such a macro, on top of the
conventions above, a keyed helper's name is a problem however it is written, and a name the report
trusts is one unless it names a metavariable (`$core`) or is written where the macro cannot make a
declaration of it: invoked (`assert!`), before `::` and a name other than `self`, `super`, `crate`
or `Self` (`std::mem`, but not `core::self`, which brings `core` in inside a use tree's braces),
after a `.`, or inside an attribute (`#[derive(Debug)]`). What another macro makes of the tokens it
is handed falls under the rules on where that macro is invoked, below.

A repetition that opens or ends inside an item's header is a problem, because the report could not
tell where the item's name, generic parameters or body are. A header runs from a keyword written in
the tokens (`fn`, but for a function's type `fn(...)`; `struct`; `enum`; `union`; `trait`; `type`;
`impl`, in a type as well as an item; or `mod`) to its body, its `;` or the end of the group it
stands in, and the groups it holds, a macro's braces (`ty!{}`) among them, are no part of it. A
repetition that holds whole items (`$( #[test] fn $name() { ... } )*`) splits no header.

What a macro makes, the macros it invokes included, counts as made where it is invoked, and a name
the macro is handed there (`make!(core)`) is only an argument, which cannot earn a key: a macro
invoked among a module's items declines every helper key of its target; one invoked in a test's
body declines that test's calls, unless it is one of the standard library's macros above, named by
its bare name (a call inside `assert!(...)` is read as the test's own); what a macro invoked in a
function, an implementation or a trait makes stays inside it; a macro invoked in a foreign block
(`extern "C" { ... }`), whose items are its module's own, is a problem; and the compiler reports a
standard macro's name as ambiguous wherever a macro that another macro makes and exports would
take it.

The report does not model build scripts, `include!`, procedural macros other than the trusted
derives and `tokio::test`, the expansion of any macro, or `cfg`. None of them earns a key: the
conventions cover what could let one through unseen, and the rules below decline the rest.

Inside the boundary, a call keys a helper only where the report proves, from the target's own
source, that the compiler resolves it to that helper in every build. It follows module definitions,
`crate`, `self` and `super`, a `use` that keeps the item's own name, and globs, each judged by who
may name what it brings in. Where it cannot prove the call, the call keys nothing, and the helper's
identifiers stay references that the result lists with the reason. That happens when:

- the calling body may bind the call's first name itself: a local of any kind, a closure's
  parameter, a nested item, a module the body declares, or a `use` or glob in the body;
- a macro or attribute in or on the test may rewrite or re-scope the call: a macro in the body other
  than the standard library's above by their bare names, a `cfg` in the body, which may compile the
  call out, and an attribute on the test or in its body other than the built-in ones the report
  knows (`allow`, `cfg`, `cold`, `deny`, `deprecated`, `doc`, `expect`, `forbid`, `ignore`,
  `inline`, `macro_export`, `macro_use`, `must_use`, `non_exhaustive`, `path`, `recursion_limit`,
  `repr`, `should_panic`, `track_caller`, `warn`), `#[test]`, a derive of the trusted ones with
  serde's helper attribute, a `rustfmt` or `clippy` tool attribute and `#[tokio::test]`.
  `tokio::test` is trusted only where the package takes `tokio` from crates.io under that name, as
  its lockfile resolves it, and the tool attributes only where no dependency takes the tool's name.
  Any other attribute, built into the compiler or not (`#![no_std]`, say), counts as one that may
  rewrite what it is on;
- an attribute on the helper, on its module or on a module around it or around the test is other
  than one of those built-in ones: there, a tool's attribute counts as one that may rewrite what it
  is on too;
- the target brings in names its source does not list: an item under `#[macro_use]`, an
  `extern crate`, a macro invoked among a module's items (`include!` among them), an item under an
  attribute other than the trusted ones, or a glob from outside the crate and the standard library
  (a glob from the root of the paths, `use ::name::*`, included);
- the helper is under a `cfg` of its own or of a module around it, other than exactly `cfg(test)`
  and the crate root's own `cfg`, or its module takes its name twice, or its module is declared
  twice;
- a module on the way takes a name the path follows twice or under a `cfg`, or takes the called
  name for something other than a function or a named `use`;
- the call goes through a renaming `use`, a glob the report cannot follow or a visibility it cannot
  work out, starts at the root (`::name`), or comes after a qualifier (`<T>::name`).

The report reads each target's crate root as Cargo describes it and follows every `mod`
declaration among a module's items as the compiler does, so a test is named exactly as the test
harness names it. A `path` attribute is read from the directory of the file it is in at the file's
top level, and from the inline module's directory inside one; on an inline module, written before
it or at the start of its body, it names the directory of the modules inside; and the file it names
keeps its own modules beside it, as a `mod.rs` does. A module whose file is not there, whose files a
`cfg_attr` may choose, whose `path` attribute's value is anything but printable ASCII written
without an escape (a line break the compiler would normalise included), or whose own file carries a
`path` attribute among its inner attributes is a warning, and in a target with a helper a problem.

### Case tables kept as data

| Files | Run by |
| --- | --- |
| `tests/shells/*/*/case.json` | `kr-shell-integration --test qualification every_case_holds_against_the_package_it_names` |
| `fixtures/shell-bridge/*.json` | `kr-shell-integration --test harness every_committed_scenario_holds_against_the_contract` |

Each file's `covers` field keys the test that runs its cases. The report checks that the test exists
and refuses to run when it does not.

### Tests an ordinary run leaves out

A test annotated with `#[ignore]` will not run under `cargo test` unless either the `--ignored` or `--include-ignored` flags are passed. If such a test is keyed to a row, it is that row's evidence, so a step of this repository has to run it. The plan file's `[[ignored_run]]` table has an entry for each target that has keyed ignored tests. Each entry gives the whole of one line of a script or a workflow. The file must hold a line with exactly those words, after joining any line continuations and leaving out a comment at its end. Only a space or a tab separates words. When an entry's line is a workflow's `run:` field, a plain scalar where a backslash does not continue the line, no line of that file that begins `run:` is joined to the next. Every other line that ends in a backslash is. A word added to the line, changed in it or taken out of it (a flag, a filter, a redirection, or anything that stands before or after the command) makes a line the entry does not give, and the map refuses it and shows the nearest line, until the entry is changed to the line as it now is. A line that selects tests with `--exact` names each test the entry covers. For entries whose tests are named by a call, the names stand on lines that begin with the call's words. A step of the report's own plan is found in the plan instead, and a test that a target's own tests start as a process is found by the flags that ask for it by name, next to each start of its helper. The map refuses a keyed ignored test that no entry covers, an entry whose line is gone, and an entry that no keyed ignored test needs. An entry for tests that a person runs, or that nothing runs yet, is not refused and is printed as a warning on every map. The map only examines the text of a line, and does not check whether control reaches it, what the script does with its result, the environment a step sets, or what other syntax makes of a line. It takes an entry as written, so it does not read a filter in the line an entry gives. A line that holds a NUL, a carriage return or another Unicode line break is joined to the next, and is never a line the map matches. A test ignored conditionally with `cfg_attr` on some platforms is not an ignore, since the test still runs under a normal invocation on the other platforms.

### TypeScript

The report reads TypeScript with a compiler that the tested tree has installed, or that the command
line names (`tests/conformance/typescript-facts.mjs`, which the program embeds), so a comment marker
inside a string, a template or JSX text is never taken for a comment. The compiler is the package
`node_modules/typescript` of the first directory in the plan's `[typescript] compiler_from` that
holds one, loaded by its own path: no parent directory and no `NODE_PATH` is searched. A package that does not load is an error that the map reports, and the next directory's compiler does not take its place.
`--typescript-compiler <directory>`, which `map` and `run` take, names a directory instead and
replaces `compiler_from`. A tree with neither has no compiler: the map says so and names the install
command. The result records the compiler's version in `run.toolchain.typescript` and leaves the field
out when the run read no TypeScript.

A call is a test when its callee starts with `it`, `test`, `describe` or `suite` (with modifiers such as
`.skip`, `.only` and `.each(table)`; a call of `controls.describe` is not one) and its first argument is a string or a template, or an arrow
function or a function expression follows its first argument. A function passed by its name does
not make a call a test: `it('title', callback)` is one because of its title, and `test.skip(condition, callback)` is not one. A `test.skip(condition, reason)`, a `test.step`, a `test.use`, a `test.extend`, a call on `test.info()` and the
four hooks (`beforeAll`, `beforeEach`, `afterAll` and `afterEach`), with a title or without one, are
not tests.

- A comment inside a test's body keys that test.
- A comment directly above a test call, with no blank line between, keys that test; one above a
  `describe` keys every test inside it. A comment of several `//` lines is one comment.
- A comment before the file's first statement keys every test in the file.
- A test's title keys it, and a `describe`'s title keys every test inside it.
- Any other comment is a reference.

A test declared once for a table of cases (`it.each`, `test.each`) is as many tests as the table
has rows. Each is recorded under the title the run gave it, with a command that runs that one row.
Rows that share a title are told apart by their place among the rows with that title, and the
command that selects the title runs them all.

### What a Vitest step reports

A step with the `vitest` reading runs the tests of one package, which `package` names. Two keys are
optional. `config` is the configuration file the step runs with, relative to the package. `covers`
lists patterns, relative to the repository, for the files whose tests that configuration runs (`*`
stands for one path component and `**` for any number); a step that names none covers its package's
directory. A package that Vitest runs under two configurations has a step for each, and a test belongs
to every step whose `covers` match its file. A step whose report holds a case for a file that none of
its `covers` match is a problem of the result, one for each such case, and the run fails: the step's
`covers` and its configuration disagree.

The report reads a step's output as Vitest's JSON report, which needs `--includeTaskLocation`, so
each test has its file, the line its call starts on and its titles as the run gave them. A test's
`command` is `pnpm --dir <package> exec vitest run [--config <config>] <file> -t <pattern>`. It
carries the `--config` of one step. Where the reports of several steps hold the test, that is the
first step whose run failed, else the first whose run passed, else the first whose report holds it.
The command leaves out the reporter's own words. The pattern matches both ways Vitest joins titles: Vitest 5 joins them with ` > `, and Vitest
4 with a space.

Each case in a report reads as one of four outcomes:

- `passed` and `failed` are the report's own.
- `skipped` in a file that did not fail, and `todo`, read ignored, with the status in the reason.
- In a file whose status is `failed`, a test the report holds as `skipped` or `pending` reads not
  run. Vitest gives the same status to a test its author skipped and to a test that a failed
  `beforeAll`, a failed hook or a failed collection stopped, so the reason says that the report
  cannot tell the two apart. A test its author skipped in such a file therefore reads not run, never
  ignored.
- A test the report holds as `pending` in a file that did not fail reads not run, because the report
  holds it with no result.

The reader knows the statuses that the installed reporters write: `passed` or `failed` for a file, and
`passed`, `failed`, `pending`, `skipped` or `todo` for a test. A file or a test whose status is
missing, is not text or is another word makes the report unreadable, and its step fails whatever its
exit status.

A file that failed with no failed test in it, which is what a failing hook or a failed collection
leaves, adds an error to the step: the file's own message, or a sentence that says it failed and
names no failed test when the message is empty. A step whose report holds an error has failed, and
the cases it holds still count. A report that holds no test and no error is no report: its
step fails with `the report holds no test`.

Vitest's report has no count of retries. A test that passed on a retry has `status: "passed"` and
keeps the failure messages of the attempt that failed, and this reader does not read that sign: such
a test reads passed, with no flag, and no Vitest report sets `flaky`. A Playwright report does (see
"What a Playwright step reports"), and a Node report does not, since Node does not retry a test.
A reason with the word "flaky" in it does not count.

A case's key is its file, its line, its titles and its project (Vitest has none). Cases with
different keys pair across steps by key. Cases that share a key in one step are numbered in the
report's order, and the name of each ends with its place (`row 2 of the 3 with this title`). Across
steps the report never pairs such cases by their place in the list. Equal counts show no
correspondence: a configuration that reports its first row passed and its second ignored cannot be
matched to one that reports them the other way round, and a row that never passed would read passed.
Two steps' cases pair only when both give the same `identity` token, which a tool supplies when it
has a stable identifier for each case, and Vitest has none. The rows stay separate. Each is a test
with one run, its name ends with the number of its step, and its reason says `rows of this title
could not be paired across steps`. A table of tests with equal titles that two configurations both
report shows twice as many records as it has rows.

The result tells two records apart by where the test stands (its file, line, project and titles, and
the row it is among the step's cases with one key), and never by the name it shows. A test's name
holds its file and titles, and names the project where the tool gives one. Two tests of one file
with equal titles at two lines, or one title run under two projects, are two records, each with its
own outcome and flag.

A keyed test has one run for each step with a readable report that holds it, and the outcomes
combine as for any test. When another step's readable report holds the test, a step that covers it
and whose report lacks it adds no run, and neither does a step that never started or left no
readable report. With two configurations each lacks the other's tests, and that counts against
neither. A step with no readable report is still a failed step and fails the run.

When no readable report holds the test, each step that covers it adds one run, and the outcomes
combine as for any test, with failed before not run:

1. A step that never started is not run, and its reason comes first: a set-up step it names failed
   (see "How a step runs"), or its budget was spent (see "Time limits").
2. Any other step that left no readable report is failed, with its error. That holds for
   a non-zero exit with no file, an exit 0 with no file, a file that is not JSON or not a Vitest
   report, an empty report, and a step that stopped before its command because a variable in its
   `needs` is not set.
3. A step whose report is readable and lacks the test is not run, with `the step's report did not
   hold this test`.

Each reason begins with the step's number when more than one step covers the test. A test that one
step attempted and could not read reads failed even when another step never started. A test that no
step covers is not run, with the reason of the first selected group that has a Vitest, Playwright or
Node step and a `[[group_absent]]` entry for this platform or, when there is none, the plan's `[unrun]
typescript` text. The entry fits a group that runs nothing on the platform, as on Windows, and a
group that runs only some of its tests there. Core's plan gives macOS an entry for the `typescript`
group, and a macOS run reads it for every keyed TypeScript test that no step the run executed
covers: an end-to-end test, which only the Linux report runs, and a unit test in a part of the run
that holds none of the group's steps. The text of the entry says both.

### What a Playwright step reports

A step with the `playwright` reading runs the end-to-end tests of one package, which `package`
names, and reads the JSON report that Playwright writes. It takes `covers` as a Vitest step does,
and covers the package's directory when it names none. It takes no `config`, because its command
names the configuration it runs with. A Playwright step needs two things, and the loader refuses a
step that lacks either:

- The command selects the JSON reporter: `--reporter=json`, `--reporter json` or a list that holds
  it, such as `--reporter=list,json`. A reporter named on the command line replaces the
  configuration's, and the last `--reporter` counts.
- The step's `env` sets `PLAYWRIGHT_JSON_OUTPUT_FILE` to `{output}`. That variable wins over the
  configuration's `outputFile` and over `PLAYWRIGHT_JSON_OUTPUT_NAME`, and Playwright resolves a
  relative value against its working folder, so the value is the absolute output.

The reader reads the reports of Playwright 1.63, every patch release of that line. It refuses a
report whose `config.version` is absent, is not text, or is not `1.63.` and a patch number, and it
names the version it found. A version with no patch number, with a patch that is not a number, or
with text after the patch (`1.63.0-next`) is refused. To read another line, capture its reports as
the fixtures in `tests/conformance/tests/fixtures/js-reports` are captured, with a `PROVENANCE`
file that names the version and the commands. Then check the reader's list of options that take a
value (`VALUE_OPTIONS`) against the `playwright test` options of that line, and add the line to the
reader's list of versions. An option that the list lacks loses its value in a test's command, since
the reader takes the value for a file filter.

A spec's `file` is relative to the report's own `config.rootDir`, which is the folder of the tests
unless the configuration says otherwise. The reader joins the two and makes the path relative to
the repository, with forward slashes. A file outside the repository keeps its absolute path, which
no key names: a failed test there is a failure that no identifier holds, and a step whose `covers`
is narrower than `**` reports it as outside its cover. Each project runs a spec's tests, and each
test of the report is one project's, a case of its own with the project in its key, so a title that
two projects run is two records. When Playwright runs in its root folder it merges the
projects of one spec into one spec of several tests, and from any other folder it writes one spec
for each project. The reader reads every test of every spec, so both layouts give the same cases.
The report has no identifier for one test (the `id` of a merged spec is its first test's), so a
case has no `identity` token. Cases whose file, line, titles and project are unique in each step
pair across steps by that key. A key that a step holds more than once stays unpaired across steps,
since only a token could pair such rows. `repeatEach` above 1 makes such keys; no capture in the
fixtures runs with it, and where Playwright merges a project's repeats into one spec the reader
reads them as several cases of one key.

A test reads by its own `status`, its `expectedStatus` and its attempts:

- `expected` is passed. A test declared with `test.fail()` that failed reads passed.
- `unexpected` is failed. A test declared to fail that passed reads failed, and the reason says that
  its author declared that it fails.
- `flaky` reads passed, with the flag set and the failed attempts named in the reason, when an
  attempt came to what the test expected. Playwright 1.63.0 also gives `flaky` to a test with a
  failed attempt and then a skip its author declared, and no pass. That test never passed, so it
  reads failed with no flag.
- `skipped` has two meanings. A test whose attempts were all skipped while it expected to be skipped
  is a declared skip (`test.skip`, `test.fixme`) and reads ignored, with the annotation's kind and
  the text its author wrote. Every other skipped test reads not run, with a reason that says the
  runner did not run it: a test with no attempt (the run stopped first), a test with an interrupted
  attempt, and a test whose attempt was skipped while a pass was expected (the tests after a failure
  in a serial group).

A damaged report is refused, never read as a pass, and its step fails whatever its exit status. The
reader refuses a report with no `suites`, `errors` or `stats` of the right type; a suite with no
`specs` list or with a `suites` member that is not a list; a spec with no test; a test with no
`expectedStatus` or `results`, an attempt with no retry number or status, or a status or an
expected status that the reporter does not write; a retry number that cannot be counted; a test
whose attempts do not give the status it reports (a test reported `expected` with an interrupted
attempt, for one); and a report whose `stats` count other tests than it holds, since Playwright
counts every test it ran and every test it did not run. Each top-level `errors` entry is an error
of the step: the first line of its message, without colour codes. A step whose report holds one has
failed, and the cases it holds still count. A file that throws while it loads leaves the report
with that error and no test at all: the tests of the files that load are not in it either. A
report that holds no test and no error is no report, and its step fails with `the report holds no
test`.

A test's `command` is the step's command narrowed to the test, as far as the tool can read it. The
`test` subcommand is a `test` word right after `playwright` or after the path of Playwright's
`cli.js` (`playwright/cli.js`, `playwright-core/cli.js` or `@playwright/test/cli.js`). A package
script called `test`, or a folder called `test`, is no subcommand. A command with no such word is a
wrapper's, whose words the tool cannot read, and it keeps every word it has. The command leaves out
the reporter options, the words that hold a placeholder, the step's own `--project` and `--shard`
words and, after the subcommand, its file filters, since Playwright adds filters and projects
together and a shard can leave the test out. The step's variables that hold no placeholder come in
front, with `cd <directory> && ` before them where the step has a directory.

The test's own `--project=<project>` and its file and line come right after the subcommand, before
every other word of the step. No option of the step then takes them as its value (a bare
`--update-snapshots` takes the next word that is no option), and no `--` comes before them:
Playwright reads no option and no file filter after `--`. A wrapper's command takes them before its
first `--`, or at its end. The project is one word because `--project` takes every word after it as
a project's name. Playwright matches a project's name without regard to case, so `--project=one`
also runs a project named `One`. The file is a pattern that starts at a folder and ends at the
file's end, `(^|/)<file>$:<line>`, which is how Playwright matches a file filter. It is read without
regard to case, and a file of the same name below another folder of the same path still matches. A
word that holds a placeholder is left out whole, so an option and its value that hold one belong in
one word (`--output={evidence}/x`).

A command that can run more than the test it stands beside says so in a note in front of it,
`: '<words>' && <command>`, which every POSIX shell runs as nothing. The note says `this command
runs every case at this line` where the step's report holds more than one case at the test's line
and project (the tests that one call declares share a line), and for a test that no report holds,
which runs in every project. It says `may run more than this case` where the project's name holds a
`*`, which Playwright reads as a wildcard and gives no literal form, and where the step's command
names no `test` subcommand: the step runs Playwright through a script, and the words of that script
may select tests. The wrapper's own words stay in the command, with its environment.

A test that no report holds never gets the command of another runner. The plan's steps decide, in
every group and on every platform, whether the run selects them or not. The test gets the command
of the Playwright step that ran and covers its file, when only Playwright steps of the plan cover
it. It gets none when the Playwright step that covers it did not run in this result, and none when
a Vitest step covers the file too. A run of the unit tests alone therefore gives a browser test no
Vitest command.

A file that a `[[lane]]` entry names is shown as not built whatever step covers it, so the plan of a
tree with a Playwright step names no lane for the files that step covers.

### What a Node step reports

A step with the `node` reading runs the tests of one package with Node's own test runner, which
`package` names, and reads the report that the tool's reporter writes. It takes `covers` as a Vitest
step does, and covers the package's directory when it names none. It takes no `config` and no
`lane`. Its command is `node --test` with two options that the loader checks:

```toml
command = ['node', '--test', '--test-reporter={node_reporter}', '--test-reporter-destination={output}', 'units.test.mjs']
```

- `{node_reporter}` is the absolute path, with forward slashes, of the reporter module that the tool
  embeds (`tests/conformance/node-reporter.mjs`). The run writes it to `{scratch}` before the first
  step starts, and it goes when the scratch directory goes. No other place takes the word: the
  loader refuses it in the command of a step with another reading, in a variable and in an
  `output`.
- Both options are written in the `=` form, once each. A step that lacks either, names either twice,
  or writes either as two words (`--test-reporter {node_reporter}`) is refused when the plan loads,
  with the form to write. Node pairs a destination with a reporter by position, and the loader reads
  a word of `node --test` that does not start with a dash as a test file, so a value in a word of
  its own would be taken for one. The same holds for every option of the step with a value: write
  `--import=<module>`, not `--import <module>`.
- The command runs `node` itself and holds no `--`. The command of a test starts with the step's
  program and puts the test's name pattern among the options, so another program in front of `node`
  would receive the pattern, and a `--` would turn it into a file. The loader refuses both.

The module writes JSON lines. The first is
`{"type":"node:version","version":"22.23.2"}`, naming the Node that ran. Each line after it is one of
Node's `test:start`, `test:pass` and `test:fail` events, as `{"type": ..., "data": {...}}`, with the
names Node gives its fields: `name`, `nesting`, `line`, `column`, `file`, `skip`, `todo`,
`details.type` and, for a failed test, `details.error` with `failureType`, `exitCode`, `signal` and
`message`, the first line of the failure's own message.

Node reads the `--test-reporter` value as a module specifier. It reads the drive letter of an
absolute Windows path such as `C:/...` as a URL scheme and refuses it (`ERR_UNSUPPORTED_ESM_URL_SCHEME`),
and it loads the same module as a `file:` URL. A node step on Windows therefore needs the module as a
`file:` URL, which `{node_reporter}` does not give: the placeholder is a path with forward slashes,
and no node step has run on Windows.

The reader reads the reports of Node 22.23, every patch release of that line, and refuses any other
version, a version with no patch number, a patch that is not a number and text after the patch,
and it names the version it found. To read a new minor of Node, capture its reports as the fixtures
in `tests/conformance/tests/fixtures/js-reports` are captured, with a `PROVENANCE` file, and check
the failure words below against that line. Then add the line to the reader's list of versions.

Each test of the report is a case with the file Node gives it, the line its call starts on and its
titles, which the reader builds from the events that started before it, by nesting: Node writes a
test's end after the events of the tests inside it. A report whose events do not nest is refused,
since the reader would guess their titles. The reader refuses each of these with words of its own:
tests of one file that run side by side; a test that ends twice, or ends with no start; an end at a
depth where a test inside it is still open; a start over a test that has not ended; and a report that
ends with a test still open, as a run that stopped early does (a clean exit from inside a suite). A suite
is no case. The cases of a loop that declares several tests at one line are several cases of one
key, and the aggregation pairs them by their place, as for the other readers. A case has no
`identity`, since Node gives a test none, and none is flaky, since Node does not retry a test.

A test reads by its events:

- A passed event is passed and a failed event is failed. A test whose own hook (`beforeEach`)
  failed is failed.
- A test with `skip` or `todo`, as `true` or as text, reads ignored, whether Node passed or failed
  it, since Node does not fail its exit for a failing to-do test. The reason is the text, or `skip`
  or `todo` where the author wrote none, and `skip` wins where a test has both.
- A suite whose `before` or `after` hook failed (`hookFailed`) is an error of the step, with the
  suite's titles and the first line of the failure. Node cancels the tests under a failed `before`
  hook (`cancelledByParent`), and they read not run, with the reason that their suite's set-up hook
  failed, so a keyed test under a failed hook never reads passed.
- A suite that failed because a test in it failed (`subtestsFailed`), or because its parent ended,
  adds nothing, since the test holds the failure. Any other failure of a suite is an error.
- Any other test that Node cancelled (`cancelledByParent`, as for the child of a test that timed
  out) reads failed, with the reason that its parent ended before it did. A cancellation counts as
  the set-up's only until a test, or a suite that ended for another reason, ends over the cancelled
  test: a hook of a suite above that fails later, in its `after` hook for one, does not change it.
- Node reports each file it runs as a test named by the file's path, on line 1. When the file declares
  no test, or the name pattern selects none in it, that test passes and the reader drops it. When the
  file fails to load, that test fails, and the reader gives the step an error that names the file
  and its exit code.

The reader refuses a report that is missing, a line that is not JSON, an event of another type, an
event with a field the reader needs missing or of the wrong type, and a report whose version it does
not read. A report with no test and no error is no report, and its step fails with `the report holds
no test`. A report that holds an error is a failed step whose cases still count, as for the other
readers. A step whose report holds a case for a file that none of its `covers` patterns match is a
problem of the result.

A test's `command` is `node <options> --test-name-pattern=<pattern> <file>`, with the step's
variables that hold no placeholder in front, and `cd <directory> && ` before them where the step has
a directory. The options are the words of the step's command that start with a dash and hold no
placeholder, so the reporter's two options and the step's test files stay out, and the file is
relative to the step's directory. The pattern starts at `^`, ends at `$` and holds the test's titles
joined by one space, each with its regular-expression characters escaped. Node matches a pattern
against a test's own title and against the titles above it joined by one space, so ` > ` between
titles matches nothing.

Node also selects a test when the pattern matches the name of a test or a suite above it, not only
the test's own title. A command can therefore run more than the test it stands beside, and it says
so in a note in front of it, `: '<words>' && <command>`, which every POSIX shell runs as nothing:

- `may run more than this case: another test of this file has the same titles`: the report holds a
  second case in the file with the same titles, as the rows of a loop that give one title do. The rows
  of a loop whose titles differ have no note.
- `may run more than this case: other tests of this file match its pattern through a name of their
  own or of a suite or test above them`: the test has tests inside it, or is named like a suite.
- `may run more than this case: it is declared inside another test, which runs with all the tests
  inside it`: Node runs no test whose parent test the pattern does not select, so the command of a
  test declared inside another test is the parent's.

A test that no report holds gets no command from a Node step, since the command needs the titles that
only a report gives. It gets none from another runner either: a test that a Node step covers never
gets the command of a Vitest or Playwright step, and a plan with a Node step gives an unrun test no
Vitest command.

A selection that holds a Node step reads TypeScript, as one with a Vitest or Playwright step does.
The map keys a package's tests with the same compiler and facts script whatever runs them, and a
JavaScript file of the package is read like a TypeScript one. The map keys a call by the name of its
callee, so `test`, `it`, `describe` and `suite` are keyed from a default import (`import test from
'node:test'`) and from named imports (`import { test, describe } from 'node:test'`). The line that
Node reports for a test is the line the map keys, for a call split over several lines, a `describe`
and its tests, a loop and a chain of modifiers. The limits are these:

- An aliased import (`import { test as check } from 'node:test'`) and a subtest declared with
  `t.test(...)` are not keyed.
- The tests inside a `describe.skip(...)` give Node no event, so a keyed test there reads not run.
- A report whose tests run side by side is refused, as above.

### Tests another toolchain builds

| Files | Where they run |
| --- | --- |
| `apps/companion/native/android/src/test/**` | The `phones` group in the Linux report, with Gradle |
| `apps/companion/native/ios/Tests/**` | The `phones` group in the macOS report, with Xcode in an iPhone simulator |
| `apps/companion/native/platform/ios/Session/Tests/**` | The `phones` group in the macOS report, with Xcode on the Mac itself |

A lane that a step reads names that step in its `step` key, the `id` of a step that reads a lane,
and the report reads the lane's tests from the results of that step and no other: the two Xcode
lanes read the results of their own runs, whichever ran first. The plan is refused at load when a
lane names a step that the plan does not hold or that does not read a lane, and when a step that
reads a lane is named by no lane. A comment in a Kotlin or Swift file
of the first three lanes keys what it stands next to. A comment
directly above a test, with nothing but comments between them, or inside its body, keys that test
alone: a Kotlin function annotated `@Test` (a quoted name is the text between its backticks), or a
Swift method of a class whose name begins with `test` and that takes nothing. A comment directly
above a class, its attributes included, keys the tests of that class; a comment before the first
line of code keys every test of the file. Any other comment, between the tests of a class or in a
helper, keys nothing and is listed as a reference. A failing case therefore fails the rows its own
comment, its class's comment and its file's head name, and no other. The report reads the classes
and tests a file declares from the lines outside every brace, comment and string: the classes begin
with modifiers, attributes and `class` (a Kotlin or Java class by its package-qualified name), and
the tests are the functions of those classes at the top of their bodies. A class nested in another
belongs to the file of the class around it (a JVM reports it as `Outer$Inner`).

The report stops before it runs anything when it cannot read a file of these lanes: its braces do
not balance once comments and strings are blanked, it declares a class whose name is in backticks or
on the next line, it names a row and declares no class, or it names a row and declares a test this
reading does not follow: a Kotlin test outside the body of a top-level class, with a body that is
not a block (an expression body, or another declaration before any block), with a name it cannot
read or with an attribute no function follows (a Java file), a Swift test method in an extension or
with its parentheses over two lines, or a Swift Testing test. A key whose test or class the lane's results do not hold is failed,
not left to the other cases of the file. A case the lane reports that no file of the lane declares, or
that two declare, is a problem of the result, and it fails every key of its lane: a result that
cannot be given to one file cannot be given to any row. That holds whichever way the reading of the
sources went wrong, with one limit. A class that the reading misses in its own file and lists in
exactly one other is given to the other file, so its cases count for that file's keys, and the keys
that name the missed class in its own file fail for want of a case; a failure of it still fails the
run, as a failure of those rows or as one listed outside any row.

The three scripts run the tests unchanged and leave what the tool wrote at the path `--results` names:
Gradle's JUnit files in a directory, and, for Xcode, the tree `xcrun xcresulttool get test-results
tests` prints for the result bundle, in one file with the bundle beside it. They print
`kr-tool: <name>: <value>` lines for the JDK and Gradle, or for Xcode and either the simulator and
its runtime build (the application's script) or the Mac's macOS version (the session package's
script), and the result lists them under `run.toolchain.phones`: the first line of a name stands and
an empty value is `unknown`.

The report checks the results before it uses them. A JUnit file has to agree with the counts its
test suite states. A suite recorded as failed has to have a failed case under it. A case reported
twice is refused, and so is a result the report does not know (`unknown`). The tool's exit status
has to agree with the failed cases. An expected failure is a failure of its case, with that as the
reason, and does not count against the exit status, which Xcode leaves at 0 for it. Results that
fail a check fail the lane's step and every key of the lane. A skipped case is not run, never
passed.

In the report of a platform that does not run a lane, the tests its files key are shown as not run,
with the platform that does: one record for each key, a test, a class or a file. In a report that
does, a key whose test, class or file the results hold no case of is failed: the lane ran, and
nothing it keys ran with it. The record of each case has the command
that runs it alone, which is the script with the tool's own filter after `--`. A Playwright test is
keyed as any TypeScript test is, and its result comes from the Playwright step that covers its file;
only a `[[lane]]` entry that names the file shows it as not built, with the lane's reason.

## Outcomes and verdicts

Each keyed test has one outcome on this platform:

| Outcome | Meaning |
| --- | --- |
| `passed` | A step ran it and it passed |
| `failed` | A step ran it and it failed, or the run of its binary could not be read, and the reason says why |
| `ignored` | Every step that listed it left it out, with the reason its `#[ignore]` gives |
| `not_run` | No step of this run ran it here: a step's own flags left it out, no step of the selection covers its target, no selected group runs its target on this platform, another platform's report runs its lane, the step that built it failed before a run of it could be read, it returned early and said why, or it is a TypeScript test whose step never started, whose report lacks it, or whose file failed before it ran. The reason says which |
| `not_built` | A step ran its target and this platform's build of it has no such test, or a TypeScript test in a file that a `[[lane]]` entry names, which another toolchain builds |
| `known_difference` | It ran and held what the profile defines, and it recorded that the application it is about reads the same thing differently |

A test that returns early, because what it needs is absent, passes as far as the harness is
concerned. The suites say so on a line that starts `skipped:`, `skipping:` or `not exercised`, or
that names the suite and then says `: skipped, because`, and the report finds that line in what the
test wrote and reports the test as not run, with the line as its reason. A line of that kind the
report cannot give to one test makes its binary's output unreadable, which fails the step. A test
that skips only part of its case says `not exercised:`, so that the whole case reads as not run: the
report then claims too little and never too much. A scan of the repository's tests
(`tests/conformance/tests/early_returns.rs`) holds the rule: a print that speaks of a skip, or that
a `return` or a `continue` follows later in the same block in test code, starts with one of these
words, or is on the scan's list with its reason. It does not see a print made through a variable or
a helper, a `return` with no print before it, a conditional `return` in a block of its own after the
print, or a block that ends in a value where a `return` would stand. The cases that need the real description weights stand down with
that line too, and fail instead where the run sets `KR_REQUIRE_DESCRIBE_WEIGHTS=1`, which a run that
holds the weights sets: there the weights are promised, and a case that stood down would read as
passed in a log that shows no output.

A test that several steps list takes the strongest outcome among them: failed, then passed, then
ignored, then not run, then not built. A test keyed to one identifier twice, by its own comment and
by its module's, is recorded once, by its own.

Each identifier has one verdict: `failed` when any of its tests failed, `passed` when at least one
passed and none failed, `known_difference` when none passed or failed and at least one is a known
difference, and `not_run` otherwise. An ignored or skipped test never counts as a pass, and neither
does a known difference.

A known difference is written by the test itself, to `known-differences.jsonl` in the evidence
directory, when a documented property of the profile makes an application read something otherwise.
The result lists each one in a section of its own, with both readings.

A performance test that records its figure under `KR_TEST_ARTIFACTS_DIR`, as a Markdown section
headed by the identifier it measures (`## KR-PERF-007 ...`), has that figure attached to the
identifier. Only what a file gained during this run is read, so a directory kept from an earlier
run lends the result no figures.

## The result

The result's schema is `kalareach.conformance/1`, and this section is where it is stated for every
KalaReach repository that publishes conformance results. Fields whose value would be empty or absent
are left out of a test's record: `reason`, `command`, `needs` and `known_differences`, and an
identifier's `references` and `figures`. A flag that is false and a count that is zero are left
out too: `flaky` on a run and on a test, and in the counts. The example shows `release` and
`source` together so that it names both members; a run records one of them at most, because `run`
refuses the two options together.

```json
{
  "schema": "kalareach.conformance/1",
  "repository": "kalareach",
  "run": {
    "started": "2026-09-25T10:00:00Z",
    "finished": "2026-09-25T10:41:07Z",
    "platform": "linux",
    "system": { "os": "linux", "release": "Ubuntu 24.04.3 LTS, Linux 6.11.0", "arch": "x86_64", "target": "x86_64-unknown-linux-gnu" },
    "commit": { "id": "<40 hex digits>", "modified": false },
    "plan": { "path": "conformance/plan.toml", "sha256": "<64 hex digits>" },
    "tool": { "name": "kr-conformance", "version": "0.1.0", "release": "<the text of --tool-release>", "source": "tree", "bounds": { "sections": 30, "acceptance_rows": 35, "performance_rows": 10 } },
    "toolchain": { "rustc": "rustc 1.97.1 (...)", "cargo": "cargo 1.97.1 (...)", "node": "v22.23.1", "pnpm": "11.14.0", "typescript": "5.9.3", "phones": { "gradle": "8.14.3", "java": "17.0.20 (Eclipse Adoptium 17.0.20+101)" } },
    "terminal_profile": { "profile": "kr-vt/1", "term": "xterm-256color" },
    "packages": [ { "name": "kr-term", "version": "0.1.0" }, { "name": "@kalareach/protocol", "version": "0.34.0" } ],
    "applications": [ { "id": "neovim", "version": "0.12.5", "status": "installed", "url": "https://...", "sha256": "...", "build": "release", "reason": null } ],
    "selection": ["rust", "end-to-end", "performance", "typescript", "applications", "phones"],
    "part": "1/2",
    "all_terminals": false,
    "evidence_directory": "/tmp/kr-test-artifacts"
  },
  "steps": [
    { "number": 1, "group": "rust", "what": "the workspace's tests", "command": "cargo test --locked --workspace --no-fail-fast -- --show-output", "needs": [], "exit": 0, "seconds": 812, "log": "conformance/logs/01-the-workspace-s-tests.log", "error": null }
  ],
  "identifiers": {
    "KR-ACC-004": {
      "family": "acceptance",
      "verdict": "passed",
      "counts": { "passed": 19, "failed": 0, "ignored": 0, "not_run": 0, "not_built": 0, "known_difference": 1 },
      "tests": [
        {
          "test": "kr-conformance --test applications neovim::a_click_in_sgr_form_moves_the_cursor_to_the_wide_character_it_was_on",
          "source": "tests/conformance/tests/applications/neovim.rs:238",
          "keyed_by": "attached_comment",
          "outcome": "passed",
          "runs": [ { "step": 1, "outcome": "ignored", "reason": "runs the pinned applications; ..." }, { "step": 30, "outcome": "passed" } ],
          "command": "cargo test --locked -p kr-conformance --test applications -- --ignored --test-threads=1 --exact neovim::a_click_in_sgr_form_moves_the_cursor_to_the_wide_character_it_was_on",
          "needs": ["KR_CONFORMANCE_APPLICATIONS"]
        }
      ]
    },
    "KR-PERF-004": {
      "family": "performance",
      "verdict": "not_run",
      "counts": { "passed": 0, "failed": 0, "ignored": 0, "not_run": 0, "not_built": 0, "known_difference": 0 },
      "tests": [],
      "references": [ { "source": "scripts/performance.sh:4", "context": "a script" } ]
    }
  },
  "failures_outside_identifiers": [],
  "known_differences": [
    { "identifiers": ["KR-ACC-004", "KR-REQ-27.04"], "package": "kr-conformance", "target": "applications", "test": "neovim::...", "subject": "a skin tone (...)", "application": "Neovim draws it as one cluster of 2 cells", "grid": "section 8's per-codepoint widths give it 4 cells", "observed": "..." }
  ],
  "problems": [],
  "warnings": [],
  "summary": { "identifiers": 652, "passed": 598, "failed": 0, "known_difference": 0, "not_run": 54, "known_differences": 2, "tests": { "passed": 4012, "failed": 0, "ignored": 31, "not_run": 188, "not_built": 22, "known_difference": 2 }, "failed_steps": [], "failed_with_damage_seen": [], "failed_otherwise": [] }
}
```

| Field | Meaning |
| --- | --- |
| `run.plan` | The plan file the run read: `path` is its path relative to the repository with forward slashes (the file's name alone for a `--plan` file outside the repository, decided on the paths as given with no link followed), and `sha256` is the SHA-256, in lowercase hexadecimal, of the bytes that were read |
| `run.tool` | The program that wrote the result: `name` (`kr-conformance`), `version` (the crate's), `release` (the text of `--tool-release`, as given, left out without the option), `source` (`tree` from `--tool-source tree`, left out without it) and `bounds`, the last section, acceptance row and performance row that the identifier grammar accepts. `release` and `source` are a caller's declaration that the program cannot check. The bounds are three numbers and not a digest of the specification's tables, so a tool release does not prove which revision of the specification a repository cites |
| `run.toolchain` | `rustc` and `cargo` are recorded when the plan has Rust (a selected step runs `cargo` on this platform, or `[rust] manifests` names a workspace), and a tree with no Rust leaves both out. `node` and `pnpm` are recorded when the selection, taken before `--part` cuts the plan, holds a step that starts with `node` or `pnpm` on this platform, so a part with no such step still records them and a selection of shell-script steps records neither |
| `run` | What was tested, with what, where: the commit (and whether tracked files differed from it), the toolchain, the machine, the terminal profile from the file the plan names (left out when it names none), the TypeScript compiler's version when the run read TypeScript, every package's version, the applications and how each was installed, the groups selected, and whether the whole terminal matrix was asked for (`all_terminals`) |
| `steps` | Every command the run ran, as run, with its exit status, how long it took and its log, relative to the evidence directory. `needs` names the variables a step reads from the environment |
| `steps[].observation` | Present on a failed step whose log names a program the system would not start: each program's path, the log's lines about it and what its file looked like when the step ended, and whether a test also failed in the log; `log` is present, with no programs, when the step's log was not read, and says what its path held or why it could not be read |
| `summary.failed_with_damage_seen`, `summary.failed_otherwise` | The numbers of the failed steps that carry an observation with damage seen and no failed test, and of the other failed steps |
| `identifiers` | Every identifier a test or a reference names and, in a run of every group of a plan that sets `list_table_rows`, every row of section 21's and section 27's tables whether named or not |
| `tests[].test` | The package, target and test name, or the TypeScript file and its titles as the run gave them, joined by ` > ` |
| `tests[].source` | Where the key is written |
| `tests[].keyed_by` | `attached_comment`, `comment_inside`, `test_name`, `section_comment`, `called_function`, `module_comment`, `case_table`, `title` or `file_comment` |
| `tests[].command` | A POSIX shell line that runs the test with the build of the step it comes from; what else it runs is in "Which tests a step covers" |
| `tests[].runs` | Each step that listed the test and what it came to there |
| `tests[].runs[].flaky` | `true` when the run passed after a failed attempt. A reason that says "flaky" does not set it |
| `tests[].flaky` | `true` when any run of the test is flaky |
| `counts.flaky`, `summary.tests.flaky` | The number of tests with a flaky run, whatever each came to in the end |
| `references` | Mentions that key no test, with what they are on |
| `figures` | The figures the identifier's measurements recorded in this run |
| `failures_outside_identifiers` | Tests that failed in a step and name no identifier; any one fails the run |
| `known_differences` | Every known difference, with the identifiers of the test that recorded it |
| `run.part` | Present on a run that is one part of the platform's plan: `number/parts` |
| `terminals` | Present when `--all-terminals` asked for section 27's terminal matrix: each terminal, its outcome and why. A terminal that did not pass fails the run |
| `problems` | What makes the result incomplete, such as a record a test wrote that could not be read; any one fails the run |
| `warnings` | What the report noted and carried on past, such as a declared module whose file is not there |

The result carries only paths relative to the repository or to the evidence directory, the
evidence directory itself, and commands as they were run.

## The summary

`kr-conformance summarize` writes the public summary of a result. Its schema is
`kalareach.conformance-summary/1`, and it is an explicit schema, not a filtered copy of the result:
every key is always present, and a value that does not apply is `null`, so the set of keys does not
depend on the data. A repository's gate and its release read the summary as the evidence that the
repository's conformance run passed. The full result stays in the repository's own CI artifact, and
the summary names it by the digest of its bytes.

```json
{
  "schema": "kalareach.conformance-summary/1",
  "repository": "kalareach",
  "commit": "<40 hex digits>",
  "modified": false,
  "tool": { "name": "kr-conformance", "version": "0.1.0", "release": null, "source": "tree", "bounds": { "sections": 30, "acceptance_rows": 35, "performance_rows": 10 } },
  "plan_sha256": "<64 hex digits>",
  "platform": "linux",
  "selection": { "groups": ["rust", "end-to-end", "performance", "typescript", "applications", "phones"], "part": "1/2", "all_terminals": false },
  "passed": true,
  "counts": {
    "problems": 0, "failed_steps": 0, "failures_outside_identifiers": 0, "terminals_not_passed": 0,
    "identifiers": 652, "passed": 598, "failed": 0, "not_run": 54, "known_difference": 0, "known_differences": 2,
    "tests": { "passed": 4012, "failed": 0, "ignored": 31, "not_run": 188, "not_built": 22, "known_difference": 2, "flaky": 0 }
  },
  "identifiers": {
    "KR-ACC-004": { "verdict": "passed", "counts": { "passed": 19, "failed": 0, "ignored": 0, "not_run": 0, "not_built": 0, "known_difference": 1, "flaky": 0 } }
  },
  "result_sha256": "<64 hex digits>"
}
```

| Key | Meaning |
| --- | --- |
| `schema` | `kalareach.conformance-summary/1` |
| `repository` | The plan's repository name |
| `commit` | The commit the run tested: the result's `run.commit.id` |
| `modified` | Whether tracked files differed from that commit: `run.commit.modified` |
| `tool.name` | The program's name |
| `tool.version` | The program's crate version |
| `tool.release` | The release the caller declared with `--tool-release`, or `null` |
| `tool.source` | `tree` when the caller declared with `--tool-source tree` that the program was built from the tree it tests, or `null` |
| `tool.bounds.sections` | The last section of the specification that the identifier grammar accepts |
| `tool.bounds.acceptance_rows` | The last row of section 21's acceptance table that the grammar accepts |
| `tool.bounds.performance_rows` | The last row of section 27's performance table that the grammar accepts |
| `plan_sha256` | The SHA-256 of the plan file's bytes: the digest only, never the plan's path |
| `platform` | The platform the run was on |
| `selection.groups` | The plan's groups the run selected |
| `selection.part` | `<number>/<parts>` for a run that is one part of the platform's plan, or `null` |
| `selection.all_terminals` | Whether the whole terminal matrix was asked for |
| `passed` | `Document::passed()` over the complete result: no identifier failed, every step exited 0 and was read, no test failed outside an identifier, no problem was recorded and every terminal of a requested matrix passed |
| `counts.problems` | How many problems make the result incomplete |
| `counts.failed_steps` | How many steps did not pass |
| `counts.failures_outside_identifiers` | How many tests failed that name no identifier |
| `counts.terminals_not_passed` | How many terminals of the matrix did not pass; 0 when no matrix was asked for |
| `counts.identifiers` | Identifiers in the result |
| `counts.passed` | Identifiers that passed |
| `counts.failed` | Identifiers that failed |
| `counts.not_run` | Identifiers not run |
| `counts.known_difference` | Identifiers whose only outcome is a known difference |
| `counts.known_differences` | Known differences recorded |
| `counts.tests.passed` | Tests that passed |
| `counts.tests.failed` | Tests that failed |
| `counts.tests.ignored` | Tests that were ignored |
| `counts.tests.not_run` | Tests that were not run |
| `counts.tests.not_built` | Tests whose target this platform does not build |
| `counts.tests.known_difference` | Tests that came to a known difference |
| `counts.tests.flaky` | Tests with a flaky run, whatever each came to in the end |
| `identifiers.<id>.verdict` | The identifier's verdict in the result: `passed`, `failed`, `known_difference` or `not_run` |
| `identifiers.<id>.counts.passed` | Its tests that passed |
| `identifiers.<id>.counts.failed` | Its tests that failed |
| `identifiers.<id>.counts.ignored` | Its tests that were ignored |
| `identifiers.<id>.counts.not_run` | Its tests that were not run |
| `identifiers.<id>.counts.not_built` | Its tests whose target this platform does not build |
| `identifiers.<id>.counts.known_difference` | Its tests that came to a known difference |
| `identifiers.<id>.counts.flaky` | Its tests with a flaky run |
| `result_sha256` | The SHA-256 of the result file's bytes as `summarize` read them |

An identifier passes when any of its tests passes and none fails, so its verdict alone does not say
how much ran: the counts do. Every value under `counts` is a number of tests, identifiers, problems,
steps or terminals, never a step number or a text, and `<id>` stands for an identifier's own id.

The summary never holds a test name, a path, a command, a log, a source location, the text of a step,
a reason or the text of a known difference. A field added to the result later is not in the summary
until the schema above states it, and the key set of the summary is held to this table.

`release` and `source` are a caller's declaration: the program cannot check either, so a reader of
the summary takes them as stated. The bounds are the program's own limits and not a digest of the
specification's tables, so a tool release does not prove which revision of the specification a
repository cites.

A run that failed has `passed` false, and its summary is still written; the gate refuses it. The
conformance workflow keeps each job's summary as the artifact
`conformance-summary-<platform>-part-<n>`, beside `conformance-<platform>-part-<n>`, which holds the
full result and its evidence.

## The application matrix

Section 21's terminal-conformance row and section 27's matrix run the programs people use in a
terminal. `tests/conformance/tests/applications` starts each one as the root of a real session under
a worker, attaches to it over the worker's own endpoint with the product's client, and types through
the session's own input path. Each case compares the worker's snapshot of the canonical grid with the
screen the program itself says it is showing, and shows that no query the program asked reached the
attached terminal: the stream the attachment was sent is searched for every request a terminal
answers, independently of the engine's own class table. That search waits until the attachment has
provably been sent everything up to the end of the program's last query: the worker sends each event
with the position in the stream it starts at or describes, in order, so once a delivery from past
that point has arrived whole, nothing before it is still on its way. A delivery that takes several
events, a screen in chunks or a projected screen in pages, is whole only once its last event has
arrived. An attachment the worker tells to
resynchronise subscribes again, as the product's own client does, and is sent a fresh screen from
the session's position; one the worker moves to a projection is sent screens rather than bytes, so
nothing the program writes reaches it at all. A capture that broke, through a lost connection, an
event it could not decode, a refused subscription or a detach, fails the case.

`tests/conformance/applications.lock` pins each program by URL and SHA-256 for each platform. The
script fetches each release once into a cache outside the repository (`KR_CONFORMANCE_APPLICATIONS`,
or the platform's cache directory), checks its digest, and writes the cache's `index.json`. The cache
is named by an absolute path without `..`, resolved through its links before anything is made in it,
and refused inside the repository; nothing in it is read, written or replaced through a link. A
program whose project publishes source only is built there from that release's source, with the
flags the lock records, against the system's own curses library; tmux is built against a pinned
libevent built the same way. A release that cannot be fetched or built is recorded as not installed,
with the reason, and its cases are reported as not run. A release that cannot be fetched is tried
again, up to 12 times, 30 seconds apart; each try ends within 120 seconds. The tries of one release
go on while it has had less than what is left of ten minutes for the whole fetch, and a pause that a
`Retry-After` header asks for is taken only if it ends within that time, so a host that says to come
back in an hour ends the tries at once. A release whose turn comes when less than a minute is left
gets three tries of 30 seconds at most. The fetch of the seven releases of a platform then takes
about 12 minutes when the host answers errors at once and about 19 when it holds every try to its
limit; at the very most it takes 22 and a half minutes. A program whose release could not be fetched is
recorded with its address as the
reason, and the log names the address of a library; a program
built against a library that is not installed is not built, and its reason names the library. The
nightly workflow keeps the release archives in the Actions cache under the lock that pins them and
the script that fetches them, and a default-branch run saves them (the macOS job in its part 1 alone),
whether or not its report passed, when its index reads, is for that lock, names every program the lock pins and names none of them as
not installed. The fetch checks each archive it finds there against its pin and fetches
again any that does not match, so an outage at a release's host costs nothing on a night that
already holds its archive. Nothing is taken from a package manager.

| Program | Version | Installed from | Cases |
| --- | --- | --- | --- |
| Neovim | 0.12.5 | The release's build | The alternate screen and back; a bracketed paste of CJK, combining marks, Hebrew, Arabic, an emoji and a flag, each landing where Neovim's ruler says; the emoji sequences it clusters, as a known difference; a click in SGR form on a wide character; the Kitty keyboard protocol it asks for; a character split between two writes |
| htop | 3.5.3 | The release's source | Its screen on the alternate screen and back; a click on its Quit label |
| lazygit | 0.65.1 | The release's build | Its panels over a repository and back; a click on a commit |
| fzf | 0.74.4 | The release's build | A typed query and its choice; a pasted CJK query; a click on an item |
| tmux | 3.7c | The release's source | Its pane against the grid, row for row, with every sample's width as tmux's own; a click between panes; a focus report reaching the pane; control-Enter in xterm's `modifyOtherKeys` protocol, which tmux asks the session for, reaching the pane that asked for it; an overlong control string and a broken character through it |
| GNU screen | 5.0.2 | The release's source | Its window against the grid, row for row, as its own hardcopy shows it |

A program with no build for a platform is not run there, and the result says why: htop, tmux and GNU
screen run on Unix only, and on Windows a console application is driven through the pseudo-console,
which is qualified on the Windows test machine.

### A known difference with Neovim

Section 8 pins `kr-vt/1` to per-codepoint widths: a wide emoji is two cells, a skin-tone modifier is
a wide emoji of its own, a joiner is none, and mode 2027 is not supported. Neovim draws a skin-tone
sequence and a joined sequence as one cluster two cells wide. The grid gives each four cells, so the
text Neovim writes after the sequence lands on the cells the sequence's second half took, and the row
shows the first emoji and then the text. tmux and GNU screen count per codepoint and agree with the
grid on every sample. The Neovim case asserts what the profile defines and records both readings as
a known difference.

## The fault harness's fixtures

`tests/faults`, the `kr-faults` crate, keeps three kinds of fixture under `fixtures/faults/`. Each
is a JSON file named by its `name` field, and its suite refuses a file of another format or another
name. The suites are part of the workspace, so the `rust` group runs them on Linux and macOS, and
their keyed tests reach the report like any other.

### Restore corpora

`fixtures/faults/restore/*.json`, format `kalareach.restore-corpus/1`: an application's output,
write by write, each `{"text": ...}` where the bytes are text and `{"hex": ...}` where they are not.
A corpus stores no expectation. `tests/faults/tests/restore.rs` feeds it to a session one byte at a
time and attaches a client of the session's size and one of another size at every point, and the
expectation is the session's own screen at the next pause.

### Traces

`fixtures/faults/traces/*.json`, format `kalareach.trace/1`: an ordering race written as the steps
that reproduce it. The header gives the session's `columns` and `rows` and the wall clock at the
start, `wall_ms`. A trace that gives a `journal` opens its session on the kept journal fixture of
that name, made with its fault (see Journals below); the others keep an in-memory journal. The
replayer opens a session in the test's process on a simulated timeline and plays its peers from
the steps: the application, whose output goes through the read loop's own
entry, and named clients, which attach and subscribe as the worker's service subscribes one. No step
waits on a clock. A step that moves time says by how much, and a timer that falls due fires in that
step, so a race happens in the same order on every run.

The session decides its windows on the continuous clock the replayer moves, so a trace states what
it expects of each one. A reply to a question the application asks while the person's input is
inside a paste or a held delimiter waits until that closes, and is dropped after two seconds. Each
drain of the response lane writes at most 4 KiB of replies, and the rest wait for a later drain and
are dropped after the same two seconds. Replies past 256 a second are dropped until the clock has
moved on. A `step_wall` moves none of them.

| Step (`do`) | Fields | What happens |
| --- | --- | --- |
| `output` | `text` or `hex` | The application writes, and the session reads it as one read |
| `settle` | | The application pauses, and the session settles its screen |
| `attach` | `client`, `form` (`direct` or `projected`) | A client of the session's size, or of another size, attaches; the screen it is restored to is checked at once |
| `detach` | `client` | The client detaches |
| `acquire` | `client`, optional `expect` (`closed_open_paste`, `discarded_bytes`) | The client takes the input lease |
| `input` | `client`, `text` or `hex`, optional `refused` | The client types under the lease it took last; `refused` is the protocol code the session answers with |
| `take_input` | `expect`, a list of batches | The terminal's writer takes what is queued: `{"batch": "input", "client", "text", "paste": ["opens"]}`, `{"batch": "reply", "text"}` or `{"batch": "lease_changed"}` |
| `advance` | `ms` | Every clock moves on |
| `suspend` | `ms` | The machine sleeps: the continuous and wall clocks move and the active clock does not |
| `step_wall` | `ms`, negative to go back | The wall clock alone moves |
| `time_service` | `synchronised` | The platform's time service starts or stops disciplining the wall clock |
| `observe_time` | `expect`, of `suspended`, `rebooted` and `rolled_back` | The session looks at its clocks and says what moved |
| `revalidated` | | What a discontinuity affected has been rechecked |
| `validity` | `object` (`name` and `within_boot_ms`, `utc_ms` or `owner_grant`), `expect` | The time contract decides the object: `valid`, `expired: continuous_deadline`, `expired: trusted_utc_deadline`, `unproven` or `revalidation owed` |
| `fill_journal` | `expect`, a protocol code | The session's journal stops growing and takes actions until the store refuses one, with the code named |
| `journal` | `expect` (`healthy`, `full`, `write_failed`, `corrupt` or `absent`), `rich_work` | The condition the session's journal is in, and whether a rich mutation is admitted in the posture it gives |
| `release_journal` | `expect`, the fault of the interval recorded or `null` | The journal may grow again and the session tries to leave its fault; the interval it could not write is recorded once, and both the session's connection and a reader that opens the file afresh read it |
| `holds` | `client` | The client holds the session's screen and performed nothing while it was drawn one |
| `screen` | `active`, `lines`, optional `other` | The session's own screen reads so, trailing blanks dropped |
| `effects` | `client`, `expect` | Every side effect the client's terminal has performed from the live stream: `bell`, `clipboard write: <content>` and so on |

A trace that fails names the file, the step and what was found. `kr_faults::trace::minimise` cuts a
failing trace down until no single step can be taken out and the trace still fail at the same step.
The steps after that one go at once, and delta debugging then removes each run of earlier steps the
failure does not need; a smaller trace that fails the same way may still exist, because delta
debugging does not try every subset. The smaller trace is the one to keep once the race is fixed,
with a test of its own in `tests/faults/tests/traces.rs`; the suite checks that every kept trace has
one. The suite also contradicts each field of each expectation of every kept trace, one at a time,
and the replay must then stop at that step; a planted client that takes the raw output from where it
arrived must fail a `holds`.

The format is written down here so that a repository that scripts this one as a peer can keep its
traces in the same format.

### Journals

`fixtures/faults/journals/*.json`, format `kalareach.journal/1`: a worker's receipt journal as SQL
(`sql`, the statements in order) at the schema version of the build that wrote it
(`schema_version`). Its `fault` is applied when the SQL is made into a file, because no SQL can
state a damaged page or a torn log.

| `fault.kind` | What is done to the file | What it stands for |
| --- | --- | --- |
| `none` | Nothing | A stored state, such as a dispatch marker with no answer |
| `root_page_overwritten` | The `table`'s root page is overwritten | Damage that stays |
| `log_cut_in_last_frame` | The product's journal accepts action `accept`, the database and its log are copied while it still holds them, and the copy of the log is cut inside its last frame | A crash inside a commit |

`tests/faults/tests/journals.rs` opens each through a worker's session, which recovers what it
finds, through the journal's own openers that read or recover a closed session's journal, and
through the controller's archive, which reads a crashed session's journal in the host tree it
was kept in. A trace can open its session on a fixture too, as the one with a full store does.
Every fixture is also made as its control, the same file without its fault, which must open cleanly
at this build's schema version. The suite checks that each file's SQL makes a store that reads back as
exactly that SQL.

A fixture's SQL is never rewritten. When the schema moves on, opening an old fixture is a test of
the migration. To add one, add its recipe to the suite's list and run the ignored test
`write_the_stored_state_of_each_new_fixture`. It writes each listed fixture that is not kept yet
from the current build, and replaces the boot each record names with a fixed value.
