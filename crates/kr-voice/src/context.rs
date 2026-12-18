//! Context selection: the bounded default, the exclusions, the cap and the secondary stripping.
//!
//! Section 15 ¶12 states the default: session description, current working directory, active
//! application, pending decision summaries and the last twenty semantic messages, capped at eight
//! thousand text tokens. Environment variables and raw terminal scrollback are excluded unless the
//! person selects them. File contents and attachment bytes are excluded from every call and cannot
//! be selected: nothing on a host reads them for one.
//!
//! # The history bound is checked twice
//!
//! The host filters, at `Surface::VoiceContext`, under a viewer scope built from the requesting
//! device's grant. That is section 10's "enforced once in shared host-side filtering", and this
//! module does not filter a second time in that sense: it does not decide what the surface may
//! see. What it does is refuse to carry an item whose timestamp is outside the very grant it was
//! handed. A host that passed the wrong scope, or gathered before it filtered, does not get that
//! mistake past this crate. What it drops for that reason is dropped without a count, because a
//! number would say how much history lies before the bound. The coordinator asks the host again
//! when the grant changed during the read, so a count the host made is always made under the
//! grant the answer is served under.
//!
//! A decision still waiting on a person is current state and not history, so the age test of the
//! bound is not asked of it: it is carried whatever its age. A grant with no retained history has
//! no bound to test against and is given no decision, as it is given no item of any other kind.
//!
//! # Stripping is secondary
//!
//! [`SecretPatterns`] replaces the shapes an operator configured. Section 15 ¶12 is explicit that
//! this is a secondary measure and that filtering does not prove the remaining content holds no
//! secrets, so every selection carries that sentence and the count of what was replaced.
//!
//! # Project text is data
//!
//! Everything selected here is project text. The separation from application-authored instructions
//! is in the types: [`Selection`] produces
//! [`VoiceContextSelection`], and instructions are
//! [`VoiceInstructions`](kr_protocol::voice::VoiceInstructions), which this module cannot produce
//! and never touches.

use kr_protocol::grant::Grant;
use kr_protocol::scalars::{CanonicalSet, TimestampMs, U64};
use kr_protocol::voice::{
    VOICE_CONTEXT_MESSAGE_COUNT, VOICE_CONTEXT_TOKEN_CAP, VOICE_STRIPPING_NOTE, VoiceContextClass,
    VoiceContextProvenance, VoiceContextSelection, VoiceSelectedContent, VoiceWithheld,
};

use crate::seams::{ContextItem, GatheredContext, SelectedItem};

/// What one selection came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    /// The bounded projection the paired client receives.
    pub selection: VoiceContextSelection,
    /// Where it came from.
    pub provenance: VoiceContextProvenance,
    /// What was kept out, by reason.
    pub withheld: Vec<VoiceWithheld>,
}

/// What the client writes around a selection when it sends it as the call's opening context, which
/// the cap counts because the cap is on what goes out: the opening line, the note that a selection
/// was cut short, and their line breaks. Reserved before any item is taken.
///
/// The client's `call_start_appends` writes these, and each of them has to stay within what is
/// reserved here: a longer opening line or note needs this raised first.
pub const OPENING_FRAMING_BYTES: u32 = 128;

/// What the client writes around each item of a selection: its label, the colon and space after
/// it, and the line break. Reserved with the item, so that an item is taken only if its text and
/// this fit. The longest label is `Selected environment_variables`, which with the rest is 33
/// bytes.
///
/// The client's `call_start_appends` writes these, and each label has to stay within what is
/// reserved here: a longer label needs this raised first.
pub const ITEM_FRAMING_BYTES: u32 = 40;

/// The reason an item dropped by the token cap is reported under.
const OVER_CAP: &str = "beyond the 8,000-token context cap";

/// The reason a class the person did not select is reported under.
const NOT_SELECTED: &str = "a content class this call did not select";

/// An upper bound on the text tokens a string costs.
///
/// A bound rather than an estimate. The host cannot run the provider's encoder, and an estimate
/// that is low is a cap that does not cap: characters divided by four is far too low for code, for
/// text in a script this host has no idea about, and for anything a byte-level tokenizer has no
/// merges for. What is true of every byte-level tokenizer this product can meet — the family
/// `gpt-live-1` uses among them — is that each byte is one token in the base vocabulary and every
/// merge replaces two tokens with one, so a string never costs more tokens than it has UTF-8
/// bytes. That is the bound this counts, and the cap of section 15 ¶12 is enforced against it: a
/// selection this host admits is never more than eight thousand tokens, whatever the encoder does
/// with it.
#[must_use]
pub fn token_bound(text: &str) -> u32 {
    u32::try_from(text.len()).unwrap_or(u32::MAX)
}

