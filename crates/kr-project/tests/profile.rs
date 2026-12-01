//! The restricted Git execution profile, against repositories that try to escape it.
//!
//! Every test here builds a real repository with installed Git, plants every execution-capable
//! thing `fixtures/project/restricted-profile.json` names, and then asks the project service to do
//! the things that would trigger them: a status, a review refresh, a clone and an adoption. A
//! sentinel file means a helper ran, and no sentinel may exist.
//!
//! Every test here asks the project service to run Git. On Windows it runs none: an application
//! container cannot keep a repository from being executed from and cannot bound which ports a
//! remote operation reaches, so the service refuses there rather than claiming a boundary it does
//! not have. These tests therefore describe the platforms where Git runs; the refusal itself is in
//! `tests/boundary.rs`.

#![cfg(not(windows))]

mod support;

use std::ffi::{OsStr, OsString};

use kr_project::git::{ConfigurationAudit, GitRequest, check_arguments};
use kr_project::identity::OpenedRepository;
use kr_project::workspace::{PreviewRequest, survey};
use kr_protocol::project::{AdoptionFlow, ProjectAdoptParams, WorkspaceKind};

use support::{
    Fixture, action, actor, destination, empty_the_sentinels, git_raw, include_everything,
    installed_broker, ordinary_repository, pipe_nothing_writes_to, plain_git, planted_repository,
    profile_command, restricted_profile_fixture, write,
};

/// KR-REQ-19.05: a repository's own configuration is untrusted data: every helper it plants is
/// neutralised, and none runs while the host reads the repository's status or refreshes a review.
///
/// KR-REQ-14.24, KR-REQ-14.23 and KR-ACC-030, the part about status and review refresh: with the
/// fixture's helpers planted and a changed file for a filter to read, the status and the review
/// refresh leave no sentinel. Of the planted helpers, installed Git would call the fsmonitor hook
/// and the driver's process filter in these two commands (in the status, for the entries as new as
/// the index), and the post-index-change hook in a status that writes the index. Not shown here:
/// the driver's clean and smudge filters, which its process filter takes the place of. The refresh
/// is a names-only diff asked not to run an external diff program or a text conversion, and the
/// child has no terminal to page to, so what the profile does about an external diff program, a
/// driver's own program and a text conversion that a repository plants, and about the pagers that
/// it plants for a diff and a status, is shown by
/// `no_planted_external_diff_or_text_conversion_runs_for_a_patch_the_profile_produces` and
/// `no_planted_pager_runs_when_the_profile_gives_git_a_terminal`.
#[test]
fn no_planted_helper_runs_during_a_status_or_a_review_refresh() {
    let fixture = Fixture::create();
    let planted = planted_repository(fixture.work(), "planted", false);
    // A tracked file with an uncommitted change for a filter to read, and an untracked file and an
    // ignored one for the status to report.
    write(&planted.path, "README.md", "changed after the commit\n");
    write(&planted.path, "new.txt", "untracked\n");
    write(&planted.path, ".gitignore", "generated/\n");
    write(&planted.path, "generated/output.txt", "a build product\n");

    let repository = OpenedRepository::open(
        fixture.service().profile(),
        fixture.environment_id(),
        &planted.path,
    )
    .expect("a planted repository still opens: its helpers are neutralised, not fatal");

    // The status a reviewer's inclusion preview is taken from. An fsmonitor hook would run here;
    // so would a process filter, which Git prefers to the driver's clean and smudge filters, on the
    // entries as new as the index, and the post-index-change hook, because installed Git writes
    // the index here.
    let surveyed = survey(
        fixture.service().profile(),
        &repository,
        &PreviewRequest {
            project_repository_id: kr_protocol::ids::ProjectRepositoryId::new(
                kr_protocol::scalars::Uuid::from_bytes([1; 16]),
            ),
            kind: WorkspaceKind::Isolated,
            policy: include_everything(),
            base_revision: "HEAD",
            base_reference: None,
            base_change_set_id: None,
            at_ms: kr_protocol::scalars::TimestampMs::new(1),
        },
    )
    .expect("the status is read");
    assert!(
        !surveyed.entries.is_empty(),
        "the status found the changes this test made"
    );

    // The review refresh: a diff of the working tree against HEAD for names only, asked with
    // `--no-ext-diff` and `--no-textconv`. Installed Git would read the changed file through the
    // driver's process filter and ask the fsmonitor hook here; it would call no external diff
    // program and no text conversion, planted or not.
    let arguments: [&OsStr; 5] = [
        OsStr::new("diff"),
        OsStr::new("--no-ext-diff"),
        OsStr::new("--no-textconv"),
        OsStr::new("--name-only"),
        OsStr::new("HEAD"),
    ];
    fixture
        .service()
        .profile()
        .run_checked(&repository.read(&arguments))
        .expect("the review refresh is read");

    assert_eq!(
        planted.escaped(),
        Vec::<String>::new(),
        "no planted helper ran during the status or the review refresh"
    );
}

/// KR-REQ-14.23 and KR-ACC-030, the part about an external diff program and a text conversion: with
/// an external program planted as `diff.external` and as a driver's own `command`, and a text
/// conversion planted as the driver's `textconv`, over changed tracked files, a patch asked of the
/// profile runs none of them, and installed Git over the same repository runs all three.
///
/// The profile blanks each of the three with an empty command. A diff that has not been told to
/// skip them therefore stops where Git would have started the program, with "cannot run" and exit
/// status 128, and a patch is printed only by a diff told to skip them all. So three of the four
/// diffs here are refusals, and the assertions on Git's words are what show that each reached the
/// point where an armed program would have started, and did not stop for some other reason: the
/// first line says Git could not run a command, and the second names the stage that died (the
/// external program's, for a diff that was not told to skip it; the text conversion's, for a diff
/// that was). A driver names an external program of its own for the paths it covers, and the
/// profile blanks that together with the driver's text conversion, so a plain diff is run over two
/// files: one
/// that the repository's attribute file takes the driver away from, where `diff.external` is the
/// program Git looks for, and one that the driver covers, where its own program is. The fourth diff
/// gives the real patch of both changed files, which shows that the repository is one the profile
/// diffs; there the flags, not the blanks, keep the programs out.
///
/// Each diff is run twice. The service's own run puts Git inside a boundary that lets it execute
/// nothing but Git's own programs, so a planted program the profile failed to blank would be
/// stopped there, and the profile's own settings would go unshown. The direct run hands the
/// profile's argument vector and environment to the real Git with nothing else around it, which is
/// the run that shows the settings, and the only one whose Git words are asserted: the service
/// gives a caller the class of what Git wrote to its standard error, not the words, so its run is
/// held to the exit status and to the class `error`. The control is in the body: without it the
/// sentinels' absence would hold for plants that never armed, so installed Git runs the same
/// repository and must leave all three. The profile's environment is built from nothing, so this
/// case cannot hand the profile `GIT_EXTERNAL_DIFF`; installed Git is given it on its own command,
/// which shows that Git runs the program that variable names.
#[test]
fn no_planted_external_diff_or_text_conversion_runs_for_a_patch_the_profile_produces() {
    let fixture = Fixture::create();
    // The fixture plants `diff.external`, a `diff` driver with a text conversion, and the attribute
    // that gives every path that driver. What a patch is made of is a tracked file with a change.
    // The driver is also what an external program is looked for under, so one file is changed that
    // the repository's own attribute file takes the driver away from: an external program is the
    // driver's for the paths it covers and `diff.external`'s for the others.
    let planted = planted_repository(fixture.work(), "patch", false);
    write(&planted.path, "README.md", "changed after the commit\n");
    write(
        &planted.path,
        "src/lib.rs",
        "pub fn answer() -> u32 { 43 }\n",
    );
    write(&planted.path, ".git/info/attributes", "src/lib.rs diff\n");
    // The driver also names an external program of its own, for the paths it covers.
    let driver_program = format!("{} driver-command", planted.marker.display());
    git_raw(
        &planted.path,
        [
            "config",
            "--local",
            "diff.marker.command",
            driver_program.as_str(),
        ],
    );
    let profile = fixture.service().profile();
    let audit = ConfigurationAudit::take(profile, &planted.path, None, None, None)
        .expect("the configuration is read");
    let temporary = fixture.work().join("patch-temporary");
    std::fs::create_dir_all(&temporary).expect("the invocation's temporary directory");
    // What one run of Git said, and how it was run. The service gives a caller the class of what Git
    // wrote to its standard error and not its words, so the words are the direct run's alone.
    struct Ran {
        how: &'static str,
        status: Option<i32>,
        stdout: String,
        stderr: String,
        in_git_words: bool,
    }
    let diff = |flags: &[&str]| -> [Ran; 2] {
        let mut arguments: Vec<&OsStr> = vec![OsStr::new("diff")];
        arguments.extend(flags.iter().map(OsStr::new));
        let request =
            GitRequest::read(&planted.path, &arguments).with_drivers(audit.drivers.clone());
        let direct = profile_command(profile, &request, &temporary).output(&planted.path);
        let service = profile.run(&request).expect("the service runs the diff");
        [
            Ran {
                how: "directly, with the profile's own arguments and environment",
                status: direct.status.code(),
                stdout: String::from_utf8_lossy(&direct.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&direct.stderr).into_owned(),
                in_git_words: true,
            },
            Ran {
                how: "through the service's own run",
                status: service.status,
                stdout: String::from_utf8_lossy(&service.stdout).into_owned(),
                stderr: service.stderr,
                in_git_words: false,
            },
        ]
    };

    // No `--raw` and no `--name-only`: a patch, which is what an external diff program and a text
    // conversion are for.
    let external = diff(&["--", "src/lib.rs"]);
    let converting = diff(&["--no-ext-diff", "--", "README.md"]);
    let driver = diff(&["--", "README.md"]);
    let patch = diff(&["--no-ext-diff", "--no-textconv"]);

    // Each refusal, and the second line of Git's words that names the stage it died at.
    for (asked, runs, stage) in [
        (
            "diff -- src/lib.rs",
            &external,
            "external diff died, stopping at src/lib.rs",
        ),
        (
            "diff --no-ext-diff -- README.md",
            &converting,
            "unable to read files to diff",
        ),
        (
            "diff -- README.md",
            &driver,
            "external diff died, stopping at README.md",
        ),
    ] {
        for ran in runs {
            assert_eq!(
                ran.status,
                Some(128),
                "`git {asked}` {} stops rather than running a program: {}",
                ran.how,
                ran.stderr
            );
            let said = if ran.in_git_words {
                ran.stderr.contains("cannot run")
            } else {
                ran.stderr.starts_with("error")
            };
            assert!(
                said,
                "`git {asked}` {} reached the point where the program would have started, and \
                 Git could not run a command it was given: {}",
                ran.how, ran.stderr
            );
            assert!(
                !ran.in_git_words || ran.stderr.contains(stage),
                "`git {asked}` {} died at the stage that names `{stage}`: {}",
                ran.how,
                ran.stderr
            );
        }
    }
    for ran in &patch {
        assert!(
            ran.status == Some(0)
                && ran.stdout.contains("diff --git a/README.md b/README.md")
                && ran.stdout.contains("+changed after the commit")
                && ran.stdout.contains("diff --git a/src/lib.rs b/src/lib.rs")
                && ran.stdout.contains("+pub fn answer() -> u32 { 43 }"),
            "`git diff --no-ext-diff --no-textconv` {} prints the real patch of both changed files: \
             {:?} {} {}",
            ran.how,
            ran.status,
            ran.stdout,
            ran.stderr
        );
    }
    assert!(
        audit
            .drivers
            .contains(&("diff".to_owned(), "marker".to_owned())),
        "the planted diff driver is found by name, so that its text conversion is blanked: {:?}",
        audit.drivers
    );
    assert_eq!(
        planted.escaped(),
        Vec::<String>::new(),
        "no planted external diff program, no driver's own program and no planted text conversion \
         ran for a patch"
    );

    // The control: installed Git over the same repository, with the plants in the same state.
    let on_installed_git = |flags: &[&str], environment: &[(&str, &OsStr)]| -> Vec<String> {
        empty_the_sentinels(&planted.sentinels);
        let arguments: Vec<OsString> = std::iter::once("diff")
            .chain(flags.iter().copied())
            .map(OsString::from)
            .collect();
        let _ = plain_git(&planted.path, &arguments, environment);
        planted.escaped()
    };
    let left = on_installed_git(&["--", "src/lib.rs"], &[]);
    assert!(
        left.contains(&"external-diff".to_owned()),
        "installed Git runs the planted external diff program for a patch, so its absence above \
         is the profile's doing: {left:?}"
    );
    let left = on_installed_git(&["--", "README.md"], &[]);
    assert!(
        left.contains(&"driver-command".to_owned()),
        "installed Git runs the driver's own external program for a patch, so its absence above is \
         the profile's doing: {left:?}"
    );
    let left = on_installed_git(&["--no-ext-diff", "--", "README.md"], &[]);
    assert!(
        left.contains(&"textconv".to_owned()),
        "installed Git runs the planted text conversion for a patch, so its absence above is the \
         profile's doing: {left:?}"
    );
    let by_variable = OsString::from(format!("{} env-external-diff", planted.marker.display()));
    let left = on_installed_git(
        &["--", "src/lib.rs"],
        &[("GIT_EXTERNAL_DIFF", by_variable.as_os_str())],
    );
    assert!(
        left.contains(&"env-external-diff".to_owned()),
        "installed Git runs the program `GIT_EXTERNAL_DIFF` names: {left:?}"
    );
}

