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

import { describeLatch, type AccessoryKey, type Latch, type PressOrigin } from '../model/accessory'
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
  origin,
  onKey,
  surface,
  disabled,
  trailing
}: {
  readonly keys: readonly AccessoryKey[]
  /** What the row is called to a screen reader. */
  readonly label: string
  readonly latch: Latch
  /** What a press that begins now begins under: the session and its control. */
  readonly origin: () => PressOrigin
  /**
   * A key was tapped, with the locks that were on and what its press began under (null where no pointer
   * began it: a key of the keyboard, a screen reader).
   */
  readonly onKey: (
    key: AccessoryKey,
    locks: { readonly capsLock: boolean; readonly numLock: boolean },
    began: PressOrigin | null
  ) => void
  readonly surface: Surface
  readonly disabled?: boolean
  /** What the row ends in; it does not scroll with the keys. */
  readonly trailing?: ReactNode
}): ReactNode {
  const target = minimumTarget(surface)
  const scroller = useRef<HTMLDivElement | null>(null)
  const [reach, setReach] = useState<Reach>({ before: false, after: false })
  // What each key's press began under, from the finger's touch-down to the tap that follows its release.
  const began = useRef(new Map<string, PressOrigin>())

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
                onPointerDown={() => {
                  began.current.set(key.id, origin())
                }}
                onPointerUp={(event) => {
                  // A finger that lifts off the key ends a press that no tap follows.
                  const box = event.currentTarget.getBoundingClientRect()
                  const over =
                    event.clientX >= box.left &&
                    event.clientX <= box.right &&
                    event.clientY >= box.top &&
                    event.clientY <= box.bottom
                  if (!over) began.current.delete(key.id)
                }}
                onPointerCancel={() => {
                  began.current.delete(key.id)
                }}
                onClick={(event) => {
                  const pressed = began.current.get(key.id) ?? null
                  began.current.delete(key.id)
                  onKey(
                    key,
                    {
                      capsLock: event.getModifierState('CapsLock'),
                      numLock: event.getModifierState('NumLock')
                    },
                    pressed
                  )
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
