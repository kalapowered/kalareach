//! Ceilings, and the one place they are intersected.
//!
//! Section 26's second paragraph is the whole of this file: "Authority, organisation restrictions,
//! grant ceilings and hard resource limits are **intersections**, not lower-priority defaults that
//! a CLI flag can override. More permissive values are rejected."
//!
//! So a configured ceiling never appears on the precedence ladder. It arrives here, is intersected
//! with what is already in force, and comes out as a [`Ceiling`] that says what was asked for,
//! what is in force, what narrowed it and whether the request was more permissive and therefore
//! refused. There is one intersection function per kind and no second implementation of any of
//! them: the rights intersection is [`crate::grants::decide`]'s, called rather than copied, and
//! this file only narrows what that returned.

use kr_protocol::admission::RevocationPolicy;
use kr_protocol::grant::Grant;
use kr_protocol::hostinfo::CeilingValue;
use kr_protocol::hostinfo::configuration::{
    ConfigurationCeilings, ConfiguredLimits, DESCRIPTION_CEILING_RANGE,
    DESCRIPTION_PROCESS_MEMORY_CEILING_BYTES, DESCRIPTION_RESERVE_FIXED_BYTES,
    DESCRIPTION_RESERVE_RANGE, EnrolmentBudgets, LIMITS_ATTACHMENTS_PER_HOST_KEY,
    LIMITS_CONTROL_FRAME_KEY, LIMITS_INPUT_FRAME_KEY, LIMITS_OUTSTANDING_MUTATIONS_KEY,
    LIMITS_SEND_QUEUE_KEY,
};
use kr_protocol::hostinfo::export::Sentence;
use kr_protocol::limits::{
    DEFAULT_MAX_SESSIONS_PER_ENVIRONMENT, MAX_CONCURRENT_ATTACHMENTS, MAX_CONTROL_FRAME_LEN,
    MAX_INPUT_FRAME_LEN, MAX_OUTSTANDING_MUTATIONS, MAX_SEND_QUEUE_BYTES,
};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{CanonicalSet, Nullable};
use kr_transport::scheduler::{MIN_INPUT_FRAME_LEN, MIN_SEND_QUEUE_BYTES};

use crate::grants::{AccessRequest, GrantRecord, HostPolicy, Permitted, Refusal, decide};

/// One ceiling after it has been intersected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ceiling<T> {
    /// What this host's configuration asked for, when it asked for anything.
    pub configured: Option<T>,
    /// What is in force.
    pub value: T,
    /// What narrowed the configured value, when something did.
    pub narrowed_by: Option<Sentence>,
    /// True when the configured value was more permissive than what is in force, and was therefore
    /// refused rather than applied.
    pub refused: bool,
}

/// The hard resource limits a configured ceiling is intersected with.
///
/// Facts about this machine rather than preferences, which is why they are passed in rather than
/// read from the document: a document that could raise them would be a document that raised a
/// limit by asking.
///
/// Section 2 makes 128 live or creating sessions the *default* admission, "configurable by the
/// local owner and constrained by available PTY/process/storage resources". So 128 is the product
/// default at the bottom of the ladder, and the hard limit is what those resources actually allow.
/// This host does not turn that headroom into a session number, so it says so rather than inventing
/// one: with nothing established, an owner's configured number is what applies, and `kr doctor`
/// reports that no resource limit narrowed it. What it does measure is whether one more session can
/// be carried at all: each create is refused before anything starts when the state directory's
/// filesystem, the terminals or the account's processes are short (`service::resources`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HardLimits {
    /// The most sessions this machine's own resources allow, where this host has established it.
    pub sessions_per_environment: Option<u64>,
    /// The physical memory this machine has, where this host reads it. The reserve the description
    /// process keeps free is held to a floor that depends on it.
    pub physical_memory_bytes: Option<u64>,
}

/// Intersects the configured session number with the hard resource limit.
///
/// The configured number applies when this host has established no resource limit, and is narrowed
/// and reported as refused when it exceeds one that has been established. Asking for more never
/// raises anything.
#[must_use]
pub fn session_limit(ceilings: &ConfigurationCeilings, limits: HardLimits) -> Ceiling<u64> {
    let configured = ceilings.session_limit.0;
    let asked = configured.unwrap_or(DEFAULT_MAX_SESSIONS_PER_ENVIRONMENT as u64);
    match limits.sessions_per_environment {
        Some(hard) if asked > hard => Ceiling {
            configured,
            value: hard,
            narrowed_by: Some(
                Sentence::new()
                    .stated("this machine's resources allow ")
                    .number(hard)
                    .stated(" live or creating sessions"),
            ),
            refused: true,
        },
        _ => Ceiling {
            configured,
            value: asked,
            narrowed_by: None,
            refused: false,
        },
    }
}