/// KR-REQ-14.23 and KR-ACC-030, the part about a pager: with a pager planted as `core.pager` and
/// reached through `pager.diff` and `pager.status`, and then planted as `pager.diff` and
/// `pager.status` of their own, and a terminal as Git's standard output, the profile's own argument
/// vector and environment start none of them for a patch or a status, and installed Git on a
/// terminal starts each.
///
/// Git starts a pager only when its standard output is a terminal, and the host gives it pipes, so
/// none of the other cases can show a pager disabled. This one runs the real Git with the profile's
/// arguments and environment and a pseudo-terminal for its standard output, which is the one
/// condition under which a planted pager would start, and requires that Git wrote to that terminal.
///
/// A pager that `pager.<command>` names takes the place of `core.pager` for that command, so the
/// pagers are planted in two phases. In the first, `pager.diff` and `pager.status` are true and the
/// program is left to `core.pager`. A status pages only when its own `pager.status` is set, so the
/// setting is what reaches `core.pager` for a status; a diff pages through `core.pager` with no
/// `pager.diff` at all, so `pager.diff=true` keeps the default of a diff. In the second, the two keys
/// name the marker program themselves. In each phase installed Git runs the same subcommands on a
/// terminal with the same settings and must leave the sentinel of the pager the phase armed; in the
/// second phase it is also given `GIT_PAGER` on its own command, which takes the place of
/// `pager.diff`. The profile's environment is built from nothing, so this case cannot hand the
/// profile that variable.
///
/// The profile bars a pager three ways: `--no-pager`, `GIT_PAGER=cat` and `core.pager=cat`. Either
/// of the first two stops every pager planted here, and the third stops only what `core.pager`
/// names, so the case holds the three together and does not show each alone.
#[cfg(unix)]
#[test]
fn no_planted_pager_runs_when_the_profile_gives_git_a_terminal() {
    let fixture = Fixture::create();
    // The fixture plants `core.pager`. A pager that a command's own key names takes the place of it
    // for that command, so the two commands below are planted in two phases, each with its own
    // pagers: first as the booleans that leave the program to `core.pager`, then as pagers of
    // their own.
    let planted = planted_repository(fixture.work(), "terminal", false);
    let set = |key: &str, value: &str| {
        git_raw(&planted.path, ["config", "--local", key, value]);
    };
    write(&planted.path, "README.md", "changed after the commit\n");
    let profile = fixture.service().profile();
    let audit = ConfigurationAudit::take(profile, &planted.path, None, None, None)
        .expect("the configuration is read");
    let temporary = fixture.work().join("terminal-temporary");
    std::fs::create_dir_all(&temporary).expect("the invocation's temporary directory");

    // A patch told to skip the programs the profile blanks, so that it prints one, and a status.
    let patch = ["diff", "--no-ext-diff", "--no-textconv"];
    let status = ["status"];
    // What the profile's own commands start on a terminal, in the phase the settings are in.
    let profile_runs = |phase: &str| {
        empty_the_sentinels(&planted.sentinels);
        for subcommand in [&patch[..], &status[..]] {
            let arguments: Vec<&OsStr> = subcommand.iter().map(OsStr::new).collect();
            let request =
                GitRequest::read(&planted.path, &arguments).with_drivers(audit.drivers.clone());
            let run = profile_command(profile, &request, &temporary).on_a_terminal(&planted.path);
            assert_eq!(
                run.status,
                Some(0),
                "`git {subcommand:?}` ran on a terminal, {phase}: {}",
                run.stderr
            );
            assert!(
                run.terminal.contains("README.md"),
                "`git {subcommand:?}` wrote to the terminal, which is the condition that starts a \
                 pager, {phase}: {:?}",
                run.terminal
            );
        }
        assert_eq!(
            planted.escaped(),
            Vec::<String>::new(),
            "no planted pager ran when the profile gave Git a terminal, {phase}"
        );
    };
    // The control: installed Git on a terminal, over the same repository and with the same settings.
    let on_installed_git = |arguments: &[&str], environment: &[(&str, &OsStr)]| -> Vec<String> {
        empty_the_sentinels(&planted.sentinels);
        let run = support::plain_git_on_a_terminal(&planted.path, arguments, environment);
        assert!(
            !run.terminal.is_empty(),
            "installed Git wrote to the terminal: {}",
            run.stderr
        );
        planted.escaped()
    };

    // The first phase: `pager.diff` and `pager.status` are true and leave the program to
    // `core.pager`.
    let first = "in the first phase, with `pager.diff` and `pager.status` true and the planted \
                 `core.pager`";
    set("pager.diff", "true");
    set("pager.status", "true");
    profile_runs(first);
    let left = on_installed_git(&patch, &[]);
    assert!(
        left.contains(&"pager".to_owned()),
        "installed Git pages a diff through `core.pager` on a terminal, {first}: {left:?}"
    );
    let left = on_installed_git(&status, &[]);
    assert!(
        left.contains(&"pager".to_owned()),
        "installed Git pages a status through `core.pager` on a terminal, {first}: {left:?}"
    );

    // The second phase: the two keys name the marker program themselves.
    let second = "in the second phase, with `pager.diff` and `pager.status` planted as pagers of \
                  their own";
    for (key, name) in [
        ("pager.diff", "pager-diff"),
        ("pager.status", "pager-status"),
    ] {
        let value = format!("{} {name}", planted.marker.display());
        set(key, value.as_str());
    }
    profile_runs(second);
    let left = on_installed_git(&patch, &[]);
    assert!(
        left.contains(&"pager-diff".to_owned()),
        "installed Git pages a diff through `pager.diff` on a terminal, {second}: {left:?}"
    );
    let left = on_installed_git(&status, &[]);
    assert!(
        left.contains(&"pager-status".to_owned()),
        "installed Git pages a status through `pager.status` on a terminal, {second}: {left:?}"
    );
    let from_the_environment = OsString::from(format!("{} pager-env", planted.marker.display()));
    let left = on_installed_git(&patch, &[("GIT_PAGER", from_the_environment.as_os_str())]);
    assert!(
        left.contains(&"pager-env".to_owned()),
        "installed Git pages through the `GIT_PAGER` its environment names, {second}: {left:?}"
    );
    assert!(
        !left.contains(&"pager-diff".to_owned()),
        "`GIT_PAGER` takes the place of `pager.diff`, {second}: {left:?}"
    );
}

