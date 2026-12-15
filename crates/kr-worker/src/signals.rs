//! What the worker holds of the agents that tell it, through their hooks, that they work, wait or
//! are done.
//!
//! A signal is a hint from a program of the session. It is never proof that a permission prompt
//! exists and it carries no text of the caller: only the agent's state and two opaque digests, the
//! conversation's (`source`) and, for a wait, the one wait's (`key`). This module decides two
//! things and keeps one record.
//!
//! * **Who counts** ([`counts`]). A signal changes a record only when the process that started the
//!   hook, through at most one shell, is the session's foreground program or a direct child of it.
//!   The caller's place in the session is decided before, from the kernel, by the same checks that
//!   bind a question's source; this is the narrower test that comes after it.
//! * **What a signal does to a record** ([`Agents::signal`]). A record is kept for the foreground
//!   program and the conversation. Waits are counted for each key: a `blocked` signal adds one, a
//!   `clear` takes one away, so two identical parallel waits need two clears, and a turn-level
//!   signal (`working`, `done`, `idle`) clears the waits of its own conversation and no other.
//! * **The leases.** What the records say the session's application is doing counts only while a
//!   lease holds ([`Agents::evidence`]): an agent's work for [`WORK_LEASE_MS`] from its last counted
//!   signal, and a wait for [`WAIT_LEASE_MS`] from when it was set. A lease ends with no row and
//!   leaves the wait itself, its item and its pushes as they are: the person must still answer. A
//!   `blocked` that joins a wait whose lease holds leaves the wait's time as it was, and a record
//!   that holds a wait gives the evidence of its waits alone. A `blocked` after the lease sets a
//!   new time and adds to the count, so a program that repeats the call holds the computer for as
//!   long as it repeats, each hold lasting two hours from a call.
//! * **The clock.** Every time here is a reading of the machine's own continuous clock, which a
//!   change of the wall clock cannot move and which counts the time a computer sleeps. A change's
//!   time is read at the change, under the lock of the records, so the times of two changes follow
//!   the order in which the records changed.
//! * **The journal** gets one [`AgentSignalNotice`] for each change that the attention store reads.
//!   A change and the rows it makes are queued while the records' lock is held, so the rows of one
//!   record reach the journal in the order the record changed. A renewal of the working state
//!   writes no row. The rows that end a turn, `done` and `idle`, of all the session's records come
//!   from one allowance of [`TURN_ROW_BURST`] rows, given back one each [`TURN_ROW_REFILL_MS`]:
//!   over it the row is owed and says the record's last state when the allowance gives one back,
//!   so the session's state can lag by as long as the allowance takes to return. The row that ends
//!   a wait and the row that ends a record are never held back.
//! * **The end of a record** is the first of: the program leaving the foreground, the program
//!   ending, and 24 hours ([`Agents::sweep`]).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use kr_ipc::clock::SharedClock;
use kr_protocol::identity::ProcessStartIdentity;
use kr_protocol::scalars::{Digest256, Nullable};
use kr_protocol::signal::{
    AgentSignalChange, AgentSignalNotice, AgentSignalState, SignalAgent, TYPED_WINDOW_MS,
};

use crate::notices::SessionNotices;

/// How long a record lives at the most, from its first signal.
pub const RECORD_LIFE_MS: u64 = 24 * 60 * 60 * 1_000;

/// How long an agent's work counts toward the session's state, from the record's last counted
/// signal.
pub const WORK_LEASE_MS: u64 = 60 * 60 * 1_000;

/// How long a wait counts toward the session's state, from when it was set.
pub const WAIT_LEASE_MS: u64 = 2 * 60 * 60 * 1_000;

/// The product a program's name belongs to, in the host's own table, and none for a name the table
/// does not know. A raw name never reaches a person: only a product in this table does.
#[must_use]
pub fn product_of(program: &str) -> Option<SignalAgent> {
    match program {
        "claude" | "claude-code" => Some(SignalAgent::ClaudeCode),
        "codex" => Some(SignalAgent::Codex),
        _ => None,
    }
}

/// What the held records say the session's application is doing, which the session's rows show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Evidence {
    /// An agent works and none of its waits stands.
    Working,
    /// At least one wait of an agent stands. This wins over working.
    Blocked,
}

/// One reading of what the held records say, and its place among the readings: a larger `order` was
/// taken later, under the lock of the records.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reading {
    /// The place of this reading among the readings of one session's records.
    pub order: u64,
    /// What the records said at this reading.
    pub evidence: Option<Evidence>,
}

/// What a signal is, to one record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Working,
    Done,
}

/// A record queues at most one `waiting` row in any span of this length. A wait that begins inside
/// the span has its row owed: the row is queued at the next look at the foreground or the next
/// signal after the span, and not at all when the wait ends before then.
pub const WAITING_ROW_SPAN_MS: u64 = 10_000;

/// How many rows a record may queue in a burst for the turns it starts (the working rows that end
/// no wait), and how many the session may queue in a burst for the turns that finish (the `done`
/// rows of all its records). Each allowance is given one back each [`TURN_ROW_REFILL_MS`].
pub const TURN_ROW_BURST: u32 = 6;

/// How often an allowance for turns is given back one row.
pub const TURN_ROW_REFILL_MS: u64 = 10_000;

/// One wait of a record: how many identical calls stand, and when it was set.
#[derive(Clone, Copy, Debug)]
struct Wait {
    count: u32,
    set_ms: u64,
}

/// An allowance of rows: a burst of [`TURN_ROW_BURST`], given back slowly.
#[derive(Debug)]
struct Bucket {
    tokens: u32,
    at_ms: u64,
}

impl Default for Bucket {
    /// A full allowance. It counts its refill from the first row taken.
    fn default() -> Self {
        Self {
            tokens: TURN_ROW_BURST,
            at_ms: 0,
        }
    }
}

impl Bucket {
    /// Takes one row from the allowance at `now`, and says whether there was one.
    fn take(&mut self, now: u64) -> bool {
        if self.tokens < TURN_ROW_BURST {
            let given = u32::try_from(now.saturating_sub(self.at_ms) / TURN_ROW_REFILL_MS)
                .unwrap_or(u32::MAX);
            self.tokens = self.tokens.saturating_add(given).min(TURN_ROW_BURST);
            self.at_ms = self
                .at_ms
                .saturating_add(u64::from(given).saturating_mul(TURN_ROW_REFILL_MS));
        }
        if self.tokens >= TURN_ROW_BURST {
            // A full allowance counts its refill from now, not from a time long past.
            self.at_ms = now;
        }
        if self.tokens == 0 {
            return false;
        }
        self.tokens -= 1;
        true
    }
}

#[derive(Debug)]
struct Record {
    product: Option<SignalAgent>,
    phase: Phase,
    waits: BTreeMap<Digest256, Wait>,
    began_ms: u64,
    /// When the record last counted a signal, on the clock of this module.
    touched_ms: u64,
    /// Whether local input has reached the session since the wait that stands now began.
    attended: bool,
    /// Whether a `waiting` row was queued for the wait that stands. False while no wait stands,
    /// and while the row of a wait is owed.
    announced: bool,
    /// When a `waiting` row was last queued for this record.
    waiting_row_ms: Option<u64>,
    /// What the worker read when the wait that stands began, for a row that is owed.
    facts: Facts,
    /// The allowance of rows for the turns this record starts.
    bucket: Bucket,
    /// When the record began to owe the row that ends its turn, which row that is (`done` or
    /// `idle`), and what the worker read with the signal. Set while the record holds no wait and
    /// the session's allowance had no row to give; a row is queued from it when one is given back,
    /// and the record's own last state is what the row says.
    owed_end: Option<(u64, AgentSignalChange, Facts)>,
}

/// How many records a session holds at once. A program in the session that invents conversations
/// cannot make the worker hold more than this.
pub const MAX_RECORDS: usize = 16;

/// How many distinct waits one record counts at once.
pub const MAX_WAITS: usize = 64;

/// What the worker read of the session when it recorded a change: facts of its own, never a word
/// of the caller.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    /// A terminal attachment that can give input was open.
    pub terminal: bool,
    /// Local input reached the session within [`TYPED_WINDOW_MS`].
    pub typed: bool,
}

/// A record's identity: the foreground program and the conversation.
type RecordKey = (ProcessStartIdentity, Digest256);

/// One admitted signal.
#[derive(Clone, Copy, Debug)]
pub struct Signal<'a> {
    /// The foreground program the signal counted under.
    pub process: &'a ProcessStartIdentity,
    /// The product the program's name belongs to, in the host's own table.
    pub product: Option<SignalAgent>,
    /// The digest of the conversation.
    pub source: Digest256,
    /// The state the hook said.
    pub state: AgentSignalState,
    /// The wait's digest, for `blocked` and `clear`.
    pub key: Option<Digest256>,
    /// What the worker read of the session.
    pub facts: Facts,
}

/// What one look at the session's foreground found.
#[derive(Clone, Copy, Debug)]
pub enum Look<'a> {
    /// No program holds the foreground: the shell does, or nothing does.
    Empty,
    /// This program holds the foreground.
    Program(&'a ProcessStartIdentity),
    /// A program holds the foreground and its identity cannot be read now. A program that cannot
    /// be read has not been shown to have left, so no record ends by this look.
    Unreadable,
}

/// Where one signal came from and what the worker read of the session when it arrived.
#[derive(Clone, Copy, Debug)]
pub struct Arrival<'a> {
    /// The process that called, as the kernel names it.
    pub caller: &'a ProcessStartIdentity,
    /// What the session's foreground is now.
    pub look: Look<'a>,
    /// The product the foreground program's name belongs to, in the host's own table.
    pub product: Option<SignalAgent>,
    /// Whether a terminal attachment that can give input is open.
    pub terminal: bool,
}

/// One row to queue, and whether the queue may shed it when it is full. The rows that start a wait
/// and that start a turn may be shed; the rows that end a wait, a turn or a record, and the row that
/// says the person is there, never are: a wait that is marked attended in the record has no other
/// row that says so, and the phone would be told of it again.
#[derive(Debug)]
struct Row {
    notice: AgentSignalNotice,
    sheddable: bool,
}

fn row(
    key: &RecordKey,
    product: Option<SignalAgent>,
    change: AgentSignalChange,
    facts: Facts,
    sheddable: bool,
) -> Row {
    Row {
        notice: AgentSignalNotice {
            process: key.0.clone(),
            source: key.1,
            change,
            product: Nullable(product),
            terminal: facts.terminal,
            typed: facts.typed,
        },
        sheddable,
    }
}

/// Queues the `waiting` row of the wait that stands, and the `attended` row after it where local
/// input has reached the session since the wait began, when the record's span allows it or when
/// `force` says the row may not wait any longer.
fn announce(key: &RecordKey, record: &mut Record, now: u64, force: bool, rows: &mut Vec<Row>) {
    let due = force
        || record
            .waiting_row_ms
            .is_none_or(|last| now.saturating_sub(last) >= WAITING_ROW_SPAN_MS);
    if !due {
        return;
    }
    record.waiting_row_ms = Some(now);
    record.announced = true;
    rows.push(row(
        key,
        record.product,
        AgentSignalChange::Waiting,
        record.facts,
        true,
    ));
    if record.attended {
        rows.push(row(
            key,
            record.product,
            AgentSignalChange::Attended,
            Facts::default(),
            false,
        ));
    }
}

/// Decides whether the row that ends a record's turn leaves now: the session's allowance gives it
/// one row, or the row is owed. A row that is owed says what the record says when the allowance
/// gives one back, and the record keeps the time it began to owe, which orders the owed rows.
fn turn_end(
    allowance: &mut Bucket,
    record: &mut Record,
    change: AgentSignalChange,
    facts: Facts,
    now: u64,
) -> Option<(AgentSignalChange, bool)> {
    if allowance.take(now) {
        record.owed_end = None;
        return Some((change, false));
    }
    let since = record.owed_end.map_or(now, |(since, ..)| since);
    record.owed_end = Some((since, change, facts));
    None
}

