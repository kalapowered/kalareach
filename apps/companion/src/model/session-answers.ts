/**
 * The newest answer to a read of a session, kept for whoever draws from it.
 *
 * The observation that finds where a draft's conversation stands reads each session whose draft
 * lost it. What that read says of the session is also what the session screen's bar says of its
 * state, so the answer is posted here, and the bar takes it while it is young instead of asking
 * again. The observation never reads from here and never waits for the bar. Nothing here asks the
 * host for anything. An answer is a claim about the time its request was made, and how old it may
 * be is the bar's to say.
 */

import type { SessionReadResult } from '@kalareach/protocol'

/** One answer, and when its request was made, by this device's clock in milliseconds. */
export interface SessionAnswer {
  readonly read: SessionReadResult
  readonly askedAt: number
}

/** The newest answer to a read of each session this window has had one for. */
export class SessionAnswers {
  readonly #newest = new Map<string, SessionAnswer>()
  readonly #listeners = new Set<() => void>()

  /** The newest answer for `sessionId`, or undefined where none has come. */
  newest(sessionId: string): SessionAnswer | undefined {
    return this.#newest.get(sessionId)
  }

  /**
   * Keeps an answer unless a later request already has one. Two reads are out at once and the one
   * asked first may come back last: its answer is older than what is held and changes nothing.
   */
  post(sessionId: string, answer: SessionAnswer): void {
    const held = this.#newest.get(sessionId)
    if (held !== undefined && held.askedAt > answer.askedAt) return
    this.#newest.set(sessionId, answer)
    for (const listener of this.#listeners) listener()
  }

  /** Subscribes to every change; the returned function unsubscribes. */
  subscribe(listener: () => void): () => void {
    this.#listeners.add(listener)
    return () => {
      this.#listeners.delete(listener)
    }
  }
}
