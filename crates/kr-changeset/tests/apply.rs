//! `diff.read`, `diff.apply` and `diff.revert`: the destination classes, the preflight and the
//! five outcome classes.
//!
//! Each case names, in its own comment, the part of a requirement it shows: a diff identifies its
//! source revision and an apply checks concurrent changes; read results carry identity, base and
//! head, the tracked, untracked and binary changes and the content revisions; a preflight conflict
//! returns `DRAFT_CONFLICT` with no writes; an apply defaults to an immutable proposal, and a
//! versioned Git reference is compare-and-swap that does not update a dirty working tree; a direct
//! apply to `shared_existing` is best-effort conflict detection with recoverable versions, and its
//! limitation is shown first; permissions and line endings are preserved, with per-path progress,
//! the five outcome classes, and a crash after one file that never yields an atomic-success
//! receipt; and review completion never triggers a commit, a push or a destructive revert.
//!
//! Every case here but one needs a checkout, and this host does not run a repository tool on
//! Windows at all: its application container cannot keep a repository from being executed from, so
//! the boundary refuses rather than claiming one it does not have. The one that needs none is
//! `non_propagating_entries_are_told_apart_by_their_flags`, which classifies flag bytes and so runs
//! on every host, Windows included. The file compiles there, so the cases below that are not gated
//! to another platform are type-checked for Windows and, that one apart, state the refusal at run
//! time instead of passing in silence (that one asserts the classifier there and refuses nothing);
//! a case gated to another platform is not compiled here at all. What an apply carries across on
//! Windows is proved without a checkout in `kr-transfer`'s own authority suite.

#![cfg_attr(windows, allow(dead_code, unused_imports))]

mod support;

use std::path::Path;

use kr_changeset::apply::{self, ApplyOrder, Fault};
use kr_protocol::changeset::{
    AffectedVersion, ApplyOutcomeClass, DestinationClass, EvidenceKind, ExpectedReference,
    PathClass, PathProgressState,
};
use kr_protocol::error::ErrorCode;
use kr_protocol::scalars::Nullable;

use support::{
    Fixture, expectations, git_raw, include_everything, ordinary_repository, reference, write,
    write_bytes,
};

/// An action claim that remembers whether it was ever asked for.
#[derive(Default)]
struct RecordingClaim {
    asked: std::cell::Cell<bool>,
}

impl RecordingClaim {
    fn taken(&self) -> bool {
        self.asked.get()
    }
}

impl apply::ActionClaim for RecordingClaim {
    fn claim(&self) -> kr_changeset::Result<bool> {
        self.asked.set(true);
        Ok(true)
    }
}

/// KR-REQ-14.04 and 14.25: a read identifies its repository, its workspace, its base and its head,
/// and names every tracked, untracked and binary change with the content revision of each side.
#[cfg(not(windows))]
#[test]
fn a_diff_read_carries_identity_base_head_and_both_content_revisions() {
    let fixture = Fixture::create();
    let path = ordinary_repository(fixture.work(), "read");
    write(&path, "README.md", "changed after the commit\n");
    write(&path, "notes.txt", "the user's own\n");
    write_bytes(&path, "image.bin", &[0_u8, 1, 2, 0]);
    let workspace = fixture.workspace("read");

    let read =
        apply::read(fixture.service(), None, Some(workspace), None).expect("the read succeeds");
    assert_eq!(read.workspace_id, workspace);
    assert_eq!(read.environment_id, fixture.environment_id());
    assert!(!read.base_revision.is_empty());
    assert_eq!(read.base_revision, read.head_revision);
    assert_eq!(read.head_reference.0.as_deref(), Some("refs/heads/main"));
    assert_ne!(read.repository_identity, read.worktree_identity);

    let readme = read
        .tracked
        .iter()
        .find(|entry| entry.path == "README.md")
        .expect("the tracked change is named");
    assert_eq!(readme.class, PathClass::DirtyFile);
    assert!(
        readme.base_object_id.0.is_some(),
        "the base side's content revision"
    );
    assert_eq!(
        readme.content_digest,
        Nullable(Some(support::digest_of_file(&path, "README.md"))),
        "and the other side's"
    );
    let untracked: Vec<&str> = read
        .untracked
        .iter()
        .map(|entry| entry.path.as_str())
        .collect();
    assert!(untracked.contains(&"notes.txt"));
    assert!(untracked.contains(&"image.bin"));
    let binary = read
        .untracked
        .iter()
        .find(|entry| entry.path == "image.bin")
        .expect("the binary file is named");
    assert_eq!(binary.content, kr_protocol::project::ContentClass::Binary);
    let counted = read
        .counts
        .iter()
        .find(|count| count.class == PathClass::UntrackedFile)
        .expect("the untracked class is counted");
    assert_eq!(counted.binary.get(), 1);

    // A read of a captured version names the version it is of.
    let record = fixture.capture(workspace, &include_everything());
    let read = apply::read(fixture.service(), None, None, Some(reference(&record)))
        .expect("a version is readable");
    assert_eq!(read.source_version, Nullable(Some(reference(&record))));
    assert_eq!(read.base_revision, record.base_revision);
}

/// KR-REQ-14.26: a preflight conflict is `DRAFT_CONFLICT` and writes nothing, to the destination
/// or to this host's own journal.
///
/// KR-REQ-14.04, the part about an apply checking concurrent changes: a destination file that
/// somebody else wrote after the request was composed is the conflict the preflight refuses on.
///
/// KR-REQ-14.29, the part about results that tell a preflight conflict from every other outcome: a
/// refused preflight is reported by its error, the draft-conflict variant under the wire code
/// `DRAFT_CONFLICT`, and not by a result, because the apply records nothing and so has no result to
/// carry an outcome. The command line treats the class the protocol calls `preflight_conflict` as
/// the same `DRAFT_CONFLICT`; no code path turns the error into that class.
#[cfg(not(windows))]
#[test]
fn a_preflight_conflict_returns_draft_conflict_and_writes_nothing() {
    let fixture = Fixture::create();
    let path = ordinary_repository(fixture.work(), "conflict");
    write(&path, "README.md", "the version this change is against\n");
    let workspace = fixture.workspace("conflict");
    let record = fixture.capture(workspace, &include_everything());
    let affected = expectations(&path, &["README.md"]);
    // Somebody else writes the destination after the request was composed.
    write(&path, "README.md", "somebody else got here first\n");

    let limitations = apply::limitations(DestinationClass::SharedExisting);
    let order = support::apply_order(
        reference(&record),
        DestinationClass::SharedExisting,
        workspace,
        &affected,
        &limitations,
    );
    let action = order.action_id;
    // Nothing durable is written for a refused preflight, and the claim on the action is part of
    // that: it is taken only once the preflight has passed, so a host that stops here leaves
    // nothing behind for the next attempt to trip over.
    let claim = RecordingClaim::default();
    let order = ApplyOrder {
        claim: Some(&claim),
        ..order
    };
    let failure = apply::apply(fixture.service(), &order).expect_err("the preflight refuses");
    assert_eq!(failure.code(), ErrorCode::DraftConflict);
    assert!(
        matches!(&failure, kr_changeset::ChangeSetError::DraftConflict { .. })
            && failure.code().as_str() == "DRAFT_CONFLICT",
        "a refused preflight is the draft-conflict error, under its wire code: {failure}"
    );
    assert!(
        !claim.taken(),
        "a refused preflight never asks for the action's claim"
    );
    assert!(
        failure.to_string().contains("nothing was written"),
        "the refusal says so: {failure}"
    );
    // The destination is exactly as the other writer left it.
    assert_eq!(
        support::read_bytes(&path, "README.md"),
        b"somebody else got here first\n"
    );
    // And this host recorded no apply at all.
    assert!(
        apply::read_apply(fixture.service(), action).is_err(),
        "a preflight conflict leaves no apply record"
    );
    // A preflight that finds the destination as expected has no outcome class, because nothing
    // ran, and it carries the limitations the caller is about to choose under.
    let affected = expectations(&path, &["README.md"]);
    let order = ApplyOrder {
        affected: &affected,
        preflight_only: true,
        ..support::apply_order(
            reference(&record),
            DestinationClass::SharedExisting,
            workspace,
            &affected,
            &limitations,
        )
    };
    let clean = apply::apply(fixture.service(), &order).expect("the preflight passes");
    assert_eq!(clean.outcome, Nullable(None));
    assert_eq!(clean.limitations.len(), 3);
}

/// KR-REQ-14.26: a preflight conflict writes nothing to this host's own journal, and that includes
/// the project service's record of the workspace. Opening the workspace's repository to look at it
/// does not renumber what the record carries; a capture, which writes, does.
#[cfg(unix)]
#[test]
fn a_preflight_conflict_leaves_the_project_services_record_of_the_workspace_as_it_was() {
    use std::os::unix::fs::MetadataExt as _;

    let fixture = Fixture::create();
    let path = ordinary_repository(fixture.work(), "recorded");
    write(&path, "README.md", "the version this change is against\n");
    let workspace = fixture.workspace("recorded");
    let record = fixture.capture(workspace, &include_everything());
    let affected = expectations(&path, &["README.md"]);
    write(&path, "README.md", "somebody else got here first\n");

    // The record names the tree under another device number, as a filesystem that is attached
    // again under a new one leaves it: the same tree, which a use of the record then renumbers.
    let journal = fixture.project_journal();
    let device_of_tree = || -> i64 {
        journal
            .query_row("SELECT tree_device FROM workspaces", [], |row| row.get(0))
            .expect("the workspace's record reads")
    };
    let now = i64::try_from(std::fs::metadata(&path).expect("the tree is there").dev())
        .expect("a device number");
    assert_eq!(device_of_tree(), now, "the record starts as the tree is");
    journal
        .execute_batch(
            "UPDATE workspaces SET tree_device = tree_device + 1;
             UPDATE projects SET work_tree_device = work_tree_device + 1,
                                 git_dir_device = git_dir_device + 1;",
        )
        .expect("the record is renumbered");
    assert_eq!(device_of_tree(), now + 1);

    let limitations = apply::limitations(DestinationClass::SharedExisting);
    let order = support::apply_order(
        reference(&record),
        DestinationClass::SharedExisting,
        workspace,
        &affected,
        &limitations,
    );
    let failure = apply::apply(fixture.service(), &order).expect_err("the preflight refuses");
    assert_eq!(failure.code(), ErrorCode::DraftConflict);
    assert_eq!(
        device_of_tree(),
        now + 1,
        "the refused preflight did not write to the project service's record"
    );

    // A capture writes, and it renumbers the record to what the tree is.
    write(&path, "README.md", "the version this change is against\n");
    let _ = fixture.capture(workspace, &include_everything());
    assert_eq!(device_of_tree(), now, "a capture settles the record");
}

/// KR-REQ-14.27: an apply to a proposal records two immutable versions and writes to no working
/// tree at all.
#[cfg(not(windows))]
#[test]
fn a_proposal_records_versions_and_writes_no_working_tree() {
    let fixture = Fixture::create();
    let path = ordinary_repository(fixture.work(), "proposed");
    write(&path, "README.md", "the change to propose\n");
    let workspace = fixture.workspace("proposed");
    let record = fixture.capture(workspace, &include_everything());
    // The destination moves on, which is what a proposal is for.
    write(&path, "README.md", "the destination as it stands\n");
    let affected = expectations(&path, &["README.md"]);
    let order = support::apply_order(
        reference(&record),
        DestinationClass::Proposal,
        workspace,
        &affected,
        &[],
    );
    let result = apply::apply(fixture.service(), &order).expect("the proposal is recorded");
    assert_eq!(result.outcome, Nullable(Some(ApplyOutcomeClass::Applied)));
    assert!(result.changed_paths.is_empty());
    assert_eq!(
        support::read_bytes(&path, "README.md"),
        b"the destination as it stands\n",
        "a proposal writes to no working tree"
    );
    let Nullable(Some(proposal)) = result.proposal_version else {
        panic!("a proposal names the version it recorded");
    };
    let manifest = fixture
        .service()
        .manifest(proposal.change_set_id, proposal.version)
        .expect("its manifest");
    assert_eq!(
        fixture
            .service()
            .objects()
            .get(
                manifest
                    .path("README.md")
                    .expect("it is there")
                    .content_digest
            )
            .expect("its content"),
        b"the change to propose\n",
        "the proposal holds what would be there"
    );
    // Both recovery objects are named, and the before one is the destination as it stood.
    let Nullable(Some(before)) = result.recovery.before_version else {
        panic!("a proposal records what the destination held");
    };
    let before_manifest = fixture
        .service()
        .manifest(before.change_set_id, before.version)
        .expect("its manifest");
    assert_eq!(
        fixture
            .service()
            .objects()
            .get(
                before_manifest
                    .path("README.md")
                    .expect("it is there")
                    .content_digest
            )
            .expect("its content"),
        b"the destination as it stands\n"
    );
}

/// A repository with three commits on `main`, and a dirty file the reference apply must not touch.
///
/// Returns the path and the three commits, oldest first. `main` holds the newest.
#[cfg(not(windows))]
fn repository_with_three_commits(
    fixture: &Fixture,
    name: &str,
) -> (std::path::PathBuf, [String; 3]) {
    let path = ordinary_repository(fixture.work(), name);
    let first = git_raw(&path, ["rev-parse", "HEAD"]).trim().to_owned();
    write(&path, "second.txt", "a second commit\n");
    git_raw(&path, ["add", "second.txt"]);
    git_raw(&path, ["commit", "-m", "the second commit"]);
    let second = git_raw(&path, ["rev-parse", "HEAD"]).trim().to_owned();
    write(&path, "third.txt", "a third commit\n");
    git_raw(&path, ["add", "third.txt"]);
    git_raw(&path, ["commit", "-m", "the third commit"]);
    let third = git_raw(&path, ["rev-parse", "HEAD"]).trim().to_owned();
    write(&path, "README.md", "work that is not committed\n");
    (path, [first, second, third])
}

/// The request to move `main` from `old` to `new`.
fn moving(old: &str, new: &str) -> ExpectedReference {
    ExpectedReference {
        name: "refs/heads/main".to_owned(),
        expected_old_value: Nullable::some(old.to_owned()),
        new_value: Nullable::some(new.to_owned()),
    }
}

/// KR-REQ-14.27: an apply to a versioned Git reference moves it to the object the request names
/// while it holds the expected value, writes no working tree, records the version it applied, and
/// is undone by the same apply naming the values the other way.
#[cfg(not(windows))]
#[test]
fn a_versioned_reference_moves_to_the_named_object_while_it_holds_the_expected_value() {
    let fixture = Fixture::create();
    let (path, [first, _second, third]) = repository_with_three_commits(&fixture, "moves");
    let workspace = fixture.workspace("moves");
    let record = fixture.capture(workspace, &include_everything());
    let claim = RecordingClaim::default();

    let request = moving(&third, &first);
    let order = ApplyOrder {
        expected_reference: Some(&request),
        claim: Some(&claim),
        ..support::apply_order(
            reference(&record),
            DestinationClass::VersionedReference,
            workspace,
            &[],
            &[],
        )
    };
    let applied = apply::apply(fixture.service(), &order).expect("the reference moves");
    assert_eq!(applied.outcome, Nullable::some(ApplyOutcomeClass::Applied));
    let Nullable(Some(outcome)) = applied.reference else {
        panic!("an apply of this class names the reference");
    };
    assert!(outcome.compare_and_swap_held && outcome.updated);
    assert_eq!(outcome.observed_old_value, Nullable::some(third.clone()));
    assert!(applied.changed_paths.is_empty());
    assert_eq!(
        git_raw(&path, ["rev-parse", "refs/heads/main"]).trim(),
        first,
        "the reference holds the object the request named"
    );
    assert_eq!(
        support::read_bytes(&path, "README.md"),
        b"work that is not committed\n",
        "no working tree was written"
    );
    assert!(claim.taken(), "the claim was asked for before the move");
    let evidence = fixture
        .service()
        .evidence(record.change_set_id, record.version)
        .expect("the evidence is readable");
    assert!(
        evidence
            .iter()
            .any(|entry| entry.kind == EvidenceKind::AppliedChange
                && entry.detail.contains("refs/heads/main")),
        "the version is named by an applied change: {evidence:?}"
    );

    // Moving it back is another apply that names the values the other way.
    let back = moving(&first, &third);
    let order = ApplyOrder {
        expected_reference: Some(&back),
        revert: true,
        ..support::apply_order(
            reference(&record),
            DestinationClass::VersionedReference,
            workspace,
            &[],
            &[],
        )
    };
    apply::apply(fixture.service(), &order).expect("a revert moves it back");
    assert_eq!(
        git_raw(&path, ["rev-parse", "refs/heads/main"]).trim(),
        third
    );
}

/// KR-REQ-14.27: a reference that another writer moved after the comparison stays as that writer
/// set it. Another value there is a conflict. The very object the request names is an unknown
/// outcome, because Git can exit non-zero after it wrote the reference and this host cannot tell
/// its own update from the other writer's.
///
/// KR-REQ-14.04, the part about an apply checking concurrent changes: a reference another writer
/// moved after the comparison is left as that writer set it, and the apply is refused, as a
/// conflict when the writer set another object and as an unknown outcome when it set the object
/// the request names.
#[cfg(not(windows))]
#[test]
fn a_reference_that_moves_after_the_comparison_stays_as_the_other_writer_set_it() {
    let fixture = Fixture::create();
    let (path, [first, second, third]) = repository_with_three_commits(&fixture, "races");
    let workspace = fixture.workspace("races");
    let record = fixture.capture(workspace, &include_everything());

    // The request moves `main` from the third commit to the first, and the other writer gets there
    // between the comparison and the move: to the second commit, and then to the first.
    for (other, code) in [
        (&second, ErrorCode::DraftConflict),
        (&first, ErrorCode::OutcomeUnknown),
    ] {
        git_raw(&path, ["update-ref", "refs/heads/main", third.as_str()]);
        let racing = path.clone();
        let wrote = other.clone();
        fixture.service().inject(Some(Fault {
            after_paths: usize::MAX,
            act: None,
            before_rename: None,
            before_checks: None,
            trace: None,
            after_claim: Some(std::sync::Arc::new(move || {
                git_raw(&racing, ["update-ref", "refs/heads/main", wrote.as_str()]);
            })),
            refuse_staging_record: false,
            stop: false,
            detail: String::new(),
        }));
        let claim = RecordingClaim::default();
        let request = moving(&third, &first);
        let order = ApplyOrder {
            expected_reference: Some(&request),
            claim: Some(&claim),
            ..support::apply_order(
                reference(&record),
                DestinationClass::VersionedReference,
                workspace,
                &[],
                &[],
            )
        };
        let failure = apply::apply(fixture.service(), &order)
            .expect_err("the reference no longer holds the expected value");
        fixture.service().inject(None);
        assert_eq!(failure.code(), code, "{failure}");
        assert!(claim.taken(), "the comparison held and the claim was taken");
        assert_eq!(
            git_raw(&path, ["rev-parse", "refs/heads/main"]).trim(),
            *other,
            "the reference is as the other writer left it"
        );
    }
}

/// KR-REQ-14.27: a reference Git would not move, here one whose lock is held, is the Git failure
/// and not a conflict, and it still holds what it held.
#[cfg(not(windows))]
#[test]
fn a_reference_git_would_not_move_is_the_git_failure_and_not_a_conflict() {
    let fixture = Fixture::create();
    let (path, [first, _second, third]) = repository_with_three_commits(&fixture, "locked");
    let workspace = fixture.workspace("locked");
    let record = fixture.capture(workspace, &include_everything());
    std::fs::write(path.join(".git/refs/heads/main.lock"), b"")
        .expect("a lock another writer holds");

    let request = moving(&third, &first);
    let order = ApplyOrder {
        expected_reference: Some(&request),
        ..support::apply_order(
            reference(&record),
            DestinationClass::VersionedReference,
            workspace,
            &[],
            &[],
        )
    };
    let failure =
        apply::apply(fixture.service(), &order).expect_err("Git cannot lock the reference");
    assert_eq!(
        failure.code(),
        ErrorCode::UpstreamUnavailable,
        "Git ran, refused and wrote nothing, so the code is its own: {failure}"
    );
    assert_eq!(
        git_raw(&path, ["rev-parse", "refs/heads/main"]).trim(),
        third,
        "the reference holds what it held"
    );
    // The apply was recorded before the move was tried, in words that hold whatever the move came
    // to, so a version a refused move named is not one a deletion forgets.
    let evidence = fixture
        .service()
        .evidence(record.change_set_id, record.version)
        .expect("the evidence is readable");
    assert!(
        evidence
            .iter()
            .any(|entry| entry.kind == EvidenceKind::AppliedChange),
        "{evidence:?}"
    );
}

/// KR-REQ-14.27: a request that cannot move a reference is refused before the claim, and the
/// reference does not move. Each leg names what is wrong with it.
#[cfg(not(windows))]
#[test]
fn a_request_that_cannot_move_a_reference_is_refused_before_anything_is_claimed() {
    let fixture = Fixture::create();
    let (path, [first, second, third]) = repository_with_three_commits(&fixture, "refused");
    git_raw(
        &path,
        ["symbolic-ref", "refs/heads/alias", "refs/heads/main"],
    );
    let tree = git_raw(&path, ["rev-parse", "HEAD^{tree}"])
        .trim()
        .to_owned();
    let workspace = fixture.workspace("refused");
    let record = fixture.capture(workspace, &include_everything());

    let named = |name: &str, old: Option<&String>, new: Option<&String>| ExpectedReference {
        name: name.to_owned(),
        expected_old_value: Nullable(old.cloned()),
        new_value: Nullable(new.cloned()),
    };
    let main = "refs/heads/main";
    let legs = [
        (
            "no object on an apply",
            named(main, Some(&third), None),
            ErrorCode::InvalidArgument,
        ),
        (
            "a malformed object",
            named(main, Some(&third), Some(&"z".repeat(40))),
            ErrorCode::InvalidArgument,
        ),
        (
            "an uppercase object",
            named(main, Some(&third), Some(&first.to_uppercase())),
            ErrorCode::InvalidArgument,
        ),
        (
            "the null object",
            named(main, Some(&third), Some(&"0".repeat(40))),
            ErrorCode::InvalidArgument,
        ),
        (
            "the other width",
            named(main, Some(&third), Some(&"a".repeat(64))),
            ErrorCode::InvalidArgument,
        ),
        (
            "an object no repository holds",
            named(main, Some(&third), Some(&"d".repeat(40))),
            ErrorCode::InvalidArgument,
        ),
        (
            "a tree under a branch",
            named(main, Some(&third), Some(&tree)),
            ErrorCode::InvalidArgument,
        ),
        (
            "the expected value itself",
            named(main, Some(&third), Some(&third)),
            ErrorCode::InvalidArgument,
        ),
        (
            "a malformed expected value",
            named(main, Some(&"nonsense".to_owned()), Some(&first)),
            ErrorCode::InvalidArgument,
        ),
        (
            "a name that is not a full reference",
            named("HEAD", Some(&third), Some(&first)),
            ErrorCode::InvalidArgument,
        ),
        (
            "a name under refs/bisect",
            named("refs/bisect/bad", Some(&third), Some(&first)),
            ErrorCode::InvalidArgument,
        ),
        (
            "a name under refs/worktree",
            named("refs/worktree/x", Some(&third), Some(&first)),
            ErrorCode::InvalidArgument,
        ),
        (
            "a name under refs/rewritten",
            named("refs/rewritten/x", Some(&third), Some(&first)),
            ErrorCode::InvalidArgument,
        ),
        (
            "a symbolic reference",
            named("refs/heads/alias", Some(&third), Some(&first)),
            ErrorCode::InvalidArgument,
        ),
        (
            "an absent expected value with an object",
            named(main, None, Some(&second)),
            ErrorCode::UnsupportedCapability,
        ),
    ];
    for (why, request, code) in &legs {
        let claim = RecordingClaim::default();
        let order = ApplyOrder {
            expected_reference: Some(request),
            claim: Some(&claim),
            ..support::apply_order(
                reference(&record),
                DestinationClass::VersionedReference,
                workspace,
                &[],
                &[],
            )
        };
        let failure = apply::apply(fixture.service(), &order).expect_err(why);
        assert_eq!(failure.code(), *code, "{why}: {failure}");
        assert!(!claim.taken(), "{why}: nothing is claimed");
        assert_eq!(
            git_raw(&path, ["rev-parse", "refs/heads/main"]).trim(),
            third,
            "{why}: the reference did not move"
        );
    }
}

/// KR-REQ-14.27: an apply to a versioned Git reference is compare-and-swap on the reference; a
/// value that does not match is `DRAFT_CONFLICT` and claims nothing, and a preflight returns the
/// comparison and moves nothing, with or without the object it would move to.
///
/// KR-REQ-14.26, the part about a reference: an expectation the reference does not hold is
/// `DRAFT_CONFLICT`, the action's claim is never taken, and the reference is as it was.
#[cfg(not(windows))]
#[test]
fn a_versioned_reference_is_compare_and_swap_and_a_preflight_moves_nothing() {
    let fixture = Fixture::create();
    let (path, [first, second, third]) = repository_with_three_commits(&fixture, "compares");
    let workspace = fixture.workspace("compares");
    let record = fixture.capture(workspace, &include_everything());

    // The value the request expects is an older commit, not the value the reference holds.
    let claim = RecordingClaim::default();
    let stale = moving(&second, &first);
    let order = ApplyOrder {
        expected_reference: Some(&stale),
        claim: Some(&claim),
        ..support::apply_order(
            reference(&record),
            DestinationClass::VersionedReference,
            workspace,
            &[],
            &[],
        )
    };
    let failure = apply::apply(fixture.service(), &order).expect_err("the swap does not hold");
    assert_eq!(failure.code(), ErrorCode::DraftConflict);
    assert!(!claim.taken(), "a swap that does not hold claims nothing");
    assert_eq!(git_raw(&path, ["rev-parse", "HEAD"]).trim(), third);

    // A preflight returns the outcome of the comparison and moves nothing, whether or not it names
    // the object.
    for new_value in [None, Some(first.as_str())] {
        let request = ExpectedReference {
            name: "refs/heads/main".to_owned(),
            expected_old_value: Nullable::some(third.clone()),
            new_value: Nullable(new_value.map(str::to_owned)),
        };
        let order = ApplyOrder {
            expected_reference: Some(&request),
            preflight_only: true,
            ..support::apply_order(
                reference(&record),
                DestinationClass::VersionedReference,
                workspace,
                &[],
                &[],
            )
        };
        let previewed = apply::apply(fixture.service(), &order).expect("the preflight passes");
        let Nullable(Some(outcome)) = previewed.reference else {
            panic!("a preflight of this class names the reference");
        };
        assert!(outcome.compare_and_swap_held);
        assert!(!outcome.updated);
        assert_eq!(outcome.observed_old_value, Nullable::some(third.clone()));
        assert_eq!(git_raw(&path, ["rev-parse", "HEAD"]).trim(), third);
    }
}

