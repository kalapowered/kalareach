/**
 * The row of controls above the place where the person types to a session's program: one press
 * starts each agent the host offers, at a prompt that is ready.
 *
 * The row comes and goes with the prompt, often, and never moves: it is drawn or it is not. It scrolls
 * sideways where its controls are wider than the screen. A launch the host refuses is explained in a
 * message in passing, which does not depend on the row being there: a launch takes the row away.
 *
 * The row follows control. Where the reading says that taking control would bring it, it stands in its
 * place before control too, with the same controls at the same size, dimmed and disabled, each described
 * by the words of the switch that gives the control. The take then changes no height and moves nothing:
 * the controls go live where they stand.
 *
 * The terminal's room comes first. The row is an offer, and the first part of the foot to go: while a
 * software keyboard stands over the page it is not drawn, on every phone, nor while the session is in
 * its low-room state, and where the window is a phone's made short it is not drawn when the terminal
 * with it would keep fewer rows than it must. It is not in the tree while it gives way, and it is back
 * when the keyboard goes or the room is.
 */

import { useEffect, useId, useLayoutEffect, useRef, useState, type ReactNode } from 'react'

import { CommitButton } from '../../components/ui'
import { CHIPS_NAME, chipName } from './launch-chips'
import { rowGivesWay } from './launch-room'
import type { LaunchChipsState } from './useLaunchChips'
import { useStartPress, type RowStands } from './useStartPress'
import './launch-chips.css'

/** The room a control has, in points, at the least. */
const LEAST_TARGET = 44

/** A window that a phone's keyboard made short: the style file's own rule for the session screen. */
const SHORT_WINDOW = '(max-height: 530px) and (max-width: 480px)'

/** The terminal's room as it is now, in pixels: the height its grid has, and what one row of it takes. */
export interface TerminalRoom {
  readonly height: number
  readonly rowHeight: number
}

/** Whether the window is a phone's made short: with no keyboard up, where the terminal's room is weighed. */
function shortWindow(): boolean {
  return typeof window.matchMedia === 'function' && window.matchMedia(SHORT_WINDOW).matches
}

/** What the row takes of the room under it, in pixels: its own height and the gap that follows it. */
function pixelsTaken(row: HTMLElement): number {
  const frame = row.parentElement
  if (frame === null) return 0
  const box = frame.getBoundingClientRect()
  const next = frame.nextElementSibling?.getBoundingClientRect()
  return next === undefined ? box.height : next.top - box.top
}

/** How much of a control the row's edge leaves in sight, and how much it hides, in pixels. */
const PEEK = 16

/**
 * Where the controls are wider than the row, makes the row's edge cut one of them part way, so that
 * what is in sight says more follow. An edge that falls in the gap between two controls, or within
 * `PEEK` of a control's end, reads as the end of the row: the control it falls at is given room to
 * reach `PEEK` past the edge, added after its words so that the words stay where they were. A control that
 * the peek would make wider than the row's own box is given none, whether it fills the row or ends near its
 * edge (any first control that ends less than the gap and `PEEK` short of the edge, or less than `PEEK` past it): a
 * least width beats the cap that keeps a control inside the row, and the control would reach out of the row.
 */
function showThatMoreFollow(row: HTMLElement): void {
  const controls = Array.from(row.children).filter((child): child is HTMLElement => child instanceof HTMLElement)
  for (const control of controls) {
    control.style.removeProperty('min-inline-size')
    control.style.removeProperty('padding-inline-end')
  }
  const room = row.clientWidth
  if (row.scrollWidth <= room + 1) return
  const gap = parseFloat(getComputedStyle(row).columnGap) || 0
  for (const control of controls) {
    const end = control.offsetLeft + control.offsetWidth
    // The edge lies beyond this control and the next one starts in sight.
    if (room > end + gap + PEEK) continue
    // The edge already cuts this control part way.
    if (room <= end - PEEK) return
    const more = room + PEEK - end
    if (control.offsetWidth + more > room) return
    control.style.minInlineSize = `${String(control.offsetWidth + more)}px`
    control.style.paddingInlineEnd = `${String(parseFloat(getComputedStyle(control).paddingInlineEnd) + more)}px`
    return
  }
}

