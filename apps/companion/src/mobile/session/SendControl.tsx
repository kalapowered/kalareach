/**
 * The composer's one strong Send, and what stands behind it.
 *
 * Send is the one filled control. Steer and Queue stand behind a small visible control beside it,
 * and a long press on Send opens the same sheet at its release; the sheet also holds Stop while there
 * is text waiting to be sent. Stop takes Send's place while the field is empty, and is drawn only
 * while the host says the agent works: the caller passes it as `null` otherwise, and nothing here
 * draws a control for an action it was not given.
 *
 * Send and Stop stand in one place, and the host's answer to a send changes which of them is there.
 * A press is the control's own only if it began on the control that stands there at the release, and,
 * for Stop, only if it began a moment after Stop took the place: a second tap that was meant for Send
 * can land on Stop and end the turn, and one meant for Stop can land on Send and send a draft that
 * nobody meant to send. Such a press commits nothing.
 */

import { useId, useLayoutEffect, useRef, useState, type ReactNode, type RefObject } from 'react'

import { CommitButton, Sheet } from '../../components/ui'
import { useLongPress } from './long-press'
import { SETTLE_MS } from './settle'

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

/** The sheet's name, which is the small control's own. */
const TITLE = 'More ways to send'

/** The two controls that stand in the one place. */
type Role = 'send' | 'stop'

/**
 * A press that has begun on the control in the place: in which mount of the control, what it was, when it
 * began, and by what. The screen holds ONE record and hands it down, so a press that began in an earlier
 * mount (another session was shown under the finger) is found by the present one, and commits nothing.
 */
export interface Press {
  readonly mount: string
  readonly role: Role
  readonly began: number
  readonly by: 'pointer' | 'key'
}

/** The screen's one holder of the press under way: a control reads and writes it by these two calls. */
export interface PressRecord {
  readonly read: () => Press | null
  readonly write: (press: Press | null) => void
}

