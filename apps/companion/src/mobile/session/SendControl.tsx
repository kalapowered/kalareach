/**
 * The composer's one strong Send, and what stands behind it.
 *
 * Send is the one filled control. Steer and Queue stand behind a small visible control beside it,
 * and a long press on Send opens the same panel; the panel also holds Stop while there is text
 * waiting to be sent. Stop takes Send's place while the field is empty, and is drawn only while the
 * host says the agent works: the caller passes it as `null` otherwise, and nothing here draws a
 * control for an action it was not given.
 *
 * A press meant for Send must never reach Stop. Stop is a new control when it takes the slot, it
 * does nothing for a quiet time, and it ignores the click of a press that was already down when it
 * arrived. Send needs no such guard in the other direction: Stop stands in the slot only while the
 * field is empty, and Send with an empty field is off.
 */

import { useEffect, useId, useLayoutEffect, useRef, useState, type ReactNode } from 'react'

import { useLongPress } from './long-press'

/** How long Stop is drawn but takes no press after it takes Send's place, in milliseconds. */
export const STOP_QUIET_MS = 600

/** One action of the composer, as the caller decides it. */
export interface SendAction {
  readonly id: string
  readonly testId: string
  readonly disabled: boolean
  readonly describedBy?: string
  readonly run: () => void
}

/** What each extra action does, in five words. */
const WHAT: Readonly<Record<'steer' | 'queue' | 'stop', string>> = {
  steer: 'Change the running turn now',
  queue: 'Send after this turn ends',
  stop: 'End the running turn now'
}

/** The pointers that are down on the page now, kept from the document's own events. */
function usePointersDown(): { readonly current: ReadonlySet<number> } {
  const down = useRef(new Set<number>())
  useEffect(() => {
    const set = down.current
    // A new press replaces what was heard before it, so a pointer whose end was never heard
    // cannot make a later press look as if it was already down.
    const press = (event: PointerEvent) => {
      set.clear()
      set.add(event.pointerId)
    }
    const end = (event: PointerEvent) => {
      set.delete(event.pointerId)
    }
    document.addEventListener('pointerdown', press, true)
    document.addEventListener('pointerup', end, true)
    document.addEventListener('pointercancel', end, true)
    return () => {
      document.removeEventListener('pointerdown', press, true)
      document.removeEventListener('pointerup', end, true)
      document.removeEventListener('pointercancel', end, true)
      set.clear()
    }
  }, [])
  return down
}

/**
 * Stop in the slot. It is drawn at once and says that it is off for `STOP_QUIET_MS`, so a second tap
 * of a double tap, or a second key press, meant for Send does nothing. A press that was already
 * down when Stop arrived is not a press on Stop: the click that it makes is ignored.
 */
function StopButton({
  stop,
  target,
  pointers
}: {
  readonly stop: SendAction
  readonly target: number
  readonly pointers: { readonly current: ReadonlySet<number> }
}): ReactNode {
  const [armed, setArmed] = useState(false)
  const carried = useRef(false)
  useLayoutEffect(() => {
    carried.current = pointers.current.size > 0
  }, [pointers])
  useEffect(() => {
    const timer = setTimeout(() => {
      setArmed(true)
    }, STOP_QUIET_MS)
    // The mark ends with the press that it belongs to: its cancel and the click after its release,
    // or the next press or key.
    const end = () => {
      carried.current = false
    }
    document.addEventListener('pointerdown', end, true)
    document.addEventListener('pointercancel', end, true)
    document.addEventListener('keydown', end, true)
    document.addEventListener('click', end)
    return () => {
      clearTimeout(timer)
      document.removeEventListener('pointerdown', end, true)
      document.removeEventListener('pointercancel', end, true)
      document.removeEventListener('keydown', end, true)
      document.removeEventListener('click', end)
    }
  }, [])
  return (
    <button
      type="button"
      id={stop.id}
      className="btn ms-stop"
      title="Interrupt the current turn"
      data-testid={stop.testId}
      disabled={stop.disabled}
      aria-disabled={armed ? undefined : true}
      style={{ minBlockSize: target, minInlineSize: target }}
      onClick={() => {
        if (carried.current) {
          carried.current = false
          return
        }
        if (!armed) return
        stop.run()
      }}
    >
      Stop
    </button>
  )
}

