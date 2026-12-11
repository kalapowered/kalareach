/**
 * The body of the sheet for a quiet item that asks this phone to open a link.
 *
 * It holds ONE item still, as the sheet holds one request: the item is chosen at the first read of the
 * session and kept, the others wait behind "Next request", and an item that leaves, because it was
 * opened, dismissed or ended by the computer, is said to have left. The page never holds the address. It
 * draws the facts that native code gives (`linkItemView`): the whole host with its registrable domain
 * marked from the span the facts give, the port when there is one, the path's shortened form, and one
 * line. Nothing of an address is kept in the page's stored data, and an open or a dismissal is not a
 * submission.
 *
 * "Open" is the one guarded answer, and the guard is the sheet's own (`press.ts`, `settle.ts`): its
 * clock starts again when the sheet comes to rest, when the facts arrive and when the application
 * returns to the foreground; a press needs the line of the host whole in view with it, above the block
 * that holds Open, at its start and at its release; and the control is locked while an open runs. "Dismiss" ends the item. Nothing here
 * ever draws the address as a link.
 */

import { useCallback, useEffect, useRef, useState, type ReactNode } from 'react'
import { createPortal } from 'react-dom'

import { AGENT_READ_CADENCE_MS } from '../../app/agent'
import { readOnCadence } from '../../app/cadence'
import { useApp } from '../../app/state'
import { Button, CommitButton } from '../../components/ui'
import { failureMessage, type LinkFacts, type LinkRefusal } from '../../host/port'
import {
  afterRefusal,
  CANNOT_OPEN,
  DISMISSED,
  hostParts,
  NO_LONGER_WAITING,
  OPENED,
  OPENED_NOT_ENDED,
  refusalWords
} from '../../model/link-item'
import { ask } from '../model/call'
import { useBlockFit } from './fit'
import { refusalsOf, usePressGuard } from './press'
import { useSettling } from './settle'
import { useForegroundReturns, useMotionEnds, useRoomChanges, useTextSize } from './stand'
import { useAnswerWatch } from './watch'

/**
 * The sheet's one line. It never says that the computer asks, nor who: any program of the session can
 * run the helper that raises the item. It says nothing of what Open does on this platform.
 */
const ASKS = 'A program in this session asks to open this address on this phone.'

/** One pending item of the session, as the last read listed it. */
interface Listed {
  readonly id: string
  readonly revision: string
}

/** What the view of the held item came to: facts, the word that its address was handed over once already, a refusal, or a failure. */
type Seen =
  | { readonly kind: 'facts'; readonly facts: LinkFacts }
  | { readonly kind: 'consumed' }
  | { readonly kind: 'refused'; readonly refusal: LinkRefusal }
  | { readonly kind: 'failed'; readonly words: string }

/** What became of the held item after a press: it left, it was opened and not ended, or a sentence. */
interface Said {
  readonly id: string
  readonly kind: 'left' | 'kept' | 'words'
  readonly words: string
}

/** Draws `node` in its place in the sheet's foot, or where it stands where the sheet has made no foot yet. */
function inFoot(slot: HTMLElement | null, node: ReactNode): ReactNode {
  return slot === null ? node : createPortal(node, slot)
}