/** The row of controls that start an agent, or nothing where the row has no place. */
export function LaunchChips({
  chips,
  controlNumber,
  typing,
  target,
  keyboardUp,
  lowRoom,
  terminalRoom
}: {
  /** The row's state: one owner for it and for the conversation's palette (`useLaunchChips`). */
  readonly chips: LaunchChipsState
  /** The number of the control request that the screen shows, or null where there is none. */
  readonly controlNumber: number | null
  /** Whether this screen lets the person type to the program now. */
  readonly typing: boolean
  /** The size of a target on this platform, in points. */
  readonly target: number
  /** Whether a software keyboard stands over the page. */
  readonly keyboardUp: boolean
  /** Whether the session is in its low-room state, with no keyboard over it: the row is the first part of the foot to go. */
  readonly lowRoom: boolean
  /** The terminal's room now, or nothing while it cannot be measured. */
  readonly terminalRoom: () => TerminalRoom | null
}): ReactNode {
  const { drawing } = chips
  const row = useRef<HTMLDivElement | null>(null)
  // Whether the row gives way to the terminal's room, what it took of it when it last stood (in pixels,
  // kept for the weighing while it is gone), and the session screen that held it.
  const [gives, setGives] = useState(false)
  const took = useRef(0)
  const screen = useRef<HTMLElement | null>(null)
  // The row follows control: before control (and after it is given back) it stands in its place, dimmed, with the
  // controls it will have, so that the take changes no height. `offers` is what the controls are, or null.
  const needsControl = drawing.kind !== 'row' && chips.place !== null
  const offers = drawing.kind === 'row' ? drawing.offers : chips.place
  const wanted = offers !== null
  // What stands in the row's place now decides the settle time of a press and what a press must meet again at its
  // release: see `useStartPress`.
  const wordsId = useId()
  const stands: RowStands = offers === null || gives ? 'none' : needsControl ? 'place' : 'row'
  const guard = useStartPress({
    stands,
    live: stands === 'row' && chips.lit,
    controlNumber,
    drawing,
    offers
  })
  // The row is weighed at a change of layout: a keyboard, a resize, a text size, the row's own content, the pane's
  // height (the notices above the body change it with no change of the session's box or of the row's).
  // While a keyboard stands it gives way. With none, only a short window weighs the room: the answer
  // comes from the heights in pixels of the terminal's pane, the row's take and one terminal row, and
  // is the same whether the row is drawn or not.
  useLayoutEffect(() => {
    if (!wanted) return undefined
    const weigh = (): void => {
      const element = row.current
      screen.current = element?.closest<HTMLElement>('.m-session') ?? screen.current
      if (!keyboardUp && !lowRoom && !shortWindow()) {
        setGives(false)
        return
      }
      if (element !== null) took.current = pixelsTaken(element)
      const terminal = terminalRoom()
      const answer = rowGivesWay({
        keyboardUp,
        lowRoom,
        standing: element !== null,
        room:
          terminal === null || terminal.rowHeight <= 0 || took.current <= 0
            ? null
            : { pane: terminal.height, taken: took.current, rowHeight: terminal.rowHeight }
      })
      // A control of the row that has the focus as the row goes passes it to the terminal's own field.
      if (answer && element?.contains(document.activeElement) === true) {
        screen.current?.querySelector<HTMLElement>('[data-program-keyboard]')?.focus()
      }
      setGives(answer)
    }
    weigh()
    const watching = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(weigh)
    if (screen.current !== null) {
      watching?.observe(screen.current)
      const pane = screen.current.querySelector('.m-pane')
      if (pane !== null) watching?.observe(pane)
    }
    if (row.current !== null) watching?.observe(row.current)
    const media = typeof window.matchMedia === 'function' ? window.matchMedia(SHORT_WINDOW) : null
    media?.addEventListener('change', weigh)
    return () => {
      watching?.disconnect()
      media?.removeEventListener('change', weigh)
    }
  }, [wanted, gives, keyboardUp, lowRoom, terminalRoom])
  // The session screen that a pressed control had the focus in, when the press took the row away.
  const owed = useRef<Element | null>(null)
  // A launch takes the whole row with it, the pressed control too, and the focus it held would fall to
  // the page. It goes to where the person turns to the program next: the terminal's own keyboard.
  useEffect(() => {
    const screen = owed.current
    if (screen === null || drawing.kind === 'row') return
    owed.current = null
    screen.querySelector<HTMLElement>('[data-program-keyboard]')?.focus()
  })
  // The row's edge says more follow whenever the controls are wider than the row, at every width and text size.
  useLayoutEffect(() => {
    const element = row.current
    if (element === null) return undefined
    const measure = (): void => {
      showThatMoreFollow(element)
    }
    measure()
    if (typeof ResizeObserver === 'undefined') return undefined
    const watching = new ResizeObserver(measure)
    watching.observe(element)
    for (const child of Array.from(element.children)) watching.observe(child)
    return () => {
      watching.disconnect()
    }
  }, [offers, gives])
  if (offers === null || gives) return null
  const size = Math.max(LEAST_TARGET, target)
  // A dimmed start says what it waits for, in the words of the switch that gives the control, where control is not held.
  const waits = needsControl && !typing
  return (
    <div className="launch-chips" data-testid="launch-chips" data-needs-control={needsControl ? '' : undefined}>
      <div className="launch-chips-row" role="group" aria-label={CHIPS_NAME} ref={row}>
        {offers.map((offer) => (
          <CommitButton
            key={offer.plugin_id}
            data-offer={offer.plugin_id}
            disabled={!chips.lit || needsControl}
            guard={guard}
            aria-describedby={waits ? wordsId : undefined}
            style={{ minBlockSize: size }}
            onCommit={() => {
              const held = row.current?.contains(document.activeElement) === true
              if (chips.start(offer) && held) owed.current = row.current?.closest('.m-session') ?? null
            }}
          >
            <span>{chipName(offer)}</span>
          </CommitButton>
        ))}
      </div>
      {waits ? (
        <span className="visually-hidden" id={wordsId}>
          Take control
        </span>
      ) : null}
    </div>
  )
}
