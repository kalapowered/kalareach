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
 * it ends; an activation with no pointer (a key, an assistive tool) is the person's own. A press begins at
 * its event's own stamp and is judged at its begin: one that began before the control was ready, or in
 * another version of the control (it changed role, or went off and came back), commits nothing, and no
 * later change frees it.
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

import { CommitButton, Sheet, beganAt, type PressGuard } from '../../components/ui'
import { useLongPress } from './long-press'
import { CLICK_WAIT_MS, SETTLE_MS } from './settle'

/** One action of the composer, as the caller decides it. */
export interface SendAction {
  readonly id: string
  readonly testId: string
  readonly disabled: boolean
  readonly describedBy?: string
  readonly run: () => void
}

type TurnAction = SendAction & { readonly turn: string }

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

/** Which action changed, or an edit to the draft under a held Send. */
export type DroppedPress = Role | 'edit'

/**
 * A press that has begun on the control in the place: in which mount of the control, what it was, in which
 * version of the mount, whether it began (by the event's own stamp) before the control was ready, and by
 * what. The screen holds ONE record and hands it down, so a press that began in an
 * earlier mount (another session was shown under the finger) is found by the present one, and commits nothing.
 * A pointer press belongs to its own pointer: only that pointer's release or cancel ends it. `ended` says
 * that the press has just ended on this control, so the click that follows is its click, whatever pointer
 * that click names; a pointer's click that finds no such record commits nothing, and a click with no pointer
 * (a key, an assistive tool) that finds none begins at its own stamp. An ended press that gets no click is
 * dropped (see the record).
 */
