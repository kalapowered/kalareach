/**
 * What the host's look at the agents' programs found, for one visit of the setup.
 *
 * Each visit has a key, and the look of a visit has one answer: the conversation's palette and the terminal view's row
 * draw from it. The setup sheet makes the look where the conversation stands, as part of its own read. Where the terminal
 * view stands and the answer has not come, this makes the same read, once, and lets the visit go: the row needs only
 * which programs were not found. Until an answer comes every offer stays, and a key that changes starts the look again.
 */

import { useCallback, useEffect, useRef, useState } from 'react'

import type { HostPort } from '../../host/port'
import type { Openings } from '../../model/openings'

const NONE: readonly string[] = []

export interface SetupLookInput {
  readonly port: Pick<HostPort, 'setupList' | 'setupCancel'>
  readonly session: string
  /** The opening's token, or undefined while the host has not opened the session. */
  readonly opening: string | undefined
  readonly openings: Pick<Openings, 'tokenOf'>
  /** The visit's key: an answer belongs to the key it was made under, and to no other. */
  readonly key: string
  /** Whether this device may look and the terminal view stands, so that the look is made here and not by the sheet. */
  readonly makes: boolean
}

export interface SetupLook {
  /** The plugins whose program the look of this visit did not find: empty until it has answered. */
  readonly notFound: readonly string[]
  /** Records what a look of this visit found. The setup sheet tells it at each of its own reads. */
  readonly report: (ids: readonly string[]) => void
}

export function useSetupLook({ port, session, opening, openings, key, makes }: SetupLookInput): SetupLook {
  const [answer, setAnswer] = useState<{ readonly key: string; readonly ids: readonly string[] }>({ key: '', ids: NONE })
  const report = useCallback((ids: readonly string[]) => setAnswer({ key, ids }), [key])
  const answered = answer.key === key
  // The key whose look is out: the view can change while it is, and the look is not made twice for the key.
  const out = useRef<string | null>(null)

  useEffect(() => {
    if (!makes || answered || opening === undefined) return
    const look = async (): Promise<void> => {
      try {
        const list = await port.setupList(session, opening)
        // Nothing is asked of this visit: it is let go at once, whether or not its answer is still wanted.
        void port.setupCancel(list.visit).catch(() => undefined)
        if (openings.tokenOf(session) === opening) report(list.not_found)
      } catch {
        // No answer: every offer stays, as it does where no look was made.
      } finally {
        if (out.current === key) out.current = null
      }
    }
    const begin = (): void => {
      if (document.visibilityState === 'hidden' || out.current === key) return
      out.current = key
      void look()
    }
    begin()
    document.addEventListener('visibilitychange', begin)
    return () => document.removeEventListener('visibilitychange', begin)
  }, [makes, answered, port, session, opening, openings, key, report])

  return { notFound: answered ? answer.ids : NONE, report }
}
