//! The description process with the real weights, where this host has them: the daemon's driver
//! starts `kr-describe-inference`, which checks the file against the profile, loads it, answers a
//! job under the grammar and its deadline, and stops a job it is told to cancel.
//!
//! The weights are the selected profile's, read from the cache `scripts/bench-descriptions.sh`
//! fills, and never written. A host without them says so and runs nothing.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use kr_describe::budget::{Budgets, GIB};
use kr_describe::context::{ContextBinding, ContextBuilder, ContextRevision, ContextSignal};
use kr_describe::environment::{EnvironmentKind, ExecutionEnvironment, build_target};
use kr_describe::metadata::RepositoryFacts;
use kr_describe::output::DESCRIPTION_GRAMMAR;
use kr_describe::profile::ModelProfile;
use kr_describe::profile::catalogue::{Catalogue, MetGates};
use kr_describe::queue::Priority;
use kr_describe::resource::{
    HostConditions, PauseReason, PowerSource, ResourceSettings, ResourceState, ThermalState,
};
use kr_describe::service::{DescriptionService, HostPlacement, Outcome, ProcessEnd};
use kr_describe::store::DescriptionStore;
use kr_describe::supervise::{Driver, Launch, Report, SAMPLE_MS};
use kr_describe::time::Reading;
use kr_describe::wire::{
    Answer, AssetFile, JobEnd, JobLimits, LoadEnd, Request, VerifyResult, WIRE_VERSION, frame_of,
    read_message,
};
use kr_protocol::ids::{EnvironmentId, SessionEpoch, SessionId};
use kr_protocol::scalars::{U64, Uuid};

mod support;

fn session(seed: u8) -> SessionId {
    SessionId::new(Uuid::from_bytes([seed; 16]))
}

/// A host with room for the model, so the policy admits it and the test is about the process.
fn roomy() -> HostConditions {
    HostConditions::measured(
        64 * GIB,
        48 * GIB,
        PowerSource::Mains,
        ThermalState::Nominal,
    )
}

/// Opens a session with a repository and an intent, settled into a queued job.
fn queue(service: &mut DescriptionService, session_id: SessionId, intent: &str) {
    service.session_opened(session_id, SessionEpoch::V1, ContextBinding::new("tests"));
    let start = Reading::new(0, 0);
    service.observe(
        &session_id,
        ContextSignal::WorkingDirectory {
            directory: "kalareach".to_owned(),
            repository: Some(RepositoryFacts {
                name: "kalareach".to_owned(),
                branch: Some("main".to_owned()),
            }),
        },
        start,
    );
    service.observe(
        &session_id,
        ContextSignal::TaskIntent(intent.to_owned()),
        start,
    );
    assert!(
        service
            .settle(&session_id, Priority::Foreground, start.after_ms(2_000))
            .is_some()
    );
}

/// The executable and the real weights, placed in a directory of the test's own on the internal
/// disk as the daemon places them: `<models>/<profile>/<revision>/<file>`.
struct Placed {
    _directory: tempfile::TempDir,
    program: PathBuf,
    models: PathBuf,
    runtime: PathBuf,
    profile: ModelProfile,
}

impl Placed {
    /// Places the process and the weights, or says that `test` did not run and returns nothing.
    fn real_weights(test: &str) -> Option<Self> {
        let support::Weights { path: cached, .. } = support::weights(test)?;
        Some(Self::with_weights(|placed| {
            #[cfg(unix)]
            std::os::unix::fs::symlink(&cached, placed).expect("the weights");
            #[cfg(not(unix))]
            std::fs::hard_link(&cached, placed).expect("the weights");
        }))
    }

    /// Places the process with a file at the weights' path that is not the profile's, small enough
    /// to need no weights on this host.
    fn wrong_weights() -> Self {
        Self::with_weights(|placed| {
            std::fs::write(placed, b"not the weights the profile records").expect("a file");
        })
    }

    /// Places the process and the model directory, and has `put` make the file at the weights'
    /// path.
    fn with_weights(put: impl FnOnce(&Path)) -> Self {
        let catalogue = Catalogue::builtin().expect("this build's profiles");
        let profile = catalogue.default_profile().clone();
        let weights = profile
            .assets()
            .iter()
            .find(|asset| asset.role == "weights")
            .expect("the profile names its weights")
            .clone();
        let directory = tempfile::tempdir().expect("a directory on the internal disk");
        let program = directory.path().join(format!(
            "kr-describe-inference{}",
            std::env::consts::EXE_SUFFIX
        ));
        // Started once and let end, so the operating system's check of a new executable is paid
        // before the test times anything.
        kr_ipc::testing::place_and_start_once(
            Path::new(env!("CARGO_BIN_EXE_kr-describe-inference")),
            &program,
            &["--version"],
        );
        let models = directory.path().join("models");
        let placed = models
            .join(profile.profile_id())
            .join(profile.revision().get().to_string());
        std::fs::create_dir_all(&placed).expect("the model directory");
        put(&placed.join(&weights.file_name));
        let runtime = directory.path().join("runtime");
        std::fs::create_dir_all(&runtime).expect("the runtime directory");
        Self {
            _directory: directory,
            program,
            models,
            runtime,
            profile,
        }
    }
}