/// KR-REQ-14.28 and 14.29: a direct apply installs the content, preserves the destination's
/// permissions and the content's line endings, records each path's progress on both sides, and
/// leaves recoverable versions of the tree before and after.
///
/// The permission it preserves is the executable bit, which Windows has no counterpart for. What a
/// Windows destination carries instead is its access-control list, which the Windows cases below
/// carry across and check.
#[cfg(unix)]
#[test]
fn a_direct_apply_installs_the_content_and_records_what_it_did() {
    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "source-tree");
    write_bytes(
        &source,
        "README.md",
        b"the change\r\nwith a carriage return\r\n",
    );
    write(&source, "src/deep/new.rs", "a file in a new directory\n");
    let source_workspace = fixture.workspace("source-tree");
    let record = fixture.capture(source_workspace, &include_everything());

    // The destination is a second checkout of the same commit, with one of the files executable
    // so the apply has a permission to preserve.
    let destination = ordinary_repository(fixture.work(), "destination-tree");
    support::make_executable(&destination, "README.md");
    let workspace = fixture.workspace("destination-tree");
    let affected = expectations(&destination, &["README.md", "src/deep/new.rs"]);
    let limitations = apply::limitations(DestinationClass::SharedExisting);
    let order = support::apply_order(
        reference(&record),
        DestinationClass::SharedExisting,
        workspace,
        &affected,
        &limitations,
    );
    let action = order.action_id;
    let result = apply::apply(fixture.service(), &order).expect("the apply runs");

    assert_eq!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::Applied)),
        "{}: {:?}",
        result.detail,
        result.progress
    );
    assert_eq!(result.changed_paths.len(), 2);
    assert!(result.unresolved_paths.is_empty());
    assert!(result.conflicts.is_empty());
    // The bytes are exactly the version's, carriage returns and all.
    assert_eq!(
        support::read_bytes(&destination, "README.md"),
        b"the change\r\nwith a carriage return\r\n"
    );
    assert_eq!(
        support::read_bytes(&destination, "src/deep/new.rs"),
        b"a file in a new directory\n"
    );
    // The destination's own permission is preserved rather than the version's imposed on it.
    assert!(
        support::is_executable(&destination, "README.md"),
        "the destination was executable and still is"
    );
    // Every path's progress is recorded on both sides.
    for row in &result.progress {
        assert_eq!(row.state, PathProgressState::Written);
        assert!(row.after_digest.0.is_some(), "what is there now");
    }
    let readme = result
        .progress
        .iter()
        .find(|row| row.path == "README.md")
        .expect("the path is named");
    assert!(
        readme.before_digest.0.is_some(),
        "and what was there before"
    );
    // Both recovery objects exist and are materialisable.
    let Nullable(Some(before)) = result.recovery.before_version else {
        panic!("an apply records what the destination held");
    };
    let Nullable(Some(after)) = result.recovery.after_version else {
        panic!("and what it holds now");
    };
    assert_ne!(before, after);
    let before_manifest = fixture
        .service()
        .manifest(before.change_set_id, before.version)
        .expect("its manifest");
    assert_eq!(
        fixture
            .service()
            .objects()
            .get(
                before_manifest
                    .path("README.md")
                    .expect("it is there")
                    .content_digest
            )
            .expect("its content"),
        b"a repository\n",
        "the destination as it was"
    );
    // The journal says the same as the answer.
    let recorded = apply::read_apply(fixture.service(), action).expect("the apply is recorded");
    assert_eq!(recorded.outcome, Nullable(Some(ApplyOutcomeClass::Applied)));
    assert_eq!(recorded.changed_paths.len(), 2);
    // And the versions on each side are things a deletion has to account for.
    assert!(
        !fixture
            .service()
            .holders(before.change_set_id, before.version)
            .expect("the holders are read")
            .is_empty()
    );
}

/// Puts an access-control list on one file through the file's own descriptor, and returns what the
/// platform reports afterwards, or why it would not take one.
///
/// The list is built here rather than asked of the platform's command-line tool. That tool is a
/// package a host need not have, and a case that quietly does nothing where the package is missing
/// is a case that proves nothing on the machine that most needs it.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn give_an_access_control_list(
    environment: kr_protocol::ids::EnvironmentId,
    path: &Path,
) -> Result<kr_transfer::AccessControl, String> {
    let (authority, leaf) = authority_over(environment, path)?;
    let file = authority
        .open_write(&leaf)
        .map_err(|error| format!("{} would not open for writing: {error}", path.display()))?;
    #[cfg(target_os = "macos")]
    let wanted = {
        // This platform's external representation: a 44-byte header declaring how many entries
        // follow, then 24 bytes an entry, each one the user or group it applies to (16 bytes),
        // what kind of entry it is, and the rights it decides. Two entries, one allowing and one
        // denying, so a list that lost a kind, a right or an entry would be seen to have. What
        // the second entry denies is deliberately not deletion: this platform checks that right
        // against the file a rename replaces, so denying it would stop the very replacement these
        // cases are about.
        let owner = file
            .owner()
            .map_err(|error| format!("{} has no owner to read: {error}", path.display()))?;
        let mut applicable = [
            0xff, 0xff, 0xee, 0xee, 0xdd, 0xdd, 0xcc, 0xcc, 0xbb, 0xbb, 0xaa, 0xaa, 0, 0, 0, 0,
        ];
        applicable[12..16].copy_from_slice(&owner.user.to_be_bytes());
        let mut raw = vec![0_u8; 44 + 2 * 24];
        raw[0..4].copy_from_slice(&0x012c_c16d_u32.to_ne_bytes());
        raw[36..40].copy_from_slice(&2_u32.to_ne_bytes());
        for (index, (kind, rights)) in [(1_u32, 0x0000_0002_u32), (2, 0x0000_0400)]
            .into_iter()
            .enumerate()
        {
            let at = 44 + index * 24;
            raw[at..at + 16].copy_from_slice(&applicable);
            raw[at + 16..at + 20].copy_from_slice(&kind.to_ne_bytes());
            raw[at + 20..at + 24].copy_from_slice(&rights.to_ne_bytes());
        }
        kr_transfer::AccessControl::Apple(
            kr_transfer::AppleAcl::from_bytes(&raw)
                .map_err(|error| format!("the list this case builds is not one: {error}"))?,
        )
    };
    #[cfg(target_os = "linux")]
    let wanted = {
        // A POSIX list in the attribute's own layout: a version, then one eight-byte entry per
        // row, each a tag, the rights it allows and the user or group it names. Naming a user is
        // what makes the list say more than the mode bits do, and a list that names one carries a
        // mask beside it.
        let owner = file
            .owner()
            .map_err(|error| format!("{} has no owner to read: {error}", path.display()))?;
        let mut raw = Vec::with_capacity(4 + 5 * 8);
        raw.extend_from_slice(&2_u32.to_le_bytes());
        for (tag, rights, who) in [
            (0x0001_u16, 0x0006_u16, u32::MAX),
            (0x0002, 0x0004, owner.user),
            (0x0004, 0x0004, u32::MAX),
            (0x0010, 0x0004, u32::MAX),
            (0x0020, 0x0004, u32::MAX),
        ] {
            raw.extend_from_slice(&tag.to_le_bytes());
            raw.extend_from_slice(&rights.to_le_bytes());
            raw.extend_from_slice(&who.to_le_bytes());
        }
        kr_transfer::AccessControl::Posix(raw)
    };
    file.set_access_control(&wanted).map_err(|error| {
        format!(
            "{} would not take an access-control list: {error}",
            path.display()
        )
    })?;
    drop(file);
    carried_list(&authority, &leaf, path)
}

/// Opens the directory one path is in as an authority, and names the path within it.
fn authority_over(
    environment: kr_protocol::ids::EnvironmentId,
    path: &Path,
) -> Result<(kr_transfer::AuthorisedDirectory, kr_transfer::RelativeName), String> {
    let directory = path
        .parent()
        .ok_or_else(|| format!("{} is in no directory", path.display()))?;
    let leaf = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("{} has no name this case can spell", path.display()))?;
    let leaf = kr_transfer::RelativeName::parse(leaf)
        .map_err(|error| format!("{leaf} is not a name inside one directory: {error}"))?;
    let authority = kr_transfer::AuthorisedDirectory::open_root(environment, directory)
        .map_err(|error| format!("{} would not open: {error}", directory.display()))?;
    Ok((authority, leaf))
}

/// Reads back what one file carries of its own through the authority's own handle, and says so when
/// it carries nothing.
fn carried_list(
    authority: &kr_transfer::AuthorisedDirectory,
    leaf: &kr_transfer::RelativeName,
    path: &Path,
) -> Result<kr_transfer::AccessControl, String> {
    let read = authority
        .open_read(leaf, kr_transfer::ObjectPolicy::ReadableFile)
        .map_err(|error| format!("{} would not open for reading: {error}", path.display()))?;
    let carried = read.access_control().map_err(|error| {
        format!(
            "the list on {} could not be read back: {error}",
            path.display()
        )
    })?;
    if carried.has_entries() {
        Ok(carried)
    } else {
        Err(format!(
            "{} carries no entry of its own after it was given a list",
            path.display()
        ))
    }
}

/// Everything an account may do to a file.
#[cfg(windows)]
const FILE_ALL_ACCESS: u32 = 0x001f_01ff;
/// Reading a file's content, its attributes and its list.
#[cfg(windows)]
const FILE_GENERIC_READ: u32 = 0x0012_0089;
/// Writing a file's own list, which the service asks for only on a copy it created itself.
#[cfg(windows)]
const WRITE_DAC: u32 = 0x0004_0000;
/// The open flag that says a directory is what is meant.
#[cfg(windows)]
const BACKUP_SEMANTICS: u32 = 0x0200_0000;
/// The flag on an entry that makes every file created beneath a directory carry it.
#[cfg(windows)]
const OBJECT_INHERIT: u8 = 0x01;
/// The flag on an entry that keeps a child from handing it on: the entry reaches the objects
/// directly inside a directory and goes no further.
#[cfg(windows)]
const NO_PROPAGATE_INHERIT: u8 = 0x04;
/// Words that only the refusal of a directory holding such an entry carries: the refusals of a
/// directory this host could not open or could not read say something else.
#[cfg(windows)]
const DOES_NOT_PROPAGATE_TEXT: &str =
    "holds an entry that reaches a file made directly in the directory";

/// Puts a protected access-control list on one file through a handle on that file.
///
/// Two entries, one denying and one allowing, so a list that lost a kind, a right or an entry
/// would be seen to have. What the second entry denies is deliberately not deletion: this platform
/// checks that right against the file a rename replaces, so denying it would stop the very
/// replacement these cases are about.
///
/// The destination is a file the repository made, and putting a list on it needs a handle carrying
/// the right to write one. The service opens such a handle only for a copy it created itself, so
/// the fixture opens one of its own rather than asking the service to widen every open it makes.
#[cfg(windows)]
fn give_an_access_control_list(
    environment: kr_protocol::ids::EnvironmentId,
    path: &Path,
) -> Result<kr_transfer::AccessControl, String> {
    let account = account_of(environment, path)?;
    let wanted = kr_transfer::WindowsAcl::new(
        true,
        vec![
            kr_transfer::AclEntry::new(1, 0, 0x0000_0010, account.clone()),
            kr_transfer::AclEntry::new(0, 0, FILE_ALL_ACCESS, account),
        ],
        Vec::new(),
    );
    write_a_list(path, Some(&wanted))?;
    let (authority, leaf) = authority_over(environment, path)?;
    carried_list(&authority, &leaf, path)
}

/// Returns the account one file belongs to, read through a handle the authority opened.
#[cfg(windows)]
fn account_of(
    environment: kr_protocol::ids::EnvironmentId,
    path: &Path,
) -> Result<kr_transfer::Sid, String> {
    let (authority, leaf) = authority_over(environment, path)?;
    let file = authority
        .open_read(&leaf, kr_transfer::ObjectPolicy::ReadableFile)
        .map_err(|error| format!("{} would not open for reading: {error}", path.display()))?;
    let owner = file
        .owner()
        .map_err(|error| format!("{} has no owner to read: {error}", path.display()))?;
    Ok(owner.account().clone())
}

/// Writes one list onto the object at a path, through a handle carrying the right to write one.
#[cfg(windows)]
fn write_a_list(path: &Path, list: Option<&kr_transfer::WindowsAcl>) -> Result<(), String> {
    use std::os::windows::fs::OpenOptionsExt as _;
    use std::os::windows::io::AsHandle as _;

    let mut options = std::fs::OpenOptions::new();
    options
        .read(true)
        .access_mode(FILE_GENERIC_READ | WRITE_DAC);
    if path.is_dir() {
        options.custom_flags(BACKUP_SEMANTICS);
    }
    let handle = options.open(path).map_err(|error| {
        format!(
            "{} would not open to have its list written: {error}",
            path.display()
        )
    })?;
    kr_transfer::set_access_control(handle.as_handle(), list)
        .map_err(|error| format!("{} would not take the list: {error}", path.display()))
}

/// Says why not: this platform keeps its access-control lists where this host cannot write one.
#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn give_an_access_control_list(
    _environment: kr_protocol::ids::EnvironmentId,
    path: &Path,
) -> Result<kr_transfer::AccessControl, String> {
    Err(format!(
        "this platform keeps its access-control lists where this host cannot write one, so {} \
         was given none",
        path.display()
    ))
}

/// KR-REQ-14.29: a direct apply preserves an access-control list on the destination.
///
/// An access-control list is protection this host must neither lose silently nor refuse across
/// an apply: the list is read through the destination handle, restored onto the staged copy, and
/// verified on read-back of the published file.
#[cfg(not(windows))]
#[test]
fn a_direct_apply_preserves_an_access_control_list_on_the_destination() {
    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "source-tree");
    write_bytes(&source, "README.md", b"updated content with ACL\n");
    let source_workspace = fixture.workspace("source-tree");
    let record = fixture.capture(source_workspace, &include_everything());

    let destination = ordinary_repository(fixture.work(), "destination-tree");
    let readme_path = destination.join("README.md");
    give_an_access_control_list(fixture.service().environment_id(), &readme_path).unwrap_or_else(
        |reason| {
            panic!(
                "this host would not put an access-control list on the destination, so this \
                 check cannot run here: {reason}"
            )
        },
    );
    let authority_before = kr_transfer::AuthorisedDirectory::open_root(
        fixture.service().environment_id(),
        &destination,
    )
    .expect("opens authority before");
    let name = kr_transfer::RelativeName::parse("README.md").expect("valid name");
    let file_before = authority_before
        .open_read(&name, kr_transfer::ObjectPolicy::ReadableFile)
        .expect("opens file before");
    let initial_acl = file_before
        .access_control()
        .expect("reads initial access control");
    assert!(
        initial_acl.has_entries(),
        "the destination initially carries access-control entries"
    );
    drop(file_before);
    drop(authority_before);

    let workspace = fixture.workspace("destination-tree");
    let affected = expectations(&destination, &["README.md"]);
    let limitations = apply::limitations(DestinationClass::SharedExisting);
    let order = support::apply_order(
        reference(&record),
        DestinationClass::SharedExisting,
        workspace,
        &affected,
        &limitations,
    );
    let result = apply::apply(fixture.service(), &order).expect("the apply runs");
    assert_eq!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::Applied)),
        "{}: {:?}",
        result.detail,
        result.progress
    );
    assert_eq!(
        support::read_bytes(&destination, "README.md"),
        b"updated content with ACL\n"
    );
    let authority = kr_transfer::AuthorisedDirectory::open_root(
        fixture.service().environment_id(),
        &destination,
    )
    .expect("opens authority");
    let file = authority
        .open_read(&name, kr_transfer::ObjectPolicy::ReadableFile)
        .expect("opens file");
    assert!(
        file.carries_access_control(),
        "the destination still carries its access-control list after apply"
    );
    let acl = file.access_control().expect("reads access control");
    assert_eq!(
        acl, initial_acl,
        "the destination's access-control list matches before apply exactly"
    );
}

/// An access-control list altered on the staged copy before rename is caught by read-back
/// verification, leaving the result unresolved rather than claiming success under altered permissions.
///
/// KR-REQ-14.29, the part about results that list what is unresolved: the apply does not report
/// `Applied`, names the path as the one unresolved, and its progress row says the file was
/// published under permissions this host did not set on it.
#[cfg(not(windows))]
#[test]
fn an_apply_detects_an_access_control_list_tampered_during_staging_and_refuses() {
    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "tampered-acl-source");
    write_bytes(&source, "README.md", b"tampered ACL content\n");
    let source_workspace = fixture.workspace("tampered-acl-source");
    let record = fixture.capture(source_workspace, &include_everything());

    let destination = ordinary_repository(fixture.work(), "tampered-acl-destination");
    // The destination starts with no list of its own, so the one this fault puts on the staged
    // copy is protection the file being replaced never had.
    let environment = fixture.service().environment_id();
    let racing = destination.clone();
    // What the fault did to the staged copy: nothing yet, a list put on it, or why it put none.
    let tampered: std::sync::Arc<std::sync::Mutex<Option<Result<(), String>>>> =
        std::sync::Arc::new(std::sync::Mutex::new(None));
    let tampered_by_fault = std::sync::Arc::clone(&tampered);
    fixture.service().inject(Some(Fault {
        after_paths: usize::MAX,
        act: None,
        before_rename: Some(std::sync::Arc::new(move |path: &str| {
            if path == "README.md" {
                let temporary = format!(
                    ".kr-apply-{}",
                    kr_changeset::objects::hex_of(kr_changeset::objects::digest_of(
                        path.as_bytes()
                    ))
                );
                let staged_path = racing.join(temporary).join("content");
                let given = give_an_access_control_list(environment, &staged_path).map(|_| ());
                if let Ok(mut slot) = tampered_by_fault.lock() {
                    *slot = Some(given);
                }
            }
            true
        })),
        before_checks: None,
        trace: None,
        after_claim: None,
        refuse_staging_record: false,
        stop: false,
        detail: String::new(),
    }));

    let workspace = fixture.workspace("tampered-acl-destination");
    let affected = expectations(&destination, &["README.md"]);
    let limitations = apply::limitations(DestinationClass::SharedExisting);
    let order = support::apply_order(
        reference(&record),
        DestinationClass::SharedExisting,
        workspace,
        &affected,
        &limitations,
    );
    let result = apply::apply(fixture.service(), &order).expect("the apply runs");
    match tampered.lock().expect("what the fault did").take() {
        Some(Ok(())) => {}
        Some(Err(reason)) => panic!(
            "this host would not put an access-control list on the staged copy, so this check \
             cannot run here: {reason}"
        ),
        None => panic!("the apply never reached the moment before it publishes the staged copy"),
    }
    assert_ne!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::Applied)),
        "tampered staged ACL must not report Applied"
    );
    assert_eq!(result.unresolved_paths, vec!["README.md".to_owned()]);
    let row = result
        .progress
        .iter()
        .find(|row| row.path == "README.md")
        .expect("the path is named");
    assert_eq!(row.state, PathProgressState::Unresolved);
    assert!(
        row.detail
            .contains("under permissions this host did not set on it"),
        "the row says what happened: {}",
        row.detail
    );
}

/// KR-REQ-14.28: a direct apply is not chosen until its limitation has been shown.
#[cfg(not(windows))]
#[test]
fn a_direct_apply_is_refused_until_its_limitation_has_been_shown() {
    let fixture = Fixture::create();
    let path = ordinary_repository(fixture.work(), "unshown");
    write(&path, "README.md", "a change\n");
    let workspace = fixture.workspace("unshown");
    let record = fixture.capture(workspace, &include_everything());
    let affected = expectations(&path, &["README.md"]);
    let order = support::apply_order(
        reference(&record),
        DestinationClass::SharedExisting,
        workspace,
        &affected,
        &[],
    );
    let failure = apply::apply(fixture.service(), &order).expect_err("the class is not chosen yet");
    assert_eq!(failure.code(), ErrorCode::InvalidArgument);
    assert!(
        failure
            .to_string()
            .contains("best-effort conflict detection"),
        "the refusal shows the limitation it wants back: {failure}"
    );
}

/// KR-REQ-14.29: a crash after one file never yields an atomic-success receipt.
///
/// The apply is stopped exactly where a daemon that died would stop it: after one path has landed
/// and been recorded, and before anything settles the apply. A replacement service on the same
/// journal then reads what is there.
///
/// KR-REQ-14.28, the part about a crash between file installations: a direct apply to
/// `shared_existing` stopped after one path is settled by recovery as an interrupted apply that
/// names one path as changed and another as unresolved, and the destination holds the new
/// `README.md` and the old `src/lib.rs`.
///
/// KR-ACC-030, the part about a partial apply: an apply stopped after one path is settled as an
/// interrupted apply that names the path that landed, the path whose outcome this host did not
/// establish and the version it can be recovered from, and is never an atomic success.
#[cfg(not(windows))]
#[test]
fn a_crash_after_one_file_never_yields_an_atomic_success_receipt() {
    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "crash-source");
    write(&source, "README.md", "the first change\n");
    write(&source, "src/lib.rs", "pub fn answer() -> u32 { 43 }\n");
    let source_workspace = fixture.workspace("crash-source");
    let record = fixture.capture(source_workspace, &include_everything());

    let destination = ordinary_repository(fixture.work(), "crash-destination");
    let workspace = fixture.workspace("crash-destination");
    let affected = expectations(&destination, &["README.md", "src/lib.rs"]);
    let limitations = apply::limitations(DestinationClass::SharedExisting);
    fixture.service().inject(Some(Fault {
        after_paths: 1,
        act: None,
        before_rename: None,
        before_checks: None,
        trace: None,
        after_claim: None,
        refuse_staging_record: false,
        stop: true,
        detail: "the daemon stopped after one path".to_owned(),
    }));
    let order = support::apply_order(
        reference(&record),
        DestinationClass::SharedExisting,
        workspace,
        &affected,
        &limitations,
    );
    let action = order.action_id;
    let failure = apply::apply(fixture.service(), &order).expect_err("the apply is stopped");
    assert_eq!(failure.code(), ErrorCode::OutcomeUnknown);

    // A replacement service on the same journal finds an apply nobody decided.
    let replacement = fixture.reopen();
    let open = apply::read_apply(&replacement, action).expect("the apply is recorded");
    assert_eq!(
        open.outcome,
        Nullable(None),
        "an apply nothing decided has no class"
    );
    let recovery = replacement.recover_before_serving().expect("recovery runs");
    assert_eq!(recovery.applies_settled, 1);

    let settled = apply::read_apply(&replacement, action).expect("the apply is recorded");
    assert_eq!(
        settled.outcome,
        Nullable(Some(ApplyOutcomeClass::InterruptedApply)),
        "a crash after one file is an interrupted apply and never an applied one"
    );
    assert_ne!(settled.outcome, Nullable(Some(ApplyOutcomeClass::Applied)));
    // Exactly the path that landed is named as changed, and the one that did not is unresolved.
    assert_eq!(settled.changed_paths.len(), 1);
    assert_eq!(settled.unresolved_paths.len(), 1);
    assert_ne!(settled.changed_paths[0], settled.unresolved_paths[0]);
    assert_eq!(settled.changed_paths, vec!["README.md".to_owned()]);
    assert_eq!(settled.unresolved_paths, vec!["src/lib.rs".to_owned()]);
    // A path whose outcome this host did not establish says exactly that.
    let unresolved = settled
        .progress
        .iter()
        .find(|row| row.state == PathProgressState::Planned)
        .expect("the path it did not finish is still planned");
    assert!(
        unresolved.detail.contains("going to write"),
        "the row says what it means: {}",
        unresolved.detail
    );
    assert!(
        settled
            .detail
            .contains("not the same as ones it did not write"),
        "and so does the apply: {}",
        settled.detail
    );
    // Nobody decided the apply, so there is no version of the destination as it stood after it.
    assert_eq!(settled.recovery.after_version, Nullable(None));
    // The interrupted apply lists the version it can be recovered from: the destination as it stood
    // before the apply. `README.md` has been overwritten since, so this is not a reading of the tree
    // as it is now.
    let Nullable(Some(before)) = settled.recovery.before_version else {
        panic!("an interrupted apply names the version it can be recovered from");
    };
    let manifest = replacement
        .manifest(before.change_set_id, before.version)
        .expect("its manifest");
    for (path, content) in [
        ("README.md", &b"a repository\n"[..]),
        ("src/lib.rs", &b"pub fn answer() -> u32 { 42 }\n"[..]),
    ] {
        assert_eq!(
            replacement
                .objects()
                .get(manifest.path(path).expect("it is there").content_digest)
                .expect("its content"),
            content,
            "{path} as the destination held it before the apply"
        );
    }
    // The destination really does hold one of the two.
    assert_eq!(
        support::read_bytes(&destination, "README.md"),
        b"the first change\n"
    );
    assert_eq!(
        support::read_bytes(&destination, "src/lib.rs"),
        b"pub fn answer() -> u32 { 42 }\n",
        "the second path was never written"
    );
}

/// KR-REQ-14.28 and 14.29: an external write to the next path, made after one path has settled and
/// before the apply starts on the next, is found by that path's recheck. The declared honest
/// outcome is a conflict after partial writes, with exactly the paths that landed named.
///
/// KR-ACC-030, the part about an external write and a partial apply: the other writer's bytes are
/// kept, and the apply names exactly the paths that landed and the one it found changed.
#[cfg(not(windows))]
#[test]
fn an_external_write_after_one_path_settled_is_a_conflict_after_partial_writes() {
    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "racing-source");
    write(&source, "README.md", "the first change\n");
    write(&source, "src/lib.rs", "pub fn answer() -> u32 { 43 }\n");
    let source_workspace = fixture.workspace("racing-source");
    let record = fixture.capture(source_workspace, &include_everything());

    let destination = ordinary_repository(fixture.work(), "racing-destination");
    let workspace = fixture.workspace("racing-destination");
    let affected = expectations(&destination, &["README.md", "src/lib.rs"]);
    let limitations = apply::limitations(DestinationClass::SharedExisting);
    // After the first path lands, somebody else writes the second one.
    let racing = destination.clone();
    fixture.service().inject(Some(Fault {
        after_paths: 1,
        act: Some(std::sync::Arc::new(move || {
            std::fs::write(racing.join("src/lib.rs"), b"somebody else wrote this\n")
                .expect("the other writer writes");
        })),
        before_rename: None,
        before_checks: None,
        trace: None,
        after_claim: None,
        refuse_staging_record: false,
        stop: false,
        detail: String::new(),
    }));
    let order = support::apply_order(
        reference(&record),
        DestinationClass::SharedExisting,
        workspace,
        &affected,
        &limitations,
    );
    let result = apply::apply(fixture.service(), &order).expect("the apply reports what happened");
    assert_eq!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::ConflictAfterPartialWrites))
    );
    assert_eq!(result.changed_paths, vec!["README.md".to_owned()]);
    assert_eq!(result.conflicts.len(), 1);
    assert_eq!(result.conflicts[0].path, "src/lib.rs");
    // The path that landed holds the new content in the tree.
    assert_eq!(
        support::read_bytes(&destination, "README.md"),
        b"the first change\n"
    );
    // The other writer's bytes are still there: this host did not write over them.
    assert_eq!(
        support::read_bytes(&destination, "src/lib.rs"),
        b"somebody else wrote this\n"
    );
}

