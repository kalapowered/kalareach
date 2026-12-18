//! Cases of the list's record: its version rule, its last folders and the size of its file.
//!
//! Each case holds a control that stands without the last folder (what the list did before, or what
//! its decoder says itself) and the claim beside it.

use super::*;

/// A list of the current version with one offered entry that holds a last folder.
fn list_with_a_last_folder(path: &str) -> List {
    let mut held = entry(1, 0, State::Offered);
    held.last_folder = Some(saved(path, VOLUME_A, 9));
    held.offered_at_ms = Some(1_000_000);
    list_of(Some(boot(1)), vec![held])
}

#[test]
fn a_list_of_version_one_reads_with_no_last_folder_and_the_start_writes_version_two_at_once() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000_000));
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join(RESTORE_FILE);
    let id = serde_json::to_string(&session(1)).expect("an identity");
    // The bytes of version 1 as that release wrote them: no member for a last folder.
    let version_one = format!(
        r#"{{"version":1,"boot":null,"next_order":1,"entries":[{{"session_id":{id},"order":0,"folder":{{"path":"/work","volume":null,"file_id":null}},"closed_at_ms":null,"state":"offered","offered_at_ms":5}}]}}"#
    );

    let parsed = List::parse(version_one.as_bytes()).expect("version 1 is read");
    assert_eq!(
        parsed.version,
        record::OLDEST_VERSION,
        "control: the bytes are of version 1"
    );
    assert!(
        parsed
            .entries
            .iter()
            .all(|entry| entry.last_folder.is_none()),
        "control: version 1 had no last folder, and the absent member reads as none"
    );

    kr_ipc::paths::write_owner_only_file(&path, version_one.as_bytes()).expect("write");
    let store = RecordingStore::open();
    let restore = Restore::open(path, seams_on(&store, &probe, &clock));
    written(&restore);
    assert_eq!(restore.notice(), None, "a list of version 1 is no refusal");
    assert_eq!(entries(&restore).len(), 1, "the entry of version 1 is kept");
    assert_eq!(
        store.started(),
        1,
        "the start wrote the migrated list at once, with nothing else changed"
    );
    let lists = store.lists();
    assert_eq!(
        lists[0].version,
        record::VERSION,
        "the file that was written is version 2"
    );
    assert_eq!(
        lists[0].entries,
        entries(&restore),
        "and holds the entries as they were read"
    );
    drop(restore);
    assert_eq!(
        store.started(),
        1,
        "nothing wrote the list again: the one write is the migration"
    );
}

#[test]
fn a_list_of_version_two_round_trips_its_last_folders_and_leaves_none_out_of_the_file() {
    let mut list = list_with_a_last_folder("/work/src");
    let bytes = list.encode().expect("encodes");
    let read = List::parse(&bytes).expect("a list this host wrote");
    assert_eq!(read, list, "the list reads back as it was, last folder too");
    assert_eq!(read.version, record::VERSION);
    assert!(
        String::from_utf8(bytes)
            .expect("text")
            .contains("last_folder"),
        "the member is in the file where an entry holds a last folder"
    );

    list.entries[0].last_folder = None;
    let plain = String::from_utf8(list.encode().expect("encodes")).expect("text");
    assert!(
        !plain.contains("last_folder"),
        "an entry with none has no member in the file: {plain}"
    );
}

#[test]
fn a_last_folder_this_host_would_not_keep_is_refused_as_unusable_and_never_as_newer() {
    let long = format!("/{}", "a".repeat(record::MAX_PATH_BYTES));
    let forms = [
        ("a relative path", "work".to_owned()),
        ("a control byte", "/work\u{7}".to_owned()),
        ("a path over the limit", long),
    ];
    let good = list_with_a_last_folder("/work/src");
    assert!(
        List::parse(&serde_json::to_vec(&good).expect("json")).is_ok(),
        "control: the list with a good last folder is read"
    );
    for (what, bad) in forms {
        let mut as_last = list_with_a_last_folder("/work/src");
        as_last.entries[0].last_folder = Some(saved(&bad, VOLUME_A, 9));
        let refused = List::parse(&serde_json::to_vec(&as_last).expect("json"))
            .expect_err("a last folder that is not kept");
        assert!(
            !refused.newer,
            "{what}: a last folder is refused as unusable, not as newer"
        );

        let mut as_start = list_with_a_last_folder("/work/src");
        as_start.entries[0].last_folder = None;
        as_start.entries[0].folder = Some(saved(&bad, VOLUME_A, 9));
        let refused = List::parse(&serde_json::to_vec(&as_start).expect("json"))
            .expect_err("a start folder that is not kept");
        assert!(
            !refused.newer,
            "{what}: control: the start folder is refused the same way"
        );
    }

    let mut value = serde_json::to_value(&good).expect("a value");
    value["version"] = serde_json::json!(record::OLDEST_VERSION);
    let refused = List::parse(value.to_string().as_bytes())
        .expect_err("a last folder in a list of version 1");
    assert!(
        !refused.newer,
        "a list of version 1 that holds a last folder is damaged, not newer"
    );
}

