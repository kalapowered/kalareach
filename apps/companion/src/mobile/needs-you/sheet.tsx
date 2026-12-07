/**
 * The sheet in which one request is answered.
 *
 * It holds ONE request still. The sheet chooses the request when it first reads what the session
 * waits on, and keeps it: the list of requests is read again while the sheet is open, and a request
 * that arrives, or one that leaves, never changes what the buttons answer. When the request it holds
 * has ended, because it was answered or because the host closed it, the sheet says so, and only then
 * offers the next one. The buttons lock while an answer is on its way (the cards it draws own that
 * lock), so a second press sends no second answer.
 */

import { useCallback, useEffect, useRef, useState, type ReactNode } from 'react'

import { Button, Sheet } from '../../components/ui'
import { ApprovalRequests } from '../../views/Approvals'
import { QuestionRequests } from '../../views/Questions'
import { whoAsks, type CardFacts } from './cards'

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
  const sessionId = facts?.entry.row.item.session_id ?? null
  return (
    <Sheet
      open={facts !== null}
      title={facts?.session ?? ''}
      description={facts === null ? undefined : whoAsks(facts)}
      closeLabel="Close item"
      // The decisions are at the foot of the body, above a footer that only opens the session: a
      // message in a row under the body would take its foot from view, so it is drawn above it.
      messageAt="head"
      onClose={onClose}
      footer={
        sessionId === null ? null : (
          <Button
            tone="quiet"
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
      {facts !== null && sessionId !== null ? (
        <Request
          // One request at a time, and none carried over from the item before it.
          key={`${facts.entry.host.reference ?? 'in-use'}:${facts.entry.row.item.key}`}
          facts={facts}
          sessionId={sessionId}
          onClose={onClose}
          onAnswered={onAnswered}
          onOpenTerminal={onOpenTerminal}
        />
      ) : null}
    </Sheet>
  )
}

/** The body of the sheet: the request it holds, and what stands in for it when it has ended. */
function Request({
  facts,
  sessionId,
  onClose,
  onAnswered,
  onOpenTerminal
}: {
  readonly facts: CardFacts
  readonly sessionId: string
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

  const onListed = useCallback((ids: readonly string[]) => {
    setListed(ids)
    const current = heldNow.current
    if (current === null) {
      // The first read chooses the request. Later reads never choose another.
      const first = ids[0]
      if (first !== undefined) {
        heldNow.current = first
        setHeld(first)
      }
    } else if (!ids.includes(current)) {
      setEnded(true)
    }
  }, [])

  const next = () => {
    const following = listed?.[0] ?? null
    heldNow.current = following
    setHeld(following)
    setEnded(false)
  }

  // Nothing is left to answer here: the sheet has done its work.
  const nothingLeft = ended && listed !== null && listed.length === 0
  useEffect(() => {
    if (nothingLeft) onClose()
  }, [nothingLeft, onClose])

  const pin = { id: held, onListed }
  const terminal =
    onOpenTerminal === undefined
      ? undefined
      : () => {
          onClose()
          onOpenTerminal(sessionId)
        }
  const position = held === null || listed === null ? -1 : listed.indexOf(held)

  return (
    <div className="nu-sheet" data-testid="needs-you-sheet">
      {position >= 0 && listed !== null && listed.length > 1 ? (
        <p className="nu-step small muted" data-testid="needs-you-step">
          Request {position + 1} of {listed.length}
        </p>
      ) : null}
      {ended ? (
        <div className="nu-ended" role="status" data-testid="needs-you-ended">
          <p>This request is no longer waiting.</p>
          {listed !== null && listed.length > 0 ? (
            <Button onClick={next}>
              {listed.length === 1 ? 'Next request' : `Next request (${listed.length} more)`}
            </Button>
          ) : null}
        </div>
      ) : null}
      {listed !== null && listed.length === 0 && held === null ? (
        <div className="nu-nothing" data-testid="needs-you-nothing">
          <p>{facts.entry.row.title}</p>
          {terminal === undefined ? null : <Button onClick={terminal}>Open terminal</Button>}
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
