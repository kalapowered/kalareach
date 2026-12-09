/**
 * What stands under the terminal: one thin line that shows only when it matters, and one row that is
 * the keys, which scroll sideways, and at its trailing end the control that opens the tray and the
 * switch that takes control, which stay where they are whatever the keys do.
 *
 * The switch shows what the host says. It is on only while the host has granted this device the
 * control; while the control is only asked for it is off and busy, and while another party holds it
 * or the session does not allow typing it is off, with the reason beside it. Turning it on and off
 * calls what the terminal view offers for taking control and for looking around; nothing here
 * decides who may type. The keys are off whenever this device does not hold the control.
 *
 * The row ends in a control that opens a tray over the bottom of the terminal, which holds the rest
 * of the keys and what the view says of itself. The tray overlays the terminal, so opening it does
 * not resize the terminal and tell the host a new size.
 */

import { useEffect, useLayoutEffect, useRef, type ReactNode } from 'react'

import { AccessoryRow } from '../components/keys'
import { MORE_KEYS, ROW_KEYS, type AccessoryKey, type Latch } from '../model/accessory'
import type { Surface } from '../platform'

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
  readonly reasonTestId: string | null
  readonly onTake: () => void
  readonly onRelease: () => void
}

export function TerminalDock({
  surface,
  latch,
  keysOff,
  onKey,
  control,
  stop,
  thin,
  trayId,
  trayOpen,
  onTray,
  tray
}: {
  readonly surface: Surface
  readonly latch: Latch
  /** True while this device does not hold the control: no key is on. */
  readonly keysOff: boolean
  readonly onKey: (key: AccessoryKey, locks: { readonly capsLock: boolean; readonly numLock: boolean }) => void
  readonly control: ControlSwitch
  /** The control that stops the agent's turn, present only while the host says the agent works: the tray's first item. */
  readonly stop: ReactNode
  /** The one thin line, or null when nothing needs saying. */
  readonly thin: ReactNode
  readonly trayId: string
  readonly trayOpen: boolean
  readonly onTray: (open: boolean) => void
  /** What the tray holds besides the rest of the keys. */
  readonly tray: ReactNode
}): ReactNode {
  const labelId = `${control.id}-label`
  const more = useRef<HTMLButtonElement | null>(null)
  const dock = useRef<HTMLDivElement | null>(null)

  // The tray rises from the dock and lies whole in the window: its greatest height is the smaller of its own limit and
  // the room above the dock, from the top of what a person sees (the window, or the box that clips the page) down to
  // the dock. The room is written for the style sheet (`--tray-room`) and is read again as that room changes.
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
  useEffect(() => {
    if (!trayOpen) return undefined
    const close = (event: KeyboardEvent) => {
      if (event.key !== 'Escape') return
      event.preventDefault()
      event.stopPropagation()
      const inside = dock.current?.querySelector('.ms-tray')?.contains(document.activeElement) ?? false
      onTray(false)
      if (inside) more.current?.focus()
    }
    document.addEventListener('keydown', close, true)
    return () => {
      document.removeEventListener('keydown', close, true)
    }
  }, [trayOpen, onTray])

  return (
    <div ref={dock} className="ms-dock" data-held={control.held ? '' : undefined}>
      {/* Mounted before it has words, so a screen reader that watches it hears them when they come. */}
      <p id={control.reasonId} className="ms-control-reason" data-testid={control.reasonTestId ?? undefined}>
        {control.reason}
      </p>
      <p className="ms-thin" role="status">
        {thin}
      </p>
      <div className="ms-keyrow">
        <AccessoryRow
          keys={ROW_KEYS}
          label="Terminal keys"
          surface={surface}
          latch={latch}
          disabled={keysOff}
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
              onClick={() => {
                onTray(!trayOpen)
              }}
            >
              <span aria-hidden="true">&middot;&middot;&middot;</span>
            </button>
          }
        />
        <div className="ms-take">
          {/* One control whose state changes, so the focus stays on it through the take. */}
          <button
            type="button"
            role="switch"
            id={control.id}
            className="switch-control ms-take-switch"
            aria-checked={control.held}
            aria-labelledby={labelId}
            aria-describedby={control.reason === null ? undefined : control.reasonId}
            aria-busy={control.asking || undefined}
            disabled={control.disabled}
            onClick={() => {
              if (control.held || control.asking) control.onRelease()
              else control.onTake()
            }}
          >
            <span className="switch-thumb" />
          </button>
          <label id={labelId} htmlFor={control.id} className="ms-take-label">
            Take control
          </label>
        </div>
      </div>
      {/* After the control that opens it in the page, so Tab and a screen reader meet that control first; the style puts it above. */}
      {trayOpen ? (
        <div className="ms-tray" id={trayId}>
          {stop === null ? null : <div className="ms-tray-stop">{stop}</div>}
          <AccessoryRow
            keys={MORE_KEYS}
            label="More terminal keys"
            surface={surface}
            latch={latch}
            disabled={keysOff}
            onKey={onKey}
          />
          {tray}
        </div>
      ) : null}
    </div>
  )
}
