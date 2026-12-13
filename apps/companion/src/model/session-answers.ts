import type { SessionReadResult } from '@kalareach/protocol'

type Receive = (session: SessionReadResult['session']) => void

/** Pass draft reads to the screen that was open when the read began. Keep no replies here. */
export class SessionAnswers {
  readonly #listeners = new Map<string, () => Receive>()

  subscribe(sessionId: string, start: () => Receive): () => void {
    this.#listeners.set(sessionId, start)
    return () => {
      if (this.#listeners.get(sessionId) === start) this.#listeners.delete(sessionId)
    }
  }

  begin(sessionId: string): Receive | undefined {
    const start = this.#listeners.get(sessionId)
    if (start === undefined) return undefined
    const receive = start()
    return (session) => {
      if (this.#listeners.get(sessionId) === start && session.session_id === sessionId) receive(session)
    }
  }
}
