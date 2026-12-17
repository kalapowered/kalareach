/**
 * What the host last said, in a read, of the actions this window sent, and the quote a later prompt
 * makes of it.
 *
 * A prompt whose outcome nobody could establish is an uncertain outcome. The host refuses a fresh
 * action for the same conversation unless it is an explicit later request that names the earlier
 * action and the revision of its record that the person was shown, so that a client cannot quietly
 * replace an uncertain result with a new identifier. The page shows an action's state from what the
 * host said of it, so the revision it can quote is the one in the newest read it made. This holds
 * those reads for the window. A phone restores processing holds, never a quote. Only a read
 * in this window can tell it which unknown receipt to name.
 *
 * Which uncertain action is the newest is the host's to say, by the order it recorded them in, and
 * a read does not carry that order. The page picks by the time of the record, and when the host
 * refuses the quote it names the action it holds as the newest: the next quote is that one.
 */

import type { Receipt } from '@kalareach/protocol'

import type { Submission } from './receipts'

/** The method whose uncertain outcome a later prompt supersedes. */
export const PROMPT_METHOD = 'agent.prompt.submit'

/** The wire method of an action that steers a turn that is running; its capability is `agent.steer`. */
export const STEER_METHOD = 'agent.turn.steer'

/** The methods whose processing state a restart keeps: a prompt sent now waits for each. */
function holdsPrompts(method: string): boolean {
  return method === PROMPT_METHOD || method === 'agent.prompt.queue' || method === STEER_METHOD
}

/** What one read of an action's record said. */
export interface ReceiptRead {
  /** The method the action was made with. */
  readonly method: string
  /** The state the record stood in. */
  readonly state: Receipt['state']
  /** The revision of the record, which is what a later request quotes. */
  readonly revision: string
  /** When that revision was written, which orders two uncertain actions of one conversation. */
  readonly updatedAtMs: string
}

/** The earlier action a later prompt names, and the revision of its record the person was shown. */
export interface Supersession {
  readonly action_id: string
  readonly revision: string
}

/** The conversation a prompt is for. */
export interface Conversation {
  readonly applicationInstanceId: string | null
  readonly agentBindingRevision: string | null
}

/** An action identifier, as the host writes one in its words. */
const ACTION_ID = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/

/** How many actions the host named in a refusal this window keeps. */
const MAX_NAMED = 16

/** Compares two numbers a host writes as decimal text without losing precision. */
function later(a: string, b: string): boolean {
  try {
    return BigInt(a) > BigInt(b)
  } catch {
    return false
  }
}

function receiptRevision(value: unknown): value is string {
  return typeof value === 'string' && /^[1-9][0-9]{0,19}$/.test(value) && BigInt(value) <= 18446744073709551615n
}

function processing(state: Receipt['state'] | undefined): boolean {
  return state === 'received' || state === 'accepted' || state === 'dispatching'
}

/** The reads this window made, by action, and the screens waiting to read again. */
export class ReceiptReads {
  readonly #reads = new Map<string, ReceiptRead & { change: number }>()
  readonly #listeners = new Set<() => void>()
  #change = 0
  readonly #again = new Map<string, Set<() => void>>()
  /** The actions the host named in a refusal, and when this window kept it; the last at the end. */
  readonly #named = new Map<string, number>()
  /** When this window kept the first refusal that named an action, or never. */
  #firstRefusalAt = Number.POSITIVE_INFINITY
  /** The highest stamp this window has put on a prompt or a refusal. */
  #stamped = 0

  /**
   * A time to put on a prompt this window sends or a refusal it keeps, by this window's clock but
   * never at or below a stamp it has already given. A clock that steps back would otherwise put
   * what happens next below what happened before the step, and the page would rank a newer prompt
   * under an older action until the clock passed the older stamp.
   */
  stamp = (at: number = Date.now()): number => {
    this.#stamped = Math.max(at, this.#stamped + 1)
    return this.#stamped
  }