/// KR-REQ-14.30: recording that somebody reviewed a version runs no Git invocation, writes to no
/// working tree, and leaves the repository exactly as it was.
#[cfg(not(windows))]
#[test]
fn review_completion_never_commits_pushes_or_reverts() {
    let fixture = Fixture::create();
    let path = ordinary_repository(fixture.work(), "reviewed");
    write(&path, "README.md", "work under review\n");
    write(&path, "untracked.txt", "the user's own\n");
    let workspace = fixture.workspace("reviewed");
    let record = fixture.capture(workspace, &include_everything());
    let head = git_raw(&path, ["rev-parse", "HEAD"]).trim().to_owned();
    let status = git_raw(&path, ["status", "--porcelain"]);

    fixture
        .service()
        .record_evidence(
            record.change_set_id,
            record.version,
            EvidenceKind::ReviewAcknowledgement,
            "a reviewer acknowledged this version",
        )
        .expect("the acknowledgement is recorded");

    // Nothing moved: not the reference, not the index, not the working tree.
    assert_eq!(git_raw(&path, ["rev-parse", "HEAD"]).trim(), head);
    assert_eq!(git_raw(&path, ["status", "--porcelain"]), status);
    assert_eq!(
        support::read_bytes(&path, "README.md"),
        b"work under review\n"
    );
    assert_eq!(
        support::read_bytes(&path, "untracked.txt"),
        b"the user's own\n",
        "an untracked file is never cleaned away"
    );
    // The acknowledgement is what it says it is: a record against the version.
    let evidence = fixture
        .service()
        .evidence(record.change_set_id, record.version)
        .expect("the evidence is readable");
    assert!(
        evidence
            .iter()
            .any(|entry| entry.kind == EvidenceKind::ReviewAcknowledgement)
    );
    // And the subcommands that would do any of those things are ones this host cannot run.
    for subcommand in ["commit", "push", "revert", "reset", "clean", "stash"] {
        assert!(
            kr_project::git::check_arguments(&[std::ffi::OsStr::new(subcommand)]).is_err(),
            "git {subcommand} is not a subcommand this host runs"
        );
    }
}

/// KR-REQ-14.28: a revert puts the base's own content back, and never removes a file the base
/// never held.
#[cfg(not(windows))]
#[test]
fn a_revert_restores_the_base_and_removes_nothing_of_the_user_s() {
    let fixture = Fixture::create();
    let path = ordinary_repository(fixture.work(), "reverted");
    write(&path, "README.md", "the change to revert\n");
    write(&path, "added.txt", "a file the base never held\n");
    let workspace = fixture.workspace("reverted");
    let record = fixture.capture(workspace, &include_everything());
    let affected = expectations(&path, &["README.md", "added.txt"]);
    let limitations = apply::limitations(DestinationClass::SharedExisting);
    let order = ApplyOrder {
        revert: true,
        ..support::apply_order(
            reference(&record),
            DestinationClass::SharedExisting,
            workspace,
            &affected,
            &limitations,
        )
    };
    let result = apply::apply(fixture.service(), &order).expect("the revert runs");
    assert_ne!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::Applied)),
        "an operation this host refused keeps the apply from being an applied change"
    );
    assert_eq!(
        support::read_bytes(&path, "README.md"),
        b"a repository\n",
        "the base's own content is back"
    );
    assert_eq!(
        support::read_bytes(&path, "added.txt"),
        b"a file the base never held\n",
        "a file the base never held is left exactly as it is"
    );
    assert!(
        result.unresolved_paths.contains(&"added.txt".to_owned()),
        "and it is named as one this host did not resolve: {:?}",
        result.unresolved_paths
    );
}

/// KR-REQ-14.25: an apply that would write a path the request does not describe is refused, so the
/// preflight is never asked to check something it cannot see.
#[cfg(not(windows))]
#[test]
fn an_apply_that_names_no_expectation_for_a_path_it_would_write_is_refused() {
    let fixture = Fixture::create();
    let path = ordinary_repository(fixture.work(), "unchecked");
    write(&path, "README.md", "a change\n");
    let workspace = fixture.workspace("unchecked");
    let record = fixture.capture(workspace, &include_everything());
    let empty: Vec<AffectedVersion> = Vec::new();
    let limitations = apply::limitations(DestinationClass::SharedExisting);
    let order = support::apply_order(
        reference(&record),
        DestinationClass::SharedExisting,
        workspace,
        &empty,
        &limitations,
    );
    let failure = apply::apply(fixture.service(), &order).expect_err("it is refused");
    assert_eq!(failure.code(), ErrorCode::InvalidArgument);
    assert!(
        failure
            .to_string()
            .contains("the preflight cannot check it"),
        "the refusal says why: {failure}"
    );
    let _ = Path::new(&path);
}

/// KR-REQ-14.25 and 14.29: a version whose working tree deleted a path carries that deletion as an
/// operation, and an apply that performs it says so rather than reporting that it applied nothing.
#[cfg(not(windows))]
#[test]
fn a_version_that_only_deletes_carries_the_deletion_as_an_operation() {
    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "deleting-source");
    std::fs::remove_file(source.join("src/lib.rs")).expect("the user deletes a tracked file");
    let source_workspace = fixture.workspace("deleting-source");
    let record = fixture.capture(source_workspace, &include_everything());
    assert!(
        record.changes.is_empty(),
        "this version holds no changed content at all"
    );

    let destination = ordinary_repository(fixture.work(), "deleting-destination");
    let workspace = fixture.workspace("deleting-destination");
    let affected = support::expectations(&destination, &["src/lib.rs"]);
    let limitations = apply::limitations(DestinationClass::SharedExisting);
    let order = support::apply_order(
        reference(&record),
        DestinationClass::SharedExisting,
        workspace,
        &affected,
        &limitations,
    );
    let result = apply::apply(fixture.service(), &order).expect("the apply runs");
    assert_eq!(result.outcome, Nullable(Some(ApplyOutcomeClass::Applied)));
    assert_eq!(result.changed_paths, vec!["src/lib.rs".to_owned()]);
    support::assert_absent(&destination.join("src/lib.rs"));
    // And a path the version does not carry at all is still refused by name.
    let order = ApplyOrder {
        paths: &["README.md".to_owned()],
        ..support::apply_order(
            reference(&record),
            DestinationClass::SharedExisting,
            workspace,
            &affected,
            &limitations,
        )
    };
    let failure = apply::apply(fixture.service(), &order).expect_err("it is refused");
    assert!(
        failure.to_string().contains("no change and no deletion"),
        "the refusal says why: {failure}"
    );
}

/// KR-REQ-14.04 and 14.29: a deletion is reverted from what the version itself holds, and a
/// deletion whose base is not file content is refused rather than written out as a regular file.
#[cfg(not(windows))]
#[test]
fn a_deletion_is_reverted_from_the_version_s_own_content() {
    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "revert-source");
    std::fs::remove_file(source.join("src/lib.rs")).expect("the user deletes a tracked file");
    let source_workspace = fixture.workspace("revert-source");
    let record = fixture.capture(source_workspace, &include_everything());

    let destination = ordinary_repository(fixture.work(), "revert-destination");
    std::fs::remove_file(destination.join("src/lib.rs")).expect("and it is gone there too");
    let workspace = fixture.workspace("revert-destination");
    let affected = support::expectations(&destination, &["src/lib.rs"]);
    let limitations = apply::limitations(DestinationClass::SharedExisting);
    let order = ApplyOrder {
        revert: true,
        ..support::apply_order(
            reference(&record),
            DestinationClass::SharedExisting,
            workspace,
            &affected,
            &limitations,
        )
    };
    let result = apply::apply(fixture.service(), &order).expect("the revert runs");
    assert_eq!(result.outcome, Nullable(Some(ApplyOutcomeClass::Applied)));
    assert_eq!(
        support::read_bytes(&destination, "src/lib.rs"),
        b"pub fn answer() -> u32 { 42 }\n",
        "the base's own content is back"
    );
}

/// KR-REQ-14.29: what the base holds for a deleted path has to be file content.
// Gated to the platforms that make a link without a privilege: creating one on Windows needs
// either developer mode or an administrator, so a host that has neither would report a failure
// about the fixture rather than about the revert this case is here to check.
#[cfg(unix)]
#[test]
fn a_deleted_link_is_never_reverted_as_a_regular_file() {
    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "link-source");
    std::os::unix::fs::symlink("README.md", source.join("shortcut")).expect("a link");
    git_raw(&source, ["add", "shortcut"]);
    git_raw(&source, ["commit", "--quiet", "-m", "a link"]);
    std::fs::remove_file(source.join("shortcut")).expect("the user deletes it");
    let source_workspace = fixture.workspace("link-source");
    let record = fixture.capture(source_workspace, &include_everything());

    let destination = ordinary_repository(fixture.work(), "link-destination");
    let workspace = fixture.workspace("link-destination");
    let affected = support::expectations(&destination, &["shortcut"]);
    let limitations = apply::limitations(DestinationClass::SharedExisting);
    let order = ApplyOrder {
        revert: true,
        ..support::apply_order(
            reference(&record),
            DestinationClass::SharedExisting,
            workspace,
            &affected,
            &limitations,
        )
    };
    let result = apply::apply(fixture.service(), &order).expect("the revert runs");
    assert_eq!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::UncertainOutcome)),
        "a revert that could not put back what the base holds is not an applied change"
    );
    assert_eq!(result.unresolved_paths, vec!["shortcut".to_owned()]);
    support::assert_absent(&destination.join("shortcut"));
}

/// KR-REQ-14.28 and 14.29: an external write between the recheck and the rename is the window this
/// host states it cannot close. The apply reports what it did, and the version it captured before
/// it is what a person recovers the overwritten content from.
#[cfg(not(windows))]
#[test]
fn a_write_in_the_window_this_host_cannot_close_is_recoverable_from_the_before_version() {
    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "window-source");
    write(&source, "README.md", "the change this apply carries\n");
    let source_workspace = fixture.workspace("window-source");
    let record = fixture.capture(source_workspace, &include_everything());

    let destination = ordinary_repository(fixture.work(), "window-destination");
    let workspace = fixture.workspace("window-destination");
    let affected = support::expectations(&destination, &["README.md"]);
    let limitations = apply::limitations(DestinationClass::SharedExisting);
    // Somebody writes the destination **after** this host's last look at it and before the rename.
    let racing = destination.clone();
    fixture.service().inject(Some(Fault {
        after_paths: usize::MAX,
        act: None,
        before_rename: Some(std::sync::Arc::new(move |path: &str| {
            if path == "README.md" {
                std::fs::write(racing.join("README.md"), b"somebody else wrote this\n")
                    .expect("the other writer writes");
            }
            true
        })),
        before_checks: None,
        trace: None,
        after_claim: None,
        refuse_staging_record: false,
        stop: false,
        detail: String::new(),
    }));
    let order = support::apply_order(
        reference(&record),
        DestinationClass::SharedExisting,
        workspace,
        &affected,
        &limitations,
    );
    let result = apply::apply(fixture.service(), &order).expect("the apply runs");
    // The rename landed. This is the stated limitation, not a defect: a recheck is not a lock.
    assert_eq!(result.outcome, Nullable(Some(ApplyOutcomeClass::Applied)));
    assert_eq!(
        support::read_bytes(&destination, "README.md"),
        b"the change this apply carries\n"
    );
    // What the other writer wrote is gone from the tree, and what was there *before the apply* is
    // recoverable, which is what this host does promise.
    let Nullable(Some(before)) = result.recovery.before_version else {
        panic!("an apply records what the destination held");
    };
    let manifest = fixture
        .service()
        .manifest(before.change_set_id, before.version)
        .expect("its manifest");
    assert_eq!(
        fixture
            .service()
            .objects()
            .get(
                manifest
                    .path("README.md")
                    .expect("it is there")
                    .content_digest
            )
            .expect("its content"),
        b"a repository\n"
    );
    assert!(
        result
            .limitations
            .iter()
            .any(|line| line.contains("does not claim to have captured every intermediate")),
        "and the answer says what it does not claim: {:?}",
        result.limitations
    );
}

/// KR-REQ-14.29: a rename that installed something other than the validated content is caught
/// rather than recorded as a success.
///
/// KR-REQ-14.28, the part about validated content: a staged copy that somebody overwrote before the
/// rename is renamed into place, and the read-back after it finds content other than the validated
/// content, so the path is left unresolved and nothing is recorded as written.
#[cfg(not(windows))]
#[test]
fn a_destination_that_does_not_hold_what_was_installed_is_never_recorded_as_written() {
    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "swapped-source");
    write(&source, "README.md", "the validated content\n");
    let source_workspace = fixture.workspace("swapped-source");
    let record = fixture.capture(source_workspace, &include_everything());

    let destination = ordinary_repository(fixture.work(), "swapped-destination");
    let workspace = fixture.workspace("swapped-destination");
    let affected = support::expectations(&destination, &["README.md"]);
    let limitations = apply::limitations(DestinationClass::SharedExisting);
    // Somebody replaces the staged copy this host is about to rename into place.
    let racing = destination.clone();
    fixture.service().inject(Some(Fault {
        after_paths: usize::MAX,
        act: None,
        before_rename: Some(std::sync::Arc::new(move |path: &str| {
            if path == "README.md" {
                let temporary = format!(
                    ".kr-apply-{}",
                    kr_changeset::objects::hex_of(kr_changeset::objects::digest_of(
                        path.as_bytes()
                    ))
                );
                std::fs::write(
                    racing.join(temporary).join("content"),
                    b"something else entirely\n",
                )
                .expect("the other writer replaces the staged copy");
            }
            true
        })),
        before_checks: None,
        trace: None,
        after_claim: None,
        refuse_staging_record: false,
        stop: false,
        detail: String::new(),
    }));
    let order = support::apply_order(
        reference(&record),
        DestinationClass::SharedExisting,
        workspace,
        &affected,
        &limitations,
    );
    let result = apply::apply(fixture.service(), &order).expect("the apply reports what happened");
    assert_ne!(result.outcome, Nullable(Some(ApplyOutcomeClass::Applied)));
    assert!(result.changed_paths.is_empty());
    assert_eq!(result.unresolved_paths, vec!["README.md".to_owned()]);
    let row = result
        .progress
        .iter()
        .find(|row| row.path == "README.md")
        .expect("the path is named");
    assert_eq!(row.state, PathProgressState::Unresolved);
    assert!(
        row.detail
            .contains("other than the content this host installed"),
        "the row says what happened: {}",
        row.detail
    );
}

/// KR-REQ-14.26 and 14.28: this host removes nothing to make room for its own staging, and a name
/// it cannot use is a path it leaves exactly as it is.
#[cfg(not(windows))]
#[test]
fn an_occupied_staging_name_is_left_alone_and_the_path_is_reported() {
    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "occupied-source");
    write(&source, "README.md", "the change\n");
    let source_workspace = fixture.workspace("occupied-source");
    let record = fixture.capture(source_workspace, &include_everything());

    let destination = ordinary_repository(fixture.work(), "occupied-destination");
    // Somebody's own file is at the name this host would stage through.
    let temporary = format!(
        ".kr-apply-{}",
        kr_changeset::objects::hex_of(kr_changeset::objects::digest_of(b"README.md"))
    );
    std::fs::write(destination.join(&temporary), b"somebody else's file\n").expect("their file");
    let workspace = fixture.workspace("occupied-destination");
    let affected = support::expectations(&destination, &["README.md"]);
    let limitations = apply::limitations(DestinationClass::SharedExisting);
    let order = support::apply_order(
        reference(&record),
        DestinationClass::SharedExisting,
        workspace,
        &affected,
        &limitations,
    );
    let result = apply::apply(fixture.service(), &order).expect("the apply reports what happened");
    assert_ne!(result.outcome, Nullable(Some(ApplyOutcomeClass::Applied)));
    assert_eq!(result.unresolved_paths, vec!["README.md".to_owned()]);
    assert_eq!(
        support::read_bytes(&destination, &temporary),
        b"somebody else's file\n",
        "nothing of theirs was removed"
    );
    assert_eq!(
        support::read_bytes(&destination, "README.md"),
        b"a repository\n",
        "and the destination is as it was"
    );
}

/// KR-REQ-14.28: a preflight returns the limitations without needing them back, which is how a
/// caller learns what it has to acknowledge.
#[cfg(not(windows))]
#[test]
fn a_preflight_returns_the_limitations_a_direct_apply_then_requires() {
    let fixture = Fixture::create();
    let path = ordinary_repository(fixture.work(), "shown");
    write(&path, "README.md", "a change\n");
    let workspace = fixture.workspace("shown");
    let record = fixture.capture(workspace, &include_everything());
    let affected = support::expectations(&path, &["README.md"]);
    let order = ApplyOrder {
        preflight_only: true,
        ..support::apply_order(
            reference(&record),
            DestinationClass::SharedExisting,
            workspace,
            &affected,
            &[],
        )
    };
    let shown =
        apply::apply(fixture.service(), &order).expect("a preflight needs no acknowledgement");
    assert_eq!(shown.outcome, Nullable(None));
    assert_eq!(
        shown.limitations,
        apply::limitations(DestinationClass::SharedExisting)
    );
    // And what it returned is exactly what the apply then accepts.
    let order = support::apply_order(
        reference(&record),
        DestinationClass::SharedExisting,
        workspace,
        &affected,
        &shown.limitations,
    );
    let applied = apply::apply(fixture.service(), &order).expect("the apply runs");
    assert_eq!(applied.outcome, Nullable(Some(ApplyOutcomeClass::Applied)));
}

/// KR-REQ-14.28 and KR-REQ-14.33: a path is content or administrative data because of the tree it
/// is being written to, not because of the tree it was captured from.
///
/// The version below holds an ordinary file of its own workspace. At the destination the same path
/// is inside that repository's own administrative data, which every capture excludes — so an apply
/// that wrote it would replace bytes neither recovery version holds. It is refused before anything
/// is read or written, and the destination is left exactly as it was.
#[cfg(not(windows))]
#[test]
fn an_apply_never_writes_what_the_destination_keeps_its_own_data_in() {
    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "ordinary-source");
    write(
        &source,
        "meta/config.worktree",
        "[remote]\n\turl = the-change\n",
    );
    let source_workspace = fixture.workspace("ordinary-source");
    let record = fixture.capture(source_workspace, &include_everything());

    // The destination keeps its own administrative data at `meta`, which is a shape Git accepts.
    let destination = ordinary_repository(fixture.work(), "split-destination");
    std::fs::rename(destination.join(".git"), destination.join("common")).expect("the shared data");
    std::fs::create_dir_all(destination.join("meta")).expect("this worktree's own");
    for name in ["HEAD", "index"] {
        let from = destination.join("common").join(name);
        if from.exists() {
            std::fs::copy(&from, destination.join("meta").join(name)).expect("its own copy");
        }
    }
    std::fs::write(destination.join("meta/commondir"), b"../common\n").expect("naming the shared");
    std::fs::write(
        destination.join("meta/config.worktree"),
        b"[remote]\n\turl = the-destination-s-own\n",
    )
    .expect("something only this worktree has");
    std::fs::write(destination.join(".git"), b"gitdir: meta\n").expect("the file that names it");

    let workspace = fixture.workspace("split-destination");
    let affected = expectations(&destination, &["meta/config.worktree"]);
    let limitations = apply::limitations(DestinationClass::SharedExisting);
    let order = support::apply_order(
        reference(&record),
        DestinationClass::SharedExisting,
        workspace,
        &affected,
        &limitations,
    );
    let refusal = apply::apply(fixture.service(), &order)
        .expect_err("an apply into a repository's own data is refused");
    assert!(
        refusal.to_string().contains("own administrative data"),
        "the refusal says what the destination keeps there: {refusal}"
    );
    assert_eq!(
        support::read_bytes(&destination, "meta/config.worktree"),
        b"[remote]\n\turl = the-destination-s-own\n",
        "and the destination holds exactly what it held"
    );
}

/// KR-REQ-14.28 and KR-REQ-14.33: the destination's own data is found by looking at the
/// destination, not at the paths a request happens to name.
///
/// Here the administrative directory belongs to a repository **beside** the path being written:
/// `vendor/inner` keeps its data at `vendor/repo-data`, so a request that names only
/// `vendor/repo-data/config.worktree` names nothing that would find the repository that owns it.
/// The apply asks the destination what it holds before it writes anything, so it finds it anyway.
#[cfg(not(windows))]
#[test]
fn an_apply_finds_the_destination_s_own_data_under_a_name_it_was_not_asked_about() {
    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "plain-source");
    write(
        &source,
        "vendor/repo-data/config.worktree",
        "[remote]\n\turl = the-change\n",
    );
    let source_workspace = fixture.workspace("plain-source");
    let record = fixture.capture(source_workspace, &include_everything());

    // The destination holds a repository whose own data is at `vendor/repo-data`, under a name
    // nothing about the request mentions.
    let destination = ordinary_repository(fixture.work(), "sibling-destination");
    let data = destination.join("vendor/repo-data");
    std::fs::create_dir_all(&data).expect("the nested repository's data");
    for name in ["HEAD", "config"] {
        let from = destination.join(".git").join(name);
        if from.exists() {
            std::fs::copy(&from, data.join(name)).expect("its own copy");
        }
    }
    std::fs::write(
        data.join("config.worktree"),
        b"[remote]\n\turl = the-destination-s-own\n",
    )
    .expect("something only that repository has");
    std::fs::create_dir_all(destination.join("vendor/inner")).expect("its tree");
    std::fs::write(
        destination.join("vendor/inner/.git"),
        b"gitdir: ../repo-data\n",
    )
    .expect("the file that names it");
    std::fs::write(
        destination.join("vendor/inner/notes.txt"),
        b"its own content\n",
    )
    .expect("a file of that repository's tree");

    let workspace = fixture.workspace("sibling-destination");
    let affected = expectations(&destination, &["vendor/repo-data/config.worktree"]);
    let limitations = apply::limitations(DestinationClass::SharedExisting);
    let order = support::apply_order(
        reference(&record),
        DestinationClass::SharedExisting,
        workspace,
        &affected,
        &limitations,
    );
    let refusal = apply::apply(fixture.service(), &order)
        .expect_err("an apply into a nested repository's own data is refused");
    assert!(
        refusal.to_string().contains("own administrative data")
            || refusal.to_string().contains("nested in it"),
        "the refusal says what is there: {refusal}"
    );
    assert_eq!(
        support::read_bytes(&destination, "vendor/repo-data/config.worktree"),
        b"[remote]\n\turl = the-destination-s-own\n",
        "and the destination holds exactly what it held"
    );
}

/// KR-REQ-14.28 and KR-REQ-14.33: the repository that owns a destination's own data can sit
/// **inside a nested repository's tree**, where nothing reads.
///
/// `vendor/inner` is a vendored repository, so no reading of the destination looks inside it, and
/// the repository at `vendor/inner/child` keeps its data at `vendor/repo-data` — an ordinary
/// directory of the destination to every other part of this host. Discovery goes where content
/// reading stops, so the apply finds what is there before it writes anything.
#[cfg(not(windows))]
#[test]
fn an_apply_finds_the_data_of_a_repository_inside_a_nested_one() {
    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "deep-source");
    write(
        &source,
        "vendor/repo-data/config.worktree",
        "[remote]\n\turl = the-change\n",
    );
    let source_workspace = fixture.workspace("deep-source");
    let record = fixture.capture(source_workspace, &include_everything());

    // The destination holds a vendored repository, and inside **its** tree a repository whose own
    // data is `vendor/repo-data`.
    let destination = ordinary_repository(fixture.work(), "deep-destination");
    let data = destination.join("vendor/repo-data");
    std::fs::create_dir_all(&data).expect("the nested repository's data");
    for name in ["HEAD", "config"] {
        let from = destination.join(".git").join(name);
        if from.exists() {
            std::fs::copy(&from, data.join(name)).expect("its own copy");
        }
    }
    std::fs::write(
        data.join("config.worktree"),
        b"[remote]\n\turl = the-destination-s-own\n",
    )
    .expect("something only that repository has");
    let nested = destination.join("vendor/inner");
    std::fs::create_dir_all(&nested).expect("the vendored repository's tree");
    git_raw(&nested, ["init", "--initial-branch=main"]);
    let child = nested.join("child");
    std::fs::create_dir_all(&child).expect("the tree of the repository inside it");
    std::fs::write(child.join(".git"), b"gitdir: ../../repo-data\n")
        .expect("the file that names where its data is");
    std::fs::write(child.join("notes.txt"), b"its own content\n").expect("a file of its tree");

    let workspace = fixture.workspace("deep-destination");
    let affected = expectations(&destination, &["vendor/repo-data/config.worktree"]);
    let limitations = apply::limitations(DestinationClass::SharedExisting);
    let order = support::apply_order(
        reference(&record),
        DestinationClass::SharedExisting,
        workspace,
        &affected,
        &limitations,
    );
    let refusal = apply::apply(fixture.service(), &order)
        .expect_err("an apply into that repository's own data is refused");
    assert!(
        refusal.to_string().contains("own administrative data")
            || refusal.to_string().contains("nested in it"),
        "the refusal says what is there: {refusal}"
    );
    assert_eq!(
        support::read_bytes(&destination, "vendor/repo-data/config.worktree"),
        b"[remote]\n\turl = the-destination-s-own\n",
        "and the destination holds exactly what it held"
    );
}

