/**
 * Control mode and view mode, and which of them owns the wheel.
 *
 * A raw terminal view has one input and two possible owners. In control mode the application inside
 * the terminal owns the pointer: a wheel event is the application's scroll, and a control of the
 * view's that consumed it would make `less` and `vim` unusable. A program that reports no mouse
 * has no wheel to lose, so there the wheel moves the window, which is a choice of presentation and
 * never touches who holds the input. In view mode the person is reading
 * the screen rather than driving the program, so the view owns the wheel: it moves the window across
 * the session, up into its history and down its live screen, and a zoom gesture makes the text
 * larger or smaller.
 *
 * The switch is explicit in both directions. Nothing here infers a mode from how fast a wheel
 * turned or whether a modifier was held. Control mode is taking control of the session's input: a
 * view opens in view mode, taking nothing from anyone, and is in control mode from the person's own
 * take until they look around or the session ends control.
 *
 * The raw views on the desktop and the phone also share what they say: how the host presents a
 * view, directly or as a viewport, and why, from the view's own attachment; where its palette came
 * from; the words for attaching, waiting and where the window is; and what a screen warns of.
 */

import type {
  AttachmentSummary,
  PaletteState,
  PresentationReason,
  TerminalPresentationMode
} from '@kalareach/protocol'

import type { TerminalControl, TerminalNote, TerminalScreen, TerminalWheel } from '../host/port'

/** Who owns the pointer. */
export type ViewMode = 'control' | 'view'

/**
 * The mode a view is in: control mode from the person's take, while the view takes control and
 * while it holds it, and view mode otherwise.
 */
export function modeOf(control: TerminalControl | null): ViewMode {
  return control?.state === 'taking' || control?.state === 'controlling' ? 'control' : 'view'
}

/** What a view says while it asks the session for control. */
export const ASKING = 'Asking the session for control…'

/**
 * What a view says of a place it restored when it is not the place the person left: the fact first,
 * and none says where the window is, which the position words say.
 */
export function noteWords(note: TerminalNote): string {
  switch (note) {
    case 'gone':
      return 'Your place is no longer in the history.'
    case 'different':
      return 'This may not be where you were.'
    case 'unavailable':
      return 'Your place could not be restored.'
  }
}

/** What the desktop says while it holds no screen to move, in place of how to move around. */
export const MOVES_LATER = "You can move the window once the session's screen is here."

/**
 * What a view says of the wheel while it controls the program, after its keys: that the program
 * gets it, or why a turn does not reach the program, in words that end with the way to scroll. A
 * program that reports no mouse has no wheel to take a turn from, so the wheel moves the window and
 * there is nothing to say. `null` is a screen the view does not hold yet: no turn is sent there, so
 * nothing is said of one.
 */
export function wheelWords(wheel: TerminalWheel | null): string | null {
  switch (wheel) {
    case 'reaches':
      return 'The program gets the wheel.'
    case null:
    case 'unreported':
      return null
    case 'unwritable':
      return 'The program asks for the wheel in a form this view cannot send. Look around to scroll.'
  }
}

/** The name of the control that brings a window in the history back to the live screen. */
export const LIVE = 'Live'

/** What that control is called to a screen reader, whose words say where it goes. */
export const LIVE_NAME = 'Back to the live screen'

/** Whether a screen's window is in the history, above the live screen. */
export function aboveLive(screen: TerminalScreen | null): boolean {
  return screen !== null && screen.window.above > 0
}

/** What a wheel event turns into. */
export type WheelOutcome =
  /** The application's own wheel, turned at the cell under the pointer. */
  | { readonly kind: 'application' }
  /** Used by the view to zoom. */
  | { readonly kind: 'zoom'; readonly steps: number }
  /**
   * Used by the view to move its window, by this many pixels: to the right and down when positive,
   * as a wheel turned down moves a page down.
   */
  | { readonly kind: 'pan'; readonly across: number; readonly down: number }

/** One wheel event, in the terms both modes understand. */
export interface Wheel {
  readonly deltaX: number
  readonly deltaY: number
  /** True when the platform reports this as a zoom gesture rather than a scroll. */
  readonly zoomGesture: boolean
  /** True when Shift is held, which turns a vertical wheel sideways. */
  readonly sideways: boolean
}

/**
 * Decides what one wheel event does.
 *
 * In control mode the answer is the application's, including when a modifier is held: a modifier
 * is a thing the application may itself interpret, and the view taking it would be the same theft
 * in a different shape. The one exception is a program that reports no mouse (`program` is
 * `unreported`): it has no wheel to take a turn from, so a turn moves the window as in view mode,
 * except for a zoom gesture, which stays the application's. `program` is the program's wheel while
 * this view controls it, and null otherwise.
 */
export function routeWheel(mode: ViewMode, wheel: Wheel, program: TerminalWheel | null): WheelOutcome {
  if (mode === 'control' && (program !== 'unreported' || wheel.zoomGesture)) {
    return { kind: 'application' }
  }
  if (wheel.zoomGesture) {
    return { kind: 'zoom', steps: -Math.sign(wheel.deltaY) }
  }
  // A wheel with no sideways axis turns sideways with Shift, as it scrolls a page sideways.
  if (wheel.sideways && wheel.deltaX === 0) {
    return { kind: 'pan', across: wheel.deltaY, down: 0 }
  }
  return { kind: 'pan', across: wheel.deltaX, down: wheel.deltaY }
}