/// The secret shapes an operator has configured.
///
/// Held as literal prefixes and assignment names rather than as patterns compiled at runtime: an
/// operator configuring this is naming the credentials their organisation issues, and a shape
/// nobody can read is a shape nobody can check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretPatterns {
    prefixes: Vec<SecretPrefix>,
    assignment_names: Vec<String>,
}

/// One credential shape: a literal prefix followed by a run of credential characters.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SecretPrefix {
    prefix: String,
    least_tail: usize,
}

/// The issued-credential prefixes this host replaces by default, one to a line.
///
/// Held as ONE literal so that in the built program every prefix ends at its line break. Held as
/// separate literals, a prefix sits wherever the linker puts it, and text that the linker happens
/// to put after `AIza` reads to the release tree's key scan as a Google API key (the prefix and 35
/// credential characters): that refused the Intel macOS tree of a release.
const DEFAULT_PREFIXES: &str =
    "sk-\nghp_\ngho_\ngithub_pat_\nxoxb-\nxoxp-\nAKIA\nASIA\nAIza\nBearer \n-----BEGIN \n";

/// The least run of credential characters after each prefix of [`DEFAULT_PREFIXES`], in its order.
const DEFAULT_LEAST_TAILS: [usize; 11] = [20, 20, 20, 20, 10, 10, 16, 16, 20, 16, 8];

impl Default for SecretPatterns {
    /// The shapes this host replaces when an operator has configured nothing else.
    ///
    /// Deliberately a short list of well-known issued-credential prefixes and the assignment names
    /// that carry a secret in configuration and in shell history. It is not an attempt to
    /// recognise every secret, which is why the note beside every selection says so.
    fn default() -> Self {
        Self {
            prefixes: DEFAULT_PREFIXES
                .lines()
                .zip(DEFAULT_LEAST_TAILS)
                .map(|(prefix, least_tail)| SecretPrefix {
                    prefix: prefix.to_owned(),
                    least_tail,
                })
                .collect(),
            assignment_names: [
                "password",
                "passwd",
                "secret",
                "token",
                "api_key",
                "apikey",
                "access_token",
                "refresh_token",
                "private_key",
                "authorization",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
        }
    }
}

/// What replaces a run this host recognised.
pub const REDACTION: &str = "[redacted]";

impl SecretPatterns {
    /// Builds a pattern set from an operator's own configuration.
    ///
    /// `prefixes` are literal starts followed by at least `least_tail` credential characters;
    /// `assignment_names` are the names whose value is replaced in `name=value` and `name: value`.
    #[must_use]
    pub fn new(prefixes: Vec<(String, usize)>, assignment_names: Vec<String>) -> Self {
        Self {
            prefixes: prefixes
                .into_iter()
                .map(|(prefix, least_tail)| SecretPrefix { prefix, least_tail })
                .collect(),
            // Kept as the operator wrote them. The matcher folds the line and the name one
            // character at a time, and folding a whole string here instead would fold some
            // characters differently — Greek final sigma among them — so a name this host was
            // asked to strip would stop matching the text it was configured for.
            assignment_names,
        }
    }

    /// A set that replaces nothing, for a host whose operator turned stripping off.
    ///
    /// It changes what is replaced and not what the note says: the note is about what filtering
    /// establishes, which is the same whether or not anything matched.
    #[must_use]
    pub fn none() -> Self {
        Self {
            prefixes: Vec::new(),
            assignment_names: Vec::new(),
        }
    }

    /// Replaces every run this set recognises, and returns the text and how many went.
    #[must_use]
    pub fn strip(&self, text: &str) -> (String, u32) {
        let mut replaced = 0u32;
        let stripped = self.strip_prefixes(text, &mut replaced);
        let stripped = self.strip_assignments(&stripped, &mut replaced);
        (stripped, replaced)
    }

    fn strip_prefixes(&self, text: &str, replaced: &mut u32) -> String {
        let mut out = String::with_capacity(text.len());
        let characters: Vec<char> = text.chars().collect();
        let mut index = 0usize;
        'outer: while index < characters.len() {
            for pattern in &self.prefixes {
                let prefix: Vec<char> = pattern.prefix.chars().collect();
                if characters[index..].starts_with(&prefix) {
                    let mut end = index + prefix.len();
                    while end < characters.len() && is_credential_character(characters[end]) {
                        end += 1;
                    }
                    if end - index - prefix.len() >= pattern.least_tail {
                        out.push_str(REDACTION);
                        *replaced = replaced.saturating_add(1);
                        index = end;
                        continue 'outer;
                    }
                }
            }
            out.push(characters[index]);
            index += 1;
        }
        out
    }

