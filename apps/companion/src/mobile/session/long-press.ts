/**
 * A long press on a control, as a shortcut to what a visible control beside it opens.
 *
 * The press counts as long once its time has passed with the finger still on the control and nearly
 * where it began. What it opens opens at the release, not while the finger is down: what it opens may
 * move the control from under the finger. The release counts only if it is the press's own pointer, its
 * point lies inside the box of the element that took the press's start (read at the size that element has
 * at rest: a pressed control shrinks, and a finger at its edge is still on it), and that element still
 * stands in the page. A control that was re-made under the press is a release elsewhere, and opens nothing.
 * From the moment the time is reached until the press ends, a press that has something to open tells the
 * control, which shows a mark: a lift before that moment is a tap, and a person who wants the choices must
 * see when to lift. The mark is for the eye alone and changes none of the rules above.
 *
 * A long press that had something to open when it began owns its whole press: the click that its release
 * makes is swallowed wherever the pointer went meanwhile, so the control's own action does not run at all,
 * whether the choices were still there at the release or not. A long press that had nothing to open when it
 * began is a slow tap. The mark of an owned click is taken by the first click after the release that the
 * press's own pointer made (see `madeBy`: a click that no pointer made acts and leaves the mark), and ends at the next pointer's or key's start anywhere or once the click wait has passed since the
 * release, whichever is first, since some engines make no click after a long press and a later activation that no
 * pointer made (a screen reader's, a switch's) must not be lost to it: a release whose click went unswallowed
 * would send the draft, so the mark stands for as long as that click can still come. The system's own answers to a long
 * press (the text selection and the callout) are held back by the control's style and by the context menu
 * event.
 */

import { useCallback, useEffect, useRef, type PointerEvent as ReactPointerEvent, type SyntheticEvent } from 'react'

import { CLICK_WAIT_MS } from './settle'

/** How long a finger rests before the press counts as long. */
export const LONG_PRESS_MS = 450

/** How far a finger may drift, in pixels, before it is a drag and not a press. */
const DRIFT = 10

export interface LongPressOptions {
  /** Whether something could be opened now. Read when a press begins. */
  readonly canOpen: () => boolean
  /** Opens it at the release of a long press, and answers whether it did. */
  readonly open: () => boolean
  /**
   * Tells the control that a press whose time has been reached stands (true), and that it has ended (false), so
   * that the control can show it. Called only for a press that had something to open when it began; the press
   * opens nothing before its release, and what is shown is for the eye alone.
   */
  readonly arm: (armed: boolean) => void
}

export interface LongPress {
  readonly handlers: {
    readonly onPointerDown: (event: ReactPointerEvent<HTMLElement>) => void
    readonly onPointerMove: (event: ReactPointerEvent<HTMLElement>) => void
    readonly onContextMenu: (event: SyntheticEvent) => void
  }
  /** True once, for the first click that the press that owned its click made, after its release. */
  readonly swallowClick: (click: Event) => boolean
}

/** A press under way. */
interface Under {
  readonly pointer: number
  /** The kind of the pointer: `touch`, `pen` or `mouse`. */
  readonly type: string
  readonly element: HTMLElement
  readonly x: number
  readonly y: number
  /** Whether something could be opened when the press began. */
  readonly could: boolean
  long: boolean
  /** Whether the control was told that this press's time had been reached. */
  armed: boolean
  timer: ReturnType<typeof setTimeout> | null
}

/**
 * Whether a point lies inside the box of `element` at its resting size. A pressed control is drawn smaller
 * about its centre by its own scale, so the box that is read from the page is grown back by that scale.
 */
function inside(point: { readonly clientX: number; readonly clientY: number }, element: HTMLElement): boolean {
  const box = element.getBoundingClientRect()
  const matrix = /^matrix\(([^)]*)\)$/.exec(getComputedStyle(element).transform)
  const [across = 1, , , down = 1] = matrix?.[1]?.split(',').map(Number) ?? []
  const wide = box.width / (Math.abs(across) > 0 && Number.isFinite(across) ? Math.abs(across) : 1) / 2
  const high = box.height / (Math.abs(down) > 0 && Number.isFinite(down) ? Math.abs(down) : 1) / 2
  const centreX = box.left + box.width / 2
  const centreY = box.top + box.height / 2
  return (
    point.clientX >= centreX - wide &&
    point.clientX <= centreX + wide &&
    point.clientY >= centreY - high &&
    point.clientY <= centreY + high
  )
}

/**
 * Whether a click is the click that the press of `pointer` (of kind `type`: its `pointerType`) makes. Where the
 * engine says which pointer made the click (a pointer event with a type), it is that pointer's; a click that no
 * pointer made (a screen reader's, a switch's: an empty type) is nobody's press's, and a person's own activation.
 * An engine that names no pointer leaves its order alone to tie the click to the press: it follows the release at once.
 *
 * ONE click names another pointer than the press's and is still the press's: the click of a finger's tap in WebKit.
 * Measured with one tap of a finger in both engines, the events come in this order: `pointerdown` (touch, id 2),
 * `touchstart`, `pointerup` (touch, id 2), `touchend`, `mousedown`, `mouseup`, `click`; and the click names the
 * touch pointer in Chromium, but the MOUSE pointer (type mouse, id 1) in WebKit, where it is the engine's
 * compatibility click for the touch. A real mouse's click always follows that mouse's own `pointerdown`, which
 * begins a press of its own, so a click that names the mouse over the press of a finger is that finger's click.
 * Any other pointer than the press's (another finger, a pen, a mouse that has no press of its own here) is not.
 */
