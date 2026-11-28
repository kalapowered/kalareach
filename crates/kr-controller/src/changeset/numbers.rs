//! The numbers a paired device is shown for the versions of a change set.
//!
//! A device whose history reaches back to a moment is shown a version as the host's number plus an
//! offset that only the host can draw, and only from the first version its history reaches (the
//! change set's floor). A version below the floor is not shown, so the numbers say nothing of how
//! many versions came before the first one the device is shown. A reference to a version that is
//! not shown is empty where the field may be, and where the field is required the entry that holds
//! it is left out; a reference is exact, and is never moved to the floor.
//!
//! A device whose history reaches back to the beginning of time is shown the host's own numbers.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use kr_changeset::ChangeSetService;
use kr_changeset::materialise::DECLARED_OUTPUTS_NOTE;
use kr_protocol::changeset::{
    ChangeSetVersionRecord, ChangeSetVersionSummary, ChangesetCaptureResult, ChangesetReadResult,
    DiffApplyResult, DiffReadResult, EvidenceReference, MaterialisationRecord,
    MaterialisationResult, Provenance, VersionRef,
};
use kr_protocol::ids::{ChangeSetId, ChangeSetVersion};
use kr_protocol::numbering::{OFFSET_FLOOR, Offset};
use kr_protocol::scalars::{Nullable, TimestampMs};

use crate::attention::AttentionModule;

/// The words a device whose history has a bound is told for the proposal an apply made, in place
/// of the host's own, which name the version that was applied and its change set.
const APPLY_PROPOSAL: &str =
    "an apply of a version of a change set to a proposal, which wrote to no working tree";

/// The words a device whose history has a bound is told for the attestation of a result whose
/// materialisation was changed while it was in use, in place of the host's own, which name the
/// two versions it speaks of.
const CHANGED_MATERIALISATION: &str = "this materialisation was changed while it was in use, so \
this result attests no version at all: it says nothing about the version it was made from, and it \
does not say that the version the directory held is what the run read either. The directory's \
version is what it held when the result was recorded, read and stored then, and which of them a \
command actually read is not something this host can show";

/// Whether a version was made by an apply or a revert.
fn made_by_an_apply(method: &str) -> bool {
    matches!(method, "diff.apply" | "diff.revert")
}

/// The attestation of a result whose materialisation was changed, told in words that name no
/// version. The host's sentence that names the declared output paths follows the attestation
/// proper and holds no version, so it stays.
fn changed_materialisation(attestation: &str) -> String {
    match attestation.find(DECLARED_OUTPUTS_NOTE) {
        Some(at) => format!("{CHANGED_MATERIALISATION}{}", &attestation[at..]),
        None => CHANGED_MATERIALISATION.to_owned(),
    }
}

/// What the versions of one change set are shown as.
#[derive(Clone, Copy, Debug)]
struct Numbers {
    /// The first version the device's history reaches.
    floor: u64,
    /// The host's number turned into the device's, and back.
    offset: Offset,
}

/// Where the floor and the offset of a change set come from: its first reached version and the
/// offset its versions are shown by, or nothing when no version of it is reached.
pub(crate) type Source = Box<dyn Fn(ChangeSetId) -> Option<(u64, u64)> + Send + Sync>;

/// The numbers one device is shown for the versions of the change sets an answer names.
///
/// The floor of each change set is read once, on the first call about it, and kept for the life of
/// the value: a request is numbered by one reading, and the floor is read before the version it
/// judges.
pub(crate) struct VersionNumbers {
    /// Where a floor and an offset are read from, or nothing for a device that is shown the host's
    /// own numbers.
    source: Option<Source>,
    known: Mutex<BTreeMap<ChangeSetId, Option<Numbers>>>,
}

impl VersionNumbers {
    /// The numbers of a device whose history reaches back to `bound` milliseconds: the host's own
    /// when the bound is zero, which is the beginning of time, and otherwise the numbers the change
    /// set's store and the attention store's key give.
    pub(crate) fn new(
        service: Arc<ChangeSetService>,
        attention: Arc<AttentionModule>,
        bound: u64,
    ) -> Self {
        if bound == 0 {
            return Self::from_source(None);
        }
        Self::from_source(Some(Box::new(move |change_set_id| {
            let floor = service
                .reach_floor(change_set_id, TimestampMs::new(bound))
                .ok()
                .flatten()?;
            let offset = attention.change_set_offset(change_set_id, bound).ok()?;
            Some((floor.get(), offset))
        })))
    }