/** The zoom steps this view offers, as multiples of the base cell size. */
export const ZOOM_STEPS = [0.75, 0.875, 1, 1.125, 1.25, 1.5, 1.75, 2] as const

/** The index of the unscaled step. */
export const ZOOM_DEFAULT_INDEX = 2

/** Moves the zoom by some steps, staying inside the range. */
export function zoomBy(index: number, steps: number): number {
  return Math.max(0, Math.min(ZOOM_STEPS.length - 1, index + steps))
}

/** What the palette's source is called, in words. */
export function describeProvenance(source: PaletteState['source']): string {
  switch (source) {
    case 'profile_default':
      return "the profile's default"
    case 'client_preference':
      return "the creating terminal's colours"
    case 'light_preset':
      return 'the light preset'
    case 'dark_preset':
      return 'the dark preset'
    case 'explicit_change':
      return 'changed after the session began'
    default:
      return 'not recorded'
  }
}

/** What a view says while it attaches to its session, before the host has answered. */
export const ATTACHING = 'Attaching to this session…'

/** What a view says when it has no complete screen to draw and has waited for one. */
export const WAITING = "Waiting for the session's screen…"

/** How long a view with a frame to keep waits before it says it is waiting. */
export const SLOW_MS = 250

/** A count of rows in words. */
function rowsOf(count: number): string {
  return count === 1 ? '1 row' : `${count} rows`
}

/**
 * Where a view's window is, in words, or null when it holds the whole of the live screen: which of
 * the session's columns and lines it shows, or how far above the live screen a window in the
 * history starts, and when that is the oldest the session keeps.
 */
export function placeOf(screen: TerminalScreen): string | null {
  const window = screen.window
  if (window.above > 0) {
    const oldest = screen.room.up === 0 ? ', the oldest the session keeps' : ''
    return `Showing the history, ${rowsOf(window.above)} above the live screen${oldest}.`
  }
  const columns = Number(screen.dimensions.columns)
  const rows = Number(screen.dimensions.rows)
  if (window.columns >= columns && window.rows >= rows) return null
  const across = `columns ${window.column + 1}–${window.column + window.columns}`
  const down = `lines ${window.line + 1}–${window.line + window.rows}`
  return `Showing ${across} and ${down} of the session's ${columns}×${rows}.`
}

/** Something a screen is missing, with the words a view shows for it. */
export interface ScreenWarning {
  /** Which warning it is, as the view's markup names it. */
  readonly id: 'substituted-count' | 'rows-truncated' | 'screen-degraded'
  readonly words: string
}

/**
 * What a screen warns of, in the order both views show it: what was left blank, which is what
 * native code could not place and the pieces the view's own renderer drew as blank cells
 * (`leftBlankHere`); lines the session cut short; and a screen the session shortened.
 */
export function warningsOf(screen: TerminalScreen, leftBlankHere: number): readonly ScreenWarning[] {
  const warnings: ScreenWarning[] = []
  const blank = screen.replaced + leftBlankHere
  if (blank > 0) warnings.push({ id: 'substituted-count', words: `${blank} left blank` })
  if (screen.lines.some((line) => line.truncated)) {
    warnings.push({ id: 'rows-truncated', words: 'Rows cut short' })
  }
  if (screen.degraded) warnings.push({ id: 'screen-degraded', words: 'Shortened by the session' })
  return warnings
}

/**
 * Why the host shows an attachment a viewport of the session rather than its live output, in the
 * host's own words: each reason with the sentence the protocol gives it for a person.
 */
export const PRESENTATION_REASONS: Readonly<Record<PresentationReason, string>> = {
  no_terminal_profile:
    "its client declared no terminal profile, so what the session's output would do on its terminal is not known",
  unqualified_terminal_profile:
    'the terminal profile its client declared is not one this build has qualified',
  size_mismatch: "its size is not the session's",
  history_window: 'its window is above the live screen',
  stream_not_carryable:
    "the session's output is no longer something a terminal can be handed as it is",
  restoration_incomplete:
    'the screen it was last given could not carry everything the application addresses',
  awaiting_parser_boundary:
    "forwarding waits for the session's output to reach the end of a sequence"
}

/** How the host presents one view, and the sentence the view says it with. */
export interface Presentation {
  /** What the host said: the live output directly, a viewport, or nothing for this view. */
  readonly state: TerminalPresentationMode | 'unreported'
  /** The host's reason for a viewport, or null when it gave none. */
  readonly reason: PresentationReason | null
  readonly sentence: string
}

/**
 * How the host presents one view, from its own attachment's summary.
 *
 * A viewport is given with the host's reason in the host's words. A viewport with no reason, which
 * is how a worker built before reasons reports every viewport, says that no reason was reported
 * and is never taken for a direct presentation. A direct presentation has no reason.
 */
export function presentationOf(own: AttachmentSummary): Presentation {
  if (own.presentation === null) {
    return {
      state: 'unreported',
      reason: null,
      sentence: 'The host reports no presentation for this view.'
    }
  }
  if (own.presentation === 'direct') {
    return { state: 'direct', reason: null, sentence: "This view is shown the session's output directly." }
  }
  const reason = own.presentation_reason ?? null
  return reason === null
    ? {
        state: 'viewport',
        reason: null,
        sentence: 'This view is shown a viewport. The host reported no reason for it.'
      }
    : {
        state: 'viewport',
        reason,
        sentence: `This view is shown a viewport because ${PRESENTATION_REASONS[reason]}.`
      }
}
