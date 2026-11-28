//! The receipts outbox as the attention link reads it: one page of rows after a cursor.
//!
//! The page is read in one deferred transaction, so the outbox's high-water mark, the consumer's
//! row and the rows themselves are one snapshot, and it writes nothing: the acknowledgement is
//! [`Journal::acknowledge_receipts`], made before the read.
//!
//! A row of the outbox tells of a result only when it moves a receipt into `unknown`, `applied`
//! or `refused`, and what it says is in the receipt that the row's transition changed. So such a
//! row is joined to its receipt, and the join has to be the row's own receipt: it is proved from
//! the journal's order of events alone, never from a clock (see [`PROOF`]). A row of those three
//! states that cannot be proved is *unreadable*, and is read as a hole of length one: a missing
//! classification never means "not a channel end".

use kr_protocol::attention::{
    AttentionReceiptRange, AttentionReceiptRecord, AttentionReceiptSlice,
};
use kr_protocol::ids::{ActionId, ActorId};
use kr_protocol::method::MethodName;
use kr_protocol::receipt::ReceiptState;
use kr_protocol::scalars::{Nullable, TimestampMs, U64, Uuid};
use rusqlite::{OptionalExtension as _, params};

use super::{Journal, faulted, method_version_from, parse_state};
use crate::error::Result;

/// The most rows one page examines. A run of holes and unreadable rows longer than this reaches
/// the reader as two or more ranges, the first of which ends at the examined boundary.
pub const RECEIPT_SCAN_ROWS: usize = 1_024;

/// The rows after a cursor, each with the receipt event and receipt that prove it, when it has
/// them.
///
/// **The proof (the journal's own order of events).** `append_event_at` is the one writer of
/// `receipt_events` and of `outbox`: it inserts one event and then one row in one transaction,
/// carrying the same actor, action, revision (`subject_revision`), state (`detail`) and time, and
/// both tables are `AUTOINCREMENT`, so in a journal created at the current schema the event of the
/// row at cursor `c` has sequence `c`. A row is joined to its receipt only if such an event exists
/// at that sequence with the same identity, revision and state. The equal time is a copy of one
/// value, compared for equality and ordering nothing; it guards a misaligned journal. Nothing here
/// reads a clock, so a stepped host clock changes no classification.
const SCAN: &str = "SELECT o.cursor, o.event_id, o.actor_id, o.action_id, o.detail,
            o.recorded_at_ms, e.sequence, r.method, r.method_version, r.channel_provenance
     FROM outbox AS o
     LEFT JOIN receipt_events AS e
            ON o.detail IN ('unknown', 'applied', 'refused')
           AND e.sequence = o.cursor
           AND e.actor_id = o.actor_id
           AND e.action_id = o.action_id
           AND e.revision = o.subject_revision
           AND e.state = o.detail
           AND e.recorded_at_ms = o.recorded_at_ms
     LEFT JOIN receipts AS r
            ON r.actor_id = e.actor_id AND r.action_id = e.action_id
     WHERE o.cursor > ?1 AND o.cursor <= ?2
     ORDER BY o.cursor
     LIMIT ?3";

/// The occurrence a proved row belongs to: the sequence of the latest `accepted` event of its
/// identity at or below the row's own event. Every occurrence of an action begins with exactly one
/// such event, and the prune takes an occurrence's events with its receipt, so an identity used
/// again has events of its own above the old row's. When the event is gone the row is unproved.
const TOKEN: &str = "SELECT sequence FROM receipt_events
     WHERE actor_id = ?1 AND action_id = ?2 AND state = 'accepted' AND sequence <= ?3
     ORDER BY sequence DESC LIMIT 1";

/// One row of the scan, as the store returned it.
struct Scanned {
    cursor: u64,
    event_id: Vec<u8>,
    actor_id: Option<String>,
    action_id: Option<Vec<u8>>,
    detail: String,
    recorded_at_ms: i64,
    proof: Option<i64>,
    method: Option<String>,
    method_version: Option<i64>,
    channel_provenance: Option<String>,
}

/// What one scanned row is to the reader.
enum Row {
    /// A row that tells of no result: it moves the position and nothing else.
    Skipped,
    /// A row of a result state whose receipt cannot be proved: a hole of length one.
    Unreadable,
    /// A readable row of a result state.
    Record(Box<AttentionReceiptRecord>),
}

/// Ends the run that began at `from`, with `to` the first position after it, and says where the
/// page ends when the run is not its own.
///
/// Only the part of a run at or above `owed_from` is stated, so a run below it is nothing. The run
/// at the start of the page, before any record, is the page's `missing`; a later run ends the page
/// just before it, and the next page begins there and states it.
fn close_run(
    from: u64,
    to: u64,
    owed_from: u64,
    leading: bool,
    missing: &mut Option<(u64, u64)>,
) -> Option<u64> {
    let from = from.max(owed_from);
    if from >= to {
        return None;
    }
    if leading && missing.is_none() {
        *missing = Some((from, to));
        None
    } else {
        Some(from - 1)
    }
}

