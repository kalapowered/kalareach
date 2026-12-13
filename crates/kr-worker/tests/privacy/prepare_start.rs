use super::*;

fn before_launch() -> (kr_ipc::testing::TempHost, Session, std::path::PathBuf) {
    let temp = kr_ipc::testing::TempHost::create();
    let id = SessionId::new(kr_ipc::new_uuid());
    let path = temp.environment().journal_database(id);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("journal directory");
    let session = Session::open(marker_config(&temp, id)).expect("fresh session");
    (temp, session, path)
}

fn refused(session: &mut Session) -> bool {
    if session.launch().is_ok() {
        session.end_launched_shell(std::time::Duration::from_secs(10));
        return false;
    }
    assert!(session.root_identity().is_none());
    assert!(!session.terminal_was_used());
    assert!(session.closure().is_none());
    true
}

#[test]
fn direct_launch_refuses_every_preloaded_terminal_stream() {
    for bytes in [
        b"keep".as_slice(),
        b"\xe2\x82",
        b"\x1b[",
        b"\x1b]8;;hidden",
        b"\x1bPincomplete",
    ] {
        let (temp, mut session, path) = before_launch();
        session.ingest_output(bytes).expect("preload");
        let cursor = session.output_cursor();
        assert_eq!(cursor, bytes.len() as u64);
        assert!(refused(&mut session), "started with a preloaded stream");
        assert_eq!(session.output_cursor(), cursor);
        assert!(!temp.root().join("second-shell").exists());
        assert!(
            kr_worker::journal::Journal::open_read_only(path)
                .unwrap()
                .read_closure(session.id())
                .unwrap()
                .is_none()
        );
    }
}

#[test]
fn a_broker_ledger_that_cannot_open_prevents_the_root() {
    let (temp, mut session, path) = before_launch();
    rusqlite::Connection::open(path)
        .unwrap()
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS broker_schema(version INTEGER NOT NULL);
         DELETE FROM broker_schema; INSERT INTO broker_schema VALUES(9999);",
        )
        .unwrap();
    assert!(refused(&mut session), "started without a broker ledger");
    assert!(!temp.root().join("second-shell").exists());
}

#[test]
fn a_question_ledger_that_cannot_open_prevents_the_root() {
    let (temp, mut session, path) = before_launch();
    rusqlite::Connection::open(path)
        .unwrap()
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS question_schema(version INTEGER NOT NULL);
         DELETE FROM question_schema; INSERT INTO question_schema VALUES(9999);",
        )
        .unwrap();
    assert!(refused(&mut session), "started without a question ledger");
    assert!(!temp.root().join("second-shell").exists());
}

#[test]
fn losing_the_privacy_row_before_launch_prevents_the_root() {
    let (temp, mut session, path) = before_launch();
    damage_privacy(&path);
    assert!(refused(&mut session), "started without a privacy record");
    assert!(!temp.root().join("second-shell").exists());
}

#[cfg(unix)]
#[test]
fn losing_the_journal_before_launch_creates_no_replacement() {
    let (temp, mut session, path) = before_launch();
    std::fs::rename(&path, path.with_extension("old")).expect("move the journal");
    assert!(refused(&mut session), "started after the journal moved");
    assert!(!path.exists());
    assert!(!temp.root().join("second-shell").exists());
}

#[cfg(unix)]
#[test]
fn a_missing_exclusively_created_journal_is_not_recreated_by_sqlite() {
    let temp = kr_ipc::testing::TempHost::create();
    let id = SessionId::new(kr_ipc::new_uuid());
    let path = temp.environment().journal_database(id);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let opened = Session::open_with_initial_journal(marker_config(&temp, id), |path| {
        std::fs::remove_file(path).expect("remove the new empty file");
    });
    assert!(opened.is_err(), "SQLite created a second journal");
    assert!(!path.exists());
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_service_takes_the_open_ledgers_without_opening_their_paths_again() {
    use kr_ipc::verify::WorkerIdentity;
    use kr_worker::service::{ServiceBinding, WorkerService};
    use std::sync::Arc;

    let (temp, mut session, path) = before_launch();
    let id = session.id();
    session.launch().expect("start");
    let runtime = Arc::new(
        kr_worker::runtime::SessionRuntime::start(
            session,
            Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("runtime"),
    );
    let _closing = kr_worker::testing::ClosedOnDrop::of(&runtime);
    {
        let db = rusqlite::Connection::open_with_flags(
            &path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .expect("session database");
        let schemas: i64 = db.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN ('question_schema','broker_schema')",
            [],|row| row.get(0)).expect("ledgers");
        assert_eq!(schemas, 2, "the shell ran before both ledgers were ready");
    }
    std::fs::rename(&path, path.with_extension("original")).expect("move the journal");
    let boot = kr_ipc::identity::boot_identity().expect("boot");
    let identity = Arc::new(
        WorkerIdentity::generate(
            id,
            SessionEpoch::V1,
            boot.clone(),
            kr_ipc::identity::current_process_start_identity().expect("this process"),
            kr_protocol::hello::PROTOCOL_VERSION,
        )
        .expect("worker identity"),
    );
    let endpoint = temp
        .environment()
        .worker_endpoint(DisplayNumber::new(1))
        .expect("worker endpoint");
    let service = WorkerService::new(
        Arc::clone(&runtime),
        Arc::clone(&identity),
        endpoint,
        ServiceBinding {
            environment_id: temp.environment_id(),
            boot_identity: boot,
            controller_public_key: *identity.public_key(),
            controller_generation: kr_protocol::ids::ControllerGeneration::new(1),
            build_id: kr_worker::build_id(),
            journal_path: Some(path.clone()),
        },
    );
    let service = service.expect("the service reopened its ledgers");
    assert!(
        service.attention_reader_for_tests().is_some(),
        "the reader was lost in transfer"
    );
    assert!(!path.exists(), "the service created a different database");
    std::fs::rename(path.with_extension("original"), &path).expect("restore the journal");
    end(&runtime).await;
}

#[test]
fn an_unreadable_attention_schema_prevents_the_root() {
    let (temp, mut session, path) = before_launch();
    rusqlite::Connection::open(&path)
        .expect("writer")
        .execute_batch("UPDATE schema_version SET version=9999;")
        .expect("future schema");
    assert!(
        refused(&mut session),
        "the shell started before its reader checked the schema"
    );
    assert!(!temp.root().join("second-shell").exists());
    assert_eq!(
        kr_worker::journal::Journal::recorded_schema_version(&path).expect("schema"),
        9999
    );
}
