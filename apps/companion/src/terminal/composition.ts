/**
 * What an input method's composition may send to the program. A composition is one transaction: its
 * text goes once, at its end, and only where it ends inside the program's field while the field has
 * the focus under the control this device held when it began. Anything that leaves the composition
 * (the focus going elsewhere, the keyboard lowered, the page hidden, the screen left, control lost
 * and taken again) drops it, whatever order an engine delivers its events in: the end of a
 * composition can come before the blur, with the focus and the control unchanged at that instant, so
 * the field decides one task later, after every exit that the screen itself makes has marked it.
 *
 * The exits the field marks itself are the focus leaving, the page being hidden and the field going.
 * The screen marks the rest, each in the handler that makes it: the keyboard lowered while the field
 * has the focus (Android's Back lowers it and the input method then ends its composition, which the
 * field would send), the view switch, the output opening and closing, the way back, and the control
 * given up or taken. Opening or closing the tray is not an exit: it takes no focus, so the composition
 * goes on and is sent when it ends. The limit: a keyboard whose lowering the page measures only after
 * the task that decides the composition has run is not seen in time, and the word is sent.
 */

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