    pub(crate) fn from_source(source: Option<Source>) -> Self {
        Self {
            source,
            known: Mutex::new(BTreeMap::new()),
        }
    }

    /// Returns what the versions of one change set are shown as, or nothing when no version of it
    /// is at or after the moment the device's history reaches back to, when there is no such change
    /// set or when the store cannot be read: nothing of it is shown then.
    fn of(&self, change_set_id: ChangeSetId) -> Option<Numbers> {
        let Some(source) = self.source.as_ref() else {
            return Some(Numbers {
                floor: 0,
                offset: Offset::new(0, 0, OFFSET_FLOOR - 1),
            });
        };
        let mut known = self
            .known
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(held) = known.get(&change_set_id) {
            return *held;
        }
        let found = source(change_set_id).map(|(floor, offset)| Numbers {
            floor,
            offset: Offset::new(offset, floor, OFFSET_FLOOR - 1),
        });
        known.insert(change_set_id, found);
        found
    }

    /// Reads the floor of one change set, so that it is read before the version it judges.
    pub(crate) fn prime(&self, change_set_id: ChangeSetId) {
        let _ = self.of(change_set_id);
    }

    /// Judges one version of a change set for this device and returns the host's number of it when
    /// the device reaches it.
    ///
    /// The floor of the change set is read first, and then `read` reads the version, which is the
    /// one named or the latest, and gives its number only when the grant's other tests admit it.
    /// The floor test stands beside those tests, so a version recorded after the floor was read,
    /// and dated before the moment the history reaches back to, is refused by its date.
    pub(crate) fn reached(
        &self,
        change_set_id: ChangeSetId,
        read: impl FnOnce() -> Option<ChangeSetVersion>,
    ) -> Option<ChangeSetVersion> {
        self.prime(change_set_id);
        let version = read()?;
        self.reaches(VersionRef {
            change_set_id,
            version,
        })
        .then_some(version)
    }

    /// Whether this device is shown one version: it is at or above the first one its history
    /// reaches.
    pub(crate) fn reaches(&self, version: VersionRef) -> bool {
        self.of(version.change_set_id)
            .is_some_and(|numbers| version.version.get() >= numbers.floor)
    }

    /// Returns the host's number of the version a device names by the number it was shown, when the
    /// number is one that it was shown: a number in the range from the first version it reaches.
    pub(crate) fn turned_back(
        &self,
        change_set_id: ChangeSetId,
        shown: ChangeSetVersion,
    ) -> Option<ChangeSetVersion> {
        self.of(change_set_id)?
            .offset
            .cursor(shown.get())
            .map(ChangeSetVersion::new)
    }

    /// Returns the number a version is shown by, or nothing when it is not shown.
    fn number(
        &self,
        change_set_id: ChangeSetId,
        version: ChangeSetVersion,
    ) -> Option<ChangeSetVersion> {
        let numbers = self.of(change_set_id)?;
        (version.get() >= numbers.floor)
            .then(|| ChangeSetVersion::new(numbers.offset.shown(version.get())))
    }

    /// Returns a version reference in the device's number, or nothing when it is not shown.
    pub(crate) fn shown_ref(&self, reference: VersionRef) -> Option<VersionRef> {
        Some(VersionRef {
            change_set_id: reference.change_set_id,
            version: self.number(reference.change_set_id, reference.version)?,
        })
    }

    /// A reference a record may leave empty: empty when the version is not shown.
    fn nullable(&self, reference: Nullable<VersionRef>) -> Nullable<VersionRef> {
        Nullable(reference.0.and_then(|reference| self.shown_ref(reference)))
    }

