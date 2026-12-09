/**
 * Reads whether the host serves a conversation in a session, while the screen of that session is
 * open, and keeps what the reads said in one record.
 *
 * The read is asked once at the opening and again after each thing that may have changed the
 * answer: a new opening, contact with the host restored, the page shown again, and a change of the
 * session's live instance or of its binding's revision (the caller names that in `signature`). After
 * such a trigger it runs every `fastMs` for at most `SERVED_FAST_READS` reads, and then every
 * `steadyMs`; an answer of nothing (a refusal, a failure or silence past the bound) goes to the
 * steady pace at once, so no read is retried fast without end and none stops. Once the host has said
 * `served` the reads end, since the state does not move back.
 *
 * Each attempt is guarded as the agent's own reads are: an answer folds, settles or starts another
 * read only while it is the newest attempt of the present opening, and a stopped cadence does not
 * cancel an attempt on its way; the attempt's answer is dropped when it arrives.
 */

import { useEffect, useReducer, useRef } from 'react'

import { AGENT_READ_CADENCE_MS, type OpeningGate } from '../../app/agent'
import { readOnCadence } from '../../app/cadence'
import { useApp } from '../../app/state'
import { watch, type Watch } from '../../host/port'
import { ask } from '../model/call'
import { foldServed, NOTHING_SERVED, type Served } from './served'

/**
 * How long one read may stay unanswered before the screen goes on without it. The host's own
 * deadline is thirty seconds, so a read that is silent this long was never going to answer.
 */
export const SERVED_BOUND_MS = 35_000

/** How many reads follow a trigger at the fast pace. */
export const SERVED_FAST_READS = 20

/** The pace of the reads once the fast ones are spent, and after an answer of nothing. */
export const SERVED_STEADY_MS = 15_000

/** What the screen knows of its opening, as far as the read needs it. */
export interface ServedGate extends OpeningGate {
  /** Whether the opening is over or the share is closed, which no read can change. */
  readonly over: boolean
}

/** The paces and the bound, which a case may shorten. */
export interface ServedTimes {
  readonly boundMs?: number
  readonly fastMs?: number
  readonly steadyMs?: number
}

/** What a screen is told of the host's conversation service. */
export interface ServedView {
  readonly served: Served
  /** True after any answer of the present opening, or when the opening is over. */
  readonly settled: boolean
  /** True once the present opening has waited its whole bound for a read that did not answer. */
  readonly waited: boolean
}

/** How one attempt ended: an answer, no answer (a refusal or a failure), or silence past the bound. */
type Outcome =
  | { readonly kind: 'answer'; readonly state: 'absent' | 'served' }
  | { readonly kind: 'none' }
  | { readonly kind: 'bound' }

/** Reads `sessionId`'s conversation service under `gate`'s opening. */
export function useServed(
  sessionId: string,
  gate: ServedGate,
  signature: string,
  { boundMs = SERVED_BOUND_MS, fastMs = AGENT_READ_CADENCE_MS, steadyMs = SERVED_STEADY_MS }: ServedTimes = {}
): ServedView {
  const { port } = useApp()
  const [record, dispatch] = useReducer(foldServed, NOTHING_SERVED)
  const { token, running, over } = gate
  const latched = record.served === 'served'
  const trigger = useRef<() => void>(() => undefined)

  useEffect(() => {
    if (token !== null) dispatch({ kind: 'opening', opening: token })
  }, [token])

  useEffect(() => {
    // A screen with no open opening reads nothing; a latched answer and an opening that is over
    // have nothing left to read.
    if (token === null || !running || over || latched) return
    const opening = token
    let fast = SERVED_FAST_READS
    let watching: Watch | null = null
    // The opening has waited this long: the first decision does not wait on a read past it.
    const waited = setTimeout(() => {
      dispatch({ kind: 'bound', opening })
    }, boundMs)

    const cadence = readOnCadence(() => {
      const current = watching?.read() ?? null
      if (current === null) return Promise.resolve()
      let timer: ReturnType<typeof setTimeout> | undefined
      const silent = new Promise<Outcome>((resolve) => {
        timer = setTimeout(() => {
          resolve({ kind: 'bound' })
        }, boundMs)
      })
      const asked = ask(() => port.sessionConversation(sessionId, opening)).then(
        (answer): Outcome => ({ kind: 'answer', state: answer.state }),
        (): Outcome => ({ kind: 'none' })
      )
      // The bound ends the wait and not the request: the request is let go, and its answer is
      // dropped unless this is still the newest attempt when it comes.
      return Promise.race([asked, silent]).then((outcome) => {
        clearTimeout(timer)
        if (!current()) return
        if (outcome.kind === 'answer') {
          fast = Math.max(0, fast - 1)
          dispatch({ kind: 'answer', opening, state: outcome.state })
        } else {
          fast = 0
          dispatch({ kind: outcome.kind, opening })
        }
      })
    }, () => (fast > 0 ? fastMs : steadyMs))

    watching = watch(
      [
        port.onConnection((state) => {
          if (state.connected) trigger.current()
        })
      ],
      cadence.now,
      // A listener that could not be registered leaves the reads to their own pace.
      cadence.now
    )
    const started = watching
    const again = () => {
      fast = SERVED_FAST_READS
      cadence.now()
    }
    trigger.current = again
    const shown = () => {
      if (document.visibilityState === 'visible') fast = SERVED_FAST_READS
    }
    document.addEventListener('visibilitychange', shown)
    return () => {
      clearTimeout(waited)
      cadence.stop()
      started.stop()
      document.removeEventListener('visibilitychange', shown)
      trigger.current = () => undefined
    }
  }, [port, sessionId, token, running, over, latched, boundMs, fastMs, steadyMs])

  // A new live instance, or a binding that moved on, may change the answer: read again at the
  // fast pace. The first value is the one the opening's own first read starts from.
  const seen = useRef(signature)
  useEffect(() => {
    if (seen.current === signature) return
    seen.current = signature
    trigger.current()
  }, [signature])

  return { served: record.served, settled: record.settled || over, waited: record.waited }
}