    fn strip_assignments(&self, text: &str, replaced: &mut u32) -> String {
        if self.assignment_names.is_empty() {
            return text.to_owned();
        }
        let mut out = String::with_capacity(text.len());
        for (position, line) in text.split_inclusive('\n').enumerate() {
            let _ = position;
            out.push_str(&self.strip_assignment_line(line, replaced));
        }
        out
    }

    fn strip_assignment_line(&self, line: &str, replaced: &mut u32) -> String {
        // Offsets are found in the line itself, matched case-insensitively character by character.
        // Searching a lower-cased copy and slicing the original with its offsets is wrong: case
        // folding changes byte lengths for some characters, so an offset from the copy can land
        // inside a character of the original and the slice panics.
        let mut best: Option<(usize, usize)> = None;
        for name in &self.assignment_names {
            for (start, _) in line.char_indices() {
                let Some(after) = matches_name(line, start, name) else {
                    continue;
                };
                // The name has to stand on its own, so `tokens` does not match `token`.
                if line[..start]
                    .chars()
                    .next_back()
                    .is_some_and(is_name_character)
                {
                    continue;
                }
                let separator = line[after..]
                    .char_indices()
                    .find(|(_, character)| !character.is_whitespace());
                if let Some((offset, character)) = separator
                    && matches!(character, '=' | ':')
                {
                    let value_from = after + offset + character.len_utf8();
                    if best.is_none_or(|(existing, _)| start < existing) {
                        best = Some((start, value_from));
                    }
                }
            }
        }
        match best {
            Some((_, value_from)) => {
                let value = &line[value_from..];
                let trailing_newline = value.ends_with('\n');
                let body = value.trim();
                if body.is_empty() {
                    return line.to_owned();
                }
                *replaced = replaced.saturating_add(1);
                let mut out = String::with_capacity(line.len());
                out.push_str(&line[..value_from]);
                out.push(' ');
                out.push_str(REDACTION);
                if trailing_newline {
                    out.push('\n');
                }
                out
            }
            None => line.to_owned(),
        }
    }
}

/// Whether `name` appears at `start` in `line`, ignoring case, and where it ends.
///
/// Compared character by character against the line's own characters, so every offset this returns
/// is an offset into the line rather than into a converted copy of it.
fn matches_name(line: &str, start: usize, name: &str) -> Option<usize> {
    let mut wanted = name.chars();
    let mut end = start;
    for held in line[start..].chars() {
        let Some(wanted) = wanted.next() else { break };
        if !held.to_lowercase().eq(wanted.to_lowercase()) {
            return None;
        }
        end += held.len_utf8();
    }
    wanted.next().is_none().then_some(end)
}

fn is_credential_character(character: char) -> bool {
    character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.' | '+' | '/' | '=')
}

fn is_name_character(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}