/// KR-REQ-14.28 and KR-REQ-14.33: the repository that owns a destination's data can be at
/// the other end of a **link**, with its tree outside the destination altogether.
///
/// Gated to the platforms that make a link without a privilege, for the reason the case above
/// gives.
#[cfg(unix)]
#[test]
fn an_apply_finds_the_data_of_a_repository_a_link_names() {
    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "linked-source");
    write(
        &source,
        "vendor/repo-data/config.worktree",
        "[remote]\n\turl = the-change\n",
    );
    let source_workspace = fixture.workspace("linked-source");
    let record = fixture.capture(source_workspace, &include_everything());

    // The destination holds a vendored repository, and inside its tree a link naming a repository
    // whose own tree is elsewhere and whose data is `vendor/repo-data` here.
    let destination = ordinary_repository(fixture.work(), "linked-destination");
    let data = destination.join("vendor/repo-data");
    std::fs::create_dir_all(&data).expect("the other repository's data");
    for name in ["HEAD", "config"] {
        let from = destination.join(".git").join(name);
        if from.exists() {
            std::fs::copy(&from, data.join(name)).expect("its own copy");
        }
    }
    std::fs::write(
        data.join("config.worktree"),
        b"[remote]\n\turl = the-destination-s-own\n",
    )
    .expect("something only that repository has");
    let nested = destination.join("vendor/inner");
    std::fs::create_dir_all(&nested).expect("the vendored repository's tree");
    git_raw(&nested, ["init", "--initial-branch=main"]);
    let outside = fixture.work().join("linked-elsewhere/child");
    std::fs::create_dir_all(&outside).expect("a tree of its own");
    let named = std::fs::canonicalize(&data).expect("the name with nothing to resolve");
    std::fs::write(
        outside.join(".git"),
        format!("gitdir: {}\n", named.display()).as_bytes(),
    )
    .expect("the file that names where its data is");
    let target = std::fs::canonicalize(&outside).expect("the target with nothing to resolve");
    std::os::unix::fs::symlink(&target, nested.join("child")).expect("the link that names it");

    let workspace = fixture.workspace("linked-destination");
    let affected = expectations(&destination, &["vendor/repo-data/config.worktree"]);
    let limitations = apply::limitations(DestinationClass::SharedExisting);
    let order = support::apply_order(
        reference(&record),
        DestinationClass::SharedExisting,
        workspace,
        &affected,
        &limitations,
    );
    let refusal = apply::apply(fixture.service(), &order)
        .expect_err("an apply into that repository's own data is refused");
    assert!(
        refusal.to_string().contains("own administrative data")
            || refusal.to_string().contains("nested in it"),
        "the refusal says what is there: {refusal}"
    );
    assert_eq!(
        support::read_bytes(&destination, "vendor/repo-data/config.worktree"),
        b"[remote]\n\turl = the-destination-s-own\n",
        "and the destination holds exactly what it held"
    );
}

/// KR-REQ-14.28 and KR-REQ-14.33: the repository that owns a destination's data can have
/// its tree **inside the destination repository's own data**, where nothing is captured from.
#[cfg(not(windows))]
#[test]
fn an_apply_finds_the_data_of_a_repository_inside_its_own_data() {
    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "inside-source");
    write(
        &source,
        "vendor/repo-data/config.worktree",
        "[remote]\n\turl = the-change\n",
    );
    let source_workspace = fixture.workspace("inside-source");
    let record = fixture.capture(source_workspace, &include_everything());

    let destination = ordinary_repository(fixture.work(), "inside-destination");
    let data = destination.join("vendor/repo-data");
    std::fs::create_dir_all(&data).expect("the other repository's data");
    for name in ["HEAD", "config"] {
        let from = destination.join(".git").join(name);
        if from.exists() {
            std::fs::copy(&from, data.join(name)).expect("its own copy");
        }
    }
    std::fs::write(
        data.join("config.worktree"),
        b"[remote]\n\turl = the-destination-s-own\n",
    )
    .expect("something only that repository has");
    // Its tree is kept inside the destination repository's own data, which nothing reads.
    let inside = destination.join(".git/checkout");
    std::fs::create_dir_all(&inside).expect("a tree inside the data");
    std::fs::write(inside.join(".git"), b"gitdir: ../../vendor/repo-data\n")
        .expect("the file that names where its data is");

    let workspace = fixture.workspace("inside-destination");
    let affected = expectations(&destination, &["vendor/repo-data/config.worktree"]);
    let limitations = apply::limitations(DestinationClass::SharedExisting);
    let order = support::apply_order(
        reference(&record),
        DestinationClass::SharedExisting,
        workspace,
        &affected,
        &limitations,
    );
    let refusal = apply::apply(fixture.service(), &order)
        .expect_err("an apply into that repository's own data is refused");
    assert!(
        refusal.to_string().contains("own administrative data")
            || refusal.to_string().contains("nested in it"),
        "the refusal says what is there: {refusal}"
    );
    assert_eq!(
        support::read_bytes(&destination, "vendor/repo-data/config.worktree"),
        b"[remote]\n\turl = the-destination-s-own\n",
        "and the destination holds exactly what it held"
    );
}

/// Returns a group this host belongs to that is not the one the named file already has, or why
/// there is none.
///
/// A host that belongs to one group only cannot be asked to move a file between two, and the case
/// that needs one fails and says so rather than passing without having checked anything.
#[cfg(unix)]
fn another_group_of_this_host(path: &Path) -> Result<u32, String> {
    use std::os::unix::fs::MetadataExt as _;

    let own = std::fs::metadata(path)
        .map_err(|error| format!("{} could not be described: {error}", path.display()))?
        .gid();
    let listed = std::process::Command::new("id")
        .arg("-G")
        .output()
        .map_err(|error| format!("`id -G` could not be run: {error}"))?;
    if !listed.status.success() {
        return Err(format!("`id -G` answered {}", listed.status));
    }
    String::from_utf8_lossy(&listed.stdout)
        .split_whitespace()
        .filter_map(|group| group.parse::<u32>().ok())
        .find(|group| *group != own)
        .ok_or_else(|| format!("this account belongs to group {own} and no other"))
}

/// KR-REQ-14.29: a direct apply carries the group the destination belongs to.
///
/// The group is half of what a list and a mode both speak about: the middle digit of a mode and
/// every row of a list that names no user apply to whichever group the file belongs to. Publishing
/// the same bits under another group would hand the file to other people while the protection read
/// back looked identical, so the apply carries the group across or leaves the path alone.
///
/// Gated to the platforms that have one: a Windows object belongs to a single account, which the
/// Windows cases below carry and check in its place.
#[cfg(unix)]
#[test]
fn a_direct_apply_carries_the_group_the_destination_belongs_to() {
    use std::os::unix::fs::MetadataExt as _;

    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "group-source");
    write_bytes(&source, "README.md", b"updated content\n");
    let source_workspace = fixture.workspace("group-source");
    let record = fixture.capture(source_workspace, &include_everything());

    let destination = ordinary_repository(fixture.work(), "group-destination");
    let readme_path = destination.join("README.md");
    let group = another_group_of_this_host(&readme_path).unwrap_or_else(|reason| {
        panic!("an apply across two groups needs two, so this check cannot run here: {reason}")
    });
    std::os::unix::fs::chown(&readme_path, None, Some(group)).unwrap_or_else(|error| {
        panic!(
            "this host may not move a file into its group {group}, so this check cannot run \
             here: {error}"
        )
    });

    let workspace = fixture.workspace("group-destination");
    let affected = expectations(&destination, &["README.md"]);
    let limitations = apply::limitations(DestinationClass::SharedExisting);
    let order = support::apply_order(
        reference(&record),
        DestinationClass::SharedExisting,
        workspace,
        &affected,
        &limitations,
    );
    let result = apply::apply(fixture.service(), &order).expect("the apply runs");
    assert_eq!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::Applied)),
        "{}: {:?}",
        result.detail,
        result.progress
    );
    assert_eq!(
        support::read_bytes(&destination, "README.md"),
        b"updated content\n"
    );
    assert_eq!(
        std::fs::metadata(&readme_path)
            .expect("reads the published file")
            .gid(),
        group,
        "the published file belongs to the group the destination did"
    );
}

/// Applies one path of a source tree over a destination tree and returns what the apply reported.
///
/// It fails where this host does not run a repository tool at all, which is the case on Windows
/// today: its application container cannot keep a repository from being executed from, so the
/// boundary refuses every invocation rather than claiming a guarantee it does not hold. The cases
/// that call this are left out of an ordinary run for that reason, rather than passing without
/// having checked anything.
#[cfg(windows)]
fn apply_readme(
    fixture: &Fixture,
    source: &Path,
    destination_name: &str,
) -> kr_protocol::changeset::DiffApplyResult {
    let source_name = source
        .file_name()
        .expect("the source has a name")
        .to_str()
        .expect("its name is text");
    let source_project = fixture
        .try_adopt(source_name)
        .unwrap_or_else(|refusal| no_repository_tool_here(&refusal));
    let source_workspace = fixture.shared_workspace(source_project, source_name);
    let record = fixture.capture(source_workspace, &include_everything());
    let destination = fixture.work().join(destination_name);
    let destination_project = fixture
        .try_adopt(destination_name)
        .expect("the destination is adopted where the source was");
    let workspace = fixture.shared_workspace(destination_project, destination_name);
    let affected = expectations(&destination, &["README.md"]);
    let limitations = apply::limitations(DestinationClass::SharedExisting);
    let order = support::apply_order(
        reference(&record),
        DestinationClass::SharedExisting,
        workspace,
        &affected,
        &limitations,
    );
    apply::apply(fixture.service(), &order).expect("the apply runs")
}

/// Ends a case that needs a checkout on a host that runs no repository tool, as a failure.
#[cfg(windows)]
fn no_repository_tool_here(refusal: &str) -> ! {
    panic!("this host runs no repository tool, so this check cannot run here: {refusal}")
}

/// KR-REQ-14.29: a destination whose whole list comes from the directory above it is published
/// exactly as it was, and the apply invents no difference.
///
/// The copy a replacement stages is made inside a directory this host creates in the same
/// directory, and an entry that attaches to every file below that directory reaches the copy
/// through it. Nothing has to be written, and the read-back has to agree.
#[cfg(windows)]
#[test]
#[ignore = "needs a repository tool, which the repository boundary on Windows refuses to run, so no host runs it yet; run it with --ignored on a Windows host whose boundary runs one"]
fn a_windows_apply_leaves_an_inherited_list_exactly_as_it_was() {
    let fixture = Fixture::create();
    if let Some(refusal) = fixture.repository_tool_refusal() {
        no_repository_tool_here(&refusal);
    }
    let source = ordinary_repository(fixture.work(), "inherit-source");
    write_bytes(&source, "README.md", b"content under an inherited list\n");

    let destination = ordinary_repository(fixture.work(), "inherit-destination");
    let account = account_of(
        fixture.service().environment_id(),
        &destination.join("README.md"),
    )
    .expect("the destination belongs to an account");
    // An entry on the directory that attaches to every file in it, including the one already there
    // and the copy the apply is about to stage beside it.
    write_a_list(
        &destination,
        Some(&kr_transfer::WindowsAcl::new(
            false,
            vec![kr_transfer::AclEntry::new(
                0,
                OBJECT_INHERIT,
                FILE_ALL_ACCESS,
                account.clone(),
            )],
            Vec::new(),
        )),
    )
    .expect("the directory takes an inheritable entry");

    let environment = fixture.service().environment_id();
    let before = read_whole_list(environment, &destination.join("README.md"));
    assert!(
        !before.is_protected(),
        "a destination that inherits its list is not protected"
    );
    assert!(
        before.explicit().is_empty(),
        "and carries no entry of its own: {before:?}"
    );
    assert!(
        !before.inherited().is_empty(),
        "what it has comes from the directory above it"
    );

    let result = apply_readme(&fixture, &source, "inherit-destination");
    assert_eq!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::Applied)),
        "{}: {:?}",
        result.detail,
        result.progress
    );
    assert_eq!(
        support::read_bytes(&destination, "README.md"),
        b"content under an inherited list\n"
    );
    let after = read_whole_list(environment, &destination.join("README.md"));
    assert_eq!(
        after, before,
        "the published file carries what the destination carried"
    );
    assert_eq!(
        after.inherited(),
        before.inherited(),
        "and what it takes from the directory above it is unchanged"
    );
    assert_eq!(
        account_of(environment, &destination.join("README.md")).expect("it still belongs to one"),
        account,
        "and belongs to the same account"
    );
}

/// KR-REQ-14.29: a destination's own entries are what a replacement publishes, and a protected
/// destination stays protected rather than acquiring the directory's inheritable entries.
#[cfg(windows)]
#[test]
#[ignore = "needs a repository tool, which the repository boundary on Windows refuses to run, so no host runs it yet; run it with --ignored on a Windows host whose boundary runs one"]
fn a_windows_apply_publishes_the_destination_s_own_list_and_not_the_directory_s() {
    let fixture = Fixture::create();
    if let Some(refusal) = fixture.repository_tool_refusal() {
        no_repository_tool_here(&refusal);
    }
    let source = ordinary_repository(fixture.work(), "own-list-source");
    write_bytes(&source, "README.md", b"content under its own list\n");

    let destination = ordinary_repository(fixture.work(), "own-list-destination");
    let environment = fixture.service().environment_id();
    let readme = destination.join("README.md");
    let account = account_of(environment, &readme).expect("the destination belongs to an account");
    // The directory grants one thing to every file in it, and the destination says another about
    // itself, protected so that nothing above it widens what it says.
    write_a_list(
        &destination,
        Some(&kr_transfer::WindowsAcl::new(
            false,
            vec![kr_transfer::AclEntry::new(
                0,
                OBJECT_INHERIT,
                FILE_GENERIC_READ,
                account.clone(),
            )],
            Vec::new(),
        )),
    )
    .expect("the directory takes an inheritable entry");
    give_an_access_control_list(environment, &readme).expect("the destination takes its own list");

    let before = read_whole_list(environment, &readme);
    assert!(before.is_protected(), "the destination's list is protected");
    assert_eq!(
        before.explicit().len(),
        2,
        "both of its own entries: {before:?}"
    );
    assert!(
        before.inherited().is_empty(),
        "a protected list takes nothing from the directory above it"
    );

    let result = apply_readme(&fixture, &source, "own-list-destination");
    assert_eq!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::Applied)),
        "{}: {:?}",
        result.detail,
        result.progress
    );
    assert_eq!(
        support::read_bytes(&destination, "README.md"),
        b"content under its own list\n"
    );
    let after = read_whole_list(environment, &readme);
    assert!(
        after.is_protected(),
        "the published file is still protected"
    );
    assert!(
        after.inherited().is_empty(),
        "and did not acquire the directory's inheritable entry: {after:?}"
    );
    assert_eq!(
        after, before,
        "it carries exactly the list the destination had"
    );
}

/// KR-REQ-14.29: a destination this host cannot carry the protection of is left exactly as it was.
///
/// A read-only object on this platform is one a rename cannot replace, and one whose staged copy
/// this host could not remove again if anything later refused. The path is reported unresolved and
/// the destination keeps the bytes it had.
#[cfg(windows)]
#[test]
#[ignore = "needs a repository tool, which the repository boundary on Windows refuses to run, so no host runs it yet; run it with --ignored on a Windows host whose boundary runs one"]
fn an_apply_to_a_read_only_windows_destination_leaves_it_exactly_as_it_was() {
    let fixture = Fixture::create();
    if let Some(refusal) = fixture.repository_tool_refusal() {
        no_repository_tool_here(&refusal);
    }
    let source = ordinary_repository(fixture.work(), "read-only-source");
    write_bytes(&source, "README.md", b"content that is not published\n");

    let destination = ordinary_repository(fixture.work(), "read-only-destination");
    let readme = destination.join("README.md");
    let held = std::fs::read(&readme).expect("what the destination holds");
    let mut permissions = std::fs::metadata(&readme)
        .expect("reads the destination")
        .permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&readme, permissions).expect("the destination is made read-only");

    let result = apply_readme(&fixture, &source, "read-only-destination");
    assert_ne!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::Applied)),
        "a destination whose protection cannot be carried is not replaced"
    );
    assert_eq!(result.unresolved_paths, vec!["README.md".to_owned()]);
    let row = result
        .progress
        .iter()
        .find(|row| row.path == "README.md")
        .expect("the path is named");
    assert_eq!(row.state, PathProgressState::Unresolved);
    assert_eq!(
        std::fs::read(&readme).expect("the destination is still there"),
        held,
        "and holds exactly what it held"
    );
    assert!(
        std::fs::metadata(&readme)
            .expect("reads it again")
            .permissions()
            .readonly(),
        "still read-only"
    );
}

/// KR-REQ-14.29: the entries of a Windows directory's list that a copy staged inside a directory
/// made there never receives are told apart by their inheritance flags alone.
///
/// An entry marked for the objects directly inside a directory (object-inherit, 0x01) and not to
/// propagate (no-propagate, 0x04) reaches a file made in that directory and not a file made inside
/// a directory made there, which is where an apply stages its copy. Container-inherit (0x02),
/// inherit-only (0x08), the inherited bit (0x10) and the audit bits change nothing. The vectors are
/// golden: each byte below is a flag byte an entry can hold, and the answer is the one the
/// platform's own inheritance rules give. This case needs no checkout and runs on every host.
#[test]
fn non_propagating_entries_are_told_apart_by_their_flags() {
    // Every byte from 0x00 to 0x0f: an entry is refused when it holds both object-inherit and
    // no-propagate, whatever else it holds. 0x09 is the byte the authority suite plants for an
    // entry that only the objects inside a directory receive.
    for flags in 0x00_u8..=0x0f {
        let refused = matches!(flags, 0x05 | 0x07 | 0x0d | 0x0f);
        let expected: Vec<usize> = if refused { vec![0] } else { Vec::new() };
        assert_eq!(
            kr_transfer::non_propagating_entries(&[flags]),
            expected,
            "an entry with flags {flags:#04x}"
        );
    }
    // The inherited bit is ignored: an entry read off an object that inherited it answers as the
    // entry it came from does.
    assert!(
        kr_transfer::non_propagating_entries(&[0x11]).is_empty(),
        "0x11 is 0x01 with the inherited bit"
    );
    assert_eq!(
        kr_transfer::non_propagating_entries(&[0x15]),
        vec![0],
        "0x15 is 0x05 with the inherited bit"
    );
    // The audit bits are ignored.
    assert_eq!(
        kr_transfer::non_propagating_entries(&[0xc5]),
        vec![0],
        "0xc5 is 0x05 with both audit bits"
    );
    // A list answers the positions of its refused entries, in the order they were read.
    assert!(
        kr_transfer::non_propagating_entries(&[]).is_empty(),
        "an empty list has none"
    );
    assert_eq!(
        kr_transfer::non_propagating_entries(&[0x01, 0x05, 0x02, 0x07]),
        vec![1, 3],
        "the second and the fourth entry are the ones that do not propagate"
    );
}

/// KR-REQ-14.29: an apply to a directory that holds an entry marked not to propagate is refused by
/// name before any write, and the same destination with an entry that propagates is applied.
///
/// The copy an apply stages is made inside a directory this host makes in the destination's
/// directory. An entry that reaches the objects directly inside the directory and is not handed on
/// reaches the destination and never the copy, so a rename would publish the file without it, and
/// neither comparison would see the difference. The apply is refused instead: its error is the
/// unsupported-capability one, it names the path and the class of the entry and not the account or
/// the rights, and it asks for no claim, makes no record and leaves no staging directory.
#[cfg(windows)]
#[test]
#[ignore = "needs a repository tool, which the repository boundary on Windows refuses to run, so no host runs it yet; run it with --ignored on a Windows host whose boundary runs one"]
fn an_apply_to_a_directory_with_non_propagating_entries_is_refused_before_any_write() {
    let fixture = Fixture::create();
    if let Some(refusal) = fixture.repository_tool_refusal() {
        no_repository_tool_here(&refusal);
    }
    let source = ordinary_repository(fixture.work(), "no-propagate-source");
    write_bytes(&source, "README.md", b"content that is not published yet\n");
    let source_project = fixture
        .try_adopt("no-propagate-source")
        .unwrap_or_else(|refusal| no_repository_tool_here(&refusal));
    let source_workspace = fixture.shared_workspace(source_project, "no-propagate-source");
    let record = fixture.capture(source_workspace, &include_everything());

    let destination = ordinary_repository(fixture.work(), "no-propagate-destination");
    let environment = fixture.service().environment_id();
    let account = account_of(environment, &destination.join("README.md"))
        .expect("the destination belongs to an account");
    // One entry on the destination's directory that the files directly in it receive and that goes
    // no further, which is the entry the copy staged inside a directory made there would miss.
    let entry_with = |flags: u8| {
        kr_transfer::WindowsAcl::new(
            false,
            vec![kr_transfer::AclEntry::new(
                0,
                flags,
                FILE_ALL_ACCESS,
                account.clone(),
            )],
            Vec::new(),
        )
    };
    write_a_list(
        &destination,
        Some(&entry_with(OBJECT_INHERIT | NO_PROPAGATE_INHERIT)),
    )
    .expect("the directory takes an entry that does not propagate");
    let destination_project = fixture
        .try_adopt("no-propagate-destination")
        .expect("the destination is adopted where the source was");
    let workspace = fixture.shared_workspace(destination_project, "no-propagate-destination");
    let held = support::read_bytes(&destination, "README.md");
    let affected = expectations(&destination, &["README.md"]);
    let limitations = apply::limitations(DestinationClass::SharedExisting);
    let order = support::apply_order(
        reference(&record),
        DestinationClass::SharedExisting,
        workspace,
        &affected,
        &limitations,
    );
    let action = order.action_id;
    let claim = RecordingClaim::default();
    let order = ApplyOrder {
        claim: Some(&claim),
        ..order
    };

    let failure = apply::apply(fixture.service(), &order)
        .expect_err("an apply into a directory that holds an entry that does not propagate");
    assert_eq!(
        failure.code(),
        ErrorCode::UnsupportedCapability,
        "{failure}"
    );
    let said = failure.to_string();
    assert!(
        said.contains("README.md"),
        "the refusal names the path it would have written: {said}"
    );
    assert!(
        said.contains(DOES_NOT_PROPAGATE_TEXT),
        "it is the refusal of an entry that does not propagate, not of a directory that could not \
         be read: {said}"
    );
    let account_text = account.to_string();
    assert!(
        !account_text.is_empty(),
        "the account has a name to look for"
    );
    assert!(
        !said.contains(&account_text)
            && !said
                .to_lowercase()
                .contains(&format!("{FILE_ALL_ACCESS:x}"))
            && !said.contains(&FILE_ALL_ACCESS.to_string()),
        "it names the class of the entry and neither the account nor its rights: {said}"
    );
    assert!(!claim.taken(), "a refused apply never asks for the claim");
    assert_eq!(
        support::read_bytes(&destination, "README.md"),
        held,
        "the destination holds the bytes it held"
    );
    assert!(
        apply::read_apply(fixture.service(), action).is_err(),
        "a refused apply leaves no apply record"
    );
    assert!(
        std::fs::read_dir(&destination)
            .expect("the destination's directory is readable")
            .all(|entry| !entry
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .starts_with(".kr-apply-")),
        "no staging directory stands in the destination's directory"
    );

    // The control: the same destination, with an entry that the staging directory hands on to the
    // copy, is applied and the content is published.
    write_a_list(&destination, Some(&entry_with(OBJECT_INHERIT)))
        .expect("the directory takes an entry that propagates");
    let affected = expectations(&destination, &["README.md"]);
    let order = support::apply_order(
        reference(&record),
        DestinationClass::SharedExisting,
        workspace,
        &affected,
        &limitations,
    );
    let result = apply::apply(fixture.service(), &order).expect("the control apply runs");
    assert_eq!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::Applied)),
        "{}: {:?}",
        result.detail,
        result.progress
    );
    assert_eq!(
        support::read_bytes(&destination, "README.md"),
        b"content that is not published yet\n",
        "an entry that propagates does not stop the content from being published"
    );
}

