import { useCallback, useMemo, useState } from 'react'

import { frameOfElement, type Frame } from '../../components/resting'
import type { PressGuard } from '../../components/ui'
import { hasLayout, isWhole, keyboardTakesRoom, roomOfPart, samePlace, seenRoom } from './room'

/** What a refused press says, for the settle time and for a rectangle that moved under the press. */
export const MOVED_LINE = 'Nothing was sent: the sheet had just moved. Press again.'

/** What a refused press says once a scroll has brought what the answer needs whole into view. */
export const SHOWN_LINE = 'Nothing was sent. The safety note and the answers now show in full. Press again.'

/** The same, for a question: its answer alone is what must show. */
export const SHOWN_QUESTION_LINE = 'Nothing was sent. The answer now shows in full. Press again.'

/** What a request says where a keyboard takes the room and no scroll can make what the answer needs whole. */
export const CLOSE_KEYBOARD_LINE = 'Close the keyboard to send your answer.'

/** What a request says where the screen is wider than it is high and no scroll can make what the answer needs whole. */
export const TURN_UPRIGHT_LINE = 'Turn the phone upright to answer.'

/** What a request says on an upright screen with no keyboard, where no scroll can make what the answer needs whole. */
export const NO_ROOM_LINE = 'There is no room to answer here.'

/** What a refused press on a link says: Open sent nothing, and the sheet had just moved. */
export const MOVED_LINK_LINE = 'Nothing opened: the sheet had just moved. Press again.'

/** What a refused press on a link says once a scroll has brought the address and Open whole into view. */
export const SHOWN_LINK_LINE = 'Nothing opened. The address now shows in full. Press again.'

/** What a link says where the screen is wider than it is high and no scroll can make what Open needs whole. */
export const TURN_UPRIGHT_LINK_LINE = 'Turn the phone upright to open it.'

/** What a link says on an upright screen, where no scroll can make what Open needs whole. */
export const NO_ROOM_LINK_LINE = 'There is no room to open it here.'

/** What a request is: an approval, a question, or a quiet item that asks to open a link. */
export type RequestKind = 'approval' | 'question' | 'link'

/** The control that opens a link: the one answer of a link's sheet that a press guards. */
export const LINK_OPEN = '[data-testid="link-open"]'

/** The line of the address and its domain, which a press on Open needs whole in view, above the block that commits. */
export const LINK_HOST = '[data-testid="link-host"]'

/** The block that commits, in the sheet's foot. */
const BLOCK = '.dialog-footer'

/** The answers of the block that commits: every control that sends something. */
export const ANSWER = `[data-option], [data-testid="question-send"], ${LINK_OPEN}`

/** The line that a refused press leaves in the block, and whether the way to the terminal stands beside it. */
export interface RefusedLine {
  readonly words: string
  readonly terminal: boolean
}

/**
 * Every line that a refused press on a request of this kind can leave, in the form it is drawn in. The sheet
 * draws each of them unseen in the room of the line, so that room is as high as the tallest of them, at
 * every width and every text size, and a line that comes or goes moves no answer. A sheet with no way to
 * the terminal draws none, and reserves no room for one.
 */
export function refusalsOf(kind: RequestKind, canOpenTerminal: boolean): readonly RefusedLine[] {
  if (kind === 'link') {
    return [
      { words: MOVED_LINK_LINE, terminal: false },
      { words: SHOWN_LINK_LINE, terminal: false },
      { words: TURN_UPRIGHT_LINK_LINE, terminal: false },
      { words: NO_ROOM_LINK_LINE, terminal: false }
    ]
  }
  return [
    { words: MOVED_LINE, terminal: false },
    { words: kind === 'approval' ? SHOWN_LINE : SHOWN_QUESTION_LINE, terminal: false },
    { words: CLOSE_KEYBOARD_LINE, terminal: false },
    { words: TURN_UPRIGHT_LINE, terminal: canOpenTerminal },
    { words: NO_ROOM_LINE, terminal: canOpenTerminal }
  ]
}

/**
 * What a press says where no scroll can make what the answer needs whole: the keyboard's sentence where a
 * keyboard takes the room; else the turn, where the screen is wider than it is high; else that there is no
 * room, with the way to the terminal beside the last two where the sheet has it. A link's sheet has no
 * field, so no keyboard is named for it.
 */
function whyNoRoom(kind: RequestKind, canOpenTerminal: boolean): RefusedLine {
  const turned = window.innerWidth > window.innerHeight
  if (kind === 'link') {
    return { words: turned ? TURN_UPRIGHT_LINK_LINE : NO_ROOM_LINK_LINE, terminal: false }
  }
  if (keyboardTakesRoom()) return { words: CLOSE_KEYBOARD_LINE, terminal: false }
  if (turned) return { words: TURN_UPRIGHT_LINE, terminal: canOpenTerminal }
  return { words: NO_ROOM_LINE, terminal: canOpenTerminal }
}