#[test]
fn a_higher_version_and_an_unknown_member_at_this_version_are_newer_and_the_rest_is_replaced() {
    let plain = list_of(Some(boot(1)), vec![entry(1, 0, State::Offered)]);
    let with = |version: u64, edit: &dyn Fn(&mut serde_json::Value)| {
        let mut value = serde_json::to_value(&plain).expect("a value");
        value["version"] = serde_json::json!(version);
        edit(&mut value);
        value.to_string().into_bytes()
    };
    let nothing: &dyn Fn(&mut serde_json::Value) = &|_| {};
    let top: &dyn Fn(&mut serde_json::Value) = &|value| value["attempts"] = serde_json::json!(3);
    let in_entry: &dyn Fn(&mut serde_json::Value) =
        &|value| value["entries"][0]["attempts"] = serde_json::json!(3);
    let wrong_kind: &dyn Fn(&mut serde_json::Value) =
        &|value| value["entries"][0]["order"] = serde_json::json!("not a number");
    let current = u64::from(record::VERSION);
    let oldest = u64::from(record::OLDEST_VERSION);

    assert!(
        List::parse(&with(current, nothing)).is_ok(),
        "control: the current version is read"
    );
    assert!(
        List::parse(&with(oldest, nothing)).is_ok(),
        "control: the version before is read"
    );

    let cases: [(&str, Vec<u8>, bool); 11] = [
        ("a higher version", with(current + 1, nothing), true),
        (
            "a higher version with a member of the wrong kind",
            with(current + 1, wrong_kind),
            true,
        ),
        ("an unknown member at the top", with(current, top), true),
        (
            "an unknown member in an entry",
            with(current, in_entry),
            true,
        ),
        (
            "a member of the wrong kind at this version",
            with(current, wrong_kind),
            false,
        ),
        ("version 0", with(0, nothing), false),
        (
            "an unknown member at the top of version 1",
            with(oldest, top),
            false,
        ),
        (
            "an unknown member in an entry of version 1",
            with(oldest, in_entry),
            false,
        ),
        (
            "a member of the wrong kind in version 1",
            with(oldest, wrong_kind),
            false,
        ),
        (
            "bytes with no version",
            br#"{"entries":[]}"#.to_vec(),
            false,
        ),
        ("bytes that are no list", b"not a list".to_vec(), false),
    ];
    for (what, bytes, newer) in cases {
        let refused = List::parse(&bytes).expect_err(what);
        assert_eq!(refused.newer, newer, "{what}: is it newer");
    }
}

#[test]
fn a_file_of_a_lower_version_and_a_damaged_file_of_version_one_are_replaced_by_the_first_write() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000_000));
    let plain = list_of(Some(boot(1)), vec![entry(1, 0, State::Offered)]);
    let version_zero = {
        let mut value = serde_json::to_value(&plain).expect("a value");
        value["version"] = serde_json::json!(0);
        value
    };
    let damaged_version_one = {
        let mut value = serde_json::to_value(&plain).expect("a value");
        value["version"] = serde_json::json!(record::OLDEST_VERSION);
        value["entries"][0]["attempts"] = serde_json::json!(3);
        value
    };

    for (what, value) in [
        ("version 0", version_zero),
        ("a damaged file of version 1", damaged_version_one),
    ] {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join(RESTORE_FILE);
        kr_ipc::paths::write_owner_only_file(&path, value.to_string().as_bytes()).expect("write");
        let store = RecordingStore::open();
        let restore = Restore::open(path, seams_on(&store, &probe, &clock));
        let said = restore.notice().expect("the refusal is said");
        assert!(
            said.contains("not used") && !said.contains("newer release"),
            "{what}: the file is not kept as newer: {said}"
        );
        assert!(
            entries(&restore).is_empty(),
            "{what}: nothing is taken from it"
        );
        restore.created(session(5), Some("/work"));
        settled(&restore);
        written(&restore);
        assert!(
            store.started() >= 1,
            "{what}: the first write replaces the file"
        );
        assert!(
            store
                .lists()
                .iter()
                .all(|list| list.version == record::VERSION),
            "{what}: and writes the current version"
        );
    }
}

#[test]
fn a_planted_string_in_a_member_of_the_wrong_kind_is_in_no_refusal_and_no_notice() {
    const PLANTED: &str = "PLANTED-private-folder-name";
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000_000));
    let plain = list_of(Some(boot(1)), vec![entry(1, 0, State::Offered)]);
    let wrong_kind = {
        let mut value = serde_json::to_value(&plain).expect("a value");
        value["entries"][0]["order"] = serde_json::json!(PLANTED);
        value.to_string().into_bytes()
    };
    let unknown_name = {
        let mut value = serde_json::to_value(&plain).expect("a value");
        value["entries"][0][PLANTED] = serde_json::json!(1);
        value.to_string().into_bytes()
    };
    for (what, bytes) in [
        ("a string where a number belongs", wrong_kind),
        ("a member with the planted name", unknown_name),
    ] {
        let decoder = serde_json::from_slice::<List>(&bytes)
            .expect_err("the decoder refuses")
            .to_string();
        assert!(
            decoder.contains(PLANTED),
            "{what}: control: the decoder's own text quotes the file: {decoder}"
        );
        let refused = List::parse(&bytes).expect_err("the list refuses");
        assert!(
            !refused.reason.contains(PLANTED),
            "{what}: the refusal's words are fixed: {}",
            refused.reason
        );

        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join(RESTORE_FILE);
        kr_ipc::paths::write_owner_only_file(&path, &bytes).expect("write");
        let restore = Restore::open(path, seams(&probe, &clock));
        let notice = restore.notice().expect("the refusal is said");
        assert!(
            !notice.contains(PLANTED),
            "{what}: the notice is in fixed words: {notice}"
        );
    }
}

