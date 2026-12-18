//! Cases of the order a restore tries folders in, and of the one sentence it says on a fallback.
//!
//! Both are pure, so no case here reads a file system. A case that goes through the checks asks the
//! stand-in probe's own answers.

use super::*;

const HOME: &str = "/home/ann";

/// An entry whose start folder is `/work` and whose last folder is `last`, where there is one.
fn with_last(last: Option<&str>) -> Entry {
    Entry {
        last_folder: last.map(|path| saved(path, VOLUME_A, 9)),
        ..entry(1, 0, State::Offered)
    }
}

fn paths(found: &[Candidate]) -> Vec<&str> {
    found.iter().map(Candidate::path).collect()
}

#[test]
fn the_candidates_are_the_last_folder_then_the_start_folder_then_the_home_folder() {
    let found = candidates(&with_last(Some("/work/src")), Some(HOME));
    assert_eq!(paths(&found), ["/work/src", "/work", HOME]);
    assert!(
        matches!(found[0], Candidate::Last(_))
            && matches!(found[1], Candidate::Start(_))
            && matches!(found[2], Candidate::Home(_)),
        "each candidate says which it is"
    );
    assert!(
        found[0].saved().is_some() && found[1].saved().is_some() && found[2].saved().is_none(),
        "the last and the start folder are saved and checked, the home folder is not"
    );
}

#[test]
fn a_version_1_entry_restores_from_its_start_folder_and_an_absent_home_leaves_two_at_most() {
    // An entry from before last folders existed has none.
    let old = with_last(None);
    assert_eq!(
        paths(&candidates(&old, Some(HOME))),
        ["/work", HOME],
        "a version 1 entry restores from its start folder, then home"
    );
    // The home folder is the caller's rule: where it names none, there is none.
    assert_eq!(paths(&candidates(&old, None)), ["/work"]);
    assert_eq!(
        paths(&candidates(&with_last(Some("/work/src")), None)),
        ["/work/src", "/work"],
        "absent home: two at most"
    );
    // Control: with a home, an entry that has a last folder has all three.
    assert_eq!(
        paths(&candidates(&with_last(Some("/work/src")), Some(HOME))).len(),
        3
    );

    // A home that the list cannot keep, and a home that an earlier candidate already is, are left out.
    assert_eq!(paths(&candidates(&old, Some("relative/home"))), ["/work"]);
    assert_eq!(
        paths(&candidates(&old, Some("/work"))),
        ["/work"],
        "the start folder that is the home folder is tried once"
    );
    // An entry with no folder at all has only the home folder.
    let none = Entry {
        folder: None,
        ..with_last(None)
    };
    assert_eq!(paths(&candidates(&none, Some(HOME))), [HOME]);
    assert!(candidates(&none, None).is_empty());
}

#[test]
fn only_the_same_starts_in_a_saved_folder_and_every_other_answer_goes_on() {
    let found = candidates(&with_last(Some("/work/src")), Some(HOME));
    let answers = |last: Answer, start: Answer| {
        move |folder: &Folder| {
            if folder.path == "/work/src" {
                last
            } else {
                start
            }
        }
    };

    // The last folder is the same: it starts there, and the start folder is not even asked.
    let mut asked = 0;
    let first = start_at(&found, |folder| {
        asked += 1;
        answers(Answer::Same, Answer::Same)(folder)
    });
    assert_eq!(first.map(Candidate::path), Some("/work/src"));
    assert_eq!(
        asked, 1,
        "no folder is asked after the one that answers 'the same'"
    );

    // Each answer that is not "the same" falls on to the start folder, and from it to home.
    for other in [
        Answer::NotThereYet,
        Answer::Gone,
        Answer::Replaced,
        Answer::CannotCheck,
    ] {
        assert_eq!(
            start_at(&found, answers(other, Answer::Same)).map(Candidate::path),
            Some("/work"),
            "{other:?} for the last folder falls on to the start folder"
        );
        assert_eq!(
            start_at(&found, answers(other, other)).map(Candidate::path),
            Some(HOME),
            "{other:?} for both falls on to the home folder"
        );
    }

    // Gone falls to the start folder, then home; with no home there is nowhere left.
    let without = candidates(&with_last(Some("/work/src")), None);
    assert_eq!(
        start_at(&without, answers(Answer::Gone, Answer::Gone)),
        None
    );
    assert_eq!(
        start_at(&without, answers(Answer::Gone, Answer::Same)).map(Candidate::path),
        Some("/work"),
        "control: the start folder that is the same still starts"
    );
}