/// The real model loads, describes a session inside its deadline or ends the job at it, and stops
/// a job it is told to cancel; the process is never ended to do any of it, except by the daemon
/// for a job that ran past its deadline on a host too slow to reach a token boundary inside it.
///
/// Whether the host is that slow is read from the daemon's own account of the first job: a first
/// job the daemon did not have to end for its deadline shows a host that reaches token boundaries,
/// and then a cancellation that ends past the deadline is a fault of the cancellation and fails.
/// Where the daemon ended the process for both jobs, the case says it did not run.
///
/// It does not show a description published: a job that ends at its deadline passes it. On a busy
/// Mac, where the description process runs in the background class, the first job can end at its
/// deadline.
#[test]
fn the_description_process_runs_the_real_model() {
    let Some(placed) = Placed::real_weights("the_description_process_runs_the_real_model") else {
        return;
    };
    let catalogue = Catalogue::builtin().expect("this build's profiles");
    let service = DescriptionService::new(
        HostPlacement {
            environment: ExecutionEnvironment::new(
                EnvironmentId::new(Uuid::from_bytes([0x81; 16])),
                EnvironmentKind::Native,
            ),
            data_access: None,
            target: build_target().to_owned(),
            processor: kr_describe::processor::Features::running(),
        },
        catalogue,
        MetGates::default(),
        ResourceSettings::default(),
        DescriptionStore::in_memory().expect("a store"),
    );
    let mut driver = Driver::new(
        service,
        Launch {
            program: placed.program.clone(),
            arguments: vec!["--runtime-dir".into(), placed.runtime.clone().into()],
            working_directory: placed.runtime.clone(),
            environment: Vec::new(),
            models: placed.models.clone(),
            system_memory_limit: false,
        },
        "kr-describe-tests/0".to_owned(),
    );
    let started = Instant::now();
    let now = || {
        let elapsed = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let wall = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(0));
        Reading::new(2_000 + elapsed, wall)
    };

    queue(driver.service_mut(), session(1), "check the pairing flow");
    let began = Instant::now();
    let reports = run_until(
        &mut driver,
        &now,
        "the first job",
        Duration::from_secs(400),
        |reports, _| a_job_ended(reports),
    );
    eprintln!(
        "the real model's first job, ended after {:?} on a host with {:?} processors: {reports:?}",
        began.elapsed(),
        std::thread::available_parallelism()
    );
    assert!(
        !the_process_ended(&reports),
        "the process was ended: {reports:?}"
    );
    assert!(
        reports
            .iter()
            .any(|report| matches!(report, Report::Outcome(Outcome::Loaded { .. }))),
        "{reports:?}"
    );
    assert!(
        reports.iter().any(|report| matches!(
            report,
            Report::Outcome(Outcome::Published { .. } | Outcome::DeadlineExceeded { .. })
        )),
        "the job is described, or ended at its deadline: {reports:?}"
    );

    // Whether this host reaches a token boundary inside the daemon's deadline, which the first job
    // shows: the daemon ended the process for it, so no answer of the process's was possible.
    let first_ended_past_its_deadline = ended_past_a_deadline(&reports) > 0;

    // A job told to cancel while the model reads its prompt or decodes stops, and the process
    // answers the cancellation itself rather than being ended for it.
    queue(driver.service_mut(), session(2), "fix the release workflow");
    run_until(
        &mut driver,
        &now,
        "the second job is sent",
        Duration::from_secs(60),
        |_, driver| driver.service().in_flight() == 1,
    );
    std::thread::sleep(Duration::from_millis(500));
    driver.service().handles().running.cancel(&session(2));
    let asked = Instant::now();
    let reports = run_until(
        &mut driver,
        &now,
        "the cancellation",
        Duration::from_secs(60),
        |reports, _| a_job_ended(reports),
    );
    eprintln!(
        "the real model answered its cancellation in {:?}: {reports:?}",
        asked.elapsed()
    );
    if first_ended_past_its_deadline && ended_past_a_deadline(&reports) > 0 {
        // The daemon ended the process for the first job's deadline, and now for this one's: this
        // host reached no token boundary inside the deadline and its grace in either, so no
        // answer to a cancellation was possible. The process's answer to a cancellation is shown
        // by the case that speaks to it over its own pipes, whose job has no deadline to meet.
        // A host that reaches boundaries, and ends a cancelled job for its deadline, fails above.
        support::did_not_run(
            "the_description_process_runs_the_real_model",
            "the daemon ended the process for the deadline of both jobs, so the cancellation could not be answered",
        );
        return;
    }
    assert!(
        !the_process_ended(&reports),
        "the process was ended: {reports:?}"
    );
    assert!(
        reports.contains(&Report::Outcome(Outcome::Cancelled {
            session_id: session(2)
        })),
        "{reports:?}"
    );
}

/// The daemon's description service and driver over the real description process: the shipped
/// profile, the default settings and the process placed beside the weights.
///
/// The daemon's host differs from this in three ways, and none of them is on the sampler's path on
/// macOS or Linux. It builds the service with `DescriptionService::sharing`, with a gate on
/// publication, it keeps its store on disk and it turns the system memory limit on. The limit is
/// off here because on Windows it puts the process in a job object that refuses the process memory
/// past the ceiling, and the case is about the daemon's own reading of the process and not about
/// the system refusing it memory. On macOS and Linux the setting has no effect.
fn real_model_driver(placed: &Placed) -> Driver {
    let service = DescriptionService::new(
        HostPlacement {
            environment: ExecutionEnvironment::new(
                EnvironmentId::new(Uuid::from_bytes([0x81; 16])),
                EnvironmentKind::Native,
            ),
            data_access: None,
            target: build_target().to_owned(),
            processor: kr_describe::processor::Features::running(),
        },
        Catalogue::builtin().expect("this build's profiles"),
        MetGates::default(),
        ResourceSettings::default(),
        DescriptionStore::in_memory().expect("a store"),
    );
    Driver::new(
        service,
        Launch {
            program: placed.program.clone(),
            arguments: vec!["--runtime-dir".into(), placed.runtime.clone().into()],
            working_directory: placed.runtime.clone(),
            environment: Vec::new(),
            models: placed.models.clone(),
            system_memory_limit: false,
        },
        "kr-describe-tests/0".to_owned(),
    )
}

