/**
 * The sheet in which one request is answered.
 *
 * It holds ONE request still. The sheet chooses the request when it first reads what the session
 * waits on, and keeps it: the list of requests is read again while the sheet is open, and a request
 * that arrives, or one that leaves, never changes what the buttons answer. When the request it holds
 * has ended, because it was answered or because the host closed it, the sheet says so and stays, and
 * only a press of "Next request" shows another. The buttons lock while an answer is on its way, and
 * an answered request stays locked until a read no longer lists it; the locks are the window's own,
 * so closing the sheet, or leaving the place, frees nothing.
 *
 * The sheet is one column with one scroll. Above the scroll's own part stands the grip; the head's
 * words (who asks, whole), the request and the way to the session go by in the scroll; and the block
 * that commits ends the column: the safety sentence, the other answers, the refusal and the allowing
 * answer of an approval, or "Send answer" of a question, then a line that says why a press sent
 * nothing. The request draws its answers into that block, so that they keep their state and their
 * locks where the request keeps them.
 *
 * The sheet measures the block's own height against the room that the screen leaves it, less what must
 * stand above the block for the request's first line to be whole as the sheet opens: the grip, the head,
 * the count line of a request among several as drawn when the sheet takes its form, and that line
 * (`useBlockFit`). It decides when the request is first drawn and again only when the request, an opening,
 * the head, the block, the room or the text size changes: a notice that comes above the request later
 * never moves the block. It says so as
 * `data-fit` on the request. Where the block fits, it stands at the sheet's lower edge and the scroll
 * goes by above it; where it does not, it is the last part of the scroll, after the request, with the
 * sentence sticking at the top edge of what is seen while an answer of the block is in view. The
 * block has the same rectangle in both states, so the measure never changes at one size. Where a reviewed
 * table names the request's package and method, the allowing answer takes the look's primary button
 * only where the block fits; where it does not, it and the refusal take one default look. The focus
 * never opens on an allowing answer.
 *
 * An answer takes a press only when the room the person sees shows it whole with what it needs, and
 * when what it stands in has stood still (`press.ts`, `settle.ts`); a press that is refused sends
 * nothing, now or later, and the block says so in a line of its own. While a field of the request has
 * the focus, the line that holds the caret is kept inside the part of the scroll that is seen.
 */

import { useCallback, useEffect, useRef, useState, type ReactNode, type RefObject } from 'react'
import { createPortal } from 'react-dom'

import { useApp } from '../../app/state'
import type { Frame } from '../../components/resting'
import { Button, Sheet } from '../../components/ui'
import { prefersReducedMotion } from '../../motion'
import { ApprovalRequests } from '../../views/Approvals'
import { QuestionRequests } from '../../views/Questions'
import { chooseEmphasis } from '../approval-emphasis/choose'
import type { CardFacts } from './cards'
import { useBlockFit } from './fit'
import { useKeptAnswerLocks, type LockBook, type LockState } from './locks'
import { refusalsOf, usePressGuard, type RefusedLine } from './press'
import { seenRoom } from './room'
import { useSettling } from './settle'
import { useAnswerWatch } from './watch'

/** What stands under a request while its answer is on its way. */
const ON_ITS_WAY = 'Your answer is on its way.'

/** What stands under a request whose answer the host cannot account for. */
const MAY_HAVE_ARRIVED =
  'Your answer may have reached the host. This request stays locked until the host confirms what happened.'

/** What stands under a request whose answer is kept on this phone, and where it is reviewed. */
const KEPT_HERE =
  'A copy of your answer is kept on this phone. The host has not confirmed it. Review it under Answers kept on this device.'

/** What stands under a request that the host did not take the answer to. */
const NOT_TAKEN = 'The host did not take your answer. You can answer again.'

/** What stands under a request whose kept copy was discarded. */
const COPY_GONE = 'The saved copy is gone. The host still lists this request.'

/** What stands under a request whose answer the host took, before the list shows it gone. */
const HOST_TOOK = 'The host took your answer.'

/** The line for each state of an answer. */
const WORDS: Record<LockState, string> = {
  sending: ON_ITS_WAY,
  unsure: MAY_HAVE_ARRIVED,
  kept: KEPT_HERE,
  refused: NOT_TAKEN,
  discarded: COPY_GONE,
  taken: HOST_TOOK
}