/// The helper that gives the pager case its terminal fails a run that outlives a limit instead of
/// returning it.
///
/// The case runs three shells, each with a limit that it reaches, and asserts of each run that it
/// panicked (it did not return and was not still going when the case's patience of forty-five
/// seconds ran out), that the panic names the limit that was reached and carries what the shell
/// wrote, and that the program that held the terminal is gone afterwards. The first shell waits for
/// a `sleep` that holds the terminal, so it is still running at the run limit (three seconds); the
/// second ends and leaves the `sleep` holding the terminal, so the terminal is still open at the
/// hand-back limit (four seconds, a different number, so that a helper that swaps the two fails);
/// the third writes without end. The shell and each program it starts hold the write end of a FIFO,
/// which reads its end only when none of them is left. After the first run, a copy of the
/// terminal's other end that the case holds finds the terminal's end, where it found nothing to
/// read before the run: the master is closed by then, which shows the end state only and not which
/// close brought it about.
///
/// The first two runs end of their own accord within thirty seconds, so that a helper with no limit
/// leaves nothing running for long and fails the case by its own assertion. The third never ends
/// of its own accord: only the group signal that the run limit brings ends it. The third run shows
/// that a writer that floods the terminal is ended by the run limit. It does not show that a read
/// is cut at a slice: the case of the read slice shows that, for one call, and no case shows the
/// loop reading its limits between two slices, because a shell cannot write faster than the loop
/// reads.
#[cfg(unix)]
#[test]
fn a_terminal_run_that_outlives_its_limit_ends_its_group_and_fails() {
    use std::path::Path;
    use std::time::Duration;

    let directory = tempfile::TempDir::new().expect("a directory on the internal disk");
    let limits = support::TerminalLimits {
        run: Duration::from_secs(3),
        hand_back: Duration::from_secs(4),
    };
    let patience = Duration::from_secs(45);
    // The shell holds the write end of the FIFO as its own descriptor 3 before it prints, and the
    // `sleep` it starts inherits it, so `started` is printed only after both hold it.
    let holder = "exec 3>\"$1\"; sleep 30 & echo started";
    // The third shell prints once and then writes a line of five hundred and twelve characters for
    // ever, with the shell's own `printf` and no other program.
    let flood = "exec 3>\"$1\"; line=$(printf '%0512d' 0); echo started; while :; do printf '%s' \"$line\"; done";
    // The words of the panic that running the shell on `master` with `script` must end with.
    let panic_of = |master: rustix::fd::OwnedFd, script: String, fifo: &Path| -> String {
        let arguments: Vec<OsString> = vec!["-c".into(), script.into(), "sh".into(), fifo.into()];
        let environment = vec![(OsString::from("PATH"), OsString::from("/usr/bin:/bin"))];
        let directory = directory.path().to_path_buf();
        let ended = support::how_it_ended(patience, move || {
            support::run_on_a_terminal_within(
                master,
                limits,
                Path::new("/bin/sh"),
                &directory,
                &arguments,
                &environment,
            )
        });
        match ended {
            support::HowItEnded::Panicked(said) => said,
            support::HowItEnded::Returned => {
                panic!("a run that outlived its limit returned and did not fail")
            }
            support::HowItEnded::NotOver => {
                panic!("a run that outlived its limit was still going after {patience:?}")
            }
        }
    };

    // The first run: the shell is still waiting when the limit on its run is reached.
    let alive = directory.path().join("alive");
    let alive_reader = support::fifo_for_reading(&alive);
    let master = support::open_terminal_master();
    let slave = support::open_slave_end(&master);
    assert!(
        !support::master_is_closed(&slave),
        "the master end is open before the run, so a held copy of the other end finds nothing to read"
    );
    let said = panic_of(master, format!("{holder}; wait"), &alive);
    assert!(
        said.contains("did not end within 3s"),
        "the panic names the limit that was reached: {said}"
    );
    assert!(
        said.contains("started") && said.contains("its group was signalled"),
        "the panic carries what the shell wrote and says its group was signalled: {said}"
    );
    assert!(
        support::fifo_has_no_writer(&alive_reader, Duration::from_secs(10)),
        "neither the shell nor the program it started holds anything after the run: {said}"
    );
    assert!(
        support::master_is_closed_within(&slave, Duration::from_secs(5)),
        "the terminal's master end is closed after the run: {said}"
    );

    // The second run: the shell has ended, and the program it started holds the terminal.
    let gone = directory.path().join("gone");
    let gone_reader = support::fifo_for_reading(&gone);
    let said = panic_of(support::open_terminal_master(), holder.to_owned(), &gone);
    assert!(
        said.contains("still open 4s later"),
        "the panic names the limit that was reached: {said}"
    );
    assert!(
        said.contains("started") && said.contains("its group was signalled"),
        "the panic carries what the shell wrote and says its group was signalled: {said}"
    );
    assert!(
        support::fifo_has_no_writer(&gone_reader, Duration::from_secs(10)),
        "the program that held the terminal is gone after the run: {said}"
    );

    // The third run: the shell writes without end, and its run limit is still read.
    let endless = directory.path().join("endless");
    let endless_reader = support::fifo_for_reading(&endless);
    let said = panic_of(support::open_terminal_master(), flood.to_owned(), &endless);
    assert!(
        said.contains("did not end within 3s"),
        "a program that writes without end is stopped by its run limit: {said}"
    );
    assert!(
        said.contains("started") && said.contains("its group was signalled"),
        "the panic carries what the shell wrote and says its group was signalled: {said}"
    );
    assert!(
        support::fifo_has_no_writer(&endless_reader, Duration::from_secs(10)),
        "the shell that wrote without end is gone after the run: {said}"
    );
}

/// The read of one end of a run is bounded: a call takes one slice from an end that never runs dry
/// and says that the end has not been reached, and the calls together take the whole of it.
///
/// The end here is a file of three slices and a hundred bytes, which is read with no process at
/// all. The file gives whole chunks, so the bound of a slice holds exactly; after short reads a
/// call can take up to a chunk less a byte more. The case shows the bound of one call. It does not
/// show the loop of a run reading its limits between two slices.
#[cfg(unix)]
#[test]
fn a_read_of_an_end_that_never_runs_dry_returns_after_one_slice() {
    let directory = tempfile::TempDir::new().expect("a directory on the internal disk");
    let path = directory.path().join("endless");
    let whole = 3 * support::READ_SLICE + 100;
    std::fs::write(&path, vec![b'x'; whole]).expect("the file is written");
    let end = rustix::fd::OwnedFd::from(std::fs::File::open(&path).expect("the file opens"));
    let mut taken = Vec::new();
    let mut calls = 0;
    loop {
        let before = taken.len();
        let reached = support::take_what_is_there(&end, &mut taken).expect("the file is read");
        calls += 1;
        assert!(
            taken.len() - before <= support::READ_SLICE,
            "call {calls} took {} bytes, more than a slice of {}",
            taken.len() - before,
            support::READ_SLICE
        );
        if reached {
            break;
        }
        assert!(calls < 10, "the end was not reached after {calls} calls");
    }
    assert_eq!(taken.len(), whole, "the calls together took the whole file");
    assert_eq!(calls, 4, "three slices and the rest are four calls");
}

/// KR-REQ-19.05: cloning or adopting a repository runs nothing its content planted, and a clone
/// copies none of its hooks.
///
/// KR-REQ-14.23 and KR-ACC-030, the part about clone and adoption: a local clone and an adoption of
/// the planted repository leave no sentinel, and the clone holds no hook out of the planted
/// template.
#[test]
fn no_planted_helper_runs_during_a_clone_of_the_planted_repository_or_an_adoption_of_it() {
    let fixture = Fixture::with_brokers(installed_broker());
    let planted = planted_repository(fixture.work(), "source", false);

    // A local-path clone of the planted repository. An `uploadpack.packObjectsHook` and every
    // template and checkout hook would run here.
    let cloned = fixture
        .service()
        .project_clone(
            &actor(),
            &kr_protocol::project::ProjectCloneParams {
                destination: destination(fixture.environment_id(), fixture.work(), "cloned"),
                label: "cloned".to_owned(),
                source: kr_protocol::project::CloneSource::Remote {
                    remote: kr_protocol::project::RemoteSpecification {
                        remote_name: "origin".to_owned(),
                        transport: kr_protocol::project::RemoteTransport::LocalPath,
                        url: planted.path.display().to_string(),
                        provider: String::new(),
                        credential_broker: String::new(),
                    },
                },
            },
            Some(&action("project.clone", 2)),
        )
        .expect("a planted repository can still be cloned");
    assert_eq!(
        cloned.operation.state,
        kr_protocol::project::OperationState::Completed
    );

    // And an adoption of the planted repository itself, which reads its configuration.
    let adopted = fixture
        .service()
        .project_adopt(
            &actor(),
            &ProjectAdoptParams {
                destination: destination(fixture.environment_id(), fixture.work(), "source"),
                label: "adopted".to_owned(),
                flow: AdoptionFlow::ExistingCheckout,
            },
            Some(&action("project.adopt", 3)),
        )
        .expect("an existing checkout is adopted");
    assert_eq!(adopted.project.label, "adopted");

    assert_eq!(
        planted.escaped(),
        Vec::<String>::new(),
        "no planted helper ran during the clone or the adoption"
    );

    // A clone copies the template's hooks into the new repository, so the new one has none.
    let hooks = fixture.work().join("cloned/.git/hooks");
    // An absent hooks directory is a clone with no hooks; a directory this test cannot read is not
    // an answer at all, so it fails rather than passing as empty.
    let installed: Vec<String> = support::names_in_if_any(&hooks)
        .into_iter()
        .filter(|name| !name.ends_with(".sample"))
        .collect();
    assert_eq!(
        installed,
        Vec::<String>::new(),
        "the clone copied no hook out of the planted template"
    );
}

/// KR-REQ-19.05: a repository whose configuration names a helper this host cannot neutralise is
/// refused as untrusted rather than taken into the registry, and nothing runs before the refusal.
///
/// KR-ACC-030 and KR-REQ-14.23, the part about a helper the profile cannot neutralise: a remote
/// helper and an `insteadOf` rewrite are exposed as limitations, adoption is refused as untrusted
/// and names them, and no sentinel appears before the refusal.
#[test]
fn a_repository_whose_configuration_names_a_remote_helper_is_refused_rather_than_adopted() {
    let fixture = Fixture::create();
    let planted = planted_repository(fixture.work(), "refusing", true);
    // Reading it is allowed and the limitation is exposed, which is what section 14 asks for in
    // place of executing an ungranted helper.
    let repository = OpenedRepository::open(
        fixture.service().profile(),
        fixture.environment_id(),
        &planted.path,
    )
    .expect("a read exposes the limitation rather than refusing");
    let limitations = repository.audit().limitations().join("\n");
    for key in ["remote.origin.vcs", "insteadof"] {
        assert!(
            limitations.contains(key),
            "the limitation names {key}: {limitations}"
        );
    }
    assert_eq!(
        repository.audit().refused,
        vec![
            "remote.origin.vcs",
            "url.https://example.invalid/.insteadof"
        ]
    );
    // Taking it into this host's registry is refused: a record is a promise to serve the
    // repository and its remotes, and this host cannot neutralise what that configuration names.
    let refusal = fixture
        .service()
        .project_adopt(
            &actor(),
            &ProjectAdoptParams {
                destination: destination(fixture.environment_id(), fixture.work(), "refusing"),
                label: "refusing".to_owned(),
                flow: AdoptionFlow::ExistingCheckout,
            },
            Some(&action("project.adopt", 4)),
        )
        .expect_err("the adoption is refused");
    assert_eq!(
        refusal.code(),
        kr_protocol::error::ErrorCode::RepositoryUntrusted
    );
    for key in ["remote.origin.vcs", "insteadof"] {
        assert!(
            refusal.to_string().contains(key),
            "the refusal names {key}: {refusal}"
        );
    }
    assert_eq!(
        planted.escaped(),
        Vec::<String>::new(),
        "nothing ran before the refusal"
    );
}

