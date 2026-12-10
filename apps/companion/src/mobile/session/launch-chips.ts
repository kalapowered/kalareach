/**
 * When the row of agent controls shows in a session on the phone, and what it says.
 *
 * The row stands above the place where the person types to the program. It shows only while the
 * newest reading of the launch surface says the prompt is ready, the host offers an agent, no launch
 * of this screen is in flight, this device holds the right a launch needs and this screen lets the
 * person type to the program now. Each condition is its own answer so that a person, and a test, can
 * tell which one keeps the row away.
 */

import type { LaunchShell } from '@kalareach/protocol'

import type { LaunchSurfaceReading } from '../../host/port'
import { drawing, type LaunchOffer, type LaunchOffers } from '../../model/launch'

/** What the row's conditions are decided from. */
export interface ChipsConditions {
  /** The newest reading of the launch surface, or null where there is none. */
  readonly reading: LaunchSurfaceReading | null
  /** Whether this device holds the right that a launch needs. */
  readonly holdsRight: boolean
  /** Whether this screen lets the person type to the program now. */
  readonly typing: boolean
  /** Whether a launch of this screen is in flight. */
  readonly inFlight: boolean
}

/** The condition that keeps the row away, the first of them in this order. */
export type ChipsAbsence = 'right' | 'typing' | 'flight' | 'prompt' | 'offers'

/** What the row draws: the agents to start and the prompt a press quotes, or why it is not drawn. */
export type ChipsDrawing =
  | {
      readonly kind: 'row'
      readonly offers: LaunchOffers
      readonly shell: LaunchShell | null
      readonly promptGeneration: string
      readonly bufferRevision: string
    }
  | { readonly kind: 'absent'; readonly because: ChipsAbsence }

/** Decides the row from its five conditions. */
export function chipsDrawing(conditions: ChipsConditions): ChipsDrawing {
  const { reading, holdsRight, typing, inFlight } = conditions
  if (!holdsRight) return { kind: 'absent', because: 'right' }
  if (!typing) return { kind: 'absent', because: 'typing' }
  if (inFlight) return { kind: 'absent', because: 'flight' }
  const drawn = reading === null ? null : drawing(reading, holdsRight)
  if (drawn === null || drawn.kind !== 'live') return { kind: 'absent', because: 'prompt' }
  if (drawn.offers.length === 0) return { kind: 'absent', because: 'offers' }
  return {
    kind: 'row',
    offers: drawn.offers,
    shell: drawn.shell,
    promptGeneration: drawn.promptGeneration,
    bufferRevision: drawn.bufferRevision
  }
}

/** The name of the control that starts one offer, as the host gives the offer's label. */
export function chipName(offer: LaunchOffer): string {
  return `Start ${offer.label}`
}

/** The accessible name of the row. */
export const CHIPS_NAME = 'Start an agent'