/// Intersects the configured enrolment budgets with what section 11 permits without an explicit
/// setting.
///
/// The payload budget is the one a document can ask to raise, and section 11 answers that a larger
/// full mirror "requires an explicit setting". Without that setting the default stands and the
/// request is refused.
#[must_use]
pub fn enrolment(ceilings: &ConfigurationCeilings) -> Ceiling<EnrolmentBudgets> {
    let default = EnrolmentBudgets::default();
    let Some(written) = ceilings.enrolment.0 else {
        return Ceiling {
            configured: None,
            value: default,
            narrowed_by: None,
            refused: false,
        };
    };
    // The budgets the document names, with the schema's own numbers for the rest. Which of them
    // the document named is kept separately, because that is what the report's source field is
    // about and a resolved set of eleven numbers can no longer say it.
    let configured = written.resolve();
    if configured.cached_payload_bytes > default.cached_payload_bytes
        && !configured.full_offline_mirror
    {
        return Ceiling {
            configured: Some(configured),
            value: default,
            narrowed_by: Some(Sentence::new().stated(
                "a payload budget above the default is a full mirror and needs \
                 full_offline_mirror set explicitly",
            )),
            refused: true,
        };
    }
    Ceiling {
        configured: Some(configured),
        value: configured,
        narrowed_by: None,
        refused: false,
    }
}

/// The owner's two description budgets after they have been intersected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DescriptionCeilings {
    /// The most memory the description process may use, in bytes.
    pub process_memory: Ceiling<u64>,
    /// The memory kept free while descriptions run, in bytes.
    pub reserve: Ceiling<u64>,
}

/// Intersects the owner's description budgets with what section 22 fixes and this machine allows.
///
/// A ceiling applies when it is above 0 and no more than the 4 GiB section 22 fixes. A reserve
/// applies when it is no less than the floor in force, which is the larger of 1 GiB and a fifth of
/// this machine's memory: the owner's reserve only ever raises the floor, so a lower one is a more
/// permissive value and is refused with the floor in force, and is never shown as the reserve in
/// force. Where this host does not know its memory, the floor it can state is the fixed 1 GiB.
#[must_use]
pub fn description_budgets(
    ceilings: &ConfigurationCeilings,
    limits: HardLimits,
) -> DescriptionCeilings {
    intersect_description_budgets(ceilings.description_budgets.unwrap_or_default(), limits)
}

/// [`description_budgets`] for the budgets a document chose, as the daemon holds them between
/// readings.
#[must_use]
pub fn intersect_description_budgets(
    configured: kr_protocol::hostinfo::configuration::DescriptionBudgets,
    limits: HardLimits,
) -> DescriptionCeilings {
    let default_ceiling = DESCRIPTION_PROCESS_MEMORY_CEILING_BYTES;
    let asked = configured.process_memory_bytes.0;
    let process_memory = match asked {
        Some(asked) if asked == 0 || asked > default_ceiling => Ceiling {
            configured: Some(asked),
            value: default_ceiling,
            narrowed_by: Some(Sentence::new().stated(DESCRIPTION_CEILING_RANGE)),
            refused: true,
        },
        Some(asked) => Ceiling {
            configured: Some(asked),
            value: asked,
            narrowed_by: None,
            refused: false,
        },
        None => Ceiling {
            configured: None,
            value: default_ceiling,
            narrowed_by: None,
            refused: false,
        },
    };

    let floor =
        kr_describe::resource::reserve_floor_bytes(limits.physical_memory_bytes.unwrap_or(0));
    let asked = configured.reserve_bytes.0;
    let reserve = match asked {
        Some(asked) if asked < DESCRIPTION_RESERVE_FIXED_BYTES => Ceiling {
            configured: Some(asked),
            value: floor,
            narrowed_by: Some(Sentence::new().stated(DESCRIPTION_RESERVE_RANGE)),
            refused: true,
        },
        Some(asked) if asked < floor => Ceiling {
            configured: Some(asked),
            value: floor,
            narrowed_by: Some(
                Sentence::new()
                    .stated("the description reserve is less than the ")
                    .number(floor)
                    .stated(
                        " bytes this machine keeps free, which is the larger of 1 GiB and a fifth \
                         of its memory",
                    ),
            ),
            refused: true,
        },
        Some(asked) => Ceiling {
            configured: Some(asked),
            value: asked,
            narrowed_by: None,
            refused: false,
        },
        None => Ceiling {
            configured: None,
            value: floor,
            narrowed_by: None,
            refused: false,
        },
    };
    DescriptionCeilings {
        process_memory,
        reserve,
    }
}

/// Whether this host counts attachments across all its sessions. It does not yet, so
/// `limits.attachments_per_host` is refused whatever its value: a number nothing enforces is no
/// limit.
pub const HOST_WIDE_COUNT_BUILT: bool = false;

/// The least control frame this host accepts as a setting: twice the largest single payload a
/// local client sends (65,536 bytes), so that a sealed recovery bundle written in one request and
/// a request that carries a full input write both fit with their envelopes.
pub const CONTROL_FRAME_FLOOR_BYTES: u64 = 262_144;

