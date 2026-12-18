/**
 * When the row of agent controls shows in a session on the phone, and what it says.
 *
 * The row stands above the place where the person types to the program. It shows only while the
 * newest reading of the launch surface says the prompt is ready, the host offers an agent, no launch
 * of this screen is in flight, this device holds the right a launch needs and this screen lets the
 * person type to the program now. Each condition is its own answer so that a person, and a test, can
 * tell which one keeps the row away.
 *
 * Where only control keeps the row away, its place stays: the foot has the row's height before control
 * and after it, so that nothing in the foot comes or goes at the take.
 */

import type { LaunchShell } from '@kalareach/protocol'

import type { LaunchSurfaceReading } from '../../host/port'
import { drawing, offersFound, type LaunchOffer, type LaunchOffers } from '../../model/launch'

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
  /** The plugins whose program the host looked for and did not find: the row draws no control for their offers. */
  readonly notFound: readonly string[]
}

/** The condition that keeps the row away, the first of them in this order. */
export type ChipsAbsence = 'right' | 'typing' | 'flight' | 'prompt' | 'offers' | 'look'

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

/** Decides the row from its five conditions, and from the offers left once those with no program are out (`offersFound`). */
export function chipsDrawing(conditions: ChipsConditions): ChipsDrawing {
  const { reading, holdsRight, typing, inFlight, notFound } = conditions
  if (!holdsRight) return { kind: 'absent', because: 'right' }
  if (!typing) return { kind: 'absent', because: 'typing' }
  if (inFlight) return { kind: 'absent', because: 'flight' }
  const drawn = reading === null ? null : drawing(reading, holdsRight)
  if (drawn === null || drawn.kind !== 'live') return { kind: 'absent', because: 'prompt' }
  const offers = offersFound(drawn.offers, notFound)
  if (offers.length === 0) return { kind: 'absent', because: 'offers' }
  return {
    kind: 'row',
    offers,
    shell: drawn.shell,
    promptGeneration: drawn.promptGeneration,
    bufferRevision: drawn.bufferRevision
  }
}

/** What the row's place is decided from: the row's conditions that taking control does not change, and the view. */
export interface PlaceConditions {
  /** The newest reading of the launch surface, or null where there is none. */
  readonly reading: LaunchSurfaceReading | null
  /** Whether this device holds the right that a launch needs. */
  readonly holdsRight: boolean
  /** Whether a launch of this screen is in flight. */
  readonly inFlight: boolean
  /** Whether the terminal view stands: the row is never drawn in the conversation, and keeps no place there. */
  readonly terminal: boolean
  /** The plugins whose program the host looked for and did not find: their offers keep no place. */
  readonly notFound: readonly string[]
}

/**
 * The agents of the row whose place is kept while the row is not drawn because control is not taken
 * yet, is given back, or is held and its fence is not proved yet; nothing where no row follows control.
 * The row follows control wherever this phone can take it by its rights: where the host offers agents,
 * this device holds the right, and the reading says that nobody holds the input (no fence stands before
 * control, and control makes the prompt one a launch can be installed at), that the computer's window or
 * another device holds it and this phone may take it (with a verified prompt, or with one that is not
 * verified because no fence stands, the reader is in the middle of an editing step, or the prompt changed
 * since it was last checked: the take brings the fence), that this phone holds it, or that this phone holds
 * it and the reader has not proved the fence yet. It has no place where control cannot come to this phone
 * (no right, the input withheld, the session ended, a launch in flight, or no terminal view), nor where text
 * stands on the prompt, the shell is at no prompt, or the prompt is not ready for another reason (no row comes
 * after a take there). The place has the row's own height, so the foot keeps its height through a take, a
 * takeover and the fence's exchange.
 */
export function chipsPlace({ reading, holdsRight, inFlight, terminal, notFound }: PlaceConditions): LaunchOffers | null {
  if (!terminal || !holdsRight || inFlight || reading === null) return null
  if (reading.state !== 'served') return null
  const { surface } = reading
  const drawn = drawing(reading, holdsRight)
  // Where this phone can take control by its rights, or holds it and the fence is not verified yet, a row follows.
  const follows =
    drawn.kind === 'live' ||
    // Nobody holds the input and no fence stands: the take brings the fence.
    drawn.kind === 'take_control' ||
    // The input is free, or the computer's window or another device holds it and this phone may take it. The host
    // does not let it be taken where it withholds it.
    (drawn.kind === 'not_held_here' && drawn.input !== 'withheld') ||
    // This phone holds the input and the reader has not proved the fence yet: the take is made and the row is on its way.
    (drawn.kind === 'unverified' &&
      surface.input === 'held_here' &&
      (drawn.reason === 'no_fence' || drawn.reason === 'reader_pending')) ||
    // The computer's window or another device holds the input and the prompt is not verified, for a reason that a
    // take and the reader's next step cure: the take brings the fence and the row follows. Not text on the prompt
    // (`buffer_not_empty`): no row comes after that.
    (drawn.kind === 'unverified' &&
      surface.input === 'held_elsewhere' &&
      (drawn.reason === 'no_fence' ||
        drawn.reason === 'reader_pending' ||
        drawn.reason === 'changed_since_fence'))
  if (!follows) return null
  const offers = offersFound(surface.offers, notFound)
  return offers.length > 0 ? offers : null
}

/** The name of the control that starts one offer, as the host gives the offer's label. */
export function chipName(offer: LaunchOffer): string {
  return `Try ${offer.label}`
}

/** The accessible name of the row. */
export const CHIPS_NAME = 'Terminal shortcuts'
