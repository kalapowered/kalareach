/**
 * A row of the terminal keys a phone keyboard does not have.
 *
 * The row stands under the terminal and shares its width between its keys, so a key never scrolls
 * out of reach and the row never moves the terminal as a modifier changes. Each key is a button of
 * the platform's own minimum size in both dimensions, each says what it is to a screen reader, and a
 * modifier announces which of its three states it is in rather than leaving that to a colour. A
 * press on a key leaves the focus where it is, as a keyboard's own keys do, so the software keyboard
 * stays up under the row.
 */

import type { ReactNode } from 'react'

import { describeLatch, type AccessoryKey, type Latch } from '../model/accessory'
import { minimumTarget, type Surface } from '../platform'

/** The row of keys, with whatever the row ends in (the control that opens the rest). */
export function AccessoryRow({
  keys,
  label,
  latch,
  onKey,
  surface,
  disabled,
  trailing
}: {
  readonly keys: readonly AccessoryKey[]
  /** What the row is called to a screen reader. */
  readonly label: string
  readonly latch: Latch
  /** A key was tapped, with the locks that were on. */
  readonly onKey: (key: AccessoryKey, locks: { readonly capsLock: boolean; readonly numLock: boolean }) => void
  readonly surface: Surface
  readonly disabled?: boolean
  readonly trailing?: ReactNode
}): ReactNode {
  const target = minimumTarget(surface)
  return (
    <div className="ms-keys" role="group" aria-label={label}>
      {keys.map((key) => {
        const state = key.modifier ? latch[key.modifier] : 'off'
        return (
          <button
            key={key.id}
            type="button"
            className="ms-key"
            style={{ minInlineSize: target, minBlockSize: target }}
            data-latch={key.modifier ? state : undefined}
            data-key={key.id}
            aria-label={describeLatch(key, latch)}
            aria-pressed={key.modifier ? state !== 'off' : undefined}
            disabled={disabled}
            onMouseDown={(event) => {
              event.preventDefault()
            }}
            onClick={(event) => {
              onKey(key, {
                capsLock: event.getModifierState('CapsLock'),
                numLock: event.getModifierState('NumLock')
              })
            }}
          >
            <span aria-hidden="true">{key.label}</span>
          </button>
        )
      })}
      {trailing}
    </div>
  )
}