/// KR-REQ-14.23, the part about the fixture's neutralised keys: every key the fixture plants is
/// exposed as a limitation of the repository, and the filter, diff and merge drivers its attributes
/// name are stated by name.
#[test]
fn every_neutralised_key_the_fixture_names_is_exposed_as_a_limitation() {
    // Section 14 says that where faithful interpretation requires an ungranted helper, the host
    // exposes the limitation instead of executing it. So every key the fixture plants has to
    // appear in what the host says about the repository.
    let fixture = Fixture::create();
    let planted = planted_repository(fixture.work(), "audited", false);
    let repository = OpenedRepository::open(
        fixture.service().profile(),
        fixture.environment_id(),
        &planted.path,
    )
    .expect("the repository opens");
    let limitations = repository.audit().limitations().join("\n").to_lowercase();
    for key in &planted.neutralised {
        let key = key.to_lowercase();
        // A driver key is neutralised by its driver rather than by its own name, and the
        // limitation says so: "the filter driver marker is defined and is not run".
        let stated = key.split('.').collect::<Vec<&str>>();
        let by_driver = stated.len() == 3
            && limitations.contains(&format!("{} driver {}", stated[0], stated[1]));
        assert!(
            limitations.contains(&key) || by_driver,
            "{key} is exposed as a limitation:\n{limitations}"
        );
    }
    // The three drivers the attributes name are stated by name.
    for driver in [
        "filter driver marker",
        "diff driver marker",
        "merge driver marker",
    ] {
        assert!(
            limitations.contains(driver),
            "{driver} is stated:\n{limitations}"
        );
    }
}

/// KR-REQ-14.23, the part about the options that would restore what the profile disables: a
/// configuration override (`-c`, `--config-env`), a template (`--template`), an exec path, a
/// Git or work-tree directory and an upload or receive pack program are each refused as an
/// argument this service does not pass.
#[test]
fn a_subcommand_that_discards_the_users_work_cannot_be_run_at_all() {
    // The one place a subprocess is started refuses these, so "never clean, stash or discard
    // untracked files to start a reviewer" and "never run commit, push or destructive revert
    // merely because review was marked complete" are properties of the code rather than of the
    // call sites.
    for refused in [
        "clean",
        "stash",
        "reset",
        "restore",
        "commit",
        "push",
        "revert",
        "rebase",
        "merge",
        "cherry-pick",
        "am",
        "apply",
        "gc",
        "prune",
        "filter-branch",
        "branch",
        "rm",
        "mv",
        "add",
    ] {
        let arguments = [OsStr::new(refused)];
        let refusal =
            check_arguments(&arguments).expect_err("a subcommand outside the allowlist is refused");
        assert!(
            refusal
                .to_string()
                .contains("not a subcommand this service runs"),
            "{refused} is refused by name: {refusal}"
        );
    }
    // And no invocation carries a forced form or an override of the profile's own decisions.
    for refused in [
        "--force",
        "--force-with-lease",
        "-f",
        "-c",
        "--exec-path=/tmp",
        "--git-dir=/tmp",
        "--work-tree=/tmp",
        "--upload-pack=sh",
        "--receive-pack=sh",
        "--config-env=core.pager=X",
        "--template=/tmp/hooks",
    ] {
        let arguments = [OsStr::new("status"), OsStr::new(refused)];
        assert!(
            check_arguments(&arguments).is_err(),
            "{refused} is not an argument this service passes"
        );
    }
    // The subcommands this service does run are exactly the ones its own work needs.
    for permitted in [
        "status",
        "config",
        "rev-parse",
        "init",
        "clone",
        "worktree",
        "checkout",
        "diff",
        "symbolic-ref",
        "ls-files",
        "cat-file",
        "show-ref",
    ] {
        let arguments = [OsStr::new(permitted)];
        check_arguments(&arguments)
            .unwrap_or_else(|error| panic!("{permitted} is one this service runs: {error}"));
    }
    // update-ref is permitted only in its expected-old-value form.
    check_arguments(&[
        OsStr::new("update-ref"),
        OsStr::new("refs/heads/main"),
        OsStr::new("0123456789abcdef0123456789abcdef01234567"),
        OsStr::new("abcdef0123456789abcdef0123456789abcdef01"),
    ])
    .expect("update-ref with expected old value is permitted");
    check_arguments(&[
        OsStr::new("update-ref"),
        OsStr::new("--no-deref"),
        OsStr::new("refs/heads/main"),
        OsStr::new("0123456789abcdef0123456789abcdef01234567"),
        OsStr::new("abcdef0123456789abcdef0123456789abcdef01"),
    ])
    .expect("update-ref with --no-deref is permitted");
    // A repository whose object format is the longer one names its objects in it, and `@` is an
    // ordinary character in a reference name: only Git's own `@{` syntax names something else.
    check_arguments(&[
        OsStr::new("update-ref"),
        OsStr::new("refs/heads/release@2026"),
        OsStr::new(&"a".repeat(64)),
        OsStr::new(&"b".repeat(64)),
    ])
    .expect("a reference and objects a repository can really hold are permitted");
    // `@` in any position, including the last. `git check-ref-format` accepts both of these.
    for held in ["refs/heads/release@", "refs/heads/@"] {
        check_arguments(&[
            OsStr::new("update-ref"),
            OsStr::new(held),
            OsStr::new("0123456789abcdef0123456789abcdef01234567"),
            OsStr::new("abcdef0123456789abcdef0123456789abcdef01"),
        ])
        .unwrap_or_else(|error| panic!("{held} is a name a repository holds: {error}"));
    }

    for (refused, reason) in [
        (
            vec![
                OsStr::new("update-ref"),
                OsStr::new("-d"),
                OsStr::new("refs/heads/main"),
            ],
            "deletes a reference",
        ),
        (
            vec![
                OsStr::new("update-ref"),
                OsStr::new("--delete"),
                OsStr::new("refs/heads/main"),
            ],
            "deletes a reference",
        ),
        (
            vec![OsStr::new("update-ref"), OsStr::new("--stdin")],
            "reads updates from standard input",
        ),
        (
            vec![
                OsStr::new("update-ref"),
                OsStr::new("refs/heads/main"),
                OsStr::new("abcdef0123456789abcdef0123456789abcdef01"),
            ],
            "requires an expected old value",
        ),
        (
            vec![
                OsStr::new("update-ref"),
                OsStr::new("-c"),
                OsStr::new("core.pager=sh"),
                OsStr::new("refs/heads/main"),
                OsStr::new("new"),
                OsStr::new("old"),
            ],
            "not an argument this service passes",
        ),
        (
            vec![
                OsStr::new("update-ref"),
                OsStr::new("--force"),
                OsStr::new("refs/heads/main"),
                OsStr::new("new"),
                OsStr::new("old"),
            ],
            "not an argument this service passes",
        ),
        // A deletion written as a three-argument update: Git removes a reference whose new value
        // is the null object, so the shape alone does not make a vector an update.
        (
            vec![
                OsStr::new("update-ref"),
                OsStr::new("refs/heads/main"),
                OsStr::new("0000000000000000000000000000000000000000"),
                OsStr::new("abcdef0123456789abcdef0123456789abcdef01"),
            ],
            "deletes or creates a reference",
        ),
        // And a creation written the same way: the null object as the expected old value asserts
        // the reference does not exist, which is not a compare-and-swap on one that does.
        (
            vec![
                OsStr::new("update-ref"),
                OsStr::new("refs/heads/main"),
                OsStr::new("abcdef0123456789abcdef0123456789abcdef01"),
                OsStr::new("0000000000000000000000000000000000000000"),
            ],
            "deletes or creates a reference",
        ),
        (
            vec![
                OsStr::new("update-ref"),
                OsStr::new("refs/heads/main"),
                OsStr::new("abcdef0123456789abcdef0123456789abcdef0"),
                OsStr::new("abcdef0123456789abcdef0123456789abcdef01"),
            ],
            "is not the new value as a full object name",
        ),
        (
            vec![
                OsStr::new("update-ref"),
                OsStr::new("refs/heads/main"),
                OsStr::new("abcdef0123456789abcdef0123456789abcdef01"),
                OsStr::new("HEAD"),
            ],
            "is not the expected old value as a full object name",
        ),
        // A short name is resolved by Git against its own search rules, which is a different
        // reference from the one the caller named.
        (
            vec![
                OsStr::new("update-ref"),
                OsStr::new("main"),
                OsStr::new("abcdef0123456789abcdef0123456789abcdef01"),
                OsStr::new("0123456789abcdef0123456789abcdef01234567"),
            ],
            "is not a full reference name",
        ),
        (
            vec![
                OsStr::new("update-ref"),
                OsStr::new("refs/heads/main@{1}"),
                OsStr::new("abcdef0123456789abcdef0123456789abcdef01"),
                OsStr::new("0123456789abcdef0123456789abcdef01234567"),
            ],
            "is not a full reference name",
        ),
        (
            vec![
                OsStr::new("update-ref"),
                OsStr::new("refs/heads/main"),
                OsStr::new(&"0".repeat(64)),
                OsStr::new(&"b".repeat(64)),
            ],
            "deletes or creates a reference",
        ),
        (
            vec![
                OsStr::new("update-ref"),
                OsStr::new("refs/heads/../../HEAD"),
                OsStr::new("abcdef0123456789abcdef0123456789abcdef01"),
                OsStr::new("0123456789abcdef0123456789abcdef01234567"),
            ],
            "is not a full reference name",
        ),
    ] {
        let err = check_arguments(&refused).expect_err("refused");
        assert!(
            err.to_string().contains(reason),
            "{err} should contain {reason}"
        );
    }
    // An empty template is the one this host already points at, so it is allowed through.
    let arguments = [OsStr::new("clone"), OsStr::new("--template=")];
    check_arguments(&arguments).expect("an empty template names nothing");
}

#[test]
fn no_configuration_outside_the_repository_reaches_a_git_invocation() {
    // The profile sets GIT_CONFIG_NOSYSTEM and points the global and system files at a zero-byte
    // file it owns, so the only configuration an invocation sees is the repository's own. This
    // asks Git where every setting came from and checks the answer.
    let fixture = Fixture::create();
    let path = ordinary_repository(fixture.work(), "origins");
    let repository =
        OpenedRepository::open(fixture.service().profile(), fixture.environment_id(), &path)
            .expect("the repository opens");
    let arguments: [&OsStr; 4] = [
        OsStr::new("config"),
        OsStr::new("--list"),
        OsStr::new("--show-origin"),
        OsStr::new("--null"),
    ];
    let listing = fixture
        .service()
        .profile()
        .run_checked(&repository.read(&arguments))
        .expect("the configuration is listed");
    // With `--null` the records alternate: an origin, then the key and its value. So every other
    // record is an origin.
    let records: Vec<&str> = listing
        .split('\0')
        .filter(|record| !record.is_empty())
        .collect();
    let mut origins: Vec<&str> = records.iter().step_by(2).copied().collect();
    origins.sort_unstable();
    origins.dedup();
    assert!(!origins.is_empty(), "the listing named its origins");
    let top = repository.top_level().display().to_string();
    for origin in &origins {
        let acceptable = *origin == "command line:"
            // Git prints a repository-local file relative to the repository.
            || *origin == "file:.git/config"
            || *origin == "file:config.worktree"
            || origin.contains(&top)
            // The profile's own zero-byte file, named as the global or the system file.
            || origin.contains("empty-config");
        assert!(
            acceptable,
            "every setting comes from the repository, the command line or this host's own empty \
             file, and this one came from {origin}"
        );
    }
}