export function LinkRequest({
  open,
  opens,
  sessionId,
  pair,
  lineSlot,
  onClose,
  onAnswered
}: {
  /** Whether the sheet is open; while it leaves or is shut, the part that stays drawn watches nothing. */
  readonly open: boolean
  /** How many times the sheet has been opened. */
  readonly opens: number
  readonly sessionId: string
  /** Where Open and, under it, Dismiss are drawn, in the sheet's foot. */
  readonly pair: HTMLElement | null
  /** Where the line of a refused press is drawn, at the end of the foot. */
  readonly lineSlot: HTMLElement | null
  readonly onClose: () => void
  /** Called once an item has left, so the list can be read again. */
  readonly onAnswered: () => void
}): ReactNode {
  const { port } = useApp()
  const [listed, setListed] = useState<readonly Listed[] | null>(null)
  const [readFailure, setReadFailure] = useState<string | null>(null)
  const [held, setHeld] = useState<string | null>(null)
  const firstRead = useRef(true)
  const body = useRef<HTMLDivElement | null>(null)
  const readAgain = useRef<() => void>(() => undefined)
  // Whether the next read of the list should look at the held item again: its view failed.
  const wantsAnother = useRef(false)
  const [retry, setRetry] = useState(0)
  const [seen, setSeen] = useState<{ readonly key: string; readonly what: Seen } | null>(null)
  const [arrivals, setArrivals] = useState(0)
  const [said, setSaid] = useState<Said | null>(null)
  const [running, setRunning] = useState(false)
  const opening = useRef(false)
  const dismissal = useRef(false)
  const [dismissing, setDismissing] = useState(false)
  const [refusals, setRefusals] = useState(0)

  // The pending items of the session: read at the first drawing and again while the sheet is shown.
  useEffect(() => {
    let alive = true
    const read = (): Promise<void> =>
      ask(() => port.questionRead({ session_id: sessionId, question_id: null, include_resolved: false }))
        .then((result) => {
          if (!alive) return
          const items = result.questions
            .filter((each) => each.kind === 'item' && each.state === 'pending')
            .map((each) => ({ id: each.question_id, revision: each.revision }))
          setReadFailure(null)
          setListed(items)
          if (firstRead.current) {
            // The first read chooses the item, and only the first: an item that arrives later waits
            // for "Next request".
            firstRead.current = false
            const first = items[0]
            if (first !== undefined) setHeld(first.id)
          }
          if (wantsAnother.current) setRetry((count) => count + 1)
        })
        .catch((failure: unknown) => {
          if (alive) setReadFailure(failureMessage(failure))
        })
    const cadence = readOnCadence(read, AGENT_READ_CADENCE_MS)
    readAgain.current = cadence.now
    cadence.now()
    return () => {
      alive = false
      readAgain.current = () => undefined
      cadence.stop()
    }
  }, [port, sessionId])

  const heldItem = held === null || listed === null ? null : (listed.find((each) => each.id === held) ?? null)
  const revision = heldItem?.revision ?? null
  const viewKey = held === null || revision === null ? null : `${held}@${revision}`
  const returns = useForegroundReturns()

  // What the phone offers of the held item: read when the item or its revision changes, when the
  // application returns to the foreground, and again after a read that failed or a link that changed.
  useEffect(() => {
    if (held === null || revision === null || viewKey === null) return
    let alive = true
    const params = { session_id: sessionId, question_id: held, expected_revision: revision }
    void ask(() => port.linkItemView(params))
      .then((answer): Seen => {
        if (answer.outcome === 'facts') return { kind: 'facts', facts: answer.facts }
        if (answer.outcome === 'consumed') return { kind: 'consumed' }
        return { kind: 'refused', refusal: answer.refusal }
      })
      .catch((failure: unknown): Seen => ({ kind: 'failed', words: failureMessage(failure) }))
      .then((what) => {
        if (!alive) return
        wantsAnother.current =
          what.kind === 'failed' || (what.kind === 'refused' && what.refusal.kind === 'unreachable')
        setSeen({ key: viewKey, what })
        setArrivals((count) => count + 1)
      })
    return () => {
      alive = false
    }
  }, [port, sessionId, held, revision, viewKey, retry, returns])

  const view = seen !== null && seen.key === viewKey ? seen.what : null
  const heldSaid = said !== null && said.id === held ? said : null
  const parts = view?.kind === 'facts' ? hostParts(view.facts) : null
  const goneByView = view?.kind === 'refused' && afterRefusal(view.refusal.kind) === 'gone'
  const ended = (held !== null && listed !== null && heldItem === null) || heldSaid?.kind === 'left' || goneByView
  const openable =
    !ended && parts !== null && view?.kind === 'facts' && (heldSaid === null || heldSaid.kind === 'words')

  const textSize = useTextSize()
  const fit = useBlockFit(body, held, opens, textSize)
  const motionEnds = useMotionEnds(body)
  const roomChanges = useRoomChanges()
  // The one list of what starts the clock of Open again, each cause on a line of its own: a press that
  // began before the last of them opens nothing.
  const { settled, takes } = useSettling([
    motionEnds, // (a) the sheet's opening motion has ended (with reduced motion: the first drawing)
    held, // (b) another item is under the sheet
    arrivals, // (c) the facts have arrived, or arrived again
    returns, // (d) the application has come back to the foreground
    fit, // (e) the block that commits fits the room, or goes by with the item
    roomChanges, // (f) the room that a person sees has changed
    opens, // (g) the sheet has been opened again, also while it was leaving
    textSize, // (h) the size of the text has changed
    refusals, // (i) a press was refused: the parts are brought into view and must stand still again
    running, // (j) an open has begun or ended
    openable // (k) Open is back after it was away
  ])
  const refused = useCallback(() => {
    setRefusals((count) => count + 1)
  }, [])
  const watch = useAnswerWatch(body, open)
  const takesOpen = useCallback(
    (began: number, answer: string) => takes(began) && watch.quiet(began, answer),
    [takes, watch]
  )
  const { guard, line: refusedLine } = usePressGuard({
    request: held,
    kind: 'link',
    takes: takesOpen,
    onRefused: refused,
    canOpenTerminal: false
  })

  /** What a refusal of a press comes to: the item leaves, its facts are read again, or it stays. */
  const refusedBy = (id: string, refusal: LinkRefusal) => {
    const how = afterRefusal(refusal.kind)
    if (how === 'gone') {
      setSaid({ id, kind: 'left', words: NO_LONGER_WAITING })
      onAnswered()
      readAgain.current()
      return
    }
    setSaid({ id, kind: 'words', words: refusalWords(refusal.kind) })
    if (how === 'again') setRetry((count) => count + 1)
  }

  const openIt = (link: LinkFacts) => {
    // The lock is set before the press returns: a second press while an open runs opens nothing, and
    // nothing opens while a dismissal runs.
    if (opening.current || dismissal.current || held === null) return
    opening.current = true
    setRunning(true)
    const id = held
    void ask(() =>
      port.linkItemOpen({
        session_id: sessionId,
        question_id: id,
        expected_revision: link.revision,
        drawn: link.drawn
      })
    )
      .then((answer) => {
        if (answer.outcome === 'refused') {
          refusedBy(id, answer.refusal)
        } else if (answer.ended) {
          setSaid({ id, kind: 'left', words: OPENED })
          onAnswered()
          readAgain.current()
        } else {
          // The platform took the address and the computer's end of the item is not confirmed: the card
          // stays with Dismiss, and nothing opens again.
          setSaid({ id, kind: 'kept', words: OPENED_NOT_ENDED })
        }
      })
      .catch((failure: unknown) => {
        setSaid({ id, kind: 'words', words: failureMessage(failure) })
      })
      .finally(() => {
        opening.current = false
        setRunning(false)
      })
  }

  const dismissIt = () => {
    if (held === null || revision === null || opening.current || dismissal.current) return
    const id = held
    dismissal.current = true
    setDismissing(true)
    void ask(() => port.linkItemDismiss({ session_id: sessionId, question_id: id, expected_revision: revision }))
      .then((answer) => {
        if (answer.outcome === 'refused') {
          refusedBy(id, answer.refusal)
          return
        }
        setSaid({ id, kind: 'left', words: DISMISSED })
        onAnswered()
        readAgain.current()
      })
      .catch((failure: unknown) => {
        setSaid({ id, kind: 'words', words: failureMessage(failure) })
      })
      .finally(() => {
        dismissal.current = false
        setDismissing(false)
      })
  }

  const next = () => {
    const following = listed?.find((each) => each.id !== held) ?? null
    setHeld(following === null ? null : following.id)
  }

  const position = held === null || listed === null ? -1 : listed.findIndex((each) => each.id === held)
  const more = listed === null ? 0 : listed.length
  const steps = position >= 0 && more > 1 ? `Request ${String(position + 1)} of ${String(more)}` : null
  const others = listed === null ? 0 : listed.filter((each) => each.id !== held).length
  const nothingHeld = held === null && listed !== null

  // The sentence under what is drawn: what a press came to, the item's own refusal, a failed read, or, for an
  // item whose address was handed over already, the words of an open that the computer did not confirm.
  const sentence =
    heldSaid !== null && heldSaid.kind !== 'left'
      ? heldSaid.words
      : view?.kind === 'consumed'
        ? OPENED_NOT_ENDED
        : view?.kind === 'refused'
          ? refusalWords(view.refusal.kind)
          : view?.kind === 'failed'
            ? view.words
            : view?.kind === 'facts' && parts === null
              ? CANNOT_OPEN
              : null
  const endedWords = heldSaid?.kind === 'left' ? heldSaid.words : NO_LONGER_WAITING
  const spoken = ended ? endedWords : (refusedLine?.words ?? sentence ?? '')

  const showsHost = !ended && view?.kind === 'facts' && parts !== null
  const link = view?.kind === 'facts' ? view.facts : null

  return (
    <div
      className="nu-sheet nu-link"
      data-testid="needs-you-sheet"
      data-item="link"
      data-fit={fit}
      data-settled={String(settled)}
      ref={body}
    >
      {/* Spoken from the first draw, so a screen reader that hears the sheet open hears what changes. */}
      <div className="visually-hidden" role="status" data-testid="needs-you-live">
        {spoken}
      </div>
      {lineSlot === null
        ? null
        : createPortal(
            <>
              {refusalsOf('link', false).map((each) => (
                <p key={each.words} className="nu-foot-line-unseen" aria-hidden="true" inert>
                  {each.words}
                </p>
              ))}
              {refusedLine === null ? null : <p data-testid="needs-you-refused">{refusedLine.words}</p>}
            </>,
            lineSlot
          )}
      {steps === null ? null : (
        <p className="nu-step small muted" data-testid="needs-you-step">
          {steps}
        </p>
      )}
      {readFailure !== null && listed === null ? <p data-testid="link-failed">{readFailure}</p> : null}
      {ended ? (
        <div className="nu-ended" data-testid="needs-you-ended">
          <p>{endedWords}</p>
          {others > 0 ? (
            <Button data-nu-focus="" onClick={next}>
              {others === 1 ? 'Next request' : `Next request (${String(others)} more)`}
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
          <p>{NO_LONGER_WAITING}</p>
          <Button data-nu-focus="" tone="quiet" onClick={onClose}>
            Close
          </Button>
        </div>
      ) : null}
      {showsHost && parts !== null && link !== null ? (
        <div className="nu-link-item" data-testid="link-item">
          {/* The line comes first, so that nothing but the address and the path stands between the line
              of the host, which a press on Open needs whole in view, and the foot. */}
          <p className="nu-link-asks muted">{ASKS}</p>
          {/* Plain text, never a link: nothing here opens by a tap on the address, and a long press has
              no link to offer. The domain is marked by the facts' span; the page marks it and never
              works out a domain. */}
          <p className="nu-link-host" data-testid="link-host">
            <span>{parts.before}</span>
            <strong className="nu-link-domain" data-testid="link-domain">
              {parts.domain}
            </strong>
            <span>{parts.after}</span>
            {link.port === null ? null : <span>{`:${String(link.port)}`}</span>}
          </p>
          {link.path === '/' || link.path === '' ? null : (
            <p className="nu-link-path" data-testid="link-path">
              {link.path}
            </p>
          )}
        </div>
      ) : null}
      {ended || sentence === null ? null : (
        <p className="nu-link-said" data-testid="link-said">
          {sentence}
        </p>
      )}
      {/* The foot: Open, the one answer that commits, with Dismiss under it. Both stand in the block's one
          place for the answer that commits, so that nothing but Open lies between the address and the
          press that it guards. */}
      {inFoot(
        pair,
        heldItem === null || ended ? null : (
          <div className="nu-link-foot">
            {openable && link !== null ? (
              <div className="question-send">
                <CommitButton
                  tone="primary"
                  data-testid="link-open"
                  guard={guard}
                  disabled={running || dismissing}
                  onCommit={() => {
                    openIt(link)
                  }}
                >
                  Open
                </CommitButton>
              </div>
            ) : null}
            <div className="nu-link-quiet">
              <Button
                tone="quiet"
                data-testid="link-dismiss"
                disabled={running || dismissing}
                onClick={dismissIt}
              >
                Dismiss
              </Button>
            </div>
          </div>
        )
      )}
    </div>
  )
}