/// The least input frame this host accepts as a setting: room for a frame's envelope and a few
/// keystrokes.
pub const INPUT_FRAME_FLOOR_BYTES: u64 = MIN_INPUT_FRAME_LEN as u64;

/// The least send queue this host accepts as a setting: one attachment frame and the control
/// reserve.
pub const SEND_QUEUE_FLOOR_BYTES: u64 = MIN_SEND_QUEUE_BYTES as u64;

/// The owner's five limits after each has been checked against its range.
///
/// A value in its range is as written. A value outside it is refused with the sentence that names
/// the range, and this check's number for it is the compiled maximum, the value the host used
/// before the limit existed. What is in force is decided after it ([`enforced_limits`]), which keeps
/// the number last accepted for a limit that is refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LimitCeilings {
    /// The largest control frame this host reads, in bytes.
    pub control_frame_bytes: Ceiling<u64>,
    /// The largest input frame this host reads, in bytes.
    pub input_frame_bytes: Ceiling<u64>,
    /// The most changes one actor can have in flight in one session.
    pub outstanding_mutations: Ceiling<u64>,
    /// The most attachments this host carries across all its sessions.
    pub attachments_per_host: Ceiling<u64>,
    /// The most this host holds queued for one connection, in bytes.
    pub send_queue_bytes: Ceiling<u64>,
}

impl LimitCeilings {
    /// The five limits with their report keys, in the order the report lists them.
    #[must_use]
    pub fn keyed(&self) -> [(&'static str, &Ceiling<u64>); 5] {
        [
            (LIMITS_CONTROL_FRAME_KEY, &self.control_frame_bytes),
            (LIMITS_INPUT_FRAME_KEY, &self.input_frame_bytes),
            (
                LIMITS_OUTSTANDING_MUTATIONS_KEY,
                &self.outstanding_mutations,
            ),
            (LIMITS_ATTACHMENTS_PER_HOST_KEY, &self.attachments_per_host),
            (LIMITS_SEND_QUEUE_KEY, &self.send_queue_bytes),
        ]
    }
}

/// Checks the owner's limits against their ranges.
///
/// `host_wide_count_built` says whether this host counts attachments across all its sessions;
/// while it does not, `limits.attachments_per_host` is refused whatever its value.
#[must_use]
pub fn limits(ceilings: &ConfigurationCeilings, host_wide_count_built: bool) -> LimitCeilings {
    let asked = ceilings.limits.unwrap_or_default();
    LimitCeilings {
        control_frame_bytes: ranged(
            asked.control_frame_bytes.0,
            MAX_CONTROL_FRAME_LEN as u64,
            |value| {
                if value < CONTROL_FRAME_FLOOR_BYTES {
                    Some(
                        bytes_sentence(LIMITS_CONTROL_FRAME_KEY, value)
                            .stated("; the lowest this host accepts is ")
                            .number(CONTROL_FRAME_FLOOR_BYTES)
                            .stated(", so that a sealed recovery bundle and a request with ")
                            .number(MAX_INPUT_FRAME_LEN as u64)
                            .stated(" bytes of input still fit"),
                    )
                } else {
                    above_the_maximum(LIMITS_CONTROL_FRAME_KEY, value, MAX_CONTROL_FRAME_LEN)
                }
            },
        ),
        input_frame_bytes: ranged(
            asked.input_frame_bytes.0,
            MAX_INPUT_FRAME_LEN as u64,
            |value| {
                if value < INPUT_FRAME_FLOOR_BYTES {
                    Some(
                        bytes_sentence(LIMITS_INPUT_FRAME_KEY, value)
                            .stated("; the lowest this host accepts is ")
                            .number(INPUT_FRAME_FLOOR_BYTES)
                            .stated(", which holds a frame's envelope and a few keystrokes"),
                    )
                } else {
                    above_the_maximum(LIMITS_INPUT_FRAME_KEY, value, MAX_INPUT_FRAME_LEN)
                }
            },
        ),
        outstanding_mutations: ranged(
            asked.outstanding_mutations.0,
            MAX_OUTSTANDING_MUTATIONS as u64,
            |value| {
                (!(1..=MAX_OUTSTANDING_MUTATIONS as u64).contains(&value)).then(|| {
                    Sentence::new()
                        .stated(LIMITS_OUTSTANDING_MUTATIONS_KEY)
                        .stated(" is ")
                        .number(value)
                        .stated("; it must be from 1 to ")
                        .number(MAX_OUTSTANDING_MUTATIONS as u64)
                        .stated(", so that a client can always send one change")
                })
            },
        ),
        attachments_per_host: ranged(
            asked.attachments_per_host.0,
            MAX_CONCURRENT_ATTACHMENTS as u64,
            |value| {
                if !host_wide_count_built {
                    Some(Sentence::new().stated(
                        "limits.attachments_per_host cannot be set yet: this release limits \
                         attachments for each session, not for the whole host",
                    ))
                } else {
                    (!(1..=MAX_CONCURRENT_ATTACHMENTS as u64).contains(&value)).then(|| {
                        Sentence::new()
                            .stated(LIMITS_ATTACHMENTS_PER_HOST_KEY)
                            .stated(" is ")
                            .number(value)
                            .stated("; it must be from 1 to ")
                            .number(MAX_CONCURRENT_ATTACHMENTS as u64)
                    })
                }
            },
        ),
        send_queue_bytes: ranged(
            asked.send_queue_bytes.0,
            MAX_SEND_QUEUE_BYTES as u64,
            |value| {
                if value < SEND_QUEUE_FLOOR_BYTES {
                    Some(
                        bytes_sentence(LIMITS_SEND_QUEUE_KEY, value)
                            .stated("; the lowest this host accepts is ")
                            .number(SEND_QUEUE_FLOOR_BYTES)
                            .stated(", the room one attachment frame and the control reserve need"),
                    )
                } else {
                    above_the_maximum(LIMITS_SEND_QUEUE_KEY, value, MAX_SEND_QUEUE_BYTES)
                }
            },
        ),
    }
}

/// How many of this host's running sessions cannot say what limits their worker holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LimitWorkers {
    /// Workers started under an earlier release, which cannot be told a limit at all and keep that
    /// release's maximum at their own endpoint until they end.
    pub unsupported: u64,
    /// Workers that have not yet confirmed the value in force.
    pub unconfirmed: u64,
    /// Running sessions that an earlier run of this daemon started and that are still open, or
    /// every one that was open when this run started when the registry could not be read. A
    /// worker keeps its endpoint across a restart of the daemon, and a restart need not end the
    /// connections it holds, so a connection one of them accepted under a lower number may still
    /// be open, whatever number this run started at.
    pub earlier_run: u64,
    /// True when the registry could not be read, so `unsupported` and `unconfirmed` say nothing: a
    /// count that could not be taken is not zero. `earlier_run` is then the whole set of sessions
    /// found at the start, and it still decides the words about connections that are already open.
    pub unread: bool,
}

