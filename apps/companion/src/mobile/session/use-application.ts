/**
 * The application in front in a session as the host last said it, for the line that says where the session is.
 *
 * The list that opened the screen named the application it knew then. The bar's state is read from the host while the
 * screen is open and posted where the session's answers are kept; the application in that answer is the live one.
 */

import { useCallback, useSyncExternalStore } from 'react'

import { useApp } from '../../app/state'
import { applicationName } from '../../model/describe'

/** The application in front now, null where there is none to name, and undefined where the host has not answered yet. */
export function useApplication(sessionId: string): string | null | undefined {
  const { sessionAnswers } = useApp()
  const subscribe = useCallback((listener: () => void) => sessionAnswers.subscribe(listener), [sessionAnswers])
  const answer = useSyncExternalStore(subscribe, () => sessionAnswers.newest(sessionId))
  return answer === undefined ? undefined : applicationName(answer.read.session)
}