/// One reading period of the daemon's sampler. A reading is due a period after the last one, so the
/// reading that follows a change of the ceiling is due at most a period after the change.
const SAMPLER_PERIOD: Duration = Duration::from_millis(SAMPLE_MS);

/// How long the sampler case waits between two turns of the driver. A reading that falls due just
/// after a turn is taken at the next one.
const BETWEEN_TURNS: Duration = Duration::from_millis(100);

/// What is added to the period and the wait between turns to make the case's give-up, for the turn
/// that takes the reading and for a host that is busy: the case's thread shares the processors with
/// the model's four threads and with whatever else runs there. The end of the process is decided by
/// the driver's schedule and not by this time, which is a margin and not a figure of the product.
const BUSY_HOST_MARGIN: Duration = Duration::from_secs(3);

/// How long the sampler case waits for the process's resident set to stand above a figure. The job
/// holds the process no longer than its deadline and the grace after it, and the wait ends sooner
/// when the job leaves the process.
const RESIDENT_WAIT: Duration = Duration::from_secs(60);

/// The resident set of a process, read from outside it with the call the daemon's sampler makes.
fn resident_set(pid: u32) -> Option<u64> {
    let pid = sysinfo::Pid::from_u32(pid);
    let mut system = sysinfo::System::new();
    system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
    system.process(pid).map(sysinfo::Process::memory)
}