/** The item a sheet is for, as the list keys it. */
function keyOf(facts: CardFacts): string {
  return `${facts.computerKey}:${facts.entry.row.item.key}`
}

/** The kinds of input that a person types a line into. */
const TYPED_INPUTS = new Set(['text', 'search', 'url', 'email', 'tel', 'number', 'password'])

/** The field that an event's target is, where it is one that a person types in. */
function typedFieldOf(target: EventTarget | null): HTMLTextAreaElement | HTMLInputElement | null {
  if (target instanceof HTMLTextAreaElement) return target
  if (target instanceof HTMLInputElement && TYPED_INPUTS.has(target.type)) return target
  return null
}

/** The style that sets a field's text, which a copy of its words must share to wrap where it wraps. */
const TEXT_STYLE = [
  'font-family',
  'font-size',
  'font-weight',
  'font-style',
  'letter-spacing',
  'word-spacing',
  'line-height',
  'text-indent',
  'text-transform',
  'tab-size',
  'padding-top',
  'padding-right',
  'padding-bottom',
  'padding-left'
] as const

/**
 * Where the line of a field that holds the caret stands on the screen. A field of one line is its own
 * line. In a field of several, the WHOLE text is set in a copy of the field, wrapped as the field
 * wraps it (a word that does not fit the line before wraps whole, so the words before the caret alone
 * would show a line that the caret is not on), and the line is the one that holds the character after
 * the caret, or the last one before it where none follows on the line.
 */
function caretLine(field: HTMLTextAreaElement | HTMLInputElement): { readonly top: number; readonly bottom: number } {
  const where = field.getBoundingClientRect()
  if (field instanceof HTMLInputElement) return { top: where.top, bottom: where.bottom }
  const style = getComputedStyle(field)
  const border = Number.parseFloat(style.borderTopWidth) || 0
  const padding = Number.parseFloat(style.paddingTop) || 0
  const line = Number.parseFloat(style.lineHeight) || (Number.parseFloat(style.fontSize) || 16) * 1.4
  const copy = document.createElement('div')
  const words = document.createTextNode(field.value)
  for (const name of TEXT_STYLE) copy.style.setProperty(name, style.getPropertyValue(name))
  copy.style.cssText += `;position:absolute;visibility:hidden;left:-9999px;top:0;box-sizing:border-box;width:${String(field.clientWidth)}px;white-space:pre-wrap;overflow-wrap:break-word`
  copy.append(words)
  document.body.append(copy)
  const origin = copy.getBoundingClientRect().top
  // The middle of the first rectangle that the characters from `from` to `to` take, in the copy.
  const middleOf = (from: number, to: number): number | null => {
    const range = document.createRange()
    range.setStart(words, from)
    range.setEnd(words, to)
    const found = Array.from(range.getClientRects()).find((each) => each.height > 0)
    return found === undefined ? null : found.top + found.height / 2 - origin
  }
  const at = Math.min(field.selectionStart ?? field.value.length, field.value.length)
  let middle: number | null = at < field.value.length && field.value[at] !== '\n' ? middleOf(at, at + 1) : null
  // Where no character follows on the caret's line, the last one before it: each line break between
  // that character and the caret is a line further down.
  let breaks = 0
  for (let back = at - 1; middle === null && back >= 0; back -= 1) {
    middle = middleOf(back, back + 1)
    if (field.value[back] === '\n') breaks += 1
  }
  copy.remove()
  // The line's own top, from the middle of a character on it: a character's rectangle is smaller than
  // the line and sits inside it.
  const index = Math.max(0, Math.floor(((middle ?? padding) - padding) / line)) + breaks
  const top = where.top + border + padding + index * line - field.scrollTop
  return { top, bottom: top + line }
}

/**
 * The part of the sheet's scroll that a person sees a field in: the room that they see it in, less the
 * grip that sticks at the sheet's top and, where the block that commits stands at the sheet's lower
 * edge, less that block.
 */
function seenScroll(field: Element, sheet: HTMLElement): Frame {
  const room = seenRoom(field)
  const grip = sheet.querySelector<HTMLElement>(':scope > .sheet-grip')
  const block = sheet.querySelector<HTMLElement>(':scope > .dialog-footer')
  const top = grip === null ? room.top : Math.max(room.top, grip.getBoundingClientRect().bottom)
  const bottom =
    block !== null && getComputedStyle(block).position === 'sticky'
      ? Math.min(room.bottom, block.getBoundingClientRect().top)
      : room.bottom
  return { left: room.left, top, right: room.right, bottom }
}