impl Journal {
    /// Returns the receipt outbox's part of an attention page: where the outbox stands, what the
    /// consumer was owed and cannot be given, and the records after `after`.
    ///
    /// At most `limit` records are carried, and at most [`RECEIPT_SCAN_ROWS`] rows are examined;
    /// `through` is the position the page certifies, never past a record it left out. Nothing is
    /// written, so a closed journal is read by the same function.
    ///
    /// # Errors
    ///
    /// Returns [`crate::WorkerError::JournalUnavailable`] when the outbox cannot be read.
    pub fn receipt_page(&self, after: u64, limit: usize) -> Result<AttentionReceiptSlice> {
        let limit = limit.max(1);
        let failed = |error: rusqlite::Error| faulted(&self.health, error);
        let transaction = self.connection.unchecked_transaction().map_err(failed)?;

        // The outbox's own high-water mark, not what it holds: pruning empties it without
        // lowering the cursor it reached.
        let head: i64 = transaction
            .query_row(
                "SELECT seq FROM sqlite_sequence WHERE name = 'outbox'",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(failed)?
            .unwrap_or(0);
        let head = u64::try_from(head).unwrap_or(0);
        let consumer: Option<(i64, i64)> = transaction
            .query_row(
                "SELECT cursor, delivered FROM outbox_cursors WHERE consumer = ?1",
                params![crate::persistence::outbox::ATTENTION_CONSUMER],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(failed)?;
        let lowest: Option<i64> = transaction
            .query_row("SELECT MIN(cursor) FROM outbox", [], |row| row.get(0))
            .map_err(failed)?;
        // With no row held the oldest is the one after the head.
        let oldest = lowest.map_or(head.saturating_add(1), |lowest| {
            u64::try_from(lowest).unwrap_or(0)
        });
        let (retained, acknowledged) = consumer.map_or((oldest.saturating_sub(1), 0), |row| {
            (
                u64::try_from(row.0).unwrap_or(0),
                u64::try_from(row.1).unwrap_or(0),
            )
        });

        // What the consumer was owed. A journal whose consumer never read anything is owed from
        // its retention position, and one the engine has read, or the consumer has acknowledged,
        // is owed every position above the cursor it names.
        let owed_from = if after > 0 || acknowledged > 0 {
            after.saturating_add(1)
        } else {
            retained.saturating_add(1)
        };
        let start = after.min(head);
        let recorded = if after <= head {
            acknowledged.max(after)
        } else {
            acknowledged
        };

        let rows: Vec<Scanned> = {
            let mut statement = transaction.prepare_cached(SCAN).map_err(failed)?;
            statement
                .query_map(
                    params![
                        i64::try_from(start).unwrap_or(i64::MAX),
                        i64::try_from(head).unwrap_or(i64::MAX),
                        i64::try_from(RECEIPT_SCAN_ROWS).unwrap_or(i64::MAX)
                    ],
                    |row| {
                        Ok(Scanned {
                            cursor: u64::try_from(row.get::<_, i64>(0)?).unwrap_or(0),
                            event_id: row.get(1)?,
                            actor_id: row.get(2)?,
                            action_id: row.get(3)?,
                            detail: row.get(4)?,
                            recorded_at_ms: row.get(5)?,
                            proof: row.get(6)?,
                            method: row.get(7)?,
                            method_version: row.get(8)?,
                            channel_provenance: row.get(9)?,
                        })
                    },
                )
                .map_err(failed)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(failed)?
        };
        let window_full = rows.len() == RECEIPT_SCAN_ROWS;
        // The last position examined: the head when the scan reached it, and the last row of a
        // window that was cut.
        let scanned_to = match (window_full, rows.last()) {
            (true, Some(last)) => last.cursor,
            _ => head,
        };

        let mut records: Vec<AttentionReceiptRecord> = Vec::new();
        let mut missing: Option<(u64, u64)> = None;
        let mut open: Option<u64> = None;
        let mut previous = start;
        let mut ended: Option<u64> = None;
        {
            let mut token = transaction.prepare_cached(TOKEN).map_err(failed)?;
            for row in &rows {
                if row.cursor > previous.saturating_add(1) && open.is_none() {
                    open = Some(previous + 1);
                }
                let read = read_scanned(row, &mut token).map_err(failed)?;
                if matches!(read, Row::Unreadable) {
                    open.get_or_insert(row.cursor);
                } else {
                    if let Some(from) = open.take()
                        && let Some(through) = close_run(
                            from,
                            row.cursor,
                            owed_from,
                            records.is_empty(),
                            &mut missing,
                        )
                    {
                        ended = Some(through);
                        break;
                    }
                    if let Row::Record(record) = read {
                        if records.len() >= limit {
                            ended = records.last().map(|last| last.cursor.get());
                            break;
                        }
                        records.push(*record);
                    }
                }
                previous = row.cursor;
            }
        }
        if ended.is_none() {
            // Positions between the last row and the head have no row: a trailing hole. A window
            // that was cut says nothing about what lies beyond it.
            if !window_full && previous < head {
                open.get_or_insert(previous + 1);
            }
            if let Some(from) = open.take() {
                let to = if window_full {
                    scanned_to.saturating_add(1)
                } else {
                    head.saturating_add(1)
                };
                ended = close_run(from, to, owed_from, records.is_empty(), &mut missing);
            }
        }
        let through = ended.unwrap_or(scanned_to);

        Ok(AttentionReceiptSlice {
            head: U64::new(head),
            through: U64::new(through),
            recorded: U64::new(recorded),
            missing: Nullable(missing.map(|(from, to)| AttentionReceiptRange {
                from: U64::new(from),
                to: U64::new(to),
            })),
            records,
        })
    }
}

/// Reads one scanned row: a record, a row that tells of no result, or one that cannot be read.
///
/// A value this build cannot decode makes a row unreadable and never a fault of the journal: the
/// reader may be a connection that has no health to note it in, and a gap states it.
fn read_scanned(row: &Scanned, token: &mut rusqlite::CachedStatement<'_>) -> rusqlite::Result<Row> {
    if !matches!(row.detail.as_str(), "unknown" | "applied" | "refused") {
        return Ok(Row::Skipped);
    }
    let (Some(proof), Some(actor), Some(action)) = (row.proof, &row.actor_id, &row.action_id)
    else {
        return Ok(Row::Unreadable);
    };
    let Some(occurrence) = token
        .query_row(params![actor, action, proof], |found| {
            found.get::<_, i64>(0)
        })
        .optional()?
    else {
        return Ok(Row::Unreadable);
    };
    let (Ok(event_id), Ok(action_bytes), Ok(actor_id), Ok(state)) = (
        <[u8; 16]>::try_from(row.event_id.as_slice()),
        <[u8; 16]>::try_from(action.as_slice()),
        ActorId::new(actor.clone()),
        parse_state(&row.detail),
    ) else {
        return Ok(Row::Unreadable);
    };
    let unknown = state == ReceiptState::Unknown;
    let (method, method_version) = if unknown {
        // The receipt gives an `unknown` row its method; without one the row cannot be read.
        let (Some(method), Some(version)) = (&row.method, row.method_version) else {
            return Ok(Row::Unreadable);
        };
        let (Ok(method), Ok(version)) = (
            MethodName::new(method.clone()),
            method_version_from(version),
        ) else {
            return Ok(Row::Unreadable);
        };
        (Nullable::some(method), Nullable::some(version))
    } else {
        (Nullable::null(), Nullable::null())
    };
    Ok(Row::Record(Box::new(AttentionReceiptRecord {
        cursor: U64::new(row.cursor),
        event_id: Uuid::from_bytes(event_id),
        actor_id,
        action_id: ActionId::new(Uuid::from_bytes(action_bytes)),
        occurrence: U64::new(u64::try_from(occurrence).unwrap_or(0)),
        state,
        method,
        method_version,
        channel_end: unknown && row.channel_provenance.is_some(),
        recorded_at_ms: TimestampMs::new(u64::try_from(row.recorded_at_ms).unwrap_or(0)),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The scan and the token query are searches by primary key, and the proof adds no index to
    /// the journal. The token query reads back from the row's own event until it meets the
    /// identity's `accepted` event, so for an identity whose `accepted` event is gone it reads the
    /// events below the row.
    #[test]
    fn the_scan_and_the_token_query_search_by_primary_key() {
        let journal = Journal::in_memory().expect("opens");
        for (name, sql) in [("scan", SCAN), ("token", TOKEN)] {
            let mut statement = journal
                .connection
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .expect("a plan");
            let parameters = statement.parameter_count();
            let plan: Vec<String> = statement
                .query_map(
                    rusqlite::params_from_iter(std::iter::repeat_n(1_i64, parameters)),
                    |row| row.get::<_, String>(3),
                )
                .expect("reads the plan")
                .map(|line| line.expect("a plan line"))
                .collect();
            assert!(
                plan.iter().all(|line| !line.starts_with("SCAN")),
                "the {name} reads no table whole: {plan:?}"
            );
            assert!(
                plan.iter().any(|line| line.contains("INTEGER PRIMARY KEY")),
                "the {name} is a search by the sequence: {plan:?}"
            );
        }
    }
}