/// Waits until the process's resident set is over `bytes`, which is a fact about the process and
/// not a length of time. A machine under memory pressure takes back the file pages of a process
/// that it can read again, the resident set falls with them, and a reading that finds the set under
/// the ceiling rightly leaves the process; so the case reads the set before the turn that takes the
/// reading and turns only when it is over.
fn wait_until_resident_over(pid: u32, bytes: u64) {
    let give_up = Instant::now() + RESIDENT_WAIT;
    while resident_set(pid).unwrap_or(0) <= bytes {
        assert!(
            Instant::now() < give_up,
            "the process's resident set did not stand over {bytes} bytes within {RESIDENT_WAIT:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// KR-REQ-22.10: a real description process, running the real weights, that passes an owner's
/// ceiling is ended by the daemon's sampler at its next reading, and the service reports memory
/// pressure: the job is not published and not queued again, and the process is gone.
///
/// The job is sent under section 22's ceiling of 4 GiB. While it is in the process, and the
/// process's resident set, read from outside as the sampler reads it, is above the profile's
/// itemised total, the owner's ceiling is set to that total: a ceiling that still admits the
/// profile, and that the process is over. The order is the case's point. The process checks its own
/// resident set every eight tokens against the ceiling its job carries, so a ceiling lowered before
/// the job is sent ends the job in the process, which is not the daemon's reading; and a job that
/// finishes while the lowered ceiling stands is published and pauses inference with no process
/// ended. The job must therefore still be in the process at the change and outlast one reading
/// period, and a case that sees it published, or ended by the process, shows nothing and fails.
/// The job is the largest context the product admits, in the script that costs twice the tokens of
/// the Latin one, so that a host that reads its prompt fast still has it in the process at the
/// first reading.
///
/// The driver's own schedule decides when the process is ended, and not the clock. At the change
/// the case takes the time the driver next has something to do, which with a job in the process is
/// its next reading, and checks that it is at most one period after the change. The first turn at
/// or after that time must end the process for the ceiling, and no turn before it may. The
/// wall-clock bound, a period, the wait between turns and a margin for a busy host, is only the
/// case's give-up. Before the turn that takes the reading, the case waits until the process's
/// resident set is over the lowered ceiling, so that memory the system took back from the process
/// cannot make the reading leave it.
///
/// The case shows the sampler ending the real process past an owner's ceiling that admits the job.
/// It does not show the shipped estimate to be right, and no figure of it is a reference figure.
#[test]
fn the_real_model_process_past_an_owners_ceiling_is_ended_by_the_daemons_sampler() {
    let Some(placed) = Placed::real_weights(
        "the_real_model_process_past_an_owners_ceiling_is_ended_by_the_daemons_sampler",
    ) else {
        return;
    };
    let total = placed.profile.execution().resident_estimate.total();
    assert!(
        total < Budgets::DEFAULTS.process_memory_ceiling_bytes,
        "section 22's ceiling admits the profile"
    );
    let mut driver = real_model_driver(&placed);
    assert_eq!(
        driver.service().ceiling_bytes(),
        4 * GIB,
        "the job is sent under section 22's ceiling"
    );
    let started = Instant::now();
    let now = || {
        let elapsed = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let wall = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(0));
        Reading::new(2_000 + elapsed, wall)
    };

    // The model loads and the job is sent to the process, under the ceiling that admits it.
    queue_largest(
        driver.service_mut(),
        session(1),
        kr_describe_model::fixtures::ARABIC,
    );
    let mut reports = run_until(
        &mut driver,
        &now,
        "the job is in the process",
        Duration::from_secs(400),
        |reports, driver| {
            reports
                .iter()
                .any(|report| matches!(report, Report::Outcome(Outcome::Loaded { .. })))
                && driver.service().in_flight() == 1
        },
    );
    assert!(
        !a_job_ended(&reports),
        "the job is in the process: {reports:?}"
    );

    // While the job is in the process, its resident set is read until it is above the total.
    let give_up = Instant::now() + RESIDENT_WAIT;
    let mut resident = 0;
    loop {
        let Some(pid) = driver.pid() else {
            panic!("the process is gone before its resident set passed the total: {reports:?}");
        };
        resident = resident.max(resident_set(pid).unwrap_or(0));
        if resident > total || driver.service().in_flight() != 1 || Instant::now() >= give_up {
            break;
        }
        reports.extend(driver.turn(&roomy(), now()).expect("a turn"));
        driver.wait(BETWEEN_TURNS);
    }
    println!(
        "resident set read from outside the process: {resident} bytes; the profile's itemised total: {total} bytes"
    );
    assert!(
        resident > total,
        "the process's resident set, {resident} bytes, is not above the profile's itemised total, \
         {total} bytes, so no ceiling both admits the job and is exceeded: {reports:?}"
    );
    assert_eq!(
        driver.service().in_flight(),
        1,
        "the job is still in the process when the ceiling changes: {reports:?}"
    );
    assert!(
        !a_job_ended(&reports),
        "the job is still in the process when the ceiling changes: {reports:?}"
    );

    // The owner's ceiling is lowered to the total. The driver says when it next has something to
    // do, which with the job in the process is its next reading, and the driver is turned until the
    // first turn at or after that time, which ends the process.
    let lowered = Instant::now();
    let changed = now();
    driver.service_mut().set_owner_budgets(Some(total), None);
    assert_eq!(
        driver.service().ceiling_bytes(),
        total,
        "the owner's ceiling is in force"
    );
    let due = driver
        .due_ms()
        .expect("the driver has a reading to take while the job is in the process");
    assert!(
        due <= changed.monotonic_ms() + SAMPLE_MS,
        "the next reading is due at {due} ms, more than one period of {SAMPLE_MS} ms after the \
         change at {} ms",
        changed.monotonic_ms()
    );
    let give_up_after = SAMPLER_PERIOD + BETWEEN_TURNS + BUSY_HOST_MARGIN;
    let (ended_after, reading_turn) = loop {
        let mut at = now();
        let reading_turn = at.monotonic_ms() >= due;
        if reading_turn {
            if let Some(pid) = driver.pid() {
                wait_until_resident_over(pid, total);
            }
            at = now();
        }
        reports.extend(driver.turn(&roomy(), at).expect("a turn"));
        let after = lowered.elapsed();
        if reading_turn
            || the_process_ended(&reports)
            || driver.service().in_flight() != 1
            || after > give_up_after
        {
            break (after, reading_turn);
        }
        driver.wait(BETWEEN_TURNS);
    };
    println!(
        "owner's ceiling set to {total} bytes; the reading was due {} ms after the change; the \
         process was ended {ended_after:?} after the change (give-up {give_up_after:?})",
        due.saturating_sub(changed.monotonic_ms())
    );

    assert!(
        reading_turn,
        "the process was ended, or the job left it, in a turn before the reading was due at {due} \
         ms, or the give-up of {give_up_after:?} came first: {reports:?}"
    );
    assert!(
        reports.contains(&Report::Outcome(Outcome::ProcessEnded {
            why: ProcessEnd::MemoryCeiling
        })),
        "the first turn at or after the reading's due time of {due} ms did not end the process for \
         the ceiling: {reports:?}"
    );
    assert!(
        reports.iter().any(|report| matches!(
            report,
            Report::Outcome(Outcome::Failed { session_id, .. }) if *session_id == session(1)
        )),
        "the job ends failed: {reports:?}"
    );
    assert!(
        !reports.iter().any(|report| matches!(
            report,
            Report::Outcome(
                Outcome::Published { .. }
                    | Outcome::Cancelled { .. }
                    | Outcome::DeadlineExceeded { .. }
                    | Outcome::Requeued { .. }
            )
        )),
        "the job is not published, not cancelled, not ended at its deadline and not queued again: \
         {reports:?}"
    );
    assert_eq!(driver.pid(), None, "the process is gone");
    assert_eq!(
        driver.service().resource_state(),
        ResourceState::ResourcePaused {
            reason: PauseReason::MemoryPressure,
            unloaded: true
        },
        "the service reports memory pressure, and not a pause at admission"
    );
    assert!(
        driver
            .service()
            .store()
            .generated(&session(1))
            .expect("a read")
            .is_none(),
        "nothing was published"
    );
    assert_eq!(driver.started(), 1, "no second process was started");
}

/// Opens a session whose every field and every recent event is at the bound the product admits,
/// in the script of `base`, and settles it into a queued job.
fn queue_largest(service: &mut DescriptionService, session_id: SessionId, base: &str) {
    use kr_describe::context::{MAX_RECENT_EVENTS, SemanticEventKind};
    use kr_describe_model::fixtures::{LARGE_CURSOR, event, field_of, repository};

    service.session_opened(session_id, SessionEpoch::V1, ContextBinding::new("tests"));
    let start = Reading::new(0, 0);
    service.observe(
        &session_id,
        ContextSignal::WorkingDirectory {
            directory: field_of(base, 0),
            repository: Some(repository(&field_of(base, 7), &field_of(base, 13))),
        },
        start,
    );
    service.observe(
        &session_id,
        ContextSignal::ForegroundApplication(Some(field_of(base, 19))),
        start,
    );
    service.observe(
        &session_id,
        ContextSignal::SelectedThread(Some(field_of(base, 29))),
        start,
    );
    service.observe(
        &session_id,
        ContextSignal::TaskIntent(field_of(base, 37)),
        start,
    );
    for index in 0..MAX_RECENT_EVENTS {
        service.note_event(
            &session_id,
            event(
                LARGE_CURSOR + index as u64,
                SemanticEventKind::ApprovalRequested,
                &field_of(base, 41 + 11 * index),
            ),
            start,
        );
    }
    assert!(
        service
            .settle(&session_id, Priority::Foreground, start.after_ms(2_000))
            .is_some()
    );
}

/// KR-REQ-22.18: the largest contexts the product admits, in Latin, Arabic, Hebrew and emoji text,
/// are each sent through the daemon's service to the real process, and none of them is refused for
/// its size: the Arabic and Hebrew contexts cost twice the tokens of the Latin one, and the emoji
/// context more than the window, and each is made to fit what a job may spend on its prompt. No job
/// fails or is refused, no process is ended for a size, and no restart is counted for one, so
/// descriptions are not delayed or paused for every session on the host because one session is
/// large. A job that runs to its deadline on a host slower than the reference is the benchmark's to
/// measure and is not what this decides; the limit of that is that a restart a size causes close to
/// the daemon's grace cannot be told from a slow host here. On a busy Mac, where the description
/// process runs in the background class, a context can end at its deadline with no description
/// published, and the case passes: it then shows no description published, and the absence of a
/// restart only in the run's own output, which lists a process ended or started again.
#[test]
fn the_largest_contexts_are_sent_to_the_real_process_and_none_is_refused_for_its_size() {
    let Some(placed) = Placed::real_weights(
        "the_largest_contexts_are_sent_to_the_real_process_and_none_is_refused_for_its_size",
    ) else {
        return;
    };
    let service = DescriptionService::new(
        HostPlacement {
            environment: ExecutionEnvironment::new(
                EnvironmentId::new(Uuid::from_bytes([0x82; 16])),
                EnvironmentKind::Native,
            ),
            data_access: None,
            target: build_target().to_owned(),
            processor: kr_describe::processor::Features::running(),
        },
        Catalogue::builtin().expect("this build's profiles"),
        MetGates::default(),
        ResourceSettings::default(),
        DescriptionStore::in_memory().expect("a store"),
    );
    let mut driver = Driver::new(
        service,
        Launch {
            program: placed.program.clone(),
            arguments: vec!["--runtime-dir".into(), placed.runtime.clone().into()],
            working_directory: placed.runtime.clone(),
            environment: Vec::new(),
            models: placed.models.clone(),
            system_memory_limit: false,
        },
        "kr-describe-tests/0".to_owned(),
    );
    let started = Instant::now();
    let now = || {
        let elapsed = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let wall = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(0));
        Reading::new(2_000 + elapsed, wall)
    };

    let mut restarted = 0_u64;
    for (seed, (script, base)) in [
        ("latin", kr_describe_model::fixtures::LATIN),
        ("arabic", kr_describe_model::fixtures::ARABIC),
        ("hebrew", kr_describe_model::fixtures::HEBREW),
        ("emoji", kr_describe_model::fixtures::EMOJI),
    ]
    .into_iter()
    .enumerate()
    {
        queue_largest(driver.service_mut(), session(10 + seed as u8), base);
        let began = Instant::now();
        let reports = run_until(
            &mut driver,
            &now,
            script,
            Duration::from_secs(600),
            |reports, _| a_job_ended(reports),
        );
        eprintln!(
            "the largest {script} context, ended after {:?} on a host with {:?} processors: \
             {reports:?}",
            began.elapsed(),
            std::thread::available_parallelism()
        );
        assert!(
            reports.iter().any(|report| matches!(
                report,
                Report::Outcome(Outcome::Published { .. } | Outcome::DeadlineExceeded { .. })
            )),
            "{script}: the job is described, or ends at its deadline: {reports:?}"
        );
        assert!(
            !the_process_ended(&reports),
            "{script}: the process was ended: {reports:?}"
        );
        assert!(
            !reports.iter().any(|report| matches!(
                report,
                Report::Outcome(Outcome::Failed { .. } | Outcome::Rejected { .. })
            )),
            "{script}: a job refused for its size, or an answer refused: {reports:?}"
        );
        // A restart is counted for each process the daemon ended, and only a job past its deadline
        // on a slow host is one that a context's size does not account for.
        restarted += ended_past_a_deadline(&reports);
        assert_eq!(driver.service().inference_restarts(), restarted, "{script}");
    }
}

/// KR-REQ-22.11: the real model stops a job it is told to cancel, between chunks of its prompt or
/// tokens of its output, and the process answers that job `ended` as cancelled. A model that ran
/// the job to its end would answer `produced`: the daemon's outcome would still be a cancellation,
/// because the daemon's own token is cancelled, so only the process's answer tells the two apart.
/// Spoken to over its own pipes, as the daemon's driver speaks to it.
///
/// On macOS it also reads the kernel's priority of every thread of the real process while the job
/// runs, the threads the runtime starts to decode included when the model has begun by then, and
/// they are all in the background class (KR-REQ-22.11's background priority).
///
/// What it does not show, in two ways. The real process leaves no mark when its model begins a job,
/// so the wait before the cancellation stands for the model's entry and does not prove it: a host
/// that starts the model thread later than the wait gets the same answer from the process's own
/// check before the model begins, and the case passes without the model having looked at its
/// token. And the one cancellation lands in one phase of the job, the prompt's chunks or the
/// output's tokens, so only the check of the phase it lands in is exercised: a model that dropped
/// the check of the other phase would pass.
#[test]
fn the_real_model_stops_a_job_it_is_told_to_cancel() {
    let Some(placed) = Placed::real_weights("the_real_model_stops_a_job_it_is_told_to_cancel")
    else {
        return;
    };
    // The process begins outside the background class, so what it reads of its threads is the class
    // the product applied and not one it inherited from this test run.
    #[cfg(target_os = "macos")]
    let _outside = support::OutsideTheClass::enter();
    let mut child = Command::new(&placed.program)
        .arg("--runtime-dir")
        .arg(&placed.runtime)
        .current_dir(&placed.runtime)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("the description process starts");
    let mut input = child.stdin.take().expect("its input");
    let mut output = child.stdout.take().expect("its output");
    let (tell, answers) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        while let Ok(Some(answer)) = read_message::<Answer>(&mut output) {
            if tell.send(answer).is_err() {
                return;
            }
        }
    });
    let mut send = |request: &Request| {
        let frame = frame_of(request).expect("a request frames");
        input
            .write_all(&frame)
            .and_then(|()| input.flush())
            .expect("the request is written");
    };

    send(&Request::Hello {
        build: "kr-describe-tests/0".to_owned(),
        wire: U64::new(WIRE_VERSION),
    });
    let ready = answers.recv_timeout(Duration::from_secs(120));
    assert!(
        matches!(ready, Ok(Answer::Ready { .. })),
        "waited 120 s for ready after hello, and saw {ready:?}"
    );
    let profile = &placed.profile;
    let directory = placed
        .models
        .join(profile.profile_id())
        .join(profile.revision().get().to_string());
    send(&Request::Load {
        id: U64::new(1),
        profile_id: profile.profile_id().to_owned(),
        revision: U64::new(profile.revision().get()),
        assets: profile
            .assets()
            .iter()
            .map(|asset| AssetFile {
                file_name: asset.file_name.clone(),
                path: directory
                    .join(&asset.file_name)
                    .to_string_lossy()
                    .into_owned(),
            })
            .collect(),
        deadline_ms: U64::new(400_000),
    });
    let loaded = answers.recv_timeout(Duration::from_secs(400));
    assert!(
        matches!(&loaded, Ok(Answer::Loaded { id, .. }) if id.get() == 1),
        "{loaded:?}"
    );

    let context = ContextBuilder::new(
        EnvironmentId::new(Uuid::from_bytes([0x81; 16])),
        session(3),
        SessionEpoch::V1,
        ContextBinding::new("tests"),
        ContextRevision::new(1),
    )
    .directory("kalareach")
    .intent("check the pairing flow and the host approval screen")
    .build();
    send(&Request::Generate {
        id: U64::new(2),
        prompt: context.prompt(),
        grammar: DESCRIPTION_GRAMMAR.to_owned(),
        limits: JobLimits {
            context_tokens: U64::new(4_096),
            max_output_tokens: U64::new(128),
            prompt_tokens: U64::new(891),
            cpu_threads: U64::new(4),
        },
        // The job has no deadline of its own to meet here: the case is about the process answering
        // a cancellation, so only a process that gives no answer ends it, by the guard below.
        deadline_ms: U64::new(u64::try_from(CANCEL_HUNG.as_millis()).unwrap_or(u64::MAX)),
        ceiling_bytes: U64::new(4 * GIB),
    });
    // Stands for the model thread being inside the job, well short of the job's end: the process
    // leaves no mark of it, so nothing here shows that the model had begun.
    std::thread::sleep(Duration::from_millis(500));
    // On macOS the kernel's priority of every thread of the real process is read while the job
    // runs: the threads the runtime starts to decode are among them once the model has begun, and
    // a class held by the model thread alone leaves them at the ordinary priority.
    #[cfg(target_os = "macos")]
    {
        let priorities = kr_ipc::background::thread_priorities_of(child.id())
            .expect("the kernel lists the threads of the process");
        assert!(
            priorities
                .iter()
                .all(|priority| *priority <= kr_ipc::background::BACKGROUND_THREAD_PRIORITY),
            "a thread of the real process is outside the background class: {priorities:?}"
        );
        eprintln!(
            "the real process had {} threads, all in the background class",
            priorities.len()
        );
    }
    send(&Request::Cancel { id: U64::new(2) });
    let asked = Instant::now();
    // The control thread acknowledges the cancellation under the lock the model thread takes to
    // forget the job, and the model thread answers the job after it has forgotten it, so the
    // acknowledgement is the first frame.
    let mut acknowledged_in = None;
    let answer = loop {
        let answer = answers.recv_timeout(CANCEL_HUNG);
        if matches!(&answer, Ok(Answer::Cancelling { id }) if id.get() == 2) {
            acknowledged_in = Some(asked.elapsed());
            continue;
        }
        break answer;
    };
    eprintln!(
        "the real model acknowledged its cancellation in {acknowledged_in:?} and answered it in \
         {:?}: {answer:?}",
        asked.elapsed()
    );
    assert!(
        acknowledged_in.is_some(),
        "the control thread said it had read the cancellation"
    );
    assert!(
        matches!(
            &answer,
            Ok(Answer::Ended { id, why: JobEnd::Cancelled, .. }) if id.get() == 2
        ),
        "the model stopped the job itself: {answer:?}"
    );

    // Its input ends, and so does it.
    drop(input);
    let give_up = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.try_wait().expect("its status") {
            break status;
        }
        assert!(Instant::now() < give_up, "the process outlived its input");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(status.success(), "{status:?}");
}

