use super::*;

async fn unavailable(host: &Host) {
    let mut link = daemon(host, ControllerConnectionRole::Attention).await;
    let barrier = &link.statements[0];
    assert!(
        barrier.raised && barrier.generation == Nullable::null(),
        "the reader named an unverified generation"
    );
    tokio::time::timeout(Duration::from_secs(10), async {
        while link.client.recv().await.is_ok() {}
    })
    .await
    .expect("a barrier without a verified journal ends the connection");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_starts_with_its_attention_reader_before_any_request() {
    let host = host().await;
    let _close = kr_worker::testing::ClosedOnDrop::of(host.service.runtime());
    let first = host
        .service
        .attention_reader_for_tests()
        .expect("no attention reader at startup");
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;
    let answer = page(&mut link, sources(0, 0, 0)).await;
    assert_eq!(answer.privacy_generation, Nullable::some(U64::ZERO));
    assert!(
        first.ptr_eq(
            &host
                .service
                .attention_reader_for_tests()
                .expect("same reader")
        )
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_test_binding_can_still_omit_the_reader_from_a_durable_session() {
    let host = host_with_reader(true, false).await;
    let _close = kr_worker::testing::ClosedOnDrop::of(host.service.runtime());
    assert!(host.journal_path.is_file());
    unavailable(&host).await;
    assert!(host.service.attention_reader_for_tests().is_none());
    assert!(host.service.runtime().session().journal_failure().is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_transient_generation_failure_keeps_the_connection_and_writer() {
    let host = host().await;
    let _close = kr_worker::testing::ClosedOnDrop::of(host.service.runtime());
    let link = daemon(&host, ControllerConnectionRole::Attention).await;
    assert_eq!(link.named(), Nullable::some(U64::ZERO));
    let first = host
        .service
        .attention_reader_for_tests()
        .expect("open reader");
    drop(link);
    let db = rusqlite::Connection::open(&host.journal_path).expect("independent writer");
    db.execute_batch("BEGIN IMMEDIATE; UPDATE privacy SET generation=7 WHERE id=1;")
        .unwrap();
    let during = daemon(&host, ControllerConnectionRole::Attention).await;
    assert_eq!(
        during.named(),
        Nullable::some(U64::ZERO),
        "a reader saw an uncommitted generation"
    );
    drop(during);
    db.execute_batch("ROLLBACK; UPDATE privacy SET enabled=2 WHERE id=1;")
        .unwrap();
    unavailable(&host).await;
    assert!(host.service.runtime().session().journal_failure().is_none());
    assert!(host.service.runtime().session().root_identity().is_some());
    db.execute_batch("UPDATE privacy SET enabled=0 WHERE id=1;")
        .unwrap();
    let mut restored = daemon(&host, ControllerConnectionRole::Attention).await;
    assert_eq!(restored.named(), Nullable::some(U64::ZERO));
    assert!(
        first.ptr_eq(&host.service.attention_reader_for_tests().expect("reader")),
        "reopened after a read failure"
    );
    let question = ask(&host, "repaired", "original journal");
    let answer = page(&mut restored, sources(0, 0, 0)).await;
    assert_eq!(
        answer.questions.records[0].question_id,
        question.question_id
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_journal_cannot_answer_from_the_page_cache() {
    let host = host().await;
    let _close = kr_worker::testing::ClosedOnDrop::of(host.service.runtime());
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;
    let _ = page(&mut link, sources(0, 0, 0)).await;
    let _ = page(&mut link, sources(0, 0, 0)).await;
    assert_eq!(host.service.attention_pages_read(), 1);
    let path = &host.journal_path;
    let away = path.with_extension("away");
    std::fs::rename(path, &away).expect("move the main file");
    link.send(&ControlFrame::AttentionSources(sources(0, 0, 0)))
        .await
        .unwrap();
    let answer = within(&mut link, Duration::from_secs(5)).await;
    assert!(
        matches!(answer, Answer::Refused(_, ErrorCode::StorageUnavailable)),
        "a missing journal served a cached page"
    );
    assert!(!path.exists());
    std::fs::rename(&away, path).expect("restore the same inode");
    let _ = page(&mut link, sources(0, 0, 0)).await;
    assert_eq!(
        host.service.attention_pages_read(),
        2,
        "a failed read kept its cached page"
    );
}

#[cfg(unix)]
async fn replace_journal(retry: bool) {
    let host = host().await;
    let _close = kr_worker::testing::ClosedOnDrop::of(host.service.runtime());
    let path = &host.journal_path;
    if retry {
        let db = rusqlite::Connection::open(path).expect("writer");
        db.execute_batch("UPDATE privacy SET enabled=2 WHERE id=1;")
            .unwrap();
        unavailable(&host).await;
        db.execute_batch("UPDATE privacy SET enabled=0 WHERE id=1;")
            .unwrap();
    }
    let foreign = path.with_extension("other");
    Journal::open(&foreign)
        .expect("other journal")
        .record_privacy(7, true, kr_ipc::now_ms())
        .expect("foreign generation");
    // Move the complete file set, keeping the original SQLite handles alive.
    let mut moved = Vec::new();
    for suffix in ["", "-wal", "-shm"] {
        let source = std::path::PathBuf::from(format!("{}{suffix}", path.display()));
        if source.exists() {
            let target = path.with_extension(format!("saved{suffix}"));
            std::fs::rename(&source, &target).expect("move journal");
            moved.push((source, target));
        }
    }
    std::fs::rename(&foreign, path).expect("replace");
    unavailable(&host).await;
    for suffix in ["-wal", "-shm"] {
        assert!(
            !std::path::Path::new(&format!("{}{suffix}", path.display())).exists(),
            "the replacement gained a sidecar"
        );
    }
    assert!(host.service.runtime().session().root_identity().is_some());
    assert!(host.service.runtime().session().journal_failure().is_none());
    std::fs::rename(path, &foreign).expect("move the unrelated file back");
    for (source, target) in moved {
        std::fs::rename(target, source).expect("restore");
    }
    let restored = daemon(&host, ControllerConnectionRole::Attention).await;
    assert_eq!(restored.named(), Nullable::some(U64::ZERO));
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_first_request_never_opens_a_replacement_journal() {
    replace_journal(false).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retry_never_opens_a_replacement_journal() {
    replace_journal(true).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_existing_link_refuses_a_symlink_even_to_the_original_journal() {
    let host = host().await;
    let _close = kr_worker::testing::ClosedOnDrop::of(host.service.runtime());
    ask(&host, "q", "original text");
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;
    let request = || texts(&[(AttentionSource::Questions, 1)]);
    let original = text(&mut link, request()).await;
    assert_eq!(original.texts[0].text.0.as_deref(), Some("original text"));
    let path = &host.journal_path;
    let away = path.with_extension("away");
    std::fs::rename(path, &away).expect("move");
    std::os::unix::fs::symlink(&away, path).expect("link");
    for frame in [
        ControlFrame::AttentionText(request()),
        ControlFrame::AttentionSources(sources(0, 0, 0)),
    ] {
        link.send(&frame).await.expect("request");
        assert!(
            matches!(
                within(&mut link, Duration::from_secs(5)).await,
                Answer::Refused(_, ErrorCode::StorageUnavailable)
            ),
            "the journal name became a link"
        );
    }
    std::fs::remove_file(path).expect("unlink");
    std::fs::rename(&away, path).expect("restore");
    let restored = text(&mut link, request()).await;
    assert_eq!(restored.texts[0].text, original.texts[0].text);
    assert!(host.service.runtime().session().journal_failure().is_none());
}
