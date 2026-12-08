//! The worker's half of the default context: what a session's worker holds that section 15 ¶12
//! puts into a voice call's context, the last twenty semantic messages and the decisions waiting
//! on a person.
//!
//! This daemon reads them from the worker over its own link, with the worker's existing reads
//! (`agent.instances`, `question.read` and `agent.snapshot`), and nothing else: not its output, its
//! screen, its files, its environment or its attachments, which the default leaves out. What it
//! reads comes here as items, each placed at the moment it was produced, and goes into the same
//! snapshot as the daemon's own half. The shared filter, the cap, the secret patterns and the
//! counts of what was kept out or replaced are applied to both halves at one place after that, so
//! nothing here decides what a device may see.
//!
//! # Privacy mode
//!
//! While privacy mode is on nothing of this half is read. After it is turned off again only what
//! was produced after the moment privacy mode last took effect is carried (`Published::since_ms`):
//! a worker of an earlier release keeps its history through the change, a decision can stay
//! pending through it, and what a worker holds of the interval before is not for a call. A daemon
//! over a record that holds no valid moment for the change carries only what is produced after
//! the later of the change and its own start, and says so with a reason of its own
//! (`Published::since_source`).
//!
//! # What a decision is
//!
//! A question a verified source asked, and an approval a decoder gave meaning to, each while it can
//! still be answered. Such a decision is current state and not history, so it is carried whatever
//! its age: the history filter is asked whether the grant reaches the session's content, and not
//! when the decision was created. One that has been answered, cancelled or has ended is a record
//! like any other and is not read as a decision. A decision that stayed pending through a change
//! of privacy mode is kept out by the privacy cutoff above, whatever the grant's bound.

use crate::privacy::{CutoffSource, Published};
use kr_protocol::agent::{AGENT_WORDS_KIND, AgentSnapshotEntry};
use kr_protocol::gateway::{PendingKind, PendingResource};
use kr_protocol::question::Question;
use kr_voice::seams::{ContextItem, WithheldRun};

/// The most parts of one agent's history, or of the approvals waiting in a session, a read
/// follows. It is an operational limit and not a bound a history cannot pass: a history of the
/// largest entries a producer may offer is larger than this many parts hold, and bridge reports,
/// which are cut well short of that, fit in far fewer. A read that passes it is given up, and says
/// so, rather than followed on.
pub const MAX_HISTORY_PARTS: usize = 64;

/// The reason given when privacy mode is on.
pub const PRIVACY_ON: &str = "privacy mode is on, so none of the session's worker was read";

/// The reason given for what was produced at or before the moment privacy mode last changed.
pub const AT_OR_BEFORE_PRIVACY_CHANGE: &str = "produced at or before privacy mode last changed";

/// The reason given for what was produced before the moment the context may start from when that
/// is not the moment privacy mode last changed: privacy mode's last change, or this daemon's last
/// start, whichever is later.
pub const BEFORE_PRIVACY_CHANGE_OR_START: &str =
    "produced before privacy mode last changed or this daemon last started, whichever is later";

/// What the daemon kept out of the context for a reason of its own, with the moment each item
/// was produced, so that a caller is told only of what its history reaches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeptOut {
    /// Why the daemon kept the items out.
    pub reason: &'static str,
    /// The moment each item was produced.
    pub produced_at_ms: Vec<u64>,
}

/// What the daemon read of one session's worker for the default context.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkerHalf {
    /// The decisions waiting on a person, newest last.
    pub decisions: Vec<ContextItem>,
    /// The semantic messages of the session's agents, oldest first.
    pub messages: Vec<ContextItem>,
    /// What could not be read, and why, so that a gap is visible rather than silent.
    pub unavailable: Vec<WithheldRun>,
    /// What the daemon kept out for a reason of its own, to be counted only for a caller whose
    /// history reaches it.
    pub kept_out: Vec<KeptOut>,
}

impl WorkerHalf {
    /// A half that was not read, for `reason`.
    #[must_use]
    pub fn not_read(reason: &str) -> Self {
        Self {
            unavailable: vec![WithheldRun {
                reason: reason.to_owned(),
                count: 0,
            }],
            ..Self::default()
        }
    }

    /// Records a part that could not be read. The count is nought: how many items it held is not
    /// known, and a count of nothing would say it held none.
    pub fn could_not_read(&mut self, what: &str) {
        self.unavailable.push(WithheldRun {
            reason: format!("{what} could not be read"),
            count: 0,
        });
    }