/**
 * Scrolls `scroller` (the sheet) so that the line of `field` that holds the caret lies inside the part of
 * its scroll that is seen. A line taller than that part is aligned with its top, where the caret's first
 * words are.
 */
function revealCaret(field: HTMLTextAreaElement | HTMLInputElement, scroller: HTMLElement): void {
  const line = caretLine(field)
  const visible = seenScroll(field, scroller)
  let by = 0
  if (line.bottom > visible.bottom) by = line.bottom - visible.bottom
  if (line.top - by < visible.top) by = line.top - visible.top
  // Whole pixels, towards the move, so that an engine that rounds a scroll offset never leaves the
  // line a fraction out of the element's rectangle.
  if (by !== 0) scroller.scrollTop += by > 0 ? Math.ceil(by) : Math.floor(by)
}

/**
 * Whether a software keyboard is up, from the measure that the shell keeps of it: the shell's
 * `useKeyboardInset` writes what the keyboard takes (`--keyboard`) and how far the platform has
 * panned the page (`--pan`) on the document, and Android reports visibility when both viewports shrink.
 */
function useKeyboardUp(): boolean {
  const [up, setUp] = useState(false)
  useEffect(() => {
    const root = document.documentElement
    const read = () => {
      const style = getComputedStyle(root)
      const taken = Number.parseFloat(style.getPropertyValue('--keyboard')) || 0
      const panned = Number.parseFloat(style.getPropertyValue('--pan')) || 0
      setUp(root.hasAttribute('data-native-ime') || taken > panned)
    }
    read()
    const watch = new MutationObserver(read)
    watch.observe(root, { attributes: true, attributeFilter: ['style', 'data-native-ime'] })
    return () => {
      watch.disconnect()
    }
  }, [])
  return up
}

/**
 * How many times the sheet's own motion has ended with the sheet at rest over the screen: its arrival,
 * and again each arrival after a reopen, and each return to rest after a drag. The motion is the
 * sheet's (`data-presentation` on its element reads `here` once it has come to rest). With reduced
 * motion nothing moves by itself, and the first drawing is the arrival: no end is counted.
 */
function useMotionEnds(host: RefObject<HTMLElement | null>): number {
  const [ends, setEnds] = useState(0)
  useEffect(() => {
    const sheet = host.current?.closest<HTMLElement>('.sheet') ?? null
    if (sheet === null || prefersReducedMotion()) return
    const watch = new MutationObserver(() => {
      if (sheet.getAttribute('data-presentation') === 'here') setEnds((count) => count + 1)
    })
    watch.observe(sheet, { attributes: true, attributeFilter: ['data-presentation'] })
    return () => {
      watch.disconnect()
    }
  }, [host])
  return ends
}

/**
 * How many times the room that a person sees has changed: a turn of the phone and a change of the
 * window's or the visual viewport's size, which the keyboard's coming and going also makes.
 */
function useRoomChanges(): number {
  const [changes, setChanges] = useState(0)
  useEffect(() => {
    const changed = () => {
      setChanges((count) => count + 1)
    }
    window.addEventListener('resize', changed)
    window.addEventListener('orientationchange', changed)
    window.visualViewport?.addEventListener('resize', changed)
    return () => {
      window.removeEventListener('resize', changed)
      window.removeEventListener('orientationchange', changed)
      window.visualViewport?.removeEventListener('resize', changed)
    }
  }, [])
  return changes
}

/** The document's font size as it resolves now. */
function documentTextSize(): string {
  return getComputedStyle(document.documentElement).fontSize
}

/**
 * The size of the page's text, as the document's own font size says it: the system's scale is written
 * to the document's style and the browser's own setting moves the size it resolves to, and the window
 * is resized by a browser zoom.
 */
function useTextSize(): string {
  const [size, setSize] = useState(documentTextSize)
  useEffect(() => {
    const changed = () => {
      setSize(documentTextSize())
    }
    const watch = new MutationObserver(changed)
    watch.observe(document.documentElement, { attributes: true, attributeFilter: ['style', 'class'] })
    window.addEventListener('resize', changed)
    return () => {
      watch.disconnect()
      window.removeEventListener('resize', changed)
    }
  }, [])
  return size
}