/// The real process, with no weights on this host at all, says what background class and memory
/// ceiling it runs under, and refuses a file that is not the profile's as its own kind of answer:
/// a check of it comes back as a mismatch and a load of it ends as a refusal of its files, which
/// is no failure of the runtime. A check of a file that is not there is unreadable. The control is
/// the same process answering a request for a profile its catalogue does not hold, which is a
/// refusal of another kind. Spoken to over its own pipes, as the daemon's driver speaks to it.
#[test]
fn the_real_process_names_its_class_and_refuses_a_file_that_is_not_the_profiles() {
    let placed = Placed::wrong_weights();
    let mut child = Command::new(&placed.program)
        .arg("--runtime-dir")
        .arg(&placed.runtime)
        .current_dir(&placed.runtime)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("the description process starts");
    let mut input = child.stdin.take().expect("its input");
    let mut output = child.stdout.take().expect("its output");
    let (tell, answers) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        while let Ok(Some(answer)) = read_message::<Answer>(&mut output) {
            if tell.send(answer).is_err() {
                return;
            }
        }
    });
    let mut send = |request: &Request| {
        let frame = frame_of(request).expect("a request frames");
        input
            .write_all(&frame)
            .and_then(|()| input.flush())
            .expect("the request is written");
    };

    send(&Request::Hello {
        build: "kr-describe-tests/0".to_owned(),
        wire: U64::new(WIRE_VERSION),
    });
    let ready = answers.recv_timeout(Duration::from_secs(120));
    let Ok(Answer::Ready {
        background,
        ceiling,
        target,
        ..
    }) = ready
    else {
        panic!("waited 120 s for ready after hello, and saw {ready:?}");
    };
    assert_eq!(target, build_target());
    assert!(!background.mechanism.is_empty(), "{background:?}");
    assert!(!ceiling.is_empty());

    let profile = &placed.profile;
    let weights = profile
        .assets()
        .iter()
        .find(|asset| asset.role == "weights")
        .expect("the profile names its weights");
    let directory = placed
        .models
        .join(profile.profile_id())
        .join(profile.revision().get().to_string());
    let path = directory.join(&weights.file_name);

    send(&Request::Verify {
        id: U64::new(1),
        profile_id: profile.profile_id().to_owned(),
        revision: U64::new(profile.revision().get()),
        file_name: weights.file_name.clone(),
        path: path.to_string_lossy().into_owned(),
        deadline_ms: U64::new(60_000),
    });
    let checked = answers.recv_timeout(Duration::from_secs(60));
    assert!(
        matches!(
            &checked,
            Ok(Answer::Verified { id, result: VerifyResult::Mismatch, .. }) if id.get() == 1
        ),
        "a file that is not the profile's is a mismatch: {checked:?}"
    );
    send(&Request::Verify {
        id: U64::new(2),
        profile_id: profile.profile_id().to_owned(),
        revision: U64::new(profile.revision().get()),
        file_name: weights.file_name.clone(),
        path: directory.join("absent.gguf").to_string_lossy().into_owned(),
        deadline_ms: U64::new(60_000),
    });
    let absent = answers.recv_timeout(Duration::from_secs(60));
    assert!(
        matches!(
            &absent,
            Ok(Answer::Verified { id, result: VerifyResult::Unreadable, .. }) if id.get() == 2
        ),
        "a file that is not there cannot be read: {absent:?}"
    );

    let load = |id: u64, profile_id: &str| Request::Load {
        id: U64::new(id),
        profile_id: profile_id.to_owned(),
        revision: U64::new(profile.revision().get()),
        assets: profile
            .assets()
            .iter()
            .map(|asset| AssetFile {
                file_name: asset.file_name.clone(),
                path: directory
                    .join(&asset.file_name)
                    .to_string_lossy()
                    .into_owned(),
            })
            .collect(),
        deadline_ms: U64::new(60_000),
    };
    send(&load(3, profile.profile_id()));
    let loaded = answers.recv_timeout(Duration::from_secs(60));
    assert!(
        matches!(
            &loaded,
            Ok(Answer::LoadEnded { id, why: LoadEnd::Assets, .. }) if id.get() == 3
        ),
        "a load of a file that is not the profile's is refused for its files: {loaded:?}"
    );
    send(&load(4, "a-profile-this-catalogue-does-not-hold"));
    let unknown = answers.recv_timeout(Duration::from_secs(60));
    assert!(
        matches!(
            &unknown,
            Ok(Answer::LoadEnded { id, why: LoadEnd::Refused, .. }) if id.get() == 4
        ),
        "a profile it does not hold is another kind of refusal: {unknown:?}"
    );

    drop(input);
    let give_up = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.try_wait().expect("its status") {
            break status;
        }
        assert!(Instant::now() < give_up, "the process outlived its input");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(status.success(), "{status:?}");
}