/// Selects the bounded context of section 15 ¶12 from what the host gathered.
///
/// `grant` is the requesting device's, and is the only scope this selection uses. An item outside
/// its history lower bound is dropped and not counted, whatever its class, because a number would
/// say how much history lies before the bound, except that a pending decision is not held to the
/// bound's age; an item of a class the person did not select, at or after the bound, is dropped
/// and counted; and the cap is applied last, over the whole selection. The cap is on what the
/// client sends, so each item is charged its text and [`ITEM_FRAMING_BYTES`], and the selection
/// as a whole [`OPENING_FRAMING_BYTES`]; the count a selection reports is its text alone.
#[must_use]
pub fn select_context(
    gathered: &GatheredContext,
    grant: &Grant,
    selected_classes: &CanonicalSet<VoiceContextClass>,
    patterns: &SecretPatterns,
) -> Selection {
    let lower_bound = grant.history.lower_bound_ms.0.map(TimestampMs::get);
    let mut budget = Budget::new(VOICE_CONTEXT_TOKEN_CAP, OPENING_FRAMING_BYTES);
    let mut over_cap = 0u64;
    let mut not_selected = 0u64;
    let mut stripped_total = 0u32;
    let mut from_ms = u64::MAX;
    let mut to_ms = 0u64;

    // The bound the host already applied, applied again to what it handed over. What lies before
    // it is dropped and not counted, whatever its class: a number would say how much history there
    // is before the bound. A grant with no lower bound sees no retained history at all, which is
    // the strictest reading and the one section 10 states. `held_to_age` is whether the bound's age
    // test applies to the item. History is held to it. A decision still waiting on a person is
    // current state, so its age is not asked about; the rest of the bound is: a grant with no
    // retained history is given no item of any kind.
    let reaches = |item: &ContextItem, held_to_age: bool| {
        lower_bound.is_some_and(|bound| !held_to_age || item.produced_at_ms >= bound)
    };

    let admit = |item: &ContextItem,
                 held_to_age: bool,
                 over_cap: &mut u64,
                 stripped_total: &mut u32,
                 budget: &mut Budget,
                 from_ms: &mut u64,
                 to_ms: &mut u64|
     -> Option<String> {
        if !reaches(item, held_to_age) {
            return None;
        }
        let (text, replaced) = patterns.strip(&item.text);
        if !budget.take(token_bound(&text)) {
            *over_cap += 1;
            return None;
        }
        *stripped_total = stripped_total.saturating_add(replaced);
        *from_ms = (*from_ms).min(item.produced_at_ms);
        *to_ms = (*to_ms).max(item.produced_at_ms);
        Some(text)
    };

    let single = |item: Option<&ContextItem>,
                  over_cap: &mut u64,
                  stripped_total: &mut u32,
                  budget: &mut Budget,
                  from_ms: &mut u64,
                  to_ms: &mut u64|
     -> String {
        item.and_then(|item| admit(item, true, over_cap, stripped_total, budget, from_ms, to_ms))
            .unwrap_or_default()
    };

    let session_description = single(
        gathered.session_description.as_ref(),
        &mut over_cap,
        &mut stripped_total,
        &mut budget,
        &mut from_ms,
        &mut to_ms,
    );
    let working_directory = single(
        gathered.working_directory.as_ref(),
        &mut over_cap,
        &mut stripped_total,
        &mut budget,
        &mut from_ms,
        &mut to_ms,
    );
    let active_application = single(
        gathered.active_application.as_ref(),
        &mut over_cap,
        &mut stripped_total,
        &mut budget,
        &mut from_ms,
        &mut to_ms,
    );

    let mut pending_decisions = Vec::new();
    for item in &gathered.pending_decisions {
        if let Some(text) = admit(
            item,
            false,
            &mut over_cap,
            &mut stripped_total,
            &mut budget,
            &mut from_ms,
            &mut to_ms,
        ) {
            pending_decisions.push(text);
        }
    }

    // The last twenty, oldest first. Taking the tail before the cap is deliberate: an older
    // message that the cap would have room for is still not one of the last twenty.
    let messages = gathered.recent_messages.len();
    let keep_from = messages.saturating_sub(VOICE_CONTEXT_MESSAGE_COUNT as usize);
    let mut recent_messages = Vec::new();
    for item in &gathered.recent_messages[keep_from..] {
        if let Some(text) = admit(
            item,
            true,
            &mut over_cap,
            &mut stripped_total,
            &mut budget,
            &mut from_ms,
            &mut to_ms,
        ) {
            recent_messages.push(text);
        }
    }

    let mut selected: Vec<VoiceSelectedContent> = Vec::new();
    for SelectedItem { class, item } in &gathered.selected {
        if !reaches(item, true) {
            // Before the bound, or no bound at all: dropped without a count, selected or not.
            continue;
        }
        if !selected_classes.contains(class) {
            // Excluded until the person selects it. A host that offered it anyway is not the
            // person selecting it.
            not_selected += 1;
            continue;
        }
        if let Some(text) = admit(
            item,
            true,
            &mut over_cap,
            &mut stripped_total,
            &mut budget,
            &mut from_ms,
            &mut to_ms,
        ) {
            selected.push(VoiceSelectedContent {
                class: *class,
                text,
            });
        }
    }

    let mut withheld: Vec<VoiceWithheld> = gathered
        .withheld
        .iter()
        .map(|run| VoiceWithheld {
            reason: run.reason.clone(),
            count: U64::new(run.count),
        })
        .collect();
    for (reason, count) in [(OVER_CAP, over_cap), (NOT_SELECTED, not_selected)] {
        if count > 0 {
            withheld.push(VoiceWithheld {
                reason: reason.to_owned(),
                count: U64::new(count),
            });
        }
    }

    // An empty selection still names an interval, and naming the moment nothing was read is
    // honest: a zero-to-zero interval says the selection rests on nothing.
    let (from_ms, to_ms) = if from_ms > to_ms {
        (0, 0)
    } else {
        (from_ms, to_ms)
    };

    Selection {
        selection: VoiceContextSelection {
            session_description,
            working_directory,
            active_application,
            pending_decisions,
            recent_messages,
            selected,
            text_tokens: budget.spent(),
            truncated: over_cap > 0,
            secrets_stripped: stripped_total,
            stripping_note: VOICE_STRIPPING_NOTE.to_owned(),
        },
        provenance: VoiceContextProvenance {
            from_ms: TimestampMs::new(from_ms),
            to_ms: TimestampMs::new(to_ms),
            resources: gathered.resources.clone(),
        },
        withheld,
    }
}

