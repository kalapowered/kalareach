/**
 * What the conversation view of a session says where no agent runs: the palette of agent starts, and
 * the one line that stands in its place when no start can be made or no palette is wanted.
 *
 * The palette is the conversation's copy of the launch surface. It reads the surface on the link that
 * every agent read uses, which never holds the session's input, and draws it with the functions and
 * the words of the launch surface (`model/launch.ts`) as they are: one start for each offer the host
 * makes and, where no start can be made now, the surface's own reason. A start is pressed here and
 * made on the terminal view's own link (`useAgentStart`), so a start that is lit is one whose press
 * can bring the terminal and control with it: where nobody holds the input.
 */

import type { LaunchSurfaceReading } from '../../host/port'
import {
  drawing,
  SURFACE_WORDS,
  UNVERIFIED_WORDS,
  type LaunchDrawing,
  type LaunchOffers,
  type LaunchUnverifiedReason
} from '../../model/launch'
import type { Served } from './served'

/** The line where the host offers no agent. */
export const NO_OFFER_WORDS = 'No agent is set up on this computer.'

/** The line where an agent is bound and its conversation is not served: the way to it is the terminal. */
export const IN_TERMINAL_WORDS = 'This agent shows in Terminal.'

/** The line on the terminal view when a started agent's conversation is served. */
export const CONVERSATION_READY_WORDS = 'The conversation is ready.'

/** The line where the share does not hold the live screen. */
export const NO_LIVE_SCREEN_WORDS = 'This share does not include the live screen.'

/** What an empty conversation says while it is being read. */
export const READING_WORDS = 'Reading the conversation…'

/** What an empty conversation says where the opening is over and nothing was read. */
export const NOT_READ_WORDS = 'None of this conversation was read.'

/** What an empty conversation says where an agent is bound and it has said nothing. */
export const NO_MESSAGES_WORDS = 'No messages to show.'

/** What an empty conversation says where no agent is bound and the palette does not stand (the session is over). */
export const NO_CONVERSATION_WORDS = 'No conversation to show for this session. Choose Terminal.'

/** The reasons whose cure is at the terminal, where the person can look at what stands at the prompt. */
const TERMINAL_CURES: ReadonlySet<LaunchUnverifiedReason> = new Set([
  'not_at_prompt',
  'buffer_not_empty',
  'not_primary_prompt'
])

/** What the palette is decided from. */
export interface PaletteInput {
  /** Whether the opening and the host's answer about the conversation are settled. */
  readonly settled: boolean
  /** Whether the opening has ended or been refused. */
  readonly over: boolean
  /** Whether the share holds the live screen: false where it does not, undefined before the host says. */
  readonly liveScreen: boolean | undefined
  /** Whether an agent is bound to the session. */
  readonly bound: boolean
  readonly served: Served
  /** The newest reading of the launch surface on the session's own link, or null. */
  readonly reading: LaunchSurfaceReading | null
  /** Why the newest read failed, in words, or null. */
  readonly unread: string | null
  /** Whether this device holds the right to type. */
  readonly holdsRight: boolean
  /** Whether the host is in contact. */
  readonly connected: boolean
  /** Whether the mark of a session that this phone started stands: its first press may take over a holder. */
  readonly marked: boolean
}

/** What the conversation draws for the palette. */
export type PaletteState =
  /** Nothing: the opening or the host's answer is not settled, or the session is over, or an agent runs. */
  | { readonly kind: 'none' }
  /** The surface has not been read yet. */
  | { readonly kind: 'waiting' }
  /** An agent is bound and its conversation is not served. */
  | { readonly kind: 'in-terminal' }
  /** The host offers no agent. */
  | { readonly kind: 'no-offer' }
  /** No start is drawn, and why. `act` is whether the act that shows the terminal helps. */
  | { readonly kind: 'reason'; readonly words: string; readonly act: boolean }
  /** One start for each offer; `words` says why none is lit, where none is. */
  | {
      readonly kind: 'starts'
      readonly offers: LaunchOffers
      readonly lit: boolean
      readonly words: string | null
      readonly act: boolean
    }

