/**
 * The row of controls above the place where the person types to a session's program: one press
 * starts each agent the host offers, at a prompt that is ready.
 *
 * The row comes and goes with the prompt, often, and never moves: it is drawn or it is not. It scrolls
 * sideways where its controls are wider than the screen. A launch the host refuses is explained in one
 * line under it.
 */

import type { ReactNode } from 'react'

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
  if (drawing.kind !== 'row') return null
  const size = Math.max(LEAST_TARGET, target)
  return (
    <div className="launch-chips" data-testid="launch-chips">
      <div className="launch-chips-row" role="group" aria-label={CHIPS_NAME}>
        {drawing.offers.map((offer) => (
          <CommitButton
            key={offer.plugin_id}
            data-offer={offer.plugin_id}
            disabled={!chips.lit}
            style={{ minBlockSize: size }}
            onCommit={() => {
              chips.start(offer)
            }}
          >
            <span>{chipName(offer)}</span>
          </CommitButton>
        ))}
      </div>
      {chips.refusal === null ? null : (
        <p className="launch-chips-line small" role="status" data-testid="launch-chips-line">
          {chips.refusal}
        </p>
      )}
    </div>
  )
}
