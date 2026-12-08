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
 * The sheet has three parts. The head stays where it is. The body scrolls: the request, whole. The
 * foot is always in view above the bottom edge's safe area: the answers, and the way to the session
 * as its last row. The request draws its answers into the foot, so that they keep their state and
 * their locks where the request keeps them. While a request is open the foot's own height does not
 * change: every line that comes and goes stands in the body.
 *
 * Where a reviewed table names the request's package and method, the foot draws the one answer that
 * allows this request in the look's primary button, with the refusal beside it, as its last row; every
 * other answer is quiet and stands above that row. The foot then has two parts: the rows (the safety
 * sentence, the other answers and the way to the session) scroll where the room is short, and the pair
 * stands under them and never scrolls, so both of its answers are in view whatever the rows show. The
 * focus never opens on an allowing answer. "Send answer" of a question stands in that same part, so
 * that a keyboard, which takes the rows first and then the body, never cuts it. While a field of the
 * request has the focus, the line that holds the caret is kept inside the body's visible box.
 */

import { useCallback, useEffect, useLayoutEffect, useRef, useState, type ReactNode, type RefObject } from 'react'

import { Button, Sheet } from '../../components/ui'
import { prefersReducedMotion } from '../../motion'
import { ApprovalRequests } from '../../views/Approvals'
import { QuestionRequests } from '../../views/Questions'
import { chooseEmphasis } from '../approval-emphasis/choose'
import type { CardFacts } from './cards'
import { useKeptAnswerLocks, type LockBook, type LockState } from './locks'
import { useSettling } from './settle'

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
 * Scrolls `scroller` so that the line of `field` that holds the caret lies inside its visible box. A
 * line taller than the box is aligned with the box's top, where the caret's first words are.
 */
function revealCaret(field: HTMLTextAreaElement | HTMLInputElement, scroller: HTMLElement): void {
  const line = caretLine(field)
  const visible = scroller.getBoundingClientRect()
  let by = 0
  if (line.bottom > visible.bottom) by = line.bottom - visible.bottom
  if (line.top - by < visible.top) by = line.top - visible.top
  // Whole pixels, towards the move, so that an engine that rounds a scroll offset never leaves the
  // line a fraction out of the box.
  if (by !== 0) scroller.scrollTop += by > 0 ? Math.ceil(by) : Math.floor(by)
}

/**
 * Whether a software keyboard is up, from the measure that the shell keeps of it: the shell's
 * `useKeyboardInset` writes what the keyboard takes (`--keyboard`) and how far the platform has
 * panned the page (`--pan`) on the document, and a keyboard is up while the first is the greater.
 */
function useKeyboardUp(): boolean {
  const [up, setUp] = useState(false)
  useEffect(() => {
    const root = document.documentElement
    const read = () => {
      const style = getComputedStyle(root)
      const taken = Number.parseFloat(style.getPropertyValue('--keyboard')) || 0
      const panned = Number.parseFloat(style.getPropertyValue('--pan')) || 0
      setUp(taken > panned)
    }
    read()
    // The shell sets both as styles of the document, so a change of either is a change of its style.
    const watch = new MutationObserver(read)
    watch.observe(root, { attributes: true, attributeFilter: ['style'] })
    return () => {
      watch.disconnect()
    }
  }, [])
  return up
}

/** Whether the room is too low for the sheet's ordinary form: see `useDeclaredRoom`. */
function roomIsShort(style: CSSStyleDeclaration): boolean {
  const room = Number.parseFloat(style.getPropertyValue('--nu-calm')) || 0
  const line = Number.parseFloat(style.getPropertyValue('--nu-line')) || 0
  const lines = Number.parseFloat(style.getPropertyValue('--nu-short-lines')) || 0
  const least = Number.parseFloat(style.getPropertyValue('--nu-short-room')) || 0
  return room > 0 && line > 0 && (room < lines * line || room < least)
}

/** Whether the room above a keyboard is under what the sheet's parts need with the foot's own padding. */
function roomIsTight(style: CSSStyleDeclaration): boolean {
  const room = Number.parseFloat(style.getPropertyValue('--nu-room')) || 0
  const least = Number.parseFloat(style.getPropertyValue('--nu-tight-room')) || 0
  return room > 0 && least > 0 && room < least
}

