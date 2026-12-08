/**
 * A row of the terminal keys a phone keyboard does not have.
 *
 * The keys share the row's width and scroll sideways where they do not all fit, with a fade at the
 * edge that more keys follow. What the row ends in (the control that opens the rest) stands outside
 * the part that scrolls, so it is whole in view at every width. Each key is a button of the
 * platform's own minimum size in both dimensions, each says what it is to a screen reader, and a
 * modifier announces which of its three states it is in rather than leaving that to a colour. A
 * press on a key leaves the focus where it is, as a keyboard's own keys do, so the software keyboard
 * stays up under the row.
 */

import { useEffect, useRef, useState, type ReactNode } from 'react'

import { describeLatch, type AccessoryKey, type Latch } from '../model/accessory'
import { minimumTarget, type Surface } from '../platform'

/** Whether more keys lie before and after the ones in view. */
interface Reach {
  readonly before: boolean
  readonly after: boolean
}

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
  /** What the row ends in; it does not scroll with the keys. */
  readonly trailing?: ReactNode
}): ReactNode {
  const target = minimumTarget(surface)
  const scroller = useRef<HTMLDivElement | null>(null)
  const [reach, setReach] = useState<Reach>({ before: false, after: false })

  // The fade at each edge shows only while keys lie past it.
  useEffect(() => {
    const element = scroller.current
    if (element === null) return undefined
    const measure = () => {
      const room = element.scrollWidth - element.clientWidth
      const went = Math.abs(element.scrollLeft)
      const next = { before: went > 1, after: room - went > 1 }
      setReach((now) => (now.before === next.before && now.after === next.after ? now : next))
    }
    measure()
    element.addEventListener('scroll', measure, { passive: true })
    const watching = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(measure)
    watching?.observe(element)
    return () => {
      element.removeEventListener('scroll', measure)
      watching?.disconnect()
    }
  }, [])

  return (
    <div className="ms-keys-row" role="group" aria-label={label}>
      <div
        className="ms-keys-reach"
        data-more-before={reach.before ? '' : undefined}
        data-more-after={reach.after ? '' : undefined}
      >
        <div className="ms-keys" ref={scroller}>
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
        </div>
      </div>
      {trailing}
    </div>
  )
}