impl LimitWorkers {
    /// The state of a count that could not be taken.
    #[must_use]
    pub fn unread() -> Self {
        Self {
            unread: true,
            ..Self::default()
        }
    }
}

/// The limits a report describes: the numbers this host holds in place of the ones a document
/// asked for, and the words of each row.
///
/// What is in force is `enforced`'s number for every limit, which is the document's where this
/// reading decided it and the number this host last accepted where it did not (a limit the
/// reading refused keeps the number last accepted). A refusal stays on its row with its words.
/// The words after it say what the owner cannot see from the number: running sessions that hold an
/// earlier maximum or have not confirmed this one, the number this host is still enforcing, and
/// what connections that are already open keep.
#[must_use]
pub fn enforced_limits(
    mut intersected: LimitCeilings,
    enforced: crate::config::EnforcedLimits,
    workers: LimitWorkers,
) -> LimitCeilings {
    let held = enforced.value;
    let narrowed = enforced.narrowed;
    let rows = [
        (
            &mut intersected.control_frame_bytes,
            held.control_frame_bytes,
            MAX_CONTROL_FRAME_LEN as u64,
            Some((Words::Frame, narrowed.control_frame_bytes)),
        ),
        (
            &mut intersected.input_frame_bytes,
            held.input_frame_bytes,
            MAX_INPUT_FRAME_LEN as u64,
            Some((Words::Input, narrowed.input_frame_bytes)),
        ),
        (
            &mut intersected.outstanding_mutations,
            held.outstanding_mutations,
            MAX_OUTSTANDING_MUTATIONS as u64,
            Some((Words::Mutations, narrowed.outstanding_mutations)),
        ),
        (
            &mut intersected.attachments_per_host,
            held.attachments_per_host,
            MAX_CONCURRENT_ATTACHMENTS as u64,
            None,
        ),
        (
            &mut intersected.send_queue_bytes,
            held.send_queue_bytes,
            MAX_SEND_QUEUE_BYTES as u64,
            Some((Words::Queue, narrowed.send_queue_bytes)),
        ),
    ];
    for (limit, value, maximum, words) in rows {
        limit.value = value;
        let refused = limit.refused;
        let after = words.and_then(|(words, narrowed)| {
            row_words(
                words,
                &Standing {
                    value,
                    maximum,
                    decided: enforced.from_document && !refused,
                    narrowed,
                },
                workers,
            )
        });
        limit.narrowed_by = match (limit.narrowed_by.take(), after) {
            (Some(refusal), Some(after)) => Some(refusal.stated("; ").sentence(&after)),
            (refusal, after) => refusal.or(after),
        };
    }
    intersected
}

/// The four rows that carry words beyond a refusal.
#[derive(Clone, Copy)]
enum Words {
    Frame,
    Input,
    Mutations,
    Queue,
}

