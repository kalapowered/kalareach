/**
 * What a tap on a key of the row does: a modifier is held for the next key; any other key is sent to
 * the program as its press and its release.
 *
 * A key reaches the program only while this device holds the control, and the row's keys are off
 * otherwise. This is the second place that says so: a tap that reaches here without the control sends
 * nothing and leaves the held modifiers as they were. A press that began under another control (one
 * that was lost and taken again before the finger lifted) is no tap of this one and does the same.
 */

import type { ProgramInput } from '../../host/port'
import { pressModifier, rowKey, sameOrigin, type AccessoryKey, type Latch, type PressOrigin } from '../model/accessory'

export interface KeyTap {
  readonly key: AccessoryKey
  readonly locks: { readonly capsLock: boolean; readonly numLock: boolean }
  /** Whether this device holds the control of the terminal now. */
  readonly held: boolean
  /** What the press began under, or null for a tap that no pointer began (a key of the keyboard, a screen reader). */
  readonly began: PressOrigin | null
  /** What the terminal and its control are now. */
  readonly now: PressOrigin
  readonly latch: Latch
  /** Sets the modifiers held for the next key. */
  readonly setLatch: (next: Latch) => void
  /** Takes the modifiers held for this key, which are let go as it takes them. */
  readonly takeLatch: () => Latch
  /** Sends one input to the program, through the terminal view. */
  readonly toProgram: (input: ProgramInput) => Promise<void>
}

export function tapKey({ key, locks, held, began, now, latch, setLatch, takeLatch, toProgram }: KeyTap): void {
  if (!held) return
  if (began !== null && !sameOrigin(began, now)) return
  const modifier = key.modifier
  if (modifier !== undefined) {
    setLatch(pressModifier(latch, modifier))
    return
  }
  // A tap is reported once it has ended: its press, then its release, with what the row held for it.
  const typed = rowKey(key, takeLatch(), locks)
  if (typed === null) return
  for (const event of ['press', 'release'] as const) {
    toProgram({ kind: 'key', event, ...typed }).catch(() => {
      // The view says why a key did not reach the program.
    })
  }
}