    /// A provenance whose source version is not shown names no source and gives no sentence about
    /// it, because both would name it. The proposal an apply made is told in words that name no
    /// version, because the host's own words name the one that was applied and its change set.
    fn provenance(&self, mut provenance: Provenance) -> Provenance {
        if provenance.derived_from.0.is_some() {
            provenance.derived_from = self.nullable(provenance.derived_from);
            if provenance.derived_from.0.is_none() {
                provenance.derivation.clear();
            } else if self.source.is_some() && made_by_an_apply(&provenance.method) {
                provenance.derivation = APPLY_PROPOSAL.to_owned();
            }
        }
        provenance
    }

    /// A version's record in the device's number, or nothing when the version is not shown.
    pub(crate) fn record(
        &self,
        mut record: ChangeSetVersionRecord,
    ) -> Option<ChangeSetVersionRecord> {
        record.version = self.number(record.change_set_id, record.version)?;
        record.provenance = self.provenance(record.provenance);
        Some(record)
    }

    fn summary(&self, mut summary: ChangeSetVersionSummary) -> Option<ChangeSetVersionSummary> {
        summary.version = self.number(summary.change_set_id, summary.version)?;
        summary.derived_from = self.nullable(summary.derived_from);
        Some(summary)
    }

    /// A materialisation names its version in a field that is always there, so one whose version is
    /// not shown is left out.
    pub(crate) fn materialisation(
        &self,
        mut record: MaterialisationRecord,
    ) -> Option<MaterialisationRecord> {
        record.version = self.shown_ref(record.version)?;
        Some(record)
    }

    /// A result in the device's numbers. The attestation of a result whose materialisation was
    /// changed is told in words that name no version, because the host's own words name two.
    fn result(&self, mut result: MaterialisationResult) -> Option<MaterialisationResult> {
        if self.source.is_some() && result.derived_output_version.0.is_some() {
            result.attestation = changed_materialisation(&result.attestation);
        }
        result.input_version = self.shown_ref(result.input_version)?;
        result.tested_version = self.nullable(result.tested_version);
        result.derived_output_version = self.nullable(result.derived_output_version);
        Some(result)
    }

    fn evidence(&self, mut evidence: EvidenceReference) -> Option<EvidenceReference> {
        evidence.version = self.shown_ref(evidence.version)?;
        Some(evidence)
    }

    /// The answer to `changeset.read` in the device's numbers, or nothing when the version it reads
    /// is not shown.
    pub(crate) fn read(&self, read: ChangesetReadResult) -> Option<ChangesetReadResult> {
        Some(ChangesetReadResult {
            version: self.record(read.version)?,
            versions: read
                .versions
                .into_iter()
                .filter_map(|summary| self.summary(summary))
                .collect(),
            materialisations: read
                .materialisations
                .into_iter()
                .filter_map(|record| self.materialisation(record))
                .collect(),
            results: read
                .results
                .into_iter()
                .filter_map(|result| self.result(result))
                .collect(),
            evidence: read
                .evidence
                .into_iter()
                .filter_map(|evidence| self.evidence(evidence))
                .collect(),
        })
    }

    /// The answer to a capture in the device's numbers, or nothing when the version it recorded is
    /// not shown.
    pub(crate) fn capture(&self, result: ChangesetCaptureResult) -> Option<ChangesetCaptureResult> {
        Some(ChangesetCaptureResult {
            version: self.record(result.version)?,
            ..result
        })
    }

    /// The answer to `diff.read` in the device's numbers.
    pub(crate) fn diff(&self, mut result: DiffReadResult) -> DiffReadResult {
        result.source_version = self.nullable(result.source_version);
        result
    }

