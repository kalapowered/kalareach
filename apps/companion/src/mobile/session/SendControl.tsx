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
 * A press is the control's own only if it began on the control that stands there at the release, and
 * only if it began a moment (the settle time, for Send as for Stop) after the control took the place: a
 * second tap that was meant for Send can land on Stop and end the turn, and one meant for Stop can land
 * on Send and send a draft that nobody meant to send. Such a press commits nothing, and the screen says
 * so where it moves and covers no control. A click that a pointer made commits only with the press that
 * it ends; an activation with no pointer (a key, an assistive tool) is the person's own and begins when
 * it comes.
 */

import {
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
  type MouseEvent as ReactMouseEvent,
  type PointerEvent as ReactPointerEvent,
  type ReactNode,
  type RefObject
} from 'react'

import { CommitButton, Sheet } from '../../components/ui'
import { madeBy, useLongPress } from './long-press'
import { CLICK_WAIT_MS, SETTLE_MS } from './settle'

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
export type Role = 'send' | 'stop'

/**
 * A press that has begun on the control in the place: in which mount of the control, what it was, when it
 * began, and by what. The screen holds ONE record and hands it down, so a press that began in an earlier
 * mount (another session was shown under the finger) is found by the present one, and commits nothing.
 * A pointer press belongs to its own pointer: only that pointer's release or cancel ends it. `ended` says
 * that the press has just ended on this control, so the click that follows is its click; a click that
 * finds no such record begins when it comes. An ended press that gets no click is dropped (see the record).
 */
export interface Press {
  readonly mount: string
  readonly role: Role
  readonly began: number
  readonly by: 'pointer' | 'key'
  readonly pointer: number
  /** The kind of the pointer (`touch`, `pen`, `mouse`); empty for a key. */
  readonly type: string
  readonly ended: boolean
}

/** The screen's one holder of the press under way: a control reads and writes it by these two calls. */
export interface PressRecord {
  readonly read: () => Press | null
  readonly write: (press: Press | null) => void
}

/**
 * Makes an empty record. A press that has ended and got no click is dropped by the record itself, at the
 * next pointer's or key's start anywhere and `CLICK_WAIT_MS` after it was written as ended, whichever is first:
 * the click of the press clears the record before either, and nothing else clears an ended press sooner.
 */
