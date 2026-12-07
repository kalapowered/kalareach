/**
 * The composer's one strong Send, and what stands behind it.
 *
 * Send is the one filled control. Steer and Queue stand behind a small visible control beside it,
 * and a long press on Send opens the same panel; the panel also holds Stop while there is text
 * waiting to be sent. Stop takes Send's place while the field is empty, and is drawn only while the
 * host says the agent works: the caller passes it as `null` otherwise, and nothing here draws a
 * control for an action it was not given.
 */

import { useEffect, useId, useRef, useState, type ReactNode } from 'react'

import { useLongPress } from './long-press'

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

export function SendControl({
  sendId,
  describedBy,
  sendDisabled,
  onSend,
  fieldEmpty,
  steer,
  queue,
  stop,
  target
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
}): ReactNode {
  const [open, setOpen] = useState(false)
  const panelId = useId()
  const root = useRef<HTMLDivElement | null>(null)
  const toggle = useRef<HTMLButtonElement | null>(null)

  // While the field is empty, Stop is the one control of the slot. Otherwise Stop is one more item
  // of the panel, so every action stays reachable whatever the field holds.
  const stopInSlot = stop !== null && fieldEmpty
  const items: readonly (readonly [keyof typeof WHAT, string, SendAction])[] = [
    ...(steer === null ? [] : [['steer', 'Steer', steer] as const]),
    ...(queue === null ? [] : [['queue', 'Queue', queue] as const]),
    ...(stop === null || stopInSlot ? [] : [['stop', 'Stop', stop] as const])
  ]
  const panelShown = open && !stopInSlot && items.length > 0

  const press = useLongPress(() => {
    if (items.length > 0 && !stopInSlot) setOpen(true)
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
      onKeyDown={(event) => {
        if (event.key === 'Escape' && panelShown) {
          event.stopPropagation()
          setOpen(false)
          toggle.current?.focus()
        }
      }}
    >
      {stopInSlot ? (
        <button
          type="button"
          id={stop.id}
          className="btn ms-stop"
          title="Interrupt the current turn"
          data-testid={stop.testId}
          disabled={stop.disabled}
          style={{ minBlockSize: target, minInlineSize: target }}
          onClick={stop.run}
        >
          Stop
        </button>
      ) : (
        <button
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
      {items.length > 0 && !stopInSlot ? (
        <button
          ref={toggle}
          type="button"
          className="ms-send-more"
          aria-label="More ways to send"
          aria-haspopup="true"
          aria-expanded={panelShown}
          aria-controls={panelShown ? panelId : undefined}
          style={{ minBlockSize: target, minInlineSize: target }}
          onClick={() => {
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
