use std::sync::Arc;

use kr_protocol::ids::{BrokerBindingId, SourceEventHandle};
use kr_worker::broker::observation::{ObservationLane, Source};

use super::*;

fn observe(session: &mut Session) -> Arc<ObservationLane> {
    let lane = Arc::new(ObservationLane::new());
    lane.set_writer_open_for_tests(Some(true));
    lane.session_changed(true);
    lane.set_wanted(false, true);
    session.observe_with(Arc::clone(&lane));
    lane
}

/// Capture through the same window the replay reader uses. Count each byte once.
fn observed(lane: &ObservationLane) -> (Vec<u8>, usize) {
    let binding = BrokerBindingId::new(kr_ipc::new_uuid());
    let mut bytes = Vec::new();
    for n in 0..64 {
        let taken = lane.take();
        assert!(taken.loss.is_none());
        let Some(entry) = taken.entry else {
            return (bytes, lane.window_of(binding).expect("a window").kept.len());
        };
        let Source::Terminal(span) = &entry.source else {
            panic!("only terminal output");
        };
        bytes.extend_from_slice(span);
        lane.capture(binding, &entry, || {
            SourceEventHandle::new(format!("read-{n}")).ok()
        })
        .expect("capture");
        lane.finish(&entry);
    }
    panic!("too many spans for a short line");
}

#[cfg(unix)]
const MARKER: &str = "private-read-528";