  /** Keeps what a read of an action's record said, unless a newer revision has been read. */
  note = (receipt: Receipt): boolean => {
    const held = this.#reads.get(receipt.action_id)
    if (held && (later(held.revision, receipt.revision) || held.method !== receipt.method)) return false
    if ((processing(held?.state) || processing(receipt.state)) && holdsPrompts(receipt.method) &&
      (receipt.method_version !== 1 || !receiptRevision(receipt.revision))) return false
    const same = held && held.method === receipt.method && held.revision === receipt.revision &&
      held.state === receipt.state
    this.#reads.set(receipt.action_id, {
      change: same ? held.change : ++this.#change,
      method: receipt.method,
      state: receipt.state,
      revision: receipt.revision,
      updatedAtMs: receipt.updated_at_ms
    })
    if (!same) for (const listener of this.#listeners) listener()
    return true
  }

  /**
   * Ends the processing state kept for an action whose refusal the phone verified, while it still
   * checks the draft. The revision stays the one read, so the later read of the record replaces it,
   * and the action is no uncertain outcome that a later prompt could quote.
   */
  stopProcessing = (actionId: string): void => {
    const held = this.#reads.get(actionId)
    if (!held || !processing(held.state)) return
    this.#reads.set(actionId, { ...held, state: 'refused', change: ++this.#change })
    for (const listener of this.#listeners) listener()
  }

  subscribe = (listener: () => void): (() => void) => {
    this.#listeners.add(listener)
    return () => { this.#listeners.delete(listener) }
  }

  // A pending answer followed by unknown still cancels the earlier press.
  version = (ids: readonly string[]): number =>
    ids.reduce((last, id) => Math.max(last, this.#reads.get(id)?.change ?? 0), 0)

  processing = (ids: readonly string[]): boolean => ids.some(id => processing(this.#reads.get(id)?.state))

  // A native marker can identify a prompt even when its WebView row has no action ID.
  pendingPrompts = () => Array.from(this.#reads, ([actionId, { method, state, revision }]) =>
    ({ actionId, method, state, revision })).filter(read => processing(read.state) && holdsPrompts(read.method))

  /**
   * Lets go of what a read said of an action whose submission is gone, so that a restart does not
   * restore a hold for it. A record that never had a submission here is a native marker, and stays.
   */
  forget = (actionId: string): void => {
    if (!this.#reads.delete(actionId)) return
    for (const listener of this.#listeners) listener()
  }

  restorePending = (records: unknown): void => {
    if (!Array.isArray(records)) return
    for (const raw of records as unknown[]) {
      if (!raw || typeof raw !== 'object') continue
      const { actionId, method, state, revision } = raw as Partial<ReceiptRead> & { actionId?: string }
      if (typeof actionId !== 'string' || ACTION_ID.exec(actionId)?.[0] !== actionId ||
        typeof method !== 'string' || !holdsPrompts(method) ||
        !state || !processing(state) || !receiptRevision(revision)) continue
      const previous = this.#reads.get(actionId)
      if (previous && !later(revision, previous.revision)) continue
      this.#reads.set(actionId, { method, state, revision, updatedAtMs: '0', change: ++this.#change })
    }
  }

  /** What the newest read of an action's record said, when there has been one. */
  read = (actionId: string): ReceiptRead | undefined => this.#reads.get(actionId)

  /**
   * Keeps the action a host's refusal names, which is the first identifier in its words: the one it
   * holds as the newest uncertain outcome of the conversation, or the one the quote was about.
   */
  noteRefusal = (words: string, at?: number): void => {
    const named = ACTION_ID.exec(words)?.[0]
    if (named === undefined) return
    const kept = this.stamp(at)
    this.#firstRefusalAt = Math.min(this.#firstRefusalAt, kept)
    this.#named.delete(named)
    this.#named.set(named, kept)
    for (const oldest of this.#named.keys()) {
      if (this.#named.size <= MAX_NAMED) break
      this.#named.delete(oldest)
    }
  }

  /**
   * How late the host's word puts a prompt, by this window's clock: when the refusal that last
   * named its action was kept, or else when the prompt was made, if that was after the first
   * refusal, since the host can only have recorded it after what that refusal named. A prompt made
   * before, that no refusal named, has no word of the host's: zero.
   */
  heldAt = (actionId: string, madeAtMs: number): number =>
    Math.max(this.#named.get(actionId) ?? 0, madeAtMs > this.#firstRefusalAt ? madeAtMs : 0)

  /** Has `read` called when a session's actions should be read again; the result stops it. */
  whenAskedAgain = (sessionId: string, read: () => void): (() => void) => {
    const waiting = this.#again.get(sessionId) ?? new Set<() => void>()
    waiting.add(read)
    this.#again.set(sessionId, waiting)
    return () => {
      waiting.delete(read)
    }
  }

  /** Asks the screens showing a session's actions to read their records now. */
  askAgain = (sessionId: string): void => {
    for (const read of this.#again.get(sessionId) ?? []) read()
  }
}

/**
 * The earlier action a prompt to `to` names, or null when it names none.
 *
 * The host's rule is about the conversation: it compares a later request with the newest uncertain
 * outcome of the same method for the same session, instance and binding revision. So only an action
 * whose newest read said unknown counts, only a prompt, only one sent to this conversation, and the
 * newest of those: the one the host last named in a refusal, unless a prompt was made after that,
 * and otherwise the one whose record was written last. Anything else is sent with no quote: an
 * action the host holds as accepted or dispatching, or one of another method or conversation, does
 * not stand in a prompt's way, and a quote of one would be refused.
 */
export function supersessionFor(
  submissions: readonly Submission[],
  reads: ReceiptReads,
  to: Conversation
): Supersession | null {
  let newest: { readonly action_id: string; readonly read: ReceiptRead; readonly held: number } | null =
    null
  for (const each of submissions) {
    if (each.state !== 'unknown' || each.actionId === null) continue
    if (
      each.sentTo === undefined ||
      each.sentTo.applicationInstanceId !== to.applicationInstanceId ||
      each.sentTo.agentBindingRevision !== to.agentBindingRevision
    ) {
      continue
    }
    const read = reads.read(each.actionId)
    if (read === undefined || read.state !== 'unknown' || read.method !== PROMPT_METHOD) continue
    const held = reads.heldAt(each.actionId, each.createdAtMs)
    if (
      newest === null ||
      held > newest.held ||
      (held === newest.held &&
        (later(read.updatedAtMs, newest.read.updatedAtMs) ||
          (read.updatedAtMs === newest.read.updatedAtMs && each.actionId > newest.action_id)))
    ) {
      newest = { action_id: each.actionId, read, held }
    }
  }
  return newest === null
    ? null
    : { action_id: newest.action_id, revision: newest.read.revision }
}