/// What a row's words depend on besides the running sessions: its number in force and compiled
/// maximum, whether this reading decided it, and whether a lower number has been in force since the
/// daemon started.
struct Standing {
    value: u64,
    maximum: u64,
    decided: bool,
    narrowed: bool,
}

/// The words of one row, composed in one order: the running sessions that hold an earlier maximum,
/// those that have not confirmed this value (one sentence in place of both counts when they could
/// not be taken), the number this host is still enforcing, and what connections that are already
/// open keep. The row has words when its value is below the compiled maximum, when a running
/// session is owed one of them, when a lower number has been in force since the daemon started, or
/// when a session that an earlier run started is still open and so may hold a connection that was
/// accepted under a lower one.
fn row_words(words: Words, standing: &Standing, workers: LimitWorkers) -> Option<Sentence> {
    let Standing {
        value,
        maximum,
        decided,
        narrowed,
    } = *standing;
    let mut parts = Vec::new();
    if workers.unread {
        parts.push(count_unread());
    } else {
        if workers.unsupported > 0 {
            parts.push(earlier_release(
                workers.unsupported,
                matches!(words, Words::Frame),
            ));
        }
        if workers.unconfirmed > 0 {
            parts.push(not_confirmed(workers.unconfirmed));
        }
    }
    if value != maximum && !decided {
        parts.push(still_enforcing());
    }
    if narrowed || workers.earlier_run > 0 {
        parts.push(open_connections(words));
    }
    parts
        .into_iter()
        .reduce(|joined, part| joined.stated("; ").sentence(&part))
}

/// What a row says of running sessions started under an earlier release.
fn earlier_release(count: u64, frame: bool) -> Sentence {
    let line = if count == 1 {
        Sentence::new().number(count).stated(
            " running session started under an earlier release keeps that release's \
                 maximum at its own endpoint until it ends",
        )
    } else {
        Sentence::new().number(count).stated(
            " running sessions started under an earlier release keep that release's \
                 maximum at their own endpoint until they end",
        )
    };
    if !frame {
        return line;
    }
    line.stated(", and a paired device whose connection takes frames of less than ")
        .number(MAX_CONTROL_FRAME_LEN as u64)
        .stated(if count == 1 {
            " bytes cannot open it"
        } else {
            " bytes cannot open them"
        })
}

/// What a row says when the running sessions could not be counted: neither count is told, and a
/// person can read the report again.
fn count_unread() -> Sentence {
    Sentence::new().stated(
        "the number of running sessions that hold an earlier maximum or have not yet confirmed \
         this value could not be read, so any running session may still hold an earlier one; run \
         `kr doctor` again",
    )
}

/// What a row says of running sessions that have not confirmed its value.
fn not_confirmed(count: u64) -> Sentence {
    if count == 1 {
        Sentence::new().number(count).stated(
            " running session has not yet confirmed this value, so its endpoint may still hold \
             an earlier one",
        )
    } else {
        Sentence::new().number(count).stated(
            " running sessions have not yet confirmed this value, so their endpoints may still \
             hold an earlier one",
        )
    }
}

/// What a row says of the connections that are already open.
fn open_connections(words: Words) -> Sentence {
    Sentence::new().stated(match words {
        Words::Mutations => {
            "a running session applies a lower value to each change it begins to admit after it \
             confirms the value; one change already in admission can complete under the earlier \
             value; a client or a paired device that is already connected holds itself to the \
             value it was told, so a higher value reaches it up to that value at once and beyond \
             it only when it reconnects"
        }
        Words::Frame | Words::Input | Words::Queue => {
            "connections already open keep the frame size, input size and send queue they \
             negotiated until they reconnect"
        }
    })
}

/// The refusal of an edit that changes a limit to a value outside its range, or `None` when no
/// limit the edit changes is outside it. A limit the document already held and the edit leaves as
/// it is stays, so that an owner can still change another setting.
#[must_use]
pub fn refused_limit(
    before: Option<ConfiguredLimits>,
    ceilings: &ConfigurationCeilings,
    host_wide_count_built: bool,
) -> Option<Sentence> {
    let before = before.unwrap_or_default();
    let after = ceilings.limits.unwrap_or_default();
    let changed = [
        before.control_frame_bytes != after.control_frame_bytes,
        before.input_frame_bytes != after.input_frame_bytes,
        before.outstanding_mutations != after.outstanding_mutations,
        before.attachments_per_host != after.attachments_per_host,
        before.send_queue_bytes != after.send_queue_bytes,
    ];
    limits(ceilings, host_wide_count_built)
        .keyed()
        .into_iter()
        .zip(changed)
        .find_map(|((_, limit), changed)| {
            if changed && limit.refused {
                limit.narrowed_by.clone()
            } else {
                None
            }
        })
}

