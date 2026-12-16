/**
 * A value that changes only while no pointer is down. A press that begins on a control ends on that
 * control where it began, so a change of layout that the press itself asks for (a focus change that swaps
 * the rows of a foot) waits for the pointer's release and then shows the latest value.
 *
 * Each pointer is held by its own identity, so the release of another finger frees nothing while the first
 * is down. The last release does not free the value either until the tap that it makes has been handled,
 * so that the control under the finger is the one that the tap reaches; a release that makes no tap (the
 * finger moved away) frees it after a short wait, and a pointer that is cancelled makes none.
 */

import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react'

/** How long the last release waits for the tap that it makes before the value is shown. */
const TAP_WAIT_MS = 300

export function useAfterRelease<T>(value: T): readonly [T, (pointerId: number) => void] {
  const [shown, setShown] = useState(value)
  // The pointers that are down, and the wait of a last release for its tap.
  const pointers = useRef<{
    down: Set<number>
    waiting: { timer: ReturnType<typeof setTimeout>; touch: number | null } | null
  }>({
    down: new Set(),
    waiting: null
  })
  const latest = useRef(value)
  useLayoutEffect(() => {
    latest.current = value
  }, [value])

  const show = useCallback(() => {
    const held = pointers.current
    if (held.waiting !== null) clearTimeout(held.waiting.timer)
    held.waiting = null
    if (held.down.size === 0) setShown(latest.current)
  }, [])

  // A terminal tap can cancel its own click. Only that finger can end the wait early.
  const finishTouch = useCallback((pointerId: number) => {
    if (pointers.current.waiting?.touch === pointerId) show()
  }, [show])

  useEffect(() => {
    const held = pointers.current
    const press = (event: PointerEvent) => {
      if (held.waiting !== null) clearTimeout(held.waiting.timer)
      held.waiting = null
      held.down.add(event.pointerId)
    }
    const release = (event: PointerEvent) => {
      held.down.delete(event.pointerId)
      if (held.down.size > 0) return
      if (event.type === 'pointercancel') {
        show()
        return
      }
      held.waiting = {
        timer: setTimeout(show, TAP_WAIT_MS),
        touch: event.pointerType === 'touch' ? event.pointerId : null
      }
    }
    // After the tap's own handlers have run, which may change the value again.
    const tapped = () => {
      if (held.waiting === null) return
      clearTimeout(held.waiting.timer)
      held.waiting.timer = setTimeout(show, 0)
    }
    window.addEventListener('pointerdown', press, true)
    window.addEventListener('pointerup', release, true)
    window.addEventListener('pointercancel', release, true)
    window.addEventListener('click', tapped, true)
    return () => {
      window.removeEventListener('pointerdown', press, true)
      window.removeEventListener('pointerup', release, true)
      window.removeEventListener('pointercancel', release, true)
      window.removeEventListener('click', tapped, true)
      if (held.waiting !== null) clearTimeout(held.waiting.timer)
      held.waiting = null
    }
  }, [show])

  useEffect(() => {
    const held = pointers.current
    if (held.down.size === 0 && held.waiting === null) setShown(value)
  }, [value])

  return [shown, finishTouch]
}