/**
 * A state of the sheet that its style file decides from lengths that it declares: `decide` reads them
 * as resolved numbers of pixels (each is a registered length or number), and nothing of what is drawn
 * is measured. The short form's room is under so many lines of the text, or under so many points at
 * any text size; the keyboard's tight form is a room above the keyboard under the text's line and a
 * declared fixed part. The answer follows a turn of the phone and a change of the window (the window's
 * and the visual viewport's resizes), a change of the text size (the document's style, where the
 * system's scale and the keyboard's measure are written, and the sheet's own size, which a change of
 * the browser's own text size moves).
 */
function useDeclaredRoom(host: RefObject<HTMLElement | null>, decide: (style: CSSStyleDeclaration) => boolean): boolean {
  const [decided, setDecided] = useState(false)
  useEffect(() => {
    const element = host.current
    if (element === null) return
    const sheet = element.closest<HTMLElement>('.sheet')
    const read = () => {
      setDecided(decide(getComputedStyle(element)))
    }
    read()
    window.addEventListener('resize', read)
    window.visualViewport?.addEventListener('resize', read)
    const root = new MutationObserver(read)
    root.observe(document.documentElement, { attributes: true, attributeFilter: ['style', 'class'] })
    const resized = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(read)
    if (sheet !== null) resized?.observe(sheet)
    return () => {
      window.removeEventListener('resize', read)
      window.visualViewport?.removeEventListener('resize', read)
      root.disconnect()
      resized?.disconnect()
    }
  }, [host, decide])
  return decided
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
  focusWhenGone
}: {
  readonly facts: CardFacts | null
  /** The window's locks: they outlive this sheet and the place that draws it. */
  readonly book: LockBook
  readonly onClose: () => void
  /** Where the focus goes as the sheet closes when the card that opened it has left the list. */
  readonly focusWhenGone?: () => HTMLElement | null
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

  // The places in the foot that the request fills: the sentence above answers that scroll, the answers
  // that scroll, and the part that never scrolls (the sentence above the pair, "Send answer").
  const [lead, setLead] = useState<HTMLElement | null>(null)
  const [answers, setAnswers] = useState<HTMLElement | null>(null)
  const [pair, setPair] = useState<HTMLElement | null>(null)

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
      focusWhenGone={focusWhenGone}
      onClose={onClose}
      footer={
        sessionId === null ? null : (
          // The foot that is leaving cannot be reached, as the body that is leaving cannot.
          <div className="nu-foot" data-testid="needs-you-foot" inert={facts === null}>
            {/* Where the sentence about what an answer allows stands when no pair stands under the
                rows: above them, and out of their scroll. */}
            <div className="nu-foot-lead" ref={setLead} />
            {/* The rows scroll where the foot has less room than they need. */}
            <div className="nu-foot-rows" data-testid="needs-you-foot-rows">
              <div className="nu-foot-flow">
                <div className="nu-foot-answers" ref={setAnswers} />
                <button
                  type="button"
                  className="text-link nu-open"
                  disabled={facts === null}
                  onClick={() => {
                    onClose()
                    onOpenSession(sessionId)
                  }}
                >
                  Open the session
                </button>
              </div>
            </div>
            {/* The answer that commits (the pair of an approval, "Send answer" of a question) stands
                under the rows and never scrolls with them, with the sentence directly above it. */}
            <div className="nu-foot-pair" ref={setPair} />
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
            opens={opens}
            sessionId={sessionId}
            itemKey={key}
            computer={shown.computerKey}
            book={book}
            lead={lead}
            answers={answers}
            pair={pair}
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
  opens,
  sessionId,
  itemKey,
  computer,
  book,
  lead,
  answers,
  pair,
  askedBy,
  onClose,
  onAnswered,
  onOpenTerminal
}: {
  readonly facts: CardFacts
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
  // The sheet has two forms. The short one has two causes: the keyboard, which is an explicit state of
  // a question's sheet and never of an approval's, and a room too low for the ordinary form.
  const keyboard = useKeyboardUp()
  const keyboardUp = keyboard && !asksApproval
  const roomShort = useDeclaredRoom(body, roomIsShort)
  const short = keyboardUp || roomShort
  // Above a keyboard the foot gives up part of its lower padding where the room is too low for the
  // body's line, the head's one row and the foot with its whole padding: the style file declares both
  // paddings and the room's measure.
  const roomTight = useDeclaredRoom(body, roomIsTight)
  const tight = keyboardUp && roomTight
  // What the answers say of themselves (see `AnswersStood`): whether any are drawn, and their shape.
  const [answersAre, setAnswersAre] = useState<{ readonly present: boolean; readonly shape: string }>({
    present: false,
    shape: ''
  })
  const shown = useCallback((shape: string | null) => {
    setAnswersAre((was) => (shape === null ? { present: false, shape: was.shape } : { present: true, shape }))
  }, [])
  // The answers of the foot take a press only after they have stood still, for `ANSWERS_SETTLE_MS`
  // from the last of these. THE ONE LIST of what starts that time again, nine causes, each on a line
  // of its own; a press that began before the last of them answers nothing.
  const motionEnds = useMotionEnds(body)
  const roomChanges = useRoomChanges()
  const textSize = useTextSize()
  const { settled, takes } = useSettling([
    motionEnds, // (a) the sheet's opening motion has ended (with reduced motion: the first drawing)
    held, // (b) a new request is under the sheet
    answersAre.present, // (c) answers are back after they were away (a failed read, "Try again")
    tight ? 'tight' : short ? 'short' : 'ordinary', // (d) the sheet's form has changed
    keyboard, // (e) a keyboard has come or gone, whatever the form
    roomChanges, // (f) the room that a person sees has changed (a turn, the visual viewport's size)
    opens, // (g) the sheet has been opened again, also while it was leaving
    answersAre.shape, // (h) the same request's answers have a new shape
    textSize // (i) the size of the text has changed
  ])
  // In the short form the foot is the one scroller and the answer that commits stands last in it: where
  // such an answer stands, the foot is at its end when the answers are drawn or the form changes, so the
  // sentence and the answer are in view together and the other answers are reached by scrolling up.
  const reachCommit = useCallback(() => {
    if (!short) return
    const foot = body.current?.closest('.sheet')?.querySelector<HTMLElement>('[data-testid="needs-you-foot"]')
    const commit = foot?.querySelector('.nu-foot-pair')
    if (foot === null || foot === undefined || commit === null || commit === undefined || commit.childElementCount === 0) {
      return
    }
    foot.scrollTop = foot.scrollHeight
  }, [short])
  useLayoutEffect(() => {
    reachCommit()
  }, [answersAre, reachCommit])

  // While a field of the request has the focus, the line that holds the caret is kept inside the
  // body's visible box: at the focus, at each change of the field, and whenever the body's size
  // changes (the keyboard comes or goes). The engines' own scroll to a focused field runs after the
  // focus event and centres the whole field, so the first reveal waits for the next frame.
  useEffect(() => {
    const root = body.current
    const scroller = root?.closest<HTMLElement>('.dialog-body') ?? null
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
    takes,
    shown,
    // The approval draws the answers as this says: one strong answer where the reviewed table names
    // it, every other answer quiet, and every answer alike where it does not.
    emphasis: chooseEmphasis
  }
  // The line that says why the decisions stand still, true of the state the answer is in.
  const answerState = held === null ? null : book.stateOf(kind, computer, held)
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
      data-form={short ? 'short' : undefined}
      data-keyboard={keyboardUp ? 'up' : undefined}
      data-room={tight ? 'tight' : undefined}
      data-settled={String(settled)}
      ref={body}
    >
      {/* Spoken from the first draw, so a screen reader that hears the sheet open hears what changes. */}
      <div className="visually-hidden" role="status" data-testid="needs-you-live">
        {ended ? 'This request is no longer waiting.' : (lockWords ?? '')}
      </div>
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
