/**
 * The row of controls above the place where the person types to a session's program: one press
 * starts each agent the host offers, at a prompt that is ready.
 *
 * The row comes and goes with the prompt, often, and never moves: it is drawn or it is not. It scrolls
 * sideways where its controls are wider than the screen. A launch the host refuses is explained in a
 * message in passing, which does not depend on the row being there: a launch takes the row away.
 */

import { useEffect, useRef, type ReactNode } from 'react'

import { CommitButton } from '../../components/ui'
import { CHIPS_NAME, chipName } from './launch-chips'
import { useLaunchChips, type LaunchChipsInput } from './useLaunchChips'
import './launch-chips.css'

/** The room a control has, in points, at the least. */
const LEAST_TARGET = 44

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