/** Makes an empty record. */
export function createPressRecord(): PressRecord {
  let held: Press | null = null
  return {
    read: () => held,
    write: (press) => {
      held = press
    }
  }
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
  leaveField,
  onPress,
  typedRef,
  pressed,
  focusWhenGone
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
  /** Takes the focus from the field as the sheet opens. */
  readonly leaveField: () => void
  /** Called at the start of every press on Send, Stop and the small control, before the focus leaves the field. */
  readonly onPress: () => void
  /** True while the change being drawn was made by a letter that the person typed in the field. */
  readonly typedRef: RefObject<boolean>
  /** The screen's one record of the press that is under way on Send or Stop, whichever mount it began in. */
  readonly pressed: PressRecord
  /** Where the focus goes at the close when the small control has gone or cannot hold it. */
  readonly focusWhenGone: () => HTMLElement | null
}): ReactNode {
  const [open, setOpen] = useState(false)
  const toggle = useRef<HTMLButtonElement | null>(null)

  // While the field is empty, Stop is the one control of the slot. Otherwise Stop is one more item
  // of the sheet, so every action stays reachable whatever the field holds.
  const stopInSlot = stop !== null && fieldEmpty
  const role: Role = stopInSlot ? 'stop' : 'send'
  const items: readonly (readonly [keyof typeof WHAT, string, SendAction])[] = [
    ...(steer === null ? [] : [['steer', 'Steer', steer] as const]),
    ...(queue === null ? [] : [['queue', 'Queue', queue] as const]),
    ...(stop === null || stopInSlot ? [] : [['stop', 'Stop', stop] as const])
  ]
  const canOpen = items.length > 0 && !stopInSlot
  // A sheet whose small control has gone is shut, and stays shut if the control comes back.
  if (open && !canOpen) setOpen(false)
  const close = () => {
    setOpen(false)
  }
  const show = () => {
    leaveField()
    setOpen(true)
  }

  // When the control in the place took it. A press that began less than the settle time after it
  // commits nothing; the control is drawn ready all the same. One change has no settle: Send taking
  // the place back because the person wrote a letter in the field, which is their own act (a 'y' and a
  // tap on Send send). Send appearing because a draft or a file arrived from elsewhere settles as any
  // other change does, so a press meant for Stop sends no text that the person did not write here.
  const took = useRef<{ readonly role: Role; readonly at: number }>({ role, at: Number.NEGATIVE_INFINITY })
  // The mark of a typed letter is read and cleared at every drawing, by the step that sees the change of the
  // slot: no timer decides which change a letter made.
  useLayoutEffect(() => {
    const typed = typedRef.current
    typedRef.current = false
    if (took.current.role !== role) {
      took.current = { role, at: role === 'send' && typed ? Number.NEGATIVE_INFINITY : performance.now() }
    }
  })
  const mount = useId()

  const press = useLongPress(() => {
    if (canOpen) show()
  })

  const commit = (event: { readonly detail: number }) => {
    const mine = pressed.read()
    pressed.write(null)
    // The click that ends a long press belongs to the press, which opened the sheet.
    if (press.swallowClick()) return
    // A press that began in an earlier mount (a session shown under the finger) is no press of this one.
    if (mine !== null && mine.mount !== mount) return
    // A click that no press of this control came before (a script's, or a reader's activation) begins
    // when it comes. One that does is the end of that press.
    const counted = mine !== null && mine.by === (event.detail > 0 ? 'pointer' : 'key') ? mine : null
    if (counted !== null && counted.role !== role) return
    const began = counted === null ? performance.now() : counted.began
    if (began < took.current.at + SETTLE_MS) return
    if (role === 'stop' && stop !== null) stop.run()
    else onSend()
  }

  const slot = stopInSlot
    ? ({
        id: stop.id,
        className: 'btn ms-stop',
        title: 'Interrupt the current turn',
        'data-testid': stop.testId,
        disabled: stop.disabled
      } as const)
    : ({
        id: sendId,
        className: 'btn btn-primary ms-send-button',
        'aria-describedby': describedBy,
        disabled: sendDisabled
      } as const)

  return (
    <div className="ms-send">
      <button
        {...slot}
        type="button"
        style={{ minBlockSize: target, minInlineSize: target }}
        onPointerDown={(event) => {
          onPress()
          if (event.isPrimary) pressed.write({ mount, role, began: performance.now(), by: 'pointer' })
          if (!stopInSlot) press.handlers.onPointerDown(event)
        }}
        onPointerMove={stopInSlot ? undefined : press.handlers.onPointerMove}
        onPointerUp={stopInSlot ? undefined : press.handlers.onPointerUp}
        onPointerCancel={() => {
          pressed.write(null)
          if (!stopInSlot) press.handlers.onPointerCancel()
        }}
        onPointerLeave={stopInSlot ? undefined : press.handlers.onPointerLeave}
        onContextMenu={stopInSlot ? undefined : press.handlers.onContextMenu}
        onKeyDown={(event) => {
          if ((event.key === 'Enter' || event.key === ' ') && !event.repeat) {
            pressed.write({ mount, role, began: performance.now(), by: 'key' })
          }
        }}
        onClick={commit}
      >
        {stopInSlot ? 'Stop' : 'Send'}
      </button>
      {canOpen ? (
        <button
          ref={toggle}
          type="button"
          className="ms-send-more"
          aria-label={TITLE}
          aria-haspopup="dialog"
          aria-expanded={open}
          style={{ minBlockSize: target, minInlineSize: target }}
          onPointerDown={onPress}
          onClick={show}
        >
          <span aria-hidden="true">&#9662;</span>
        </button>
      ) : null}
      <Sheet
        open={open}
        title={TITLE}
        closeLabel="Close"
        onClose={close}
        returnTo={toggle}
        focusWhenGone={focusWhenGone}
      >
        <div className="ms-send-items">
          {items.map(([kind, name, action]) => (
            <CommitButton
              key={kind}
              id={action.id}
              data-testid={action.testId}
              aria-label={name}
              aria-describedby={[`${action.id}-what`, action.describedBy].filter(Boolean).join(' ')}
              disabled={action.disabled}
              style={{ minBlockSize: target }}
              onCommit={() => {
                close()
                action.run()
              }}
            >
              <span className="ms-send-item-name">{name}</span>
              <span className="ms-send-item-what" id={`${action.id}-what`}>
                {WHAT[kind]}
              </span>
            </CommitButton>
          ))}
        </div>
      </Sheet>
    </div>
  )
}