/** The sheet for one waiting item, shut while there is none. */
export function AnswerSheet({
  facts,
  book,
  onClose,
  onAnswered,
  onOpenSession,
  onOpenTerminal,
  returnTo,
  returnWithin,
  focusWhenGone
}: {
  readonly facts: CardFacts | null
  /** The window's locks: they outlive this sheet and the place that draws it. */
  readonly book: LockBook
  readonly onClose: () => void
  readonly returnTo: RefObject<HTMLElement | null>
  readonly returnWithin: RefObject<HTMLElement | null>
  /** Where focus goes when the original Review is unavailable. */
  readonly focusWhenGone?: () => HTMLElement | null
  /** Called once an answer has been taken, so the list can be read again. */
  readonly onAnswered: () => void
  readonly onOpenSession: (sessionId: string) => void
  /** Given, the sheet offers the session's terminal where the request cannot be answered here. */
  readonly onOpenTerminal?: (sessionId: string) => void
}): ReactNode {
  const { sessions } = useApp()
  // The last item stays drawn, out of reach, while the sheet leaves: a sheet that emptied as it went
  // would change its height under the finger that dismissed it.
  const [last, setLast] = useState<CardFacts | null>(facts)
  if (facts !== null && (last === null || keyOf(last) !== keyOf(facts))) setLast(facts)
  const shown = facts ?? last
  const sessionId = shown?.entry.row.item.session_id ?? null
  const key = shown === null ? null : keyOf(shown)

  // How many times the sheet has been opened. A reopen while the sheet is still leaving keeps the same
  // request and the same answers, so it has to be counted here: the clock of the answers never carries
  // over from the opening before.
  const [opens, setOpens] = useState(facts === null ? 0 : 1)
  const [wasOpen, setWasOpen] = useState(facts !== null)
  if ((facts !== null) !== wasOpen) {
    setWasOpen(facts !== null)
    if (facts !== null) setOpens(opens + 1)
  }

  // An answer kept on this device holds its question's lock only while the copy is kept.
  useKeptAnswerLocks(book)

  // The head's words are held with the request: the session and the computer as the list gave them
  // when the item was drawn, and the asker that the request names. A later read changes none of
  // them while the request is open; a fact that was not known when it was drawn keeps its place in
  // the head and fills once.
  const [head, setHead] = useState<{
    readonly key: string
    readonly session: string
    readonly computer: string
  } | null>(null)
  if (facts !== null) {
    const now = keyOf(facts)
    if (head === null || head.key !== now) {
      setHead({ key: now, session: facts.session, computer: facts.computer })
    } else if ((head.session === '' && facts.session !== '') || (head.computer === '' && facts.computer !== '')) {
      setHead({
        key: now,
        session: head.session === '' ? facts.session : head.session,
        computer: head.computer === '' ? facts.computer : head.computer
      })
    }
  }
  const heldHead = head !== null && head.key === key ? head : null
  const [named, setNamed] = useState<{
    readonly key: string
    readonly request: string | null
    readonly name: string | null
  } | null>(null)
  const askedBy = useCallback((forKey: string, request: string | null, name: string | null) => {
    setNamed((held) =>
      held?.key === forKey && held.request === request && (held.name !== null || name === null)
        ? held
        : { key: forKey, request, name }
    )
  }, [])
  const asker = named !== null && named.key === key ? named.name : null
  const computerName = heldHead?.computer ?? shown?.computer ?? ''

  // The places in the block that the request fills, in order: the sentence, the quiet answers, the
  // answer that commits (the pair, "Send answer").
  const [lead, setLead] = useState<HTMLElement | null>(null)
  const [answers, setAnswers] = useState<HTMLElement | null>(null)
  const [pair, setPair] = useState<HTMLElement | null>(null)
  const [lineSlot, setLineSlot] = useState<HTMLElement | null>(null)

  return (
    <Sheet
      open={facts !== null}
      title={heldHead?.session ?? shown?.session ?? ''}
      description={shown === null ? undefined : asker === null ? computerName : `${asker} · ${computerName}`}
      closeLabel="Close item"
      // The close control is in the header and the answers are in the foot: a message in a row of its
      // own would be squeezed over one or the other where the text is largest, so it is drawn first in
      // the body, which scrolls, and covers nothing.
      messageAt="body"
      returnTo={returnTo}
      returnWithin={returnWithin}
      focusWhenGone={focusWhenGone}
      onClose={onClose}
      footer={
        sessionId === null ? null : (
          // The foot that is leaving cannot be reached, as the body that is leaving cannot.
          <div className="nu-foot" data-testid="needs-you-foot" inert={facts === null}>
            {/* The block's parts, in the order a person reads them: the sentence about what an answer
                allows (it sticks at the top edge of what is seen while an answer of the block is in
                view), the quiet answers, the answer that commits (the refusal and the allowing answer
                of an approval, "Send answer" of a question), and the line that says why a press
                sent nothing, in a room that is always counted. */}
            <div className="nu-foot-lead" ref={setLead} />
            <div className="nu-foot-rows" data-testid="needs-you-foot-rows">
              <div className="nu-foot-flow">
                <div className="nu-foot-answers" ref={setAnswers} />
              </div>
            </div>
            <div className="nu-foot-pair" ref={setPair} />
            <div className="nu-foot-line" data-testid="needs-you-line" ref={setLineSlot} />
          </div>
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
            open={facts !== null}
            opens={opens}
            sessionId={sessionId}
            itemKey={key}
            computer={shown.computerKey}
            book={book}
            lead={lead}
            answers={answers}
            pair={pair}
            lineSlot={lineSlot}
            askedBy={askedBy}
            onClose={onClose}
            onAnswered={onAnswered}
            onOpenTerminal={onOpenTerminal}
          />
          {/* What is not an answer goes by with the request. */}
          <button
            type="button"
            className="text-link nu-open"
            disabled={facts === null}
            onClick={() => {
              onClose()
              // The request is answered in the terminal, so where the session has no agent bound the footer asks
              // for the terminal; where one is bound, the session opens as every session does, on the
              // conversation, which holds the way to the terminal.
              if (onOpenTerminal !== undefined && sessions.get(sessionId).agent.binding === null) {
                onOpenTerminal(sessionId)
              } else {
                onOpenSession(sessionId)
              }
            }}
          >
            Open the session
          </button>
        </div>
      ) : null}
    </Sheet>
  )
}