/** The surface's own reason that no start is made at `drawn` now, or null where one can be. */
export function reasonOf(drawn: LaunchDrawing): { readonly words: string; readonly act: boolean } | null {
  switch (drawn.kind) {
    case 'live':
      return null
    case 'not_served':
      return { words: SURFACE_WORDS.notServed, act: false }
    case 'cannot_start':
      return { words: SURFACE_WORDS.cannotStart, act: false }
    case 'take_control':
      return { words: SURFACE_WORDS.takeControl, act: false }
    case 'instructions':
      return { words: UNVERIFIED_WORDS.stock_shell, act: false }
    case 'unverified':
      return { words: UNVERIFIED_WORDS[drawn.reason], act: TERMINAL_CURES.has(drawn.reason) }
    case 'not_held_here':
      if (drawn.input === 'held_elsewhere') return { words: SURFACE_WORDS.heldElsewhere, act: true }
      return drawn.input === 'withheld'
        ? { words: SURFACE_WORDS.cannotStart, act: false }
        : { words: SURFACE_WORDS.takeControl, act: false }
  }
}

/**
 * Whether a press of a start can bring control with it. Where nobody holds the input the press takes it.
 * Where another holder has it a take would end that holder's control without a sign, so only the mark of
 * a session that this phone just started takes it over.
 */
export function startable(drawn: LaunchDrawing, marked: boolean): boolean {
  switch (drawn.kind) {
    case 'live':
    case 'take_control':
      return true
    case 'not_held_here':
      return drawn.input === 'free' || (marked && drawn.input === 'held_elsewhere')
    case 'not_served':
    case 'cannot_start':
    case 'instructions':
    case 'unverified':
      return false
  }
}

/** The words for an armed start that could not be made: the surface's reason, whatever there is. */
export function unmadeWords(
  reading: LaunchSurfaceReading | null,
  holdsRight: boolean,
  connected: boolean
): string {
  if (!connected) return SURFACE_WORDS.notInContact
  if (reading === null) return UNVERIFIED_WORDS.no_fence
  if (reading.state === 'served' && reading.surface.offers.length === 0) return NO_OFFER_WORDS
  return reasonOf(drawing(reading, holdsRight))?.words ?? UNVERIFIED_WORDS.no_fence
}

/** Decides what the conversation draws for the palette. */
export function paletteOf(input: PaletteInput): PaletteState {
  const { settled, over, liveScreen, bound, served, reading, unread, holdsRight, connected, marked } = input
  if (!settled || over) return { kind: 'none' }
  if (bound) return served === 'absent' ? { kind: 'in-terminal' } : { kind: 'none' }
  if (liveScreen === false) return { kind: 'reason', words: NO_LIVE_SCREEN_WORDS, act: false }
  if (reading === null) {
    return unread === null
      ? { kind: 'waiting' }
      : { kind: 'reason', words: SURFACE_WORDS.unread(unread), act: false }
  }
  if (reading.state === 'not_served') return { kind: 'reason', words: SURFACE_WORDS.notServed, act: false }
  const { offers } = reading.surface
  if (offers.length === 0) return { kind: 'no-offer' }
  const drawn = drawing(reading, holdsRight)
  if (startable(drawn, marked)) {
    return connected
      ? { kind: 'starts', offers, lit: true, words: null, act: false }
      : { kind: 'starts', offers, lit: false, words: SURFACE_WORDS.notInContact, act: false }
  }
  const why = reasonOf(drawn)
  return {
    kind: 'starts',
    offers,
    lit: false,
    words: why?.words ?? null,
    act: why?.act ?? false
  }
}

/** What the conversation says where it holds nothing, or null where something else already says why. */
export function emptyWordsOf(input: {
  /** Whether the conversation has been read, whatever it held. */
  readonly read: boolean
  /** Whether the read was refused: a notice above the conversation says so. */
  readonly refused: boolean
  readonly over: boolean
  readonly settled: boolean
  readonly bound: boolean
  readonly palette: PaletteState
}): string | null {
  const { read, refused, over, settled, bound, palette } = input
  if (read && refused) return null
  if (!read) return over ? NOT_READ_WORDS : READING_WORDS
  if (!over && (!settled || palette.kind === 'waiting')) return READING_WORDS
  if (palette.kind !== 'none') return null
  return bound ? NO_MESSAGES_WORDS : NO_CONVERSATION_WORDS
}