/// The records of one session. Every method takes the time of the change, which the caller reads
/// from the clock while it holds the lock that guards this table.
#[derive(Debug, Default)]
struct Table {
    records: BTreeMap<RecordKey, Record>,
    /// Whether the session has closed: every record ended with it, and no later signal counts.
    closed: bool,
    /// How many readings of the records' evidence have been taken.
    readings: u64,
    /// The session's one allowance of rows for the turns that end, the `done` rows and the `idle`
    /// rows of all its records. It is held here, beside the records and not in one, so that a
    /// record that ends or is given up for a new conversation takes none of it away and a new
    /// conversation brings none of its own.
    turn_end_allowance: Bucket,
}

impl Table {
    /// Applies one admitted signal and pushes the rows it makes, oldest first.
    fn apply(&mut self, now: u64, signal: Signal<'_>, rows: &mut Vec<Row>) {
        let Signal {
            process,
            product,
            source,
            state,
            key,
            facts,
        } = signal;
        if self.closed {
            return;
        }
        let record_key = (process.clone(), source);
        // An idle or a clear acts on a record that exists; neither starts one.
        if matches!(state, AgentSignalState::Idle | AgentSignalState::Clear)
            && !self.records.contains_key(&record_key)
        {
            return;
        }
        self.flush_owed(now, rows);
        if self.records.len() >= MAX_RECORDS && !self.records.contains_key(&record_key) {
            // The table is full. A new conversation takes the place of the record that last
            // counted a signal longest ago among those that say `done` and hold no wait; where no
            // record is such, the call is ignored.
            let oldest = self
                .records
                .iter()
                .filter(|(_, record)| record.phase == Phase::Done && record.waits.is_empty())
                .min_by_key(|(_, record)| record.touched_ms)
                .map(|(key, _)| key.clone());
            let Some(oldest) = oldest else {
                return;
            };
            self.end_record(&oldest, now, rows);
        }
        let mut created = false;
        let record = self.records.entry(record_key.clone()).or_insert_with(|| {
            created = true;
            Record {
                product,
                phase: Phase::Working,
                waits: BTreeMap::new(),
                began_ms: now,
                touched_ms: now,
                attended: false,
                announced: false,
                waiting_row_ms: None,
                facts: Facts::default(),
                bucket: Bucket {
                    tokens: TURN_ROW_BURST,
                    at_ms: now,
                },
                owed_end: None,
            }
        });
        record.product = product;
        // Any counted signal renews the work lease of a record that works. A record that holds a wait
        // gives the evidence of its waits alone (see `evidence`), so the work lease is not read while
        // a wait stands, and a repeated `blocked` that joins a wait lengthens nothing: it leaves the
        // wait's time as it was, below.
        record.touched_ms = now;
        let was_waiting = !record.waits.is_empty();
        let was_phase = record.phase;
        // The row that follows, and whether the queue may shed it, and whether a row that ends the
        // waits that stood comes first. Only a wait whose own row was queued has a row to end.
        let mut change: Option<(AgentSignalChange, bool)> = None;
        let mut leading = false;
        match state {
            AgentSignalState::Working => {
                record.waits.clear();
                record.phase = Phase::Working;
                // The record works again, so no row that ends its turn is owed.
                record.owed_end = None;
                if was_waiting && record.announced {
                    change = Some((AgentSignalChange::Working, false));
                } else if !was_waiting
                    && (was_phase != Phase::Working || created)
                    && record.bucket.take(now)
                {
                    change = Some((AgentSignalChange::Working, true));
                }
                record.announced = false;
            }
            AgentSignalState::Blocked => {
                if let Some(key) = key
                    && (record.waits.len() < MAX_WAITS || record.waits.contains_key(&key))
                {
                    // A repeat joins the wait that stands and keeps the time it was set. Once that
                    // wait's lease has ended, the call sets a time of its own and adds to the count:
                    // nothing but the wait's own end brings the count to nothing, so the clear of an
                    // older call never ends the wait that a later call made.
                    let wait = record.waits.entry(key).or_insert(Wait {
                        count: 0,
                        set_ms: now,
                    });
                    if now.saturating_sub(wait.set_ms) >= WAIT_LEASE_MS {
                        wait.set_ms = now;
                    }
                    wait.count = wait.count.saturating_add(1);
                }
                if !was_waiting && !record.waits.is_empty() {
                    // A record that holds a wait is waiting: no row that ends its turn is owed.
                    record.owed_end = None;
                    record.attended = false;
                    record.announced = false;
                    record.facts = facts;
                    announce(&record_key, record, now, false, rows);
                }
            }
            AgentSignalState::Clear => {
                if let Some(key) = key
                    && let Some(wait) = record.waits.get_mut(&key)
                {
                    wait.count -= 1;
                    if wait.count == 0 {
                        record.waits.remove(&key);
                    }
                }
                if was_waiting && record.waits.is_empty() {
                    record.phase = Phase::Working;
                    if record.announced {
                        change = Some((AgentSignalChange::Working, false));
                    }
                    record.announced = false;
                }
            }
            AgentSignalState::Done => {
                record.waits.clear();
                record.phase = Phase::Done;
                // The waits that stood end first, so the item that told the person of them ends
                // before the turn is reported as finished.
                leading = was_waiting && record.announced;
                if was_waiting || was_phase != Phase::Done || created {
                    change = turn_end(
                        &mut self.turn_end_allowance,
                        record,
                        AgentSignalChange::Done,
                        facts,
                        now,
                    );
                }
                record.announced = false;
            }
            AgentSignalState::Idle => {
                // A turn that was cut short has nothing to review. Where a wait stood it ends first,
                // as it does at `done`, so that its item ends before the record says `done`; where
                // the record says `done` already and no wait stands, nothing changes.
                if was_waiting || was_phase == Phase::Working {
                    record.waits.clear();
                    leading = was_waiting && record.announced;
                    record.phase = Phase::Done;
                    record.announced = false;
                    change = turn_end(
                        &mut self.turn_end_allowance,
                        record,
                        AgentSignalChange::Idle,
                        facts,
                        now,
                    );
                }
            }
        }
        let product = record.product;
        if leading {
            // The row that ends the waits that stood is never held back, whether or not the row
            // that follows it is.
            rows.push(row(
                &record_key,
                product,
                AgentSignalChange::Working,
                facts,
                false,
            ));
        }
        if let Some((change, sheddable)) = change {
            rows.push(row(&record_key, product, change, facts, sheddable));
        }
    }

    /// Queues the row of every wait whose row is owed and whose record's span has run out, and the
    /// row that ends the turn of every record that owes one while the session's allowance has a row
    /// to give, the record that has owed longest first.
    fn flush_owed(&mut self, now: u64, rows: &mut Vec<Row>) {
        for (key, record) in &mut self.records {
            if !record.waits.is_empty() && !record.announced {
                announce(key, record, now, false, rows);
            }
        }
        let mut owed: Vec<(u64, RecordKey)> = self
            .records
            .iter()
            .filter_map(|(key, record)| record.owed_end.map(|(since, ..)| (since, key.clone())))
            .collect();
        owed.sort();
        for (_, key) in owed {
            if !self.turn_end_allowance.take(now) {
                break;
            }
            if let Some(record) = self.records.get_mut(&key)
                && let Some((_, change, facts)) = record.owed_end.take()
            {
                rows.push(row(&key, record.product, change, facts, false));
            }
        }
    }

    /// Takes one local input to the session: one `Attended` for each record whose wait stands and
    /// has not yet been attended since it began. A wait whose row is owed is attended too, and its
    /// `attended` row follows its `waiting` row.
    fn attend(&mut self, now: u64, rows: &mut Vec<Row>) {
        self.flush_owed(now, rows);
        for (key, record) in &mut self.records {
            if !record.waits.is_empty() && !record.attended {
                record.attended = true;
                if record.announced {
                    rows.push(row(
                        key,
                        record.product,
                        AgentSignalChange::Attended,
                        Facts::default(),
                        false,
                    ));
                }
            }
        }
    }

    /// Whether a wait stands that local input has not yet attended.
    fn awaits_attention(&self) -> bool {
        self.records
            .values()
            .any(|record| !record.waits.is_empty() && !record.attended)
    }

    /// Whether any record holds a wait, whatever the lease of the wait and whether or not local
    /// input has attended it.
    fn holds_a_wait(&self) -> bool {
        self.records.values().any(|record| !record.waits.is_empty())
    }

    /// Ends every record whose program does not hold the foreground at this look, and every record
    /// that has lived 24 hours. A look that cannot read the foreground ends only the second kind.
    fn sweep(&mut self, now: u64, look: Look<'_>, rows: &mut Vec<Row>) {
        self.flush_owed(now, rows);
        let ended: Vec<RecordKey> = self
            .records
            .iter()
            .filter(|((process, _), record)| {
                let left = match look {
                    Look::Empty => true,
                    Look::Program(program) => !program.matches(process),
                    Look::Unreadable => false,
                };
                left || now.saturating_sub(record.began_ms) >= RECORD_LIFE_MS
            })
            .map(|(key, _)| key.clone())
            .collect();
        for key in ended {
            self.end_record(&key, now, rows);
        }
    }

    /// Ends one record. A wait whose row is still owed is announced first, so that the row that
    /// ends the record follows a row that began its wait.
    fn end_record(&mut self, key: &RecordKey, now: u64, rows: &mut Vec<Row>) {
        let Some(mut record) = self.records.remove(key) else {
            return;
        };
        if !record.waits.is_empty() && !record.announced {
            announce(key, &mut record, now, true, rows);
        }
        rows.push(row(
            key,
            record.product,
            AgentSignalChange::Ended,
            Facts::default(),
            false,
        ));
    }

    /// Ends every record, as the session closes, and counts no signal after it.
    fn end_all(&mut self, now: u64, rows: &mut Vec<Row>) {
        self.closed = true;
        let keys: Vec<RecordKey> = self.records.keys().cloned().collect();
        for key in keys {
            self.end_record(&key, now, rows);
        }
    }

    /// What the held records say the application is doing at `now`: a wait over work, each while its
    /// lease holds.
    ///
    /// A record that holds a wait gives the evidence of its waits alone: once their leases have
    /// ended it gives none, however lately it counted a signal, so a wait never falls back to work.
    fn evidence(&self, now: u64) -> Option<Evidence> {
        let mut working = false;
        for record in self.records.values() {
            if record.waits.is_empty() {
                working |= record.phase == Phase::Working
                    && now.saturating_sub(record.touched_ms) < WORK_LEASE_MS;
            } else if record
                .waits
                .values()
                .any(|wait| now.saturating_sub(wait.set_ms) < WAIT_LEASE_MS)
            {
                return Some(Evidence::Blocked);
            }
        }
        working.then_some(Evidence::Working)
    }
}

/// The agents of one session: their records, the queue their changes are journaled through, the
/// clock their times are read from, and what the worker has read of local input.
///
/// Three places change the records and every one of them journals what changed: a signal that
/// counted, the look at the foreground program that ends a record, and a person's local input that
/// attends a wait. Each reads the clock, changes the records and queues its rows while the lock of
/// the records is held, so the order of the rows is the order of the changes. The queue's lock is
/// the last any of them takes.
#[derive(Debug)]
pub struct Agents {
    table: Mutex<Table>,
    notices: Arc<SessionNotices>,
    clock: Arc<dyn SharedClock>,
    /// When local input last reached the session, on the clock, or none.
    last_input_ms: std::sync::atomic::AtomicU64,
    /// Stands between a change and the queueing of its rows, with the lock of the records held,
    /// for this host's own tests.
    #[cfg(feature = "testing")]
    pub before_queue: crate::testing::Stall,
}

impl Agents {
    /// Builds the agents of a session whose journal takes its notices from `notices`, with times
    /// read from `clock`.
    #[must_use]
    pub fn new(notices: Arc<SessionNotices>, clock: Arc<dyn SharedClock>) -> Self {
        Self {
            table: Mutex::new(Table::default()),
            notices,
            clock,
            last_input_ms: std::sync::atomic::AtomicU64::new(0),
            #[cfg(feature = "testing")]
            before_queue: crate::testing::Stall::default(),
        }
    }

