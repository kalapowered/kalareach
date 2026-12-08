/**
 * A long press on a control, as a shortcut to what a visible control beside it opens.
 *
 * The press counts as long once its time has passed with the finger still on the control and nearly
 * where it began, and what it opens opens at the release, not while the finger is down: what it opens
 * may move the control from under the finger. The press that counted is not also a tap: the click that
 * follows its release is swallowed, so the control's own action runs once or not at all. The system's
 * own answers to a long press (the text selection and the callout) are held back by the control's
 * style and by the context menu event.
 */

import { useCallback, useEffect, useRef, type PointerEvent as ReactPointerEvent, type SyntheticEvent } from 'react'

/** How long a finger rests before the press counts as long. */
export const LONG_PRESS_MS = 450

/** How far a finger may drift, in pixels, before it is a drag and not a press. */
const DRIFT = 10

export interface LongPress {
  readonly handlers: {
    readonly onPointerDown: (event: ReactPointerEvent<HTMLElement>) => void
    readonly onPointerMove: (event: ReactPointerEvent<HTMLElement>) => void
    readonly onPointerUp: () => void
    readonly onPointerCancel: () => void
    readonly onPointerLeave: () => void
    readonly onContextMenu: (event: SyntheticEvent) => void
  }
  /** True once for the click that ends a press that fired: that click must do nothing. */
  readonly swallowClick: () => boolean
}

/** Runs `onLongPress` at the release of a press on the control that outlasted `LONG_PRESS_MS`. */
export function useLongPress(onLongPress: () => void): LongPress {
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null)
  const reset = useRef<ReturnType<typeof setTimeout> | null>(null)
  const fired = useRef(false)
  const origin = useRef<{ readonly x: number; readonly y: number } | null>(null)
  const action = useRef(onLongPress)
  useEffect(() => {
    action.current = onLongPress
  })

  const stop = useCallback(() => {
    if (timer.current !== null) clearTimeout(timer.current)
    timer.current = null
    origin.current = null
  }, [])
  useEffect(
    () => () => {
      stop()
      if (reset.current !== null) clearTimeout(reset.current)
    },
    [stop]
  )

  // The click that ends a long press comes straight after its release. If the finger left the
  // control first, no click comes, and the mark must not outlive the press to swallow a later tap.
  const settle = useCallback(() => {
    stop()
    if (!fired.current) return
    if (reset.current !== null) clearTimeout(reset.current)
    reset.current = setTimeout(() => {
      fired.current = false
    }, 100)
  }, [stop])

  const handlers: LongPress['handlers'] = {
    onPointerDown: (event) => {
      // Only a primary press counts: a second finger or a right button is not the start of one.
      if (!event.isPrimary || (event.pointerType === 'mouse' && event.button !== 0)) return
      stop()
      if (reset.current !== null) clearTimeout(reset.current)
      fired.current = false
      origin.current = { x: event.clientX, y: event.clientY }
      timer.current = setTimeout(() => {
        timer.current = null
        fired.current = true
      }, LONG_PRESS_MS)
    },
    onPointerMove: (event) => {
      const start = origin.current
      if (start === null) return
      if (Math.hypot(event.clientX - start.x, event.clientY - start.y) > DRIFT) stop()
    },
    onPointerUp: () => {
      const counted = fired.current
      settle()
      if (counted) action.current()
    },
    onPointerCancel: settle,
    onPointerLeave: settle,
    onContextMenu: (event) => {
      event.preventDefault()
    }
  }

  const swallowClick = useCallback((): boolean => {
    const was = fired.current
    fired.current = false
    return was
  }, [])

  return { handlers, swallowClick }
}
