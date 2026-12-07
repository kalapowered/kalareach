/**
 * The sheet in which one request is answered.
 *
 * It holds ONE request still. The sheet chooses the request when it first reads what the session
 * waits on, and keeps it: the list of requests is read again while the sheet is open, and a request
 * that arrives, or one that leaves, never changes what the buttons answer. When the request it holds
 * has ended, because it was answered or because the host closed it, the sheet says so and stays, and
 * only a press of "Next request" shows another. The buttons lock while an answer is on its way, and
 * an answered request stays locked until a read no longer lists it; the lock is the sheet's own, so
 * closing the sheet and opening it again frees nothing.
 */

import { useCallback, useEffect, useRef, useState, type ReactNode } from 'react'

import { Button, Sheet } from '../../components/ui'
import { ApprovalRequests } from '../../views/Approvals'
import { QuestionRequests } from '../../views/Questions'
import type { CardFacts } from './cards'

/** The item a sheet is for, as the list keys it. */
function keyOf(facts: CardFacts): string {
  return `${facts.entry.host.reference ?? 'in-use'}:${facts.entry.row.item.key}`
}

/** The sheet for one waiting item, shut while there is none. */
export function AnswerSheet({
  facts,
  onClose,
  onAnswered,
  onOpenSession,
  onOpenTerminal
}: {
  readonly facts: CardFacts | null
  readonly onClose: () => void
  /** Called once an answer has been taken, so the list can be read again. */
  readonly onAnswered: () => void
  readonly onOpenSession: (sessionId: string) => void
  /** Given, the sheet offers the session's terminal where the request cannot be answered here. */
  readonly onOpenTerminal?: (sessionId: string) => void
}): ReactNode {
  // The last item stays drawn, out of reach, while the sheet leaves: a sheet that emptied as it went
  // would change its height under the finger that dismissed it.
  const [last, setLast] = useState<CardFacts | null>(facts)
  if (facts !== null && (last === null || keyOf(last) !== keyOf(facts))) setLast(facts)
  const shown = facts ?? last
  const sessionId = shown?.entry.row.item.session_id ?? null
  const key = shown === null ? null : keyOf(shown)

  // The requests whose answer is on its way or was taken, by the session that lists them. The lock is
  // kept here, above the request, so that it outlives the sheet's closing.
  const [locked, setLocked] = useState<ReadonlyMap<string, string>>(() => new Map())
  const lock = useCallback((id: string, session: string) => {
    setLocked((held) => (held.get(id) === session ? held : new Map(held).set(id, session)))
  }, [])
  const unlock = useCallback((id: string) => {
    setLocked((held) => {
      if (!held.has(id)) return held
      const next = new Map(held)
      next.delete(id)
      return next
    })
  }, [])
  // A read that no longer lists a locked request of its session has dropped it.
  const drop = useCallback((session: string, listed: readonly string[]) => {
    setLocked((held) => {
      let next: Map<string, string> | null = null
      for (const [id, owner] of held) {
        if (owner !== session || listed.includes(id)) continue
        next ??= new Map(held)
        next.delete(id)
      }
      return next ?? held
    })
  }, [])

  // Who asked the request that is drawn, as the request says it, for the sheet's header.
  const [named, setNamed] = useState<{ readonly key: string; readonly name: string | null } | null>(null)
  const askedBy = useCallback((forKey: string, name: string | null) => {
    setNamed((held) => (held?.key === forKey && held.name === name ? held : { key: forKey, name }))
  }, [])
  const asker = named !== null && named.key === key ? named.name : null

  return (
    <Sheet
      open={facts !== null}
      title={shown?.session ?? ''}
      description={shown === null ? undefined : asker === null ? shown.computer : `${asker} · ${shown.computer}`}
      closeLabel="Close item"
      // The decisions are at the foot of the body, above a footer that only opens the session: a
      // message in a row under the body would take its foot from view, so it is drawn above it.
      messageAt="head"
      onClose={onClose}
      footer={
        sessionId === null ? null : (
          <Button
            tone="quiet"
            disabled={facts === null}
            onClick={() => {
              onClose()
              onOpenSession(sessionId)
            }}
          >
            Open the session
          </Button>
        )
      }
    >
      {shown !== null && sessionId !== null && key !== null ? (
        // The body that is leaving cannot be reached.
        <div inert={facts === null}>
          <Request
            // One request at a time, and none carried over from the item before it.
            key={key}
            facts={shown}
            sessionId={sessionId}
            itemKey={key}
            locked={locked}
            lock={lock}
            unlock={unlock}
            drop={drop}
            askedBy={askedBy}
            onClose={onClose}
            onAnswered={onAnswered}
            onOpenTerminal={onOpenTerminal}
          />
        </div>
      ) : null}
    </Sheet>
  )
}