export function madeBy(click: Event, pointer: number, type: string): boolean {
  const named = click as Partial<PointerEvent>
  if (typeof named.pointerType !== 'string' || typeof named.pointerId !== 'number') return true
  if (named.pointerType === '') return false
  return named.pointerId === pointer || (named.pointerType === 'mouse' && type === 'touch')
}

/** Runs `options.open` at the release of a press on the control that outlasted `LONG_PRESS_MS`. */
export function useLongPress(options: LongPressOptions): LongPress {
  const latest = useRef(options)
  useEffect(() => {
    latest.current = options
  })
  const under = useRef<Under | null>(null)
  // The pointer of the press whose click is owned, and its kind: null while no click is.
  const owned = useRef<{ readonly pointer: number; readonly type: string } | null>(null)
  // What listens on the document: for the press's own end, and for the end of the owned click's mark.
  const heardEnd = useRef<(() => void) | null>(null)
  const heardMark = useRef<(() => void) | null>(null)

  const forgetPress = useCallback(() => {
    const press = under.current
    if (press?.timer != null) clearTimeout(press.timer)
    under.current = null
    heardEnd.current?.()
    heardEnd.current = null
    if (press?.armed === true) latest.current.arm(false)
  }, [])
  const forgetMark = useCallback(() => {
    owned.current = null
    heardMark.current?.()
    heardMark.current = null
  }, [])
  useEffect(
    () => () => {
      forgetPress()
      forgetMark()
    },
    [forgetPress, forgetMark]
  )

  // A long press that had something to open owns its click: the mark is set BEFORE the sheet opens, and
  // it ends at the first click, at the next pointer's start and at the next key's start anywhere, and once the
  // click wait has passed since the release, whichever is first. The click of the same release is the next
  // thing after it and takes the mark first (`swallowClick`), which clears the timer and the listeners in the
  // same call; the listeners are added during the release's own dispatch and hear no click.
  const own = useCallback((pointer: number, type: string) => {
    owned.current = { pointer, type }
    if (heardMark.current !== null) return
    const end = () => {
      forgetMark()
    }
    document.addEventListener('pointerdown', end, true)
    document.addEventListener('keydown', end, true)
    const timer = setTimeout(end, CLICK_WAIT_MS)
    heardMark.current = () => {
      clearTimeout(timer)
      document.removeEventListener('pointerdown', end, true)
      document.removeEventListener('keydown', end, true)
    }
  }, [forgetMark])

  const handlers: LongPress['handlers'] = {
    onPointerDown: (event) => {
      // Only a primary press counts: a second finger or a right button is not the start of one.
      if (!event.isPrimary || (event.pointerType === 'mouse' && event.button !== 0)) return
      forgetPress()
      forgetMark()
      const press: Under = {
        pointer: event.pointerId,
        type: event.pointerType,
        element: event.currentTarget,
        x: event.clientX,
        y: event.clientY,
        could: latest.current.canOpen(),
        long: false,
        armed: false,
        timer: null
      }
      press.timer = setTimeout(() => {
        press.timer = null
        press.long = true
        // The time is reached: the control shows it while the finger is down (a lift before it is a tap).
        if (press.could) {
          press.armed = true
          latest.current.arm(true)
        }
      }, LONG_PRESS_MS)
      under.current = press
      // The end of the press is heard on the document, wherever the pointer is by then.
      const end = (ended: PointerEvent) => {
        if (ended.pointerId !== press.pointer || under.current !== press) return
        const released = ended.type === 'pointerup'
        forgetPress()
        // A cancelled press makes no click, and a press that was no long press or had nothing to open is a tap.
        if (!released || !press.long || !press.could) return
        own(press.pointer, press.type)
        if (!press.element.isConnected || !inside(ended, press.element)) return
        latest.current.open()
      }
      document.addEventListener('pointerup', end)
      document.addEventListener('pointercancel', end)
      heardEnd.current = () => {
        document.removeEventListener('pointerup', end)
        document.removeEventListener('pointercancel', end)
      }
    },
    onPointerMove: (event) => {
      const press = under.current
      if (press === null || event.pointerId !== press.pointer) return
      // A drag is no press: its time stops, and it is a tap or nothing.
      if (Math.hypot(event.clientX - press.x, event.clientY - press.y) > DRIFT && press.timer !== null) {
        clearTimeout(press.timer)
        press.timer = null
      }
    },
    onContextMenu: (event) => {
      event.preventDefault()
    }
  }

  const swallowClick = useCallback(
    (click: Event): boolean => {
      // A click that the press's own pointer did not make is a person's own activation: it is not taken, and the mark
      // stays for the press's click, which may still come.
      if (owned.current === null || !madeBy(click, owned.current.pointer, owned.current.type)) return false
      forgetMark()
      return true
    },
    [forgetMark]
  )

  return { handlers, swallowClick }
}
