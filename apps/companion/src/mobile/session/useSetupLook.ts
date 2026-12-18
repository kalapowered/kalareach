/**
 * What the host's look at the agents' programs found, for one visit of the setup.
 *
 * Each visit has a key, and the look of a visit has one answer: the conversation's palette and the terminal view's row
 * draw from it. The setup sheet makes the look where the conversation stands, as part of its own read. Where the terminal
 * view stands and the answer has not come, this makes the same read, once, and lets the visit go: the row needs only
 * which programs were not found. A key that changes starts the look again.
 *
 * No start is drawn before the visit has what it draws from: its own answer, the failure of its look (every offer
 * stays), or, until its own answer comes, the last answer of the same opening, so that the starts that stand do not
 * move at each visit.
 *
 * A look has a bound of its own. A host that never answers would leave a new visit with no start at all, so at the
 * bound the look counts as failed, and an answer that comes after it is dropped.
 */

import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react'

import type { HostPort } from '../../host/port'
import type { Openings } from '../../model/openings'

const NONE: readonly string[] = []

/** How long a look of a visit may stay unanswered before it counts as failed. */
export const LOOK_BOUND_MS = 5_000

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
  /** Whether a look is made for this visit by either view: only then the last answer of the opening is kept. */
  readonly wanted: boolean
}

export interface SetupLook {
  /** The plugins whose program the look did not find: empty where the visit has nothing to draw from. */
  readonly notFound: readonly string[]
  /** Whether the visit has what it draws from: an answer, the failure of its look, or the opening's last answer. */
  readonly looked: boolean
  /**
   * Records what a look of this visit found, or, with null, that it gave no answer. The setup sheet tells it at each of
   * its own reads. A failure after an answer changes nothing, and neither does the failure of a visit that is no longer
   * the current one.
   */
  readonly report: (ids: readonly string[] | null) => void
}

/** What a look found, and the session and the opening it was made for. */
interface Answer {
  readonly session: string
  readonly opening: string | undefined
  readonly key: string
  readonly ids: readonly string[]
}

export function useSetupLook({ port, session, opening, openings, key, makes, wanted }: SetupLookInput): SetupLook {
  // The newest answer, whichever visit made it. Another visit of the same opening keeps it until its own comes.
  const [answer, setAnswer] = useState<Answer | null>(null)
  // The key whose look gave no answer.
  const [failed, setFailed] = useState<string | null>(null)
  // The key of the visit now. A look of an older key can fail, or pass its bound, after a new visit has begun: its
  // failure must not take the place of the new visit's own, which would leave the visit with nothing to draw from and no
  // look to make.
  const current = useRef(key)
  useLayoutEffect(() => {
    current.current = key
  }, [key])
  const report = useCallback(
    (ids: readonly string[] | null) => {
      if (ids === null) {
        if (current.current === key) setFailed(key)
      } else {
        setAnswer({ session, opening, key, ids })
      }
    },
    [key, session, opening]
  )
  const answered = answer?.key === key
  // The key whose look is out: the view can change while it is, and the look is not made twice for the key.
  const out = useRef<string | null>(null)

  useEffect(() => {
    if (!makes || answered || opening === undefined) return
    const look = async (): Promise<void> => {
      // Past its bound the look counts as failed, and the answer that may still come is dropped.
      let late = false
      const bound = setTimeout(() => {
        late = true
        report(null)
      }, LOOK_BOUND_MS)
      try {
        const list = await port.setupList(session, opening)
        // Nothing is asked of this visit: it is let go at once, whether or not its answer is still wanted.
        void port.setupCancel(list.visit).catch(() => undefined)
        if (!late && openings.tokenOf(session) === opening) report(list.not_found)
      } catch {
        // No answer: every offer stays, as it does where no look was made.
        report(null)
      } finally {
        clearTimeout(bound)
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

  if (answer !== null && answered) return { notFound: answer.ids, looked: true, report }
  if (failed === key) return { notFound: NONE, looked: true, report }
  if (wanted && answer !== null && opening !== undefined && answer.session === session && answer.opening === opening) {
    return { notFound: answer.ids, looked: true, report }
  }
  return { notFound: NONE, looked: false, report }
}