/** What a request says once a scroll has brought what its answer needs whole into view. */
function shownLine(kind: RequestKind): string {
  if (kind === 'link') return SHOWN_LINK_LINE
  return kind === 'approval' ? SHOWN_LINE : SHOWN_QUESTION_LINE
}

/** What is kept for one press from its start to its release. */
interface Kept {
  readonly began: number
  readonly request: string | null
  readonly answer: string
  readonly place: readonly Frame[]
}

export function answerOf(control: HTMLElement): string {
  return control.getAttribute('data-option') ?? control.getAttribute('data-testid') ?? ''
}

/** The safety sentence of the block that holds `control`, where the block has one. */
function sentenceOf(control: HTMLElement): HTMLElement | null {
  return control.closest('.nu-foot')?.querySelector<HTMLElement>('[data-testid="approval-authority"]') ?? null
}

/** The safety sentence where it sticks at the top edge of what is seen: it covers what goes by under it. */
function stuckSentence(control: HTMLElement): HTMLElement | null {
  const sentence = sentenceOf(control)
  return sentence !== null && getComputedStyle(sentence).position === 'sticky' ? sentence : null
}

/**
 * The room less the part that the safety sentence covers, for every part of the press but the sentence
 * itself: the sentence sticks at the room's top while its block is in view and covers what goes by under it,
 * so an answer under it is out of the room, though the sheet's clip shows its place. A finger on such an
 * answer meets the sentence, so a pointer's press sends nothing; a press with no pointer reaches the answer,
 * and is judged in this room. The room's top moves down by the sentence's height, which no scroll changes:
 * where the sentence is stuck that is its bottom, and where it stands in its place below the room it binds
 * no answer, since every answer lies under the sentence.
 */
function clearOfTheSentence(room: Frame, sentence: HTMLElement | null): Frame {
  if (sentence === null) return room
  return { ...room, top: room.top + sentence.getBoundingClientRect().height }
}

/**
 * What a press on `control` needs, whole: the answer; for an approval the safety sentence; and for an
 * answer of the strong pair, both answers of the pair; for Open on a link, the line of the host with
 * its domain marked. It asks for nothing more (not the request, not the head).
 */
export function neededBy(control: HTMLElement): HTMLElement[] {
  const needs = [control]
  const sentence = sentenceOf(control)
  if (sentence !== null) needs.push(sentence)
  if (control.matches(LINK_OPEN)) {
    const host = control.closest('.sheet')?.querySelector<HTMLElement>(LINK_HOST) ?? null
    if (host !== null) needs.push(host)
  }
  const pair = control.closest('.approval-pair')
  if (pair !== null) {
    for (const other of Array.from(pair.querySelectorAll<HTMLElement>(ANSWER))) {
      if (other !== control) needs.push(other)
    }
  }
  return needs
}

/** The room in which the press is judged: the seen room, less the grip that sticks over the sheet's top. */
function pressRoom(control: HTMLElement): Frame {
  const room = seenRoom(control)
  const grip = control.closest('.sheet')?.querySelector<HTMLElement>(':scope > .sheet-grip')
  if (grip === null || grip === undefined) return room
  return { ...room, top: Math.max(room.top, grip.getBoundingClientRect().bottom) }
}

/** The rectangles of what a press needs, each at its resting size: two reads are compared by `samePlace`. */
export function placeOf(needs: readonly HTMLElement[]): Frame[] {
  return needs.map(frameOfElement)
}

/**
 * Whether what a press on `control` needs is whole in the room that a person sees, the sheet is at rest,
 * and the answer's centre is not covered by anything that is not the answer. A part outside the block that
 * commits, the lines of a host among them, is whole only above the block (`roomOfPart`). A page with no
 * layout has nothing to read, and passes.
 */
function shownWhole(control: HTMLElement): boolean {
  if (!hasLayout()) return true
  const sheet = control.closest('.sheet')
  if (sheet?.getAttribute('data-presentation') !== 'here') return false
  const room = pressRoom(control)
  const sentence = stuckSentence(control)
  const clear = clearOfTheSentence(room, sentence)
  const block = control.closest(BLOCK)
  const whole = (each: HTMLElement): boolean =>
    isWhole(frameOfElement(each), each === sentence ? room : roomOfPart(each, clear, block))
  if (!neededBy(control).every(whole)) return false
  const at = control.getBoundingClientRect()
  const found = document.elementFromPoint(at.left + at.width / 2, at.top + at.height / 2)
  return found !== null && control.contains(found)
}

