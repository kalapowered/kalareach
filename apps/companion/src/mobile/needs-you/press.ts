import { useCallback, useMemo, useState } from 'react'

import type { PressGuard } from '../../components/ui'
import { frameOfElement, hasLayout, isWhole, seenRoom, type Frame } from './room'

/** What a refused press says, for the settle time and for a rectangle that moved under the press. */
export const MOVED_LINE = 'Nothing was sent: the sheet had just moved. Press again.'

/** What a refused press says once a scroll has brought what the answer needs whole into view. */
export const SHOWN_LINE = 'Nothing was sent. The safety note and the answers now show in full. Press again.'

/** The same, for a question: its answer alone is what must show. */
export const SHOWN_QUESTION_LINE = 'Nothing was sent. The answer now shows in full. Press again.'

/** What a question above a keyboard says where no scroll can make "Send answer" whole. */
export const CLOSE_KEYBOARD_LINE = 'Close the keyboard to send your answer.'

/** What an approval says where no scroll can make the safety note and its answers whole. */
export const TURN_UPRIGHT_LINE = 'Turn the phone upright to answer.'

/** The answers of the block that commits: every control that sends something. */
export const ANSWER = '[data-option], [data-testid="question-send"]'

/** The line that a refused press leaves in the block, and whether the way to the terminal stands beside it. */
export interface RefusedLine {
  readonly words: string
  readonly terminal: boolean
}

/** What is kept for one press from its start to its release. */
interface Kept {
  readonly began: number
  readonly request: string | null
  readonly answer: string
  readonly signature: string
}

export function answerOf(control: HTMLElement): string {
  return control.getAttribute('data-option') ?? control.getAttribute('data-testid') ?? ''
}

/**
 * What a press on `control` needs, whole: the answer; for an approval the safety sentence; and for an
 * answer of the strong pair, both answers of the pair. It asks for nothing more (not the request, not
 * the head).
 */
export function neededBy(control: HTMLElement): HTMLElement[] {
  const needs = [control]
  const sentence = control.closest('.nu-foot')?.querySelector<HTMLElement>('[data-testid="approval-authority"]')
  if (sentence !== null && sentence !== undefined) needs.push(sentence)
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

/** The rectangles of what a press needs, to a tenth of a pixel, as text that two reads can be compared by. */
export function signatureOf(needs: readonly HTMLElement[]): string {
  return needs
    .map((each) => {
      const at = frameOfElement(each)
      return [at.left, at.top, at.right, at.bottom].map((side) => side.toFixed(1)).join(',')
    })
    .join('|')
}

/**
 * Whether what a press on `control` needs is whole in the room that a person sees, the sheet is at rest,
 * and the answer's centre is not covered by anything that is not the answer. A page with no layout has
 * nothing to read, and passes.
 */
function shownWhole(control: HTMLElement): boolean {
  if (!hasLayout()) return true
  const sheet = control.closest('.sheet')
  if (sheet?.getAttribute('data-presentation') !== 'here') return false
  const room = pressRoom(control)
  if (!neededBy(control).every((each) => isWhole(frameOfElement(each), room))) return false
  const at = control.getBoundingClientRect()
  const found = document.elementFromPoint(at.left + at.width / 2, at.top + at.height / 2)
  return found !== null && control.contains(found)
}

/**
 * Scrolls the sheet by the least that brings what `control` needs whole into the room, where a scroll
 * can: a set that is taller than the room is aligned with the room's top.
 */
function bringIntoView(control: HTMLElement): void {
  const sheet = control.closest<HTMLElement>('.sheet')
  if (sheet === null) return
  const room = pressRoom(control)
  const frames = neededBy(control).map(frameOfElement)
  const top = Math.min(...frames.map((each) => each.top))
  const bottom = Math.max(...frames.map((each) => each.bottom))
  let by = 0
  if (bottom > room.bottom) by = bottom - room.bottom
  if (top - by < room.top) by = top - room.top
  if (by !== 0) sheet.scrollTop += by > 0 ? Math.ceil(by) : Math.floor(by)
}

/**
 * The test that an answer's press passes at its start and again at its release, beside the settle time
 * (`takes`). At the start: the settle time has run, the sheet is at rest, and what the answer needs is
 * whole in the room that a person sees with the answer's centre uncovered; what the press saw is kept.
 * At the release: the same request, the same answer, the same rectangles, still whole. A press that
 * fails either sends nothing, now or later; it brings what the answer needs into view where a scroll
 * can, starts the clocks again (`onRefused`), and leaves one line in the block (`line`).
 */
export function usePressGuard({
  request,
  asksApproval,
  takes,
  onRefused,
  canOpenTerminal
}: {
  /** The request that the sheet holds. */
  readonly request: string | null
  readonly asksApproval: boolean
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
      let words = MOVED_LINE
      let terminal = false
      if (!moved && hasLayout()) {
        bringIntoView(control)
        if (shownWhole(control)) {
          words = asksApproval ? SHOWN_LINE : SHOWN_QUESTION_LINE
        } else if (asksApproval) {
          words = TURN_UPRIGHT_LINE
          terminal = canOpenTerminal
        } else {
          words = CLOSE_KEYBOARD_LINE
        }
      }
      setLine({ words, terminal })
      onRefused()
    },
    [asksApproval, canOpenTerminal, onRefused]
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
        setLine(null)
        const kept: Kept = {
          began,
          request,
          answer,
          signature: hasLayout() ? signatureOf(neededBy(control)) : ''
        }
        return kept
      },
      end(control, kept) {
        const was = kept as Kept
        const same =
          request === was.request &&
          answerOf(control) === was.answer &&
          (!hasLayout() || signatureOf(neededBy(control)) === was.signature) &&
          takes(was.began, was.answer)
        if (!same) {
          refuse(control, true)
          return false
        }
        if (!shownWhole(control)) {
          refuse(control, false)
          return false
        }
        return true
      }
    }),
    [takes, refuse, request]
  )

  return { guard, line }
}
