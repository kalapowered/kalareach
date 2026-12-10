/**
 * What the session screen says of its own session's state, for the bar's pill.
 *
 * The session is read as the sessions list reads its rows: when the screen's opening opens, on the
 * list's cadence while the page is shown, and at once when the page is shown again. Nothing is read
 * while the opening is not open or the page is hidden. Where the observation of the drafts, which
 * reads the same session, got an answer that will still be fresh at the next read, the pill takes
 * that answer and asks nothing. The pill is made by the list's own function from the newest answer
 * alone, and only while that answer is as young as the list lets a row's state be, so a failed or
 * an old read draws none.
 */

import { useCallback, useEffect, useState, useSyncExternalStore } from 'react'

import { readOnCadence } from '../../app/cadence'
import { useApp } from '../../app/state'
import { failureCode } from '../../host/port'
import { ATTENTION_READ_CADENCE_MS } from '../../model/attention'
import type { SessionAnswer } from '../../model/session-answers'
import { sessionStatus, type Status } from '../places/model'
import { FRESH_FOR_MS, useFresh } from '../places/reach'
import { ask } from './call'

/** The newer of two answers, by the time their requests were made. */
function newer(a: SessionAnswer | undefined, b: SessionAnswer | undefined): SessionAnswer | undefined {
  if (a === undefined || b === undefined) return a ?? b
  return a.askedAt >= b.askedAt ? a : b
}

/**
 * The status of `sessionId` as the list would draw it, or null where there is no fresh answer.
 *
 * The bar's read carries no opening, so a share may be refused it: the same answer comes at every read,
 * and the cadence stops at the first. A new opening, another session or a change of contact (`connected`)
 * starts it again.
 */
export function useSessionStatus(sessionId: string, connected: boolean | null): Status | null {
  const { port, openings, sessionAnswers } = useApp()
  const subscribeOpenings = useCallback((listener: () => void) => openings.subscribe(listener), [openings])
  const opening = useSyncExternalStore(subscribeOpenings, () => openings.get(sessionId))
  const subscribeAnswers = useCallback(
    (listener: () => void) => sessionAnswers.subscribe(listener),
    [sessionAnswers]
  )
  const posted = useSyncExternalStore(subscribeAnswers, () => sessionAnswers.newest(sessionId))
  const [own, setOwn] = useState<{ readonly sessionId: string; readonly answer: SessionAnswer } | null>(null)
  const open = opening?.standing?.state === 'open'
  const token = opening?.token

  useEffect(() => {
    if (!open) return undefined
    let live = true
    const cadence = readOnCadence(() => {
      // An answer that is still fresh at the next read needs no read of its own.
      const held = sessionAnswers.newest(sessionId)
      if (held !== undefined && Date.now() - held.askedAt + ATTENTION_READ_CADENCE_MS <= FRESH_FOR_MS) {
        return Promise.resolve()
      }
      const askedAt = Date.now()
      return ask(() => port.sessionRead({ session_id: sessionId })).then(
        (read) => {
          if (live) setOwn({ sessionId, answer: { read, askedAt } })
        },
        (failure: unknown) => {
          if (failureCode(failure) === 'PERMISSION_DENIED') cadence.stop()
        }
      )
    }, ATTENTION_READ_CADENCE_MS)
    cadence.now()
    return () => {
      live = false
      cadence.stop()
    }
    // A new opening of the session, or a change of contact, starts its reads afresh.
  }, [open, token, port, sessionId, sessionAnswers, connected])

  const answer = newer(own?.sessionId === sessionId ? own.answer : undefined, posted)
  const fresh = useFresh(answer?.askedAt ?? null)
  return open && fresh && answer !== undefined ? sessionStatus(answer.read.session) : null
}
