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