export interface Press {
  readonly mount: string
  readonly role: Role
  /** The mount's number at the begin: it grows at each change of role and at each change from live to off. */
  readonly version: number
  /** A separate count lets the status distinguish an edit from a change of button. */
  readonly edit: number
  readonly prompt: object | null
  /** Whether the begin lay before the time that the control was ready from: decided at the begin, kept to the click. */
  readonly early: boolean
  readonly by: 'pointer' | 'key'
  readonly pointer: number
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

interface Prompt {
  readonly target: string
  readonly stored: string | undefined
  readonly owner: () => string
}

// The sheet and tray keep focus when a poll replaces one running turn with another.
// Each target change invalidates presses in progress, even if the first target returns.
export function useTurnPress(turn: string | null, prompt?: Prompt): PressGuard {
  const stored = prompt?.stored
  const shown = useRef({ since: 0, turn, stored })
  useLayoutEffect(() => {
    // A first save names the same draft. Replacing a named draft cancels the press.
    if (shown.current.turn === turn && shown.current.stored === undefined && stored !== undefined) {
      shown.current.stored = stored
    } else {
      shown.current = { since: performance.now(), turn, stored }
    }
  }, [turn, stored])
  return {
    begin: (_button, began) => turn !== null && began >= shown.current.since
      ? { target: shown.current, owner: prompt?.owner() }
      : null,
    end: (_button, kept) => turn !== null && 'target' in kept && kept.target === shown.current &&
      'owner' in kept && kept.owner === prompt?.owner()
  }
}

export function SendControl({
  sendId,
  prompt,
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
  readonly prompt?: Prompt
  readonly describedBy: string | undefined
  readonly sendDisabled: boolean
  readonly onSend: () => void
  /** Whether the field holds nothing to send. */
  readonly fieldEmpty: boolean
  readonly steer: TurnAction | null
  readonly queue: SendAction | null
  /** Present only while the host says that the agent works. */
  readonly stop: TurnAction | null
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
  readonly onDropped: (dropped: DroppedPress | null) => void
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
  const sheetStop = useTurnPress(stop !== null && !stopInSlot && !stop.disabled ? stop.turn : null)
  const sheetSteer = useTurnPress(steer !== null && !steer.disabled ? steer.turn : null)
  const sheetQueue = useTurnPress(queue !== null && !queue.disabled ? prompt?.target ?? queue.id : null, prompt)
  const mainSend = useTurnPress(sendDisabled || stopInSlot ? null : prompt?.target ?? sendId, prompt)
  const role: Role = stopInSlot ? 'stop' : 'send'
  // Whether the control in the place takes a press now.
  const live = !(stopInSlot ? stop.disabled : sendDisabled)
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

  // The earliest begin that may commit. A press that began before it commits nothing; the control is drawn
  // ready all the same. A control that a new mount draws took the place at the mount (another session, a new
  // opening, the way back from the terminal view), so it is ready from the mount's time plus the settle time,
  // and so is the control that takes the place at a later change: a second tap of a double tap that crosses
  // either is dropped. One kind of drawing has no settle: a letter that the person wrote in the field, which is
  // their own act (a 'y' and a tap on Send send). It makes the Send that it brings ready from the change, and it
  // brings a Send that has stood since the mount ready from the letter or from its own time, whichever is
  // earlier (the smaller of the two), and never for a press that is already down. A Send that took the place at a
  // later change keeps its settle through a letter, and Send appearing because a draft or a file arrived from
  // elsewhere settles as any other change does, so a press meant for Stop sends no text that the person did not
  // write here.
  const [mounted] = useState(() => performance.now())
  const readyFrom = useRef(mounted + SETTLE_MS)
  // One number for this mount. It grows at each change of role and at each change from live to off, so a
  // press that began before such a change is known by it. A change from off to live needs no count, but the
  // control that comes back is a new control for a press: the ready time becomes the larger of itself and the
  // change's time (no settle time is added, the role is the same), so a press whose own stamp lies before it,
  // handled after it, meets the time rule.
  const version = useRef(0)
  const edit = useRef(0)
  const wasLive = useRef(live)
  const turn = stopInSlot ? stop.turn : null
  const previousTurn = useRef(turn)
  useLayoutEffect(() => {
    // Stop can change targets without first turning into Send. Keep the key or pointer
    // record until its click so a release on the new turn cannot count as a fresh press.
    const changed = turn !== null && previousTurn.current !== null && turn !== previousTurn.current
    if (changed || (!live && wasLive.current)) version.current += 1
    if (changed || (live && !wasLive.current)) readyFrom.current = Math.max(readyFrom.current, performance.now())
    wasLive.current = live
    previousTurn.current = turn
  }, [live, turn])
  // Whether the control has stood in the place that the mount drew it in.
  const sinceMount = useRef(true)
  // The control the place shows now, read by what listens on the page when a pointer ends.
  const roleNow = useRef(role)
  // The mark of a typed letter is read and cleared at every drawing, by the step that sees the change of the
  // slot: no timer decides which change a letter made.
  useLayoutEffect(() => {
    const typed = typedRef.current
    typedRef.current = false
    if (roleNow.current !== role) {
      const now = performance.now()
      readyFrom.current = role === 'send' && typed ? now : now + SETTLE_MS
      version.current += 1
      sinceMount.current = false
      // A key press ends with the change: its release lands elsewhere, and no old record may refuse a later
      // activation. A pointer press stays until its own release or cancel.
      const held = pressed.read()
      if (held !== null && held.by === 'key') pressed.write(null)
      onDropped(null)
    } else if (typed && role === 'send') {
      // An edit cancels the held press even if the text changes back. A fresh tap need not wait.
      edit.current += 1
      if (sinceMount.current) readyFrom.current = Math.min(readyFrom.current, performance.now())
    }
    roleNow.current = role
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
    // A click that a pointer made (its `detail` is above zero) is the click of the press whose end the record holds,
    // whatever pointer the click names: the order of events ties them, since the click follows the release at once and
    // the record goes with it. Engines and libraries name a pointer's click in different ways, so the name decides
    // nothing. A key with its own record is judged by that record. An activation with no pointer and no key record (an
    // assistive tool: `detail` zero) is the person's own: it begins at its own stamp and reads no pointer's record.
    const counted = held !== null && held.ended && (held.by === 'key' || event.detail > 0) ? held : null
    // A pointer's click with no press behind it commits nothing, and says nothing: a press that began while the
    // control was off recorded nothing, and where the control turns on before the release the click would send or
    // stop under a finger that aimed at something else.
    if (counted === null && event.detail > 0) return
    // The click of a press that began in an earlier mount (a session shown under the finger) commits nothing in
    // this one, and says nothing: a press that never ended refused nothing here.
    if (counted !== null && counted.mount !== mount) return
    // A press that began in another version of this mount (the control changed role, or went off and came back)
    // commits nothing, whatever the control is now, and says so here, at its click.
    if (counted !== null && counted.version !== version.current) {
      onDropped(counted.role)
      return
    }
    // A press that began before the control was ready commits nothing. A press has its begin from its own
    // record; a click with no record begins at its own stamp.
    const early = counted === null ? beganAt(event.timeStamp) < readyFrom.current : counted.early
    if (early) {
      onDropped(role)
      return
    }
    if (role === 'send') {
      const kept = counted === null ? mainSend.begin(event.currentTarget, beganAt(event.timeStamp)) : counted.prompt
      if ((counted !== null && counted.edit !== edit.current) || kept === null || !mainSend.end(event.currentTarget, kept)) {
        onDropped('edit')
        return
      }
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
          if (event.isPrimary && live) {
            const began = beganAt(event.timeStamp)
            pressed.write({
              mount,
              role,
              version: version.current,
              edit: edit.current,
              prompt: mainSend.begin(event.currentTarget, began),
              early: began < readyFrom.current,
              by: 'pointer',
              pointer: event.pointerId,
              ended: false
            })
          }
          if (!stopInSlot) press.handlers.onPointerDown(event)
        }}
        onPointerMove={stopInSlot ? undefined : press.handlers.onPointerMove}
        onContextMenu={stopInSlot ? undefined : press.handlers.onContextMenu}
        onKeyDown={(event) => {
          if (event.key === 'Enter' || event.key === ' ') {
            // A repeated Enter would otherwise produce a click with no press record.
            if (event.repeat) {
              event.preventDefault()
              return
            }
            onDropped(null)
            // Enter clicks at the key's press, Space at its release: a press has ended when its click comes.
            const began = beganAt(event.timeStamp)
            pressed.write({
              mount,
              role,
              version: version.current,
              edit: edit.current,
              prompt: mainSend.begin(event.currentTarget, began),
              early: began < readyFrom.current,
              by: 'key',
              pointer: -1,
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
              guard={kind === 'stop' ? sheetStop : kind === 'steer' ? sheetSteer : sheetQueue}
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