export function createPressRecord(): PressRecord {
  let held: Press | null = null
  // Takes away the timer and the listeners of the ended press that is held.
  let forget: (() => void) | null = null
  return {
    read: () => held,
    write: (press) => {
      forget?.()
      forget = null
      held = press
      if (press === null || !press.ended) return
      const drop = () => {
        forget?.()
        forget = null
        if (held === press) held = null
      }
      const timer = setTimeout(drop, CLICK_WAIT_MS)
      document.addEventListener('pointerdown', drop, true)
      document.addEventListener('keydown', drop, true)
      forget = () => {
        clearTimeout(timer)
        document.removeEventListener('pointerdown', drop, true)
        document.removeEventListener('keydown', drop, true)
      }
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
  onDropped,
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
  /** Called before the focus can leave the field by any activation of Send, Stop or the small control. */
  readonly onPress: () => void
  /** True while the change being drawn was made by a letter that the person typed in the field. */
  readonly typedRef: RefObject<boolean>
  /** The screen's one record of the press that is under way on Send or Stop, whichever mount it began in. */
  readonly pressed: PressRecord
  /** Tells the screen which press was dropped (so it can say so), or that none stands. */
  readonly onDropped: (dropped: Role | null) => void
  /** Where the focus goes where the control that held it has gone. */
  readonly focusWhenGone: () => HTMLElement | null
}): ReactNode {
  const [open, setOpen] = useState(false)
  // The control that a long press whose time has been reached stands on: that control shows it.
  const [armed, setArmed] = useState<Role | null>(null)
  const toggle = useRef<HTMLButtonElement | null>(null)
  const slot = useRef<HTMLButtonElement | null>(null)
  // Whether the focus stood on a control of this wrapper: a control that is taken out of the page gives no
  // blur, so the mark is what tells the drawing of a change that the focus was here.
  const focusWas = useRef(false)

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
  // The control that the finger went down on has left the place: its mark goes with it, and does not come
  // back on the control that takes the place after.
  if (armed !== null && armed !== role) setArmed(null)
  const close = () => {
    setOpen(false)
  }
  const show = () => {
    leaveField()
    setOpen(true)
  }

  // A new mount starts with nothing dropped: a press that crossed a session says nothing in the new one.
  useEffect(() => {
    onDropped(null)
  }, [onDropped])

  // When the control in the place took it. A press that began less than the settle time after it
  // commits nothing; the control is drawn ready all the same. A control that a new mount draws took the
  // place at the mount (another session, a new opening, the way back from the terminal view): a second tap
  // of a double tap that crosses the mount is dropped as it is at any other change. One kind of drawing has
  // no settle: a letter that the person wrote in the field, which is their own act (a 'y' and a tap on
  // Send send), whether it made Send take the place or Send stood since the mount (a Send that took the
  // place at a later change keeps its settle through a letter). Send appearing because a draft
  // or a file arrived from elsewhere settles as any other change does, so a press meant for Stop sends no
  // text that the person did not write here.
  const [mounted] = useState(() => performance.now())
  const took = useRef<{ readonly role: Role; readonly at: number }>({ role, at: mounted })
  // The control the place shows now, read by what listens on the page when a pointer ends.
  const roleNow = useRef(role)
  // The mark of a typed letter is read and cleared at every drawing, by the step that sees the change of the
  // slot: no timer decides which change a letter made.
  useLayoutEffect(() => {
    roleNow.current = role
    const typed = typedRef.current
    typedRef.current = false
    if (took.current.role !== role) {
      took.current = { role, at: role === 'send' && typed ? Number.NEGATIVE_INFINITY : performance.now() }
      // A key press ends with the change: its release lands elsewhere, and no old record may refuse a later
      // activation. A pointer press stays until its own release or cancel.
      const held = pressed.read()
      if (held !== null && held.by === 'key') pressed.write(null)
      onDropped(null)
    } else if (typed && role === 'send' && took.current.at === mounted) {
      // A letter on a Send that has stood since the mount ends the quiet time of the mount alone.
      took.current = { role, at: Number.NEGATIVE_INFINITY }
    }
  })
  // The control that held the focus is gone with the change of the place: the focus goes to the line that
  // says what became of the send, never to the field, whose focus raises the keyboard, and never to the
  // control that took the place, so a second press of the same key does not reach it. This runs after the
  // drawing's refs are set, so that the line of a send that this drawing shows is there to take it.
  const shown = useRef(role)
  useEffect(() => {
    if (shown.current === role) return
    shown.current = role
    const active = document.activeElement
    if (focusWas.current && (active === null || active === document.body)) {
      focusWas.current = false
      focusWhenGone()?.focus({ preventScroll: true })
    }
  }, [role, focusWhenGone])
  const mount = useId()

  // The press counts as long at its release, and it is then the sheet's: a tap that follows is no tap. Only
  // a press that began with something to open is long; choices that are gone at the release open nothing.
  // The snapshot is taken again at the release, before the sheet takes the focus from the field: the guard's
  // window from the pointer's start has ended by then.
  const press = useLongPress({
    canOpen: () => canOpen,
    open: () => {
      if (!canOpen) return false
      onPress()
      show()
      return true
    },
    arm: (on) => {
      setArmed(on ? role : null)
    }
  })

  // The end of a pointer press, heard on the wrapper so that a release after the control was re-made
  // under the finger is heard too. Only the press's own pointer ends it.
  const released = (event: ReactPointerEvent<HTMLElement>) => {
    const held = pressed.read()
    if (held === null || held.by !== 'pointer' || held.pointer !== event.pointerId) return
    // A press of an earlier mount ends here too, so that its click is met by it (and refused) and that it
    // is dropped with the others if no click comes.
    pressed.write({ ...held, ended: true })
    // The slot was re-made under the finger: the press is dropped, and the line says so. A press of an
    // earlier mount says nothing in this one.
    if (held.mount === mount && held.role !== role) onDropped(held.role)
  }
  const wrapper = useRef<HTMLDivElement | null>(null)
  // A pointer press ends where its own pointer ends, wherever that is: a cancel, a release that lands outside
  // the wrapper (where the finger lay when the control was re-made under it, or where a person slid to), or
  // the page's loss of the pointer (the window's blur, the page hidden). No record outlives its pointer, so a
  // later activation that no pointer made is never refused by an old one. Where the place changed hands during
  // the press, the line says that nothing was committed, wherever the release landed; where it did not, a
  // person who slid away has cancelled, and nothing is said. A press of an earlier mount says nothing in this one.
  const finish = useCallback(
    (pointer: number | null) => {
      const held = pressed.read()
      if (held === null || held.by !== 'pointer' || (pointer !== null && held.pointer !== pointer)) return
      pressed.write(null)
      if (held.mount === mount && held.role !== roleNow.current) onDropped(held.role)
    },
    [mount, onDropped, pressed]
  )
  const cancelled = (event: ReactPointerEvent<HTMLElement>) => {
    finish(event.pointerId)
  }
  // A click that lands on the wrapper, not on the control (the control was re-made between the press and
  // its release), is the end of the press that made it: no record is left to refuse a later activation.
  const stray = (event: ReactMouseEvent<HTMLElement>) => {
    if (event.target === slot.current) return
    const held = pressed.read()
    if (held !== null && held.mount === mount) pressed.write(null)
  }
  // What is heard on the page while the control stands: an end that lands outside the wrapper, and the page's
  // loss of the pointer. A release inside the wrapper is `released`'s, and its click comes after it.
  useEffect(() => {
    const ended = (event: PointerEvent) => {
      if (event.target instanceof Node && wrapper.current?.contains(event.target) === true) return
      finish(event.pointerId)
    }
    const lost = () => {
      finish(null)
    }
    const hidden = () => {
      if (document.visibilityState === 'hidden') finish(null)
    }
    document.addEventListener('pointerup', ended, true)
    document.addEventListener('pointercancel', ended, true)
    window.addEventListener('blur', lost)
    document.addEventListener('visibilitychange', hidden)
    return () => {
      document.removeEventListener('pointerup', ended, true)
      document.removeEventListener('pointercancel', ended, true)
      window.removeEventListener('blur', lost)
      document.removeEventListener('visibilitychange', hidden)
    }
  }, [finish])

  const commit = (event: ReactMouseEvent<HTMLElement>) => {
    onPress()
    const held = pressed.read()
    pressed.write(null)
    // The first click that a long press makes belongs to the press, which opened the sheet or was cancelled.
    if (press.swallowClick(event.nativeEvent)) return
    // A click is the click of a recorded press only where the record says that its press has ended on this
    // control (the record still stands: no pointer or key has begun since, and the click wait has not passed) and
    // the click is that press's own: the same pointer where the engine names one. One tap of a finger is clicked in
    // the finger's name by Chromium, but by WebKit in the name of the mouse (type mouse, id 1, where the finger is
    // type touch, id 2): the engine's compatibility click. A real mouse's click always follows that mouse's own
    // `pointerdown`, which writes a record of its own over a finger's, so a click that names the mouse where a
    // finger's press stands ended is that finger's click (`madeBy`). Another touch pointer or a pen is not.
    const counted =
      held !== null && held.ended && (held.by === 'key' || madeBy(event.nativeEvent, held.pointer, held.type))
        ? held
        : null
    // A click that a pointer made (its `detail` is above zero) commits only with the press it ends. A press that began
    // while the control was off recorded nothing, and where the control turns on before the release the click is no
    // activation of the person's own: it would send or stop under a finger that aimed at something else. An
    // activation with no pointer (a key, an assistive tool: `detail` zero) is the person's own and begins when it comes.
    if (counted === null && event.detail > 0) return
    // The click of a press that began in an earlier mount (a session shown under the finger) commits nothing in
    // this one, and says nothing: a press that never ended refused nothing here.
    if (counted !== null && counted.mount !== mount) return
    if (counted !== null && counted.role !== role) {
      onDropped(counted.role)
      return
    }
    const began = counted === null ? performance.now() : counted.began
    if (began < took.current.at + SETTLE_MS) {
      onDropped(role)
      return
    }
    onDropped(null)
    if (role === 'stop' && stop !== null) stop.run()
    else onSend()
  }

  const slotProps = stopInSlot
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
    <div
      ref={wrapper}
      className="ms-send"
      onFocus={() => {
        focusWas.current = true
      }}
      onBlur={(event) => {
        // A blur of an element that is still in the page and goes to another place ends the mark; the
        // blur of an element that was taken out of the page does not.
        const gone = event.target instanceof Node && !event.target.isConnected
        if (!gone && !event.currentTarget.contains(event.relatedTarget)) focusWas.current = false
      }}
      onPointerUp={released}
      onPointerCancel={cancelled}
      onClickCapture={stray}
    >
      <button
        key={role}
        ref={slot}
        {...slotProps}
        type="button"
        style={{ minBlockSize: target, minInlineSize: target }}
        // Its own name, so that the look's two-press rule (`data-armed`: the next press commits) never draws it.
        data-long-press-reached={armed === role && canOpen ? 'true' : undefined}
        onPointerDown={(event) => {
          // The line of the press before stays: it leaves at the commit, and taking it away here would move the
          // controls under the finger that has just gone down on one of them.
          onPress()
          // A disabled control takes no press, though an engine passes the pointer to it: a record of it would
          // go on to drop, with words, a press that the control never took.
          if (event.isPrimary && !slotProps.disabled) {
            pressed.write({
              mount,
              role,
              began: performance.now(),
              by: 'pointer',
              pointer: event.pointerId,
              type: event.pointerType,
              ended: false
            })
          }
          if (!stopInSlot) press.handlers.onPointerDown(event)
        }}
        onPointerMove={stopInSlot ? undefined : press.handlers.onPointerMove}
        onContextMenu={stopInSlot ? undefined : press.handlers.onContextMenu}
        onKeyDown={(event) => {
          if ((event.key === 'Enter' || event.key === ' ') && !event.repeat) {
            onDropped(null)
            // Enter clicks at the key's press, Space at its release: a press has ended when its click comes.
            pressed.write({
              mount,
              role,
              began: performance.now(),
              by: 'key',
              pointer: -1,
              type: '',
              ended: event.key === 'Enter'
            })
          }
        }}
        onKeyUp={(event) => {
          const held = pressed.read()
          if (event.key === ' ' && held !== null && held.mount === mount && held.by === 'key') {
            pressed.write({ ...held, ended: true })
          }
        }}
        onBlur={() => {
          // The focus leaves the control: a key press that is still in the record ends here.
          const held = pressed.read()
          if (held !== null && held.mount === mount && held.by === 'key') pressed.write(null)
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
          onClick={() => {
            onPress()
            show()
          }}
        >
          <span aria-hidden="true">&#9662;</span>
        </button>
      ) : stopInSlot ? (
        // Stop stands where Send stood, and the small control is gone: its room stays, so that the controls beside
        // Send do not move into the place that a second tap meant for Send lands on.
        <span
          className="ms-send-more-room"
          aria-hidden="true"
          style={{ minBlockSize: target, minInlineSize: target }}
        />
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