#[test]
fn the_candidates_go_through_the_five_answer_check_of_the_list() {
    let (probe, clock) = (Arc::new(FakeProbe::default()), TestClock::at(1_000));
    probe.mount(&[VOLUME_A]);
    probe.put("/work/src", present("/work/src", 5, VOLUME_A, 8));
    probe.put("/work", present("/work", 5, VOLUME_A, 7));
    let directory = tempfile::tempdir().expect("a directory");
    let restore = Restore::open(directory.path().join(RESTORE_FILE), seams(&probe, &clock));
    let mut held = with_last(Some("/work/src"));
    // The last folder was made again since: the path holds another folder.
    let found = candidates(&held, Some(HOME));
    let asked = |folder: &Folder| wait_for_answers(&restore, folder);
    assert_eq!(
        start_at(&found, asked).map(Candidate::path),
        Some("/work"),
        "'replaced' for the last folder falls on, and the start folder is the same"
    );
    // Control: where the last folder is the one that was saved, it starts there.
    held.last_folder = Some(saved("/work/src", VOLUME_A, 8));
    let found = candidates(&held, Some(HOME));
    assert_eq!(
        start_at(&found, |folder| wait_for_answers(&restore, folder)).map(Candidate::path),
        Some("/work/src")
    );
}

/// The answer of the list's own check for one saved folder.
fn wait_for_answers(restore: &Restore, folder: &Folder) -> Answer {
    let (session_id, folder) = (session(1), folder.clone());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("a runtime");
    let answers = runtime.block_on(restore.check(
        &[Asked {
            session_id,
            folder: Some(folder),
            needs_desktop: false,
        }],
        true,
        Duration::from_secs(5),
    ));
    answers[0].1
}

#[test]
fn the_sentence_names_components_only_and_is_said_on_a_fallback_alone() {
    assert_eq!(
        sentence("/work/proj", "/work/src", Some(HOME)).as_deref(),
        Some("Started in `proj`, not `src`.")
    );
    assert_eq!(
        sentence("/work/src", "/work/src", Some(HOME)),
        None,
        "where the session started in the first place to try, there is nothing to say"
    );
    let said = sentence("/mnt/disks/a/proj", "/srv/b/src", Some(HOME)).expect("a sentence");
    assert!(
        !said.contains('/') && !said.contains("mnt") && !said.contains("srv"),
        "it names a last component and nothing above it: {said}"
    );
}

#[test]
fn the_home_folder_and_the_root_have_words_of_their_own() {
    assert_eq!(
        sentence(HOME, "/work/src", Some(HOME)).as_deref(),
        Some("Started in the home folder, not `src`."),
        "the home folder is not named by the account's name"
    );
    assert_eq!(
        sentence("/work/proj", HOME, Some(HOME)).as_deref(),
        Some("Started in `proj`, not the home folder.")
    );
    assert_eq!(
        sentence("/", "/work/src", Some(HOME)).as_deref(),
        Some("Started in the root folder, not `src`."),
        "the root has no component"
    );
    // Where there is no home folder, the account's folder is a folder like another.
    assert_eq!(
        sentence(HOME, "/work/src", None).as_deref(),
        Some("Started in `ann`, not `src`.")
    );
}

#[test]
fn equal_last_components_are_given_with_the_ones_above_them_until_they_differ() {
    assert_eq!(
        sentence("/work/a/src", "/work/b/src", Some(HOME)).as_deref(),
        Some("Started in `a/src`, not `b/src`."),
        "never 'src, not src'"
    );
    assert_eq!(
        sentence("/a/x/src", "/b/x/src", Some(HOME)).as_deref(),
        Some("Started in `a/x/src`, not `b/x/src`.")
    );
    assert_eq!(
        sentence("/src", "/work/src", Some(HOME)).as_deref(),
        Some("Started in `src`, not `work/src`."),
        "a folder with fewer components shows what it has"
    );
}

#[test]
fn a_long_name_is_cut_at_a_limit_and_a_cut_that_makes_two_names_equal_says_so() {
    let long = "x".repeat(NAME_LIMIT + 10);
    let cut = format!("{}…", "x".repeat(NAME_LIMIT));
    assert_eq!(
        sentence(&format!("/work/{long}"), "/work/src", Some(HOME)),
        Some(format!("Started in `{cut}`, not `src`."))
    );
    let exact = "y".repeat(NAME_LIMIT);
    assert_eq!(
        sentence(&format!("/work/{exact}"), "/work/src", Some(HOME)),
        Some(format!("Started in `{exact}`, not `src`.")),
        "control: a name at the limit is shown whole"
    );
    // Two names that differ only after the limit read alike at every depth.
    let (one, other) = (format!("{long}1"), format!("{long}2"));
    assert_eq!(
        sentence(&format!("/a/{one}"), &format!("/a/{other}"), Some(HOME)).as_deref(),
        Some("Started in another folder of the same name.")
    );
}