/// KR-REQ-14.29: the refusal reads the directory a file is published into, at whatever depth that
/// is, and no other.
///
/// An entry marked not to propagate on the work tree's root reaches the files made directly in the
/// root and nothing inside a directory made there, so a file published into `src` does not miss
/// it and the apply goes ahead. The same entry on `src` itself is the one a file published there
/// would miss, and the apply is refused by the path it would have written. The same holds two
/// levels down, for `a/b/c.txt` and the entry on `a/b`. A path whose directory is not there yet is
/// not refused, though the root holds such an entry: a directory the apply makes carries none.
///
/// This case was added for coverage of the descent and was never red at a commit of its own.
#[cfg(windows)]
#[test]
#[ignore = "needs a repository tool, which the repository boundary on Windows refuses to run, so no host runs it yet; run it with --ignored on a Windows host whose boundary runs one"]
fn the_refusal_reads_the_directory_a_file_is_published_into_and_no_other() {
    let fixture = Fixture::create();
    if let Some(refusal) = fixture.repository_tool_refusal() {
        no_repository_tool_here(&refusal);
    }
    let source = ordinary_repository(fixture.work(), "nested-source");
    write_bytes(&source, "src/lib.rs", b"pub fn answer() -> u32 { 43 }\n");
    write_bytes(&source, "a/b/c.txt", b"two levels down\n");
    write_bytes(
        &source,
        "fresh/inner/new.txt",
        b"a directory that is not there yet\n",
    );
    let source_project = fixture
        .try_adopt("nested-source")
        .unwrap_or_else(|refusal| no_repository_tool_here(&refusal));
    let source_workspace = fixture.shared_workspace(source_project, "nested-source");
    let record = fixture.capture(source_workspace, &include_everything());

    let destination = ordinary_repository(fixture.work(), "nested-destination");
    write_bytes(&destination, "a/b/c.txt", b"held two levels down\n");
    let account = account_of(
        fixture.service().environment_id(),
        &destination.join("README.md"),
    )
    .expect("the destination belongs to an account");
    let entry_with = |flags: u8| {
        kr_transfer::WindowsAcl::new(
            false,
            vec![kr_transfer::AclEntry::new(
                0,
                flags,
                FILE_ALL_ACCESS,
                account.clone(),
            )],
            Vec::new(),
        )
    };
    let not_propagating = OBJECT_INHERIT | NO_PROPAGATE_INHERIT;
    write_a_list(&destination.join("src"), Some(&entry_with(not_propagating)))
        .expect("the directory the file is published into takes an entry that does not propagate");
    let destination_project = fixture
        .try_adopt("nested-destination")
        .expect("the destination is adopted where the source was");
    let workspace = fixture.shared_workspace(destination_project, "nested-destination");
    let held = support::read_bytes(&destination, "src/lib.rs");
    let limitations = apply::limitations(DestinationClass::SharedExisting);

    let affected = expectations(&destination, &["src/lib.rs"]);
    let order = support::apply_order(
        reference(&record),
        DestinationClass::SharedExisting,
        workspace,
        &affected,
        &limitations,
    );
    let claim = RecordingClaim::default();
    let order = ApplyOrder {
        claim: Some(&claim),
        ..order
    };
    let failure = apply::apply(fixture.service(), &order)
        .expect_err("an apply into a directory that holds an entry that does not propagate");
    assert_eq!(
        failure.code(),
        ErrorCode::UnsupportedCapability,
        "{failure}"
    );
    assert!(
        failure.to_string().contains("src/lib.rs"),
        "the refusal names the path it would have written: {failure}"
    );
    assert!(
        failure.to_string().contains(DOES_NOT_PROPAGATE_TEXT),
        "it is the refusal of an entry that does not propagate, not of a directory that could not \
         be read: {failure}"
    );
    assert!(!claim.taken(), "a refused apply never asks for the claim");
    assert_eq!(
        support::read_bytes(&destination, "src/lib.rs"),
        held,
        "the destination holds the bytes it held"
    );

    // The control: the entry is taken off `src` and put on the root, where it reaches the files
    // made in the root and nothing inside `src`, so the same apply publishes.
    write_a_list(&destination.join("src"), None).expect("the directory's own entry is taken off");
    write_a_list(&destination, Some(&entry_with(not_propagating)))
        .expect("the root takes the entry that does not propagate");
    let affected = expectations(&destination, &["src/lib.rs"]);
    let order = support::apply_order(
        reference(&record),
        DestinationClass::SharedExisting,
        workspace,
        &affected,
        &limitations,
    );
    let result = apply::apply(fixture.service(), &order).expect("the control apply runs");
    assert_eq!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::Applied)),
        "{}: {:?}",
        result.detail,
        result.progress
    );
    assert_eq!(
        support::read_bytes(&destination, "src/lib.rs"),
        b"pub fn answer() -> u32 { 43 }\n",
        "an entry on the root does not stand in the way of a file published into `src`"
    );

    // Two levels down: the entry on `a/b` is the one a file published into `a/b` would miss, and
    // the refusal names that file's path.
    let apply_path = |path: &str, claim: &RecordingClaim| {
        let affected = expectations(&destination, &[path]);
        let order = support::apply_order(
            reference(&record),
            DestinationClass::SharedExisting,
            workspace,
            &affected,
            &limitations,
        );
        let order = ApplyOrder {
            claim: Some(claim),
            ..order
        };
        apply::apply(fixture.service(), &order)
    };
    write_a_list(&destination.join("a/b"), Some(&entry_with(not_propagating)))
        .expect("the directory two levels down takes an entry that does not propagate");
    let claim = RecordingClaim::default();
    let failure = apply_path("a/b/c.txt", &claim)
        .expect_err("an apply into a directory two levels down that holds such an entry");
    assert_eq!(
        failure.code(),
        ErrorCode::UnsupportedCapability,
        "{failure}"
    );
    let said = failure.to_string();
    assert!(
        said.contains("a/b/c.txt") && said.contains(DOES_NOT_PROPAGATE_TEXT),
        "the refusal names the path and the class of the entry two levels down: {said}"
    );
    assert!(!claim.taken(), "a refused apply never asks for the claim");
    assert_eq!(
        support::read_bytes(&destination, "a/b/c.txt"),
        b"held two levels down\n",
        "the destination holds the bytes it held"
    );
    // The control: with the entry taken off `a/b` the same apply publishes.
    write_a_list(&destination.join("a/b"), None).expect("the directory's own entry is taken off");
    let claim = RecordingClaim::default();
    let result = apply_path("a/b/c.txt", &claim).expect("the control apply runs");
    assert_eq!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::Applied)),
        "{}: {:?}",
        result.detail,
        result.progress
    );
    assert!(claim.taken(), "an apply that goes ahead asks for the claim");
    assert_eq!(
        support::read_bytes(&destination, "a/b/c.txt"),
        b"two levels down\n",
        "the file two levels down is published once its directory holds no such entry"
    );

    // A path whose directory is not there yet: the root still holds the entry that does not
    // propagate, and the directories this apply makes carry none, so nothing is refused.
    let claim = RecordingClaim::default();
    let result = apply_path("fresh/inner/new.txt", &claim)
        .expect("an apply into directories that are not there yet runs");
    assert_eq!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::Applied)),
        "{}: {:?}",
        result.detail,
        result.progress
    );
    assert_eq!(
        support::read_bytes(&destination, "fresh/inner/new.txt"),
        b"a directory that is not there yet\n",
        "a directory that is not there is made and the file is published into it"
    );
}

/// Reads the whole list an object carries, its own entries and its inherited ones alike.
#[cfg(windows)]
fn read_whole_list(
    environment: kr_protocol::ids::EnvironmentId,
    path: &Path,
) -> kr_transfer::WindowsAcl {
    use std::os::windows::fs::OpenOptionsExt as _;
    use std::os::windows::io::AsHandle as _;

    let _ = environment;
    let mut options = std::fs::OpenOptions::new();
    options.read(true).access_mode(FILE_GENERIC_READ);
    if path.is_dir() {
        options.custom_flags(BACKUP_SEMANTICS);
    }
    let handle = options.open(path).expect("the object opens for reading");
    kr_transfer::read_access_control(handle.as_handle()).expect("its list is read")
}

/// The single-component name of the directory one destination path is staged through, which is the
/// same name every time that path is applied.
fn staged_entry(path: &str) -> String {
    format!(
        ".kr-apply-{}",
        kr_changeset::objects::hex_of(kr_changeset::objects::digest_of(path.as_bytes()))
    )
}

/// Stops one apply inside the window between staging a path and publishing it, and returns the
/// action it was performed under.
fn stopped_between_staging_and_publishing(
    fixture: &Fixture,
    destination: &Path,
    workspace: kr_protocol::ids::WorkspaceId,
    record: &kr_protocol::changeset::ChangeSetVersionRecord,
) -> kr_protocol::ids::ActionId {
    let affected = expectations(destination, &["README.md"]);
    let limitations = apply::limitations(DestinationClass::SharedExisting);
    fixture.service().inject(Some(Fault {
        after_paths: usize::MAX,
        act: None,
        before_rename: Some(std::sync::Arc::new(|path: &str| path != "README.md")),
        before_checks: None,
        trace: None,
        after_claim: None,
        refuse_staging_record: false,
        stop: false,
        detail: "the daemon stopped between staging this path and publishing it".to_owned(),
    }));
    let order = support::apply_order(
        reference(record),
        DestinationClass::SharedExisting,
        workspace,
        &affected,
        &limitations,
    );
    let action = order.action_id;
    let failure = apply::apply(fixture.service(), &order).expect_err("the apply is stopped");
    assert_eq!(failure.code(), ErrorCode::OutcomeUnknown);
    fixture.service().inject(None);
    action
}

/// KR-REQ-14.28: a crash between staging a destination path and publishing it leaves a temporary
/// beside the destination, the journal names it, and the recovery that follows takes away that
/// object and nothing else.
#[cfg(not(windows))]
#[test]
fn a_crash_between_staging_and_publishing_is_cleared_up_by_the_recovery() {
    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "staged-source");
    write(&source, "README.md", "the change\n");
    let source_workspace = fixture.workspace("staged-source");
    let record = fixture.capture(source_workspace, &include_everything());

    let destination = ordinary_repository(fixture.work(), "staged-destination");
    let workspace = fixture.workspace("staged-destination");
    let action = stopped_between_staging_and_publishing(&fixture, &destination, workspace, &record);

    // The temporary really is beside the destination, under the name that path is always staged
    // through, and the destination itself is untouched.
    let entry = staged_entry("README.md");
    assert!(
        destination.join(&entry).is_dir(),
        "the staging directory is there, waiting for a rename that never happened"
    );
    assert_eq!(
        support::read_bytes(&destination, &format!("{entry}/content")),
        b"the change\n",
        "and the staged copy is inside it"
    );
    assert_eq!(
        support::read_bytes(&destination, "README.md"),
        b"a repository\n",
        "and nothing was published"
    );

    // A replacement service reads an apply nobody decided, and the journal names what it left.
    let replacement = fixture.reopen();
    let open = apply::read_apply(&replacement, action).expect("the apply is recorded");
    assert_eq!(open.outcome, Nullable(None));
    assert_eq!(
        open.recovery.staged_leftovers,
        vec!["README.md".to_owned()],
        "the journal names the path whose temporary is still there"
    );

    let recovery = replacement.recover_before_serving().expect("recovery runs");
    assert_eq!(recovery.applies_settled, 1);
    assert_eq!(recovery.staged_removed, 1, "it took away its own temporary");
    assert_eq!(recovery.staged_left, 0);
    assert!(
        !destination.join(&entry).exists(),
        "and the name is free again"
    );
    assert_eq!(
        support::read_bytes(&destination, "README.md"),
        b"a repository\n",
        "the destination is exactly as it was"
    );

    let settled = apply::read_apply(&replacement, action).expect("the apply is recorded");
    assert_eq!(
        settled.outcome,
        Nullable(Some(ApplyOutcomeClass::InterruptedApply))
    );
    assert!(settled.recovery.staged_leftovers.is_empty());
    assert!(
        settled
            .detail
            .contains("took away the temporaries it could prove were its own, beside 1 path(s)"),
        "the answer says what it cleared up: {}",
        settled.detail
    );
    assert!(
        !settled.detail.contains("published"),
        "and infers nothing about whether the path was published: {}",
        settled.detail
    );

    // And the path can be applied again, which the occupied name would have prevented.
    let affected = expectations(&destination, &["README.md"]);
    let limitations = apply::limitations(DestinationClass::SharedExisting);
    let again = apply::apply(
        &replacement,
        &support::apply_order(
            reference(&record),
            DestinationClass::SharedExisting,
            workspace,
            &affected,
            &limitations,
        ),
    )
    .expect("the second apply runs");
    assert_eq!(again.outcome, Nullable(Some(ApplyOutcomeClass::Applied)));
    assert_eq!(
        support::read_bytes(&destination, "README.md"),
        b"the change\n"
    );
}

/// KR-REQ-14.28: a file at the staged name that this host cannot prove it made is left exactly as
/// it is, and the answer names the path so a person can look at it.
#[cfg(not(windows))]
#[test]
fn a_staged_name_this_host_did_not_make_is_left_where_it_is() {
    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "theirs-source");
    write(&source, "README.md", "the change\n");
    let source_workspace = fixture.workspace("theirs-source");
    let record = fixture.capture(source_workspace, &include_everything());

    let destination = ordinary_repository(fixture.work(), "theirs-destination");
    let workspace = fixture.workspace("theirs-destination");
    let action = stopped_between_staging_and_publishing(&fixture, &destination, workspace, &record);

    // Somebody puts a directory of their own at the staged name, in place of what this host
    // staged, so the object the journal recorded is not what is there any more. Theirs is made
    // **elsewhere and moved in**, so the object this host recorded is still alive under their
    // name and its number cannot be handed to the replacement.
    let entry = staged_entry("README.md");
    let theirs = destination.join("their-own-directory");
    std::fs::create_dir(&theirs).expect("their directory");
    std::fs::write(theirs.join("theirs.txt"), b"somebody else's file\n").expect("their file");
    std::fs::remove_file(destination.join(&entry).join("content")).expect("the staged copy goes");
    std::fs::remove_dir(destination.join(&entry)).expect("and so does the directory it was in");
    std::fs::rename(&theirs, destination.join(&entry)).expect("their editor puts theirs there");

    let replacement = fixture.reopen();
    let recovery = replacement.recover_before_serving().expect("recovery runs");
    assert_eq!(recovery.applies_settled, 1);
    assert_eq!(
        recovery.staged_removed, 0,
        "this host removes nothing it cannot prove it made"
    );
    assert_eq!(recovery.staged_left, 1);
    assert_eq!(
        support::read_bytes(&destination, &format!("{entry}/theirs.txt")),
        b"somebody else's file\n",
        "their file is exactly as they left it"
    );

    let settled = apply::read_apply(&replacement, action).expect("the apply is recorded");
    assert_eq!(
        settled.recovery.staged_leftovers,
        vec!["README.md".to_owned()],
        "and the answer names the path a person has to look at"
    );
    assert!(
        settled.detail.contains("cannot prove it made"),
        "the answer says why it removed nothing: {}",
        settled.detail
    );
}

/// KR-REQ-14.28: a recovery that cannot finish taking a staged directory away leaves its record
/// naming the filesystem the directory was found on, so the next recovery cannot take another
/// filesystem's directory at that name for it.
#[cfg(unix)]
#[test]
fn a_recovery_that_stops_leaves_the_staged_record_naming_the_filesystem_it_was_found_on() {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "stopped-source");
    write(&source, "README.md", "the change\n");
    let source_workspace = fixture.workspace("stopped-source");
    let record = fixture.capture(source_workspace, &include_everything());
    let destination = ordinary_repository(fixture.work(), "stopped-destination");
    let workspace = fixture.workspace("stopped-destination");
    stopped_between_staging_and_publishing(&fixture, &destination, workspace, &record);
    let staged = destination.join(staged_entry("README.md"));
    if std::fs::metadata(&staged).is_ok_and(|metadata| metadata.uid() == 0) {
        println!("not exercised: this process removes entries whatever a directory's mode says");
        return;
    }
    let journal = rusqlite::Connection::open(
        kr_changeset::ChangeSetService::root_of(&fixture.host().environment())
            .join(kr_changeset::store::STORE_FILE_NAME),
    )
    .expect("the change-set journal opens");
    // The record as a build that recorded no filesystem wrote it.
    journal
        .execute("UPDATE apply_progress SET staged_fs = NULL", [])
        .expect("the record is rewritten");

    // The file in it cannot be taken away, so the recovery stops after it has decided the record.
    std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o500))
        .expect("its entries cannot be removed");
    let stopped = fixture.reopen().recover_before_serving();
    std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o700))
        .expect("the directory is writable again");
    let stopped = stopped.expect("recovery runs");
    assert_eq!(stopped.staged_left, 1, "the temporary is left where it is");
    let filesystem: Option<Vec<u8>> = journal
        .query_row(
            "SELECT staged_fs FROM apply_progress WHERE staged_entry IS NOT NULL",
            [],
            |row| row.get(0),
        )
        .expect("reads the record");
    assert_eq!(
        filesystem.as_ref().map(Vec::len),
        Some(kr_transfer::FilesystemId::LEN),
        "the record took the filesystem the directory was found on before anything was removed"
    );
    assert!(staged.is_dir());
    let again = fixture
        .reopen()
        .recover_before_serving()
        .expect("recovery runs");
    assert_eq!(again.staged_removed, 1, "and the next one takes it away");
}

/// KR-REQ-14.28: a recovery whose staged record cannot be given the filesystem the directory was
/// found on takes nothing away, whether the write fails or finds the record already changed, and
/// the next recovery, once the journal can be written, takes the directory away.
#[cfg(unix)]
#[test]
fn a_recovery_whose_staged_record_cannot_be_settled_takes_nothing_away() {
    for fault in support::Unrecorded::BOTH {
        let fixture = Fixture::create();
        let source = ordinary_repository(fixture.work(), "unsettled-source");
        write(&source, "README.md", "the change\n");
        let source_workspace = fixture.workspace("unsettled-source");
        let record = fixture.capture(source_workspace, &include_everything());
        let destination = ordinary_repository(fixture.work(), "unsettled-destination");
        let workspace = fixture.workspace("unsettled-destination");
        stopped_between_staging_and_publishing(&fixture, &destination, workspace, &record);
        let staged = destination.join(staged_entry("README.md"));
        let journal = rusqlite::Connection::open(
            kr_changeset::ChangeSetService::root_of(&fixture.host().environment())
                .join(kr_changeset::store::STORE_FILE_NAME),
        )
        .expect("the change-set journal opens");
        // The record as a build that recorded no filesystem wrote it.
        journal
            .execute("UPDATE apply_progress SET staged_fs = NULL", [])
            .expect("the record is rewritten");

        fault.impose(&journal, "apply_progress", "staged_fs");
        let stopped = fixture
            .reopen()
            .recover_before_serving()
            .expect("recovery runs");
        assert_eq!(stopped.staged_removed, 0, "{fault:?}");
        assert_eq!(stopped.staged_left, 1, "{fault:?}: the temporary is left");
        assert!(
            staged.join("content").is_file(),
            "{fault:?}: nothing in the temporary is removed"
        );
        let filesystem: Option<Vec<u8>> = journal
            .query_row(
                "SELECT staged_fs FROM apply_progress WHERE staged_entry IS NOT NULL",
                [],
                |row| row.get(0),
            )
            .expect("reads the record");
        assert_eq!(filesystem, None, "{fault:?}: the record is as it was");

        support::Unrecorded::lift(&journal, "staged_fs");
        let again = fixture
            .reopen()
            .recover_before_serving()
            .expect("recovery runs");
        assert_eq!(
            again.staged_removed, 1,
            "{fault:?}: and the next one takes it"
        );
    }
}

/// KR-REQ-14.28: a temporary the journal recorded is not taken away when another filesystem has
/// taken the place of the directory it was in and gives a directory at that name the numbers the
/// recorded one had: nothing inside it is removed, and the path is still named as one a person has
/// to look at.
#[cfg(all(unix, any(target_os = "linux", target_os = "macos")))]
#[test]
#[cfg_attr(
    target_os = "linux",
    ignore = "needs a mount namespace this account may create (`unshare -r -m`), which Ubuntu 24.04 and later deny an unprivileged account by default; the rust job of .github/workflows/core-ci.yml lifts that restriction on its runner and runs it with --ignored"
)]
fn a_staged_name_on_another_filesystem_is_left_where_it_is_whatever_its_numbers() {
    use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};

    kr_ipc::testing::volumes::with_volumes(
        "a_staged_name_on_another_filesystem_is_left_where_it_is_whatever_its_numbers",
        || {
            let fixture = Fixture::create();
            let source = ordinary_repository(fixture.work(), "elsewhere-source");
            write(&source, "README.md", "the change\n");
            let source_workspace = fixture.workspace("elsewhere-source");
            let record = fixture.capture(source_workspace, &include_everything());
            let destination = ordinary_repository(fixture.work(), "elsewhere-destination");
            let workspace = fixture.workspace("elsewhere-destination");
            let action =
                stopped_between_staging_and_publishing(&fixture, &destination, workspace, &record);
            let entry = staged_entry("README.md");
            assert!(
                destination.join(&entry).is_dir(),
                "the temporary is where this host left it"
            );

            // Another filesystem takes the place of the directory the repositories are in, with
            // the destination repository at the same path and, at the staged name, a directory of
            // its own holding a file of its own.
            let scratch = tempfile::tempdir().expect("a directory on the host's own filesystem");
            let volume =
                kr_ipc::testing::volumes::Volume::attach(fixture.work(), scratch.path(), "other")
                    .unwrap_or_else(|why| kr_ipc::testing::volumes::not_attachable(why));
            let destination = ordinary_repository(fixture.work(), "elsewhere-destination");
            let staged = destination.join(&entry);
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&staged)
                .expect("their directory");
            std::fs::write(staged.join("content"), b"somebody else's file\n").expect("their file");

            // The project's records carry the numbers the repository has here and carry no
            // filesystem, as a record made before filesystems were recorded does: they are decided
            // by those numbers, so what decides the staged directory is the filesystem its own
            // record carries. The change-set journal carries the numbers of the directory and of
            // the file in it.
            let repository = std::fs::metadata(&destination).expect("the repository's tree");
            let git_dir = std::fs::metadata(destination.join(".git")).expect("its Git directory");
            let directory = std::fs::metadata(&staged).expect("their directory");
            let content = std::fs::metadata(staged.join("content")).expect("their file");
            let projects = rusqlite::Connection::open(
                kr_project::ProjectService::root_of(&fixture.host().environment())
                    .join(kr_project::store::STORE_FILE_NAME),
            )
            .expect("the project journal opens");
            projects
                .execute(
                    "UPDATE projects SET git_dir_device = ?1, git_dir_file_id = ?2,
                                         work_tree_device = ?1, work_tree_file_id = ?3,
                                         git_dir_fs = NULL, work_tree_fs = NULL
                      WHERE display_path LIKE '%elsewhere-destination'",
                    [
                        repository.dev() as i64,
                        git_dir.ino() as i64,
                        repository.ino() as i64,
                    ],
                )
                .expect("the repository's record is rewritten");
            projects
                .execute(
                    "UPDATE workspaces SET tree_device = ?1, tree_file_id = ?2, tree_fs = NULL
                      WHERE display_path LIKE '%elsewhere-destination'",
                    [repository.dev() as i64, repository.ino() as i64],
                )
                .expect("the workspace's record is rewritten");
            rusqlite::Connection::open(
                kr_changeset::ChangeSetService::root_of(&fixture.host().environment())
                    .join(kr_changeset::store::STORE_FILE_NAME),
            )
            .expect("the change-set journal opens")
            .execute(
                "UPDATE apply_progress
                    SET staged_device = ?1, staged_file_id = ?2,
                        staged_content_device = ?3, staged_content_file_id = ?4
                  WHERE staged_entry IS NOT NULL",
                [
                    directory.dev() as i64,
                    directory.ino() as i64,
                    content.dev() as i64,
                    content.ino() as i64,
                ],
            )
            .expect("the journal's record is rewritten");

            let replacement = fixture.reopen();
            let recovery = replacement.recover_before_serving().expect("recovery runs");
            assert_eq!(recovery.applies_settled, 1);
            assert_eq!(
                recovery.staged_removed, 0,
                "this host removes nothing on a filesystem it did not record"
            );
            assert_eq!(recovery.staged_left, 1);
            assert_eq!(
                std::fs::read(staged.join("content")).expect("their file is there"),
                b"somebody else's file\n",
                "their file is exactly as it was"
            );
            let settled = apply::read_apply(&replacement, action).expect("the apply is recorded");
            assert_eq!(
                settled.recovery.staged_leftovers,
                vec!["README.md".to_owned()],
                "and the answer names the path a person has to look at"
            );
            volume.detach();
        },
    );
}

/// KR-REQ-23.44: an apply's authority is decided inside the transaction that opens its journal,
/// which is the row every write of that apply follows.
///
/// The claim is taken under an authority that holds, the authority is then withdrawn, and the
/// apply that follows opens no journal and writes nothing into the destination's working tree.
///
/// KR-REQ-14.04, the part about an apply checking grants: an apply whose authority was withdrawn
/// after its claim asks for its authority again, is refused as `PermissionDenied`, and leaves the
/// destination's file as it was.
#[cfg(not(windows))]
#[test]
fn an_authority_withdrawn_after_the_claim_opens_no_apply() {
    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "source-tree");
    write(&source, "README.md", "the change\n");
    let source_workspace = fixture.workspace("source-tree");
    let record = fixture.capture(source_workspace, &include_everything());

    let destination = ordinary_repository(fixture.work(), "destination-tree");
    let before = support::read_bytes(&destination, "README.md");
    let workspace = fixture.workspace("destination-tree");
    let affected = expectations(&destination, &["README.md"]);
    let limitations = apply::limitations(DestinationClass::SharedExisting);

    let authority = support::Authority::held();
    support::claim(fixture.service(), "diff.apply", &authority);
    assert_eq!(authority.asked(), 1, "the claim asked once");
    authority.withdraw();

    let order = ApplyOrder {
        admitted: Some(&authority),
        ..support::apply_order(
            reference(&record),
            DestinationClass::SharedExisting,
            workspace,
            &affected,
            &limitations,
        )
    };
    let action = order.action_id;
    let refusal =
        apply::apply(fixture.service(), &order).expect_err("an apply whose authority has gone");
    assert_eq!(refusal.code(), ErrorCode::PermissionDenied);
    assert!(
        authority.asked() > 1,
        "the effect asked for itself rather than relying on the claim's answer"
    );
    assert_eq!(
        support::read_bytes(&destination, "README.md"),
        before,
        "the destination's own file is exactly as it was"
    );
    // And no journal was opened, so there is no apply for a reader or a recovery to find.
    let read = apply::read_apply(fixture.service(), action);
    assert!(
        read.is_err(),
        "an apply that never began is not one this host can report on"
    );
    assert!(
        fixture
            .service()
            .recover_before_serving()
            .expect("recovery runs")
            .applies_settled
            == 0,
        "there is no undecided apply to settle"
    );
}

/// KR-REQ-14.28: a staged name this host could not look at keeps its record, the live answer
/// names it, and the recovery that follows takes it up although the apply is settled.
///
/// The staged directory, with the content in it, is taken away and a regular file of somebody
/// else's is put at its name before the checks that decide the rename, so every later look at that
/// name refuses rather than saying it holds nothing: this host can prove neither
/// that its own file is there nor that it is gone. A record cleared on that answer would be an
/// obligation dropped, so it stays, and it is still there for the next daemon to take up.
#[cfg(not(windows))]
#[test]
fn a_staged_name_this_host_cannot_look_at_stays_recorded_until_it_is_resolved() {
    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "unreadable-source");
    write(&source, "README.md", "the change\n");
    let source_workspace = fixture.workspace("unreadable-source");
    let record = fixture.capture(source_workspace, &include_everything());

    let destination = ordinary_repository(fixture.work(), "unreadable-destination");
    let workspace = fixture.workspace("unreadable-destination");
    let entry = staged_entry("README.md");
    let at = destination.join(&entry);
    fixture.service().inject(Some(Fault {
        after_paths: usize::MAX,
        act: None,
        before_rename: None,
        before_checks: Some(std::sync::Arc::new(move |path: &str| {
            if path == "README.md" {
                // Somebody takes this host's staging directory away and puts a file of their own
                // at the name. Every later look at that name refuses rather than saying it holds
                // nothing. The apply goes on: what it must not do is publish, and what it must
                // not do afterwards is forget the name.
                std::fs::remove_file(at.join("content")).expect("their editor takes the copy away");
                std::fs::remove_dir(&at).expect("and the directory it was in");
                std::fs::write(&at, b"a file of their own\n").expect("and puts their file there");
            }
            true
        })),
        trace: None,
        after_claim: None,
        refuse_staging_record: false,
        stop: false,
        detail: String::new(),
    }));
    let affected = expectations(&destination, &["README.md"]);
    let limitations = apply::limitations(DestinationClass::SharedExisting);
    let order = support::apply_order(
        reference(&record),
        DestinationClass::SharedExisting,
        workspace,
        &affected,
        &limitations,
    );
    let action = order.action_id;
    let result = apply::apply(fixture.service(), &order).expect("the apply settles");
    fixture.service().inject(None);

    assert_eq!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::UncertainOutcome)),
        "nothing was published: {}",
        result.detail
    );
    assert_eq!(
        support::read_bytes(&destination, "README.md"),
        b"a repository\n",
        "the destination is exactly as it was"
    );
    // The live answer names the path, rather than telling the caller there is nothing to look at.
    assert_eq!(
        result.recovery.staged_leftovers,
        vec!["README.md".to_owned()],
        "the apply that settled says which name it could not clear"
    );
    assert!(
        destination.join(&entry).is_file(),
        "and it removed nothing it could not prove it made"
    );

    // The apply is settled, so nothing about it is undecided. The record is still an obligation,
    // and the next daemon takes it up for itself.
    let replacement = fixture.reopen();
    let recovery = replacement.recover_before_serving().expect("recovery runs");
    assert_eq!(
        recovery.applies_settled, 0,
        "there is no undecided apply to settle"
    );
    assert_eq!(
        recovery.staged_removed, 0,
        "a directory is not the file this host made"
    );
    assert_eq!(
        recovery.staged_left, 1,
        "and the name is reported rather than dropped"
    );
    assert!(destination.join(&entry).is_file(), "left exactly as it is");
    let settled = apply::read_apply(&replacement, action).expect("the apply is recorded");
    assert_eq!(
        settled.recovery.staged_leftovers,
        vec!["README.md".to_owned()]
    );

    // Once the name is free again, the same recovery clears the record: the obligation ends when
    // the name is proved to hold nothing, not when the apply was settled.
    std::fs::remove_file(destination.join(&entry)).expect("the person takes their file away");
    let recovery = replacement
        .recover_before_serving()
        .expect("recovery runs again");
    assert_eq!(recovery.staged_left, 0);
    assert_eq!(recovery.staged_removed, 0, "there was nothing left to take");
    let cleared = apply::read_apply(&replacement, action).expect("the apply is recorded");
    assert!(
        cleared.recovery.staged_leftovers.is_empty(),
        "the record is cleared once the name holds nothing"
    );
}