#[cfg(unix)]
async fn delayed(
    private: bool,
    follow: bool,
) -> (
    kr_ipc::testing::TempHost,
    Arc<kr_worker::runtime::SessionRuntime>,
    kr_worker::testing::ClosedOnDrop,
    Arc<ObservationLane>,
) {
    let temp = kr_ipc::testing::TempHost::create();
    let id = SessionId::new(kr_ipc::new_uuid());
    let journal = temp.environment().journal_database(id);
    std::fs::create_dir_all(journal.parent().expect("parent")).expect("directory");
    let mut config = config_at(&temp, id, journal);
    let gate = temp.root().join("print");
    let next = temp.root().join("next");
    let written = temp.root().join("written");
    let after = if follow {
        format!(
            "until [ -e {} ]; do sleep 0.05; done; printf 'public'; : > {}; ",
            kr_worker::testing::shell_quoted(&next),
            kr_worker::testing::shell_quoted(&written)
        )
    } else {
        String::new()
    };
    config.shell = kr_worker::testing::posix_script(&format!(
        "until [ -e {} ]; do sleep 0.05; done; printf '{MARKER}'; {after}read -r _",
        kr_worker::testing::shell_quoted(&gate)
    ));
    let mut session = Session::open(config).expect("open");
    let lane = observe(&mut session);
    if private {
        session
            .enable_privacy(PrivacyGeneration::new(1), &mut [])
            .expect("enable");
    }
    session.launch().expect("start");
    let runtime = Arc::new(
        kr_worker::runtime::SessionRuntime::start(
            session,
            Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("runtime"),
    );
    let closing = kr_worker::testing::ClosedOnDrop::of(&runtime);
    let (arrived, release) = runtime.pause_after_next_read();
    std::fs::write(gate, b"").expect("release the printer");
    tokio::time::timeout(FIRST_OUTPUT, arrived)
        .await
        .expect("bounded read")
        .expect("read");
    {
        let mut held = runtime.session();
        assert_eq!(held.output_cursor(), 0);
        if !private {
            held.enable_privacy(PrivacyGeneration::new(1), &mut [])
                .expect("enable");
        }
        held.disable_privacy(PrivacyGeneration::new(2))
            .expect("disable");
    }
    if follow {
        std::fs::write(next, b"").expect("allow public output");
        tokio::time::timeout(FIRST_OUTPUT, async {
            while !written.exists() {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the next read has public bytes waiting");
    }
    release.send(()).expect("release the read");
    let expected = if follow {
        format!("{MARKER}public")
    } else {
        MARKER.to_owned()
    };
    screen_shows(&runtime, &expected).await;
    runtime.wait_for_the_spool_write();
    (temp, runtime, closing, lane)
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_private_read_stays_live_and_out_of_history_after_release() {
    let (_temp, runtime, _closing, lane) = delayed(true, false).await;
    let offset = MARKER.len() as u64;
    {
        let mut session = runtime.session();
        assert_eq!(session.output_cursor(), offset);
        assert_eq!(session.engine().output_cursor(), offset);
        assert_eq!(
            session.retained_output_bytes(),
            0,
            "retained a private read"
        );
        assert!(
            session
                .history_page(0, 1024)
                .expect("page")
                .bytes
                .is_empty()
        );
        let times = session.output_time_index().expect("index");
        times.flush().expect("flush");
        assert!(!times.path().exists(), "indexed a private read");
        assert_eq!(observed(&lane), (MARKER.as_bytes().to_vec(), 0));
        session.ingest_output(b"public").expect("later output");
        session.quiesce_output();
        let page = session.history_page(offset, 1024).expect("page");
        assert_eq!(page.bytes.as_slice(), b"public");
        assert_eq!(page.from_cursor.get(), offset);
        assert_eq!(page.next_cursor.get(), offset + 6);
        times.flush().expect("flush");
        let marks = kr_worker::output_times::read(times.path(), 0, offset + 6, 8)
            .expect("read times")
            .marks;
        assert_eq!(marks.first().expect("public interval").from, offset);
        assert_eq!(marks.last().expect("public interval").to, offset + 6);
        let (bytes, kept) = observed(&lane);
        assert_eq!(bytes, b"public");
        assert!(kept > 0);
    }
    end(&runtime).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_read_before_a_whole_cycle_cannot_enter_replay() {
    let (_temp, runtime, _closing, lane) = delayed(false, false).await;
    let (bytes, kept) = observed(&lane);
    assert_eq!(bytes, MARKER.as_bytes());
    assert_eq!(kept, 0, "replayed a read from before the cycle");
    assert_eq!(runtime.session().retained_output_bytes(), 0);
    end(&runtime).await;
}

fn across_release(prefix: &[u8], suffix: &[u8]) -> usize {
    let (_temp, mut session) = session_on_disk();
    let lane = observe(&mut session);
    session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("enable");
    session.ingest_output(prefix).expect("incomplete");
    assert_eq!(session.output_cursor(), prefix.len() as u64);
    assert_eq!(session.engine().output_cursor(), 0);
    session
        .disable_privacy(PrivacyGeneration::new(2))
        .expect("release");
    session.ingest_output(suffix).expect("complete");
    session.quiesce_output();
    let raw = [prefix, suffix].concat();
    assert_eq!(session.output_cursor(), raw.len() as u64);
    assert_eq!(session.engine().output_cursor(), raw.len() as u64);
    let (bytes, kept) = observed(&lane);
    assert_eq!(bytes, raw);
    session.ingest_output(b"later").expect("public");
    session.quiesce_output();
    let (bytes, public) = observed(&lane);
    assert_eq!(bytes, b"later");
    assert!(public > 0, "public output is replayable");
    kept
}

#[test]
fn a_pending_hyperlink_keeps_the_privacy_of_its_prefix() {
    assert_eq!(
        across_release(b"\x1b]8;;https://example.invalid/private", b"\x1b\\"),
        0,
        "replayed a private hyperlink"
    );
}

#[test]
fn a_pending_scalar_keeps_the_privacy_of_its_prefix() {
    assert_eq!(
        across_release(b"\xe2\x82", b"\xac"),
        0,
        "replayed a private scalar"
    );
}

#[test]
fn a_notification_started_in_private_is_not_recorded_after_release() {
    let (_temp, mut session) = session_on_disk();
    session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("enable");
    session
        .ingest_output(b"\x1b]9;private-notice")
        .expect("start");
    session
        .disable_privacy(PrivacyGeneration::new(2))
        .expect("disable");
    session.ingest_output(b"\x07").expect("finish");
    assert_eq!(
        session
            .journal()
            .expect("journal")
            .host_events_head()
            .expect("read"),
        0,
        "saved a private notification"
    );
    session
        .ingest_output(b"\x1b]9;public-notice\x07")
        .expect("new notice");
    assert_eq!(
        session
            .journal()
            .expect("journal")
            .host_events_head()
            .expect("read"),
        1
    );
}

#[test]
fn delayed_rows_leave_the_screen_without_entering_scrollback() {
    use kr_worker::projection::{ViewportAnchor, Window};

    let (_temp, mut session) = session_on_disk();
    session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("enable");
    let read = session.output_read_mark();
    session
        .disable_privacy(PrivacyGeneration::new(2))
        .expect("disable");
    let rows = b"private row\r\n".repeat(72);
    let (_, owed) = session
        .ingest_output_deferring_the_spool(&rows, read)
        .expect("delayed read");
    assert!(owed.is_none());
    session.quiesce_output();
    let top = |session: &Session| {
        session
            .engine()
            .anchored_viewport(Window {
                anchor: ViewportAnchor::History(0),
                ..Window::live(Dimensions::new(80, 24))
            })
            .top_row
    };
    assert!(session.engine().live_top_row() > 0);
    assert_eq!(
        top(&session),
        session.engine().live_top_row(),
        "kept a private row"
    );
    session
        .ingest_output(&b"public row\r\n".repeat(72))
        .expect("public rows");
    session.quiesce_output();
    assert!(top(&session) < session.engine().live_top_row());
}

#[test]
fn a_pending_scalar_from_before_a_full_cycle_is_private_on_completion() {
    let (_temp, mut session) = session_on_disk();
    let lane = observe(&mut session);
    session.ingest_output(b"\xe2\x82").expect("start");
    session
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("enable");
    session
        .disable_privacy(PrivacyGeneration::new(2))
        .expect("disable");
    session.ingest_output(b"\xac").expect("complete");
    session.quiesce_output();
    let (live, kept) = observed(&lane);
    assert_eq!(live, b"\xe2\x82\xac");
    assert_eq!(kept, 0, "replayed an earlier partial scalar");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn consecutive_reads_on_either_side_of_release_keep_only_the_public_bytes() {
    let (_temp, runtime, _closing, _lane) = delayed(true, true).await;
    let offset = MARKER.len() as u64;
    let page = runtime.session().history_page(offset, 1024).expect("page");
    assert_eq!(
        page.bytes.as_slice(),
        b"public",
        "lost the next public read"
    );
    assert_eq!(
        page.oldest_retained_cursor.get(),
        offset,
        "retained the preceding read"
    );
    assert_eq!(runtime.session().output_cursor(), offset + 6);
    end(&runtime).await;
}