/// A case that needs the weights, on a host without them, returns early and says so in its own
/// output on a line that starts `skipped:`, which the conformance report reads as a case that did
/// not run. This program is run again for one case, with an empty cache and every test's output
/// shown under its name, as the report runs it.
#[test]
fn a_case_that_needs_weights_this_host_lacks_says_so_on_a_line_of_its_own() {
    const CASE: &str = "the_real_model_stops_a_job_it_is_told_to_cancel";
    let empty_cache = tempfile::tempdir().expect("an empty cache directory");
    let ran = Command::new(std::env::current_exe().expect("this test program"))
        .args(["--exact", CASE, "--show-output", "--test-threads=1"])
        .env("KR_DESCRIBE_MODEL_CACHE", empty_cache.path())
        .env_remove("RUST_TEST_NOCAPTURE")
        .env_remove(support::REQUIRE_WEIGHTS)
        .output()
        .expect("this test program runs again");
    let shown = String::from_utf8_lossy(&ran.stdout);
    assert!(ran.status.success(), "{shown}");
    let header = format!("---- {CASE} stdout ----");
    let mut its_output = shown.lines().skip_while(|line| *line != header);
    assert!(
        its_output.next().is_some(),
        "no output shown for {CASE}:\n{shown}"
    );
    let first = its_output.next().unwrap_or_default();
    assert!(
        first.starts_with("skipped:") && first.contains(CASE),
        "the first line of {CASE}'s output is {first:?}:\n{shown}"
    );
}

