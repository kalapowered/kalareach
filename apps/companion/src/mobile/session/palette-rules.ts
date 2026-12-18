/**
 * What the conversation view of a session says where no agent runs: the palette of agent starts, and
 * the one line that stands in its place when no start can be made or no palette is wanted.
 *
 * The palette is the conversation's copy of the launch surface. It reads the surface on the link that
 * every agent read uses, which never holds the session's input, and draws it with the functions and
 * the words of the launch surface (`model/launch.ts`) as they are: one start for each offer the host
 * makes and, where no start can be made now, the surface's own reason. A start is pressed here and
 * made on the terminal view's own link (`useAgentStart`). What the palette reads is the session link's
 * answer of this visit of the conversation and can be old by the time of a press, so a lit start only says
 * that nobody held the input when it was read: the press takes control only where the terminal view's own
 * read, made after the press, says that nobody holds it.
 *
 * Where an agent is bound, the foot holds the agent's own terminal commands
 * instead, as its package declares them for the installed version: a list whose entries show the terminal,
 * or one line where that version is not listed. A list of commands is no message and hides nothing of the
 * history, so `emptyWordsOf` still says `No messages to show.` beside it.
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
import type { TerminalCommand, TerminalCommandsReading } from '../../model/terminal-commands'
import type { Served } from './served'

/** The line where the host offers no agent. */
export const NO_OFFER_WORDS = 'No terminal shortcuts for this session.'

/** How many names of agents without a program the line that tells of them gives before it counts the rest. */
const NAMED_MISSING = 3

/**
 * The line under the starts where the host looked for the program of an agent it offers and did not find it:
 * the agents' names as the host gives them, and the one thing to do after an install. Null where none is missing.
 */
export function missingWords(names: readonly string[]): string | null {
  if (names.length === 0) return null
  const named = names.slice(0, NAMED_MISSING).join(', ')
  const rest = names.length - NAMED_MISSING
  return `Not found: ${rest > 0 ? `${named} and ${rest} more` : named}. Just installed? Run kr in a terminal.`
}

/** The line where an agent is bound and its conversation is not served: the way to it is the terminal. */
export const IN_TERMINAL_WORDS = 'This agent shows in Terminal.'

/** The line where an agent's package is not qualified for the installed version: its commands are typed in the terminal. */
export const UNLISTED_WORDS = 'This version has no command list, so use Terminal.'

/** What an entry of the agent's commands says to assistive technology: the press shows the terminal and nothing more. */
export const SHOWS_TERMINAL_WORDS = 'Shows Terminal'

/** The line above the agent's commands: the agent's name, where the page has one, and `commands`. */
export function commandsWords(agent: string | null): string {
  return agent === null ? 'Commands' : `${agent} commands`
}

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
  /** Whether the host is in contact: null before the shell's first answer, when it is not known. */
  readonly connected: boolean | null
  readonly unreadHost: string | null
  /** What the bound agent says of its own terminal commands, or null where it was not read or the host's document was refused. */
  readonly terminalCommands: TerminalCommandsReading | null
  /** The name that the page shows for the bound agent, or null where it has none. */
  readonly agentName: string | null
  /**
   * The plugins whose program the host looked for and did not find, as this visit's setup read says; empty where
   * that read was not made or the host could not say. The offers of these are not drawn.
   */
  readonly notFound: readonly string[]
}

/** What the conversation draws for the palette. */
export type PaletteState =
  /** Nothing: the opening or the host's answer is not settled, or the session is over, or an agent runs. */
  | { readonly kind: 'none' }
  /** The surface has not been read yet. */
  | { readonly kind: 'waiting' }
  /** An agent is bound and its conversation is not served. */
  | { readonly kind: 'in-terminal' }
  /** The host offers no agent that can be started: `missing` names the offers left out for want of a program. */
  | { readonly kind: 'no-offer'; readonly missing: readonly string[] }
  /**
   * An agent is bound and its package lists its terminal commands for the
   * installed version. `act` is whether each entry shows the terminal: it is not where the share does not
   * hold the live screen.
   */
  | {
      readonly kind: 'commands'
      readonly heading: string
      readonly commands: readonly TerminalCommand[]
      readonly act: boolean
    }
  /** An agent is bound and its package does not list its commands for the installed version. */
  | { readonly kind: 'unlisted'; readonly act: boolean }
  /** No start is drawn, and why. `act` is whether the act that shows the terminal helps. */
  | { readonly kind: 'reason'; readonly words: string; readonly act: boolean }
  /**
   * One start for each offer; `words` says why none is lit, where none is. `prompt` is the identity of the
   * prompt that the reading proved, which a press must meet again at its release, or empty where none was.
   */
  | {
      readonly kind: 'starts'
      readonly offers: LaunchOffers
      /** The names of the offers left out for want of a program. */
      readonly missing: readonly string[]
      readonly lit: boolean
      readonly words: string | null
      readonly act: boolean
      readonly prompt: { readonly generation: string; readonly revision: string }
    }