    /// The answer to an apply or a revert in the device's numbers, or nothing when the version it
    /// applied is not shown.
    pub(crate) fn apply(&self, mut result: DiffApplyResult) -> Option<DiffApplyResult> {
        result.applied_version = self.shown_ref(result.applied_version)?;
        result.proposal_version = self.nullable(result.proposal_version);
        result.recovery.before_version = self.nullable(result.recovery.before_version);
        result.recovery.after_version = self.nullable(result.recovery.after_version);
        result.recovery.applied_version = self.nullable(result.recovery.applied_version);
        Some(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kr_protocol::changeset::{
        EvidenceKind, EvidenceReference, ExecutionReceipt, TestedSource, ToolIdentity,
    };
    use kr_protocol::ids::{ActorId, EnvironmentId, MaterialisationId};
    use kr_protocol::scalars::U64;

    const OFFSET: u64 = OFFSET_FLOOR + 12_345;

    fn change_set(_which: u8) -> ChangeSetId {
        ChangeSetId::new(kr_ipc::new_uuid())
    }

    fn version(change_set_id: ChangeSetId, version: u64) -> VersionRef {
        VersionRef {
            change_set_id,
            version: ChangeSetVersion::new(version),
        }
    }

    /// One change set whose first reached version is 4, shown by `OFFSET`; every other has none.
    fn numbers(only: ChangeSetId) -> VersionNumbers {
        VersionNumbers::from_source(Some(Box::new(move |asked| {
            (asked == only).then_some((4, OFFSET))
        })))
    }

    /// KR-REQ-10.49: a version at or above the first one the device reaches is shown as the host's
    /// number plus the offset, a version below it is not shown, and a gap or a hole stays a gap or
    /// a hole in the numbers.
    #[test]
    fn a_version_is_shown_as_the_hosts_number_plus_the_offset_from_the_first_it_reaches() {
        let cs = change_set(1);
        let numbers = numbers(cs);
        assert_eq!(
            numbers.shown_ref(version(cs, 4)),
            Some(version(cs, OFFSET + 4))
        );
        assert_eq!(
            numbers.shown_ref(version(cs, 9)),
            Some(version(cs, OFFSET + 9))
        );
        assert_eq!(numbers.shown_ref(version(cs, 3)), None, "below the floor");
        assert_eq!(
            numbers.shown_ref(version(change_set(2), 9)),
            None,
            "a change set none of whose versions is reached"
        );
        // A version left out for scope or deleted leaves a gap: the numbers shown differ by what
        // the host's differ by.
        let five = numbers
            .shown_ref(version(cs, 5))
            .expect("shown")
            .version
            .get();
        let seven = numbers
            .shown_ref(version(cs, 7))
            .expect("shown")
            .version
            .get();
        assert_eq!(seven - five, 2);
    }

    /// KR-REQ-10.49: a number a device sends back is turned into the host's only when it is one the
    /// device was shown: the host's own number, the offset, a number below the first one shown and
    /// one past the version space are not, and every number below the first answers alike.
    #[test]
    fn only_a_number_the_device_was_shown_is_turned_back() {
        let cs = change_set(1);
        let numbers = numbers(cs);
        let back = |shown: u64| numbers.turned_back(cs, ChangeSetVersion::new(shown));
        assert_eq!(back(OFFSET + 4), Some(ChangeSetVersion::new(4)));
        assert_eq!(back(OFFSET + 9), Some(ChangeSetVersion::new(9)));
        for refused in [0, 1, 4, 9, OFFSET, OFFSET + 1, OFFSET + 3, u64::MAX] {
            assert_eq!(back(refused), None, "{refused}");
        }
        assert_eq!(
            numbers.turned_back(change_set(2), ChangeSetVersion::new(OFFSET + 9)),
            None,
            "a change set none of whose versions is reached"
        );
    }

    /// KR-REQ-10.49: a reference is exact. Where the field may be empty a version that is not shown
    /// leaves it empty, and never moves it to the first version shown; where the field is required
    /// the entry that holds it is left out and nothing says that one was.
    #[test]
    fn a_reference_to_a_version_that_is_not_shown_is_empty_or_leaves_its_entry_out() {
        let cs = change_set(1);
        let numbers = numbers(cs);
        let hidden = version(cs, 3);
        let shown = version(cs, 6);
        assert_eq!(numbers.nullable(Nullable::some(hidden)), Nullable::null());
        assert_eq!(
            numbers.nullable(Nullable::some(shown)),
            Nullable::some(version(cs, OFFSET + 6))
        );
        let evidence = |version| EvidenceReference {
            version,
            kind: EvidenceKind::TestResult,
            detail: String::new(),
            recorded_at_ms: TimestampMs::new(1),
        };
        assert_eq!(numbers.evidence(evidence(hidden)), None, "left out");
        assert_eq!(
            numbers.evidence(evidence(shown)).map(|kept| kept.version),
            Some(version(cs, OFFSET + 6))
        );
    }

    /// A device that is shown the host's own numbers has every version as it is, and a number it
    /// sends is the host's.
    #[test]
    fn a_device_whose_history_starts_at_the_beginning_of_time_is_shown_the_hosts_numbers() {
        let cs = change_set(1);
        let numbers = VersionNumbers::from_source(None);
        assert_eq!(numbers.shown_ref(version(cs, 1)), Some(version(cs, 1)));
        assert_eq!(
            numbers.turned_back(cs, ChangeSetVersion::new(7)),
            Some(ChangeSetVersion::new(7))
        );
    }

    /// The words the host stores for the proposal that an apply made, as the apply writes them.
    fn stored_proposal_words(source: VersionRef) -> String {
        format!(
            "an apply of change set {} version {} to a proposal, which wrote to no working tree",
            source.change_set_id,
            source.version.get()
        )
    }

    fn provenance_of(
        method: &str,
        derived_from: Option<VersionRef>,
        derivation: String,
    ) -> Provenance {
        Provenance {
            actor_id: ActorId::new("local:test").expect("a principal"),
            method: method.to_owned(),
            session_id: Nullable::null(),
            workflow_run_id: Nullable::null(),
            derived_from: Nullable(derived_from),
            derivation,
            note: String::new(),
        }
    }

    /// KR-REQ-10.49: the proposal that an apply or a revert made is told to a device whose history
    /// has a bound in words that name no version; a device whose history reaches every moment, and
    /// a version that no apply made, keep the host's own words; a source version that is not shown
    /// leaves no sentence at all.
    #[test]
    fn the_proposal_an_apply_made_is_told_without_its_source_to_a_device_with_a_bound() {
        let cs = change_set(1);
        let bounded = numbers(cs);
        let from_the_start = VersionNumbers::from_source(None);
        let source = version(cs, 6);
        let stored = stored_proposal_words(source);

        for method in ["diff.apply", "diff.revert"] {
            let told = bounded.provenance(provenance_of(method, Some(source), stored.clone()));
            assert_eq!(told.derivation, APPLY_PROPOSAL, "{method}");
            assert_eq!(told.derived_from, Nullable::some(version(cs, OFFSET + 6)));
            assert!(
                !told.derivation.contains(&cs.to_string()),
                "the sentence names no change set"
            );

            let kept =
                from_the_start.provenance(provenance_of(method, Some(source), stored.clone()));
            assert_eq!(kept.derivation, stored, "{method} from the start of time");
            assert_eq!(kept.derived_from, Nullable::some(source));
        }

        let captured = bounded.provenance(provenance_of(
            "changeset.capture",
            Some(source),
            "taken from an earlier version".to_owned(),
        ));
        assert_eq!(captured.derivation, "taken from an earlier version");

        let below = bounded.provenance(provenance_of(
            "diff.apply",
            Some(version(cs, 3)),
            stored_proposal_words(version(cs, 3)),
        ));
        assert_eq!(below.derived_from, Nullable::null());
        assert_eq!(
            below.derivation, "",
            "a source below the floor leaves no words"
        );
    }

    /// The host's stored attestation of a result whose materialisation was changed, and the
    /// sentence the host adds for output paths a command declared, as the materialiser writes them.
    fn stored_attestation(read: u64, derived: u64, declared: Option<&str>) -> String {
        let head = format!(
            "this materialisation was changed while it was in use, so this result attests no \
             version at all: it says nothing about version {read}, and it does not say that \
             version {derived} is what the run read either. Version {derived} is what the \
             directory held when the result was recorded, read and stored then, and which of them \
             a command actually read is not something this host can show"
        );
        match declared {
            Some(label) => format!(
                "{head}{DECLARED_OUTPUTS_NOTE}{label} were left out of that comparison and are \
                 recorded as references"
            ),
            None => head,
        }
    }

    fn result_of(
        derived: Option<VersionRef>,
        input: VersionRef,
        attestation: String,
    ) -> MaterialisationResult {
        MaterialisationResult {
            materialisation_id: MaterialisationId::new(kr_ipc::new_uuid()),
            input_version: input,
            tested_source: TestedSource::Indeterminate,
            tested_version: Nullable::null(),
            derived_output_version: Nullable(derived),
            command: "cargo test".to_owned(),
            profile: "default".to_owned(),
            environment_id: EnvironmentId::new(kr_ipc::new_uuid()),
            tool: ToolIdentity {
                name: "kr-test".to_owned(),
                version: "1".to_owned(),
            },
            receipt: ExecutionReceipt {
                started_at_ms: TimestampMs::new(1),
                ended_at_ms: TimestampMs::new(2),
                exit_status: Nullable::some(U64::new(0)),
                stopped: false,
                detail: String::new(),
            },
            outputs: Vec::new(),
            attestation,
            recorded_at_ms: TimestampMs::new(3),
        }
    }

    /// KR-REQ-10.49: the attestation of a changed materialisation is told to a device whose history
    /// has a bound in words that name no version, with the host's sentence about declared output
    /// paths kept where it stands; an attestation that holds no version, and a device whose history
    /// reaches every moment, keep the host's own words.
    #[test]
    fn the_attestation_of_a_changed_materialisation_is_told_without_its_versions_to_a_device_with_a_bound()
     {
        let cs = change_set(1);
        let bounded = numbers(cs);
        let from_the_start = VersionNumbers::from_source(None);
        let (input, derived) = (version(cs, 5), version(cs, 6));

        let with_tail = stored_attestation(5, 6, Some("build/out.bin"));
        let told = bounded
            .result(result_of(Some(derived), input, with_tail.clone()))
            .expect("shown");
        let tail = format!(
            "{DECLARED_OUTPUTS_NOTE}build/out.bin were left out of that comparison and are \
             recorded as references"
        );
        assert_eq!(told.attestation, format!("{CHANGED_MATERIALISATION}{tail}"));
        assert!(
            !told.attestation.chars().any(|c| c.is_ascii_digit()),
            "{}",
            told.attestation
        );
        assert_eq!(
            told.derived_output_version,
            Nullable::some(version(cs, OFFSET + 6))
        );

        let plain = stored_attestation(5, 6, None);
        let told = bounded
            .result(result_of(Some(derived), input, plain))
            .expect("shown");
        assert_eq!(told.attestation, CHANGED_MATERIALISATION);

        let kept = from_the_start
            .result(result_of(Some(derived), input, with_tail.clone()))
            .expect("shown");
        assert_eq!(kept.attestation, with_tail, "from the start of time");

        let unestablished = "this host could not establish what was tested, so this result \
                             attests no version: the directory could not be read"
            .to_owned();
        let kept = bounded
            .result(result_of(None, input, unestablished.clone()))
            .expect("shown");
        assert_eq!(kept.attestation, unestablished, "no derived version");
    }

    /// KR-REQ-10.49: the floor of a change set is read before the version is, so that a version is
    /// judged by a floor that is not newer than it, and a version the other tests refuse is refused
    /// whatever its number.
    #[test]
    fn the_floor_is_read_before_the_version_it_judges_and_the_other_tests_stand_beside_it() {
        use std::sync::atomic::{AtomicU8, Ordering};

        let cs = change_set(1);
        let steps = Arc::new(AtomicU8::new(0));
        let floor_read_at = Arc::new(AtomicU8::new(0));
        let numbers = {
            let (steps, floor_read_at) = (Arc::clone(&steps), Arc::clone(&floor_read_at));
            VersionNumbers::from_source(Some(Box::new(move |asked| {
                floor_read_at.store(steps.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                (asked == cs).then_some((4, OFFSET))
            })))
        };
        let version_read_at = Arc::new(AtomicU8::new(0));
        let reached = numbers.reached(cs, || {
            version_read_at.store(steps.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            Some(ChangeSetVersion::new(6))
        });
        assert_eq!(reached, Some(ChangeSetVersion::new(6)));
        assert_eq!(floor_read_at.load(Ordering::SeqCst), 1, "the floor first");
        assert_eq!(
            version_read_at.load(Ordering::SeqCst),
            2,
            "then the version"
        );

        // A version the grant's other tests refuse is refused although its number is above the
        // floor, and a version below the floor is refused although the other tests admit it.
        assert_eq!(numbers.reached(cs, || None), None);
        assert_eq!(numbers.reached(cs, || Some(ChangeSetVersion::new(3))), None);
    }
}
