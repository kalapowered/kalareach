use super::*;

#[derive(Debug)]
struct BlockFirstJournal {
    inner: Box<dyn WorkerSupervisor>,
    paths: kr_ipc::paths::EnvironmentPaths,
    first: Arc<std::sync::OnceLock<SessionId>>,
}

impl WorkerSupervisor for BlockFirstJournal {
    fn start(&self, launch: &WorkerLaunch) -> LaunchOutcome {
        if self.first.set(launch.session_id).is_ok() {
            std::fs::create_dir_all(self.paths.journal_database(launch.session_id))
                .expect("block the first worker's journal");
        }
        self.inner.start(launch)
    }

    fn start_service(&self, launch: &ServiceLaunch) -> LaunchOutcome {
        self.inner.start_service(launch)
    }

    fn describe(&self) -> &'static str {
        "worker with an unavailable first journal"
    }

    fn readiness(&self) -> kr_controller::supervision::Readiness {
        self.inner.readiness()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_worker_reports_a_blocked_journal_before_starting_a_shell() {
    let host = Host::create();
    let first = Arc::new(std::sync::OnceLock::new());
    let supervisor = host.temp.supervisor(Box::new(BlockFirstJournal {
        inner: host.platform_supervisor(),
        paths: host.paths(),
        first: Arc::clone(&first),
    }));
    let _controller = start_daemon(
        host.temp.root(),
        &host.paths(),
        supervisor,
        host.worker.clone(),
        None,
    )
    .await
    .expect("start daemon");
    let mut client = host.client().await;
    let error = client
        .mutate(
            Method::SessionCreate,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &create_params(host.environment_id, host.temp.root()),
        )
        .await
        .expect("create reply")
        .expect_err("no session can start");
    assert_eq!(
        error.code,
        ErrorCode::ResourceUnavailable,
        "the worker did not report the failed start"
    );
    let id = *first.get().expect("attempted launch");
    let blocked = host.paths().journal_database(id);
    assert!(blocked.is_dir());
    assert_eq!(std::fs::read_dir(blocked).unwrap().count(), 0);
    let phase: String = rusqlite::Connection::open_with_flags(
        host.paths().registry_database(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("registry")
    .query_row(
        "SELECT phase FROM reservations WHERE session_id = ?1",
        [id.get().as_bytes().as_slice()],
        |row| row.get(0),
    )
    .expect("reservation");
    assert_eq!(phase, "failed");
    let created = create(&mut client, &host).await;
    assert_ne!(created.session.session_id, id);
    close(&mut client, &host, created.session.session_id).await;
}

async fn held_create(
    host: &Host,
    name: &'static str,
    extra: Option<&'static str>,
) -> (RunningDaemon, PathBuf, tokio::task::JoinHandle<ErrorCode>) {
    let release = host.temp.root().join("release");
    let mut inner = host.platform_supervisor();
    if let Some(variable) = extra {
        inner = Box::new(WorkerWithVariable {
            name: variable,
            value: host.temp.root().join("other-journal").display().to_string(),
            inner,
        });
    }
    let supervisor = host.temp.supervisor(Box::new(WorkerWithVariable {
        name,
        value: release.display().to_string(),
        inner,
    }));
    let daemon = start_daemon(
        host.temp.root(),
        &host.paths(),
        supervisor,
        host.worker.clone(),
        None,
    )
    .await
    .expect("daemon");
    let mut client = host.client().await;
    let params = create_params(host.environment_id, host.temp.root());
    let waiting = tokio::spawn(async move {
        client
            .mutate(
                Method::SessionCreate,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(params.environment_id),
                &params,
            )
            .await
            .expect("the call reaches the daemon")
            .expect_err("the service could not bind")
            .code
    });
    (daemon, release, waiting)
}

async fn claimed_root(host: &Host) -> (SessionId, kr_protocol::identity::ProcessStartIdentity) {
    until("a claimed launch with a recorded shell", || {
        let registry =
            Registry::open(host.paths().registry_database(), host.environment_id).ok()?;
        let claimed = registry
            .reservations_in(kr_controller::registry::LaunchPhase::Claimed)
            .ok()?;
        let id = claimed.first()?.session_id;
        Some((id, recorded_by(host, id)?.root))
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_service_construction_failure_ends_the_root_before_the_worker_reports() {
    let host = Host::create();
    let (_daemon, release, waiting) = held_create(
        &host,
        "KR_TEST_HOLD_FAILURE_REPORT",
        Some("KR_TEST_OTHER_ATTENTION_JOURNAL"),
    )
    .await;
    let arrived = host.temp.root().join("release.arrived");
    until("the failure report", || arrived.exists().then_some(())).await;
    let (id, root) = claimed_root(&host).await;
    assert_eq!(
        kr_ipc::identity::process_state(&root),
        kr_ipc::identity::ProcessState::Ended,
        "the failed service left a live shell"
    );
    assert!(!host.temp.root().join("other-journal").exists());
    std::fs::write(release, b"").expect("release report");
    let code = tokio::time::timeout(LIVENESS_DEADLINE, waiting)
        .await
        .expect("bounded reply")
        .expect("create task");
    assert_eq!(code, ErrorCode::ResourceUnavailable);
    let closure = until("the failed root closure", || {
        kr_worker::journal::Journal::open_read_only(host.paths().journal_database(id))
            .ok()?
            .read_closure(id)
            .ok()
            .flatten()
    })
    .await;
    assert_eq!(
        closure.reason,
        kr_protocol::session::ClosureReason::RootLaunchFailed
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lost_ready_report_leaves_the_original_shell_for_adoption() {
    let host = Host::create();
    let (first, release, waiting) = held_create(&host, "KR_TEST_HOLD_READY", None).await;
    let (id, root) = claimed_root(&host).await;
    let endpoint = host
        .paths()
        .worker_endpoint(kr_protocol::session::DisplayNumber::new(1))
        .expect("the worker endpoint");
    tokio::time::timeout(LIVENESS_DEADLINE, async {
        loop {
            if let Ok(client) = LocalClient::connect(&endpoint, LocalClientKind::Cli, build()).await
            {
                drop(client);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("the worker serves before its ready report");
    waiting.abort();
    let _ = waiting.await;
    first.stop().await;
    std::fs::write(release, b"").expect("release the report to the absent daemon");
    let second = host.start().await;
    let mut client = host.client().await;
    let listed: SessionListResult = client
        .request(
            Method::SessionList,
            &SessionListParams {
                environment_id: Nullable::null(),
                include_closed: false,
            },
        )
        .await
        .expect("reconnected")
        .expect("list")
        .to_typed()
        .expect("summary");
    assert_eq!(
        listed.sessions.len(),
        1,
        "the worker was lost with its report"
    );
    assert_eq!(listed.sessions[0].session_id, id);
    assert_eq!(listed.sessions[0].root_process.as_ref(), Some(&root));
    assert_eq!(listed.sessions[0].state, SessionState::Live);
    close(&mut client, &host, id).await;
    second.stop().await;
}