    /// Takes one signal from `caller`, and says whether it counted.
    ///
    /// Records whose program no longer holds the foreground end first. The signal then counts only
    /// when the process that started the hook, through at most one shell, is the foreground
    /// program or a direct child of it ([`counts`]); any other signal changes no record, journals
    /// nothing and raises nothing.
    pub fn signal(
        &self,
        processes: &impl Processes,
        arrival: Arrival<'_>,
        params: &kr_protocol::signal::AgentSignalSetParams,
    ) -> bool {
        let program = match arrival.look {
            Look::Program(program) if counts(processes, arrival.caller, program) => Some(program),
            _ => None,
        };
        self.change(|table, now, rows| {
            table.sweep(now, arrival.look, rows);
            let Some(program) = program.filter(|_| !table.closed) else {
                return false;
            };
            let facts = Facts {
                terminal: arrival.terminal,
                typed: self.typed_at(now),
            };
            table.apply(
                now,
                Signal {
                    process: program,
                    product: arrival.product,
                    source: params.source,
                    state: params.state,
                    key: params.key.0,
                    facts,
                },
                rows,
            );
            true
        })
    }

    /// Ends the records whose program no longer holds the foreground, at one look at it, and
    /// journals each end. Returns whether any record ended.
    pub fn sweep(&self, look: Look<'_>) -> bool {
        self.change(|table, now, rows| {
            table.sweep(now, look, rows);
            rows.iter()
                .any(|row| row.notice.change == AgentSignalChange::Ended)
        })
    }

    /// Ends every record, as the session closes, and journals each end. The session calls it
    /// before it writes what is queued and its closure, so an `ended` row stands for every record
    /// that the worker held, ahead of the session's last row. A signal after it counts nothing.
    pub fn end_all(&self) {
        self.change(|table, now, rows| table.end_all(now, rows));
    }

    /// Takes one local input to the session. It is remembered for the finished-turn rule, and
    /// where a wait stands that no input has attended since it began, journaled once.
    pub fn local_input(&self) {
        self.change(|table, now, rows| {
            self.last_input_ms
                .store(now.max(1), std::sync::atomic::Ordering::Relaxed);
            if table.awaits_attention() {
                table.attend(now, rows);
            }
        });
    }

    /// What the held records say the application is doing now, while their leases hold, with the
    /// place of this reading among the readings of the records.
    ///
    /// The place is taken under the records' lock, so a reading that comes later saw the records
    /// at a later change; whoever publishes the readings keeps only the newest one it has seen, and
    /// a reading that was taken earlier never takes the place of a later one.
    #[must_use]
    pub fn reading(&self) -> Reading {
        let mut table = self.lock();
        table.readings = table.readings.saturating_add(1);
        Reading {
            order: table.readings,
            evidence: table.evidence(self.clock.boot_elapsed_ms()),
        }
    }

    /// What the held records say the application is doing now, while their leases hold.
    #[must_use]
    pub fn evidence(&self) -> Option<Evidence> {
        self.reading().evidence
    }

    /// Whether any record is held.
    #[must_use]
    pub fn holds_records(&self) -> bool {
        !self.lock().records.is_empty()
    }

    /// Whether any record of the session holds a wait.
    ///
    /// Every wait counts: one whose lease has ended, which [`Self::evidence`] no longer reports,
    /// and one that local input has attended. A wait ends only with the clear that matches it, the
    /// end of its record, or the end of the session, so a question the agent put to its hook is
    /// open for as long as this says so.
    #[must_use]
    pub fn holds_a_wait(&self) -> bool {
        self.lock().holds_a_wait()
    }

    fn typed_at(&self, now: u64) -> bool {
        let last = self
            .last_input_ms
            .load(std::sync::atomic::Ordering::Relaxed);
        last != 0 && now.saturating_sub(last) <= TYPED_WINDOW_MS
    }

    fn lock(&self) -> MutexGuard<'_, Table> {
        // Every change is made whole under the lock, so a panic elsewhere leaves nothing half done.
        self.table.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Makes one change: takes the lock, reads the clock, lets `change` alter the records and say
    /// which rows that made, and queues those rows before the lock is let go.
    fn change<R>(&self, change: impl FnOnce(&mut Table, u64, &mut Vec<Row>) -> R) -> R {
        let mut table = self.lock();
        let now = self.clock.boot_elapsed_ms();
        let mut rows = Vec::new();
        let result = change(&mut table, now, &mut rows);
        self.queue(rows);
        result
    }

    /// Queues each notice for the journal, with no order stamp. A signal's row holds digests, a
    /// process identity and two facts, and no words of the person's work, so no order of its
    /// decision can change what it may be shown as; and a stamp read here would be read after the
    /// notice was decided, which is the late reading a stamp must never be.
    fn queue(&self, rows: Vec<Row>) {
        #[cfg(feature = "testing")]
        self.before_queue.stand();
        for Row { notice, sheddable } in rows {
            let notice = kr_protocol::attention::SessionEventNotice::AgentSignal(notice);
            if sheddable {
                self.notices.push_sheddable(notice, None);
            } else {
                self.notices.push(notice, None);
            }
        }
    }
}

/// The rows that one admitted signal makes in a table that holds no other record, read at `now`
/// milliseconds on the boot clock. The tests of the crates that read the rows build them with it.
#[cfg(feature = "testing")]
#[must_use]
pub fn rows_of_one_signal(now: u64, signal: Signal<'_>) -> Vec<AgentSignalNotice> {
    let mut table = Table::default();
    let mut rows = Vec::new();
    table.apply(now, signal, &mut rows);
    rows.into_iter().map(|row| row.notice).collect()
}

/// What the admission reads of the process table: a parent, checked by start identity, and whether
/// a process is a shell.
pub trait Processes {
    /// The parent of `child`, read from the kernel and checked, or none when it cannot be said.
    fn parent(&self, child: &ProcessStartIdentity) -> Option<ProcessStartIdentity>;
    /// Whether `process` runs one of the system's shells: its executable resolves to a file named in
    /// the system's list of shells, whatever the executable is called.
    fn is_shell(&self, process: &ProcessStartIdentity) -> bool;
}

/// Whether a signal from `caller` counts under `program`, the session's foreground program: the
/// process that started the hook, through at most one shell, is the program or a direct child of
/// it. A deeper chain, and a parent that cannot be read, do not count.
#[must_use]
pub fn counts(
    processes: &impl Processes,
    caller: &ProcessStartIdentity,
    program: &ProcessStartIdentity,
) -> bool {
    let Some(first) = processes.parent(caller) else {
        return false;
    };
    if first.matches(program) {
        return true;
    }
    let starter = if processes.is_shell(&first) {
        let Some(above) = processes.parent(&first) else {
            return false;
        };
        above
    } else {
        first
    };
    starter.matches(program)
        || processes
            .parent(&starter)
            .is_some_and(|parent| parent.matches(program))
}

/// The kernel's answer to [`Processes`].
#[cfg(unix)]
#[derive(Clone, Copy, Debug)]
pub struct Kernel;

#[cfg(unix)]
impl Processes for Kernel {
    fn parent(&self, child: &ProcessStartIdentity) -> Option<ProcessStartIdentity> {
        crate::questions::binding::parent_of(child)
    }

    fn is_shell(&self, process: &ProcessStartIdentity) -> bool {
        let Ok(pid) = u32::try_from(process.pid.get()) else {
            return false;
        };
        crate::questions::binding::executable_path_of(pid)
            .and_then(|path| std::fs::canonicalize(path).ok())
            .is_some_and(|path| system_shells().contains(&path))
    }
}

/// The shells the admission trusts where the system's own list cannot be read.
#[cfg(unix)]
const FIXED_SHELLS: &str = "/bin/sh\n/bin/bash\n/bin/dash\n/bin/zsh\n/bin/ksh\n\
/usr/bin/sh\n/usr/bin/bash\n/usr/bin/dash\n/usr/bin/zsh\n/usr/bin/ksh\n";

/// The most that is read of the system's list of shells.
#[cfg(unix)]
const SHELLS_FILE_LIMIT: u64 = 16 * 1024;

/// The most lines of that list that are taken as shells.
#[cfg(unix)]
const SHELLS_LIMIT: usize = 64;

/// The files that are the system's shells: the absolute lines of `/etc/shells`, each resolved to the
/// file it names, or the fixed list where that file cannot be read. They are read once.
#[cfg(unix)]
fn system_shells() -> &'static [std::path::PathBuf] {
    static SHELLS: std::sync::OnceLock<Vec<std::path::PathBuf>> = std::sync::OnceLock::new();
    SHELLS.get_or_init(|| {
        let text = read_bounded(std::path::Path::new("/etc/shells"))
            .unwrap_or_else(|| FIXED_SHELLS.to_owned());
        shells_of(&text)
    })
}