/// KR-REQ-14.28: a temporary this host made and could not take away in the moment is taken away
/// by the recovery that follows, although the apply it belongs to was settled long before.
///
/// The first recovery cannot reach the destination at all, so it settles the interrupted apply
/// and leaves every name it could not look at. The record is what carries the obligation past
/// that settlement.
#[cfg(not(windows))]
#[test]
fn a_temporary_left_by_a_settled_apply_is_taken_away_by_a_later_recovery() {
    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "later-source");
    write(&source, "README.md", "the change\n");
    let source_workspace = fixture.workspace("later-source");
    let record = fixture.capture(source_workspace, &include_everything());

    let destination = ordinary_repository(fixture.work(), "later-destination");
    let workspace = fixture.workspace("later-destination");
    let action = stopped_between_staging_and_publishing(&fixture, &destination, workspace, &record);
    let entry = staged_entry("README.md");
    assert!(
        destination.join(&entry).join("content").is_file(),
        "the staged copy is there, inside the directory this host made for it"
    );

    // The whole checkout is somewhere else when the daemon starts, which is a workspace this host
    // cannot open. The apply is settled all the same: a recovery runs before anything is served
    // and it never fails to run because a destination moved.
    let moved = fixture.work().join("later-destination-moved");
    std::fs::rename(&destination, &moved).expect("the person moves their checkout");
    let replacement = fixture.reopen();
    let first = replacement.recover_before_serving().expect("recovery runs");
    assert_eq!(first.applies_settled, 1);
    assert_eq!(first.staged_removed, 0);
    assert_eq!(
        first.staged_left, 1,
        "the name is reported, because this host could not look at it"
    );
    let settled = apply::read_apply(&replacement, action).expect("the apply is recorded");
    assert_eq!(
        settled.outcome,
        Nullable(Some(ApplyOutcomeClass::InterruptedApply)),
        "the apply is decided, and the obligation is not"
    );
    assert_eq!(
        settled.recovery.staged_leftovers,
        vec!["README.md".to_owned()]
    );

    // The checkout comes back and the next daemon starts. Nothing about this apply is undecided,
    // so only the staging record itself brings this host back to the temporary it left.
    std::fs::rename(&moved, &destination).expect("the person puts their checkout back");
    let later = fixture.reopen();
    let second = later
        .recover_before_serving()
        .expect("the later recovery runs");
    assert_eq!(
        second.applies_settled, 0,
        "there is no undecided apply left to settle"
    );
    assert_eq!(
        second.staged_removed, 1,
        "and the temporary this host made is gone"
    );
    assert_eq!(second.staged_left, 0);
    assert!(
        !destination.join(&entry).exists(),
        "the name is free again for the next apply of that path"
    );
    let cleared = apply::read_apply(&later, action).expect("the apply is recorded");
    assert!(cleared.recovery.staged_leftovers.is_empty());
}

/// KR-REQ-14.28: a staged name that was occupied when this host went to make its own is recorded
/// without an identity, reported while anything is there, and cleared once the name is free.
///
/// The record with no identity is the one this host can prove nothing about. It never removes
/// what is at that name; what it does do is keep asking, so an obligation ends when the name ends
/// rather than staying in the journal for ever.
#[cfg(not(windows))]
#[test]
fn a_staged_name_that_was_already_taken_is_recorded_until_the_name_is_free() {
    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "taken-source");
    write(&source, "README.md", "the change\n");
    let source_workspace = fixture.workspace("taken-source");
    let record = fixture.capture(source_workspace, &include_everything());

    let destination = ordinary_repository(fixture.work(), "taken-destination");
    let workspace = fixture.workspace("taken-destination");
    // Somebody's own file is at the name this host would stage this path through, before the
    // apply begins.
    let entry = staged_entry("README.md");
    std::fs::write(destination.join(&entry), b"a file of their own\n").expect("their file");

    let affected = expectations(&destination, &["README.md"]);
    let limitations = apply::limitations(DestinationClass::SharedExisting);
    let order = support::apply_order(
        reference(&record),
        DestinationClass::SharedExisting,
        workspace,
        &affected,
        &limitations,
    );
    let action = order.action_id;
    let result = apply::apply(fixture.service(), &order).expect("the apply settles");

    assert_eq!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::UncertainOutcome)),
        "nothing was written: {}",
        result.detail
    );
    assert_eq!(
        support::read_bytes(&destination, "README.md"),
        b"a repository\n",
        "the destination is exactly as it was"
    );
    assert_eq!(
        support::read_bytes(&destination, &entry),
        b"a file of their own\n",
        "and so is their file: this host removes nothing to make room"
    );
    assert_eq!(
        result.recovery.staged_leftovers,
        vec!["README.md".to_owned()],
        "the answer names the name a person has to look at"
    );

    // The record has no identity, so recovery reports it and removes nothing, however often it
    // runs.
    let replacement = fixture.reopen();
    let first = replacement.recover_before_serving().expect("recovery runs");
    assert_eq!(first.staged_removed, 0);
    assert_eq!(first.staged_left, 1);
    assert_eq!(
        support::read_bytes(&destination, &entry),
        b"a file of their own\n"
    );

    // Once the person takes their file away, the name holds nothing and the obligation ends.
    std::fs::remove_file(destination.join(&entry)).expect("the person takes their file away");
    let second = replacement
        .recover_before_serving()
        .expect("recovery runs again");
    assert_eq!(second.staged_removed, 0, "there was nothing of this host's");
    assert_eq!(second.staged_left, 0, "and nothing left to report");
    let cleared = apply::read_apply(&replacement, action).expect("the apply is recorded");
    assert!(cleared.recovery.staged_leftovers.is_empty());

    // And the path applies cleanly now that the name is free.
    let affected = expectations(&destination, &["README.md"]);
    let again = apply::apply(
        &replacement,
        &support::apply_order(
            reference(&record),
            DestinationClass::SharedExisting,
            workspace,
            &affected,
            &limitations,
        ),
    )
    .expect("the second apply runs");
    assert_eq!(again.outcome, Nullable(Some(ApplyOutcomeClass::Applied)));
}

/// KR-REQ-14.28: a journal that will not record what this host has just made leaves nothing of it
/// behind.
///
/// The directory is made before its identity can be recorded, so this is the one failure that
/// could leave a directory of this host's own that nothing could later prove was its own. It is
/// taken away while the handle that made it is still open.
#[cfg(not(windows))]
#[test]
fn a_journal_that_refuses_the_staging_record_leaves_no_directory_behind() {
    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "refused-source");
    write(&source, "README.md", "the change\n");
    let source_workspace = fixture.workspace("refused-source");
    let record = fixture.capture(source_workspace, &include_everything());

    let destination = ordinary_repository(fixture.work(), "refused-destination");
    let workspace = fixture.workspace("refused-destination");
    fixture.service().inject(Some(Fault {
        after_paths: usize::MAX,
        act: None,
        before_rename: None,
        before_checks: None,
        trace: None,
        after_claim: None,
        refuse_staging_record: true,
        stop: false,
        detail: String::new(),
    }));
    let affected = expectations(&destination, &["README.md"]);
    let limitations = apply::limitations(DestinationClass::SharedExisting);
    let order = support::apply_order(
        reference(&record),
        DestinationClass::SharedExisting,
        workspace,
        &affected,
        &limitations,
    );
    let action = order.action_id;
    let result = apply::apply(fixture.service(), &order).expect("the apply settles");
    fixture.service().inject(None);

    assert_eq!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::UncertainOutcome)),
        "this path was not written: {}",
        result.detail
    );
    let entry = staged_entry("README.md");
    assert!(
        !destination.join(&entry).exists(),
        "the directory this host made is gone, because it could not prove it made it: {}",
        result.detail
    );
    assert!(
        result.recovery.staged_leftovers.is_empty(),
        "and there is nothing left for a person or a recovery to look at"
    );
    assert_eq!(
        support::read_bytes(&destination, "README.md"),
        b"a repository\n",
        "and the destination is exactly as it was"
    );

    // Nothing is left for a recovery to account for, and the path applies cleanly afterwards.
    let replacement = fixture.reopen();
    let recovery = replacement.recover_before_serving().expect("recovery runs");
    assert_eq!(recovery.staged_removed, 0);
    assert_eq!(recovery.staged_left, 0);
    let _ = action;
    let affected = expectations(&destination, &["README.md"]);
    let again = apply::apply(
        &replacement,
        &support::apply_order(
            reference(&record),
            DestinationClass::SharedExisting,
            workspace,
            &affected,
            &limitations,
        ),
    )
    .expect("the second apply runs");
    assert_eq!(again.outcome, Nullable(Some(ApplyOutcomeClass::Applied)));
}

/// KR-REQ-14.28: a file somebody put inside this host's own staging directory is not one this
/// host made, and it is left exactly where it is.
///
/// The directory is the one the journal recorded, so it passes that comparison; the file inside it
/// is not. A cleanup that took the directory on trust would take away a file it never wrote, so
/// the file is compared on its own and the whole obligation is reported instead.
#[cfg(not(windows))]
#[test]
fn content_this_host_did_not_write_is_left_inside_its_own_staging_directory() {
    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "replaced-source");
    write(&source, "README.md", "the change\n");
    let source_workspace = fixture.workspace("replaced-source");
    let record = fixture.capture(source_workspace, &include_everything());

    let destination = ordinary_repository(fixture.work(), "replaced-destination");
    let workspace = fixture.workspace("replaced-destination");
    let action = stopped_between_staging_and_publishing(&fixture, &destination, workspace, &record);

    // Somebody replaces the file inside this host's staging directory, leaving the directory
    // itself untouched. Theirs is made elsewhere and moved in, so the object this host recorded
    // stays alive under their name and its number cannot be handed to the replacement.
    let entry = staged_entry("README.md");
    let theirs = destination.join("their-own-file");
    std::fs::write(&theirs, b"somebody else's file\n").expect("their file");
    std::fs::rename(&theirs, destination.join(&entry).join("content")).expect("their editor");

    let replacement = fixture.reopen();
    let recovery = replacement.recover_before_serving().expect("recovery runs");
    assert_eq!(recovery.applies_settled, 1);
    assert_eq!(
        recovery.staged_removed, 0,
        "this host takes away nothing it cannot prove it wrote"
    );
    assert_eq!(recovery.staged_left, 1);
    assert_eq!(
        support::read_bytes(&destination, &format!("{entry}/content")),
        b"somebody else's file\n",
        "their file is exactly as they left it"
    );
    let settled = apply::read_apply(&replacement, action).expect("the apply is recorded");
    assert_eq!(
        settled.recovery.staged_leftovers,
        vec!["README.md".to_owned()],
        "and the answer names the path a person has to look at"
    );

    // Once they take their file away, the directory holds nothing of theirs and this host's own
    // obligation ends: it takes its directory away and the record goes with it.
    std::fs::remove_file(destination.join(&entry).join("content")).expect("they take theirs away");
    let later = replacement
        .recover_before_serving()
        .expect("the later recovery runs");
    assert_eq!(later.staged_removed, 1, "its own directory is gone");
    assert_eq!(later.staged_left, 0);
    assert!(!destination.join(&entry).exists());
    let cleared = apply::read_apply(&replacement, action).expect("the apply is recorded");
    assert!(cleared.recovery.staged_leftovers.is_empty());
}

/// KR-REQ-14.28: the directory this host stages a path through admits this account and nobody
/// else.
///
/// That is what the removal rests on. The only writer that can put another object at a name inside
/// it is one already running as this account, and a directory that admitted anybody else would
/// widen that to the machine.
#[cfg(unix)]
#[test]
fn the_staging_directory_this_host_makes_admits_nobody_else() {
    use std::os::unix::fs::PermissionsExt as _;

    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "mode-source");
    write(&source, "README.md", "the change\n");
    let source_workspace = fixture.workspace("mode-source");
    let record = fixture.capture(source_workspace, &include_everything());

    let destination = ordinary_repository(fixture.work(), "mode-destination");
    let workspace = fixture.workspace("mode-destination");
    stopped_between_staging_and_publishing(&fixture, &destination, workspace, &record);

    let entry = staged_entry("README.md");
    let mode = std::fs::metadata(destination.join(&entry))
        .expect("the staging directory is there")
        .permissions()
        .mode()
        & 0o7777;
    assert_eq!(
        mode, 0o700,
        "the staging directory admits its owner and nobody else"
    );
}

/// KR-REQ-14.28: a staging directory that admits anybody besides its owner is one this host can
/// promise nothing about, so it is left exactly where it is and reported.
///
/// The identity still matches: this is the same directory this host made. What changed is that
/// another account can now write inside it, which is the one condition that makes the removal a
/// judgement rather than a rule, so the removal refuses until it holds again.
#[cfg(unix)]
#[test]
fn a_staging_directory_that_admits_anybody_else_is_left_where_it_is() {
    use std::os::unix::fs::PermissionsExt as _;

    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "widened-source");
    write(&source, "README.md", "the change\n");
    let source_workspace = fixture.workspace("widened-source");
    let record = fixture.capture(source_workspace, &include_everything());

    let destination = ordinary_repository(fixture.work(), "widened-destination");
    let workspace = fixture.workspace("widened-destination");
    let action = stopped_between_staging_and_publishing(&fixture, &destination, workspace, &record);

    let entry = staged_entry("README.md");
    let staged = destination.join(&entry);
    std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))
        .expect("somebody widens what this host made");

    let replacement = fixture.reopen();
    let recovery = replacement.recover_before_serving().expect("recovery runs");
    assert_eq!(recovery.applies_settled, 1);
    assert_eq!(
        recovery.staged_removed, 0,
        "a directory anybody else can write in is not one this host takes away"
    );
    assert_eq!(recovery.staged_left, 1);
    assert_eq!(
        support::read_bytes(&destination, &format!("{entry}/content")),
        b"the change\n",
        "and what it holds is exactly as it was"
    );
    let settled = apply::read_apply(&replacement, action).expect("the apply is recorded");
    assert_eq!(
        settled.recovery.staged_leftovers,
        vec!["README.md".to_owned()],
        "the answer names the path a person has to look at"
    );

    // Shut again, the directory is the one this host made and holds only what this host wrote, so
    // the obligation ends the ordinary way.
    std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o700))
        .expect("it is shut again");
    let later = replacement
        .recover_before_serving()
        .expect("the later recovery runs");
    assert_eq!(later.staged_removed, 1, "its own directory is gone");
    assert_eq!(later.staged_left, 0);
    assert!(!staged.exists());
    let cleared = apply::read_apply(&replacement, action).expect("the apply is recorded");
    assert!(cleared.recovery.staged_leftovers.is_empty());
}

/// KR-REQ-14.28: a staged name in a directory every account on the machine may write in is one
/// this host cannot show is still its own, so the name stays and the path is reported.
///
/// The file inside still goes: the staging directory itself is shut, and the removal of what is in
/// it is named against that directory's own handle. What waits is the directory's own name, which
/// lives in a directory this host does not own the rules of.
#[cfg(unix)]
#[test]
fn a_staged_name_in_a_directory_open_to_the_machine_is_left_where_it_is() {
    use std::os::unix::fs::PermissionsExt as _;

    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "open-source");
    write(&source, "README.md", "the change\n");
    let source_workspace = fixture.workspace("open-source");
    let record = fixture.capture(source_workspace, &include_everything());

    let destination = ordinary_repository(fixture.work(), "open-destination");
    let workspace = fixture.workspace("open-destination");
    let action = stopped_between_staging_and_publishing(&fixture, &destination, workspace, &record);

    let entry = staged_entry("README.md");
    let was = std::fs::metadata(&destination)
        .expect("the destination is there")
        .permissions()
        .mode()
        & 0o7777;
    std::fs::set_permissions(&destination, std::fs::Permissions::from_mode(0o777))
        .expect("the destination is opened to the machine");

    let replacement = fixture.reopen();
    let recovery = replacement.recover_before_serving().expect("recovery runs");
    assert_eq!(recovery.applies_settled, 1);
    assert_eq!(
        recovery.staged_removed, 0,
        "the staged name is not one this host can show is still its own"
    );
    assert_eq!(recovery.staged_left, 1);
    assert!(
        destination.join(&entry).is_dir(),
        "so the directory is exactly where it was"
    );
    assert!(
        !destination.join(&entry).join("content").exists(),
        "and the file this host proved it wrote inside it is gone"
    );
    let settled = apply::read_apply(&replacement, action).expect("the apply is recorded");
    assert_eq!(
        settled.recovery.staged_leftovers,
        vec!["README.md".to_owned()],
        "and the answer names the path a person has to look at"
    );
    assert!(
        settled
            .detail
            .contains("could not show that the name it recorded for staging is durably clear"),
        "the answer says what this host could not finish: {}",
        settled.detail
    );
    assert!(
        !settled.detail.contains("removed nothing"),
        "and does not say it removed nothing, because the file inside went: {}",
        settled.detail
    );

    // The person's own directory again, and the obligation ends the ordinary way.
    std::fs::set_permissions(&destination, std::fs::Permissions::from_mode(was))
        .expect("the destination is the person's own again");
    let later = replacement
        .recover_before_serving()
        .expect("the later recovery runs");
    assert_eq!(later.staged_removed, 1);
    assert_eq!(later.staged_left, 0);
    assert!(!destination.join(&entry).exists());
}

/// KR-REQ-14.28: on a platform that keeps protection beside the mode bits, a staging directory
/// that carries a list admitting another account is one this host takes nothing out of.
///
/// The mode still says `0700` and the identity still matches. What the list says is that the mode
/// is not the whole of who may write in there, so the file inside could be another account's and
/// this host cannot show otherwise.
#[cfg(target_os = "macos")]
#[test]
fn a_staging_directory_whose_list_admits_another_account_keeps_what_is_inside_it() {
    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "listed-source");
    write(&source, "README.md", "the change\n");
    let source_workspace = fixture.workspace("listed-source");
    let record = fixture.capture(source_workspace, &include_everything());

    let destination = ordinary_repository(fixture.work(), "listed-destination");
    let workspace = fixture.workspace("listed-destination");
    let action = stopped_between_staging_and_publishing(&fixture, &destination, workspace, &record);

    let entry = staged_entry("README.md");
    let staged = destination.join(&entry);
    let granted = std::process::Command::new("/bin/chmod")
        .args(["+a", "everyone allow write,add_file,delete_child"])
        .arg(&staged)
        .status()
        .expect("the platform's own tool runs");
    assert!(
        granted.success(),
        "somebody puts a list on what this host made"
    );

    let replacement = fixture.reopen();
    let recovery = replacement.recover_before_serving().expect("recovery runs");
    assert_eq!(recovery.applies_settled, 1);
    assert_eq!(
        recovery.staged_removed, 0,
        "a directory whose list admits another account is not one this host removes from"
    );
    assert_eq!(recovery.staged_left, 1);
    assert_eq!(
        support::read_bytes(&destination, &format!("{entry}/content")),
        b"the change\n",
        "and what it holds is exactly as it was"
    );
    let settled = apply::read_apply(&replacement, action).expect("the apply is recorded");
    assert_eq!(
        settled.recovery.staged_leftovers,
        vec!["README.md".to_owned()]
    );

    // With the list taken off, the mode bits are the whole answer again and the obligation ends.
    let withdrawn = std::process::Command::new("/bin/chmod")
        .args(["-a#", "0"])
        .arg(&staged)
        .status()
        .expect("the platform's own tool runs");
    assert!(withdrawn.success(), "the list comes off again");
    let later = replacement
        .recover_before_serving()
        .expect("the later recovery runs");
    assert_eq!(later.staged_removed, 1, "its own directory is gone");
    assert_eq!(later.staged_left, 0);
    assert!(!staged.exists());
}

/// KR-REQ-14.28: a staging directory this host cannot even look inside still goes, once it holds
/// nothing.
///
/// A mode that keeps this host out of its own directory ends the staging, and what must not follow
/// is a name no recovery can ever clear. The empty-directory removal is the answer: it needs
/// nothing of the directory it removes, and anything inside keeps it.
#[cfg(unix)]
#[test]
fn a_staging_directory_this_host_cannot_look_inside_still_goes_once_it_is_empty() {
    use std::os::unix::fs::PermissionsExt as _;

    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "unreadable-source");
    write(&source, "README.md", "the change\n");
    let source_workspace = fixture.workspace("unreadable-source");
    let record = fixture.capture(source_workspace, &include_everything());

    let destination = ordinary_repository(fixture.work(), "unreadable-destination");
    let workspace = fixture.workspace("unreadable-destination");
    let action = stopped_between_staging_and_publishing(&fixture, &destination, workspace, &record);

    // What a creation mask that took the search bit away would have left: an empty directory this
    // host cannot open a name inside.
    let entry = staged_entry("README.md");
    let staged = destination.join(&entry);
    std::fs::remove_file(staged.join("content")).expect("nothing was ever written inside");
    std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o600))
        .expect("and this host cannot look inside it");

    let replacement = fixture.reopen();
    let recovery = replacement.recover_before_serving().expect("recovery runs");
    assert_eq!(recovery.applies_settled, 1);
    assert_eq!(recovery.staged_removed, 1, "its own directory is gone");
    assert_eq!(recovery.staged_left, 0);
    assert!(!staged.exists(), "and the name is free again");
    let settled = apply::read_apply(&replacement, action).expect("the apply is recorded");
    assert!(settled.recovery.staged_leftovers.is_empty());
}

/// What each path of an apply came to, by state.
fn states_of(result: &kr_protocol::changeset::DiffApplyResult) -> Vec<PathProgressState> {
    result.progress.iter().map(|path| path.state).collect()
}

/// Somebody else removes a file of the destination.
#[cfg(not(windows))]
fn removes(root: &Path, relative: &'static str) -> impl Fn() + Send + Sync + 'static {
    let root = root.to_owned();
    move || std::fs::remove_file(root.join(relative)).expect("the other writer removes the file")
}

/// Somebody else writes a file of the destination in place.
#[cfg(not(windows))]
fn writes(
    root: &Path,
    relative: &'static str,
    bytes: &'static [u8],
) -> impl Fn() + Send + Sync + 'static {
    let root = root.to_owned();
    move || {
        std::fs::write(root.join(relative), bytes).expect("the other writer writes the file");
        assert_eq!(
            support::read_bytes(&root, relative),
            bytes,
            "the other writer's bytes landed"
        );
    }
}

/// Somebody else makes a file of the destination executable.
#[cfg(not(windows))]
fn makes_executable(root: &Path, relative: &'static str) -> impl Fn() + Send + Sync + 'static {
    let root = root.to_owned();
    move || {
        support::make_executable(&root, relative);
        assert!(
            support::is_executable(&root, relative),
            "the file is executable after the other writer's change"
        );
    }
}

/// Somebody else changes what the index records for a file: its mode, and nothing of the file.
#[cfg(not(windows))]
fn indexes_as_executable(root: &Path, relative: &'static str) -> impl Fn() + Send + Sync + 'static {
    let root = root.to_owned();
    move || {
        git_raw(&root, ["update-index", "--chmod=+x", "--", relative]);
        let entry = git_raw(&root, ["ls-files", "--stage", "--", relative]);
        assert!(
            entry.contains("100755 "),
            "the index records the new mode: {entry}"
        );
    }
}

/// Somebody else puts another file over the name this host staged a path's content at: a new
/// object made under another name first, so that the replacement cannot take the old file's number.
#[cfg(not(windows))]
fn replaces_the_staged_file(
    root: &Path,
    relative: &'static str,
    bytes: &'static [u8],
) -> impl Fn() + Send + Sync + 'static {
    let directory = root
        .join(Path::new(relative).parent().expect("a path in a directory"))
        .join(staged_entry(relative));
    move || {
        let other = directory.join("other");
        std::fs::write(&other, bytes).expect("the other file is made first");
        std::fs::rename(&other, directory.join("content")).expect("and put over the staged name");
        assert_eq!(
            std::fs::read(directory.join("content")).expect("the staged name is readable"),
            bytes,
            "the other file holds the staged name"
        );
    }
}

/// What a case that asserts only the state its writer leaves needs: a note that the writer acted,
/// since a hook named for a path that no apply reaches changes nothing and leaves that state too.
#[cfg(not(windows))]
fn noting(
    acted: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    act: impl Fn() + Send + Sync + 'static,
) -> impl Fn() + Send + Sync + 'static {
    let acted = std::sync::Arc::clone(acted);
    move || {
        act();
        acted.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Both of two things.
#[cfg(not(windows))]
fn and_also(
    first: impl Fn() + Send + Sync + 'static,
    second: impl Fn() + Send + Sync + 'static,
) -> impl Fn() + Send + Sync + 'static {
    move || {
        first();
        second();
    }
}

/// KR-REQ-14.28 and 14.29: a path that somebody else removed after this host staged it and before
/// the checks that decide the rename is found by the recheck, and the apply stops there.
///
/// The second of three paths is removed. The first is written, the one conflict names the second,
/// and the third is not attempted. The answer's own words say what the recheck found and how many
/// paths were already changed.
#[cfg(not(windows))]
#[test]
fn a_path_removed_before_the_checks_is_a_conflict_that_stops_the_apply() {
    let fixture = Fixture::create();
    let (destination, result) =
        support::apply_three_paths(&fixture, "removed", false, |root| Fault {
            before_checks: Some(support::for_path("src/lib.rs", removes(root, "src/lib.rs"))),
            ..support::quiet_fault()
        });
    assert_eq!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::ConflictAfterPartialWrites)),
        "{result:?}"
    );
    assert_eq!(result.changed_paths, vec!["README.md".to_owned()]);
    assert_eq!(result.conflicts.len(), 1);
    assert_eq!(result.conflicts[0].path, "src/lib.rs");
    assert_eq!(
        states_of(&result),
        [
            PathProgressState::Written,
            PathProgressState::Conflicted,
            PathProgressState::Skipped
        ],
        "{result:?}"
    );
    assert_eq!(
        support::read_bytes(&destination, "README.md"),
        b"the first change\n"
    );
    support::assert_absent(&destination.join("src/main.rs"));
    support::assert_absent(&destination.join("src/lib.rs"));
    assert!(
        result
            .detail
            .starts_with("the recheck found src/lib.rs different from what the request expected"),
        "{}",
        result.detail
    );
    assert!(
        result
            .detail
            .contains("this apply stopped with 1 path(s) already changed"),
        "{}",
        result.detail
    );
}

