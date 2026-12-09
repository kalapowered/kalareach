/**
 * What the session screen holds of its own session's state, for the bar's pill.
 *
 * The session is read as the sessions list reads its rows: on the list's cadence, while the page is
 * shown, and the answer is drawn only while it is as young as the list lets a row's state be. It is
 * read only while the host says the screen's opening is open. The pill is made by the list's own
 * function from that answer alone, so a failed or an old read draws none.
 */

import { useCallback, useSyncExternalStore } from 'react'

import { useApp } from '../../app/state'
import { sessionStatus, type Status } from '../places/model'
import { useFresh, useRead } from '../places/reach'

/** The status of `sessionId` as the list would draw it, or null where there is no fresh read of it. */
export function useSessionStatus(sessionId: string): Status | null {
  const { port, openings } = useApp()
  const subscribe = useCallback((listener: () => void) => openings.subscribe(listener), [openings])
  const opening = useSyncExternalStore(subscribe, () => openings.get(sessionId))
  const open = opening?.standing?.state === 'open'
  const readSession = useCallback(() => port.sessionRead({ session_id: sessionId }), [port, sessionId])
  // A new opening starts afresh: what an earlier one read is not this one's.
  const read = useRead(opening?.token ?? '', open, readSession)
  const fresh = useFresh(read.readAt)
  return fresh && read.value !== null ? sessionStatus(read.value.session) : null
}