/** The body of the sheet: the request it holds, and what stands in for it when it has ended. */
function Request({
  facts,
  sessionId,
  itemKey,
  locked,
  lock,
  unlock,
  drop,
  askedBy,
  onClose,
  onAnswered,
  onOpenTerminal
}: {
  readonly facts: CardFacts
  readonly sessionId: string
  readonly itemKey: string
  readonly locked: ReadonlyMap<string, string>
  readonly lock: (id: string, session: string) => void
  readonly unlock: (id: string) => void
  readonly drop: (session: string, listed: readonly string[]) => void
  readonly askedBy: (itemKey: string, name: string | null) => void
  readonly onClose: () => void
  readonly onAnswered: () => void
  readonly onOpenTerminal?: (sessionId: string) => void
}): ReactNode {
  const asksApproval = facts.entry.row.item.rule === 'attention.pending_approval'
  // The request the sheet holds, and what the last read of the session listed.
  const [held, setHeld] = useState<string | null>(null)
  const [listed, setListed] = useState<readonly string[] | null>(null)
  const [ended, setEnded] = useState(false)
  const heldNow = useRef<string | null>(null)
  const firstRead = useRef(true)
  const body = useRef<HTMLDivElement | null>(null)
  const headingNext = useRef(false)

  const onListed = useCallback(
    (ids: readonly string[]) => {
      drop(sessionId, ids)
      setListed(ids)
      if (firstRead.current) {
        // The first read chooses the request, and only the first. A request that arrives after an
        // empty first read waits for "Next request".
        firstRead.current = false
        const first = ids[0]
        if (first !== undefined) {
          heldNow.current = first
          setHeld(first)
        }
      } else if (heldNow.current !== null) {
        // The held request is no longer waiting, or it is back.
        setEnded(!ids.includes(heldNow.current))
      }
    },
    [drop, sessionId]
  )

  const onAsker = useCallback(
    (name: string | null) => {
      askedBy(itemKey, name)
    },
    [askedBy, itemKey]
  )

  const next = () => {
    const following = listed?.[0] ?? null
    heldNow.current = following
    headingNext.current = following !== null
    setHeld(following)
    setEnded(false)
  }

  // After "Next request" the focus goes to the new request's heading; after a request ends it goes to
  // "Next request", or to Close where nothing is left, so a keyboard or a screen reader is never left
  // on a control that has gone.
  useEffect(() => {
    if (!headingNext.current || held === null) return
    headingNext.current = false
    const heading =
      body.current?.querySelector<HTMLElement>('[data-testid="approval"] h3, [data-testid="question-text"]') ??
      null
    if (heading !== null) {
      heading.tabIndex = -1
      heading.focus()
    }
  }, [held])
  const stands = held === null ? listed !== null : ended
  useEffect(() => {
    if (!stands) return
    const root = body.current
    const active = document.activeElement
    if (root === null || (active !== null && active !== document.body && !root.contains(active))) return
    root.querySelector<HTMLElement>('[data-nu-focus]')?.focus()
  }, [stands, held])

  const pin = {
    id: held,
    onListed,
    locked,
    lock: (id: string) => {
      lock(id, sessionId)
    },
    unlock,
    onAsker
  }
  const terminal =
    onOpenTerminal === undefined
      ? undefined
      : () => {
          onClose()
          onOpenTerminal(sessionId)
        }
  const position = held === null || listed === null ? -1 : listed.indexOf(held)
  const more = listed === null ? 0 : listed.length
  const nothingHeld = held === null && listed !== null
  const steps = position >= 0 && more > 1 ? `Request ${position + 1} of ${more}` : null

  return (
    <div className="nu-sheet" data-testid="needs-you-sheet" ref={body}>
      {/* Spoken from the first draw, so a screen reader that hears the sheet open hears what changes. */}
      <div className="visually-hidden" role="status" data-testid="needs-you-live">
        {ended ? 'This request is no longer waiting.' : ''}
      </div>
      {held !== null ? (
        // The line has its height from the first draw, whether it says anything or not: a second
        // request that arrives never moves what stands under it.
        <p className="nu-step small muted" data-testid="needs-you-step" aria-hidden={steps === null}>
          {steps ?? ' '}
        </p>
      ) : null}
      {ended ? (
        <div className="nu-ended" data-testid="needs-you-ended">
          <p>This request is no longer waiting.</p>
          {more > 0 ? (
            <Button data-nu-focus="" onClick={next}>
              {more === 1 ? 'Next request' : `Next request (${more} more)`}
            </Button>
          ) : (
            <Button data-nu-focus="" onClick={onClose}>
              Close
            </Button>
          )}
        </div>
      ) : null}
      {nothingHeld ? (
        <div className="nu-nothing" data-testid="needs-you-nothing">
          <p>{facts.entry.row.title}</p>
          {more > 0 ? (
            <Button data-nu-focus="" onClick={next}>
              {more === 1 ? 'Next request' : `Next request (${more} more)`}
            </Button>
          ) : (
            <>
              {terminal === undefined ? null : <Button onClick={terminal}>Open terminal</Button>}
              <Button data-nu-focus="" tone="quiet" onClick={onClose}>
                Close
              </Button>
            </>
          )}
        </div>
      ) : null}
      {asksApproval ? (
        <ApprovalRequests sessionId={sessionId} pin={pin} onAnswered={onAnswered} openTerminal={terminal} />
      ) : (
        <QuestionRequests sessionId={sessionId} pin={pin} onAnswered={onAnswered} />
      )}
    </div>
  )
}