/// A case that needs the weights, on a host without them where the run says they are promised,
/// fails and names the variable that promised them. This program is run again for one case, with
/// an empty cache and the variable set, as the build box's workspace step sets it.
#[test]
fn a_case_that_needs_weights_fails_where_the_run_says_they_are_there() {
    const CASE: &str = "the_real_model_stops_a_job_it_is_told_to_cancel";
    let empty_cache = tempfile::tempdir().expect("an empty cache directory");
    let ran = Command::new(std::env::current_exe().expect("this test program"))
        .args(["--exact", CASE, "--show-output", "--test-threads=1"])
        .env("KR_DESCRIBE_MODEL_CACHE", empty_cache.path())
        .env(support::REQUIRE_WEIGHTS, "1")
        .env_remove("RUST_TEST_NOCAPTURE")
        .output()
        .expect("this test program runs again");
    let shown = String::from_utf8_lossy(&ran.stdout);
    assert!(
        !ran.status.success(),
        "{CASE} passed with no weights where {} is set:\n{shown}",
        support::REQUIRE_WEIGHTS
    );
    assert!(
        shown.contains(&format!(
            "{}=1 and {CASE} could not run",
            support::REQUIRE_WEIGHTS
        )),
        "the failure names the variable and the case:\n{shown}"
    );
}

