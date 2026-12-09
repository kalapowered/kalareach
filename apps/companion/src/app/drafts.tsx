/**
 * How a screen reaches the drafts: the book the window holds, read the way React reads a store.
 *
 * The book itself is in `model/draft-book.ts`, and one is made for the window by the application's
 * provider, above both layouts, so closing a tab or moving between the conversation and the terminal
 * forgets nothing. This file is what a screen calls.
 */

import { useCallback, useEffect, useRef, useSyncExternalStore } from 'react'

import { observeSession, detachedSessions, targetsOf } from '../mobile/model/rebind'
import { rebindAll } from '../mobile/model/lifecycle'
import type { BookSnapshot, DraftBook } from '../model/draft-book'
import type { Draft } from '../model/drafts'
import { readOnCadence } from './cadence'
import { useApp } from './state'

/** How long after the first round of asking the next one starts. */
export const REBIND_FIRST_MS = 1_000

/** The longest wait between two rounds of asking, as long as a connection's own tail of retries. */
export const REBIND_LONGEST_MS = 5_000

/** How long a round waits for its observations before the next wait begins; it discards nothing. */
export const REBIND_ROUND_WITHIN_MS = 5_000

/** The most observations of one session that this page has started and that have not ended. */
export const REBIND_UNFINISHED_MAX = 2

/** What the book holds, and the page re-renders when it changes. */
export function useBook(): BookSnapshot {
  const { drafts } = useApp()
  return useSyncExternalStore(drafts.subscribe, drafts.snapshot)
}

/** The window's book, for a screen that changes drafts. */
export function useDraftBook(): DraftBook {
  return useApp().drafts
}

/**
 * One session's draft, and the means to change it.
 *
 * `ready` is false until the store has been read: a composer waits for it, so that what a person
 * types is never typed over what was kept.
 */
export function useSessionDraft(sessionId: string): {
  readonly draft: Draft
  readonly ready: boolean
  readonly change: (change: (draft: Draft) => Draft) => void
} {
  const { drafts } = useApp()
  const draft = useSyncExternalStore(drafts.subscribe, () => drafts.draft(sessionId))
  const status = useSyncExternalStore(drafts.subscribe, () => drafts.snapshot().status)
  const change = useCallback(
    (next: (held: Draft) => Draft) => {
      drafts.update(sessionId, next)
    },
    [drafts, sessionId]
  )
  return { draft, ready: status !== 'opening', change }
}

/**
 * Binds the drafts a break detached to their conversations again, while the host is in contact.
 *
 * A suspension, a network change and a restart each take every draft's association away and leave
 * its text. Nothing about the connection coming back puts the association back, so this does: while
 * the shell is in contact and a draft is detached, it asks the host where each such draft's
 * conversation stands and offers the draft its rebind. It asks at once and then after a pause that
 * grows from a second to five, until no draft is detached, contact is lost or the page is gone, and
 * it asks again when the application comes back to the front. The drafts of sessions that are not
 * on screen are read for as well as the one that is.
 *
 * Each session is asked about by itself and its answer is applied when it comes, so one session
 * that never answers keeps no other from binding. A round waits for its observations for five
 * seconds and no longer: that decides when the next round may ask, and discards nothing, so an
 * answer that comes after it binds under the rules of an answer that came in time. An answer binds
 * only if contact has not been lost, this run has not ended, and the application has not come back
 * again since the read began. A draft the answer makes conflicted or orphaned is the person's to
 * settle and is read for no more; a session whose read fails any other way is asked again.
 *
 * At most two observations of one session that this page started are unfinished at a time; at that
 * count nothing more is asked of that session until one ends. A connection that stays up and never
 * answers therefore keeps the drafts detached, and that holds through a resumption: the count is
 * the page's own, so it neither bounds the host's work nor ends the calls of an earlier page that
 * are still waiting. Nothing here sends anything, and no text, revision or file of a draft changes.
 *
 * `resumption` counts the times the application came back, and says how many have happened now, for
 * a layout that has such events; the desktop window has none.
 */
export function useRebind(
  connected: boolean,
  resumption: { readonly resumed: number; readonly resumedNow: () => number } = NO_RESUMPTION
): void {
  const { port, drafts: book, sessionAnswers } = useApp()
  const { drafts: held } = useBook()
  const { resumed, resumedNow } = resumption
  const waiting = held.some((draft) => draft.state === 'detached')
  // Per session, the observations this page started that have not ended. It lives as long as the
  // page does, not as long as one run of the effect, so a restart of the effect forgets none.
  const unfinished = useRef(new Map<string, number>())

  useEffect(() => {
    if (!connected || !waiting) return
    let live = true
    let wait = REBIND_FIRST_MS
    let stopRound: () => void = () => undefined
    // A page that is hidden, or a run that has ended, wants no further call of an observation.
    const wanted = () => live && document.visibilityState !== 'hidden'
    const reads = readOnCadence(
      async () => {
        const asked = resumedNow()
        const sessions = detachedSessions(book.snapshot().drafts).filter(
          (sessionId) => (unfinished.current.get(sessionId) ?? 0) < REBIND_UNFINISHED_MAX
        )
        const started = sessions.map((sessionId) => {
          bump(unfinished.current, sessionId, 1)
          return observeSession(port, sessionId, wanted, sessionAnswers)
            .then((stands) => {
              // An answer read before the application came back again is about the drafts as they
              // were, and says nothing of what the break since then took away.
              if (!live || resumedNow() !== asked || stands === undefined) return
              // Offered to the drafts as they are now: another answer may have settled one since.
              const observed = targetsOf(book.snapshot().drafts, sessionId, stands)
              if (observed.length > 0) book.setDrafts((now) => rebindAll(now, observed))
            })
            .catch(() => undefined)
            .finally(() => {
              bump(unfinished.current, sessionId, -1)
            })
        })
        const round = within(Promise.all(started), REBIND_ROUND_WITHIN_MS)
        stopRound = round.clear
        await round.done
      },
      () => {
        const next = wait
        wait = Math.min(wait * 2, REBIND_LONGEST_MS)
        return next
      }
    )
    reads.now()
    return () => {
      live = false
      stopRound()
      reads.stop()
    }
    // `resumed` is here to run this again when the application comes back over a connection that
    // never dropped, which changes neither `connected` nor, once the drafts detach, `waiting`.
  }, [port, book, sessionAnswers, connected, waiting, resumed, resumedNow])
}

/** Changes a session's count of unfinished observations, and forgets a session whose count is 0. */
function bump(counts: Map<string, number>, sessionId: string, by: number): void {
  const next = (counts.get(sessionId) ?? 0) + by
  if (next <= 0) counts.delete(sessionId)
  else counts.set(sessionId, next)
}

/**
 * Settles when `work` has, or after `ms`, whichever comes first, and leaves no timer behind once
 * either has. `clear` ends the timer at once, for a run that is over.
 */
function within(
  work: Promise<unknown>,
  ms: number
): { readonly done: Promise<void>; readonly clear: () => void } {
  let timer: ReturnType<typeof setTimeout> | null = null
  const clear = () => {
    if (timer !== null) clearTimeout(timer)
    timer = null
  }
  const deadline = new Promise<void>((resolve) => {
    timer = setTimeout(resolve, ms)
  })
  const done = Promise.race([work.then(() => undefined), deadline]).finally(clear)
  return { done, clear }
}

/** A window that is never told it came back. */
const NO_RESUMPTION = { resumed: 0, resumedNow: () => 0 } as const
