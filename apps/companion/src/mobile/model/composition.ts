/**
 * What an input method's composition may send to the program. A composition is one transaction: its
 * text goes once, at its end, and only where it ends inside the program's field while the field has
 * the focus under the control this device held when it began. Anything that leaves the composition
 * (the focus going elsewhere, the keyboard lowered, the page hidden, the screen left, control lost
 * and taken again) drops it, whatever order an engine delivers its events in: the end of a
 * composition can come before the blur, with the focus and the control unchanged at that instant, so
 * the field decides one task later, after every exit that the screen itself makes has marked it.
 */

/** Every way a composition is left. Each one drops it. */
export const EXITS = [
  'blur',
  'hidden',
  'keyboard-dismissed',
  'screen-left',
  'control-lost',
  'control-retaken',
  'output',
  'view-switch',
  'back',
  'settings',
  'tray'
] as const

export type Exit = (typeof EXITS)[number]

/** What is known when the task after a composition's end runs. */
export interface Ending {
  /** Whether an exit marked the composition as left. */
  readonly dropped: boolean
  /** Whether the program's field still has the focus. */
  readonly focused: boolean
  /** The control's lease when the composition began, or null where this device held none. */
  readonly began: number | null
  /** The control's lease now, or null where this device holds none. */
  readonly now: number | null
}

/** Whether the text of an ended composition goes to the program. */
export function compositionSends(ending: Ending): boolean {
  return !ending.dropped && ending.focused && ending.began !== null && ending.began === ending.now
}
