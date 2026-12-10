/**
 * The row of controls above the place where the person types to a session's program: one press
 * starts each agent the host offers, at a prompt that is ready.
 *
 * The row comes and goes with the prompt, often, and never moves: it is drawn or it is not. It scrolls
 * sideways where its controls are wider than the screen. A launch the host refuses is explained in a
 * message in passing, which does not depend on the row being there: a launch takes the row away.
 */

import { useEffect, useLayoutEffect, useRef, type ReactNode } from 'react'

import { CommitButton } from '../../components/ui'
import { CHIPS_NAME, chipName } from './launch-chips'
import { useLaunchChips, type LaunchChipsInput } from './useLaunchChips'
import './launch-chips.css'

/** The room a control has, in points, at the least. */
const LEAST_TARGET = 44

/** How much of a control the row's edge leaves in sight, and how much it hides, in pixels. */
const PEEK = 16

/**
 * Where the controls are wider than the row, makes the row's edge cut one of them part way, so that
 * what is in sight says more follow. An edge that falls in the gap between two controls, or within
 * `PEEK` of a control's end, reads as the end of the row: the control it falls at is given room to
 * reach `PEEK` past the edge, added after its words so that the words stay where they were.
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
    control.style.minInlineSize = `${String(control.offsetWidth + more)}px`
    control.style.paddingInlineEnd = `${String(parseFloat(getComputedStyle(control).paddingInlineEnd) + more)}px`
    return
  }
}

/** The row of controls that start an agent, or nothing where the row has no place. */
export function LaunchChips({
  target,
  ...input
}: LaunchChipsInput & {
  /** The size of a target on this platform, in points. */
  readonly target: number
}): ReactNode {
  const chips = useLaunchChips(input)
  const { drawing } = chips
  const row = useRef<HTMLDivElement | null>(null)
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
  const offers = drawing.kind === 'row' ? drawing.offers : null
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
  }, [offers])
  if (drawing.kind !== 'row') return null
  const size = Math.max(LEAST_TARGET, target)
  return (
    <div className="launch-chips" data-testid="launch-chips">
      <div className="launch-chips-row" role="group" aria-label={CHIPS_NAME} ref={row}>
        {drawing.offers.map((offer) => (
          <CommitButton
            key={offer.plugin_id}
            data-offer={offer.plugin_id}
            disabled={!chips.lit}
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
    </div>
  )
}
