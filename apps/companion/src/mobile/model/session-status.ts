import { useCallback, useEffect, useMemo, useState, useSyncExternalStore } from 'react'
import type { SessionReadResult } from '@kalareach/protocol'

import { readOnCadence } from '../../app/cadence'
import { useApp } from '../../app/state'
import { failureCode } from '../../host/port'
import { ATTENTION_READ_CADENCE_MS } from '../../model/attention'
import { applicationName } from '../../model/describe'
import type { AgentReading } from '../../model/sessions'
import { sessionStatus, type Status } from '../places/model'
import { FRESH_FOR_MS, useFresh } from '../places/reach'
import { ask } from './call'

// A live instance can become current again. The agent reader replaces unfinished each
// time it leaves an instance, even on a return to one it read earlier.
export type ForegroundRequest = Pick<AgentReading, 'instance' | 'unfinished'>

interface Answer {
  readonly scope: { readonly sessionId: string | undefined }
  readonly askedAt: number | null
  readonly status: Status | null
  readonly application: string | null | undefined
  readonly instanceAtRequest?: ForegroundRequest
}

/** The bar and caption share one answer. Only the initial wait may show the list's application. */
export function useSessionStatus(
  sessionId: string | undefined,
  connected: boolean | null,
  environmentId: string | null,
  listedAt: number | null
): Pick<Answer, 'status' | 'application' | 'instanceAtRequest'> {
  const { port, openings, sessionAnswers, sessions } = useApp()
  const subscribe = useCallback((listener: () => void) => openings.subscribe(listener), [openings])
  const opening = useSyncExternalStore(subscribe, () => sessionId === undefined ? undefined : openings.get(sessionId))
  const open = opening?.standing?.state === 'open'
  const token = opening?.token
  const scope = useMemo(
    () => ({ sessionId, open, token, port, connected, environmentId }),
    [sessionId, open, token, port, connected, environmentId]
  )
  const [answer, setAnswer] = useState<Answer | null>(null)

  // Bind the list name to the first opening before its read answers.
  if (answer !== null && answer.scope.sessionId !== sessionId) {
    setAnswer(null)
  } else if (answer === null && sessionId !== undefined && (opening?.standing != null || connected === false)) {
    setAnswer({ scope, askedAt: listedAt, status: null, application: open && connected !== false ? undefined : null })
  }

  useEffect(() => {
    const { sessionId, open, token, port, environmentId } = scope
    if (!open || sessionId === undefined) return undefined
    let live = true
    let requested = 0
    let accepted = 0
    let draftAt: number | null = null
    // Reads can start in the same millisecond. Order them by request, even when replies cross.
    const start = (draft: boolean) => {
      const order = ++requested
      const { instance, unfinished } = sessions.get(sessionId).agent
      const askedAt = Date.now()
      return (session: SessionReadResult['session'] | null) => {
        if (!live || order <= accepted) return
        if (session === null) {
          live = false
          setAnswer({ scope, askedAt: null, status: null, application: null })
          return
        }
        if (session.session_id !== sessionId) return
        if (environmentId !== null && session.environment_id !== environmentId) return
        if (!openings.isCurrent(session.session_id, token)) return
        accepted = order
        if (draft) draftAt = askedAt
        setAnswer({
          scope, askedAt, instanceAtRequest: { instance, unfinished },
          status: sessionStatus(session), application: applicationName(session)
        })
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
          if (failureCode(failure) === 'PERMISSION_DENIED') {
            receive(null)
            cadence.stop()
          }
        }
      )
    }, ATTENTION_READ_CADENCE_MS)
    cadence.now()
    return () => {
      live = false
      unsubscribe()
      cadence.stop()
    }
  }, [scope, sessionAnswers, openings, sessions])

  const current = answer?.scope === scope ? answer : null
  const fresh = useFresh(answer === null ? listedAt : (current?.askedAt ?? null))
  // The first binding keeps the generation. Leaving an instance retires the name for
  // both Chat and Close, even if the same instance returns before the next reply.
  const generation = current?.instanceAtRequest?.unfinished
  const retired = useSyncExternalStore(
    useCallback((listener) => sessions.subscribe(listener), [sessions]),
    () => sessionId !== undefined && generation !== undefined && sessions.get(sessionId).agent.unfinished !== generation
  )
  if (!fresh || connected === false) return { status: null, application: null }
  if (current !== null) {
    const { status, application, instanceAtRequest } = current
    return { status, application: retired ? null : application, instanceAtRequest }
  }
  return { status: null, application: answer === null ? undefined : null }
}