/// One limit's value as this check has it: the owner's where `refusal` accepts it, the compiled
/// maximum where there is none or it is refused. The number in force is [`enforced_limits`]'s.
fn ranged(
    asked: Option<u64>,
    maximum: u64,
    refusal: impl FnOnce(u64) -> Option<Sentence>,
) -> Ceiling<u64> {
    let refusal = asked.and_then(refusal);
    Ceiling {
        configured: asked,
        value: match (asked, &refusal) {
            (Some(asked), None) => asked,
            _ => maximum,
        },
        narrowed_by: refusal.clone(),
        refused: refusal.is_some(),
    }
}

/// The start of a sentence about a byte limit: its key and the value the owner wrote.
fn bytes_sentence(key: &'static str, value: u64) -> Sentence {
    Sentence::new()
        .stated(key)
        .stated(" is ")
        .number(value)
        .stated(" bytes")
}

/// The refusal of a byte limit written above what the protocol carries.
fn above_the_maximum(key: &'static str, value: u64, maximum: usize) -> Option<Sentence> {
    (value > maximum as u64).then(|| {
        bytes_sentence(key, value)
            .stated("; the most the protocol carries is ")
            .number(maximum as u64)
            .stated(", and this setting only narrows")
    })
}

/// Replaces what a ceiling *would be* with the number admission is enforcing.
///
/// The intersection above answers what this document asks for once this machine's limits have
/// narrowed it. That is the right number on an ordinary host and the wrong one where the document
/// never reached admission: an unusable file, or a registry write that failed. Then the number in
/// force is the one this host was already enforcing, and the report says so rather than printing
/// what the document would have asked for.
#[must_use]
pub fn enforced(intersected: Ceiling<u64>, sessions: crate::config::Enforced) -> Ceiling<u64> {
    if sessions.from_document {
        return intersected;
    }
    Ceiling {
        configured: intersected.configured,
        value: sessions.value,
        // Only where there is something to explain. A host that enforces the product default
        // because nothing ever restricted it is the ordinary first run, not a retained number.
        narrowed_by: (sessions.value != DEFAULT_MAX_SESSIONS_PER_ENVIRONMENT as u64)
            .then(still_enforcing),
        refused: false,
    }
}

/// What a report says of a number this host last accepted and still enforces, because the reading
/// it describes did not decide it.
fn still_enforcing() -> Sentence {
    Sentence::new().stated(
        "this host is still enforcing the number it last accepted, because this document did not \
         decide it",
    )
}

/// Marks the description budgets the owner chose and this host still enforces, where the reading a
/// report describes did not decide them, as [`enforced`] does for the session number. `intersected`
/// is the intersection of the budgets this host last accepted.
#[must_use]
pub fn enforced_description_budgets(
    mut intersected: DescriptionCeilings,
    from_document: bool,
) -> DescriptionCeilings {
    if !from_document {
        for budget in [&mut intersected.process_memory, &mut intersected.reserve] {
            if budget.configured.is_some() && budget.narrowed_by.is_none() {
                budget.narrowed_by = Some(still_enforcing());
            }
        }
    }
    intersected
}

/// Replaces the enrolment budgets a document asks for with the budgets in force, where this
/// reading did not decide them, as [`enforced`] does for the session number.
#[must_use]
pub fn enforced_budgets(
    intersected: Ceiling<EnrolmentBudgets>,
    budgets: crate::config::EnforcedBudgets,
) -> Ceiling<EnrolmentBudgets> {
    if budgets.from_document {
        return intersected;
    }
    Ceiling {
        configured: intersected.configured,
        value: budgets.value,
        narrowed_by: (budgets.value != EnrolmentBudgets::default()).then(|| {
            Sentence::new().stated(
                "this host is still enforcing the budgets it last accepted, because this document \
                 did not decide them",
            )
        }),
        refused: false,
    }
}

/// Returns the disable policy a document asks for: the one it names, or warning only.
///
/// Nothing narrows it and nothing refuses it: it is the administrator's own setting for what a
/// live binding on a revoked release does, not a limit on anything a device may ask for.
#[must_use]
pub fn disable_policy(ceilings: &ConfigurationCeilings) -> Ceiling<RevocationPolicy> {
    Ceiling {
        configured: ceilings.disable_policy,
        value: ceilings
            .disable_policy
            .unwrap_or(RevocationPolicy::WarnOnly),
        narrowed_by: None,
        refused: false,
    }
}

/// Replaces the policy a document asks for with the policy in force, where this reading did not
/// decide it, as [`enforced_budgets`] does for the enrolment budgets. A policy that is `None` is
/// one this host holds and could not read.
#[must_use]
pub fn enforced_disable_policy(
    intersected: Ceiling<RevocationPolicy>,
    policy: crate::config::EnforcedDisablePolicy,
) -> Ceiling<Option<RevocationPolicy>> {
    if policy.from_document {
        return Ceiling {
            configured: intersected.configured.map(Some),
            value: Some(intersected.value),
            narrowed_by: None,
            refused: false,
        };
    }
    Ceiling {
        configured: intersected.configured.map(Some),
        value: policy.value,
        narrowed_by: match policy.value {
            None => Some(Sentence::new().stated(
                "this host could not read the policy it holds, so the policy in force is not \
                 known",
            )),
            Some(RevocationPolicy::WarnOnly) => None,
            Some(_) => Some(Sentence::new().stated(
                "this host is still enforcing the policy it last accepted, because this document \
                 did not decide it",
            )),
        },
        refused: false,
    }
}