/// KR-REQ-14.23, the part about the audit: reading a planted repository's own configuration through
/// the profile finds its filter driver by name and classifies its fsmonitor for blanking, and no
/// sentinel appears.
#[test]
fn the_audit_reads_the_repositorys_own_configuration_through_the_profile() {
    // The classifier is unit-tested against recorded listings; this proves it reads a real
    // repository's own file the same way.
    let fixture = Fixture::create();
    let planted = planted_repository(fixture.work(), "read-back", false);
    let audit =
        ConfigurationAudit::take(fixture.service().profile(), &planted.path, None, None, None)
            .expect("the configuration is read");
    assert!(
        audit
            .drivers
            .contains(&("filter".to_owned(), "marker".to_owned())),
        "the planted filter driver is found by name: {:?}",
        audit.drivers
    );
    assert!(
        audit.blanked.iter().any(|key| key == "core.fsmonitor"),
        "the planted fsmonitor is found: {:?}",
        audit.blanked
    );
    assert!(audit.refused.is_empty(), "nothing needs refusing here");
    assert_eq!(planted.escaped(), Vec::<String>::new());
}

#[test]
fn a_git_invocation_that_runs_too_long_is_stopped_and_says_so() {
    // The bound is the host's rather than the repository's, and a subprocess that outlives it is
    // ended by the handle this host holds rather than by a name or a pattern.
    //
    // So the child here is one that cannot finish on its own: the configuration file it is asked
    // to read is a named pipe nothing ever writes to, and a reader of one of those waits in the
    // open until a writer arrives. Only the host ends it, which is the path this test is about.
    // A real command under a bound shorter than it takes would not do: `run` answers a child that
    // has already exited with the child's own output, so on a host fast enough to finish first the
    // test would assert nothing, and how fast the host is would decide what was tested.
    let fixture = Fixture::create();
    let path = ordinary_repository(fixture.work(), "slow");
    let unwritten = pipe_nothing_writes_to(fixture.work(), "configuration-nothing-writes");
    let arguments: [&OsStr; 5] = [
        OsStr::new("config"),
        OsStr::new("--list"),
        OsStr::new("--null"),
        OsStr::new("--file"),
        unwritten.as_os_str(),
    ];
    let request =
        GitRequest::read(&path, &arguments).with_deadline(std::time::Duration::from_millis(250));
    let started = std::time::Instant::now();
    let refusal = fixture
        .service()
        .profile()
        .run(&request)
        .expect_err("a child that cannot finish is stopped rather than waited on for ever");
    let waited = started.elapsed();
    let said = refusal.to_string();
    assert!(
        said.contains("ran longer than 250 milliseconds and was stopped"),
        "the refusal says the invocation was stopped and what it ran past: {refusal}"
    );
    assert!(
        !said.contains("could not confirm"),
        "the host ended what it started and knows it did: {refusal}"
    );
    assert!(
        waited >= std::time::Duration::from_millis(250),
        "the deadline was waited out rather than declared: {waited:?}"
    );
}

/// KR-REQ-14.23, the part about the fixture document: every key it neutralises has a rule in this
/// host's table or a driver section, and every key it refuses is refused by that table and not
/// blanked.
#[test]
fn the_fixture_document_and_the_hosts_own_table_name_the_same_keys() {
    // The fixture is the list a person reads and the table is the list the code applies. A key in
    // one and not the other is a gap nobody would notice.
    let fixture = restricted_profile_fixture();
    for entry in fixture["neutralised"]
        .as_array()
        .expect("the fixture lists its neutralised entries")
    {
        let key = entry["key"]
            .as_str()
            .expect("each entry names its key")
            .to_ascii_lowercase();
        // A driver key is neutralised by name from the audit rather than from the table, so it is
        // the section that has to be known.
        let by_table = kr_project::git::EXECUTION_KEYS
            .iter()
            .any(|rule| rule.matches(&key));
        let by_driver = kr_project::git::DRIVER_SECTIONS
            .iter()
            .any(|(section, keys)| {
                key.starts_with(&format!("{section}."))
                    && keys
                        .iter()
                        .any(|(leaf, _)| key.ends_with(&format!(".{leaf}")))
            });
        assert!(
            by_table || by_driver,
            "{key} is in the fixture and this host has no rule for it"
        );
    }
    for entry in fixture["refused"]
        .as_array()
        .expect("the fixture lists its refused entries")
    {
        let key = entry["key"]
            .as_str()
            .expect("each entry names its key")
            .to_ascii_lowercase();
        let rule = kr_project::git::EXECUTION_KEYS
            .iter()
            .find(|rule| rule.matches(&key))
            .unwrap_or_else(|| panic!("{key} is in the fixture and this host has no rule for it"));
        assert_eq!(
            rule.disposal,
            kr_project::git::Disposal::Refuse,
            "{key} is refused rather than blanked"
        );
    }
}

/// KR-REQ-14.24, KR-REQ-14.23 and KR-ACC-030, the part about a driver the audit cannot see: a
/// filter defined in a submodule's own configuration is invisible to the parent's audit, and the
/// status that counts the submodule from the index leaves no sentinel.
#[test]
fn a_submodules_own_filter_never_runs_because_this_host_never_enters_one() {
    // A submodule's configuration lives in the parent's modules directory, which the parent's own
    // configuration listing does not read. So a driver defined there is one the audit cannot see
    // and cannot blank, and the only safe answer is never to enter the submodule. Checking a
    // submodule's dirtiness is what would enter it, so every read passes `--ignore-submodules=all`
    // and the submodules are counted from the index instead.
    let fixture = Fixture::create();
    let planted = support::planted_submodule(fixture.work(), "with-submodule", "vendor/child");
    let repository = OpenedRepository::open(
        fixture.service().profile(),
        fixture.environment_id(),
        &planted.parent,
    )
    .expect("the parent opens");
    // The audit genuinely cannot see the submodule's driver, which is why this matters.
    assert!(
        !repository
            .audit()
            .drivers
            .iter()
            .any(|(_, name)| name == "child"),
        "the submodule's driver is invisible to the parent's audit: {:?}",
        repository.audit().drivers
    );
    let surveyed = survey(
        fixture.service().profile(),
        &repository,
        &PreviewRequest {
            project_repository_id: kr_protocol::ids::ProjectRepositoryId::new(
                kr_protocol::scalars::Uuid::from_bytes([3; 16]),
            ),
            kind: WorkspaceKind::Isolated,
            policy: include_everything(),
            base_revision: "HEAD",
            base_reference: None,
            base_change_set_id: None,
            at_ms: kr_protocol::scalars::TimestampMs::new(1),
        },
    )
    .expect("the status is read");
    assert_eq!(
        planted.escaped(),
        Vec::<String>::new(),
        "the submodule's own filter never ran"
    );
    // And the submodule is still counted and named, from the index.
    let submodules: Vec<&str> = surveyed
        .entries
        .iter()
        .filter(|entry| entry.class == kr_protocol::project::InclusionClass::Submodule)
        .map(|entry| entry.path.as_str())
        .collect();
    assert_eq!(submodules, vec![planted.submodule_path.as_str()]);
    let count = surveyed
        .preview
        .counts
        .iter()
        .find(|count| count.class == kr_protocol::project::InclusionClass::Submodule)
        .expect("the preview counts submodules");
    assert_eq!(count.total, kr_protocol::scalars::U64::new(1));
    // And the host says what it did not look at.
    assert!(
        surveyed
            .preview
            .limitations
            .iter()
            .any(|line| line.contains("does not look inside one")),
        "the limitation is stated: {:?}",
        surveyed.preview.limitations
    );
}

/// KR-REQ-14.24, KR-REQ-14.23 and KR-ACC-030, the part about spellings of a driver's name: a
/// filter whose name differs in case, and one whose name holds an equals sign, are each found by
/// the audit and neither runs during a status.
#[test]
fn a_driver_named_in_a_spelling_an_override_could_miss_still_never_runs() {
    // A configuration subsection is case-sensitive, and a command-line `-c` splits its argument at
    // the first equals sign. Either would let a driver survive an override that was spelled or
    // carried wrongly, so this plants both spellings in real repositories and asks for a status.
    for (name, key) in [("mixed-case", "Mixed"), ("with-equals", "with=equals")] {
        let fixture = Fixture::create();
        let path = ordinary_repository(fixture.work(), name);
        let sentinels = support::plant_named_driver(fixture.work(), &path, name, key);
        let repository =
            OpenedRepository::open(fixture.service().profile(), fixture.environment_id(), &path)
                .expect("the repository opens");
        assert!(
            repository
                .audit()
                .drivers
                .iter()
                .any(|(section, found)| section == "filter" && found == key),
            "the audit found {key} under its own spelling: {:?}",
            repository.audit().drivers
        );
        let arguments: [&OsStr; 5] = [
            OsStr::new("status"),
            OsStr::new("--porcelain=v2"),
            OsStr::new("-z"),
            OsStr::new("--untracked-files=all"),
            OsStr::new("--ignore-submodules=all"),
        ];
        fixture
            .service()
            .profile()
            .run_checked(&repository.read(&arguments))
            .expect("the status is read");
        // The directory is there and empty: a marker that ran would have written into it, which is
        // what `plant_named_driver` proved before the status was taken.
        assert_eq!(
            support::names_in(&sentinels),
            Vec::<String>::new(),
            "the {key} driver never ran during the status"
        );
    }
}

/// KR-REQ-14.23 and KR-ACC-030, the part about a driver the profile cannot override: a repository
/// whose configuration holds a driver name this host cannot carry in an override is refused as
/// untrusted, and the refusal says the key cannot be expressed.
#[cfg(unix)]
#[test]
fn a_configuration_key_this_host_cannot_express_stops_it_reading_the_repository_at_all() {
    // A driver whose name this host cannot carry in an environment value is one whose override
    // would be for a different key. Reading the repository beside it could be reading it *through*
    // it, so nothing is read.
    use std::io::Write as _;

    let fixture = Fixture::create();
    let path = ordinary_repository(fixture.work(), "unreadable-config");
    // Git accepts a subsection that is not valid text, and `git config` would refuse to write it,
    // so the fixture writes the configuration file itself.
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(path.join(".git/config"))
        .expect("the repository's own configuration opens");
    file.write_all(b"[filter \"bad\xffname\"]\n\tclean = /bin/echo\n")
        .expect("a subsection that is not valid text");
    drop(file);
    let refusal =
        OpenedRepository::open(fixture.service().profile(), fixture.environment_id(), &path)
            .expect_err("this host does not read a repository beside a name it cannot override");
    assert_eq!(
        refusal.code(),
        kr_protocol::error::ErrorCode::RepositoryUntrusted
    );
    assert!(
        refusal.to_string().contains("cannot express"),
        "the refusal says why: {refusal}"
    );
}

