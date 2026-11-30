/**
 * Reading the pictures a host lists for one session while its screen is open.
 *
 * The list is read when the person opens it, again when they ask, and again when the connection or
 * the screen's opening is replaced while it is open. It is never read behind the person's back: a
 * screen that is not looking at its pictures asks the host nothing. The pages of one attempt are
 * read one after the other until the host has no more or the phone's limits are reached.
 *
 * Every request carries the connection and the opening it was made under and the attempt it
 * belongs to (`model/session-images.ts`), so a reply that arrives after the screen moved on, a
 * failure included, changes nothing. What the phone holds is cleared when the session is over or
 * the connection ends, and replaced or cleared by what the host says at the next attempt.
 */

import { useCallback, useEffect, useRef, useState } from 'react'

import { useApp } from './state'
import { failureWords, type ConnectionState } from '../host/port'
import {
  NO_LISTING,
  askFor,
  begin,
  clear,
  settle,
  type ListedFrom,
  type Listing,
  type PageAsk,
  type PageReply
} from '../model/session-images'

/** What a screen is given to show the list and to ask for it again. */
export interface SessionImages {
  /** What the phone holds of the list now. */
  readonly listing: Listing
  /** Whether the person has the list open. */
  readonly open: boolean
  /** Opens or closes the list. Closing keeps what is held. */
  readonly setOpen: (open: boolean) => void
  /** Reads the list again from its first page. */
  readonly again: () => void
}

/** What the page knows of the connection the list is read over. */
interface Reach {
  readonly connected: boolean
  readonly environmentId: string | null
  readonly link: number
}

const UNREACHED: Reach = { connected: false, environmentId: null, link: 0 }

/**
 * The list of `sessionId`'s pictures, read under the opening named by `token`.
 *
 * `running` is true while the host says the opening is open: a session that has ended or been
 * closed, or an opening that is not made yet, lists nothing and holds nothing.
 */
export function useSessionImages({
  sessionId,
  token,
  running
}: {
  readonly sessionId: string
  readonly token: string | null
  readonly running: boolean
}): SessionImages {
  const { port } = useApp()
  const [listing, setListing] = useState<Listing>(NO_LISTING)
  const [open, setOpen] = useState(false)
  const [reach, setReach] = useState<Reach>(UNREACHED)
  const held = useRef<Listing>(NO_LISTING)

  // The connection the page is on, as the connection's own feed says.
  useEffect(
    () =>
      port.watchConnection(
        (state: ConnectionState) => {
          setReach({ connected: state.connected, environmentId: state.environment_id, link: state.link })
        },
        () => {
          setReach(UNREACHED)
        }
      ),
    [port]
  )

  // What this screen is reading under: the connection and the opening, or none while either is
  // missing. A request names it, and a reply is kept only where it is still the one.
  const generation =
    running && reach.connected && token !== null ? `${String(reach.link)}:${token}` : null
  const from: ListedFrom = { environmentId: reach.environmentId, sessionId }
  const now = useRef({ generation, from })
  const next = useRef<(ask: PageAsk) => void>(() => undefined)

  const keep = useCallback((kept: Listing) => {
    held.current = kept
    setListing(kept)
  }, [])

  // What a reply is held against is what the page stands on when the reply comes, not when it was
  // asked for.
  useEffect(() => {
    now.current = { generation, from: { environmentId: reach.environmentId, sessionId } }
    next.current = (ask: PageAsk) => {
      void port
        .sessionImages({ session_id: sessionId, after: ask.after }, token ?? undefined)
        .then(
          (reading): PageReply =>
            reading.state === 'served'
              ? { state: 'served', list: reading.list }
              : { state: 'not_served' },
          (failure: unknown): PageReply => ({ state: 'failed', words: failureWords(failure) })
        )
        .then((answer) => {
          const before = held.current
          const after = settle(
            before,
            ask,
            { generation: now.current.generation ?? '' },
            answer,
            now.current.from
          )
          if (after === before) return
          keep(after)
          // The next page of the attempt is asked under the attempt as the answer left it.
          if (after.next !== null && now.current.generation !== null) {
            next.current(askFor(after, now.current.generation, after.next))
          }
        })
    }
  })

  const again = useCallback(() => {
    const standing = now.current.generation
    if (standing === null) return
    const started = begin(held.current)
    keep(started)
    next.current(askFor(started, standing, null))
  }, [keep])

  // Another session starts from nothing.
  useEffect(() => {
    return () => {
      keep(clear(held.current))
    }
  }, [sessionId, keep])

  // The session is over, or the connection ended: nothing is held.
  useEffect(() => {
    if (generation === null && held.current.status !== 'idle') keep(clear(held.current))
  }, [generation, keep])

  // The list is open: it is read when it is opened and again under a new connection or opening.
  useEffect(() => {
    if (open && generation !== null) again()
  }, [open, generation, again])

  return { listing, open, setOpen, again }
}
