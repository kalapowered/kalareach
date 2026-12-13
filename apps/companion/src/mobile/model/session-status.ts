import { useCallback, useEffect, useMemo, useState, useSyncExternalStore } from 'react'
import type { SessionReadResult } from '@kalareach/protocol'

import { readOnCadence } from '../../app/cadence'
import { useApp } from '../../app/state'
import { failureCode } from '../../host/port'
import { ATTENTION_READ_CADENCE_MS } from '../../model/attention'
import { applicationName } from '../../model/describe'
import { sessionStatus, type Status } from '../places/model'
import { FRESH_FOR_MS, useFresh } from '../places/reach'
import { ask } from './call'

interface Answer {
  readonly scope: { readonly sessionId: string | undefined }
  readonly askedAt: number
  readonly status: Status
  readonly application: string | null
}

/** The bar and caption share one answer. Only the initial wait may show the list's application. */
export function useSessionStatus(
  sessionId: string | undefined,
  connected: boolean | null,
  environmentId: string | null
): { status: Status | null; application: string | null | undefined } {
  const { port, openings, sessionAnswers } = useApp()
  const subscribe = useCallback((listener: () => void) => openings.subscribe(listener), [openings])
  const opening = useSyncExternalStore(subscribe, () => sessionId === undefined ? undefined : openings.get(sessionId))
  const open = opening?.standing?.state === 'open'
  const token = opening?.token
  const scope = useMemo(
    () => ({ sessionId, open, token, port, connected, environmentId }),
    [sessionId, open, token, port, connected, environmentId]
  )
  const [answer, setAnswer] = useState<Answer | null>(null)

  if (answer !== null && answer.scope.sessionId !== sessionId) setAnswer(null)

  useEffect(() => {
    const { sessionId, open, token, port, environmentId } = scope
    if (!open || sessionId === undefined) return undefined
    let live = true
    let requested = 0
    let accepted = 0
    let draftAt: number | null = null
    // Reads can start in the same millisecond. Order them by request, even when replies cross.
    function start(draft: boolean) {
      const order = ++requested
      const askedAt = Date.now()
      return (session: SessionReadResult['session']) => {
        if (!live || order <= accepted || session.session_id !== sessionId) return
        if (environmentId !== null && session.environment_id !== environmentId) return
        if (!openings.isCurrent(session.session_id, token)) return
        accepted = order
        if (draft) draftAt = askedAt
        setAnswer({ scope, askedAt, status: sessionStatus(session), application: applicationName(session) })
      }
    }
    const unsubscribe = sessionAnswers.subscribe(sessionId, () => start(true))
    const cadence = readOnCadence(() => {
      // Skip a read only if a draft reply will still be fresh at the next tick.
      if (draftAt !== null && Date.now() - draftAt + ATTENTION_READ_CADENCE_MS <= FRESH_FOR_MS) {
        return Promise.resolve()
      }
      const receive = start(false)
      return ask(() => port.sessionRead({ session_id: sessionId })).then(
        (read) => receive(read.session),
        (failure: unknown) => {
          if (failureCode(failure) === 'PERMISSION_DENIED') cadence.stop()
        }
      )
    }, ATTENTION_READ_CADENCE_MS)
    cadence.now()
    return () => {
      live = false
      unsubscribe()
      cadence.stop()
    }
  }, [scope, sessionAnswers, openings])

  const current = answer?.scope === scope ? answer : null
  const fresh = useFresh(current?.askedAt ?? null)
  if (current !== null && fresh) return { status: current.status, application: current.application }
  return { status: null, application: answer?.scope.sessionId === sessionId ? null : undefined }
}
