/**
 * What stands at the foot of the terminal view, under the status line and the composer's short form: one
 * row that is the keys, which scroll sideways, and at its trailing end the control that opens the tray
 * and the switch that takes control, which stay where they are whatever the keys do.
 *
 * The switch shows what the host says. It is on only while the host has granted this device the
 * control; while the control is only asked for it is off and busy, and while another party holds it
 * or the session does not allow typing it is off, with the reason as its description. Turning it on and off
 * calls what the terminal view offers for taking control and for looking around; nothing here
 * decides who may type. The keys are off whenever this device does not hold the control.
 *
 * The row ends in a control that opens a tray over the bottom of the terminal, which holds the rest
 * of the keys and what the view says of itself. The tray overlays the terminal, so opening it does
 * not resize the terminal and tell the host a new size.
 */

import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  type PointerEvent as ReactPointerEvent,
  type ReactNode
} from 'react'

import { BACK_LAYER, useBackItem } from '../../components/back-stack'
import { ownedByInputMethod, readingOf } from '../../terminal/keys'
import { AccessoryRow } from '../components/keys'
import { MORE_KEYS, ROW_KEYS, sameOrigin, type AccessoryKey, type Latch, type PressOrigin } from '../model/accessory'
import { dismissByDrag, dragOffset, ignoresPointer, speedOf, type Sample } from '../model/tray-drag'
import type { Surface } from '../platform'

/** How many of the finger's latest positions the release reads its speed from. */
const SAMPLES_KEPT = 8

/** The finger that drags the tray: where it began, its latest positions and how far the tray has been drawn. */
interface Drag {
  readonly pointer: number
  readonly start: number
  readonly samples: Sample[]
  offset: number
}

// Android WebView can omit the repeat flag. Keep Escape with the tray until
// the key comes up or the window loses focus. A hidden page can miss keyup.
function consumeHeldEscape(surface: Surface): () => void {
  function hidden(): void {
    if (document.visibilityState === 'hidden') end()
  }
  function end(): void {
    document.removeEventListener('keydown', down, true)
    document.removeEventListener('keyup', up, true)
    window.removeEventListener('blur', end)
    document.removeEventListener('visibilitychange', hidden)
  }
  function down(event: KeyboardEvent): void {
    if (event.key !== 'Escape') return
    if (surface !== 'android' && !event.repeat) {
      end()
      return
    }
    event.preventDefault()
    event.stopPropagation()
  }
  function up(event: KeyboardEvent): void {
    if (event.key !== 'Escape') return
    event.preventDefault()
    event.stopPropagation()
    end()
  }
  document.addEventListener('keydown', down, true)
  document.addEventListener('keyup', up, true)
  window.addEventListener('blur', end)
  if (surface === 'android') document.addEventListener('visibilitychange', hidden)
  return end
}

export interface ControlSwitch {
  readonly id: string
  /** Whether the host has granted this device the control. */
  readonly held: boolean
  /** Whether the control is asked for and not yet answered. */
  readonly asking: boolean
  readonly disabled: boolean
  /** Why typing is off, or what the control is, in one line. */
  readonly reason: string | null
  readonly reasonId: string
  readonly onTake: () => void
  readonly onRelease: () => void
}

