/**
 * What stands under the terminal: one thin line that shows only when it matters, the one switch
 * that takes control, and one row of keys. Where the view switch above the terminal has no room (a
 * keyboard is up, or the window is short), a control beside the switch goes back to the conversation.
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

import { useCallback, useEffect, useLayoutEffect, useRef, type ReactNode } from 'react'

import { BACK_LAYER, useBackItem } from '../../components/back-stack'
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
  onConversation,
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
  /** The control that stops the agent's turn, present only while the host says the agent works. */
  readonly stop: ReactNode
  /** The one thin line, or null when nothing needs saying. */
  readonly thin: ReactNode
  /** Shows the conversation: the way back where the view switch has no room. Without it the dock draws no such control. */
  readonly onConversation?: () => void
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

  // Closing the tray gives the focus back to the control that opened it.
  const closeTray = useCallback(() => {
    onTray(false)
    more.current?.focus()
  }, [onTray])

  // Escape closes the tray, and so does the platform's Back.
  useBackItem(BACK_LAYER.page, trayOpen, closeTray)
  useEffect(() => {
    if (!trayOpen) return undefined
    const close = (event: KeyboardEvent) => {
      if (event.key === 'Escape') closeTray()
    }
    document.addEventListener('keydown', close)
    return () => {
      document.removeEventListener('keydown', close)
    }
  }, [trayOpen, closeTray])

  return (
    <div ref={dock} className="ms-dock" data-held={control.held ? '' : undefined}>
      {/* Mounted before it has words, so a screen reader that watches it hears them when they come. */}
      <p className="ms-thin" role="status">
        {thin}
      </p>
      <div className="ms-control">
        {/* Drawn only where the view switch above has no room (a keyboard is up, or the window is short). */}
        {onConversation === undefined ? null : (
          <button
            type="button"
            className="ms-view-back"
            data-testid="show-conversation"
            aria-label="Show the conversation"
            onClick={onConversation}
          >
            <svg aria-hidden="true" viewBox="0 0 24 24" width="20" height="20" focusable="false">
              <path d="M15 5 8 12l7 7" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" />
            </svg>
          </button>
        )}
        <div className="ms-control-words">
          <span id={labelId} className="ms-control-label">
            Take control
          </span>
          <span
            id={control.reasonId}
            className="ms-control-reason"
            data-testid={control.reasonTestId ?? undefined}
          >
            {control.reason}
          </span>
        </div>
        {stop}
        {/* One control whose state changes, so the focus stays on it through the take. */}
        <button
          type="button"
          role="switch"
          id={control.id}
          className="switch-control ms-switch"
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
      </div>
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
      {/* After the control that opens it in the page, so Tab and a screen reader meet that control first; the style puts it above. */}
      {trayOpen ? (
        <div className="ms-tray" id={trayId}>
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