/// Returns the configured grant-rights ceiling, when the document sets one.
///
/// A right this build does not know is dropped rather than refused. Validation has already
/// rejected the document that names one, so reaching this with an unknown right means the document
/// was written by a build that knows more rights than this one, and a ceiling that silently
/// widened because a name was unfamiliar would be the opposite of a ceiling.
#[must_use]
pub fn configured_rights(ceilings: &ConfigurationCeilings) -> Option<CanonicalSet<ActionRight>> {
    ceilings.grant_rights.as_ref().map(|rights| {
        rights
            .iter()
            .filter_map(|right| ActionRight::from_wire(right))
            .collect()
    })
}

/// `grant` as every decision sees it under `ceiling`: carrying only the rights the ceiling names.
///
/// This is the one place a ceiling narrows a grant. A question about what a device can do under the
/// ceiling in force asks it of this grant, so it cannot answer otherwise than a request would.
#[must_use]
pub fn narrowed_by(grant: &Grant, ceiling: &CanonicalSet<ActionRight>) -> Grant {
    Grant {
        actions: grant
            .actions
            .iter()
            .copied()
            .filter(|right| ceiling.contains(right))
            .collect(),
        ..grant.clone()
    }
}

/// Decides one request against a grant, this host's policy and the rights ceiling in force.
///
/// The grant and the policy are intersected by [`crate::grants::decide`], which is the one
/// implementation of that arithmetic. What this adds is the third intersection section 26 asks
/// for: the rights this host's own configuration allows, `ceiling`, which is `None` where the
/// configuration sets no ceiling. It only ever removes rights. A ceiling that named a right the
/// grant and the policy did not already allow adds nothing, and [`Decided::refused_rights`] names
/// each one.
///
/// This is the decision a paired device's every request is taken through, so there is no second
/// copy of the arithmetic anywhere a request passes.
///
/// # Errors
///
/// Returns [`CeilingRefusal::RemovedByConfiguration`] naming the right when the method needs a
/// right the grant and the policy allow and the ceiling removed, and
/// [`CeilingRefusal::Refused`] with whatever [`crate::grants::decide`] refused with otherwise. A
/// ceiling narrows a request; it never turns a refusal into a permission.
pub fn decide_with_ceiling(
    ceiling: Option<&CanonicalSet<ActionRight>>,
    grant: &Grant,
    record: &GrantRecord,
    policy: &mut HostPolicy,
    request: AccessRequest,
) -> Result<Decided, CeilingRefusal> {
    let Some(ceiling) = ceiling else {
        let permitted =
            decide(grant, record, policy, request.clone()).map_err(CeilingRefusal::Refused)?;
        let lapses_at_ms = lapses_at_ms(grant, &permitted);
        return Ok(Decided {
            permitted,
            removed: CanonicalSet::new(),
            refused_rights: CanonicalSet::new(),
            decided_at_ms: policy.settled_now(request.now_ms),
            lapses_at_ms,
        });
    };
    // The ceiling is applied to the grant *before* the decision, never to its result. A method
    // whose required right this host's configuration has removed has to be refused, and a decision
    // taken against the unnarrowed grant would already have permitted it: emptying the answer
    // afterwards would leave a caller holding a permission that was granted and then quietly
    // hollowed out.
    let narrowed = narrowed_by(grant, ceiling);
    // The decision first, so every rule it applies refuses in its own order and the ceiling only
    // decides what the rules left to it.
    let decided = decide(&narrowed, record, policy, request.clone());
    // What the grant and the policy allow without the ceiling, which is what the ceiling is
    // measured against: an organisation lease that narrows a role has narrowed it already.
    let now_ms = policy.settled_now(request.now_ms);
    let policy_rights = policy
        .intersect(grant, &request, now_ms)
        .map_or_else(|_| CanonicalSet::new(), |intersection| intersection.rights);
    let permitted = match decided {
        Ok(permitted) => permitted,
        Err(Refusal::MissingRight { right })
            if policy_rights.contains(&right) && !ceiling.contains(&right) =>
        {
            return Err(CeilingRefusal::RemovedByConfiguration { right });
        }
        Err(refusal) => return Err(CeilingRefusal::Refused(refusal)),
    };
    let removed: CanonicalSet<ActionRight> = policy_rights
        .iter()
        .copied()
        .filter(|right| !ceiling.contains(right))
        .collect();
    // What the ceiling named and the grant does not carry under policy. Reported, never granted:
    // a ceiling is a maximum, and naming a right the grant and policy never had adds nothing.
    let refused_rights: CanonicalSet<ActionRight> = ceiling
        .iter()
        .copied()
        .filter(|right| !policy_rights.contains(right))
        .collect();
    let lapses_at_ms = lapses_at_ms(grant, &permitted);
    Ok(Decided {
        permitted,
        removed,
        refused_rights,
        decided_at_ms: now_ms,
        lapses_at_ms,
    })
}