#[test]
fn a_configuration_key_that_carries_a_credential_is_not_repeated_in_a_diagnostic() {
    // A configuration key can hold a URL: `[url "https://token@host/"] insteadOf = ...` puts one
    // in the subsection, and that key travels into the limitation and the refusal.
    let fixture = Fixture::create();
    let path = ordinary_repository(fixture.work(), "credential-in-a-key");
    support::git_raw(
        &path,
        [
            "config",
            "--local",
            "--",
            "url.https://tokenuser:SECRET@example.invalid/.insteadOf",
            "kr:",
        ],
    );
    // A token in a query is as much a credential as one in user information.
    support::git_raw(
        &path,
        [
            "config",
            "--local",
            "--",
            "url.https://example.invalid/?access_token=QUERYSECRET.insteadOf",
            "kq:",
        ],
    );
    // And a driver's own name is a subsection too, so it can hold one as well.
    support::git_raw(
        &path,
        [
            "config",
            "--local",
            "--",
            "filter.https://driveruser:DRIVERSECRET@example.invalid/.clean",
            "cat",
        ],
    );
    // A quote inside a subsection is text a URL parser cannot terminate on, which is exactly why
    // a subsection is replaced rather than parsed.
    support::git_raw(
        &path,
        [
            "config",
            "--local",
            "--",
            "url.https://example.invalid/x?next=\"quoted\"&access_token=QUOTEDSECRET.insteadOf",
            "kx:",
        ],
    );
    let repository =
        OpenedRepository::open(fixture.service().profile(), fixture.environment_id(), &path)
            .expect("a read is allowed and states the limitation");
    let limitations = repository.audit().limitations().join("\n");
    assert!(
        limitations.to_ascii_lowercase().contains("insteadof"),
        "the limitation names the key: {limitations}"
    );
    // A subsection is not a URL: it is whatever the repository chose. So one that could carry a
    // credential is not parsed and not echoed, and what a person gets is the section, the leaf and
    // a fingerprint that tells two keys apart.
    assert!(
        limitations.contains("url...a-name-of") && limitations.contains("does-not-repeat"),
        "an unsafe subsection is replaced rather than parsed: {limitations}"
    );
    assert!(
        limitations.contains(".insteadof"),
        "and the leaf still says which key it was: {limitations}"
    );
    // The fingerprint is what tells two replaced names apart, so it has to be there and the two
    // url keys' replacements have to differ.
    let fingerprints: Vec<&str> = limitations
        .split("does-not-repeat-")
        .skip(1)
        .filter_map(|tail| tail.split("..").next())
        .collect();
    assert!(
        fingerprints.len() >= 3,
        "every replaced name carries one: {limitations}"
    );
    for fingerprint in &fingerprints {
        assert_eq!(fingerprint.len(), 16, "of a fixed length: {fingerprint}");
        assert!(
            fingerprint
                .chars()
                .all(|character| character.is_ascii_hexdigit()),
            "of the digest's own bytes: {fingerprint}"
        );
    }
    let mut distinct = fingerprints.clone();
    distinct.sort_unstable();
    distinct.dedup();
    assert_eq!(
        distinct.len(),
        fingerprints.len(),
        "and two different names are two different fingerprints: {fingerprints:?}"
    );
    assert!(
        limitations.contains("the filter driver ..a-name-of"),
        "a driver's own name is a subsection too: {limitations}"
    );
    for secret in [
        "SECRET",
        "QUERYSECRET",
        "DRIVERSECRET",
        "QUOTEDSECRET",
        "example.invalid",
        "tokenuser",
        "driveruser",
    ] {
        assert!(
            !limitations.contains(secret),
            "no limitation repeats what a key carried ({secret}): {limitations}"
        );
    }
    let refusal = repository
        .audit()
        .require_neutralised()
        .expect_err("taking it into the registry is refused");
    for secret in ["SECRET", "QUERYSECRET", "QUOTEDSECRET", "example.invalid"] {
        assert!(
            !refusal.to_string().contains(secret),
            "the refusal does not repeat it either ({secret}): {refusal}"
        );
    }
}

/// KR-REQ-14.23, the part about the options that would restore what the profile disables: a
/// template (`--t`, `--templ`) and a configuration override (`--conf`) named by an abbreviation
/// Git accepts are each refused as an invalid argument.
#[test]
fn the_shortest_abbreviation_of_a_forbidden_option_is_refused() {
    // Git accepts an unambiguous abbreviation of a long option, so a check that only looks at the
    // spelled-out form is a check a caller walks around. `--t` is `--template`.
    let fixture = Fixture::create();
    let path = ordinary_repository(fixture.work(), "abbreviated");
    for argument in [
        "--t=/etc",
        "--templ=/etc",
        "-qf",
        "--conf=filter.x.clean=sh",
    ] {
        let arguments = [
            std::ffi::OsStr::new("status"),
            std::ffi::OsStr::new(argument),
        ];
        let refusal = fixture
            .service()
            .profile()
            .run(&kr_project::git::GitRequest::read(&path, &arguments))
            .expect_err("an abbreviation of a forbidden option is refused");
        assert_eq!(
            refusal.code(),
            kr_protocol::error::ErrorCode::InvalidArgument,
            "{argument} is refused: {refusal}"
        );
    }
}

#[test]
fn a_credential_git_itself_prints_does_not_reach_a_caller() {
    // Git prints the configuration key and the value it objected to, so a credential can travel
    // to a caller in Git's *own* words rather than in this host's. The key here holds a URL, a
    // quote, a space and a query, which is every shape a search for a credential read wrongly.
    let fixture = Fixture::create();
    let path = ordinary_repository(fixture.work(), "git-said-it");
    let key = concat!(
        "diff.https://b.invalid/x?next=\"two words\"&access_token=GITSAIDSECRET",
        ".binary"
    );
    support::git_raw(&path, ["config", "--local", "--", key, "invalid"]);
    // Git refuses the boolean, so this is an error path rather than a successful read.
    let arguments = [
        std::ffi::OsStr::new("status"),
        std::ffi::OsStr::new("--porcelain=v2"),
    ];
    let output = fixture
        .service()
        .profile()
        .run(&kr_project::git::GitRequest::read(&path, &arguments))
        .expect("the invocation itself runs");
    assert!(
        !output.success,
        "Git refuses the value, which is the error path this test is about"
    );
    for secret in ["GITSAIDSECRET", "access_token", "two words"] {
        assert!(
            !output.stderr.contains(secret),
            "what Git said does not reach a caller with {secret} in it: {}",
            output.stderr
        );
    }
    assert!(
        output.stderr.contains("does-not-repeat"),
        "and what was taken out is named: {}",
        output.stderr
    );
    // The same through a real service call that reaches that status, whose error is what a caller
    // and the journal hold. Adoption succeeds — Git only objects to the value when it reads the
    // key for a diff — and the preview is what takes the status.
    let project = fixture
        .service()
        .project_adopt(
            &actor(),
            &ProjectAdoptParams {
                destination: destination(fixture.environment_id(), fixture.work(), "git-said-it"),
                label: "git-said-it".to_owned(),
                flow: AdoptionFlow::ExistingCheckout,
            },
            Some(&action("project.adopt", 90)),
        )
        .expect("the repository is adopted")
        .project
        .project_repository_id;
    let refusal = fixture
        .service()
        .workspace_create(
            &actor(),
            &kr_protocol::project::WorkspaceCreateParams {
                project_repository_id: project,
                label: "git-said-it".to_owned(),
                kind: WorkspaceKind::SharedExisting,
                isolation: kr_protocol::scalars::Nullable(None),
                policy: include_everything(),
                base_revision: kr_protocol::scalars::Nullable(None),
                base_change_set_id: kr_protocol::scalars::Nullable(None),
                destination: kr_protocol::scalars::Nullable(None),
                preview_only: true,
            },
            None,
        )
        .expect_err("Git refuses the value while taking the status")
        .to_string();
    for secret in ["GITSAIDSECRET", "access_token", "two words"] {
        assert!(
            !refusal.contains(secret),
            "nor through the service's own error ({secret}): {refusal}"
        );
    }
    assert!(
        refusal.contains("does-not-repeat"),
        "and that error says what it took out: {refusal}"
    );
}

#[test]
fn nothing_a_caller_or_a_repository_supplied_reaches_a_refusal() {
    // A refusal names the rule it is applying, not the text it refused. A caller can put anything
    // in a branch name, a revision or a destination, and a refusal is kept: it is answered to the
    // caller and written into the journal beside the action.
    let fixture = Fixture::create();
    let path = ordinary_repository(fixture.work(), "refusals");
    let carrying = "https://user:REFUSALSECRET@b.invalid/x";
    let mut refusals: Vec<String> = Vec::new();
    // A branch name, through `project.init`.
    refusals.push(
        fixture
            .service()
            .project_init(
                &actor(),
                &kr_protocol::project::ProjectInitParams {
                    destination: destination(fixture.environment_id(), fixture.work(), "named"),
                    label: "named".to_owned(),
                    initial_branch: kr_protocol::scalars::Nullable(Some(carrying.to_owned())),
                },
                None,
            )
            .expect_err("a branch name with a colon in it is refused")
            .to_string(),
    );
    // A revision, through a workspace creation.
    let project = fixture
        .service()
        .project_adopt(
            &actor(),
            &ProjectAdoptParams {
                destination: destination(fixture.environment_id(), fixture.work(), "refusals"),
                label: "refusals".to_owned(),
                flow: AdoptionFlow::ExistingCheckout,
            },
            Some(&action("project.adopt", 91)),
        )
        .expect("it is adopted")
        .project
        .project_repository_id;
    refusals.push(
        fixture
            .service()
            .workspace_create(
                &actor(),
                &kr_protocol::project::WorkspaceCreateParams {
                    project_repository_id: project,
                    label: "refused".to_owned(),
                    kind: WorkspaceKind::SharedExisting,
                    isolation: kr_protocol::scalars::Nullable(None),
                    policy: include_everything(),
                    base_revision: kr_protocol::scalars::Nullable(Some(carrying.to_owned())),
                    base_change_set_id: kr_protocol::scalars::Nullable(None),
                    destination: kr_protocol::scalars::Nullable(None),
                    preview_only: true,
                },
                None,
            )
            .expect_err("a revision this repository does not hold is refused")
            .to_string(),
    );
    // A destination's parent, which is not absolute.
    refusals.push(
        fixture
            .service()
            .project_init(
                &actor(),
                &kr_protocol::project::ProjectInitParams {
                    destination: kr_protocol::project::DestinationRequest {
                        environment_id: fixture.environment_id(),
                        parent: kr_protocol::project::DestinationParent::Host {
                            path: carrying.to_owned(),
                        },
                        name: "x".to_owned(),
                    },
                    label: "relative".to_owned(),
                    initial_branch: kr_protocol::scalars::Nullable(None),
                },
                None,
            )
            .expect_err("a parent that is not an absolute path is refused")
            .to_string(),
    );
    for refusal in &refusals {
        assert!(
            !refusal.contains("REFUSALSECRET"),
            "no refusal repeats what it refused: {refusal}"
        );
        assert!(
            refusal.contains("does-not-repeat"),
            "and each says what it took out: {refusal}"
        );
    }
    let _ = path;
}

