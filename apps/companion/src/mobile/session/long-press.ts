/**
 * A long press on a control, as a shortcut to what a visible control beside it opens.
 *
 * The press fires once its time has passed with the finger still on the control and nearly where it
 * began, and only where the action says that it opened something: a slow tap on a control with
 * nothing to open is a tap. A press that fired owns its whole press: its end is heard on the
 * document, wherever the pointer is by then, and the click that its release makes is swallowed,
 * wherever the pointer went in between. No timer decides that. The system's own answers to a long
 * press (the text selection and the callout) are held back by the control's style and by the context
 * menu event.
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
    readonly onPointerLeave: () => void
    readonly onContextMenu: (event: SyntheticEvent) => void
  }
  /** True once for the click that ends a press that fired: that click must do nothing. */
  readonly swallowClick: () => boolean
}

/**
 * Runs `onLongPress` when a press on the control outlasts `LONG_PRESS_MS`. The action answers
 * whether it opened something; only then does the press own its release and its click.
 */
export function useLongPress(onLongPress: () => boolean): LongPress {
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null)
  const origin = useRef<{ readonly x: number; readonly y: number } | null>(null)
  // The pointer whose press began on the control and has not ended.
  const pressed = useRef<number | null>(null)
  // That press fired, and has not ended.
  const fired = useRef(false)
  // That press ended with a release, and the click that the release makes has not come yet.
  const owed = useRef(false)
  const action = useRef(onLongPress)
  useEffect(() => {
    action.current = onLongPress
  })

  const stop = useCallback(() => {
    if (timer.current !== null) clearTimeout(timer.current)
    timer.current = null
    origin.current = null
  }, [])

  // The end of the press is heard where a release outside the control is still seen. A cancel makes
  // no click. A release makes one, on the control or on what the pointer is over, and the mark
  // ends at that click when it reaches the document, after the control's own handler has read it.
  useEffect(() => {
    const end = (event: PointerEvent) => {
      if (pressed.current !== event.pointerId) return
      pressed.current = null
      stop()
      if (!fired.current) return
      fired.current = false
      owed.current = event.type === 'pointerup'
    }
    const clicked = () => {
      owed.current = false
    }
    document.addEventListener('pointerup', end, true)
    document.addEventListener('pointercancel', end, true)
    document.addEventListener('click', clicked)
    return () => {
      document.removeEventListener('pointerup', end, true)
      document.removeEventListener('pointercancel', end, true)
      document.removeEventListener('click', clicked)
      stop()
    }
  }, [stop])

  const handlers: LongPress['handlers'] = {
    onPointerDown: (event) => {
      // Only a primary press counts: a second finger or a right button is not the start of one.
      if (!event.isPrimary || (event.pointerType === 'mouse' && event.button !== 0)) return
      stop()
      pressed.current = event.pointerId
      fired.current = false
      owed.current = false
      origin.current = { x: event.clientX, y: event.clientY }
      timer.current = setTimeout(() => {
        timer.current = null
        fired.current = action.current()
      }, LONG_PRESS_MS)
    },
    onPointerMove: (event) => {
      const start = origin.current
      if (start === null) return
      if (Math.hypot(event.clientX - start.x, event.clientY - start.y) > DRIFT) stop()
    },
    // A pointer that leaves before the press fires ends the wait. One that left after it fired
    // still owns its press.
    onPointerLeave: stop,
    onContextMenu: (event) => {
      event.preventDefault()
    }
  }

  const swallowClick = useCallback((): boolean => {
    const was = owed.current
    owed.current = false
    return was
  }, [])

  return { handlers, swallowClick }
}