/** The identity of the prompt that a served reading proved, or empty strings where it proved none. */
function promptOf(reading: LaunchSurfaceReading): { readonly generation: string; readonly revision: string } {
  if (reading.state !== 'served' || reading.surface.editor.state !== 'verified') return { generation: '', revision: '' }
  const { prompt_generation: generation, buffer_revision: revision } = reading.surface.editor
  return { generation, revision }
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
 * Whether a press of a start can bring control with it, by what the palette's own read says. Where nobody
 * holds the input a press arms the offer; the take itself waits for the terminal view's read. Where another
 * holder has it a take would end that holder's control without a sign, so a press never takes the input of a
 * holder that a read shows and arms nothing there: the starts are dimmed, the holder is named, and the person
 * takes control by the terminal's own act.
 */
export function startable(drawn: LaunchDrawing): boolean {
  switch (drawn.kind) {
    case 'live':
    case 'take_control':
      return true
    case 'not_held_here':
      return drawn.input === 'free'
    case 'not_served':
    case 'cannot_start':
    case 'instructions':
    case 'unverified':
      return false
  }
}

/**
 * The holder's reason, where this device may type and a reading says that another connection holds the
 * input: whatever the editor's state is, since the holder is what the person can do something about.
 */
export function holderReason(
  reading: LaunchSurfaceReading,
  holdsRight: boolean
): { readonly words: string; readonly act: true } | null {
  if (!holdsRight || reading.state !== 'served' || reading.surface.input !== 'held_elsewhere') return null
  return { words: SURFACE_WORDS.heldElsewhere, act: true }
}

/**
 * The words for an armed start that could not be made: the surface's reason, or null where the reading has
 * none (an offer that left the row or changed its command while the starts that stand say what is offered).
 * `holding` is whether control is being taken for this start or is held: the instruction to take it applies to
 * neither, so a reading that only says to take control gives no words then.
 */
export function unmadeWords(
  reading: LaunchSurfaceReading | null,
  holdsRight: boolean,
  connected: boolean,
  holding: boolean
): string | null {
  if (!connected) return SURFACE_WORDS.notInContact
  if (reading === null) return UNVERIFIED_WORDS.no_fence
  if (reading.state === 'served' && reading.surface.offers.length === 0) return NO_OFFER_WORDS
  const words = (holderReason(reading, holdsRight) ?? reasonOf(drawing(reading, holdsRight)))?.words ?? null
  return holding && words === SURFACE_WORDS.takeControl ? null : words
}

/** What the conversation draws for a bound agent, from what its package says of its commands. */
function commandsOf(read: TerminalCommandsReading | null, agent: string | null, act: boolean): PaletteState {
  if (read === null || read.state === 'none_declared') return { kind: 'none' }
  if (read.state === 'build_not_qualified') return { kind: 'unlisted', act }
  if (read.commands.length === 0) return { kind: 'none' }
  return { kind: 'commands', heading: commandsWords(agent), commands: read.commands, act }
}

/** Whether the palette stands beside the history and not in place of it: a list of commands is not a message, and says nothing of an empty history. */
function besideHistory(palette: PaletteState): boolean {
  return palette.kind === 'none' || palette.kind === 'commands' || palette.kind === 'unlisted'
}

/** Decides what the conversation draws for the palette. */
export function paletteOf(input: PaletteInput): PaletteState {
  const { settled, over, liveScreen, bound, served, reading, unread, holdsRight, connected } = input
  if (!settled || over) return { kind: 'none' }
  const noLiveScreen: PaletteState = { kind: 'reason', words: NO_LIVE_SCREEN_WORDS, act: false }
  if (bound) {
    // The current binding can declare terminal commands without a message stream.
    const commands = commandsOf(input.terminalCommands, input.agentName, liveScreen === true)
    if (commands.kind !== 'none' || served !== 'absent') return commands
    return liveScreen === false ? noLiveScreen : { kind: 'in-terminal' }
  }
  // With no agent a share without the live screen is told before the reading: where the terminal cannot be
  // shown, no line sends the person to it.
  if (liveScreen === false) return noLiveScreen
  if (reading === null) {
    // Out of contact nothing can be read: the contact is told, whatever the failed read said. Where the contact is not
    // known yet (before the shell's first answer) nothing is told of it: the palette waits as it did.
    if (connected === false) return { kind: 'reason', words: input.unreadHost ?? SURFACE_WORDS.notInContact, act: false }
    return unread === null
      ? { kind: 'waiting' }
      : { kind: 'reason', words: SURFACE_WORDS.unread(unread), act: false }
  }
  if (reading.state === 'not_served') return { kind: 'reason', words: SURFACE_WORDS.notServed, act: false }
  // An offer whose program the host looked for and did not find is not drawn, and is named in a line beside the starts.
  const offers = reading.surface.offers.filter((offer) => !input.notFound.includes(offer.plugin_id))
  const missing = reading.surface.offers
    .filter((offer) => input.notFound.includes(offer.plugin_id))
    .map((offer) => offer.label)
  if (offers.length === 0) return { kind: 'no-offer', missing }
  const prompt = promptOf(reading)
  // Where the contact is not known yet (before the shell's first answer) nothing is told of it and nothing is lit: the
  // palette waits, as it does with no reading.
  if (connected === null) return { kind: 'waiting' }
  // Contact is told before the holder and the editor's state: out of contact an old reading names a holder
  // that may be gone, and the Terminal act it would offer cannot reach the terminal.
  if (!connected || (holdsRight && !reading.contact)) return { kind: 'starts', offers, missing, lit: false, words: input.unreadHost ?? SURFACE_WORDS.notInContact, act: false, prompt }
  // The holder is told before the editor's state, and the Terminal act is offered with it.
  const holder = holderReason(reading, holdsRight)
  if (holder !== null) return { kind: 'starts', offers, missing, lit: false, words: holder.words, act: holder.act, prompt }
  const drawn = drawing(reading, holdsRight)
  if (startable(drawn)) return { kind: 'starts', offers, missing, lit: true, words: null, act: false, prompt }
  const why = reasonOf(drawn)
  return {
    kind: 'starts',
    offers,
    missing,
    lit: false,
    words: why?.words ?? null,
    act: why?.act ?? false,
    prompt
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
  // Where the conversation was read and only the palette waits for the launch surface, nothing is said: the
  // conversation is not being read.
  if (!over && !settled) return READING_WORDS
  if (!besideHistory(palette)) return null
  return bound ? NO_MESSAGES_WORDS : NO_CONVERSATION_WORDS
}