/// The token budget, spent whole item by whole item. What the client writes around the items is
/// kept apart from their text: it counts against the cap, and the selection does not report it.
#[derive(Debug)]
struct Budget {
    cap: u32,
    /// The text of the items taken.
    spent: u32,
    /// What is reserved for the client's own writing: the opening, and each item taken.
    framing: u32,
}

impl Budget {
    const fn new(cap: u32, opening: u32) -> Self {
        Self {
            cap,
            spent: 0,
            framing: opening,
        }
    }

    /// Takes `tokens` and the framing of one item from the budget, or refuses and leaves the
    /// budget alone.
    fn take(&mut self, tokens: u32) -> bool {
        let Some(after) = self
            .spent
            .checked_add(self.framing)
            .and_then(|used| used.checked_add(tokens))
            .and_then(|used| used.checked_add(ITEM_FRAMING_BYTES))
        else {
            return false;
        };
        if after > self.cap {
            return false;
        }
        self.spent += tokens;
        self.framing += ITEM_FRAMING_BYTES;
        true
    }

    /// The text of the items taken.
    const fn spent(&self) -> u32 {
        self.spent
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kr_protocol::grant::{EnvironmentSelector, GrantExpiry, HistoryScope, SessionSelector};
    use kr_protocol::ids::{AuthorityRevision, DeviceId, EnvironmentId, GrantId};
    use kr_protocol::rights::ActionRight;
    use kr_protocol::scalars::{Nullable, Uuid};

    #[test]
    fn the_default_prefixes_are_the_eleven_issued_credential_starts_with_their_tails() {
        let patterns = SecretPatterns::default();
        let held: Vec<(&str, usize)> = patterns
            .prefixes
            .iter()
            .map(|shape| (shape.prefix.as_str(), shape.least_tail))
            .collect();
        assert_eq!(
            held,
            [
                ("sk-", 20),
                ("ghp_", 20),
                ("gho_", 20),
                ("github_pat_", 20),
                ("xoxb-", 10),
                ("xoxp-", 10),
                ("AKIA", 16),
                ("ASIA", 16),
                ("AIza", 20),
                ("Bearer ", 16),
                ("-----BEGIN ", 8),
            ]
        );
    }

    fn grant(lower_bound_ms: Option<u64>) -> Grant {
        Grant {
            grant_id: GrantId::new(Uuid::from_bytes([1; 16])),
            parent_grant_id: Nullable::null(),
            issuer_device_id: DeviceId::new(Uuid::from_bytes([0xf0; 16])),
            recipient_device_id: DeviceId::new(Uuid::from_bytes([0xf1; 16])),
            authority_revision: AuthorityRevision::new(1),
            environment_selector: EnvironmentSelector::These {
                environment_ids: [EnvironmentId::new(Uuid::from_bytes([0xe0; 16]))]
                    .into_iter()
                    .collect(),
            },
            session_selector: SessionSelector::Any,
            actions: [ActionRight::SessionView, ActionRight::VoiceUse]
                .into_iter()
                .collect(),
            history: HistoryScope {
                lower_bound_ms: Nullable(lower_bound_ms.map(TimestampMs::new)),
                include_live_screen: true,
                named_questions: CanonicalSet::from_iter([]),
                named_approvals: CanonicalSet::from_iter([]),
            },
            expiry: GrantExpiry::Never,
            organisation: Nullable::null(),
        }
    }

    fn gathered() -> GatheredContext {
        GatheredContext {
            session_description: Some(ContextItem::new("building the voice coordinator", 2_000)),
            working_directory: Some(ContextItem::new("/work/kalareach", 2_000)),
            active_application: Some(ContextItem::new("an editor", 2_000)),
            pending_decisions: vec![ContextItem::new("apply the diff to main?", 2_100)],
            recent_messages: (0..25)
                .map(|index| ContextItem::new(format!("message {index}"), 2_000 + index))
                .collect(),
            selected: vec![SelectedItem {
                class: VoiceContextClass::EnvironmentVariables,
                item: ContextItem::new("the variable the person chose", 2_200),
            }],
            resources: vec!["session:1".to_owned()],
            withheld: Vec::new(),
        }
    }

    #[test]
    fn the_default_selection_is_the_five_things_section_fifteen_names() {
        let selection = select_context(
            &gathered(),
            &grant(Some(1_000)),
            &CanonicalSet::from_iter([]),
            &SecretPatterns::default(),
        );
        assert_eq!(
            selection.selection.session_description,
            "building the voice coordinator"
        );
        assert_eq!(selection.selection.working_directory, "/work/kalareach");
        assert_eq!(selection.selection.active_application, "an editor");
        assert_eq!(selection.selection.pending_decisions.len(), 1);
        assert_eq!(
            selection.selection.recent_messages.len(),
            VOICE_CONTEXT_MESSAGE_COUNT as usize,
            "the last twenty and no more"
        );
        assert_eq!(selection.selection.recent_messages[0], "message 5");
    }

    #[test]
    fn an_excluded_class_stays_out_until_the_person_selects_it() {
        let excluded = select_context(
            &gathered(),
            &grant(Some(1_000)),
            &CanonicalSet::from_iter([]),
            &SecretPatterns::default(),
        );
        assert!(excluded.selection.selected.is_empty());
        assert!(
            excluded
                .withheld
                .iter()
                .any(|run| run.reason == NOT_SELECTED)
        );

        let chosen = select_context(
            &gathered(),
            &grant(Some(1_000)),
            &[VoiceContextClass::EnvironmentVariables]
                .into_iter()
                .collect(),
            &SecretPatterns::default(),
        );
        assert_eq!(chosen.selection.selected.len(), 1);
        assert_eq!(
            chosen.selection.selected[0].class,
            VoiceContextClass::EnvironmentVariables
        );
    }

    #[test]
    fn content_older_than_the_grants_bound_is_dropped_without_a_count() {
        // Few enough that the tail-of-twenty keeps every one of them, so what drops the old
        // message is the bound rather than its position.
        let mut gathered = gathered();
        gathered.recent_messages.truncate(3);
        gathered
            .recent_messages
            .insert(0, ContextItem::new("from before the bound", 10));
        let selection = select_context(
            &gathered,
            &grant(Some(2_000)),
            &CanonicalSet::from_iter([]),
            &SecretPatterns::default(),
        );
        assert!(
            !selection
                .selection
                .recent_messages
                .iter()
                .any(|text| text == "from before the bound")
        );
        // Only the class the person did not select is counted: a number for what the bound cut
        // would say how much history lies before it.
        assert!(
            selection
                .withheld
                .iter()
                .all(|run| run.reason == NOT_SELECTED),
            "{:?}",
            selection.withheld
        );
    }

    #[test]
    fn a_grant_with_no_retained_history_selects_nothing() {
        let selection = select_context(
            &gathered(),
            &grant(None),
            &CanonicalSet::from_iter([]),
            &SecretPatterns::default(),
        );
        assert!(selection.selection.session_description.is_empty());
        assert!(selection.selection.recent_messages.is_empty());
        assert_eq!(selection.selection.text_tokens, 0);
        assert!(
            selection.withheld.is_empty(),
            "a grant with no retained history is not told how much it is kept from: {:?}",
            selection.withheld
        );
    }

    #[test]
    fn an_unselected_item_is_counted_only_when_the_bound_reaches_it() {
        // The gathered item of a class the person did not select is at 2_200, before the bound
        // here; a second one of another class is after it. Only the second is counted: the first
        // lies before the bound, and a number for it would say how much history is before it.
        let mut gathered = gathered();
        gathered.selected.push(SelectedItem {
            class: VoiceContextClass::TerminalScrollback,
            item: ContextItem::new("scrollback the person did not choose", 3_000),
        });
        let selection = select_context(
            &gathered,
            &grant(Some(2_500)),
            &CanonicalSet::from_iter([]),
            &SecretPatterns::default(),
        );
        assert!(selection.selection.selected.is_empty());
        let counted: Vec<u64> = selection
            .withheld
            .iter()
            .filter(|run| run.reason == NOT_SELECTED)
            .map(|run| run.count.get())
            .collect();
        assert_eq!(
            counted,
            [1],
            "only the item the bound reaches is counted: {:?}",
            selection.withheld
        );

        // Nothing the bound reaches: nothing is counted, whatever the class.
        let selection = select_context(
            &gathered,
            &grant(Some(4_000)),
            &CanonicalSet::from_iter([]),
            &SecretPatterns::default(),
        );
        assert!(
            selection.withheld.is_empty(),
            "an item before the bound adds no count: {:?}",
            selection.withheld
        );
    }

    /// A decision waiting on a person is current state, so the bound's age test does not hold it
    /// back, while the same bound still keeps back a message of the same age.
    #[test]
    fn a_pending_decision_older_than_the_grants_bound_is_selected() {
        let gathered = GatheredContext {
            pending_decisions: vec![ContextItem::new("apply the diff to main?", 10)],
            recent_messages: vec![ContextItem::new("an old message", 10)],
            ..GatheredContext::default()
        };
        let selection = select_context(
            &gathered,
            &grant(Some(1_000)),
            &CanonicalSet::from_iter([]),
            &SecretPatterns::default(),
        );
        assert_eq!(
            selection.selection.pending_decisions,
            vec!["apply the diff to main?".to_owned()]
        );
        assert!(selection.selection.recent_messages.is_empty());
        assert!(
            selection.withheld.is_empty(),
            "what the bound keeps back is not counted: {:?}",
            selection.withheld
        );
    }

    /// The age test is all a decision is excused from: a grant with no retained history is
    /// selected no decision, and is not told how much it is kept from.
    #[test]
    fn a_grant_with_no_retained_history_selects_no_pending_decision() {
        let selection = select_context(
            &gathered(),
            &grant(None),
            &CanonicalSet::from_iter([]),
            &SecretPatterns::default(),
        );
        assert!(selection.selection.pending_decisions.is_empty());
        assert!(
            selection.withheld.is_empty(),
            "a grant with no retained history is not told how much it is kept from: {:?}",
            selection.withheld
        );
    }

    /// An old decision is still stripped, and the cap still holds with many of them.
    #[test]
    fn old_pending_decisions_are_still_stripped_and_capped() {
        let mut decisions: Vec<_> = (0..400u64)
            .map(|i| ContextItem::new(format!("q{i}"), 10 + i))
            .collect();
        // Built from parts so that no credential-shaped literal stands in the source.
        let token = ["sk", "-abcdefghijklmnopqrstuvwxyz0123"].concat();
        decisions.insert(0, ContextItem::new(format!("deploy with {token}?"), 9));
        let total = decisions.len() as u64;
        let gathered = GatheredContext {
            pending_decisions: decisions,
            ..GatheredContext::default()
        };
        let selection = select_context(
            &gathered,
            &grant(Some(1_000)),
            &CanonicalSet::from_iter([]),
            &SecretPatterns::default(),
        );
        let carried = &selection.selection;
        assert!(carried.truncated);
        assert!(carried.text_tokens <= VOICE_CONTEXT_TOKEN_CAP);
        assert_eq!(carried.secrets_stripped, 1);
        assert!(
            carried
                .pending_decisions
                .iter()
                .all(|text| !text.contains("abcdefghijklmnop")),
            "{carried:?}"
        );
        assert!(!carried.pending_decisions.is_empty());
        let over = selection
            .withheld
            .iter()
            .find(|run| run.reason == OVER_CAP)
            .expect("what the cap dropped is counted");
        assert_eq!(
            carried.pending_decisions.len() as u64 + over.count.get(),
            total
        );
        assert!(
            selection.withheld.iter().all(|run| run.reason == OVER_CAP),
            "an old decision is not counted as kept back by the bound: {:?}",
            selection.withheld
        );
    }

    #[test]
    fn the_cap_stops_a_selection_and_says_it_was_cut() {
        let long = "word ".repeat(4_000);
        let gathered = GatheredContext {
            recent_messages: vec![
                ContextItem::new(long.clone(), 3_000),
                ContextItem::new(long, 3_001),
            ],
            ..gathered()
        };
        let selection = select_context(
            &gathered,
            &grant(Some(1_000)),
            &CanonicalSet::from_iter([]),
            &SecretPatterns::default(),
        );
        assert!(selection.selection.text_tokens <= VOICE_CONTEXT_TOKEN_CAP);
        assert!(selection.selection.truncated);
        assert!(selection.withheld.iter().any(|run| run.reason == OVER_CAP));
    }

    /// The cap is on what the client sends, so what it writes around each item is charged against
    /// it with the item: many short items cost far more than their text.
    #[test]
    fn the_cap_counts_what_the_client_writes_around_each_item() {
        let decisions: Vec<_> = (0..400u64)
            .map(|i| ContextItem::new(format!("q{i}"), 3_000 + i))
            .collect();
        let gathered = GatheredContext {
            pending_decisions: decisions,
            ..gathered()
        };
        let selection = select_context(
            &gathered,
            &grant(Some(1_000)),
            &CanonicalSet::from_iter([]),
            &SecretPatterns::default(),
        );
        let carried = &selection.selection;
        let items = [
            &carried.session_description,
            &carried.working_directory,
            &carried.active_application,
        ]
        .into_iter()
        .filter(|text| !text.is_empty())
        .count()
            + carried.pending_decisions.len()
            + carried.recent_messages.len()
            + carried.selected.len();
        let items = u32::try_from(items).expect("a few hundred items");
        assert!(selection.selection.truncated);
        assert!(
            selection.selection.text_tokens + OPENING_FRAMING_BYTES + items * ITEM_FRAMING_BYTES
                <= VOICE_CONTEXT_TOKEN_CAP,
            "{:?}",
            selection.selection
        );
        assert!(
            selection.selection.pending_decisions.len() < 400 / 2,
            "the framing took most of the cap: {}",
            selection.selection.pending_decisions.len()
        );
    }

    #[test]
    fn a_recognised_credential_is_replaced_and_counted() {
        let patterns = SecretPatterns::default();
        let (text, replaced) =
            patterns.strip("run it with sk-abcdefghijklmnopqrstuvwxyz0123 please");
        assert!(!text.contains("abcdefghijklmnop"), "{text}");
        assert!(text.contains(REDACTION));
        assert_eq!(replaced, 1);

        let (text, replaced) = patterns.strip("export API_KEY=hunter2-and-more\n");
        assert!(!text.contains("hunter2"), "{text}");
        assert_eq!(replaced, 1);

        // A name that only looks like one is left alone.
        let (text, replaced) = patterns.strip("tokens: 42\n");
        assert_eq!(text, "tokens: 42\n");
        assert_eq!(replaced, 0);
    }

    #[test]
    fn text_whose_case_folding_changes_its_length_is_stripped_rather_than_breaking() {
        // `İ` lower-cases to two characters, so an offset taken from a lower-cased copy would land
        // inside the following character. Every one of these has to come back, replaced or not.
        let patterns = SecretPatterns::default();
        for line in [
            "İ token=é\n",
            "TOKEN: héllo-wörld\n",
            "ﬁle token = value\n",
            "İİİ nothing here\n",
            "Token=İ\n",
        ] {
            let (text, _) = patterns.strip(line);
            assert!(!text.is_empty(), "{line}");
        }
        let (text, replaced) = patterns.strip("İ token=é\n");
        assert!(text.contains(REDACTION), "{text}");
        assert_eq!(replaced, 1);
    }

    #[test]
    fn stripping_never_claims_the_remainder_is_clean() {
        let selection = select_context(
            &gathered(),
            &grant(Some(1_000)),
            &CanonicalSet::from_iter([]),
            &SecretPatterns::default(),
        );
        assert!(
            selection
                .selection
                .stripping_note
                .contains("does not prove")
        );
        assert_eq!(
            selection.selection.secrets_stripped, 0,
            "nothing matched, which is not a claim that nothing is there"
        );
    }

    #[test]
    fn a_selection_names_the_interval_and_the_resources_it_read() {
        let selection = select_context(
            &gathered(),
            &grant(Some(1_000)),
            &CanonicalSet::from_iter([]),
            &SecretPatterns::default(),
        );
        assert_eq!(selection.provenance.from_ms.get(), 2_000);
        assert!(selection.provenance.to_ms.get() >= 2_100);
        assert_eq!(selection.provenance.resources, vec!["session:1".to_owned()]);
    }

    #[test]
    fn the_token_bound_never_reads_as_free() {
        assert_eq!(token_bound(""), 0);
        assert!(token_bound("a b c d") >= 4);
        assert!(token_bound(&"x".repeat(400)) >= 100);
    }

    /// KR-REQ-15.20: the figure the cap is enforced against is an upper bound on what any
    /// byte-level tokenizer can charge, which is the byte count, and not an estimate that
    /// under-counts the text this host has no encoder for.
    #[test]
    fn the_token_bound_is_never_below_what_a_byte_level_tokenizer_can_charge() {
        for text in [
            "ordinary English prose",
            "fn main() { let mut x: Vec<u8> = Vec::new(); }",
            "選択されたコンテキスト",
            "🙂🙂🙂🙂🙂",
            "Ω".repeat(100).as_str(),
        ] {
            let bound = u64::from(token_bound(text));
            assert!(
                bound >= text.len() as u64,
                "the bound for {text:?} is {bound} and the text is {} bytes",
                text.len()
            );
        }
    }

    /// KR-REQ-15.20: a configured assignment name is matched the way it was written, including
    /// where case folding changes how long it is.
    #[test]
    fn a_configured_name_whose_folding_changes_its_length_is_still_stripped() {
        // Folding "ΟΣ" as a whole string gives "ος" — a final sigma — while folding each
        // character on its own gives "οσ". A matcher and a configuration that disagreed about
        // which one to use would miss the name the operator asked this host to strip.
        let patterns = SecretPatterns::new(Vec::new(), vec!["ΟΣ".to_owned()]);
        let (stripped, replaced) = patterns.strip("ΟΣ=the-credential\n");
        assert_eq!(replaced, 1, "{stripped}");
        assert!(stripped.contains(REDACTION), "{stripped}");
        assert!(!stripped.contains("the-credential"), "{stripped}");

        let (lowered, replaced_lowered) = patterns.strip("οσ=the-credential\n");
        assert_eq!(replaced_lowered, 1, "{lowered}");
        assert!(!lowered.contains("the-credential"), "{lowered}");
    }
}