    /// Keeps only what was produced after the moment the context may start from
    /// (`Published::since_ms`), and records what that kept out and why: at or before the moment
    /// privacy mode last changed, or before this daemon's start. It records the moment each item
    /// was produced and not a count, because a caller is told only of the items its history
    /// reaches. A host that has never changed privacy mode has no moment to start from.
    #[must_use]
    pub fn after(mut self, published: Published) -> Self {
        if published.generation.get() == 0 {
            return self;
        }
        let boundary = published.since_ms;
        let reason = match published.since_source {
            CutoffSource::PrivacyChange => AT_OR_BEFORE_PRIVACY_CHANGE,
            CutoffSource::Restart => BEFORE_PRIVACY_CHANGE_OR_START,
        };
        let mut produced_at_ms = Vec::new();
        for items in [&mut self.decisions, &mut self.messages] {
            items.retain(|item| {
                let kept = item.produced_at_ms > boundary;
                if !kept {
                    produced_at_ms.push(item.produced_at_ms);
                }
                kept
            });
        }
        if !produced_at_ms.is_empty() {
            self.kept_out.push(KeptOut {
                reason,
                produced_at_ms,
            });
        }
        self
    }
}

/// One semantic entry as a message: what kind of event it was and what it said, at the moment it
/// was observed. A text the worker cut says so.
///
/// An entry that holds an agent's own words makes no message: the default context of a call goes
/// off the host, and the words stay on it until a person decides otherwise.
#[must_use]
pub fn message(entry: &AgentSnapshotEntry) -> Option<ContextItem> {
    if entry.kind == AGENT_WORDS_KIND {
        return None;
    }
    let mut text = format!("{}: {}", entry.kind, entry.text);
    if entry.omitted_text_bytes.get() > 0 {
        text.push_str(" (text cut)");
    }
    Some(ContextItem::new(text, entry.observed_at.get()))
}

/// The messages of several agents as one run, oldest first. Entries observed at one moment stay in
/// the order the agents are given in. An agent's own words are left out ([`message`]).
#[must_use]
pub fn messages(agents: Vec<Vec<AgentSnapshotEntry>>) -> Vec<ContextItem> {
    let mut all: Vec<ContextItem> = agents.iter().flatten().filter_map(message).collect();
    all.sort_by_key(|item| item.produced_at_ms);
    all
}

/// A question as a decision waiting on a person, when it still can be answered.
#[must_use]
pub fn question(question: &Question) -> Option<ContextItem> {
    if question.state.is_resolved() {
        return None;
    }
    let mut text = format!("question: {}", question.question);
    if !question.context.is_empty() {
        text.push_str(&format!(" ({})", question.context));
    }
    Some(ContextItem::new(text, question.created_at_ms.get()))
}

/// An approval request as a decision waiting on a person, when it still can be decided. The
/// request's own bytes are not read: they can hold anything the agent was asked to do it with.
#[must_use]
pub fn approval(resource: &PendingResource) -> Option<ContextItem> {
    if resource.kind != PendingKind::Approval || resource.state.is_terminal() {
        return None;
    }
    let verified = if resource.interpretation_verified {
        "verified"
    } else {
        "not verified"
    };
    Some(ContextItem::new(
        format!("approval: {} ({verified})", resource.method.as_str()),
        resource.recorded_at.get(),
    ))
}

/// The decisions as one run, the newest last.
#[must_use]
pub fn decisions(mut items: Vec<ContextItem>) -> Vec<ContextItem> {
    items.sort_by_key(|item| item.produced_at_ms);
    items
}

#[cfg(test)]
mod tests {
    use super::*;
    use kr_protocol::ids::AgentBindingRevision;
    use kr_protocol::scalars::{Nullable, TimestampMs, U64};
    use kr_worker::privacy::PrivacyGeneration;

    fn entry(node: u64, text: &str, at: u64, omitted: u64) -> AgentSnapshotEntry {
        entry_of("notification", node, text, at, omitted)
    }

    fn entry_of(kind: &str, node: u64, text: &str, at: u64, omitted: u64) -> AgentSnapshotEntry {
        AgentSnapshotEntry {
            node: U64::new(node),
            kind: kind.to_owned(),
            text: text.to_owned(),
            omitted_text_bytes: U64::new(omitted),
            observed_at: TimestampMs::new(at),
            binding_revision: AgentBindingRevision::new(1),
            turn_id: Nullable::null(),
        }
    }