/// KR-REQ-14.28 and 14.29: a destination whose content and mode both changed before the checks is
/// the conflict that its content is, and not the unresolved path that its mode alone would be.
#[cfg(not(windows))]
#[test]
fn a_path_whose_content_and_mode_changed_before_the_checks_is_a_conflict_that_stops_the_apply() {
    let fixture = Fixture::create();
    let (destination, result) =
        support::apply_three_paths(&fixture, "content-and-mode", false, |root| Fault {
            before_checks: Some(support::for_path(
                "src/lib.rs",
                and_also(
                    writes(root, "src/lib.rs", b"somebody else wrote this\n"),
                    makes_executable(root, "src/lib.rs"),
                ),
            )),
            ..support::quiet_fault()
        });
    assert_eq!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::ConflictAfterPartialWrites)),
        "{result:?}"
    );
    assert_eq!(result.changed_paths, vec!["README.md".to_owned()]);
    assert_eq!(result.conflicts.len(), 1);
    assert_eq!(result.conflicts[0].path, "src/lib.rs");
    assert_eq!(
        states_of(&result),
        [
            PathProgressState::Written,
            PathProgressState::Conflicted,
            PathProgressState::Skipped
        ],
        "{result:?}"
    );
    assert_eq!(
        support::read_bytes(&destination, "README.md"),
        b"the first change\n"
    );
    support::assert_absent(&destination.join("src/main.rs"));
    assert_eq!(
        support::read_bytes(&destination, "src/lib.rs"),
        b"somebody else wrote this\n",
        "the other writer's bytes are still there"
    );
}

/// KR-REQ-14.28 and 14.29: a destination whose mode alone changed before the checks is not
/// published over, and the path says so; the recheck passed, so the apply goes on to the third path.
///
/// The refusal is kept while the recheck runs and returned once the recheck finds the content as
/// the request expects.
#[cfg(not(windows))]
#[test]
fn a_path_whose_mode_alone_changed_before_the_checks_is_unresolved_and_the_apply_goes_on() {
    let fixture = Fixture::create();
    let (destination, result) =
        support::apply_three_paths(&fixture, "mode-alone", false, |root| Fault {
            before_checks: Some(support::for_path(
                "src/lib.rs",
                makes_executable(root, "src/lib.rs"),
            )),
            ..support::quiet_fault()
        });
    assert_eq!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::UncertainOutcome)),
        "{result:?}"
    );
    assert_eq!(
        result.changed_paths,
        vec!["README.md".to_owned(), "src/main.rs".to_owned()]
    );
    assert_eq!(result.unresolved_paths, vec!["src/lib.rs".to_owned()]);
    assert!(result.conflicts.is_empty(), "{result:?}");
    assert_eq!(
        states_of(&result),
        [
            PathProgressState::Written,
            PathProgressState::Unresolved,
            PathProgressState::Written
        ],
        "{result:?}"
    );
    assert!(
        result.progress[1]
            .detail
            .contains("permissions changed while this host was publishing over it"),
        "{}",
        result.progress[1].detail
    );
    assert_eq!(
        support::read_bytes(&destination, "src/lib.rs"),
        b"pub fn answer() -> u32 { 42 }\n",
        "nothing was published over the path"
    );
    assert!(support::is_executable(&destination, "src/lib.rs"));
    assert_eq!(
        support::read_bytes(&destination, "src/main.rs"),
        b"fn main() {}\n"
    );
}

/// KR-REQ-14.28 and 14.29: a request that checks the index is told when what the index holds for a
/// path changed before the checks, by a conflict that stops the apply.
///
/// Only the index entry's mode changes: the destination's content is as the request expects.
#[cfg(not(windows))]
#[test]
fn a_path_whose_index_entry_changed_before_the_checks_is_a_conflict_that_stops_the_apply() {
    let fixture = Fixture::create();
    let (destination, result) =
        support::apply_three_paths(&fixture, "index-entry", true, |root| Fault {
            before_checks: Some(support::for_path(
                "src/lib.rs",
                indexes_as_executable(root, "src/lib.rs"),
            )),
            ..support::quiet_fault()
        });
    assert_eq!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::ConflictAfterPartialWrites)),
        "{result:?}"
    );
    assert_eq!(result.changed_paths, vec!["README.md".to_owned()]);
    assert_eq!(result.conflicts.len(), 1);
    assert_eq!(result.conflicts[0].path, "src/lib.rs");
    assert_eq!(
        states_of(&result),
        [
            PathProgressState::Written,
            PathProgressState::Conflicted,
            PathProgressState::Skipped
        ],
        "{result:?}"
    );
    assert_eq!(
        support::read_bytes(&destination, "README.md"),
        b"the first change\n"
    );
    support::assert_absent(&destination.join("src/main.rs"));
    assert_eq!(
        support::read_bytes(&destination, "src/lib.rs"),
        b"pub fn answer() -> u32 { 42 }\n",
        "nothing was published over the path"
    );
}

/// KR-REQ-14.28 and 14.29: a change of the index entry together with a change of the destination's
/// mode is the conflict that the index entry is. A refusal of the permission comparison never
/// hides it.
#[cfg(not(windows))]
#[test]
fn an_index_conflict_together_with_a_mode_change_is_a_conflict_and_not_an_unresolved_path() {
    let fixture = Fixture::create();
    let (destination, result) =
        support::apply_three_paths(&fixture, "index-and-mode", true, |root| Fault {
            before_checks: Some(support::for_path(
                "src/lib.rs",
                and_also(
                    indexes_as_executable(root, "src/lib.rs"),
                    makes_executable(root, "src/lib.rs"),
                ),
            )),
            ..support::quiet_fault()
        });
    assert_eq!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::ConflictAfterPartialWrites)),
        "{result:?}"
    );
    assert_eq!(result.changed_paths, vec!["README.md".to_owned()]);
    assert_eq!(result.conflicts.len(), 1);
    assert_eq!(result.conflicts[0].path, "src/lib.rs");
    assert_eq!(
        states_of(&result),
        [
            PathProgressState::Written,
            PathProgressState::Conflicted,
            PathProgressState::Skipped
        ],
        "{result:?}"
    );
    assert_eq!(
        support::read_bytes(&destination, "README.md"),
        b"the first change\n"
    );
    support::assert_absent(&destination.join("src/main.rs"));
    assert!(result.unresolved_paths.is_empty(), "{result:?}");
}

/// KR-REQ-14.28 and 14.29: a revert reaches the same recheck as an apply. A revert of a version
/// whose second path somebody else removed before the checks stops there with a conflict.
#[cfg(not(windows))]
#[test]
fn a_revert_finds_a_path_removed_before_the_checks_as_a_conflict_that_stops_the_revert() {
    let fixture = Fixture::create();
    let path = ordinary_repository(fixture.work(), "reverted-race");
    write(&path, "README.md", "the change to revert\n");
    write(&path, "src/lib.rs", "pub fn answer() -> u32 { 43 }\n");
    let workspace = fixture.workspace("reverted-race");
    let record = fixture.capture(workspace, &include_everything());
    let affected = expectations(&path, &["README.md", "src/lib.rs"]);
    let limitations = apply::limitations(DestinationClass::SharedExisting);
    fixture.service().inject(Some(Fault {
        before_checks: Some(support::for_path(
            "src/lib.rs",
            removes(&path, "src/lib.rs"),
        )),
        ..support::quiet_fault()
    }));
    let order = ApplyOrder {
        revert: true,
        ..support::apply_order(
            reference(&record),
            DestinationClass::SharedExisting,
            workspace,
            &affected,
            &limitations,
        )
    };
    let result = apply::apply(fixture.service(), &order).expect("the revert runs");
    assert_eq!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::ConflictAfterPartialWrites)),
        "{result:?}"
    );
    assert_eq!(result.changed_paths, vec!["README.md".to_owned()]);
    assert_eq!(result.conflicts.len(), 1);
    assert_eq!(result.conflicts[0].path, "src/lib.rs");
    assert_eq!(
        support::read_bytes(&path, "README.md"),
        b"a repository\n",
        "the base's own content is back at the path that was written"
    );
    support::assert_absent(&path.join("src/lib.rs"));
}

/// KR-REQ-14.28 and 14.29: a staged file that somebody else replaced by another file before the
/// checks is not published, and the path says so; the apply goes on to the third path.
///
/// The destination keeps what it held. The staged name is left where it is, holding the other
/// file: this host takes away only a file it made, and that name no longer holds one.
#[cfg(not(windows))]
#[test]
fn a_staged_file_replaced_before_the_checks_is_never_published_and_the_apply_goes_on() {
    let fixture = Fixture::create();
    let (destination, result) =
        support::apply_three_paths(&fixture, "early-replace", false, |root| Fault {
            before_checks: Some(support::for_path(
                "src/lib.rs",
                replaces_the_staged_file(root, "src/lib.rs", b"another file\n"),
            )),
            ..support::quiet_fault()
        });
    assert_eq!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::UncertainOutcome)),
        "{result:?}"
    );
    assert_eq!(
        result.changed_paths,
        vec!["README.md".to_owned(), "src/main.rs".to_owned()]
    );
    assert_eq!(result.unresolved_paths, vec!["src/lib.rs".to_owned()]);
    assert!(
        result.progress[1]
            .detail
            .contains("is not the file it wrote any more"),
        "{}",
        result.progress[1].detail
    );
    assert_eq!(
        support::read_bytes(&destination, "src/lib.rs"),
        b"pub fn answer() -> u32 { 42 }\n",
        "the destination keeps what it held"
    );
    let staged = destination.join("src").join(staged_entry("src/lib.rs"));
    assert_eq!(support::read_bytes(&staged, "content"), b"another file\n");
}

/// KR-REQ-14.28 and 14.29: a staged file replaced by another file together with a change of the
/// destination's content is the conflict that the content is. The refusal of the staged-file
/// comparison never hides it, and the apply stops.
#[cfg(not(windows))]
#[test]
fn a_staged_file_replaced_together_with_a_content_change_is_a_conflict_that_stops_the_apply() {
    let fixture = Fixture::create();
    let (destination, result) =
        support::apply_three_paths(&fixture, "replace-and-write", false, |root| Fault {
            before_checks: Some(support::for_path(
                "src/lib.rs",
                and_also(
                    replaces_the_staged_file(root, "src/lib.rs", b"another file\n"),
                    writes(root, "src/lib.rs", b"somebody else wrote this\n"),
                ),
            )),
            ..support::quiet_fault()
        });
    assert_eq!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::ConflictAfterPartialWrites)),
        "{result:?}"
    );
    assert_eq!(result.changed_paths, vec!["README.md".to_owned()]);
    assert_eq!(result.conflicts.len(), 1);
    assert_eq!(result.conflicts[0].path, "src/lib.rs");
    assert_eq!(
        states_of(&result),
        [
            PathProgressState::Written,
            PathProgressState::Conflicted,
            PathProgressState::Skipped
        ],
        "{result:?}"
    );
    assert_eq!(
        support::read_bytes(&destination, "README.md"),
        b"the first change\n"
    );
    support::assert_absent(&destination.join("src/main.rs"));
    assert_eq!(
        support::read_bytes(&destination, "src/lib.rs"),
        b"somebody else wrote this\n",
        "the other writer's bytes are still there"
    );
}

/// KR-REQ-14.28 and 14.29: a change of mode that lands after the last check is the window this
/// host does not close, and it costs the other writer nothing this host promised to keep.
///
/// The destination's mode changes after every check. The rename puts back the permissions this host
/// carried and read at the start, and the read-back compares with those, so the path is written
/// with the apply's bytes under the carried mode and not under the new one.
#[cfg(not(windows))]
#[test]
fn a_mode_changed_after_the_last_check_is_replaced_by_the_mode_the_apply_carried() {
    let fixture = Fixture::create();
    let acted = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (destination, result) =
        support::apply_three_paths(&fixture, "late-mode", false, |root| Fault {
            before_rename: Some(support::for_path(
                "src/lib.rs",
                noting(&acted, makes_executable(root, "src/lib.rs")),
            )),
            ..support::quiet_fault()
        });
    assert!(
        acted.load(std::sync::atomic::Ordering::SeqCst),
        "the other writer acted at the hook"
    );
    assert_eq!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::Applied)),
        "{result:?}"
    );
    assert_eq!(result.changed_paths.len(), 3);
    assert_eq!(
        support::read_bytes(&destination, "src/lib.rs"),
        b"pub fn answer() -> u32 { 43 }\n"
    );
    assert!(
        !support::is_executable(&destination, "src/lib.rs"),
        "the mode the apply carried, and not the one that landed after the last check"
    );
}

/// KR-REQ-14.28 and 14.29: a file written at a path after the last recheck of a removal is taken
/// away with the path, and the before version does not hold it.
///
/// A removal takes whatever is at the name. This is the stated window, and the recoverable content
/// is what the destination held before the apply.
#[cfg(not(windows))]
#[test]
fn a_file_written_after_the_last_recheck_of_a_removal_is_taken_away_with_the_path() {
    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "removal-source");
    std::fs::remove_file(source.join("src/lib.rs")).expect("the user deletes a tracked file");
    let source_workspace = fixture.workspace("removal-source");
    let record = fixture.capture(source_workspace, &include_everything());

    let destination = ordinary_repository(fixture.work(), "removal-destination");
    let workspace = fixture.workspace("removal-destination");
    let affected = expectations(&destination, &["src/lib.rs"]);
    let limitations = apply::limitations(DestinationClass::SharedExisting);
    let acted = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    fixture.service().inject(Some(Fault {
        before_rename: Some(support::for_path(
            "src/lib.rs",
            noting(
                &acted,
                writes(&destination, "src/lib.rs", b"somebody else wrote this\n"),
            ),
        )),
        ..support::quiet_fault()
    }));
    let order = support::apply_order(
        reference(&record),
        DestinationClass::SharedExisting,
        workspace,
        &affected,
        &limitations,
    );
    let result = apply::apply(fixture.service(), &order).expect("the apply runs");
    assert!(
        acted.load(std::sync::atomic::Ordering::SeqCst),
        "the other writer acted at the hook"
    );
    assert_eq!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::Applied)),
        "{result:?}"
    );
    assert_eq!(result.changed_paths, vec!["src/lib.rs".to_owned()]);
    support::assert_absent(&destination.join("src/lib.rs"));
    assert_eq!(
        support::before_version_content(fixture.service(), &result, "src/lib.rs"),
        b"pub fn answer() -> u32 { 42 }\n",
        "what the destination held before the apply is recoverable, and the other writer's bytes are not claimed"
    );
}

/// KR-REQ-14.28 and 14.29: a path that somebody else wrote before the checks of its removal is a
/// conflict, and the apply stops there: the recheck of a removal answers as the recheck of a write
/// does.
///
/// The second of three paths is a removal. Another writer puts bytes at it before the checks, so
/// the file is not taken away. The first path is written, the one conflict names the second, and
/// the third is not attempted.
#[cfg(not(windows))]
#[test]
fn a_removal_of_a_path_somebody_wrote_before_the_checks_is_a_conflict_that_stops_the_apply() {
    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "removal-conflict-source");
    write(&source, "README.md", "the first change\n");
    std::fs::remove_file(source.join("src/lib.rs")).expect("the user deletes a tracked file");
    write(&source, "src/main.rs", "fn main() {}\n");
    let source_workspace = fixture.workspace("removal-conflict-source");
    let record = fixture.capture(source_workspace, &include_everything());

    let destination = ordinary_repository(fixture.work(), "removal-conflict-destination");
    let workspace = fixture.workspace("removal-conflict-destination");
    let affected = expectations(&destination, &support::THREE_PATHS);
    let limitations = apply::limitations(DestinationClass::SharedExisting);
    fixture.service().inject(Some(Fault {
        before_checks: Some(support::for_path(
            "src/lib.rs",
            writes(&destination, "src/lib.rs", b"somebody else wrote this\n"),
        )),
        ..support::quiet_fault()
    }));
    let order = support::apply_order(
        reference(&record),
        DestinationClass::SharedExisting,
        workspace,
        &affected,
        &limitations,
    );
    let result = apply::apply(fixture.service(), &order).expect("the apply runs");
    assert_eq!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::ConflictAfterPartialWrites)),
        "{result:?}"
    );
    assert_eq!(result.changed_paths, vec!["README.md".to_owned()]);
    assert_eq!(result.conflicts.len(), 1);
    assert_eq!(result.conflicts[0].path, "src/lib.rs");
    assert_eq!(
        states_of(&result),
        [
            PathProgressState::Written,
            PathProgressState::Conflicted,
            PathProgressState::Skipped
        ],
        "{result:?}"
    );
    assert_eq!(
        support::read_bytes(&destination, "README.md"),
        b"the first change\n"
    );
    support::assert_absent(&destination.join("src/main.rs"));
    assert_eq!(
        support::read_bytes(&destination, "src/lib.rs"),
        b"somebody else wrote this\n",
        "the other writer's bytes are still there: the removal took nothing away"
    );
}

/// KR-REQ-14.28 and 14.29: when two of the checks before the recheck would refuse a path, the
/// first of them is the one the path reports, and the checks after it are not asked.
///
/// The destination's mode changes and the staged file is replaced by another file, both before the
/// checks. The permission check comes first, so the path is unresolved for its mode and not for its
/// staged file. The trace of that path shows the permission check, then the recheck, and no
/// location check and no staged-identity check: the first refusal ended the checks. The recheck
/// finds the content as the request expects, so the kept refusal is returned, and the path reaches
/// neither the hook before the rename nor the rename. The apply goes on to the third path.
#[cfg(not(windows))]
#[test]
fn the_first_refusal_before_the_recheck_is_the_one_a_path_reports() {
    let fixture = Fixture::create();
    let trace = kr_changeset::apply::Trace::default();
    let (destination, result) =
        support::apply_three_paths(&fixture, "two-refusals", false, |root| Fault {
            before_checks: Some(support::for_path(
                "src/lib.rs",
                and_also(
                    makes_executable(root, "src/lib.rs"),
                    replaces_the_staged_file(root, "src/lib.rs", b"another file\n"),
                ),
            )),
            trace: Some(std::sync::Arc::clone(&trace)),
            ..support::quiet_fault()
        });
    assert_eq!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::UncertainOutcome)),
        "{result:?}"
    );
    assert_eq!(
        result.changed_paths,
        vec!["README.md".to_owned(), "src/main.rs".to_owned()]
    );
    assert_eq!(result.unresolved_paths, vec!["src/lib.rs".to_owned()]);
    assert!(result.conflicts.is_empty(), "{result:?}");
    assert_eq!(
        states_of(&result),
        [
            PathProgressState::Written,
            PathProgressState::Unresolved,
            PathProgressState::Written
        ],
        "{result:?}"
    );
    assert!(
        result.progress[1]
            .detail
            .contains("permissions changed while this host was publishing over it"),
        "{}",
        result.progress[1].detail
    );
    assert!(
        !result.progress[1]
            .detail
            .contains("is not the file it wrote any more"),
        "{}",
        result.progress[1].detail
    );
    assert_eq!(
        support::read_bytes(&destination, "src/lib.rs"),
        b"pub fn answer() -> u32 { 42 }\n",
        "nothing was published over the path"
    );
    assert_eq!(
        steps_of(&trace)
            .into_iter()
            .filter(|step| step.ends_with(" src/lib.rs"))
            .collect::<Vec<_>>(),
        [
            "before-checks src/lib.rs",
            "permissions src/lib.rs",
            "recheck-content src/lib.rs",
        ],
        "the permission check refused and ended the checks, the recheck ran, and the kept refusal \
         was returned before the hook and the rename"
    );
}

/// Somebody else ruins the repository's index, so that no Git read of it succeeds any more.
#[cfg(not(windows))]
fn ruins_the_index(root: &Path) -> impl Fn() + Send + Sync + 'static {
    let index = root.join(".git").join("index");
    move || {
        std::fs::write(&index, b"not an index").expect("the other writer ruins the index");
        assert_eq!(
            std::fs::read(&index).expect("the index file is readable"),
            b"not an index",
            "the index is ruined"
        );
    }
}

/// Somebody else replaces a file of the destination with a link, which this host's reads refuse.
#[cfg(unix)]
fn replaces_with_a_link(
    root: &Path,
    relative: &'static str,
    target: &'static str,
) -> impl Fn() + Send + Sync + 'static {
    let root = root.to_owned();
    move || {
        std::fs::remove_file(root.join(relative)).expect("the other writer removes the file");
        std::os::unix::fs::symlink(target, root.join(relative))
            .expect("and puts a link at its name");
        assert!(
            std::fs::symlink_metadata(root.join(relative))
                .expect("the name is there")
                .file_type()
                .is_symlink(),
            "the name is a link"
        );
    }
}

/// The mode and the object the index holds for a file, as Git lists them.
#[cfg(not(windows))]
fn index_entry_of(root: &Path, relative: &str) -> (String, String) {
    let listed = git_raw(root, ["ls-files", "--stage", "--", relative]);
    let mut fields = listed.split_whitespace();
    let mode = fields.next().expect("the index holds the file's mode");
    let object = fields.next().expect("the index holds the file's object");
    (mode.to_owned(), object.to_owned())
}

/// Somebody else makes the index hold the object of another tracked file for `relative`, with the
/// mode it had, and leaves the file itself as it is.
#[cfg(not(windows))]
fn indexes_the_object_of(
    root: &Path,
    relative: &'static str,
    other: &'static str,
) -> impl Fn() + Send + Sync + 'static {
    let root = root.to_owned();
    move || {
        let (mode, _) = index_entry_of(&root, relative);
        let (_, object) = index_entry_of(&root, other);
        let entry = format!("{mode},{object},{relative}");
        git_raw(&root, ["update-index", "--cacheinfo", entry.as_str()]);
        assert_eq!(
            index_entry_of(&root, relative),
            (mode, object),
            "the index records the other object"
        );
    }
}

/// Somebody else leaves the index with the three stages of an unresolved merge for `relative`,
/// each holding the object and the mode the file had, so that nothing else about the entry
/// differs from what a request expects.
#[cfg(not(windows))]
fn leaves_the_index_unmerged(
    root: &Path,
    relative: &'static str,
) -> impl Fn() + Send + Sync + 'static {
    let root = root.to_owned();
    move || {
        let (mode, object) = index_entry_of(&root, relative);
        let stages = format!(
            "0 {zero}\t{relative}\n{mode} {object} 1\t{relative}\n{mode} {object} 2\t{relative}\n\
             {mode} {object} 3\t{relative}\n",
            zero = "0".repeat(object.len())
        );
        support::git_raw_fed(&root, ["update-index", "--index-info"], stages.as_bytes());
        let listed = git_raw(&root, ["ls-files", "--stage", "--", relative]);
        assert_eq!(
            listed.lines().count(),
            3,
            "the index lists three stages: {listed}"
        );
        assert!(
            listed.lines().all(|line| !line.contains(" 0\t")),
            "and none of them is the merged entry: {listed}"
        );
    }
}

/// KR-REQ-14.28 and 14.29: a request that checks the index is never published over when the index
/// cannot be read at the recheck. The guard fails closed.
///
/// The index file is ruined before the checks of the second of three paths. The destination's
/// content is what the request expects, so the content read alone would let the path through; the
/// index read fails, and the recheck refuses the path. Nothing is published over it, and the third
/// path, whose recheck reads the index too, is refused the same way. The apply loop stops only for a
/// conflict, and an index that cannot be read is no conflict, so each later path is asked and the
/// apply is not an applied change.
#[cfg(not(windows))]
#[test]
fn a_path_whose_index_cannot_be_read_at_the_recheck_is_unresolved_and_nothing_is_published() {
    let fixture = Fixture::create();
    let (destination, result) =
        support::apply_three_paths(&fixture, "index-unreadable", true, |root| Fault {
            before_checks: Some(support::for_path("src/lib.rs", ruins_the_index(root))),
            ..support::quiet_fault()
        });
    assert_eq!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::UncertainOutcome)),
        "{result:?}"
    );
    assert_eq!(result.changed_paths, vec!["README.md".to_owned()]);
    assert_eq!(
        result.unresolved_paths,
        vec!["src/lib.rs".to_owned(), "src/main.rs".to_owned()]
    );
    assert!(result.conflicts.is_empty(), "{result:?}");
    assert_eq!(
        states_of(&result),
        [
            PathProgressState::Written,
            PathProgressState::Unresolved,
            PathProgressState::Unresolved
        ],
        "{result:?}"
    );
    assert_eq!(
        support::read_bytes(&destination, "README.md"),
        b"the first change\n"
    );
    assert_eq!(
        support::read_bytes(&destination, "src/lib.rs"),
        b"pub fn answer() -> u32 { 42 }\n",
        "nothing was published over the path whose index could not be read"
    );
    support::assert_absent(&destination.join("src/main.rs"));
}