/**
 * Scrolls the sheet once, by the least that brings what `control` needs whole into the room, where a
 * scroll can: a set that is taller than the room is aligned with the room's top below the sentence's
 * height. The room is the one that `shownWhole` judges in, and its top does not depend on the scroll (the
 * sentence sticks at the room's top whenever its block is in view), so one scroll is all there is to make.
 * A part outside the block that commits must end above the block, where the block sticks at the sheet's lower
 * edge: its room ends at the block's top, which no scroll changes.
 */
function bringIntoView(control: HTMLElement): void {
  const sheet = control.closest<HTMLElement>('.sheet')
  if (sheet === null) return
  const sentence = stuckSentence(control)
  const room = pressRoom(control)
  const clear = clearOfTheSentence(room, sentence)
  const block = control.closest(BLOCK)
  const parts = neededBy(control).filter((each) => each !== sentence)
  const top = Math.min(...parts.map((each) => frameOfElement(each).top))
  // How far the lowest of the parts lies below the room that it is seen in.
  const under = Math.max(...parts.map((each) => frameOfElement(each).bottom - roomOfPart(each, room, block).bottom))
  let by = 0
  if (under > 0) by = under
  if (top - by < clear.top) by = top - clear.top
  // Under a pixel is what the tolerance allows, and a scroll in whole pixels would only step over it.
  if (Math.abs(by) < 1) return
  sheet.scrollTop += by > 0 ? Math.ceil(by) : Math.floor(by)
}

/**
 * The test that an answer's press passes at its start and again at its release, beside the settle time
 * (`takes`). At the start: the settle time has run, the sheet is at rest, and what the answer needs is
 * whole in the room that a person sees with the answer's centre uncovered; what the press saw is kept.
 * At the release: the same request, the same answer, the same rectangles, still whole. A press that
 * fails either sends nothing, now or later; it brings what the answer needs into view where a scroll
 * can, starts the clocks again (`onRefused`), and leaves one line in the block (`line`). The line changes
 * where a press is refused, where the request changes and where a press commits, never at a press's start.
 */
export function usePressGuard({
  request,
  kind,
  takes,
  onRefused,
  canOpenTerminal
}: {
  /** The request that the sheet holds. */
  readonly request: string | null
  /** What the request is, which sets the words of a refused press. */
  readonly kind: RequestKind
  /** Whether a press that began at this time and answered this answer follows the last movement by the settle time. */
  readonly takes: (began: number, answer: string) => boolean
  /** Starts the clocks again. */
  readonly onRefused: () => void
  /** Whether the sheet has the way to the session's terminal. */
  readonly canOpenTerminal: boolean
}): { readonly guard: PressGuard; readonly line: RefusedLine | null } {
  const [line, setLine] = useState<RefusedLine | null>(null)
  // The line says why a press on the request before sent nothing: it goes with that request.
  const [lineFor, setLineFor] = useState(request)
  if (lineFor !== request) {
    setLineFor(request)
    setLine(null)
  }

  const refuse = useCallback(
    (control: HTMLElement, moved: boolean) => {
      let said: RefusedLine = { words: kind === 'link' ? MOVED_LINK_LINE : MOVED_LINE, terminal: false }
      if (!moved && hasLayout()) {
        bringIntoView(control)
        said = shownWhole(control)
          ? { words: shownLine(kind), terminal: false }
          : whyNoRoom(kind, canOpenTerminal)
      }
      setLine(said)
      onRefused()
    },
    [kind, canOpenTerminal, onRefused]
  )

  const guard = useMemo<PressGuard>(
    () => ({
      begin(control, began) {
        const answer = answerOf(control)
        // The sheet is not at rest, or has not stood still: the answer has moved, whatever else is true.
        const sheet = control.closest('.sheet')
        const resting = !hasLayout() || sheet?.getAttribute('data-presentation') === 'here'
        if (!takes(began, answer) || !resting) {
          refuse(control, true)
          return null
        }
        if (!shownWhole(control)) {
          refuse(control, false)
          return null
        }
        // The start of a press changes nothing that a person sees in the block: the line that an earlier
        // refusal left stays until a refusal replaces it or the request changes.
        const kept: Kept = {
          began,
          request,
          answer,
          place: hasLayout() ? placeOf(neededBy(control)) : []
        }
        return kept
      },
      end(control, kept) {
        const was = kept as Kept
        const same =
          request === was.request &&
          answerOf(control) === was.answer &&
          (!hasLayout() || samePlace(placeOf(neededBy(control)), was.place)) &&
          takes(was.began, was.answer)
        if (!same) {
          refuse(control, true)
          return false
        }
        if (!shownWhole(control)) {
          refuse(control, false)
          return false
        }
        // The press commits: an earlier refusal's line no longer says what became of the request. Where the
        // host does not take the answer, cannot say, or follows it, the sheet stays open and says that.
        setLine(null)
        return true
      }
    }),
    [takes, refuse, request]
  )

  return { guard, line }
}