    /// Two agents' entries are one run, oldest first, and entries at one moment keep the order the
    /// agents were given in.
    #[test]
    fn the_messages_of_several_agents_are_one_run_oldest_first() {
        let run = messages(vec![
            vec![entry(1, "a1", 10, 0), entry(2, "a2", 30, 0)],
            vec![entry(1, "b1", 10, 0), entry(2, "b2", 20, 0)],
        ]);
        let texts: Vec<&str> = run.iter().map(|item| item.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "notification: a1",
                "notification: b1",
                "notification: b2",
                "notification: a2"
            ]
        );
    }

    /// A text the worker cut is carried as cut.
    #[test]
    fn a_text_the_worker_cut_says_so() {
        assert_eq!(
            message(&entry(1, "start", 1, 0)).expect("a message").text,
            "notification: start"
        );
        assert_eq!(
            message(&entry(1, "start", 1, 9)).expect("a message").text,
            "notification: start (text cut)"
        );
    }

    /// An agent's own words are no part of a call's default context, whatever else the agent's
    /// history holds: the context goes off the host.
    #[test]
    fn the_agents_own_words_are_not_in_the_default_context() {
        let words = entry_of(AGENT_WORDS_KIND, 2, "a private sentence", 20, 0);
        assert!(message(&words).is_none());
        let run = messages(vec![vec![
            entry(1, "a1", 10, 0),
            words,
            entry(3, "a3", 30, 0),
        ]]);
        let texts: Vec<&str> = run.iter().map(|item| item.text.as_str()).collect();
        assert_eq!(texts, ["notification: a1", "notification: a3"]);
    }

    /// The state a context is read under, with its line drawn at `since_ms` for `source`.
    fn published(since_ms: u64, since_source: CutoffSource) -> Published {
        Published {
            generation: PrivacyGeneration::new(1),
            private: false,
            since_ms,
            since_source,
        }
    }

    fn held() -> WorkerHalf {
        WorkerHalf {
            decisions: vec![ContextItem::new("d", 50)],
            messages: vec![ContextItem::new("m1", 100), ContextItem::new("m2", 101)],
            unavailable: Vec::new(),
            kept_out: Vec::new(),
        }
    }

    /// What was produced at or before the moment privacy mode last changed is kept out and recorded
    /// with that moment's reason and the moment each item was produced, and what was produced at
    /// the moment itself is kept out with it. The run is not in `unavailable`: a caller is told of
    /// it only as far as its history reaches.
    #[test]
    fn what_was_produced_at_or_before_a_privacy_change_is_kept_out_and_recorded_by_moment() {
        let kept = held().after(published(100, CutoffSource::PrivacyChange));
        assert_eq!(kept.messages, vec![ContextItem::new("m2", 101)]);
        assert!(kept.decisions.is_empty());
        assert!(kept.unavailable.is_empty());
        assert_eq!(
            kept.kept_out,
            vec![KeptOut {
                reason: AT_OR_BEFORE_PRIVACY_CHANGE,
                produced_at_ms: vec![50, 100],
            }]
        );
    }

    /// What was produced before a start that is not a privacy change is kept out and recorded with
    /// the reason that names the start, and an item at the moment itself is kept out as well.
    #[test]
    fn what_was_produced_before_a_restart_is_kept_out_and_recorded_by_moment() {
        let kept = held().after(published(100, CutoffSource::Restart));
        assert_eq!(kept.messages, vec![ContextItem::new("m2", 101)]);
        assert!(kept.decisions.is_empty());
        assert!(kept.unavailable.is_empty());
        assert_eq!(
            kept.kept_out,
            vec![KeptOut {
                reason: BEFORE_PRIVACY_CHANGE_OR_START,
                produced_at_ms: vec![50, 100],
            }]
        );
    }

    /// A host that has never changed privacy mode has no moment to start from, and nothing is
    /// kept out, whatever moment a state of it names.
    #[test]
    fn a_host_that_has_never_changed_privacy_mode_keeps_nothing_out() {
        let half = held();
        let never = Published {
            since_ms: 1_000,
            ..Published::default()
        };
        assert_eq!(half.clone().after(never), half);
    }

    /// Nothing is recorded when nothing is kept out, whichever moment the line is drawn at.
    #[test]
    fn nothing_is_counted_when_nothing_is_kept_out() {
        let kept = held().after(published(10, CutoffSource::PrivacyChange));
        assert_eq!(kept, held());
    }
}