/// KR-REQ-14.28 and 14.29: a destination whose content cannot be read at the recheck is reported
/// with the words of that read, and not with the refusal of an earlier check.
///
/// The second of three paths is replaced by a link before the checks. The permission check cannot
/// open it either and refuses first, so that refusal is kept; the recheck then fails to read the
/// content, and its answer is what the path reports. Nothing is published over the link, and the
/// third path is written.
#[cfg(unix)]
#[test]
fn a_destination_that_cannot_be_read_at_the_recheck_is_unresolved_with_the_read_s_own_words() {
    let fixture = Fixture::create();
    let (destination, result) =
        support::apply_three_paths(&fixture, "content-unreadable", false, |root| Fault {
            before_checks: Some(support::for_path(
                "src/lib.rs",
                replaces_with_a_link(root, "src/lib.rs", "README.md"),
            )),
            ..support::quiet_fault()
        });
    assert_eq!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::UncertainOutcome)),
        "{result:?}"
    );
    assert_eq!(
        result.changed_paths,
        vec!["README.md".to_owned(), "src/main.rs".to_owned()]
    );
    assert_eq!(result.unresolved_paths, vec!["src/lib.rs".to_owned()]);
    assert!(result.conflicts.is_empty(), "{result:?}");
    assert_eq!(
        states_of(&result),
        [
            PathProgressState::Written,
            PathProgressState::Unresolved,
            PathProgressState::Written
        ],
        "{result:?}"
    );
    let detail = &result.progress[1].detail;
    assert!(
        detail.contains("is a link"),
        "the path reports what the read of the destination refused: {detail}"
    );
    assert!(
        !detail.contains("permissions changed"),
        "and not the refusal of the permission check that came before it: {detail}"
    );
    let link = destination.join("src/lib.rs");
    assert!(
        std::fs::symlink_metadata(&link)
            .expect("the name is still there")
            .file_type()
            .is_symlink(),
        "nothing was published over the link"
    );
    assert_eq!(
        std::fs::read_link(&link).expect("the link is readable"),
        Path::new("README.md")
    );
    assert_eq!(
        support::read_bytes(&destination, "src/main.rs"),
        b"fn main() {}\n"
    );
}

/// KR-REQ-14.28 and 14.29: a request that checks the index is told when the object the index holds
/// for a path changed before the checks, by a conflict that stops the apply.
///
/// Only the index entry's object changes: its mode is the one the request expects, the destination's
/// content is as the request expects, and the entry is merged.
#[cfg(not(windows))]
#[test]
fn a_path_whose_index_object_changed_before_the_checks_is_a_conflict_that_stops_the_apply() {
    let fixture = Fixture::create();
    let (destination, result) =
        support::apply_three_paths(&fixture, "index-object", true, |root| Fault {
            before_checks: Some(support::for_path(
                "src/lib.rs",
                indexes_the_object_of(root, "src/lib.rs", "README.md"),
            )),
            ..support::quiet_fault()
        });
    assert_eq!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::ConflictAfterPartialWrites)),
        "{result:?}"
    );
    assert_eq!(result.changed_paths, vec!["README.md".to_owned()]);
    assert_eq!(result.conflicts.len(), 1);
    assert_eq!(result.conflicts[0].path, "src/lib.rs");
    assert_eq!(
        states_of(&result),
        [
            PathProgressState::Written,
            PathProgressState::Conflicted,
            PathProgressState::Skipped
        ],
        "{result:?}"
    );
    assert_eq!(
        support::read_bytes(&destination, "README.md"),
        b"the first change\n"
    );
    support::assert_absent(&destination.join("src/main.rs"));
    assert_eq!(
        support::read_bytes(&destination, "src/lib.rs"),
        b"pub fn answer() -> u32 { 42 }\n",
        "nothing was published over the path"
    );
}

/// KR-REQ-14.28 and 14.29: a request that checks the index is told when the index holds a path as an
/// unresolved merge, by a conflict that stops the apply.
///
/// The three stages each hold the object and the mode the request expects, so the stage is the one
/// thing about the entry that differs.
#[cfg(not(windows))]
#[test]
fn a_path_whose_index_entry_is_unmerged_before_the_checks_is_a_conflict_that_stops_the_apply() {
    let fixture = Fixture::create();
    let (destination, result) =
        support::apply_three_paths(&fixture, "index-unmerged", true, |root| Fault {
            before_checks: Some(support::for_path(
                "src/lib.rs",
                leaves_the_index_unmerged(root, "src/lib.rs"),
            )),
            ..support::quiet_fault()
        });
    assert_eq!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::ConflictAfterPartialWrites)),
        "{result:?}"
    );
    assert_eq!(result.changed_paths, vec!["README.md".to_owned()]);
    assert_eq!(result.conflicts.len(), 1);
    assert_eq!(result.conflicts[0].path, "src/lib.rs");
    assert_eq!(
        states_of(&result),
        [
            PathProgressState::Written,
            PathProgressState::Conflicted,
            PathProgressState::Skipped
        ],
        "{result:?}"
    );
    assert_eq!(
        support::read_bytes(&destination, "README.md"),
        b"the first change\n"
    );
    support::assert_absent(&destination.join("src/main.rs"));
    assert_eq!(
        support::read_bytes(&destination, "src/lib.rs"),
        b"pub fn answer() -> u32 { 42 }\n",
        "nothing was published over the path"
    );
}

/// What the trace of an apply holds, in the order the steps were taken.
fn steps_of(trace: &kr_changeset::apply::Trace) -> Vec<String> {
    trace
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// Asks the service to record the steps of the next apply, and returns the record.
fn tracing(fixture: &Fixture) -> kr_changeset::apply::Trace {
    let trace = kr_changeset::apply::Trace::default();
    fixture.service().inject(Some(Fault {
        trace: Some(std::sync::Arc::clone(&trace)),
        ..support::quiet_fault()
    }));
    trace
}

/// KR-REQ-14.28: the recheck is the last question this host asks of the destination before the
/// rename. Every other check comes before it, and after it come only the test's own hook and the
/// rename or the removal.
///
/// The trace is the record of the steps in the order the apply took them. The first entry is the
/// batch's staging copy, which is read back against its digest before any path starts. The copy
/// that each path's rename publishes is written for that path from memory and is not read back
/// before the rename: the check that stands before it compares the staged file's identity, and
/// nothing more. Inside the recheck the index read comes before the content read, so that no Git
/// run stands between the content read and the rename.
///
/// Two applies are traced: a write over a file the destination holds, with the index checked, and
/// a removal.
#[cfg(not(windows))]
#[test]
fn the_recheck_is_the_last_check_before_the_rename() {
    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "order-source");
    write(&source, "README.md", "the first change\n");
    let source_workspace = fixture.workspace("order-source");
    let record = fixture.capture(source_workspace, &include_everything());
    let destination = ordinary_repository(fixture.work(), "order-destination");
    let workspace = fixture.workspace("order-destination");
    let affected = support::expectations_with_index(&destination, &["README.md"]);
    let limitations = apply::limitations(DestinationClass::SharedExisting);
    let trace = tracing(&fixture);
    let order = support::apply_order(
        reference(&record),
        DestinationClass::SharedExisting,
        workspace,
        &affected,
        &limitations,
    );
    let result = apply::apply(fixture.service(), &order).expect("the apply runs");
    assert_eq!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::Applied)),
        "{result:?}"
    );
    assert_eq!(
        steps_of(&trace),
        [
            "staged-validated",
            "before-checks README.md",
            "permissions README.md",
            "location README.md",
            "staged-identity README.md",
            "recheck-index README.md",
            "recheck-content README.md",
            "before-rename README.md",
            "rename README.md",
        ],
        "a write: every check, then the recheck's index read and then its content read, then the rename"
    );

    // A removal has no staged file and no permissions to carry: it asks the location and rechecks.
    let source = ordinary_repository(fixture.work(), "order-removal-source");
    std::fs::remove_file(source.join("src/lib.rs")).expect("the user deletes a tracked file");
    let source_workspace = fixture.workspace("order-removal-source");
    let record = fixture.capture(source_workspace, &include_everything());
    let destination = ordinary_repository(fixture.work(), "order-removal-destination");
    let workspace = fixture.workspace("order-removal-destination");
    let affected = support::expectations_with_index(&destination, &["src/lib.rs"]);
    let trace = tracing(&fixture);
    let order = support::apply_order(
        reference(&record),
        DestinationClass::SharedExisting,
        workspace,
        &affected,
        &limitations,
    );
    let result = apply::apply(fixture.service(), &order).expect("the removal runs");
    assert_eq!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::Applied)),
        "{result:?}"
    );
    assert_eq!(
        steps_of(&trace),
        [
            "staged-validated",
            "before-checks src/lib.rs",
            "location src/lib.rs",
            "recheck-index src/lib.rs",
            "recheck-content src/lib.rs",
            "before-rename src/lib.rs",
            "remove src/lib.rs",
        ],
        "a removal: the location, then the recheck, then the removal"
    );
}

/// KR-REQ-14.28 and 14.29: a staged file that somebody else replaced after the last check is
/// published, and the read-back after the rename finds other content than this host installed.
///
/// The path is unresolved and the apply is an uncertain outcome. The destination holds the other
/// file's bytes, and the before version holds what the destination held before the apply, which is
/// what a person recovers from. This is the window this host does not close: the check that
/// compares the staged file's identity stands before the last moment a writer can act.
#[cfg(not(windows))]
#[test]
fn a_staged_file_replaced_after_the_last_check_is_published_and_found_by_the_read_back() {
    let fixture = Fixture::create();
    let (destination, result) =
        support::apply_three_paths(&fixture, "late-replace", false, |root| Fault {
            before_rename: Some(support::for_path(
                "src/lib.rs",
                replaces_the_staged_file(root, "src/lib.rs", b"another file\n"),
            )),
            ..support::quiet_fault()
        });
    assert_eq!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::UncertainOutcome)),
        "{result:?}"
    );
    assert_eq!(
        result.changed_paths,
        vec!["README.md".to_owned(), "src/main.rs".to_owned()]
    );
    assert_eq!(result.unresolved_paths, vec!["src/lib.rs".to_owned()]);
    assert_eq!(
        support::read_bytes(&destination, "src/lib.rs"),
        b"another file\n",
        "the rename published the other file"
    );
    assert!(
        result.progress[1]
            .detail
            .contains("the destination holds something other than the content this host installed"),
        "{}",
        result.progress[1].detail
    );
    assert_eq!(
        support::before_version_content(fixture.service(), &result, "src/lib.rs"),
        b"pub fn answer() -> u32 { 42 }\n",
        "what the destination held before the apply is recoverable"
    );
}

/// The exit code a child ends itself with once one path of its apply has settled.
#[cfg(not(windows))]
const ENDS_AFTER_ONE_PATH: i32 = 23;

/// The exit code a child ends itself with inside the second path's last window, after the recheck.
#[cfg(not(windows))]
const ENDS_BEFORE_THE_SECOND_RENAME: i32 = 24;

/// What a child that writes a file does, or an applying child's host and request, by variable.
#[cfg(not(windows))]
const FILE: &str = "KR_APPLY_CASES_FILE";
#[cfg(not(windows))]
const BYTES: &str = "KR_APPLY_CASES_BYTES";
#[cfg(not(windows))]
const RUNTIME: &str = "KR_APPLY_CASES_RUNTIME";
#[cfg(not(windows))]
const STATE: &str = "KR_APPLY_CASES_STATE";
#[cfg(not(windows))]
const CHANGE_SET: &str = "KR_APPLY_CASES_CHANGE_SET";
#[cfg(not(windows))]
const VERSION: &str = "KR_APPLY_CASES_VERSION";
#[cfg(not(windows))]
const WORKSPACE: &str = "KR_APPLY_CASES_WORKSPACE";
#[cfg(not(windows))]
const ACTION: &str = "KR_APPLY_CASES_ACTION";
#[cfg(not(windows))]
const DESTINATION: &str = "KR_APPLY_CASES_DESTINATION";

/// The part another process plays in a case, named by the variable the parent sets. A test program
/// that was not started to play a part has no variable, and this test passes at once.
#[cfg(not(windows))]
#[test]
fn a_child_of_the_apply_cases_acts_by_its_role() {
    let Some(role) = std::env::var_os(support::CHILD_ROLE) else {
        return;
    };
    match role.to_str() {
        Some("write") => {
            std::fs::write(
                support::child_variable(FILE),
                support::child_variable(BYTES).as_encoded_bytes(),
            )
            .expect("the child writes the file");
        }
        Some("apply-and-end-after-one-path") => {
            apply_in_the_child(Fault {
                after_paths: 1,
                act: Some(std::sync::Arc::new(|| {
                    std::process::exit(ENDS_AFTER_ONE_PATH);
                })),
                ..support::quiet_fault()
            });
        }
        Some("apply-and-end-before-the-second-rename") => {
            apply_in_the_child(Fault {
                before_rename: Some(std::sync::Arc::new(|path: &str| {
                    if path == "src/lib.rs" {
                        std::process::exit(ENDS_BEFORE_THE_SECOND_RENAME);
                    }
                    true
                })),
                ..support::quiet_fault()
            });
        }
        other => panic!("a child was started for a part nobody knows: {other:?}"),
    }
}

/// What the child does: opens the host the parent made, from its folders, and applies the version
/// the parent captured to the destination the parent made, until its fault ends the child. A child
/// that is not ended by its fault has failed for another reason, and says so with a panic.
#[cfg(not(windows))]
fn apply_in_the_child(fault: Fault) {
    let service = support::open_host_of(
        Path::new(&support::child_variable(RUNTIME)),
        Path::new(&support::child_variable(STATE)),
    );
    let text = |name: &str| {
        support::child_variable(name)
            .into_string()
            .expect("text the parent set")
    };
    let version = kr_protocol::changeset::VersionRef {
        change_set_id: text(CHANGE_SET).parse().expect("the change set's identity"),
        version: kr_protocol::ids::ChangeSetVersion::new(
            text(VERSION).parse().expect("the version's number"),
        ),
    };
    let destination = std::path::PathBuf::from(support::child_variable(DESTINATION));
    let affected = expectations(&destination, &["README.md", "src/lib.rs"]);
    let limitations = apply::limitations(DestinationClass::SharedExisting);
    service.inject(Some(fault));
    let order = ApplyOrder {
        action_id: text(ACTION).parse().expect("the action's identity"),
        ..support::apply_order(
            version,
            DestinationClass::SharedExisting,
            text(WORKSPACE).parse().expect("the workspace's identity"),
            &affected,
            &limitations,
        )
    };
    let outcome = apply::apply(&service, &order);
    panic!("the child's apply was never ended by its fault: {outcome:?}");
}

/// Starts a child that applies the captured version to the destination and ends itself where its
/// role says, and returns how it ended.
#[cfg(not(windows))]
fn run_an_applying_child(
    fixture: &Fixture,
    role: &str,
    record: &kr_protocol::changeset::ChangeSetVersionRecord,
    destination: &Path,
    workspace: kr_protocol::ids::WorkspaceId,
    action: kr_protocol::ids::ActionId,
) -> std::process::ExitStatus {
    support::run_child(
        role,
        &[
            (RUNTIME, fixture.host().paths().runtime_root().into()),
            (STATE, fixture.host().paths().state_root().into()),
            (CHANGE_SET, record.change_set_id.to_string().into()),
            (VERSION, record.version.get().to_string().into()),
            (WORKSPACE, workspace.to_string().into()),
            (ACTION, action.to_string().into()),
            (DESTINATION, destination.into()),
        ],
    )
}

/// Starts a child that writes one file with the given bytes, waits for it, and requires that it
/// ended well.
#[cfg(not(windows))]
fn a_process_writes(file: &Path, bytes: &str) {
    let status = support::run_child(
        "write",
        &[(FILE, file.into()), (BYTES, bytes.to_owned().into())],
    );
    assert!(
        status.success(),
        "the writing process ended badly: {status}"
    );
    assert_eq!(
        std::fs::read(file).expect("the file the process wrote is readable"),
        bytes.as_bytes(),
        "the process's bytes landed"
    );
}

/// Whether no staging directory of an apply is left in a directory.
#[cfg(not(windows))]
fn no_staging_left_in(directory: &Path) -> bool {
    std::fs::read_dir(directory)
        .expect("the directory is readable")
        .all(|entry| {
            !entry
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .starts_with(".kr-apply-")
        })
}

/// KR-REQ-14.28 and 14.29: a real process that writes the next path of an apply, after one path has
/// settled and before the recheck of the next, is found as a conflict after partial writes.
///
/// The writer is another process, started and waited for from inside the apply's own hook. The first
/// path is changed, the one conflict names the second, and the other process's bytes are still in
/// the destination.
#[cfg(not(windows))]
#[test]
fn a_process_writing_before_the_recheck_is_found_as_a_conflict_after_partial_writes() {
    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "process-source");
    write(&source, "README.md", "the first change\n");
    write(&source, "src/lib.rs", "pub fn answer() -> u32 { 43 }\n");
    let source_workspace = fixture.workspace("process-source");
    let record = fixture.capture(source_workspace, &include_everything());

    let destination = ordinary_repository(fixture.work(), "process-destination");
    let workspace = fixture.workspace("process-destination");
    let affected = expectations(&destination, &["README.md", "src/lib.rs"]);
    let limitations = apply::limitations(DestinationClass::SharedExisting);
    let racing = destination.join("src/lib.rs");
    fixture.service().inject(Some(Fault {
        after_paths: 1,
        act: Some(std::sync::Arc::new(move || {
            a_process_writes(&racing, "a process wrote this\n");
        })),
        ..support::quiet_fault()
    }));
    let order = support::apply_order(
        reference(&record),
        DestinationClass::SharedExisting,
        workspace,
        &affected,
        &limitations,
    );
    let result = apply::apply(fixture.service(), &order).expect("the apply reports what happened");
    assert_eq!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::ConflictAfterPartialWrites)),
        "{result:?}"
    );
    assert_eq!(result.changed_paths, vec!["README.md".to_owned()]);
    assert_eq!(result.conflicts.len(), 1);
    assert_eq!(result.conflicts[0].path, "src/lib.rs");
    assert_eq!(
        support::read_bytes(&destination, "README.md"),
        b"the first change\n"
    );
    assert_eq!(
        support::read_bytes(&destination, "src/lib.rs"),
        b"a process wrote this\n",
        "the other process's bytes are still there: this host did not write over them"
    );
}

/// KR-REQ-14.28 and 14.29: a real process that writes the destination after the last recheck is
/// the window this host does not close. The apply reports what it did and does not claim more.
///
/// The writer is another process, started and waited for from inside the hook that stands behind
/// the recheck. The rename lands over what the process wrote. The version captured before the apply
/// holds what the destination held before it, which is what a person recovers; it was captured
/// before the process wrote, so it cannot hold the process's bytes, and the answer says that this
/// host does not claim to have captured every intermediate version.
#[cfg(not(windows))]
#[test]
fn a_process_writing_after_the_recheck_is_overwritten_and_the_before_version_holds_the_original() {
    let fixture = Fixture::create();
    let source = ordinary_repository(fixture.work(), "late-process-source");
    write(&source, "README.md", "the change this apply carries\n");
    let source_workspace = fixture.workspace("late-process-source");
    let record = fixture.capture(source_workspace, &include_everything());

    let destination = ordinary_repository(fixture.work(), "late-process-destination");
    let workspace = fixture.workspace("late-process-destination");
    let affected = expectations(&destination, &["README.md"]);
    let limitations = apply::limitations(DestinationClass::SharedExisting);
    let racing = destination.join("README.md");
    let acted = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    fixture.service().inject(Some(Fault {
        before_rename: Some(support::for_path(
            "README.md",
            noting(&acted, move || {
                a_process_writes(&racing, "a process wrote this\n");
            }),
        )),
        ..support::quiet_fault()
    }));
    let order = support::apply_order(
        reference(&record),
        DestinationClass::SharedExisting,
        workspace,
        &affected,
        &limitations,
    );
    let result = apply::apply(fixture.service(), &order).expect("the apply runs");
    assert!(
        acted.load(std::sync::atomic::Ordering::SeqCst),
        "the other process wrote at the hook, and its bytes landed before the rename"
    );
    assert_eq!(
        result.outcome,
        Nullable(Some(ApplyOutcomeClass::Applied)),
        "{result:?}"
    );
    assert_eq!(
        support::read_bytes(&destination, "README.md"),
        b"the change this apply carries\n"
    );
    assert_eq!(
        support::before_version_content(fixture.service(), &result, "README.md"),
        b"a repository\n",
        "what the destination held before the apply is recoverable; the process's bytes are not claimed"
    );
    assert!(
        result
            .limitations
            .iter()
            .any(|line| line.contains("does not claim to have captured every intermediate")),
        "and the answer says what it does not claim: {:?}",
        result.limitations
    );
}

/// Two paths whose version a child applies: the repositories, the workspace and the captured version.
#[cfg(not(windows))]
struct ForTheChild {
    destination: std::path::PathBuf,
    workspace: kr_protocol::ids::WorkspaceId,
    record: kr_protocol::changeset::ChangeSetVersionRecord,
}

/// Captures a version that changes both paths of a repository and makes the destination it applies
/// to, in the parent's host.
#[cfg(not(windows))]
fn a_version_for_the_child(fixture: &Fixture, name: &str) -> ForTheChild {
    let source = ordinary_repository(fixture.work(), &format!("{name}-source"));
    write(&source, "README.md", "the first change\n");
    write(&source, "src/lib.rs", "pub fn answer() -> u32 { 43 }\n");
    let source_workspace = fixture.workspace(&format!("{name}-source"));
    let record = fixture.capture(source_workspace, &include_everything());
    let destination = ordinary_repository(fixture.work(), &format!("{name}-destination"));
    let workspace = fixture.workspace(&format!("{name}-destination"));
    ForTheChild {
        destination,
        workspace,
        record,
    }
}

/// What a replacement service finds, once the child that applied two paths has ended itself: an
/// interrupted apply with the first path changed and the second unresolved, the destination as the
/// child left it, and the before version, which holds both files as they were before the apply.
#[cfg(not(windows))]
fn assert_settled_as_interrupted_after_the_first_path(
    replacement: &kr_changeset::ChangeSetService,
    action: kr_protocol::ids::ActionId,
    destination: &Path,
) -> kr_protocol::changeset::DiffApplyResult {
    let settled = apply::read_apply(replacement, action).expect("the apply is recorded");
    assert_eq!(
        settled.outcome,
        Nullable(Some(ApplyOutcomeClass::InterruptedApply)),
        "{settled:?}"
    );
    assert_eq!(settled.changed_paths, vec!["README.md".to_owned()]);
    assert_eq!(settled.unresolved_paths, vec!["src/lib.rs".to_owned()]);
    assert_eq!(settled.recovery.after_version, Nullable(None));
    for (path, content) in [
        ("README.md", &b"a repository\n"[..]),
        ("src/lib.rs", &b"pub fn answer() -> u32 { 42 }\n"[..]),
    ] {
        assert_eq!(
            support::before_version_content(replacement, &settled, path),
            content,
            "{path} as the destination held it before the apply"
        );
    }
    assert_eq!(
        support::read_bytes(destination, "README.md"),
        b"the first change\n",
        "the first path landed"
    );
    assert_eq!(
        support::read_bytes(destination, "src/lib.rs"),
        b"pub fn answer() -> u32 { 42 }\n",
        "the second path was never written"
    );
    settled
}

/// KR-REQ-14.28 and 14.29, and KR-ACC-030: a process that ends between two installations leaves an
/// apply nobody decided, and the service that starts next settles it as an interrupted apply.
///
/// The process is a child that applies two paths and ends itself, with an exit code of its own,
/// once the first has settled. The parent checks that code first, so that a child that failed for
/// another reason is not read as a crash. The replacement service then names one path as changed
/// and one as unresolved, lists the version before the apply, and finds no staging name beside the
/// destination: the first path's own name was taken away when that path completed, and none was made
/// for the second.
#[cfg(not(windows))]
#[test]
fn a_process_that_ends_between_two_installations_is_settled_by_the_next_service() {
    let fixture = Fixture::create();
    let ForTheChild {
        destination,
        workspace,
        record,
    } = a_version_for_the_child(&fixture, "ends-between");
    let action = kr_protocol::ids::ActionId::new(kr_ipc::new_uuid());
    let status = run_an_applying_child(
        &fixture,
        "apply-and-end-after-one-path",
        &record,
        &destination,
        workspace,
        action,
    );
    assert_eq!(
        status.code(),
        Some(ENDS_AFTER_ONE_PATH),
        "the child ended for another reason than its own exit: {status}"
    );

    let replacement = fixture.reopen();
    let open = apply::read_apply(&replacement, action).expect("the apply is recorded");
    assert_eq!(
        open.outcome,
        Nullable(None),
        "an apply nothing decided has no class"
    );
    let recovery = replacement.recover_before_serving().expect("recovery runs");
    assert_eq!(recovery.applies_settled, 1);
    assert_settled_as_interrupted_after_the_first_path(&replacement, action, &destination);
    assert!(
        no_staging_left_in(&destination) && no_staging_left_in(&destination.join("src")),
        "no staging name stands beside the destination's files"
    );
}

/// KR-REQ-14.28 and 14.29, and KR-ACC-030: a process that ends after the recheck of a path and
/// before its rename leaves a staged name beside the destination and an apply nobody decided, and
/// the service that starts next takes away that name through the journal's record and nothing else.
///
/// The process is a child that applies two paths and ends itself, with an exit code of its own,
/// inside the hook that stands behind the second path's recheck, once the first path has completed.
/// The parent checks that code first. The second destination is unchanged, the before version is
/// kept, the second path's own staging directory is removed by the recovery and its name is free
/// again, and the journal's record of it is cleared.
#[cfg(not(windows))]
#[test]
fn a_process_that_ends_between_the_recheck_and_the_rename_is_settled_by_the_next_service() {
    let fixture = Fixture::create();
    let ForTheChild {
        destination,
        workspace,
        record,
    } = a_version_for_the_child(&fixture, "ends-late");
    let action = kr_protocol::ids::ActionId::new(kr_ipc::new_uuid());
    let status = run_an_applying_child(
        &fixture,
        "apply-and-end-before-the-second-rename",
        &record,
        &destination,
        workspace,
        action,
    );
    assert_eq!(
        status.code(),
        Some(ENDS_BEFORE_THE_SECOND_RENAME),
        "the child ended for another reason than its own exit: {status}"
    );
    let staged = destination.join("src").join(staged_entry("src/lib.rs"));
    assert!(
        staged.is_dir(),
        "the second path's staging directory is beside the destination, waiting for a rename that never happened"
    );

    let replacement = fixture.reopen();
    let open = apply::read_apply(&replacement, action).expect("the apply is recorded");
    assert_eq!(open.outcome, Nullable(None));
    assert_eq!(
        open.recovery.staged_leftovers,
        vec!["src/lib.rs".to_owned()],
        "the journal names the path whose temporary is still there"
    );
    let recovery = replacement.recover_before_serving().expect("recovery runs");
    assert_eq!(recovery.applies_settled, 1);
    assert_eq!(recovery.staged_removed, 1, "it took away its own temporary");
    assert_eq!(recovery.staged_left, 0);
    assert!(!staged.exists(), "and the name is free again");
    let settled =
        assert_settled_as_interrupted_after_the_first_path(&replacement, action, &destination);
    assert!(
        settled.recovery.staged_leftovers.is_empty(),
        "and the journal's record of it is cleared"
    );
}
