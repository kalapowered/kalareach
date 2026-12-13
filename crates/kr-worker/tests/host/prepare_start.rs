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