#[test]
fn a_list_of_worst_case_paths_is_written_within_the_literal_limit_and_memory_keeps_every_last_folder()
 {
    assert_eq!(
        FILE_LIMIT, 4_457_472,
        "the limit of version 1 stands, as a literal number"
    );
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000_000));
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join(RESTORE_FILE);
    let store = RecordingStore::open();
    let restore = Restore::open(path, seams_on(&store, &probe, &clock));

    // The worst path: every byte after the first is a quote, which the file escapes.
    let worst = |length: usize| format!("/{}", "\"".repeat(length - 1));
    let count = u32::try_from(MAX_ENTRIES).expect("a small count");
    {
        let mut inner = restore.shared.lock();
        inner.list.entries = (0..count)
            .map(|number| {
                let last_length = 3_000 + usize::try_from(number % 7).expect("small") * 150;
                Entry {
                    session_id: session_numbered(number),
                    order: u64::from(number),
                    folder: Some(saved(&worst(record::MAX_PATH_BYTES), VOLUME_A, 1)),
                    last_folder: Some(saved(&worst(last_length), VOLUME_A, 2)),
                    closed_at_ms: None,
                    state: State::Listed,
                    offered_at_ms: None,
                }
            })
            .collect();
        inner.list.next_order = u64::from(count);
        let whole = serde_json::to_vec(&inner.list).expect("json");
        assert!(
            whole.len() as u64 > FILE_LIMIT,
            "control: the list with every last folder in it is over the limit"
        );
        restore.shared.snapshot(&mut inner);
    }
    written(&restore);

    let bytes = store
        .seen
        .lock()
        .expect("the store")
        .ended
        .last()
        .cloned()
        .expect("one write ended");
    assert!(
        bytes.len() as u64 <= FILE_LIMIT,
        "the file is within the limit: {} bytes",
        bytes.len()
    );
    let in_file = List::parse(&bytes).expect("a list this host wrote");
    assert_eq!(in_file.entries.len(), MAX_ENTRIES, "every entry is written");
    assert!(
        entries(&restore)
            .iter()
            .all(|entry| entry.last_folder.is_some()),
        "memory keeps every last folder"
    );

    let kept: Vec<usize> = in_file
        .entries
        .iter()
        .filter_map(|entry| entry.last_folder.as_ref().map(|folder| folder.path.len()))
        .collect();
    let left_out: Vec<usize> = in_file
        .entries
        .iter()
        .zip(entries(&restore))
        .filter(|(written, _)| written.last_folder.is_none())
        .filter_map(|(_, held)| held.last_folder.map(|folder| folder.path.len()))
        .collect();
    assert!(
        !kept.is_empty() && !left_out.is_empty(),
        "some last folders fit and some do not: {} kept, {} left out",
        kept.len(),
        left_out.len()
    );
    let longest_kept = kept.iter().max().expect("one is kept");
    let shortest_left_out = left_out.iter().min().expect("one is left out");
    assert!(
        longest_kept <= shortest_left_out,
        "the longest paths go first: kept up to {longest_kept}, left out from {shortest_left_out}"
    );
    // The shortest folder that was left out would take twice its length less its first byte, which
    // the file escapes, and the file has no room for it.
    assert!(
        bytes.len() as u64 + (2 * *shortest_left_out as u64 - 2) > FILE_LIMIT,
        "only as many as it takes are left out"
    );
}

#[test]
fn a_mark_clears_the_last_folder_and_leaves_the_rest_of_the_entry() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000_000));
    for (mark, state) in [
        (Mark::Restored, State::Restored),
        (Mark::Dismissed, State::Dismissed),
    ] {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join(RESTORE_FILE);
        let list = list_with_a_last_folder("/work/src");
        kr_ipc::paths::write_owner_only_file(&path, &list.encode().expect("encodes"))
            .expect("write");
        let restore = Restore::open(path, seams(&probe, &clock));
        assert_eq!(
            entries(&restore)[0].last_folder,
            Some(saved("/work/src", VOLUME_A, 9)),
            "control: the offered entry holds its last folder before the mark"
        );

        assert!(
            restore.mark(session(1), mark),
            "{mark:?}: the entry is marked"
        );
        let marked = entries(&restore);
        assert_eq!(
            marked[0].last_folder, None,
            "{mark:?}: the last folder is cleared"
        );
        assert_eq!(marked[0].state, state);
        assert_eq!(
            marked[0].folder,
            Some(saved("/work", VOLUME_A, 7)),
            "{mark:?}: the start folder stays"
        );
    }
}