/**
 * The words of one line that a refused press can leave, and the way to the terminal beside them where the
 * line has it and the sheet has it. The line and each unseen copy of it are drawn by this one function, so
 * the copy has the line's size at every width and text size. An unseen copy draws the control as a box of
 * the control's own style that is no control: it stands in no list of the foot's buttons.
 */
function RefusalWords({
  line,
  terminal,
  unseen = false
}: {
  readonly line: RefusedLine
  readonly terminal: (() => void) | undefined
  readonly unseen?: boolean
}): ReactNode {
  return (
    <>
      {line.words}
      {line.terminal && terminal !== undefined ? (
        <>
          {' '}
          {unseen ? (
            <span className="btn btn-quiet">Open terminal</span>
          ) : (
            <Button tone="quiet" onClick={terminal}>
              Open terminal
            </Button>
          )}
        </>
      ) : null}
    </>
  )
}

/** The body of the sheet: the request it holds, and what stands in for it when it has ended. */
function Request({
  facts,
  open,
  opens,
  sessionId,
  itemKey,
  computer,
  book,
  lead,
  answers,
  pair,
  lineSlot,
  askedBy,
  onClose,
  onAnswered,
  onOpenTerminal
}: {
  readonly facts: CardFacts
  /** Whether the sheet is open; while it leaves or is shut, the part that stays drawn watches nothing. */
  readonly open: boolean
  /** How many times the sheet has been opened. */
  readonly opens: number
  readonly sessionId: string
  readonly itemKey: string
  /** The computer the request is from, as its locks name it. */
  readonly computer: string
  readonly book: LockBook
  /** Where the request's answers are drawn, in the sheet's foot; until the sheet has made it, in place. */
  readonly answers: HTMLElement | null
  /** Where the sentence of an approval with no pair is drawn, above the answers; null as `answers` is. */
  readonly lead: HTMLElement | null
  /** Where the pair of an approval is drawn, under the answers that scroll; null as `answers` is. */
  readonly pair: HTMLElement | null
  /** Where the line of a refused press is drawn, at the end of the block; null as `answers` is. */
  readonly lineSlot: HTMLElement | null
  readonly askedBy: (itemKey: string, request: string | null, name: string | null) => void
  readonly onClose: () => void
  readonly onAnswered: () => void
  readonly onOpenTerminal?: (sessionId: string) => void
}): ReactNode {
  const asksApproval = facts.entry.row.item.rule === 'attention.pending_approval'
  const kind = asksApproval ? 'approval' : 'question'
  // The request the sheet holds, and what the last read of the session listed.
  const [held, setHeld] = useState<string | null>(null)
  const [listed, setListed] = useState<readonly string[] | null>(null)
  const [ended, setEnded] = useState(false)
  const heldNow = useRef<string | null>(null)
  const firstRead = useRef(true)
  const body = useRef<HTMLDivElement | null>(null)
  const headingNext = useRef(false)
  // The keyboard is an explicit state of a question's sheet and never of an approval's.
  const keyboard = useKeyboardUp()
  const keyboardUp = keyboard && !asksApproval
  const textSize = useTextSize()
  // Whether the block that commits fits the room, or goes by with the request: decided when the request is
  // first drawn, and again only when the request, an opening, the head, the block, the room or the text changes.
  const fit = useBlockFit(body, held, opens, textSize)
  // What the answers say of themselves (see `AnswersStood`): whether any are drawn, and their shape.
  const [answersAre, setAnswersAre] = useState<{ readonly present: boolean; readonly shape: string }>({
    present: false,
    shape: ''
  })
  const shown = useCallback((shape: string | null) => {
    setAnswersAre((was) => (shape === null ? { present: false, shape: was.shape } : { present: true, shape }))
  }, [])
  // The answers of the foot take a press only after they have stood still, for `ANSWERS_SETTLE_MS`
  // from the last of these. THE ONE LIST of what starts that time again, each cause on a line of its
  // own; a press that began before the last of them answers nothing.
  const motionEnds = useMotionEnds(body)
  const roomChanges = useRoomChanges()
  const [refusals, setRefusals] = useState(0)
  // Where the lock on the held request stands: no frame sees a lock begin or end, since it moves nothing.
  const answerState = held === null ? null : book.stateOf(kind, computer, held)
  const { settled, takes } = useSettling([
    motionEnds, // (a) the sheet's opening motion has ended (with reduced motion: the first drawing)
    held, // (b) a new request is under the sheet
    answersAre.present, // (c) answers are back after they were away (a failed read, "Try again")
    fit, // (d) the block that commits fits the room, or goes by with the request (the sheet's form)
    keyboard, // (e) a keyboard has come or gone, whatever the form
    roomChanges, // (f) the room that a person sees has changed (a turn, the visual viewport's size)
    opens, // (g) the sheet has been opened again, also while it was leaving
    answersAre.shape, // (h) the same request's answers have a new shape
    textSize, // (i) the size of the text has changed
    refusals, // (j) a press was refused: the answers are brought into view and must stand still again
    answerState // (k) a lock on the request has begun, changed or ended, which no frame shows
  ])
  const refused = useCallback(() => {
    setRefusals((count) => count + 1)
  }, [])
  // The first line of defence: each answer has its own clock, started again by a movement of its place
  // that a frame shows. The list above is the second, for the changes that no frame can see.
  const watch = useAnswerWatch(body, open)
  const takesAnswer = useCallback(
    (began: number, answer: string) => takes(began) && watch.quiet(began, answer),
    [takes, watch]
  )
  const { guard, line: refusedLine } = usePressGuard({
    request: held,
    asksApproval,
    takes: takesAnswer,
    onRefused: refused,
    canOpenTerminal: onOpenTerminal !== undefined
  })
  // While a field of the request has the focus, the line that holds the caret is kept inside the part of
  // the sheet's scroll that is seen: at the focus, at each change of the field, and whenever the sheet's
  // size changes (the keyboard comes or goes). The engines' own scroll to a focused field runs after the
  // focus event and centres the whole field, so the first reveal waits for the next frame.
  useEffect(() => {
    const root = body.current
    const scroller = root?.closest<HTMLElement>('.sheet') ?? null
    if (root === null || scroller === null) return
    let field: HTMLTextAreaElement | HTMLInputElement | null = null
    let frame = 0
    const reveal = () => {
      if (field !== null) revealCaret(field, scroller)
    }
    const watch = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(reveal)
    const focused = (event: FocusEvent) => {
      field = typedFieldOf(event.target)
      if (field === null) return
      reveal()
      frame = requestAnimationFrame(reveal)
      watch?.observe(scroller)
    }
    const left = () => {
      field = null
      cancelAnimationFrame(frame)
      watch?.disconnect()
    }
    root.addEventListener('focusin', focused)
    root.addEventListener('focusout', left)
    root.addEventListener('input', reveal)
    // A caret that moves with no input (an arrow key, a touch in the text) is read again. A text
    // control's own change of selection is reported on the control in some engines and on the document
    // in others.
    root.addEventListener('selectionchange', reveal)
    document.addEventListener('selectionchange', reveal)
    return () => {
      root.removeEventListener('focusin', focused)
      root.removeEventListener('focusout', left)
      root.removeEventListener('input', reveal)
      root.removeEventListener('selectionchange', reveal)
      document.removeEventListener('selectionchange', reveal)
      cancelAnimationFrame(frame)
      watch?.disconnect()
    }
  }, [])

  const onListed = useCallback(
    (ids: readonly string[], fresh: boolean) => {
      // A read of one kind frees only the locks of that kind: what it lists is not what the other
      // kind's requests wait on.
      if (fresh) book.drop(kind, computer, sessionId, ids)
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
    [book, kind, computer, sessionId]
  )

  const onAsker = useCallback(
    (name: string | null) => {
      askedBy(itemKey, held, name)
    },
    [askedBy, itemKey, held]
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
    locked: { has: (id: string) => book.has(kind, computer, id) },
    lock: (id: string) => book.lock(kind, computer, sessionId, id),
    unlock: (id: string, attempt: number | undefined) => {
      book.unlock(kind, computer, id, attempt)
    },
    refused: (id: string, attempt: number | undefined) => {
      book.refused(kind, computer, id, attempt)
    },
    settled: (id: string, how: 'taken' | 'unsure' | 'kept', attempt: number | undefined, action?: string) => {
      book.settled(kind, computer, id, how, attempt, action)
    },
    followed: (id: string, action: string, attempt: number | undefined) => {
      book.follow(kind, computer, id, action, attempt)
    },
    onAsker,
    foot: answers,
    lead,
    pair,
    guard,
    shown,
    fit,
    // The approval draws the answers as this says: one strong answer where the reviewed table names
    // it, every other answer quiet, and every answer alike where it does not.
    emphasis: chooseEmphasis
  }
  // The line that says why the decisions stand still, true of the state the answer is in.
  const lockWords = answerState === null ? null : WORDS[answerState]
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
    <div
      className="nu-sheet"
      data-testid="needs-you-sheet"
      data-fit={fit}
      data-keyboard={keyboardUp ? 'up' : undefined}
      data-settled={String(settled)}
      ref={body}
    >
      {/* Spoken from the first draw, so a screen reader that hears the sheet open hears what changes. */}
      <div className="visually-hidden" role="status" data-testid="needs-you-live">
        {ended ? 'This request is no longer waiting.' : (refusedLine?.words ?? lockWords ?? '')}
      </div>
      {/* The line of a refused press stands in the block, in a room that is always counted: every line that
          the sheet can say is drawn there unseen, all in the slot's one cell, and the line itself lies over
          them in that cell. The cell is as high as the tallest of them from the start, so the line that comes
          or goes moves no answer. */}
      {lineSlot === null
        ? null
        : createPortal(
            <>
              {refusalsOf(asksApproval, terminal !== undefined).map((each) => (
                <p key={each.words} className="nu-foot-line-unseen" aria-hidden="true" inert>
                  <RefusalWords line={each} terminal={terminal} unseen />
                </p>
              ))}
              {refusedLine === null ? null : (
                <p data-testid="needs-you-refused">
                  <RefusalWords line={refusedLine} terminal={terminal} />
                </p>
              )}
            </>,
            lineSlot
          )}
      {/* Room only while it says something. The foot's height does not change while a request is
          open, so a second request that arrives moves no answer. */}
      {steps === null ? null : (
        <p className="nu-step small muted" data-testid="needs-you-step">
          {steps}
        </p>
      )}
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
      {/* In the body, never in the foot: a line that appears when a person presses must not change
          the foot's height and move an answer. */}
      {lockWords === null || ended ? null : (
        <p className="nu-locked small muted" data-testid="needs-you-locked">
          {lockWords}
        </p>
      )}
    </div>
  )
}