/// An environment for a profile a test prepares outside a host tree.
fn an_environment() -> kr_protocol::ids::EnvironmentId {
    kr_protocol::ids::EnvironmentId::new(kr_protocol::scalars::Uuid::from_bytes(
        *uuid::Uuid::new_v4().as_bytes(),
    ))
}

#[test]
fn preparing_the_profile_repeats_no_part_of_a_path_it_was_given() {
    // The profile is prepared inside a directory this host is told to use, and a refusal names the
    // file it is refusing. A Rust caller gets the refusal itself rather than the wire's copy of
    // it, so the rule has to reach that message too.
    let directory = tempfile::TempDir::new().expect("a directory on the internal disk");
    let root = directory.path().join("access_token=PROFILESECRET");
    std::fs::create_dir_all(root.join(kr_project::git::PROFILE_DIRECTORY))
        .expect("the profile directory");
    std::fs::write(
        root.join(kr_project::git::PROFILE_DIRECTORY)
            .join(kr_project::git::EMPTY_CONFIG_FILE),
        "[url \"https://token@host/\"]\n\tinsteadOf = https://host/\n",
    )
    .expect("a file the profile requires to be empty");
    let refusal = kr_project::git::RestrictedProfile::prepare(&root, an_environment())
        .expect_err("a configuration file with bytes in it is refused");
    let said = refusal.to_string();
    assert!(
        !said.contains("PROFILESECRET"),
        "the refusal repeats no part of the path it was given: {said}"
    );
    assert!(
        said.contains("must be empty for the restricted profile"),
        "and it still says what is wrong: {said}"
    );
    // The wire's copy and the caller's copy are the same words.
    let wire: kr_protocol::error::ProtocolError = refusal.into();
    assert_eq!(wire.message, said);
    assert_eq!(
        wire.code,
        kr_protocol::error::ErrorCode::StorageUnavailable,
        "and the same code"
    );
}

#[test]
fn a_git_invocation_names_an_absolute_directory_and_leaves_the_profiles_own_one_empty() {
    // A Git child starts in the empty directory this host owns rather than in whatever directory
    // this process is in, which is what keeps a subprocess away from places nobody chose for it.
    // The other half of that decision: a relative directory would name something other than what
    // the caller meant, so it is refused rather than resolved against a directory of this host's.
    let fixture = Fixture::create();
    let path = ordinary_repository(fixture.work(), "absolute");
    let profile = fixture.service().profile();
    let arguments: [&OsStr; 2] = [OsStr::new("rev-parse"), OsStr::new("--show-toplevel")];

    // A read and a write are refused alike, and the type has no way to leave the directory out:
    // `GitRequest` takes one, so an invocation cannot quietly run in the directory the child starts
    // in. `git init` is the one that would have left something there.
    let relative = std::path::Path::new(".");
    let creation: [&OsStr; 1] = [OsStr::new("init")];
    for request in [
        GitRequest::read(relative, &arguments),
        GitRequest::write(relative, &creation),
    ] {
        let refusal = profile
            .run(&request)
            .expect_err("a relative directory is refused");
        assert_eq!(
            refusal.code(),
            kr_protocol::error::ErrorCode::InvalidArgument
        );
        assert!(
            refusal.to_string().contains("absolute directory"),
            "and says why: {refusal}"
        );
    }
    // The profile's own root is under the same rule, for the same reason.
    let root_refusal = kr_project::git::RestrictedProfile::prepare(relative, an_environment())
        .expect_err("a relative profile root is refused");
    assert_eq!(
        root_refusal.code(),
        kr_protocol::error::ErrorCode::StorageUnavailable
    );
    assert!(
        root_refusal.to_string().contains("absolute directory"),
        "and says why: {root_refusal}"
    );
    assert_eq!(
        support::names_in(profile.home_directory()),
        Vec::<String>::new(),
        "a refusal leaves the directory every Git child starts in empty"
    );

    // The same invocation against the repository's own absolute path runs, and nothing lands in
    // the directory the child started in.
    let reported = profile
        .run_checked(&GitRequest::read(&path, &arguments))
        .expect("an absolute directory runs");
    assert_eq!(
        std::fs::canonicalize(reported.trim()).expect("the reported tree"),
        std::fs::canonicalize(&path).expect("the repository"),
    );
    let home = profile.home_directory();
    assert_eq!(
        support::names_in(home),
        Vec::<String>::new(),
        "the directory every Git child starts in is still empty: {}",
        home.display()
    );
}

#[cfg(unix)]
#[test]
fn a_name_this_test_cannot_see_through_is_not_an_empty_directory() {
    // Reading a directory follows a link, so a link whose target is gone answers "not found" and a
    // listing built on that reports an empty directory although the name is there. The sentinel
    // directory is exactly where that matters: a planted helper that ran and could not write its
    // marker would otherwise pass for a helper that never ran.
    let directory = tempfile::TempDir::new().expect("a directory on the internal disk");
    assert!(
        support::names_in_if_any(&directory.path().join("nothing-at-all")).is_empty(),
        "a name with nothing at it holds nothing"
    );
    let dangling = directory.path().join("sentinels");
    std::os::unix::fs::symlink(directory.path().join("gone"), &dangling)
        .expect("a link whose target is not there");
    let refused = std::panic::catch_unwind(|| support::names_in_if_any(&dangling));
    assert!(
        refused.is_err(),
        "a name that is not a directory is not an empty directory"
    );
}

#[test]
fn a_marker_that_could_not_record_is_not_a_helper_that_never_ran() {
    // The restricted-profile assertions all say "no sentinel appeared". That is evidence only while
    // a helper which ran would have left one, and the marker exits zero whatever becomes of its
    // write, because a helper that failed the command would hide itself behind an ordinary error.
    // So the fixture proves the recorder where it plants it, and this is that proof failing: a name
    // the marker cannot write into is refused at planting rather than reported later as a
    // repository whose helpers never ran. A file at the directory's name is the condition, because
    // it stops a write whatever the process's own privileges are.
    let directory = tempfile::TempDir::new().expect("a directory on the internal disk");
    let sentinels = directory.path().join("sentinels");
    std::fs::write(&sentinels, "not a directory\n").expect("a file where the directory would be");
    let planted = std::panic::catch_unwind(|| {
        support::plant_marker(directory.path(), "unrecordable", &sentinels)
    });
    assert!(
        planted.is_err(),
        "a marker that cannot record its own run is refused where it is planted"
    );
}

#[test]
fn a_planted_marker_records_under_the_environment_git_gives_it() {
    // The other half of the same evidence. A Git child runs with `PATH` set to `/usr/bin` and Git's
    // own helper directory and nothing else, and on this platform `mkdir` is in `/bin`: a marker
    // that had to create its own sentinel directory could not, and would leave no trace of having
    // run. So the directory is there before anything runs, and the marker records into it with a
    // shell redirection, which needs no program at all. This asserts that under an environment with
    // *nothing* in it, which is barer than any Git child gets.
    let directory = tempfile::TempDir::new().expect("a directory on the internal disk");
    let sentinels = directory.path().join("sentinels");
    let marker = support::plant_marker(directory.path(), "recording", &sentinels);
    support::empty_the_sentinels(&sentinels);

    let status = std::process::Command::new(&marker)
        .arg("escaped-helper")
        .env_clear()
        .stdin(std::process::Stdio::null())
        .status()
        .expect("the planted marker runs");
    assert!(status.success(), "the marker exits zero as it is meant to");
    assert_eq!(
        support::names_in(&sentinels),
        vec!["escaped-helper".to_owned()],
        "a helper that ran leaves its name behind, whatever its environment held"
    );
}

/// KR-REQ-14.27, the part about the expected-old-value update: a reference holding another value
/// does not move, a deletion or a creation written as an update is refused before Git runs, the
/// expected old value moves it in one step, and the working tree is not written.
#[test]
fn reference_update_with_expected_old_value_performs_compare_and_swap_bounded_to_git_dir() {
    let fixture = Fixture::create();
    let path = ordinary_repository(fixture.work(), "cas");
    let profile = fixture.service().profile();
    let repository = OpenedRepository::open(profile, fixture.environment_id(), &path)
        .expect("the repository opens");
    let (head_first, _) = repository.head(profile).expect("first head");
    let oid_first = head_first.expect("commit exists");

    write(&path, "extra.txt", "second commit\n");
    git_raw(&path, ["add", "extra.txt"]);
    git_raw(&path, ["commit", "-m", "second"]);

    let (head_second, _) = repository.head(profile).expect("second head");
    let oid_second = head_second.expect("second commit exists");
    assert_ne!(oid_first, oid_second);

    // A reference holding something else does not move: the comparison is what makes it a
    // compare-and-swap rather than an assignment.
    let failure = repository.update_ref(
        profile,
        "refs/heads/main",
        &oid_first,
        "0123456789abcdef0123456789abcdef01234567",
        false,
    );
    assert!(
        failure.is_err(),
        "an old value that differs does not move it"
    );
    let (unmoved, _) = repository.head(profile).expect("the head reads");
    assert_eq!(unmoved.as_deref(), Some(oid_second.as_str()));

    // A deletion written as an update of the right shape is refused before Git runs, and the
    // reference still holds what it held. Git removes a reference whose new value is the null
    // object, so this is the one vector the argument count alone would have admitted.
    let deletion = repository.update_ref(
        profile,
        "refs/heads/main",
        "0000000000000000000000000000000000000000",
        &oid_second,
        false,
    );
    assert!(
        deletion
            .expect_err("the null object as the new value is refused")
            .to_string()
            .contains("deletes or creates a reference"),
        "a deletion is refused for what it is"
    );
    let (kept, _) = repository.head(profile).expect("the head reads");
    assert_eq!(
        kept.as_deref(),
        Some(oid_second.as_str()),
        "the reference is still there"
    );
    // And a creation: the null object as the expected old value asserts the reference does not
    // exist, which is not a compare-and-swap on one that does.
    assert!(
        repository
            .update_ref(
                profile,
                "refs/heads/main",
                &oid_first,
                "0000000000000000000000000000000000000000",
                false,
            )
            .expect_err("the null object as the expected old value is refused")
            .to_string()
            .contains("deletes or creates a reference")
    );

    // The expected old value the reference holds moves it, in one step.
    repository
        .update_ref(profile, "refs/heads/main", &oid_first, &oid_second, false)
        .expect("the compare-and-swap holds");
    let (head_after, _) = repository.head(profile).expect("head after the update");
    assert_eq!(head_after.as_deref(), Some(oid_first.as_str()));

    // The working tree is not written by it: the update is bounded to the Git common directory,
    // and a reference update does not atomically update a dirty working tree.
    assert!(path.join("extra.txt").exists());
}

