/**
 * Whether the host serves a conversation in the session a screen shows, as the screen knows it.
 *
 * Three values, one owner and one rule. `unknown` is the state before an answer; `absent` is the
 * host's own answer that no conversation is served; `served` is its answer that one is, and it
 * latches for the life of the screen: nothing moves it back, not a later `absent` and not the end of
 * the agent. A refusal of any kind, an earlier worker's denial of the method, a failed read and a
 * read that stays silent past its bound are no answer, so they leave the value as it was and are
 * never stored as `absent`: a host that cannot say is not a host that says there is nothing.
 *
 * An event carries the opening it was asked under and is dropped when that is not the present
 * opening, so the answer to a read of a replaced opening changes nothing.
 */

/** What the screen knows of the host's conversation service in its session. */
export type Served = 'unknown' | 'absent' | 'served'

/** The state of one screen's read, across the openings it makes. */
export interface ServedRecord {
  readonly served: Served
  /** The present opening's token, or null before the screen has made one. */
  readonly opening: string | null
  /** Whether any event of the present opening has come, an answer or none. */
  readonly settled: boolean
  /** Whether the present opening has waited its whole bound for a read that did not answer. */
  readonly waited: boolean
}

/** What can happen to a read. Each event names the opening it was asked under. */
export type ServedEvent =
  /** A new opening began: what the earlier one told is not the new one's, and the answer stays. */
  | { readonly kind: 'opening'; readonly opening: string }
  /** The host answered. */
  | { readonly kind: 'answer'; readonly opening: string; readonly state: 'absent' | 'served' }
  /** The read was refused or failed: no answer, and no change of value. */
  | { readonly kind: 'none'; readonly opening: string }
  /** The read stayed silent for its whole bound: no answer, and no change of value. */
  | { readonly kind: 'bound'; readonly opening: string }

/** The record of a screen that has made no opening. */
export const NOTHING_SERVED: ServedRecord = {
  served: 'unknown',
  opening: null,
  settled: false,
  waited: false
}

/** Takes `event` into `record`. */
export function foldServed(record: ServedRecord, event: ServedEvent): ServedRecord {
  if (event.kind === 'opening') {
    return { ...record, opening: event.opening, settled: false, waited: false }
  }
  if (event.opening !== record.opening) return record
  if (event.kind === 'answer') {
    // `served` is never taken back; `absent` is taken unless it is.
    const served: Served =
      record.served === 'served' ? 'served' : event.state === 'served' ? 'served' : 'absent'
    return { ...record, served, settled: true }
  }
  return { ...record, settled: true, waited: record.waited || event.kind === 'bound' }
}