function plainSpace(event: KeyboardEvent): boolean {
  if (event.key !== ' ' || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return false
  const key = readingOf(event)
  return !key.altGraph && !ownedByInputMethod(key)
}

export function TerminalDock({
  surface,
  latch,
  keysOff,
  origin,
  onKey,
  control,
  stop,
  trayId,
  trayOpener,
  onTray,
  tray
}: {
  readonly surface: Surface
  readonly latch: Latch
  /** True while this device does not hold the control: no key is on. */
  readonly keysOff: boolean
  /** What a press that begins now begins under: the session and its control. */
  readonly origin: () => PressOrigin
  /** A key was tapped, with the locks that were on and what its press began under (null where no pointer began it). */
  readonly onKey: (
    key: AccessoryKey,
    locks: { readonly capsLock: boolean; readonly numLock: boolean },
    began: PressOrigin | null
  ) => void
  readonly control: ControlSwitch
  /** The control that stops the agent's turn, present only while the host says the agent works: the tray's first item. */
  readonly stop: ReactNode
  readonly trayId: string
  readonly trayOpener: HTMLButtonElement | null
  readonly onTray: (opener: HTMLButtonElement | null) => void
  /** What the tray holds besides the rest of the keys. */
  readonly tray: ReactNode
}): ReactNode {
  const trayOpen = trayOpener !== null
  const label = 'Take control'
  const space = useRef<PressOrigin | null>(null)
  const cancelSpace = useCallback(() => {
    space.current = null
  }, [])
  useLayoutEffect(() => {
    cancelSpace()
  }, [cancelSpace, control.id, control.held, control.asking, control.disabled])
  useEffect(() => {
    window.addEventListener('blur', cancelSpace)
    document.addEventListener('pointerdown', cancelSpace, true)
    document.addEventListener('visibilitychange', cancelSpace)
    return () => {
      window.removeEventListener('blur', cancelSpace)
      document.removeEventListener('pointerdown', cancelSpace, true)
      document.removeEventListener('visibilitychange', cancelSpace)
    }
  }, [cancelSpace])
  const more = useRef<HTMLButtonElement | null>(null)
  const dock = useRef<HTMLDivElement | null>(null)
  const trayBox = useRef<HTMLDivElement | null>(null)
  const dragging = useRef<Drag | null>(null)

  // A tray that is shut goes over the press duration, from where it is (a drag leaves it somewhere): the page has
  // already dropped the tray, so a copy of it, with no id and out of the reading order, stays until that has run.
  useLayoutEffect(() => {
    const box = trayBox.current
    const parent = box?.parentElement
    if (!trayOpen || box === null || parent === null || parent === undefined) return undefined
    return () => {
      dragging.current = null
      if (box.isConnected || !parent.isConnected || typeof box.getAnimations !== 'function') return
      const leaving = box.cloneNode(true) as HTMLElement
      leaving.removeAttribute('id')
      leaving.setAttribute('aria-hidden', 'true')
      leaving.setAttribute('inert', '')
      leaving.setAttribute('data-leaving', '')
      parent.appendChild(leaving)
      const gone = () => {
        leaving.remove()
      }
      const running = leaving.getAnimations()
      if (running.length === 0) gone()
      else void Promise.all(running.map((one) => one.finished)).then(gone, gone)
    }
  }, [trayOpen])

  const opener = useCallback(() => trayOpener?.isConnected ? trayOpener : more.current, [trayOpener])

  // A turn can end while the tray stays open. Read focus just before React removes Stop,
  // then return it only if no other control took it during the update.
  const lostStopFocus = useRef(false)
  const watchStop = useCallback((slot: HTMLDivElement | null) => {
    if (slot === null) return
    return () => {
      lostStopFocus.current = slot.contains(document.activeElement)
    }
  }, [])
  const showStop = trayOpen && stop !== null
  useLayoutEffect(() => {
    if (!lostStopFocus.current) return
    lostStopFocus.current = false
    if (trayOpen && !showStop && document.activeElement === document.body) {
      opener()?.focus({ preventScroll: true })
    }
  }, [opener, showStop, trayOpen])

  // Restore focus if the tray held it. Keep an active program field and its keyboard undisturbed.
  const closeTray = useCallback((back: boolean) => {
    const active = document.activeElement
    const restore = trayBox.current?.contains(active) || (back && active === document.body)
    onTray(null)
    if (restore) opener()?.focus()
  }, [onTray, opener])
  useBackItem(BACK_LAYER.page, trayOpen, () => { closeTray(true) })

  // The tray follows a finger that drags down from its grip, and a second finger changes nothing; the release
  // closes it for a quick flick or a long drag and lets it back to its place otherwise.
  const grab = (event: ReactPointerEvent<HTMLDivElement>) => {
    if (dragging.current !== null || trayBox.current === null) return
    // Keep the grip from taking focus before the release decides whether to dismiss.
    event.preventDefault()
    event.currentTarget.setPointerCapture(event.pointerId)
    dragging.current = {
      pointer: event.pointerId,
      start: event.clientY,
      samples: [{ y: event.clientY, t: event.timeStamp }],
      offset: 0
    }
    trayBox.current.style.transition = 'none'
  }
  const follow = (event: ReactPointerEvent<HTMLDivElement>) => {
    const drag = dragging.current
    if (drag === null || ignoresPointer(drag.pointer, event.pointerId) || trayBox.current === null) return
    drag.samples.push({ y: event.clientY, t: event.timeStamp })
    if (drag.samples.length > SAMPLES_KEPT) drag.samples.shift()
    drag.offset = dragOffset(drag.start, event.clientY, trayBox.current.offsetHeight)
    trayBox.current.style.transform = `translateY(${String(drag.offset)}px)`
  }
  const release = (event: ReactPointerEvent<HTMLDivElement>) => {
    const drag = dragging.current
    if (drag === null || ignoresPointer(drag.pointer, event.pointerId) || trayBox.current === null) return
    dragging.current = null
    const box = trayBox.current
    box.style.removeProperty('transition')
    // The speed is read at the moment of release: a finger that stopped before it lifted has none.
    drag.samples.push({ y: event.clientY, t: event.timeStamp })
    const closes = dismissByDrag({ offset: drag.offset, height: box.offsetHeight, speed: speedOf(drag.samples) })
    if (closes) closeTray(false)
    else box.style.removeProperty('transform')
  }
  // A pointer that the system takes away (a scroll, a call) decides nothing: the tray goes back to its place.
  const cancel = (event: ReactPointerEvent<HTMLDivElement>) => {
    const drag = dragging.current
    if (drag === null || ignoresPointer(drag.pointer, event.pointerId) || trayBox.current === null) return
    dragging.current = null
    trayBox.current.style.removeProperty('transition')
    trayBox.current.style.removeProperty('transform')
  }

  // The tray rises from the dock and lies whole in the window: its greatest height is the smaller of its own limit and
  // the room above the dock, from the top of what a person sees (the window, or the box that clips the page) down to
  // the dock. The room is written for the style sheet (`--tray-room`) and is read again as that room changes.
  // The tray is a layer that a person opened, so it may rise over the notices stack.
  useLayoutEffect(() => {
    const element = dock.current
    if (!trayOpen || element === null) return undefined
    let written = ''
    const measure = () => {
      const box = element.getBoundingClientRect()
      if (box.width === 0 && box.height === 0) {
        // No layout (a page that is not drawn): the style sheet's own limit stands.
        element.style.removeProperty('--tray-room')
        written = ''
        return
      }
      let top = 0
      for (let around = element.parentElement; around !== null; around = around.parentElement) {
        const style = getComputedStyle(around)
        if (style.overflowY === 'visible' && style.overflowX === 'visible') continue
        top = Math.max(top, around.getBoundingClientRect().top)
      }
      const room = `${String(Math.max(0, Math.floor(box.top - top)))}px`
      if (room === written) return
      written = room
      element.style.setProperty('--tray-room', room)
    }
    measure()
    const observer = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(measure)
    observer?.observe(element)
    if (element.parentElement !== null) observer?.observe(element.parentElement)
    window.addEventListener('resize', measure)
    window.visualViewport?.addEventListener('resize', measure)
    document.addEventListener('scroll', measure, { capture: true, passive: true })
    return () => {
      observer?.disconnect()
      window.removeEventListener('resize', measure)
      window.visualViewport?.removeEventListener('resize', measure)
      document.removeEventListener('scroll', measure, { capture: true })
      element.style.removeProperty('--tray-room')
    }
  }, [trayOpen])

  // Escape closes the tray and nothing else: the tray takes the key before the program's field would
  // send it to the program. The focus goes back to the control that opened the tray only where it was
  // inside the tray; a field that has it keeps it, and the keyboard stays up.
  // The Escape that closed the tray stays the tray's until it is released: its repeats come after the
  // tray's listener is gone, and would reach the program's field.
  const heldEscape = useRef<(() => void) | null>(null)
  useEffect(
    () => () => {
      heldEscape.current?.()
      heldEscape.current = null
    },
    []
  )
  useEffect(() => {
    if (!trayOpen) return undefined
    const close = (event: KeyboardEvent) => {
      if (event.key !== 'Escape') return
      event.preventDefault()
      event.stopPropagation()
      heldEscape.current?.()
      heldEscape.current = consumeHeldEscape(surface)
      closeTray(false)
    }
    document.addEventListener('keydown', close, true)
    return () => {
      document.removeEventListener('keydown', close, true)
    }
  }, [trayOpen, closeTray, surface])

  return (
    <div ref={dock} className="ms-dock" data-held={control.held ? '' : undefined}>
      {/* The switch's description, which a screen reader reads with it; the status line above says what a person reads first. */}
      <p id={control.reasonId} className="ms-control-reason">
        {control.reason}
      </p>
      <div className="ms-keyrow">
        <AccessoryRow
          keys={ROW_KEYS}
          label="Terminal keys"
          surface={surface}
          latch={latch}
          disabled={keysOff}
          origin={origin}
          onKey={onKey}
          trailing={
            <button
              ref={more}
              type="button"
              className="ms-key ms-key-more"
              aria-label="More keys and options"
              aria-expanded={trayOpen}
              aria-controls={trayOpen ? trayId : undefined}
              onMouseDown={(event) => {
                event.preventDefault()
              }}
              onClick={(event) => {
                if (trayOpen) closeTray(false)
                else onTray(event.currentTarget)
              }}
            >
              <span aria-hidden="true">&middot;&middot;&middot;</span>
            </button>
          }
        />
        {/* The whole cell is one switch, including the caption and the space around its track. */}
        <button
          type="button"
          role="switch"
          id={control.id}
          className="ms-take"
          aria-checked={control.held}
          aria-label={label}
          aria-describedby={control.reason === null ? undefined : control.reasonId}
          aria-busy={control.asking || undefined}
          disabled={control.disabled}
          onBlur={cancelSpace}
          onCompositionStart={cancelSpace}
          onKeyDown={(event) => {
            // Control can end while Enter is down in the program field. Its repeats now reach this switch.
            if (event.key === 'Enter' && event.repeat) event.preventDefault()
            if (!plainSpace(event.nativeEvent) || event.defaultPrevented) {
              cancelSpace()
              return
            }
            if (!event.repeat && !control.disabled) space.current = origin()
          }}
          onKeyUp={(event) => {
            if (event.key !== ' ') return
            const began = space.current
            cancelSpace()
            const button = event.currentTarget
            if (
              !began || !plainSpace(event.nativeEvent) || event.defaultPrevented ||
              button.disabled || button !== document.activeElement || !sameOrigin(began, origin())
            ) {
              event.preventDefault()
              return
            }
            // Chromium can clear :active when a recent touch ends during Space. On that path
            // it skips the native click. Finish the same press once through the button.
            if (!button.matches(':active')) {
              event.preventDefault()
              button.click()
            }
          }}
          onClick={() => {
            cancelSpace()
            if (control.held || control.asking) control.onRelease()
            else control.onTake()
          }}
        >
          <span className="switch-control ms-take-switch" aria-hidden="true">
            <span className="switch-thumb" />
          </span>
          <span className="ms-take-label" aria-hidden="true">{label}</span>
        </button>
      </div>
      {/* After the control that opens it in the page, so Tab and a screen reader meet that control first; the style puts it above. */}
      {trayOpen ? (
        <div ref={trayBox} className="ms-tray" id={trayId}>
          <div
            className="ms-tray-grab"
            onPointerDown={grab}
            onPointerMove={follow}
            onPointerUp={release}
            onPointerCancel={cancel}
          >
            <span className="ms-tray-grip" aria-hidden="true" />
          </div>
          {showStop ? <div ref={watchStop} className="ms-tray-stop">{stop}</div> : null}
          <AccessoryRow
            keys={MORE_KEYS}
            label="More terminal keys"
            surface={surface}
            latch={latch}
            disabled={keysOff}
            origin={origin}
            onKey={onKey}
          />
          {tray}
        </div>
      ) : null}
    </div>
  )
}