/// At most [`SHELLS_FILE_LIMIT`] bytes of the file at `path`, as text, or none where it cannot be
/// read.
#[cfg(unix)]
fn read_bounded(path: &std::path::Path) -> Option<String> {
    use std::io::Read as _;

    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(SHELLS_FILE_LIMIT)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// The files that the lines of a list of shells name: a line that starts with `/`, up to
/// [`SHELLS_LIMIT`] of them, each resolved to the file it is. A comment, a relative path and a path
/// that cannot be resolved name none.
#[cfg(unix)]
fn shells_of(text: &str) -> Vec<std::path::PathBuf> {
    text.lines()
        .map(str::trim)
        .filter(|line| line.starts_with('/'))
        .take(SHELLS_LIMIT)
        .filter_map(|line| std::fs::canonicalize(line).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use kr_ipc::clock::ManualSharedClock;
    use kr_protocol::attention::SessionEventNotice;
    use kr_protocol::identity::ProcessStartSource;

    use super::*;

    fn process(pid: u64) -> ProcessStartIdentity {
        ProcessStartIdentity::new(pid, ProcessStartSource::LinuxProcStat, pid * 10)
    }

    fn digest(byte: u8) -> Digest256 {
        Digest256::from_bytes([byte; 32])
    }

    const AT: u64 = 1_000_000;
    const MINUTE: u64 = 60 * 1_000;

    /// What the journal's queue holds, oldest first, and empties it. The count is bounded.
    fn drained(notices: &SessionNotices) -> Vec<AgentSignalChange> {
        seen(notices)
            .into_iter()
            .map(|(change, _)| change)
            .collect()
    }

    /// The same, with what the worker read that each row carries. The count is bounded.
    fn seen(notices: &SessionNotices) -> Vec<(AgentSignalChange, Facts)> {
        let mut rows = Vec::new();
        for _ in 0..64 {
            let Some((SessionEventNotice::AgentSignal(notice), _)) = notices.front() else {
                break;
            };
            rows.push((
                notice.change,
                Facts {
                    terminal: notice.terminal,
                    typed: notice.typed,
                },
            ));
            notices.taken();
        }
        rows
    }

    /// The agents of one case, with a clock that only the case moves and the queue that the journal
    /// would read.
    struct Rig {
        agents: Agents,
        notices: Arc<SessionNotices>,
        clock: ManualSharedClock,
    }

    impl Rig {
        fn new() -> Self {
            let notices = Arc::new(SessionNotices::default());
            let clock = ManualSharedClock::new();
            let agents = Agents::new(Arc::clone(&notices), Arc::new(clock.clone()));
            Self {
                agents,
                notices,
                clock,
            }
        }

        /// Moves the clock to `at` milliseconds. It never goes back.
        fn at(&self, at: u64) {
            let now = self.clock.boot_elapsed_ms();
            assert!(at >= now, "the clock of a case does not go back");
            self.clock.advance(Duration::from_millis(at - now));
        }

        /// What the journal's queue holds, oldest first, and empties it. The count is bounded.
        fn drain(&self) -> Vec<AgentSignalChange> {
            drained(&self.notices)
        }

        /// Applies one admitted signal at `at` and returns the rows that it queued.
        fn apply(
            &self,
            at: u64,
            source: u8,
            state: AgentSignalState,
            key: Option<u8>,
        ) -> Vec<AgentSignalChange> {
            self.apply_seen(at, source, state, key, Facts::default())
                .into_iter()
                .map(|(change, _)| change)
                .collect()
        }

        /// The same, for a signal that carries `facts`, with what each row queued carries.
        fn apply_seen(
            &self,
            at: u64,
            source: u8,
            state: AgentSignalState,
            key: Option<u8>,
            facts: Facts,
        ) -> Vec<(AgentSignalChange, Facts)> {
            self.at(at);
            self.agents.change(|table, now, rows| {
                table.apply(
                    now,
                    Signal {
                        process: &process(100),
                        product: Some(SignalAgent::ClaudeCode),
                        source: digest(source),
                        state,
                        key: key.map(digest),
                        facts,
                    },
                    rows,
                );
            });
            seen(&self.notices)
        }

        fn evidence(&self, at: u64) -> Option<Evidence> {
            self.at(at);
            self.agents.evidence()
        }

        fn records(&self) -> usize {
            self.agents.lock().records.len()
        }
    }

    /// A parent table of one test: `(child, parent, child is a shell)`.
    struct Parents(Vec<(u64, u64, bool)>);

    impl Processes for Parents {
        fn parent(&self, child: &ProcessStartIdentity) -> Option<ProcessStartIdentity> {
            self.0
                .iter()
                .find(|(pid, ..)| *pid == child.pid.get())
                .map(|(_, parent, _)| process(*parent))
        }

        fn is_shell(&self, candidate: &ProcessStartIdentity) -> bool {
            self.0
                .iter()
                .any(|(pid, _, shell)| *pid == candidate.pid.get() && *shell)
        }
    }

    #[test]
    fn a_hook_counts_under_the_program_that_started_it_directly_or_through_one_shell() {
        let program = process(100);
        // hook 9 -> program 100.
        assert!(counts(
            &Parents(vec![(9, 100, false)]),
            &process(9),
            &program
        ));
        // hook 9 -> shell 8 -> program 100.
        assert!(counts(
            &Parents(vec![(9, 8, false), (8, 100, true)]),
            &process(9),
            &program
        ));
        // hook 9 -> helper 8 -> program 100: a direct child of the program started it.
        assert!(counts(
            &Parents(vec![(9, 8, false), (8, 100, false)]),
            &process(9),
            &program
        ));
        // hook 9 -> shell 8 -> helper 7 -> program 100: a shell and a helper.
        assert!(counts(
            &Parents(vec![(9, 8, false), (8, 7, true), (7, 100, false)]),
            &process(9),
            &program
        ));
    }

    #[test]
    fn a_deeper_chain_an_outside_chain_and_an_unreadable_parent_do_not_count() {
        let program = process(100);
        // hook 9 -> shell 8 -> helper 7 -> helper 6 -> program 100: too deep.
        assert!(!counts(
            &Parents(vec![
                (9, 8, false),
                (8, 7, true),
                (7, 6, false),
                (6, 100, false)
            ]),
            &process(9),
            &program
        ));
        // hook 9 -> helper 8 -> helper 7 -> program 100: two non-shell links.
        assert!(!counts(
            &Parents(vec![(9, 8, false), (8, 7, false), (7, 100, false)]),
            &process(9),
            &program
        ));
        // hook 9 -> shell 8 -> something else.
        assert!(!counts(
            &Parents(vec![(9, 8, false), (8, 50, true)]),
            &process(9),
            &program
        ));
        // A parent that cannot be read.
        assert!(!counts(&Parents(vec![]), &process(9), &program));
        assert!(!counts(
            &Parents(vec![(9, 8, false)]),
            &process(9),
            &program
        ));
    }

    #[test]
    fn two_identical_waits_need_two_clears_and_one_clear_leaves_another_key() {
        let rig = Rig::new();
        assert_eq!(
            rig.apply(AT, 1, AgentSignalState::Blocked, Some(7)),
            [AgentSignalChange::Waiting]
        );
        assert_eq!(
            rig.apply(AT + 1, 1, AgentSignalState::Blocked, Some(7)),
            [],
            "a second identical wait is no new change"
        );
        assert_eq!(rig.apply(AT + 2, 1, AgentSignalState::Blocked, Some(8)), []);
        assert_eq!(
            rig.apply(AT + 3, 1, AgentSignalState::Clear, Some(7)),
            [],
            "one clear of two identical waits leaves one"
        );
        assert_eq!(rig.evidence(AT + 3), Some(Evidence::Blocked));
        assert_eq!(
            rig.apply(AT + 4, 1, AgentSignalState::Clear, Some(8)),
            [],
            "the key 7 still holds its second count"
        );
        assert_eq!(rig.evidence(AT + 4), Some(Evidence::Blocked));
        assert_eq!(
            rig.apply(AT + 5, 1, AgentSignalState::Clear, Some(7)),
            [AgentSignalChange::Working],
            "the last clear ends the wait"
        );
        assert_eq!(rig.evidence(AT + 5), Some(Evidence::Working));
        assert_eq!(
            rig.apply(AT + 6, 1, AgentSignalState::Clear, Some(7)),
            [],
            "a clear of a key that is not held changes nothing"
        );
        // A key whose count reaches nothing leaves the other key standing. The record's span for
        // a `waiting` row has run out by now.
        let later = AT + 2 * WAITING_ROW_SPAN_MS;
        assert_eq!(
            rig.apply(later, 1, AgentSignalState::Blocked, Some(7)),
            [AgentSignalChange::Waiting]
        );
        assert_eq!(
            rig.apply(later + 1, 1, AgentSignalState::Blocked, Some(8)),
            []
        );
        assert_eq!(
            rig.apply(later + 2, 1, AgentSignalState::Clear, Some(7)),
            [],
            "the key 8 still stands"
        );
        assert_eq!(rig.evidence(later + 2), Some(Evidence::Blocked));
        assert_eq!(
            rig.apply(later + 3, 1, AgentSignalState::Clear, Some(8)),
            [AgentSignalChange::Working],
            "the last key's clear ends the wait"
        );
        assert_eq!(rig.evidence(later + 3), Some(Evidence::Working));
    }

    #[test]
    fn a_turn_level_signal_clears_only_the_waits_of_its_own_source() {
        let rig = Rig::new();
        let _ = rig.apply(AT, 1, AgentSignalState::Blocked, Some(7));
        let _ = rig.apply(AT, 2, AgentSignalState::Blocked, Some(7));
        assert_eq!(
            rig.apply(AT + 1, 1, AgentSignalState::Working, None),
            [AgentSignalChange::Working]
        );
        assert_eq!(
            rig.evidence(AT + 1),
            Some(Evidence::Blocked),
            "the other source's wait stands"
        );
        assert_eq!(
            rig.apply(AT + 2, 2, AgentSignalState::Done, None),
            [AgentSignalChange::Working, AgentSignalChange::Done],
            "the waits end before the turn is reported finished"
        );
        assert_eq!(rig.evidence(AT + 2), Some(Evidence::Working));
    }

    #[test]
    fn done_is_journaled_once_and_idle_ends_only_a_working_turn_with_nothing_to_review() {
        let rig = Rig::new();
        assert_eq!(
            rig.apply(AT, 1, AgentSignalState::Idle, None),
            [],
            "an idle starts no record"
        );
        let _ = rig.apply(AT, 1, AgentSignalState::Working, None);
        assert_eq!(
            rig.apply(AT + 1, 1, AgentSignalState::Done, None),
            [AgentSignalChange::Done]
        );
        assert_eq!(
            rig.apply(AT + 2, 1, AgentSignalState::Done, None),
            [],
            "a second end of the same turn raises nothing"
        );
        assert_eq!(
            rig.apply(AT + 3, 1, AgentSignalState::Idle, None),
            [],
            "the record says done already"
        );
        let _ = rig.apply(AT + 4, 1, AgentSignalState::Working, None);
        assert_eq!(
            rig.apply(AT + 5, 1, AgentSignalState::Idle, None),
            [AgentSignalChange::Idle],
            "a turn that was cut short is ended, quietly"
        );
        assert_eq!(rig.evidence(AT + 5), None);
        assert_eq!(
            rig.apply(AT + 6, 1, AgentSignalState::Done, None),
            [],
            "the turn has ended already: a done after it raises no review item"
        );
    }

    /// An idle ends the waits of its own conversation as a done does, ends the wait's item before
    /// the record says `done`, and raises no review item; another conversation's waits stand, and
    /// a record that says `done` already is not changed.
    #[test]
    fn idle_ends_the_waits_of_its_own_conversation_and_raises_no_review_item() {
        let rig = Rig::new();
        assert_eq!(
            rig.apply(AT, 1, AgentSignalState::Blocked, Some(7)),
            [AgentSignalChange::Waiting]
        );
        assert_eq!(
            rig.apply(AT + 1, 2, AgentSignalState::Blocked, Some(7)),
            [AgentSignalChange::Waiting]
        );
        assert_eq!(
            rig.apply(AT + 2, 3, AgentSignalState::Idle, None),
            [],
            "an idle of a conversation with no record starts none and changes nothing"
        );
        assert_eq!(rig.evidence(AT + 2), Some(Evidence::Blocked));
        assert_eq!(
            rig.apply(AT + 3, 1, AgentSignalState::Idle, None),
            [AgentSignalChange::Working, AgentSignalChange::Idle],
            "the wait ends as it does at done, and the turn is reported to no one"
        );
        assert_eq!(
            rig.evidence(AT + 3),
            Some(Evidence::Blocked),
            "the other conversation's wait stands"
        );
        assert_eq!(
            rig.apply(AT + 4, 1, AgentSignalState::Clear, Some(7)),
            [],
            "the wait was ended with the turn: its clear finds nothing"
        );
        assert_eq!(
            rig.apply(AT + 5, 1, AgentSignalState::Idle, None),
            [],
            "the record says done already"
        );
        assert_eq!(
            rig.apply(AT + 6, 2, AgentSignalState::Idle, None),
            [AgentSignalChange::Working, AgentSignalChange::Idle]
        );
        assert_eq!(rig.evidence(AT + 6), None);
    }

    /// A record that works counts toward the session's state for 60 minutes from its last counted
    /// signal, and a signal at minute 50 moves the end.
    #[test]
    fn work_counts_for_sixty_minutes_from_the_last_counted_signal() {
        let rig = Rig::new();
        assert_eq!(
            rig.apply(AT, 1, AgentSignalState::Working, None),
            [AgentSignalChange::Working]
        );
        assert_eq!(rig.evidence(AT + 59 * MINUTE), Some(Evidence::Working));
        assert_eq!(rig.evidence(AT + 61 * MINUTE), None, "the lease has ended");
        assert_eq!(rig.drain(), [], "the end of a lease writes no row");

        // A second record: a renewal at minute 50 moves the end, and writes no row.
        let rig = Rig::new();
        let _ = rig.apply(AT, 1, AgentSignalState::Working, None);
        assert_eq!(
            rig.apply(AT + 50 * MINUTE, 1, AgentSignalState::Working, None),
            [],
            "a renewal is held in memory and journals nothing"
        );
        assert_eq!(rig.evidence(AT + 109 * MINUTE), Some(Evidence::Working));
        assert_eq!(rig.evidence(AT + 111 * MINUTE), None);
    }

    /// Any counted signal of a record that works renews its lease: the clear of one of two waits,
    /// and a blocked.
    #[test]
    fn any_counted_signal_of_a_working_record_renews_its_lease_and_writes_no_row() {
        let rig = Rig::new();
        let _ = rig.apply(AT, 1, AgentSignalState::Working, None);
        assert_eq!(
            rig.apply(AT + 40 * MINUTE, 1, AgentSignalState::Clear, Some(7)),
            [],
            "a clear that finds no wait changes nothing"
        );
        assert_eq!(
            rig.evidence(AT + 99 * MINUTE),
            Some(Evidence::Working),
            "the clear renewed the lease"
        );
        assert_eq!(rig.drain(), []);
        // A wait that ends at minute 170 leaves the record at work, renewed from minute 170.
        let _ = rig.apply(AT + 100 * MINUTE, 1, AgentSignalState::Blocked, Some(7));
        assert_eq!(
            rig.apply(AT + 170 * MINUTE, 1, AgentSignalState::Clear, Some(7)),
            [AgentSignalChange::Working]
        );
        assert_eq!(rig.evidence(AT + 229 * MINUTE), Some(Evidence::Working));
        assert_eq!(rig.evidence(AT + 231 * MINUTE), None);
    }

    /// A wait counts toward the session's state for two hours from when it was set, each wait by
    /// its own time, and the end of the lease writes no row and ends nothing: the wait stands.
    #[test]
    fn a_wait_counts_for_two_hours_from_when_it_was_set_and_its_row_is_not_ended_by_the_lease() {
        let rig = Rig::new();
        assert_eq!(
            rig.apply(AT, 1, AgentSignalState::Blocked, Some(7)),
            [AgentSignalChange::Waiting]
        );
        assert_eq!(rig.evidence(AT + 119 * MINUTE), Some(Evidence::Blocked));
        assert_eq!(
            rig.evidence(AT + 121 * MINUTE),
            None,
            "the wait no longer shows as the session's state, and the work lease ended before it"
        );
        assert_eq!(rig.drain(), [], "no row marks the end of a lease");
        assert!(rig.agents.holds_records(), "the record stays");
        assert!(
            rig.agents
                .lock()
                .records
                .values()
                .any(|record| !record.waits.is_empty()),
            "the wait itself stands"
        );
        // A second wait has its own time.
        let _ = rig.apply(AT + 125 * MINUTE, 1, AgentSignalState::Blocked, Some(8));
        assert_eq!(rig.evidence(AT + 244 * MINUTE), Some(Evidence::Blocked));
        assert_eq!(rig.evidence(AT + 246 * MINUTE), None);
        // The person's answer still ends the wait with a row, long after the lease.
        let _ = rig.apply(AT + 300 * MINUTE, 1, AgentSignalState::Clear, Some(7));
        assert_eq!(
            rig.apply(AT + 301 * MINUTE, 1, AgentSignalState::Clear, Some(8)),
            [AgentSignalChange::Working],
            "the wait that stood past its lease ends by its clear"
        );
    }

    /// The times at which the waits that stand were set, oldest first.
    fn set_times(rig: &Rig) -> Vec<u64> {
        let mut times: Vec<u64> = rig
            .agents
            .lock()
            .records
            .values()
            .flat_map(|record| record.waits.values().map(|wait| wait.set_ms))
            .collect();
        times.sort_unstable();
        times
    }

    /// A repeat of a standing key joins the wait and does not renew its time, so the lease runs from
    /// the first set; a call after the lease has ended sets a new time and adds to the count, so
    /// each call of the key needs its own clear and the clear of an older call never ends the wait
    /// that a later call made.
    #[test]
    fn a_repeated_blocked_joins_its_wait_and_keeps_its_time_until_the_lease_ends() {
        let rig = Rig::new();
        let _ = rig.apply(AT, 1, AgentSignalState::Blocked, Some(7));
        let _ = rig.apply(AT + 60 * MINUTE, 1, AgentSignalState::Blocked, Some(7));
        assert_eq!(
            set_times(&rig),
            [AT],
            "a repeat joins the wait that stands and does not renew its time"
        );
        assert_eq!(rig.evidence(AT + 119 * MINUTE), Some(Evidence::Blocked));
        assert_eq!(
            rig.evidence(AT + 121 * MINUTE),
            None,
            "the lease ran from the first set"
        );
        let _ = rig.apply(AT + 130 * MINUTE, 1, AgentSignalState::Blocked, Some(7));
        assert_eq!(
            set_times(&rig),
            [AT + 130 * MINUTE],
            "a blocked after the lease ended sets a new time"
        );
        assert_eq!(rig.evidence(AT + 131 * MINUTE), Some(Evidence::Blocked));
        // Three calls of the key stand. The clear of an older call does not end the wait that a
        // later call made, and only the third clear brings the count to nothing.
        assert_eq!(
            rig.apply(AT + 132 * MINUTE, 1, AgentSignalState::Clear, Some(7)),
            [],
            "one clear of three ends nothing"
        );
        assert_eq!(
            rig.apply(AT + 133 * MINUTE, 1, AgentSignalState::Clear, Some(7)),
            [],
            "two clears of three end nothing"
        );
        assert_eq!(rig.evidence(AT + 134 * MINUTE), Some(Evidence::Blocked));
        assert_eq!(
            rig.apply(AT + 135 * MINUTE, 1, AgentSignalState::Clear, Some(7)),
            [AgentSignalChange::Working],
            "the clear of the last call ends the wait"
        );
    }

    /// A `blocked` that joins a wait whose lease holds leaves the wait's time as it was, and a
    /// record that holds a wait gives the evidence of its waits alone: when their leases have ended
    /// it gives none, however lately it counted a signal.
    #[test]
    fn a_repeat_at_the_end_of_a_wait_lease_holds_the_computer_no_longer() {
        // A repeat at minute 119 joins the wait set at minute 0.
        let rig = Rig::new();
        let _ = rig.apply(AT, 1, AgentSignalState::Blocked, Some(7));
        let _ = rig.apply(AT + 119 * MINUTE, 1, AgentSignalState::Blocked, Some(7));
        assert_eq!(set_times(&rig), [AT], "the repeat renewed no time");
        assert_eq!(rig.evidence(AT + 120 * MINUTE - 1), Some(Evidence::Blocked));
        assert_eq!(
            rig.evidence(AT + 121 * MINUTE),
            None,
            "a record that holds a wait gives its waits' evidence alone, and the repeat did not lengthen the wait"
        );
        assert_eq!(
            rig.evidence(AT + 179 * MINUTE),
            None,
            "the repeat held the computer for no further hour"
        );

        // A counted signal that is not a wait renews the record's work, and the record still gives
        // none once its wait's lease has ended.
        let rig = Rig::new();
        let _ = rig.apply(AT, 1, AgentSignalState::Blocked, Some(7));
        assert_eq!(
            rig.apply(AT + 119 * MINUTE, 1, AgentSignalState::Clear, Some(8)),
            [],
            "a clear that finds no wait changes nothing"
        );
        assert_eq!(
            rig.evidence(AT + 121 * MINUTE),
            None,
            "a record with a wait gives that wait's evidence alone, and it has ended"
        );
    }

    #[test]
    fn a_record_ends_when_its_program_leaves_the_foreground_or_after_a_day() {
        let rig = Rig::new();
        let _ = rig.apply(AT, 1, AgentSignalState::Blocked, Some(7));
        let program = process(100);
        let other = process(200);
        rig.at(AT + 1);
        assert!(!rig.agents.sweep(Look::Program(&program)));
        rig.at(AT + 2);
        assert!(rig.agents.sweep(Look::Program(&other)));
        assert_eq!(rig.drain(), [AgentSignalChange::Ended]);
        assert_eq!(rig.evidence(AT + 2), None);

        let _ = rig.apply(AT + 3, 1, AgentSignalState::Working, None);
        rig.at(AT + 3 + RECORD_LIFE_MS - 1);
        assert!(!rig.agents.sweep(Look::Program(&program)));
        rig.at(AT + 3 + RECORD_LIFE_MS);
        assert!(rig.agents.sweep(Look::Program(&program)));
        assert_eq!(rig.drain(), [AgentSignalChange::Ended]);
        let _ = rig.apply(AT + 4 + RECORD_LIFE_MS, 1, AgentSignalState::Working, None);
        assert!(
            rig.agents.sweep(Look::Empty),
            "no foreground program ends every record"
        );
    }

    /// A look that cannot read the foreground's identity ends no record that the program's leaving
    /// would end, in the sweep that a signal makes and in the look alike.
    #[test]
    fn an_unreadable_foreground_ends_no_record_before_its_day() {
        let rig = Rig::new();
        let _ = rig.apply(AT, 1, AgentSignalState::Blocked, Some(7));
        rig.at(AT + MINUTE);
        assert!(!rig.agents.sweep(Look::Unreadable));
        assert_eq!(rig.drain(), []);
        assert_eq!(rig.evidence(AT + MINUTE), Some(Evidence::Blocked));

        // A signal's own sweep reads the same look.
        let hook = process(101);
        let table = Parents(vec![(101, 100, false)]);
        let params = kr_protocol::signal::AgentSignalSetParams {
            session_id: kr_protocol::ids::SessionId::new(kr_protocol::scalars::Uuid::from_bytes(
                [3; 16],
            )),
            agent: SignalAgent::ClaudeCode,
            state: AgentSignalState::Blocked,
            source: digest(2),
            key: Nullable(Some(digest(7))),
        };
        rig.at(AT + 2 * MINUTE);
        assert!(
            !rig.agents.signal(
                &table,
                Arrival {
                    caller: &hook,
                    look: Look::Unreadable,
                    product: None,
                    terminal: false,
                },
                &params,
            ),
            "with no program to count under nothing counts"
        );
        assert_eq!(rig.drain(), [], "and no record ended");
        assert_eq!(rig.records(), 1);
    }

    /// The record's lifetime runs on the clock of the records even where the foreground cannot be
    /// read.
    #[test]
    fn a_record_ends_after_a_day_even_when_the_foreground_cannot_be_read() {
        let rig = Rig::new();
        assert_eq!(
            rig.apply(AT, 1, AgentSignalState::Blocked, Some(7)),
            [AgentSignalChange::Waiting],
            "the first wait of a record is announced at once"
        );
        rig.at(AT + RECORD_LIFE_MS - 1);
        assert!(!rig.agents.sweep(Look::Unreadable));
        rig.at(AT + RECORD_LIFE_MS);
        assert!(rig.agents.sweep(Look::Unreadable));
        assert_eq!(
            rig.drain(),
            [AgentSignalChange::Ended],
            "the record's end is the one row left"
        );
        assert_eq!(rig.records(), 0);
    }

    /// A wait counts as open whatever its lease and whether a person has attended it, and work and
    /// the end of the wait do not.
    #[test]
    fn every_wait_counts_whatever_its_lease_and_whether_it_was_attended() {
        let rig = Rig::new();
        assert!(!rig.agents.holds_a_wait(), "no record holds a wait");
        let _ = rig.apply(AT, 1, AgentSignalState::Working, None);
        assert!(!rig.agents.holds_a_wait(), "work is not a wait");
        let _ = rig.apply(AT + 1, 1, AgentSignalState::Blocked, Some(7));
        assert!(rig.agents.holds_a_wait());
        assert_eq!(rig.evidence(AT + 2), Some(Evidence::Blocked));

        rig.agents.local_input();
        assert!(
            !rig.agents.lock().awaits_attention(),
            "the wait is attended"
        );
        assert!(
            rig.agents.holds_a_wait(),
            "an attended wait is still open: the agent is still waiting on the hook"
        );

        assert_eq!(
            rig.evidence(AT + 1 + WAIT_LEASE_MS),
            None,
            "the lease has ended, and the readers that follow leases say nothing"
        );
        assert!(
            rig.agents.holds_a_wait(),
            "a wait whose lease has ended is still open until its clear"
        );

        let _ = rig.apply(AT + 2 + WAIT_LEASE_MS, 1, AgentSignalState::Clear, Some(7));
        assert!(!rig.agents.holds_a_wait(), "the clear ends the wait");
    }

    #[test]
    fn local_input_attends_a_standing_wait_once_and_a_later_wait_again() {
        let rig = Rig::new();
        rig.agents.local_input();
        assert_eq!(rig.drain(), [], "no record, nothing to attend");
        let _ = rig.apply(AT, 1, AgentSignalState::Working, None);
        assert!(!rig.agents.lock().awaits_attention(), "work is not a wait");
        let _ = rig.apply(AT + 1, 1, AgentSignalState::Blocked, Some(7));
        assert!(rig.agents.lock().awaits_attention());
        rig.agents.local_input();
        assert_eq!(rig.drain(), [AgentSignalChange::Attended]);
        assert!(
            !rig.agents.lock().awaits_attention(),
            "the wait is attended once"
        );
        rig.agents.local_input();
        assert_eq!(rig.drain(), []);
        let _ = rig.apply(AT + 2, 1, AgentSignalState::Clear, Some(7));
        let _ = rig.apply(
            AT + 2 * WAITING_ROW_SPAN_MS,
            1,
            AgentSignalState::Blocked,
            Some(8),
        );
        rig.agents.local_input();
        assert_eq!(
            rig.drain(),
            [AgentSignalChange::Attended],
            "a wait that begins later is not attended by input that came before it"
        );
    }

    /// The row that says the person is there is never shed: the record has marked the wait attended
    /// and nothing repairs a row that was dropped, so the phone would still be told of that wait. A
    /// queue that holds as many rows as it may still takes it.
    #[test]
    fn a_full_queue_still_takes_the_row_that_says_the_wait_is_attended() {
        let rig = Rig::new();
        let _ = rig.apply(AT, 1, AgentSignalState::Working, None);
        let _ = rig.apply(AT + 1, 1, AgentSignalState::Blocked, Some(7));
        // The journal's store is full, so the queue holds every row nobody took.
        for _ in 0..crate::notices::CAPACITY {
            rig.notices.push(
                SessionEventNotice::AgentSignal(AgentSignalNotice {
                    process: process(7),
                    source: digest(9),
                    change: AgentSignalChange::Working,
                    product: Nullable(None),
                    terminal: false,
                    typed: false,
                }),
                None,
            );
        }
        rig.agents.local_input();
        let mut changes = Vec::new();
        for _ in 0..=crate::notices::CAPACITY + 1 {
            let Some((SessionEventNotice::AgentSignal(notice), _)) = rig.notices.front() else {
                break;
            };
            changes.push(notice.change);
            rig.notices.taken();
        }
        assert_eq!(
            changes.len(),
            crate::notices::CAPACITY + 1,
            "the attended row joined the rows that were queued"
        );
        assert_eq!(changes.last(), Some(&AgentSignalChange::Attended));
    }

    #[test]
    fn the_facts_the_worker_read_ride_on_the_change_they_belong_to() {
        let rig = Rig::new();
        let facts = Facts {
            terminal: true,
            typed: true,
        };
        rig.at(AT);
        rig.agents.change(|table, now, rows| {
            table.apply(
                now,
                Signal {
                    process: &process(100),
                    product: None,
                    source: digest(1),
                    state: AgentSignalState::Blocked,
                    key: Some(digest(7)),
                    facts,
                },
                rows,
            );
            assert_eq!(rows.len(), 1);
            assert!(rows[0].notice.terminal && rows[0].notice.typed);
            table.sweep(now, Look::Empty, rows);
            assert!(
                !rows[1].notice.terminal && !rows[1].notice.typed,
                "an end carries no fact of the terminal"
            );
        });
    }

    #[test]
    fn a_program_that_invents_conversations_and_waits_fills_no_more_than_the_bounds() {
        let rig = Rig::new();
        for source in 0..=u8::try_from(MAX_RECORDS * 2).expect("a small count") {
            let _ = rig.apply(AT, source, AgentSignalState::Working, None);
        }
        assert_eq!(rig.records(), MAX_RECORDS);
        for key in 0..=u8::try_from(MAX_WAITS * 2).expect("a small count") {
            let _ = rig.apply(AT, 0, AgentSignalState::Blocked, Some(key));
        }
        let held = rig.agents.lock();
        let record = held
            .records
            .values()
            .find(|record| !record.waits.is_empty());
        assert_eq!(record.map(|record| record.waits.len()), Some(MAX_WAITS));
    }

    /// A row of an agent's signal is queued with no order stamp, whichever of the three places
    /// that change a record made it: a signal that counted, a person's local input, and the end of
    /// a record. The journal then keeps the row with neither column and reads it as having none.
    #[test]
    fn a_signal_row_is_queued_with_no_order_stamp_for_each_change_that_makes_one() {
        let rig = Rig::new();
        let program = process(100);
        let hook = process(101);
        let table = Parents(vec![(101, 100, false)]);
        let params = kr_protocol::signal::AgentSignalSetParams {
            session_id: kr_protocol::ids::SessionId::new(kr_protocol::scalars::Uuid::from_bytes(
                [3; 16],
            )),
            agent: SignalAgent::ClaudeCode,
            state: AgentSignalState::Blocked,
            source: digest(1),
            key: Nullable(Some(digest(7))),
        };
        rig.at(AT);
        assert!(rig.agents.signal(
            &table,
            Arrival {
                caller: &hook,
                look: Look::Program(&program),
                product: Some(SignalAgent::ClaudeCode),
                terminal: true,
            },
            &params,
        ));
        rig.at(AT + 1);
        rig.agents.local_input();
        rig.at(AT + 2);
        assert!(
            rig.agents.sweep(Look::Empty),
            "the record ends with its program"
        );

        let mut changes = Vec::new();
        for _ in 0..8 {
            let Some((notice, stamp)) = rig.notices.front() else {
                break;
            };
            let SessionEventNotice::AgentSignal(notice) = notice else {
                panic!("only signal rows are queued here");
            };
            assert!(
                stamp.is_none(),
                "{:?} is queued with no stamp",
                notice.change
            );
            changes.push(notice.change);
            rig.notices.taken();
        }
        assert_eq!(
            changes,
            [
                AgentSignalChange::Waiting,
                AgentSignalChange::Attended,
                AgentSignalChange::Ended
            ]
        );
    }

    /// A loop of waits that begin and end writes a bounded number of rows, and the clear that ends
    /// the last wait that was announced is never lost.
    #[test]
    fn a_loop_of_blocked_and_clear_writes_a_bounded_number_of_rows_and_loses_no_final_clear() {
        let rig = Rig::new();
        let mut written = Vec::new();
        for _ in 0..1_000 {
            written.extend(rig.apply(AT, 1, AgentSignalState::Blocked, Some(7)));
            written.extend(rig.apply(AT, 1, AgentSignalState::Clear, Some(7)));
        }
        assert_eq!(
            written,
            [AgentSignalChange::Waiting, AgentSignalChange::Working],
            "a thousand cycles in one instant write the rows of one"
        );
        // Once the span has run out, a wait that begins is announced, and its clear is written.
        let later = AT + WAITING_ROW_SPAN_MS;
        assert_eq!(
            rig.apply(later, 1, AgentSignalState::Blocked, Some(7)),
            [AgentSignalChange::Waiting]
        );
        assert_eq!(
            rig.apply(later, 1, AgentSignalState::Clear, Some(7)),
            [AgentSignalChange::Working],
            "the clear that ends an announced wait is never dropped"
        );
        // A wait that stands at the end of the loop is announced by the next look after its span.
        for _ in 0..1_000 {
            assert_eq!(rig.apply(later, 1, AgentSignalState::Blocked, Some(7)), []);
            assert_eq!(rig.apply(later, 1, AgentSignalState::Clear, Some(7)), []);
        }
        let _ = rig.apply(later, 1, AgentSignalState::Blocked, Some(7));
        rig.at(later + WAITING_ROW_SPAN_MS);
        assert!(!rig.agents.sweep(Look::Program(&process(100))));
        assert_eq!(rig.drain(), [AgentSignalChange::Waiting]);
        assert_eq!(
            rig.apply(
                later + WAITING_ROW_SPAN_MS,
                1,
                AgentSignalState::Clear,
                Some(7)
            ),
            [AgentSignalChange::Working],
            "the final clear is written"
        );
    }

    /// The row of a wait that began inside the span of an earlier row is owed, never lost: it is
    /// written at the next look or signal after the span, before the row that ends its record,
    /// and not at all when the wait ends first.
    #[test]
    fn the_row_of_a_wait_that_began_inside_the_span_is_owed_and_written_before_its_records_end() {
        let rig = Rig::new();
        let program = process(100);
        assert_eq!(
            rig.apply(AT, 1, AgentSignalState::Blocked, Some(7)),
            [AgentSignalChange::Waiting]
        );
        assert_eq!(
            rig.apply(AT + 1, 1, AgentSignalState::Clear, Some(7)),
            [AgentSignalChange::Working]
        );
        assert_eq!(
            rig.apply(AT + 2, 1, AgentSignalState::Blocked, Some(8)),
            [],
            "the row of a wait that begins inside the span is owed"
        );
        assert_eq!(
            rig.evidence(AT + 2),
            Some(Evidence::Blocked),
            "the session's state shows the wait at once"
        );
        rig.at(AT + WAITING_ROW_SPAN_MS - 1);
        assert!(!rig.agents.sweep(Look::Program(&program)));
        assert_eq!(rig.drain(), [], "a look inside the span writes nothing");
        rig.at(AT + WAITING_ROW_SPAN_MS);
        assert!(!rig.agents.sweep(Look::Program(&program)));
        assert_eq!(
            rig.drain(),
            [AgentSignalChange::Waiting],
            "the first look after the span writes the row"
        );

        // A wait that ends before its row is due writes no row at all.
        let _ = rig.apply(
            AT + WAITING_ROW_SPAN_MS + 1,
            1,
            AgentSignalState::Clear,
            Some(8),
        );
        assert_eq!(
            rig.apply(
                AT + WAITING_ROW_SPAN_MS + 2,
                1,
                AgentSignalState::Blocked,
                Some(9)
            ),
            []
        );
        assert_eq!(
            rig.apply(
                AT + WAITING_ROW_SPAN_MS + 3,
                1,
                AgentSignalState::Clear,
                Some(9)
            ),
            []
        );
        rig.at(AT + 3 * WAITING_ROW_SPAN_MS);
        assert!(!rig.agents.sweep(Look::Program(&program)));
        assert_eq!(rig.drain(), [], "a look after it finds nothing owed");

        // The end of a record announces a wait whose row is owed first.
        let other = Rig::new();
        let _ = other.apply(AT, 1, AgentSignalState::Blocked, Some(7));
        let _ = other.apply(AT + 1, 1, AgentSignalState::Clear, Some(7));
        assert_eq!(
            other.apply(AT + 2, 1, AgentSignalState::Blocked, Some(8)),
            []
        );
        other.agents.end_all();
        assert_eq!(
            other.drain(),
            [AgentSignalChange::Waiting, AgentSignalChange::Ended],
            "the owed row comes before the end of its record"
        );
    }

    /// The rows that start a turn come from an allowance of a few for each record, and the rows that
    /// end one from one allowance of a few for the session, both given back slowly. A hundred turns
    /// that finish in one second leave the allowance's rows, and then ONE owed row that says the
    /// record's last state when the allowance gives a row back.
    #[test]
    fn a_hundred_finished_turns_in_one_second_leave_the_allowances_rows_and_one_owed_row() {
        let rig = Rig::new();
        let allowance = usize::try_from(TURN_ROW_BURST).expect("a small count");
        let typed = Facts {
            terminal: false,
            typed: true,
        };
        let mut written = Vec::new();
        for turn in 0..100 {
            written.extend(rig.apply_seen(
                AT,
                1,
                AgentSignalState::Working,
                None,
                Facts::default(),
            ));
            let facts = if turn == 99 { typed } else { Facts::default() };
            written.extend(rig.apply_seen(AT, 1, AgentSignalState::Done, None, facts));
        }
        let count = |change| written.iter().filter(|(row, _)| *row == change).count();
        assert_eq!(count(AgentSignalChange::Working), allowance);
        assert_eq!(
            count(AgentSignalChange::Done),
            allowance,
            "the rows that finish turns leave from the session's allowance and no more"
        );
        assert_eq!(
            rig.apply_seen(
                AT + TURN_ROW_REFILL_MS,
                1,
                AgentSignalState::Working,
                None,
                Facts::default()
            ),
            [
                (AgentSignalChange::Done, typed),
                (AgentSignalChange::Working, Facts::default())
            ],
            "one row is given back after the refill time, and the owed row says the last state"
        );
    }

    /// The same for the rows of turns that are cut short: they come from the same one allowance.
    #[test]
    fn a_hundred_cut_short_turns_in_one_second_leave_the_allowances_rows_and_one_owed_row() {
        let rig = Rig::new();
        let allowance = usize::try_from(TURN_ROW_BURST).expect("a small count");
        let typed = Facts {
            terminal: false,
            typed: true,
        };
        let mut written = Vec::new();
        for turn in 0..100 {
            written.extend(rig.apply_seen(
                AT,
                1,
                AgentSignalState::Working,
                None,
                Facts::default(),
            ));
            let facts = if turn == 99 { typed } else { Facts::default() };
            written.extend(rig.apply_seen(AT, 1, AgentSignalState::Idle, None, facts));
        }
        let count = |change| written.iter().filter(|(row, _)| *row == change).count();
        assert_eq!(count(AgentSignalChange::Working), allowance);
        assert_eq!(
            count(AgentSignalChange::Idle),
            allowance,
            "the rows that cut turns short leave from the same allowance and no more"
        );
        assert_eq!(
            rig.apply_seen(
                AT + TURN_ROW_REFILL_MS,
                1,
                AgentSignalState::Working,
                None,
                Facts::default()
            ),
            [
                (AgentSignalChange::Idle, typed),
                (AgentSignalChange::Working, Facts::default())
            ],
            "one row is given back after the refill time, and the owed row says the last state"
        );
    }

    /// The row that ends a wait is never held back: a wait that ends by going idle writes its row at
    /// once while the session's allowance for the rows that end turns is empty, and the idle row
    /// that follows it is owed.
    #[test]
    fn a_wait_that_ends_by_idle_writes_its_row_at_once_while_the_allowance_is_empty() {
        let rig = Rig::new();
        for _ in 0..TURN_ROW_BURST {
            let _ = rig.apply(AT, 1, AgentSignalState::Working, None);
            assert_eq!(
                rig.apply(AT, 1, AgentSignalState::Done, None),
                [AgentSignalChange::Done]
            );
        }
        assert_eq!(
            rig.apply(AT, 2, AgentSignalState::Blocked, Some(7)),
            [AgentSignalChange::Waiting]
        );
        assert_eq!(
            rig.apply(AT, 2, AgentSignalState::Idle, None),
            [AgentSignalChange::Working],
            "the row that ends the wait is written at once, and the idle row is owed"
        );
        rig.at(AT + TURN_ROW_REFILL_MS);
        assert!(!rig.agents.sweep(Look::Program(&process(100))));
        assert_eq!(rig.drain(), [AgentSignalChange::Idle]);
    }

    /// A record that ends before its owed row leaves gets the row that ends it at once, and the
    /// owed row is never written after it.
    #[test]
    fn a_record_that_ends_before_its_owed_row_leaves_gets_its_ending_row_at_once() {
        let rig = Rig::new();
        for _ in 0..TURN_ROW_BURST {
            let _ = rig.apply(AT, 1, AgentSignalState::Working, None);
            let _ = rig.apply(AT, 1, AgentSignalState::Done, None);
        }
        let _ = rig.apply(AT, 2, AgentSignalState::Working, None);
        assert_eq!(
            rig.apply(AT, 2, AgentSignalState::Done, None),
            [],
            "the allowance is empty, so the row is owed"
        );
        rig.at(AT + 1);
        assert!(rig.agents.sweep(Look::Empty));
        assert_eq!(
            rig.drain(),
            [AgentSignalChange::Ended, AgentSignalChange::Ended],
            "both records end at once, the one that owed a row too"
        );
        rig.at(AT + 2 * TURN_ROW_REFILL_MS);
        assert!(!rig.agents.sweep(Look::Empty));
        assert_eq!(
            rig.drain(),
            [],
            "no owed row is written for a record that has ended"
        );
    }

    /// The owed rows are written oldest first, and a conversation that takes the place of another
    /// brings no allowance of its own: its row is owed behind those that owe longer.
    #[test]
    fn owed_rows_are_written_oldest_first_and_a_new_conversation_brings_no_allowance() {
        let rig = Rig::new();
        let owes = |source: u8| {
            rig.agents
                .lock()
                .records
                .get(&(process(100), digest(source)))
                .is_some_and(|record| record.owed_end.is_some())
        };
        let sources = u8::try_from(MAX_RECORDS).expect("a small count");
        for source in 0..sources {
            let at = AT + u64::from(source);
            let _ = rig.apply(at, source, AgentSignalState::Working, None);
            let _ = rig.apply(at, source, AgentSignalState::Done, None);
        }
        assert!(
            !owes(0) && !owes(5),
            "the first rows left from the allowance"
        );
        assert!(owes(6) && owes(sources - 1), "the rest are owed");

        // The table is full: the seventeenth conversation takes the place of the oldest record.
        let at = AT + u64::from(sources);
        assert_eq!(
            rig.apply(at, sources, AgentSignalState::Working, None),
            [AgentSignalChange::Ended, AgentSignalChange::Working]
        );
        assert_eq!(
            rig.apply(at, sources, AgentSignalState::Done, None),
            [],
            "it has no allowance of its own: its row is owed"
        );
        assert!(owes(sources));

        // One row is given back: it goes to the record that has owed longest.
        rig.at(at + TURN_ROW_REFILL_MS);
        assert!(!rig.agents.sweep(Look::Program(&process(100))));
        assert_eq!(rig.drain(), [AgentSignalChange::Done]);
        assert!(!owes(6), "the record that owed longest has its row");
        assert!(owes(7), "the next one still owes");
    }

    /// A table that is full gives a new conversation the place of the record that says `done` and
    /// last counted a signal longest ago, and journals the end of the record that leaves; with no
    /// such record the call is ignored.
    #[test]
    fn a_full_table_gives_a_new_conversation_the_place_of_the_oldest_record_that_is_done() {
        let rig = Rig::new();
        // Each conversation finishes its turn a refill apart, so the session's allowance for the
        // rows that end turns never runs out here.
        for source in 0..u8::try_from(MAX_RECORDS).expect("a small count") {
            let at = AT + u64::from(source) * TURN_ROW_REFILL_MS;
            let _ = rig.apply(at, source, AgentSignalState::Working, None);
            assert_eq!(
                rig.apply(at + 1, source, AgentSignalState::Done, None),
                [AgentSignalChange::Done]
            );
        }
        assert_eq!(rig.records(), MAX_RECORDS);
        // The first conversation, the oldest by its creation, counts a signal again: the one that
        // last counted a signal longest ago is now the second.
        let again =
            AT + u64::from(u8::try_from(MAX_RECORDS).expect("a small count")) * TURN_ROW_REFILL_MS;
        assert_eq!(
            rig.apply(again, 0, AgentSignalState::Working, None),
            [AgentSignalChange::Working]
        );
        assert_eq!(
            rig.apply(again + 1, 0, AgentSignalState::Done, None),
            [AgentSignalChange::Done]
        );
        // The seventeenth conversation of the same agent process.
        let newest = u8::try_from(MAX_RECORDS).expect("a small count");
        let at = again + TURN_ROW_REFILL_MS;
        assert_eq!(
            rig.apply(at, newest, AgentSignalState::Working, None),
            [AgentSignalChange::Ended, AgentSignalChange::Working],
            "the record that is done and last counted a signal longest ago leaves, and its end is journaled"
        );
        assert_eq!(
            rig.apply(at + 1, newest, AgentSignalState::Done, None),
            [AgentSignalChange::Done],
            "the seventeenth conversation still raises its item's row"
        );
        assert_eq!(rig.records(), MAX_RECORDS);
        let held = |source: u8| {
            rig.agents
                .lock()
                .records
                .keys()
                .any(|(_, held)| *held == digest(source))
        };
        assert!(
            !held(1),
            "the record that left is the one whose last signal is the oldest"
        );
        assert!(
            held(0),
            "the oldest by creation stays: it counted a signal again"
        );

        // A table of conversations that all work has no place to give: the call is ignored.
        let full = Rig::new();
        for source in 0..=u8::try_from(MAX_RECORDS).expect("a small count") {
            let _ = full.apply(AT, source, AgentSignalState::Working, None);
        }
        assert_eq!(full.records(), MAX_RECORDS);
        assert!(
            !full
                .agents
                .lock()
                .records
                .keys()
                .any(|(_, source)| *source == digest(u8::try_from(MAX_RECORDS).expect("small"))),
            "a conversation that finds every place held by work is ignored"
        );
    }

    /// A call that comes after the `idle` or the `done` of its own turn is counted; the wait it
    /// makes stands until the next turn-level signal of its conversation or until its lease, and
    /// the lease ends it as the session's state.
    #[test]
    fn a_blocked_after_the_end_of_its_turn_stands_until_the_next_turn_signal_or_its_lease() {
        let rig = Rig::new();
        let _ = rig.apply(AT, 1, AgentSignalState::Working, None);
        let _ = rig.apply(AT + 1, 1, AgentSignalState::Idle, None);
        assert_eq!(rig.evidence(AT + 1), None);
        assert_eq!(
            rig.apply(AT + 2, 1, AgentSignalState::Blocked, Some(7)),
            [AgentSignalChange::Waiting],
            "a late blocked is counted"
        );
        assert_eq!(rig.evidence(AT + 119 * MINUTE), Some(Evidence::Blocked));
        assert_eq!(
            rig.evidence(AT + 121 * MINUTE),
            None,
            "its lease bounds it as the session's state"
        );
        assert_eq!(
            rig.apply(AT + 130 * MINUTE, 1, AgentSignalState::Working, None),
            [AgentSignalChange::Working],
            "the next turn-level signal of the conversation ends it"
        );
    }

    /// A change and the rows it makes are queued while the lock of the records is held, so the
    /// order of the rows is the order of the changes: the row of a wait comes before the row that
    /// ends its record and before the row of a person's local input. A change that has made its
    /// rows and stands before it queues them holds the lock, and every other change waits for it.
    /// Every wait of the case is bounded.
    #[test]
    fn a_change_and_its_rows_are_queued_under_one_lock_so_no_row_comes_before_an_earlier_one() {
        use std::time::Instant;

        /// Starts a wait that stands before it queues its rows, runs `then` on a thread of its own
        /// once the wait stands, lets the wait go, and returns the rows queued when both are done.
        fn run(then: impl FnOnce(&Agents) + Send + 'static) -> Vec<AgentSignalChange> {
            let notices = Arc::new(SessionNotices::default());
            let clock = ManualSharedClock::new();
            clock.advance(Duration::from_millis(AT));
            let agents = Arc::new(Agents::new(Arc::clone(&notices), Arc::new(clock)));
            let (mut arrived, release) = agents.before_queue.arm_blocking();
            let (done, finished) = std::sync::mpsc::channel();
            let first = {
                let agents = Arc::clone(&agents);
                let done = done.clone();
                std::thread::spawn(move || {
                    agents.change(|table, now, rows| {
                        table.apply(
                            now,
                            Signal {
                                process: &process(100),
                                product: None,
                                source: digest(1),
                                state: AgentSignalState::Blocked,
                                key: Some(digest(7)),
                                facts: Facts::default(),
                            },
                            rows,
                        );
                    });
                    let _ = done.send(());
                })
            };
            let began = Instant::now();
            loop {
                match arrived.try_recv() {
                    Ok(()) => break,
                    Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {
                        assert!(
                            began.elapsed() < Duration::from_secs(30),
                            "the wait never reached the queueing of its rows"
                        );
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                        panic!("the stop was dropped before the wait reached it")
                    }
                }
            }
            assert!(
                agents.table.try_lock().is_err(),
                "the records' lock is held while the rows of a change wait to be queued"
            );
            let second = {
                let agents = Arc::clone(&agents);
                std::thread::spawn(move || {
                    then(&agents);
                    let _ = done.send(());
                })
            };
            drop(release);
            for _ in 0..2 {
                finished
                    .recv_timeout(Duration::from_secs(30))
                    .expect("both changes end");
            }
            first.join().expect("the wait's thread ends");
            second.join().expect("the other change's thread ends");
            drained(&notices)
        }

        assert_eq!(
            run(|agents| {
                let _ = agents.sweep(Look::Empty);
            }),
            [AgentSignalChange::Waiting, AgentSignalChange::Ended],
            "the end of a record is queued after the row of its wait"
        );
        assert_eq!(
            run(Agents::local_input),
            [AgentSignalChange::Waiting, AgentSignalChange::Attended],
            "local input is queued after the row of its wait"
        );
    }

    /// Cases that run real processes: children of the test program only, started and ended by the
    /// case through its own handles. Nothing here signals a process it did not start.
    #[cfg(unix)]
    mod real_processes {
        use std::io::BufRead as _;
        use std::process::{Child, ChildStdin, Command, Stdio};
        use std::time::Instant;

        use kr_protocol::ids::SessionId;
        use kr_protocol::signal::AgentSignalSetParams;

        use super::*;

        /// What each process of a tree runs. With a depth above nought it starts the same program
        /// one level down and waits for it; at nought it prints its own process number and becomes
        /// `cat`, which holds until the case closes its input. So the process at the bottom is the
        /// one that prints, `depth` levels below the one the case started. The levels under the
        /// first run the program that `SH` names, `sh` where it is unset.
        const TREE: &str = r#"n=$1
if [ "$n" -le 0 ]; then echo $$; exec cat; fi
"${SH:-sh}" -c "$TREE" _ "$((n - 1))"; true"#;

        /// A tree of real processes: the top one is a child of the test program, and the one at
        /// the bottom, `depth` levels below it, is the process that would run a hook.
        struct Tree {
            top: Child,
            input: Option<ChildStdin>,
            hook: u32,
        }

        impl Tree {
            fn start(depth: u32) -> Self {
                Self::start_under(depth, None)
            }

            /// As [`Tree::start`], with the levels under the top one run by `shell` where it is
            /// given.
            ///
            /// A program that was copied a moment ago may be held open for writing by a process
            /// that another case of this test program forked at that instant, until that process
            /// runs its own program. The system then refuses to run the copy, as busy, and the
            /// shell that was to run it ends, which closes the tree's output with no line. That is
            /// the likely cause of a red that was seen, not a proven one. The copy is complete, so
            /// that one answer is met by starting the tree again a moment later. Any other start
            /// that gives no process number fails with what the tree did.
            fn start_under(depth: u32, shell: Option<&std::path::Path>) -> Self {
                let mut busy = 0;
                loop {
                    match Self::try_start(depth, shell) {
                        Ok(tree) => return tree,
                        Err(why) if why.contains("Text file busy") && busy < 50 => {
                            busy += 1;
                            std::thread::sleep(Duration::from_millis(100));
                        }
                        Err(why) => panic!("{why}"),
                    }
                }
            }

            /// Starts a tree once, and says why when the process at the bottom did not name itself.
            fn try_start(depth: u32, shell: Option<&std::path::Path>) -> Result<Self, String> {
                let errors = tempfile::NamedTempFile::new().expect("a file for the errors");
                let mut command = Command::new("sh");
                match shell {
                    Some(shell) => command.env("SH", shell),
                    None => command.env_remove("SH"),
                };
                let mut top = command
                    .arg("-c")
                    .arg(TREE)
                    .arg("_")
                    .arg(depth.to_string())
                    .env("TREE", TREE)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::from(errors.reopen().expect("the errors file opens")))
                    .spawn()
                    .expect("a shell starts");
                let input = top.stdin.take();
                let output = top.stdout.take().expect("the output is piped");
                let mut tree = Self {
                    top,
                    input,
                    hook: 0,
                };
                let (told, heard) = std::sync::mpsc::channel();
                std::thread::spawn(move || {
                    let mut line = String::new();
                    let _ = std::io::BufReader::new(output).read_line(&mut line);
                    let _ = told.send(line);
                });
                let heard = heard.recv_timeout(Duration::from_secs(30));
                if let Ok(line) = &heard
                    && let Ok(hook) = line.trim().parse()
                {
                    tree.hook = hook;
                    return Ok(tree);
                }
                let top = tree.how_the_top_process_stands();
                let written = std::fs::read_to_string(errors.path()).unwrap_or_default();
                Err(format!(
                    "the process at the bottom did not name itself: the tree's output gave \
                     {heard:?}; the top shell {top}; what the tree wrote as errors: {written:?}"
                ))
            }

            /// Says, for at most five seconds, whether the top process has ended and how.
            fn how_the_top_process_stands(&mut self) -> String {
                let began = Instant::now();
                loop {
                    match self.top.try_wait() {
                        Ok(Some(status)) => return format!("ended with {status}"),
                        Ok(None) if began.elapsed() < Duration::from_secs(5) => {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        Ok(None) => return "was still running".to_owned(),
                        Err(error) => return format!("could not be asked: {error}"),
                    }
                }
            }

            fn identity(pid: u32) -> ProcessStartIdentity {
                kr_ipc::identity::process_start_identity(pid).expect("the process is running")
            }

            /// The process the case started.
            fn program(&self) -> ProcessStartIdentity {
                Self::identity(self.top.id())
            }

            /// The process at the bottom.
            fn caller(&self) -> ProcessStartIdentity {
                Self::identity(self.hook)
            }

            /// Ends the tree through its own input, and waits, for at most 20 seconds, for the top
            /// process to be gone; past that it ends the top process through its own handle and
            /// waits for that, bounded again.
            fn end(&mut self) {
                drop(self.input.take());
                let began = Instant::now();
                let mut killed = false;
                while self
                    .top
                    .try_wait()
                    .expect("the top process is the case's own")
                    .is_none()
                {
                    let elapsed = began.elapsed();
                    if elapsed > Duration::from_secs(40) {
                        return;
                    }
                    if !killed && elapsed > Duration::from_secs(20) {
                        let _ = self.top.kill();
                        killed = true;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }

        impl Drop for Tree {
            fn drop(&mut self) {
                self.end();
            }
        }

        fn params(state: AgentSignalState, key: Option<u8>) -> AgentSignalSetParams {
            AgentSignalSetParams {
                session_id: SessionId::new(kr_protocol::scalars::Uuid::from_bytes([3; 16])),
                agent: SignalAgent::ClaudeCode,
                state,
                source: digest(1),
                key: Nullable(key.map(digest)),
            }
        }

        fn blocked_from(rig: &Rig, caller: &ProcessStartIdentity, look: Look<'_>) -> bool {
            rig.at(AT);
            rig.agents.signal(
                &Kernel,
                Arrival {
                    caller,
                    look,
                    product: None,
                    terminal: false,
                },
                &params(AgentSignalState::Blocked, Some(7)),
            )
        }

        #[test]
        fn only_a_caller_under_the_records_program_changes_it() {
            // The hook's process is the program's own child, a child of a shell that is the
            // program's child, or the child of a shell that is a child of the program's child.
            for depth in 1..=3 {
                let tree = Tree::start(depth);
                let rig = Rig::new();
                assert!(
                    blocked_from(&rig, &tree.caller(), Look::Program(&tree.program())),
                    "a hook {depth} levels under the program counts"
                );
                assert_eq!(rig.evidence(AT), Some(Evidence::Blocked), "depth {depth}");
                assert_eq!(rig.drain(), [AgentSignalChange::Waiting], "depth {depth}");
            }
        }

        #[test]
        fn a_deeper_or_outside_chain_changes_no_record_and_raises_nothing() {
            for depth in [4, 5] {
                let tree = Tree::start(depth);
                let rig = Rig::new();
                assert!(
                    !blocked_from(&rig, &tree.caller(), Look::Program(&tree.program())),
                    "a hook {depth} levels under the program does not count"
                );
                assert!(!rig.agents.holds_records(), "depth {depth}");
                assert_eq!(rig.evidence(AT), None, "depth {depth}");
                assert_eq!(rig.drain(), [], "no notice at depth {depth}");
            }
            // A process of another tree, with the same shape, is outside the program altogether.
            let inside = Tree::start(1);
            let outside = Tree::start(1);
            let rig = Rig::new();
            assert!(!blocked_from(
                &rig,
                &outside.caller(),
                Look::Program(&inside.program())
            ));
            // And with no foreground program to count under, nothing counts.
            assert!(!blocked_from(&rig, &inside.caller(), Look::Empty));
            assert!(!rig.agents.holds_records());
            assert_eq!(rig.drain(), []);
        }

        /// A shell that is its own program on this system, so that a copy of it runs as itself. On
        /// macOS the file `/bin/sh` starts another shell, and a copy of it would run as that shell;
        /// there `/bin/dash` or `/bin/bash` is the program. On other systems it is the file that
        /// `/bin/sh` resolves to.
        fn a_shell_that_is_its_own_program() -> std::path::PathBuf {
            if cfg!(target_os = "macos") {
                ["/bin/dash", "/bin/bash"]
                    .into_iter()
                    .map(std::path::PathBuf::from)
                    .find(|path| path.is_file())
                    .expect("a shell that is its own program")
            } else {
                std::fs::canonicalize("/bin/sh").expect("the file that /bin/sh names")
            }
        }

        #[test]
        fn a_helper_named_for_a_shell_in_a_private_folder_gains_no_link() {
            // The hook is three levels under the program, so it counts only through a shell link.
            // The control runs the system's own shell at each level; the helper is a copy of that
            // shell that is its own program, carrying the name `bash` in a folder of the case's own.
            let control = Tree::start_under(3, None);
            let control_link = Kernel
                .parent(&control.caller())
                .expect("the hook has a parent");
            assert!(
                Kernel.is_shell(&control_link),
                "the system's own shell is a shell"
            );
            let rig = Rig::new();
            assert!(
                blocked_from(&rig, &control.caller(), Look::Program(&control.program())),
                "a hook through the system's shells counts"
            );

            let folder = tempfile::tempdir().expect("a folder");
            let helper = folder.path().join("bash");
            std::fs::copy(a_shell_that_is_its_own_program(), &helper)
                .expect("a copy of a shell of the system");
            let tree = Tree::start_under(3, Some(&helper));
            let link = Kernel
                .parent(&tree.caller())
                .expect("the hook has a parent");
            assert!(
                !Kernel.is_shell(&link),
                "a file that only carries a shell's name is no shell"
            );
            let rig = Rig::new();
            assert!(
                !blocked_from(&rig, &tree.caller(), Look::Program(&tree.program())),
                "a hook through the helper does not count"
            );
            assert!(!rig.agents.holds_records());
            assert_eq!(rig.drain(), []);
        }

        #[test]
        fn the_end_of_the_agent_process_ends_the_record_and_its_wait() {
            let mut tree = Tree::start(1);
            let rig = Rig::new();
            let program = tree.program();
            assert!(blocked_from(&rig, &tree.caller(), Look::Program(&program)));
            assert_eq!(rig.evidence(AT), Some(Evidence::Blocked));
            let pid = tree.top.id();
            tree.end();
            assert!(
                kr_ipc::identity::process_start_identity(pid).is_err(),
                "the agent's process has ended"
            );
            // The shell holds the terminal again, which is what the look at the foreground finds.
            rig.at(AT + 1);
            assert!(
                rig.agents.sweep(Look::Empty),
                "the record ended with no new signal"
            );
            assert_eq!(rig.evidence(AT + 1), None);
            assert!(!rig.agents.holds_records());
            assert_eq!(
                rig.drain(),
                [AgentSignalChange::Waiting, AgentSignalChange::Ended]
            );
        }

        #[test]
        fn local_input_after_a_signal_that_counted_attends_the_wait_once() {
            let tree = Tree::start(1);
            let rig = Rig::new();
            let program = tree.program();
            // Input before any wait stands attends nothing.
            rig.at(AT);
            rig.agents.local_input();
            assert_eq!(rig.drain(), []);
            assert!(blocked_from(&rig, &tree.caller(), Look::Program(&program)));
            // Input after the wait began attends it, once, however often the person types.
            for step in 1..=3 {
                rig.at(AT + step);
                rig.agents.local_input();
            }
            assert_eq!(
                rig.drain(),
                [AgentSignalChange::Waiting, AgentSignalChange::Attended]
            );
            // The wait still stands: attending it does not clear it.
            assert_eq!(rig.evidence(AT + 3), Some(Evidence::Blocked));
        }
    }

    #[test]
    fn only_a_known_program_name_gives_a_product() {
        assert_eq!(product_of("claude"), Some(SignalAgent::ClaudeCode));
        assert_eq!(product_of("codex"), Some(SignalAgent::Codex));
        for other in ["", "node", "2.1.295", "Claude", "the deploy key rotates"] {
            assert_eq!(product_of(other), None, "{other:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_list_of_shells_names_the_files_of_its_absolute_lines_and_takes_a_bounded_number() {
        let folder = tempfile::tempdir().expect("a folder");
        let shell = folder.path().join("a-shell");
        std::fs::write(&shell, b"").expect("a file");
        let link = folder.path().join("a-link");
        std::os::unix::fs::symlink(&shell, &link).expect("a link");
        let resolved = std::fs::canonicalize(&shell).expect("the file resolves");

        // A comment, a blank line, a relative path and a path with no file name no shell; a link
        // names the file it leads to.
        let text = format!(
            "# shells\n\n  {}  \nrelative/shell\n{}\n/no/such/shell\n",
            link.display(),
            shell.display()
        );
        assert_eq!(shells_of(&text), [resolved.clone(), resolved]);

        let many = format!("{}\n", shell.display()).repeat(SHELLS_LIMIT + 36);
        assert_eq!(shells_of(&many).len(), SHELLS_LIMIT);
    }

    #[cfg(unix)]
    #[test]
    fn the_list_of_shells_is_read_up_to_its_limit_and_no_further() {
        let folder = tempfile::tempdir().expect("a folder");
        let long = folder.path().join("long");
        let limit = usize::try_from(SHELLS_FILE_LIMIT).expect("the limit fits");
        std::fs::write(&long, vec![b'/'; limit * 2]).expect("a file");
        assert_eq!(read_bounded(&long).map(|text| text.len()), Some(limit));
        assert_eq!(read_bounded(&folder.path().join("missing")), None);
    }
}