export function SendControl({
  sendId,
  describedBy,
  sendDisabled,
  onSend,
  fieldEmpty,
  steer,
  queue,
  stop,
  target,
  focusField
}: {
  readonly sendId: string
  readonly describedBy: string | undefined
  readonly sendDisabled: boolean
  readonly onSend: () => void
  /** Whether the field holds nothing to send. */
  readonly fieldEmpty: boolean
  readonly steer: SendAction | null
  readonly queue: SendAction | null
  /** Present only while the host says that the agent works. */
  readonly stop: SendAction | null
  readonly target: number
  /** Puts the focus on the draft field. */
  readonly focusField: () => void
}): ReactNode {
  const [open, setOpen] = useState(false)
  const panelId = useId()
  const root = useRef<HTMLDivElement | null>(null)
  const toggle = useRef<HTMLButtonElement | null>(null)
  const pointers = usePointersDown()

  // While the field is empty, Stop is the one control of the slot. Otherwise Stop is one more item
  // of the panel, so every action stays reachable whatever the field holds.
  const stopInSlot = stop !== null && fieldEmpty

  // When Stop takes the slot from under the focus, the focus goes to the field: the next key press
  // types, and does not land on Stop.
  const held = useRef(false)
  const toField = useRef(focusField)
  useEffect(() => {
    toField.current = focusField
  })
  useLayoutEffect(() => {
    const at = document.activeElement
    if (stopInSlot && held.current && (at === null || at === document.body)) toField.current()
    held.current = false
  }, [stopInSlot])
  const items: readonly (readonly [keyof typeof WHAT, string, SendAction])[] = [
    ...(steer === null ? [] : [['steer', 'Steer', steer] as const]),
    ...(queue === null ? [] : [['queue', 'Queue', queue] as const]),
    ...(stop === null || stopInSlot ? [] : [['stop', 'Stop', stop] as const])
  ]
  const canShow = !stopInSlot && items.length > 0
  // A panel that cannot show is shut in the same update, so it does not come back with the next
  // letter or the next turn.
  if (open && !canShow) setOpen(false)
  const panelShown = open && canShow

  // The control that opened the panel, where the focus goes back to after a choice.
  const opener = useRef<'toggle' | 'send'>('toggle')
  const send = useRef<HTMLButtonElement | null>(null)
  const back = () => {
    const from = opener.current === 'send' ? send.current : toggle.current
    if (from !== null && from.isConnected && !from.disabled) from.focus()
    else toField.current()
  }

  // A long press owns its press only where it opened the panel; with nothing to open it is a tap.
  const press = useLongPress(() => {
    if (!canShow) return false
    opener.current = 'send'
    setOpen(true)
    return true
  })

  // A press anywhere outside closes the panel, and Escape closes it with the focus back on its control.
  useEffect(() => {
    if (!panelShown) return undefined
    const away = (event: PointerEvent) => {
      if (event.target instanceof Node && root.current?.contains(event.target) !== true) setOpen(false)
    }
    document.addEventListener('pointerdown', away)
    return () => {
      document.removeEventListener('pointerdown', away)
    }
  }, [panelShown])

  return (
    <div
      className="ms-send"
      ref={root}
      onFocus={() => {
        held.current = true
      }}
      onBlur={(event) => {
        // A focus that leaves for nowhere (a control that went) keeps the mark; one that moves to
        // another control ends it.
        if (event.relatedTarget !== null) held.current = false
      }}
      onKeyDown={(event) => {
        if (event.key === 'Escape' && panelShown) {
          event.stopPropagation()
          setOpen(false)
          back()
        }
      }}
    >
      {stopInSlot ? (
        <StopButton key="stop" stop={stop} target={target} pointers={pointers} />
      ) : (
        <button
          key="send"
          ref={send}
          type="button"
          id={sendId}
          className="btn btn-primary ms-send-button"
          aria-describedby={describedBy}
          disabled={sendDisabled}
          style={{ minBlockSize: target, minInlineSize: target }}
          {...press.handlers}
          onClick={() => {
            // The click that ends a long press belongs to the press, which opened the panel.
            if (press.swallowClick()) return
            onSend()
          }}
        >
          Send
        </button>
      )}
      {canShow ? (
        <button
          ref={toggle}
          type="button"
          className="ms-send-more"
          aria-label="More ways to send"
          aria-expanded={panelShown}
          aria-controls={panelShown ? panelId : undefined}
          style={{ minBlockSize: target, minInlineSize: target }}
          onClick={() => {
            opener.current = 'toggle'
            setOpen((now) => !now)
          }}
        >
          <span aria-hidden="true">&#9662;</span>
        </button>
      ) : null}
      {panelShown ? (
        <div className="ms-send-panel" id={panelId} role="group" aria-label="More ways to send">
          {items.map(([kind, name, action]) => (
            <button
              key={kind}
              type="button"
              id={action.id}
              className="ms-send-item"
              data-testid={action.testId}
              aria-label={name}
              aria-describedby={[`${panelId}-${kind}`, action.describedBy].filter(Boolean).join(' ')}
              disabled={action.disabled}
              style={{ minBlockSize: target }}
              onClick={() => {
                setOpen(false)
                // The chosen item goes with the panel: the focus goes first to the control that
                // opened it, or to the field where that control is gone.
                back()
                action.run()
              }}
            >
              <span className="ms-send-item-name">{name}</span>
              <span className="ms-send-item-what" id={`${panelId}-${kind}`}>
                {WHAT[kind]}
              </span>
            </button>
          ))}
        </div>
      ) : null}
    </div>
  )
}