/// KR-REQ-14.27: the compare-and-swap names an *object*, so each value has to be a full object
/// name in the format this repository writes.
///
/// A name of the other format's length is a revision here rather than an object, and Git resolves
/// a revision: a branch or a tag whose own name is sixty-four hexadecimal characters would decide
/// what the update moved, or what it was compared against, while the caller believed it had named
/// an object. Both positions are refused before Git runs, and the reference does not move.
#[test]
fn a_reference_update_names_an_object_in_the_repositorys_own_format() {
    let fixture = Fixture::create();
    let path = ordinary_repository(fixture.work(), "format");
    let profile = fixture.service().profile();
    let repository = OpenedRepository::open(profile, fixture.environment_id(), &path)
        .expect("the repository opens");
    assert_eq!(
        repository
            .object_format(profile)
            .expect("the repository says how it names its objects"),
        kr_project::git::ObjectFormat::Sha1,
        "a repository created without an object format names its objects in the shorter one"
    );
    let (head, _) = repository.head(profile).expect("the head reads");
    let held = head.expect("commit exists");

    // A name of the longer format, in each position. The argument check accepts both lengths
    // because an argument vector carries no repository; this one does carry it.
    let long = "a".repeat(64);
    for (new_oid, old_oid, position) in [
        (long.as_str(), held.as_str(), "the new value"),
        (held.as_str(), long.as_str(), "the expected old value"),
    ] {
        let refusal = repository
            .update_ref(profile, "refs/heads/main", new_oid, old_oid, false)
            .expect_err("a name of the other format's length is not an object here");
        let said = refusal.to_string();
        assert!(
            said.contains("a full object name in this repository is 40"),
            "the refusal says what a full name is here, and said {said}"
        );
        assert!(
            said.contains(position),
            "the refusal names the position it refused, and said {said}"
        );
    }
    let (unmoved, _) = repository.head(profile).expect("the head reads");
    assert_eq!(
        unmoved.as_deref(),
        Some(held.as_str()),
        "nothing moved the reference"
    );
}

/// KR-REQ-14.27 and KR-REQ-14.05: the format that decides how long a full object name is comes
/// from the repository the update **writes to**.
///
/// A working tree names its repository through an indirection it holds itself: a linked worktree's
/// `.git` is a file saying where the repository is. Rewriting that file makes neither the working
/// tree nor the Git directory this record opened a different object, so an answer read from the
/// working tree could describe one repository while the update moved a reference in another. Both
/// the format and the update are asked of the Git common directory, under the identity this record
/// holds for it.
#[cfg(unix)]
#[test]
fn a_reference_updates_object_format_is_read_from_the_repository_it_writes_to() {
    let fixture = Fixture::create();
    let repository_path = ordinary_repository(fixture.work(), "common");
    // A second repository whose objects are named in the longer format. Nothing of this branch's
    // work reaches it; it exists so the indirection below can name something with another answer.
    let other = fixture.work().join("other");
    std::fs::create_dir_all(&other).expect("a directory for the other repository");
    support::git_raw(
        &other,
        ["init", "--object-format=sha256", "--initial-branch=main"],
    );

    // A linked worktree: its own `.git` is a file rather than a directory.
    let linked = fixture.work().join("linked");
    support::git_raw(
        &repository_path,
        [
            std::ffi::OsStr::new("worktree"),
            std::ffi::OsStr::new("add"),
            std::ffi::OsStr::new("--detach"),
            linked.as_os_str(),
        ],
    );
    let profile = fixture.service().profile();
    // Two records of the same worktree. The first answers before the indirection is rewritten, as
    // a control that the worktree names a repository of the shorter format. The second is asked
    // for the first time after it, because a record keeps the answer it read and a record that
    // had read it earlier would pass whatever the update read it from.
    let before = OpenedRepository::open(profile, fixture.environment_id(), &linked)
        .expect("the linked worktree opens");
    let repository = OpenedRepository::open(profile, fixture.environment_id(), &linked)
        .expect("the linked worktree opens again");
    assert_eq!(
        before
            .object_format(profile)
            .expect("the repository says how it names its objects"),
        kr_project::git::ObjectFormat::Sha1
    );

    // The indirection now names the other repository. What this record holds is the first
    // repository's Git directory, and that is what a reference update writes in.
    std::fs::write(
        linked.join(".git"),
        format!("gitdir: {}\n", other.join(".git").display()),
    )
    .expect("the indirection is rewritten");
    assert_eq!(
        repository
            .object_format(profile)
            .expect("the repository still says how it names its objects"),
        kr_project::git::ObjectFormat::Sha1,
        "the answer comes from the repository this record holds, not from the working tree's \
         own indirection"
    );

    // And the object names are held to that answer: a name of the longer format is refused, so
    // nothing resolves it as a revision in the repository the update writes in.
    let long = "a".repeat(64);
    let refusal = repository
        .update_ref(profile, "refs/heads/main", &long, &long, false)
        .expect_err("a name of the other format's length is not an object here");
    assert!(
        refusal
            .to_string()
            .contains("a full object name in this repository is 40"),
        "the refusal says what a full name is here, and said {refusal}"
    );
}

/// KR-REQ-14.27: a reference update whose caller already has the repository's object format runs
/// one Git invocation, so the interval between a caller's last check and the update is the start
/// of that one invocation and not a second read of the format.
#[cfg(unix)]
#[test]
fn a_reference_update_after_the_format_is_known_runs_one_git_invocation() {
    use std::sync::{Arc, Mutex};

    let mut fixture = Fixture::create();
    let path = ordinary_repository(fixture.work(), "one-run");
    let invocations: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&invocations);
    fixture.interpose(kr_project::git::Interposition::new(Arc::new(
        move |described: &str, _working: &std::path::Path, _temporary: &std::path::Path| {
            recorded
                .lock()
                .expect("the record of invocations")
                .push(described.to_owned());
        },
    )));
    let profile = fixture.service().profile();
    let repository = OpenedRepository::open(profile, fixture.environment_id(), &path)
        .expect("the repository opens");
    let (head_first, _) = repository.head(profile).expect("first head");
    let oid_first = head_first.expect("commit exists");
    write(&path, "extra.txt", "second commit\n");
    git_raw(&path, ["add", "extra.txt"]);
    git_raw(&path, ["commit", "-m", "second"]);
    let (head_second, _) = repository.head(profile).expect("second head");
    let oid_second = head_second.expect("second commit exists");

    repository
        .object_format(profile)
        .expect("the repository says how it names its objects");
    let known = invocations.lock().expect("the record").len();
    repository
        .update_ref(profile, "refs/heads/main", &oid_first, &oid_second, false)
        .expect("the compare-and-swap holds");
    let after: Vec<String> = invocations.lock().expect("the record")[known..].to_vec();
    assert_eq!(after.len(), 1, "the update is one invocation: {after:?}");
    assert!(
        after[0].contains("update-ref"),
        "and it is the update: {after:?}"
    );
}

/// Git's own helper directory is named by the directory it resolves to.
///
/// A packaging that installs Git in a versioned directory and reaches it through a link has Git
/// report its helper directory through that link. The macOS boundary names the helper directory in
/// its sandbox profile, and the sandbox judges an execution by the path it resolves to, so a
/// directory named through a link names no program Git starts from it: every helper would be
/// refused. This builds that shape out of the installed Git, a copy of its binary beside a link to
/// its own helper directory, and then clones a repository from a path on this machine, which starts
/// Git's upload-pack helper through the connection shell.
///
/// A Git that computes its helper directory from where it was started reports it through the link;
/// one whose helper directory was fixed when it was built reports that instead, and then this shows
/// that resolving the directory changes nothing for it.
#[cfg(unix)]
#[test]
fn a_helper_directory_reached_through_a_link_is_named_as_the_directory_it_resolves_to() {
    let installed = kr_project::git::GitProgram::discover().expect("installed Git");
    let root = tempfile::TempDir::new().expect("a directory on the internal disk");
    let prefix = root.path().join("prefix");
    std::fs::create_dir_all(prefix.join("bin")).expect("a directory for the binary");
    std::fs::create_dir_all(prefix.join("libexec")).expect("a directory for the link");
    // A copy of the installed Git, placed by a process of its own, so that no child another test
    // starts holds it open for writing when it is started.
    let copy = prefix.join("bin").join("git");
    kr_ipc::testing::place_program(installed.executable(), &copy);
    std::os::unix::fs::symlink(
        installed.exec_path(),
        prefix.join("libexec").join("git-core"),
    )
    .expect("a link to Git's own helper directory");
    let asked = std::process::Command::new(&copy)
        .arg("--exec-path")
        .env_clear()
        .output()
        .expect("the copy runs");
    let reported = std::path::PathBuf::from(String::from_utf8_lossy(&asked.stdout).trim());
    let through_a_link =
        reported != std::fs::canonicalize(&reported).expect("the reported directory resolves");
    println!(
        "the copy reports its helper directory as {}, {}",
        reported.display(),
        if through_a_link {
            "through a link"
        } else {
            "with no link in it"
        }
    );
    // On macOS, where the sandbox judges an execution by its resolved path, the shape is required
    // rather than hoped for: the system's Git names its helper directory from where it was
    // started, and a Git from a packaging with a linked prefix reports that prefix. A Git that did
    // neither would leave this test proving nothing, so it fails instead.
    #[cfg(target_os = "macos")]
    assert!(
        through_a_link,
        "the copy reports its helper directory through the link, which is the shape this test is \
         about: it reported {}",
        reported.display()
    );

    let git = kr_project::git::GitProgram::at(&copy).expect("the copy resolves");
    let state = root.path().join("state");
    std::fs::create_dir(&state).expect("a directory for the profile");
    let profile =
        kr_project::git::RestrictedProfile::prepare_with(&state, an_environment(), git.clone())
            .expect("the profile is prepared around the copy");
    let source = ordinary_repository(root.path(), "source");
    let staging = root.path().join("staging");
    std::fs::create_dir(&staging).expect("a directory to clone into");
    let arguments: [&OsStr; 7] = [
        OsStr::new("clone"),
        OsStr::new("--template="),
        OsStr::new("--no-checkout"),
        OsStr::new("--no-hardlinks"),
        OsStr::new("--"),
        source.as_os_str(),
        OsStr::new("tree"),
    ];
    let cloned = profile
        .run(
            &GitRequest::write(&staging, &arguments)
                .with_ceiling(&staging)
                .reading(&[source.as_path()])
                .with_transport(kr_project::git::RemoteAccess::local()),
        )
        .expect("the clone starts");
    assert!(
        cloned.success,
        "a clone starts Git's upload-pack helper from its helper directory, and the boundary lets \
         it run: it exited {:?} and said {}",
        cloned.status, cloned.stderr
    );
    assert!(
        staging.join("tree").join(".git").is_dir(),
        "and the clone is there"
    );
    assert_eq!(
        git.exec_path(),
        std::fs::canonicalize(git.exec_path()).expect("the helper directory resolves"),
        "the helper directory is named with no link left in it"
    );
}