/// Turns at the real clock until `done` holds, waiting for the process between turns.
fn run_until(
    driver: &mut Driver,
    now: &dyn Fn() -> Reading,
    what: &str,
    limit: Duration,
    done: impl Fn(&[Report], &Driver) -> bool,
) -> Vec<Report> {
    let mut reports = Vec::new();
    let give_up = Instant::now() + limit;
    loop {
        reports.extend(driver.turn(&roomy(), now()).expect("a turn"));
        if done(&reports, driver) {
            return reports;
        }
        assert!(
            Instant::now() < give_up,
            "{what} did not happen: {reports:?}"
        );
        driver.wait(Duration::from_millis(100));
    }
}

/// Returns whether a job's outcome is among some reports.
fn a_job_ended(reports: &[Report]) -> bool {
    reports.iter().any(|report| {
        matches!(
            report,
            Report::Outcome(
                Outcome::Published { .. }
                    | Outcome::Rejected { .. }
                    | Outcome::Cancelled { .. }
                    | Outcome::DeadlineExceeded { .. }
                    | Outcome::Requeued { .. }
                    | Outcome::Failed { .. }
            )
        )
    })
}

/// How long the raw-pipe cancellation case waits for the answer before it takes the process for
/// hung.
///
/// The model stops between chunks of its prompt and between tokens of its output, so how long the
/// answer takes is how long one chunk takes on this host. Nothing in a requirement row bounds it,
/// and the case decides by the answer; this ends a process that never gives one.
const CANCEL_HUNG: Duration = Duration::from_secs(600);

/// Returns whether the process was ended among some reports for anything but a job running past
/// its deadline.
///
/// The daemon ends a process whose job runs past its deadline and the grace it allows for the
/// answer, and counts that as a restart of inference. That is what a host too slow for the process
/// to check its deadline inside the grace does to a job, and what the benchmark measures; these
/// cases are about a size that is refused, a cancellation that is answered and a process that
/// crashes.
fn the_process_ended(reports: &[Report]) -> bool {
    reports.iter().any(|report| {
        matches!(
            report,
            Report::Outcome(Outcome::ProcessEnded { why }) if *why != ProcessEnd::PastDeadline
        )
    })
}

/// Returns how many times the process was ended for a job running past its deadline among some
/// reports.
fn ended_past_a_deadline(reports: &[Report]) -> u64 {
    reports
        .iter()
        .filter(|report| {
            matches!(
                report,
                Report::Outcome(Outcome::ProcessEnded {
                    why: ProcessEnd::PastDeadline
                })
            )
        })
        .count() as u64
}