/// The first UTC moment a permitted request stops being permitted by the passage of time alone.
///
/// Three bounds can end a paired device's authority on a clock: the grant's own expiry; for a
/// caller that is not at this machine under a personal grant, the bounded offline validity an
/// owner chose, which holds up to the last moment inside it; and the signed expiry of the
/// membership lease the decision was taken under. The last two are the snapshots the decision
/// loaded ([`Permitted::lease`] and [`Permitted::offline`]), whose continuous deadlines it carries
/// beside them. Everything else that ends a decision is an event, and moves
/// [`crate::service::Controller`]'s authority epoch.
fn lapses_at_ms(grant: &Grant, permitted: &Permitted) -> Option<u64> {
    let expiry = match grant.expiry {
        kr_protocol::grant::GrantExpiry::Never => None,
        kr_protocol::grant::GrantExpiry::At { expires_at_ms } => Some(expires_at_ms.get()),
    };
    [
        expiry,
        permitted
            .offline
            .as_ref()
            .and_then(crate::grants::policy::HeldBound::utc_deadline_ms),
        permitted
            .lease
            .as_ref()
            .and_then(crate::grants::policy::HeldBound::utc_deadline_ms),
    ]
    .into_iter()
    .flatten()
    .min()
}

/// Why a request was refused once every intersection had been applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CeilingRefusal {
    /// The grant and this host's policy refused it, whatever the configuration says.
    Refused(Refusal),
    /// The grant and the policy allow `right`, the method needs it, and this host's configuration
    /// removed it.
    RemovedByConfiguration {
        /// The right the configuration removed.
        right: ActionRight,
    },
}

impl CeilingRefusal {
    /// The sentence a caller is told.
    ///
    /// A right the configuration removed is named, with the reason, rather than reported as one
    /// the grant does not carry: the grant does carry it, and a device holder told otherwise
    /// would go looking for the wrong fix.
    #[must_use]
    pub fn detail(&self) -> String {
        match self {
            Self::Refused(refusal) => refusal.detail(),
            Self::RemovedByConfiguration { right } => format!(
                "this host's configuration removes {} from every grant on this host, although \
                 this grant carries it",
                right.as_str()
            ),
        }
    }

    /// The protocol error a refusal becomes: the grant and policy's own refusal as that refusal
    /// reports itself ([`Refusal::to_protocol_error`]), and `PERMISSION_DENIED` for a right the
    /// configuration removed.
    #[must_use]
    pub fn to_protocol_error(&self) -> kr_protocol::error::ProtocolError {
        match self {
            Self::Refused(refusal) => refusal.to_protocol_error(),
            Self::RemovedByConfiguration { .. } => kr_protocol::error::ProtocolError::new(
                kr_protocol::error::ErrorCode::PermissionDenied,
                self.detail(),
            ),
        }
    }
}

/// The rights a ceiling in force removes from every grant on this host, in the vocabulary's order.
#[must_use]
pub fn removed_by(ceiling: &CanonicalSet<ActionRight>) -> Vec<ActionRight> {
    ActionRight::ALL
        .iter()
        .copied()
        .filter(|right| !ceiling.contains(right))
        .collect()
}

/// What one request came out as once every intersection had been applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decided {
    /// The decision, with the configured ceiling already applied to its rights.
    pub permitted: Permitted,
    /// The rights the grant and the policy allowed and this host's configuration removed.
    pub removed: CanonicalSet<ActionRight>,
    /// The rights the configuration's ceiling named that the grant and the policy did not carry.
    pub refused_rights: CanonicalSet<ActionRight>,
    /// The UTC reading the decision was taken at: the later of the request's reading and this
    /// host's floor.
    pub decided_at_ms: u64,
    /// The first UTC moment this decision stops holding by the passage of time alone, when
    /// anything bounds it that way.
    pub lapses_at_ms: Option<u64>,
}

/// Renders one ceiling for the effective-value report.
pub fn report<T>(
    key: &str,
    ceiling: &Ceiling<T>,
    source: kr_protocol::hostinfo::configuration::ValueSource,
    origin: Option<String>,
    effect: kr_protocol::hostinfo::configuration::ValueEffect,
    render: impl Fn(&T) -> Sentence,
) -> CeilingValue {
    CeilingValue {
        key: key.to_owned(),
        configured: Nullable(ceiling.configured.as_ref().map(&render)),
        value: render(&ceiling.value),
        source,
        origin: Nullable(origin),
        effect,
        narrowed_by: Nullable(ceiling.narrowed_by.clone()),
        refused: ceiling.refused,
    }
}
