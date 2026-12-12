/**
 * The components every screen is built from.
 *
 * Two rules run through them. A pressable element gives feedback on press and commits on a
 * completed action: pointer-down highlights, pointer-up over the control commits, and a press that
 * slides away is cancelled. And nothing here decides its own colour: the tokens do, so light, dark
 * and high contrast are one implementation.
 */

import {
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
  type ButtonHTMLAttributes,
  type HTMLAttributes,
  type ReactNode,
  type Ref,
  type RefObject
} from 'react'
import { createPortal } from 'react-dom'

import markLight from '../assets/kala-mark.svg'
import markDark from '../assets/kala-mark-dark.svg'
import { Announcer, AnnouncementScope, useAnnounced, useAnnouncedIn, useAnnouncer } from './announcements'
import { useReviewHold } from './reviewGuard'
import { frameOfElement } from './resting'
import { fullNoticeRoom, noticeRoom, sessionTargets } from './noticeRoom'
import { BACK_LAYER, useBackItem } from './back-stack'
import { failureMessage, type HostPort } from '../host/port'
import { CLICK_WITHIN, SLOP } from '../markdown/link-target'
import { currentToastDock, offerToastDock, toastDwell, useToastDock } from './toast'
import { applyMode, modeApplications, shownMode, type ColourMode } from '../theme-init'
import {
  animateSpring,
  DRAG_THRESHOLD,
  prefersReducedMotion,
  rubberband,
  shouldDismiss,
  VelocityTracker,
  type Animation
} from '../motion'

/* ---- Brand ----------------------------------------------------------------------------------- */

/** The product mark and wordmark. */
export function Brand(): ReactNode {
  return (
    <div className="brand">
      <img className="mark-light" src={markLight} alt="" width={31} height={31} />
      <img className="mark-dark" src={markDark} alt="" width={31} height={31} />
      <span className="brand-divider" aria-hidden="true" />
      <span className="brand-word">
        Kala<span>Reach</span>
      </span>
    </div>
  )
}

/* ---- Buttons --------------------------------------------------------------------------------- */

type ButtonTone = 'default' | 'primary' | 'sage' | 'danger' | 'quiet'

interface ButtonProps extends Omit<ButtonHTMLAttributes<HTMLButtonElement>, 'className'> {
  readonly tone?: ButtonTone
  /** `large` is the 54 px button of a screen's one decision; a secondary beside it takes the same height. */
  readonly size?: 'default' | 'large'
  readonly children: ReactNode
  /** The button element, for a caller that moves focus to it. */
  readonly ref?: Ref<HTMLButtonElement>
}

/** A button. */
export function Button({ tone = 'default', size = 'default', children, ...rest }: ButtonProps): ReactNode {
  const toneClass = tone === 'default' ? '' : ` btn-${tone}`
  const sizeClass = size === 'large' ? ' btn-large' : ''
  return (
    <button type="button" className={`btn${toneClass}${sizeClass}`} {...rest}>
      {children}
    </button>
  )
}

/** A button that is only an icon, and therefore needs a label. */
export function IconButton({
  label,
  children,
  ...rest
}: Omit<ButtonHTMLAttributes<HTMLButtonElement>, 'className'> & {
  readonly label: string
  readonly children: ReactNode
}): ReactNode {
  return (
    <button type="button" className="icon-btn" aria-label={label} title={label} {...rest}>
      {children}
    </button>
  )
}

/**
 * The cross that closes a sheet or dismisses a message card: the look's icon weight (a stroke of 1.8
 * with round ends on a 24 grid) at the size of the other icons in a head (20), so it reads as the
 * settings control and the back control do. It draws nothing the button does not: the target, the
 * name and the press are the button's.
 */
export function CloseGlyph(): ReactNode {
  return (
    <svg viewBox="0 0 24 24" width="20" height="20" aria-hidden="true" focusable="false">
      <path
        d="M6 6l12 12M18 6 6 18"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.8"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  )
}

/**
 * When an event began, on the clock that `performance.now()` reads. An event's stamp is a time on that
 * clock, from the page's time origin, and is earlier than the moment a handler runs by the time the
 * event waited. A stamp that is not on it (none, zero, or later than now, as a page's own synthetic
 * events and some test pages give) is not used: the event began now.
 */
export function beganAt(stamp: number): number {
  const now = performance.now()
  return Number.isFinite(stamp) && stamp > 0 && stamp <= now ? stamp : now
}

/**
 * The test that a press on a commit control passes twice: `begin` at the start of the press (the pointer
 * going down, the key going down, or the click that no press led to) and `end` at its release. Whatever
 * `begin` returns is handed to `end` for the same press.
 */
export interface PressGuard {
  /** What is kept for the press that begins now, or null where it must send nothing. */
  begin(control: HTMLElement, began: number): object | null
  /** Whether the press that kept this is still the press that began, at its release. */
  end(control: HTMLElement, kept: object): boolean
}

/**
 * A control that commits only on a deliberate, completed action.
 *
 * Approving a command is the one place in this product where a mistaken press has a consequence
 * the person cannot take back, so this is not an ordinary button. It highlights on pointer-down,
 * which is the feedback; it commits on pointer-up while the same pointer is still inside it, which
 * is the decision. Dragging off it cancels, and so does losing the pointer. Losing focus cancels a
 * key's press only: a pointer's press is decided by its release, and WebKit takes focus from a
 * button on the press itself.
 *
 * Only the primary button arms it: a right-click is a request for a menu, not a decision. From the
 * keyboard it commits on the key-up of a key it saw go down, so a held key repeats nothing and a
 * key-up that arrives from somewhere else decides nothing. Both keys' own actions are prevented,
 * so the browser sends no click for them.
 *
 * A `click` is judged by what it carries. A click that counts a press follows a press and release
 * of this control, which have already decided: it commits nothing twice, and it never turns a press
 * that slid off into a commit. Chromium's accessibility activation takes that path, pressing and
 * releasing the primary pointer at the control's centre, so its release commits. A click that
 * counts no press comes without one, as WebKit's accessibility activation and a script's `click()`
 * do: a deliberate action, so it commits, once. Nothing is remembered from one event for another,
 * so no decision waits on a click that never comes, as after a key or a touch that slid away.
 *
 * The commit is given the time its press began, on the clock that `performance.now()` reads and that
 * never steps back: the event's own stamp, which the browser takes where the event arrives, so a page
 * whose main thread was busy and ran the handler late still dates the press where it began. A click
 * that counts no press begins at its own stamp.
 *
 * A control may be given a `guard` (`PressGuard`): a press that its `begin` refuses arms nothing, and
 * one that its `end` refuses is not committed.
 */
export function CommitButton({
  onCommit,
  guard,
  tone = 'default',
  children,
  disabled,
  ...rest
}: Omit<ButtonHTMLAttributes<HTMLButtonElement>, 'className' | 'onClick'> & {
  readonly onCommit: (began: number) => void
  readonly guard?: PressGuard
  readonly tone?: ButtonTone
  readonly children: ReactNode
}): ReactNode {
  const [pressed, setPressed] = useState(false)
  const pointer = useRef<number | null>(null)
  const key = useRef<string | null>(null)
  const pointerBegan = useRef(0)
  const keyBegan = useRef(0)
  const pointerKept = useRef<object | null>(null)
  const keyKept = useRef<object | null>(null)

  // Whether a press that kept `kept` at its start is still the press at its release: with no guard, always.
  const released = (control: HTMLElement, kept: object | null): boolean =>
    guard === undefined || (kept !== null && guard.end(control, kept))

  const cancel = useCallback(() => {
    pointer.current = null
    key.current = null
    setPressed(false)
  }, [])

  // A pressed control is drawn a little smaller about its centre: a finger is inside it where it stands at
  // rest, not where its pressed look is drawn, so a release in the outer band of it still commits.
  const inside = (event: { clientX: number; clientY: number }, element: HTMLElement) => {
    const box = frameOfElement(element)
    return (
      event.clientX >= box.left &&
      event.clientX <= box.right &&
      event.clientY >= box.top &&
      event.clientY <= box.bottom
    )
  }

  return (
    <button
      type="button"
      className={`btn${tone === 'default' ? '' : ` btn-${tone}`}`}
      data-pressed={pressed ? 'true' : undefined}
      disabled={disabled}
      onPointerDown={(event) => {
        // The primary button only. `button` is 0 for the primary one on every pointer type.
        if (disabled || event.button !== 0 || pointer.current !== null) return
        const began = beganAt(event.timeStamp)
        // A press that the guard refuses arms nothing: its release sends nothing.
        const kept = guard === undefined ? {} : guard.begin(event.currentTarget, began)
        if (kept === null) return
        event.currentTarget.setPointerCapture(event.pointerId)
        pointer.current = event.pointerId
        pointerBegan.current = began
        pointerKept.current = kept
        setPressed(true)
      }}
      onPointerMove={(event) => {
        if (pointer.current !== event.pointerId) return
        setPressed(inside(event, event.currentTarget))
      }}
      onPointerUp={(event) => {
        if (pointer.current !== event.pointerId) return
        const within = inside(event, event.currentTarget)
        const kept = pointerKept.current
        cancel()
        if (within && !disabled && released(event.currentTarget, kept)) onCommit(pointerBegan.current)
      }}
      onPointerCancel={cancel}
      onLostPointerCapture={cancel}
      onBlur={() => {
        // The key-up would arrive somewhere else.
        key.current = null
        if (pointer.current === null) setPressed(false)
      }}
      onKeyDown={(event) => {
        if (disabled) return
        if (event.key === ' ' || event.key === 'Enter') {
          event.preventDefault()
          if (event.repeat) return
          const began = beganAt(event.timeStamp)
          const kept = guard === undefined ? {} : guard.begin(event.currentTarget, began)
          if (kept === null) return
          key.current = event.key
          keyBegan.current = began
          keyKept.current = kept
          setPressed(true)
        }
      }}
      onKeyUp={(event) => {
        if (event.key !== ' ' && event.key !== 'Enter') return
        event.preventDefault()
        const armed = key.current === event.key
        const kept = keyKept.current
        cancel()
        if (armed && !disabled && released(event.currentTarget, kept)) onCommit(keyBegan.current)
      }}
      onClick={(event) => {
        // This control holds a pointer's capture, so the browser sends it the click after the
        // release wherever the release happened. That click counts the press, which has decided.
        if (event.detail > 0 || disabled) return
        const began = beganAt(event.timeStamp)
        // The click is the press's start and its release at once.
        if (guard !== undefined) {
          const kept = guard.begin(event.currentTarget, began)
          if (kept === null || !guard.end(event.currentTarget, kept)) return
        }
        onCommit(began)
      }}
      {...rest}
    >
      {children}
    </button>
  )
}

/** How long a control that waits for its second press stays armed, in milliseconds. */
export const ARMED_FOR_MS = 6_000

/**
 * How soon after the press that armed it a control takes no second press, in milliseconds. A double
 * click is two presses about a fifth of a second apart; it must not be one decision.
 */
export const SECOND_PRESS_AFTER_MS = 500

/**
 * A control that commits on its second press. A removal that cannot be taken back is not made by
 * one press, whatever the press was: the first arms the control, in the danger colours, with a
 * label that says what the second press does, and the second commits. It disarms by itself when
 * focus leaves it, when Escape is pressed in it, and after [`ARMED_FOR_MS`], so a press that was
 * made and forgotten is not a decision made later. A press that begins less than
 * [`SECOND_PRESS_AFTER_MS`] after the release that armed it is not the second press, however long it
 * is held: the control stays armed and commits nothing, so a double click arms it and does no more.
 * The time is read when the press begins (its pointer-down, or the first key-down of its key), on a
 * clock that never steps back; a click that counts no press begins when it comes. The control also
 * stays armed only while `armKey` is the same: a change of it ends the armed state, with the same
 * element, so focus stays where it was.
 *
 * Each press is a [`CommitButton`]'s, so each is still decided on release inside the control. The
 * armed label is the button's own text, so its accessible name changes with it, and a polite status
 * says it too for a screen reader that does not announce a change of name. The change is a colour
 * change and the words, with no movement, and the control keeps the room of its longer label in both
 * states, so it never changes size and nothing around it moves.
 */
export function TwoPressButton({
  onCommit,
  armedLabel,
  armKey = '',
  tone = 'quiet',
  children,
  disabled,
  ...rest
}: Omit<ButtonHTMLAttributes<HTMLButtonElement>, 'className' | 'onClick'> & {
  readonly onCommit: () => void
  /** What the control says while it waits for its second press. */
  readonly armedLabel: string
  /** What the second press would commit, as a key: when it changes the control is no longer armed. */
  readonly armKey?: string
  readonly tone?: ButtonTone
  readonly children: ReactNode
}): ReactNode {
  const [armedOn, setArmedOn] = useState<string | null>(null)
  const armed = armedOn === armKey
  if (armedOn !== null && armedOn !== armKey) setArmedOn(null)
  const armedAt = useRef(0)
  const wrapper = useRef<HTMLSpanElement>(null)

  const disarm = useCallback(() => {
    setArmedOn(null)
  }, [])

  useEffect(() => {
    if (!armed) return undefined
    const ends = setTimeout(disarm, ARMED_FOR_MS)
    return () => {
      clearTimeout(ends)
    }
  }, [armed, disarm])

  // While armed, a press anywhere else and Escape end it. Focus alone cannot say so: Safari gives a
  // button no focus when a pointer presses it, so a press elsewhere moves nothing out of focus.
  useEffect(() => {
    if (!armed) return undefined
    const away = (event: PointerEvent): void => {
      if (!(event.target instanceof Node) || wrapper.current?.contains(event.target) !== true) disarm()
    }
    const escape = (event: KeyboardEvent): void => {
      if (event.key !== 'Escape') return
      event.stopPropagation()
      disarm()
    }
    document.addEventListener('pointerdown', away, true)
    document.addEventListener('keydown', escape, true)
    return () => {
      document.removeEventListener('pointerdown', away, true)
      document.removeEventListener('keydown', escape, true)
    }
  }, [armed, disarm])

  // A control that is disabled is not armed when it is enabled again.
  const [wasDisabled, setWasDisabled] = useState(disabled === true)
  if ((disabled === true) !== wasDisabled) {
    setWasDisabled(disabled === true)
    if (disabled === true) setArmedOn(null)
  }

  return (
    <span
      ref={wrapper}
      className="two-press"
      onBlur={(event) => {
        if (!event.currentTarget.contains(event.relatedTarget)) disarm()
      }}
    >
      <CommitButton
        tone={tone}
        disabled={disabled}
        data-armed={armed ? 'true' : undefined}
        onCommit={(began) => {
          if (!armed) {
            setArmedOn(armKey)
            armedAt.current = performance.now()
            return
          }
          if (began - armedAt.current < SECOND_PRESS_AFTER_MS) return
          disarm()
          onCommit()
        }}
        {...rest}
      >
        <span className="two-press-label" data-sizer={armedLabel}>
          <span>{armed ? armedLabel : children}</span>
        </span>
      </CommitButton>
      <span className="visually-hidden" role="status">
        {armed ? armedLabel : ''}
      </span>
    </span>
  )
}

/* ---- Small pieces ---------------------------------------------------------------------------- */

export type BadgeStatus = 'needs' | 'working' | 'done' | 'failed' | 'offline'

/**
 * A status pill of one word or two, with a dot. A `status` takes the pill's colours from the status
 * tokens and wins over the `tone`; offline has a hollow dot and the colours of a quiet grey, so it
 * never reads as failed.
 */
export function Badge({
  tone = 'neutral',
  status,
  children,
  ...rest
}: {
  readonly tone?: 'neutral' | 'success' | 'warning' | 'danger' | 'accent'
  readonly status?: BadgeStatus
  readonly children: ReactNode
} & Omit<HTMLAttributes<HTMLSpanElement>, 'className'>): ReactNode {
  return (
    <span className={status === undefined ? `badge ${tone}` : `badge status-${status}`} {...rest}>
      {children}
    </span>
  )
}

/**
 * The dot before the words that say whether a host is in contact. The words carry the state, so the
 * dot is hidden from assistive technology; `.status-dot` sets its size, level and distance.
 */
function StatusDot({ connected }: { readonly connected: boolean }): ReactNode {
  return <span className={connected ? 'status-dot' : 'status-dot offline'} aria-hidden="true" />
}

/**
 * The words that say a state, with the dot that shows it hanging in front of them. The words are a
 * block of their own beside the dot (`.status-words`), so a line of them that wraps starts under the
 * first line's words and not under the dot, and a rule that bounds the block's height cuts the
 * words and leaves the dot on the first line.
 */
export function StatusLine({
  connected,
  wordsClass,
  children
}: {
  readonly connected: boolean
  /** A class for the block of words alone, for a rule that treats one line's words unlike the others. */
  readonly wordsClass?: string
  readonly children: ReactNode
}): ReactNode {
  return (
    <span className="status-line">
      <StatusDot connected={connected} />
      <span className={wordsClass === undefined ? 'status-words' : `status-words ${wordsClass}`}>{children}</span>
    </span>
  )
}

/** A card. */
export function Card({
  children,
  ...rest
}: { readonly children: ReactNode } & Record<string, unknown>): ReactNode {
  return (
    <section className="card" {...rest}>
      {children}
    </section>
  )
}

/** A two-state switch. */
export function Switch({
  checked,
  label,
  onChange,
  disabled = false,
  describedBy
}: {
  readonly checked: boolean
  readonly label: string
  readonly onChange: (next: boolean) => void
  readonly disabled?: boolean
  /** The identifier of the words that say what it does, which a screen reader reads with it. */
  readonly describedBy?: string
}): ReactNode {
  return (
    <button
      type="button"
      role="switch"
      className="switch-control"
      aria-checked={checked}
      aria-label={label}
      aria-describedby={describedBy}
      aria-disabled={disabled || undefined}
      onClick={() => {
        if (!disabled) onChange(!checked)
      }}
    >
      <span className="switch-thumb" />
    </button>
  )
}

/** The press of a set of choices: one record, with its owner, until the lift and then for the click that follows. */
interface ChoicePress<T extends string> {
  /** The primary pointer that pressed. The events of any other pointer change nothing. */
  readonly pointer: number
  /** The choice where the press began: the press chooses this one, whatever lies under the lift. */
  readonly choice: T
  /** That choice's element: a lift inside its box is on the choice. */
  readonly element: HTMLElement
  /** Where the press began. */
  readonly x: number
  readonly y: number
  /** When the pointer was lifted, on `performance.now()`'s clock; null until then. */
  liftedAt: number | null
}

/**
 * A set of mutually exclusive choices: the session views of the phone, the desktop's view switch and the
 * tabs of the Plugins page.
 *
 * A press begins on a choice with the primary pointer's main button and is one record with its owner:
 * the pointer and the choice where it began (the choice takes the pointer's capture). The events of
 * another pointer change nothing, and a cancel of that pointer (the platform took the gesture for a
 * scroll) or the loss of its capture ends the press, which chooses nothing then. The lift of that
 * pointer chooses the choice where the press began, never the one under the lift, where the lift is
 * within the slop of the press's point or inside that choice's own box: a row that moves between the
 * press and its lift (the keyboard going down, a scroll that rests) sends the lift and its click to
 * whatever is under the finger, and a mouse that moved and is released on its choice chooses it as a
 * click always did. The click that belongs to the press chooses nothing more, on whichever choice of
 * the row the engine sends it to, but only within `CLICK_WITHIN` of the lift: after that a click is its
 * own act. A click with `detail` 0 (the keyboard's Enter or Space, an assistive tool) always chooses.
 *
 * A record that has no lift ends at the next primary press anywhere in the page and at a lift of its
 * pointer that no tab hears (the capture failed and the lift fell off the row), so that a later release
 * of the same pointer number inside a tab is not taken for the press's lift. The first click anywhere
 * in the page after a lift ends the record too: where it lands on a tab it is the press's own click,
 * and where the engine sent it elsewhere it ends the record and nothing else, so that a click on a tab
 * after it is an act of its own. The bound of `CLICK_WITHIN` stays for a click that comes late: it is
 * an act of its own, and the record of a lift whose click never comes ends at the next click anywhere.
 * The document hears all of this only while a record stands.
 */
export function Segmented<T extends string>({
  value,
  options,
  label,
  onChange
}: {
  readonly value: T
  readonly options: readonly { readonly value: T; readonly label: string }[]
  readonly label: string
  readonly onChange: (next: T) => void
}): ReactNode {
  const press = useRef<ChoicePress<T> | null>(null)
  // The click that the document took as the press's own: the tab that it reaches chooses nothing more.
  const owed = useRef<Event | null>(null)
  // Takes the document's listener off: set only while a record stands.
  const unwatch = useRef<(() => void) | null>(null)
  const endRecord = (): void => {
    press.current = null
    owed.current = null
    unwatch.current?.()
    unwatch.current = null
  }
  useEffect(() => {
    const standing = unwatch
    return () => {
      standing.current?.()
      standing.current = null
    }
  }, [])
  // The one listener of the document, taken on with a record and off with it. It hears what no tab
  // does. The next primary press anywhere ends a record that has no lift (it runs in the capture
  // phase, before the tab that is pressed makes the new record), and so does a lift of the record's
  // pointer that no tab heard (it runs after the tabs had their turn, and finds the record still
  // without a lift). The first click anywhere after a lift ends the record, in the capture phase and
  // before the tab that it reaches: where that click is the press's own (a pointer's, soon enough) the
  // tab chooses nothing more, and where the engine sent it elsewhere nothing else happens.
  const watch = (): void => {
    const heard = (event: MouseEvent): void => {
      const held = press.current
      if (held === null) return
      if (event.type === 'click') {
        if (held.liftedAt === null) return
        endRecord()
        if (event.detail > 0 && performance.now() - held.liftedAt <= CLICK_WITHIN) owed.current = event
        return
      }
      if (held.liftedAt !== null) return
      const pointer = event as PointerEvent
      if (event.type === 'pointerdown' ? pointer.isPrimary : pointer.pointerId === held.pointer) endRecord()
    }
    document.addEventListener('pointerdown', heard, true)
    document.addEventListener('pointerup', heard)
    document.addEventListener('click', heard, true)
    unwatch.current = () => {
      document.removeEventListener('pointerdown', heard, true)
      document.removeEventListener('pointerup', heard)
      document.removeEventListener('click', heard, true)
    }
  }
  // A cancel of the pointer that pressed, or the loss of its capture, before its lift. After the lift the
  // record stays for the click that follows: the capture is let go of then, and that is no loss.
  const endPress = (pointer: number): void => {
    const held = press.current
    if (held !== null && held.liftedAt === null && held.pointer === pointer) endRecord()
  }
  return (
    <div className="segmented" role="tablist" aria-label={label}>
      {options.map((option, index) => (
        <button
          key={option.value}
          type="button"
          role="tab"
          aria-selected={option.value === value}
          tabIndex={option.value === value ? 0 : -1}
          onPointerDown={(event) => {
            if (!event.isPrimary) return
            // A press of the primary pointer ends the one before it, and the click that one was owed.
            endRecord()
            if (event.button !== 0) return
            press.current = {
              pointer: event.pointerId,
              choice: option.value,
              element: event.currentTarget,
              x: event.clientX,
              y: event.clientY,
              liftedAt: null
            }
            watch()
            try {
              event.currentTarget.setPointerCapture(event.pointerId)
            } catch {
              // A pointer that the engine no longer holds: the lift is heard where it lands, and still
              // chooses the choice where the press began.
            }
          }}
          onPointerUp={(event) => {
            const held = press.current
            if (held === null || held.liftedAt !== null || held.pointer !== event.pointerId) return
            held.liftedAt = performance.now()
            const box = held.element.getBoundingClientRect()
            const inside =
              event.clientX >= box.left &&
              event.clientX <= box.right &&
              event.clientY >= box.top &&
              event.clientY <= box.bottom
            if (!inside && Math.hypot(event.clientX - held.x, event.clientY - held.y) > SLOP) return
            onChange(held.choice)
          }}
          onPointerCancel={(event) => {
            endPress(event.pointerId)
          }}
          onLostPointerCapture={(event) => {
            endPress(event.pointerId)
          }}
          onKeyDown={(event) => {
            const wrapped = (position: number) =>
              (position + options.length) % options.length
            const target =
              event.key === 'ArrowRight' || event.key === 'ArrowDown'
                ? wrapped(index + 1)
                : event.key === 'ArrowLeft' || event.key === 'ArrowUp'
                  ? wrapped(index - 1)
                  : event.key === 'Home'
                    ? 0
                    : event.key === 'End'
                      ? options.length - 1
                      : -1
            if (target < 0) return
            event.preventDefault()
            const next = options[target]
            if (!next) return
            onChange(next.value)
            // Focus follows the selection, or a second arrow press would start from the tab that
            // is no longer selected and the control could not be traversed.
            const list = event.currentTarget.parentElement
            const buttons = list?.querySelectorAll<HTMLButtonElement>('[role="tab"]')
            buttons?.[target]?.focus()
          }}
          onClick={(event) => {
            // The document ended the record at the first click after a lift, and took that click as the
            // press's own where it comes soon enough and is a pointer's (a click of the keyboard or of an
            // assistive tool has no detail). That click chooses nothing more; every other click does.
            if (owed.current !== event.nativeEvent) onChange(option.value)
          }}
        >
          {option.label}
        </button>
      ))}
    </div>
  )
}

/**
 * A banner that says what is happening, without claiming more than it knows.
 *
 * Its words are said to a screen reader through the region of the nearest scope
 * (`AnnouncementScope`), and not through one of its own: a region that arrives with its words says
 * nothing.
 */
export function Banner({
  tone,
  title,
  detail,
  action
}: {
  readonly tone: 'warning' | 'accent' | 'danger'
  readonly title: string
  readonly detail: string
  readonly action?: ReactNode
}): ReactNode {
  useAnnounced(`${title}${/[.!?]$/.test(title) ? '' : '.'} ${detail}`)
  return (
    <div className={`banner ${tone}`}>
      <div className="spacer">
        {/* The space is the line's own: where the title stands in a block of its own it is not drawn. */}
        <strong>{title}</strong> {detail}
      </div>
      {action}
    </div>
  )
}

/* ---- The toast ------------------------------------------------------------------------------- */

/** The one thing a passing message offers to do. */
export interface ToastAction {
  /** The name of its button. */
  readonly label: string
  readonly act: () => void
}

/** One passing message, and what it offers to do, if anything. */
export interface ToastMessage {
  readonly id: number
  readonly held?: { readonly result: string; readonly file: string }
  readonly text: string
  /**
   * What a screen reader is told in place of `text`, for a message whose written words hold what
   * is better said another way, such as an address said as words.
   */
  readonly spoken?: string
  readonly tone: 'success' | 'danger' | 'pending' | 'neutral'
  readonly action?: ToastAction
  /**
   * What the message is about. A message on the topic of the one showing takes its place in place,
   * keeping its identity, so the toast stays put and whatever has focus in it keeps focus.
   */
  readonly topic?: string
  /**
   * Which time the words are said, for a message updated in place: a new count says them to a
   * screen reader anew, even when they read the same.
   */
  readonly said?: number
}

/**
 * Shows the newest message, and takes it away.
 *
 * With `leaves` it is the phone shell's message: one card that stands while there is a message, whose
 * words a newer message replaces where they are (the entrance does not play again), and that goes by
 * a motion of its own, on the page and taking pointer input until it is gone. Inside a sheet, and
 * everywhere else, the message is taken away at once, as it always was.
 */
export function Toast({
  message,
  onDismiss,
  leaves = false
}: {
  readonly message: ToastMessage | null
  readonly onDismiss: () => void
  readonly leaves?: boolean
}): ReactNode {
  const dock = useToastDock()
  // What was drawn last, which is what leaves while `message` is null.
  const [shown, setShown] = useState<ToastMessage | null>(message)
  if (leaves && message !== null && shown !== message) setShown(message)
  if (!leaves || dock !== null) {
    // A message that goes while a sheet holds it goes at once, and nothing is left to leave later.
    if (message === null && shown !== null) setShown(null)
    if (!message) return null
    // The shell's card keeps its identity while a sheet holds the message, so the time the message
    // had when the sheet opened over it goes on, and it is not told again.
    return <HeldToast key={leaves ? 'standing' : message.id} message={message} onDismiss={onDismiss} leaves={leaves} />
  }
  const drawn = message ?? shown
  if (drawn === null) return null
  return (
    <HeldToast
      key="standing"
      message={drawn}
      onDismiss={onDismiss}
      leaves
      leaving={message === null}
      onGone={() => {
        setShown(null)
      }}
    />
  )
}

/** What a keyboard can stop at, before the rule for a group of radios. */
const STOPS =
  'button:not([disabled]), [href], input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])'

/**
 * The controls Tab moves between inside `surface`, in document order, leaving out any that are hidden.
 * A group of radios is one of
 * them, at the checked radio or at the first where none is checked: the others are reached by the
 * arrow keys, so treating each as a stop would put the trap's edge where Tab never lands and let Tab
 * out of the sheet.
 */
function stopsOf(surface: HTMLElement): HTMLElement[] {
  // A control that is hidden, or inside what is, is not one Tab stops at, so it is not an edge of
  // the trap either.
  const all = Array.from(surface.querySelectorAll<HTMLElement>(STOPS)).filter(
    (element) => element.closest('[hidden], [inert]') === null
  )
  const radios = all.filter(
    (element): element is HTMLInputElement =>
      element instanceof HTMLInputElement && element.type === 'radio' && element.name !== ''
  )
  return all.filter((element) => {
    if (!(element instanceof HTMLInputElement) || element.type !== 'radio' || element.name === '') return true
    const group = radios.filter((radio) => radio.name === element.name && radio.form === element.form)
    return (group.find((radio) => radio.checked) ?? group[0]) === element
  })
}

/**
 * Gives the focus to the first of `choices` that takes it. A control that is disabled, inert or
 * hidden refuses a call to `focus()` and leaves the focus on the page's body, where a keyboard would
 * start again from behind the surface, so each choice is tried until one has it.
 */
function focusFirst(choices: readonly (HTMLElement | null)[]): void {
  for (const choice of choices) {
    if (choice === null || !choice.isConnected) continue
    choice.focus()
    if (document.activeElement === choice) return
  }
}

/**
 * One message, the time it has left and what holds it.
 *
 * It stays while the pointer rests on it or focus is inside it, so its action can always be reached
 * before it goes, and it goes its time after both have left (`toastDwell`). Both live here and not
 * in the card, which is drawn in the place the newest open surface offers and is drawn anew where
 * that changes: a message that is moved onto a surface that opens over it, or back as the surface
 * goes, goes at the time it was going to, and it is not told again. The pointer and the focus that
 * were on the card are gone with it: a card in another place is not held until a pointer or a focus
 * is on that one, and the place it left is not held by what was on it before.
 */
function HeldToast({
  message,
  onDismiss,
  leaves = false,
  leaving = false,
  onGone
}: {
  readonly message: ToastMessage
  readonly onDismiss: () => void
  /** The phone shell's form: one card that a newer message replaces in place and that leaves by a motion. */
  readonly leaves?: boolean
  /** The message is gone and its card is on its way out: nothing in it is pressed, and nothing counts its time. */
  readonly leaving?: boolean
  /** Asked for when the motion out has run its time: the card is taken away then. */
  readonly onGone?: () => void
}): ReactNode {
  const dock = useToastDock()
  const [holds, setHolds] = useState({ place: dock, pointer: false, focused: false })
  if (holds.place !== dock) setHolds({ place: dock, pointer: false, focused: false })
  // The words are said in the region of the newest open surface when they are said, or of the
  // page where none is open. They are said again only when they are new or the message says them
  // anew, and then where the message is then; a move between the page and a dialog says nothing.
  const page = useAnnouncer()
  useAnnouncedIn(
    useCallback(() => currentToastDock()?.announcer ?? page, [page]),
    message.spoken ?? message.text,
    // One card carries every message in the shell's form, so a new message with the same words is a
    // new occasion of its own, as a card of its own would have been.
    leaves ? message.id * 1000 + (message.said ?? 0) : (message.said ?? 0)
  )
  const held = holds.pointer || holds.focused
  const hasAction = message.action !== undefined
  // The time is not started again by a new `onDismiss`, which the application makes of every change
  // to what it holds: only the message, and what holds it, decide when it goes.
  const dismiss = useRef(onDismiss)
  useEffect(() => {
    dismiss.current = onDismiss
  })
  useEffect(() => {
    if (held || leaving) return
    const handle = setTimeout(() => {
      dismiss.current()
    }, toastDwell(message.text, hasAction))
    return () => {
      clearTimeout(handle)
    }
  }, [held, leaving, message, hasAction])

  // Where the focus was before it came into the card, for the card to give it back when it goes: a
  // card that goes while it has the focus would leave it on nothing, and a keyboard in a surface that
  // holds the focus would start again from the page behind it. Only a card that has the focus gives
  // it back, to where it came from if that is still in the card's own dialog, or else to the control
  // that closes the dialog, which commits nothing; a press that took no focus, as one in WebKit, moves
  // nothing.
  const cameFrom = useRef<HTMLElement | null>(null)
  useEffect(() => {
    cameFrom.current = null
  }, [dock])
  const leave = (act: (() => void) | undefined, hadFocus: boolean) => {
    const back = cameFrom.current
    act?.()
    onDismiss()
    // The message's own action says where the focus goes, if it says.
    if (act !== undefined || !hadFocus) return
    const dialog = dock?.element.closest<HTMLElement>('[role="dialog"]') ?? null
    const owned = back !== null && (dialog === null || dialog.contains(back)) ? back : null
    // Where it came from if that is in the card's own dialog; else the control that closes the dialog.
    focusFirst([owned, dialog?.querySelector<HTMLElement>('[data-sheet-close]') ?? null])
  }
  const card = (
    <ToastCard
      message={message}
      onLeave={leave}
      shell={leaves && dock === null}
      leaving={leaving}
      onGone={onGone}
      onPointer={(on) => {
        setHolds((now) => ({ ...now, pointer: on }))
      }}
      onFocus={(on, from) => {
        if (on) cameFrom.current = from instanceof HTMLElement ? from : null
        setHolds((now) => ({ ...now, focused: on }))
      }}
    />
  )
  return dock === null ? card : createPortal(card, dock.element)
}

/** How long the transitions of `style` take, delay included, in milliseconds: the longest of them. */
function transitionTime(style: CSSStyleDeclaration): number {
  const longest = (list: string): number =>
    Math.max(
      0,
      ...list.split(',').map((each) => {
        const value = Number.parseFloat(each)
        if (Number.isNaN(value)) return 0
        return each.trim().endsWith('ms') ? value : value * 1000
      })
    )
  return longest(style.transitionDuration) + longest(style.transitionDelay)
}

/** What a message looks like, and what its controls do. */
function ToastCard({
  message,
  onLeave,
  shell,
  leaving,
  onGone,
  onPointer,
  onFocus
}: {
  readonly message: ToastMessage
  /** Takes the message away, after `act` where the message's own action was pressed. */
  readonly onLeave: (act: (() => void) | undefined, hadFocus: boolean) => void
  /** The card is the phone shell's: it says how much room it takes, so that the page above it ends where it starts. */
  readonly shell: boolean
  /** The message is gone: the card is on its way out, and commits nothing while it is. */
  readonly leaving: boolean
  readonly onGone: (() => void) | undefined
  readonly onPointer: (on: boolean) => void
  /** Whether focus is in the card now, and where it came from when it came in. */
  readonly onFocus: (on: boolean, from: EventTarget | null) => void
}): ReactNode {
  // Words too many for their box are read by scrolling it, which the keyboard can do: the box takes
  // focus then, and focus in the message holds it.
  const words = useRef<HTMLSpanElement | null>(null)
  const [overflowing, setOverflowing] = useState(false)
  useLayoutEffect(() => {
    const element = words.current
    if (element === null) return
    const measure = () => {
      setOverflowing(element.scrollHeight > element.clientHeight + 1)
    }
    measure()
    if (typeof ResizeObserver === 'undefined') return
    const watching = new ResizeObserver(measure)
    watching.observe(element)
    return () => {
      watching.disconnect()
    }
  }, [message.text])

  const card = useRef<HTMLDivElement | null>(null)
  const { action } = message
  const leave = (act?: () => void) => {
    const element = card.current
    const frame = element?.offsetParent
    if (act && element && frame instanceof HTMLElement && frame.querySelector('.m-sessionbar')) {
      const box = element.getBoundingClientRect()
      element.setAttribute('data-exit', '')
      element.style.setProperty('--notice-exit', `${String(box.top - frame.getBoundingClientRect().top)}px`)
    }
    onLeave(act, element?.contains(document.activeElement) ?? false)
  }

  // The room the card takes, published on the document for a list above it to end where it starts
  // (the bars do the same with their own heights). The room goes as the card starts to leave, and the
  // list's end goes with it by the card's own motion: a list that rests at its end glides down and
  // does not jump when the card is taken away.
  useLayoutEffect(() => {
    const element = card.current
    if (!shell || element === null) return
    const root = document.documentElement
    if (leaving) {
      root.style.setProperty('--toast-room', '0px')
      return () => {
        root.style.removeProperty('--toast-room')
      }
    }
    const measure = () => {
      root.style.setProperty('--toast-room', `${String(element.offsetHeight)}px`)
    }
    measure()
    const observer = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(measure)
    observer?.observe(element, { box: 'border-box' })
    return () => {
      observer?.disconnect()
      root.style.removeProperty('--toast-room')
    }
  }, [shell, leaving])

  // How far the session's composer reaches up from the foot of the shell, published for the card to
  // rest above it: the session fills its place and keeps its layout, so the message is drawn over the
  // last lines of the conversation or the terminal and never over the composer. Nothing is published
  // where no composer is drawn, and the card then rests above the tab bar. The composer is found by
  // its place in the session, and watched with the shell and the place it stands in, since a keyboard
  // or the bars change where it lies without changing its size. A place that scrolls (a session taller
  // than the room above a keyboard) carries the composer with it and changes no size, so a scroll of the
  // place is watched too: it comes once for each frame in which the place moved, and nothing is written
  // for a frame in which the composer's reach is what it was.
  useLayoutEffect(() => {
    const element = card.current
    const frame = element?.offsetParent
    if (!shell || element === null || !(frame instanceof HTMLElement)) return
    const root = document.documentElement
    const place = frame.querySelector<HTMLElement>('.m-main')
    let composer: HTMLElement | null = null
    let published: string | null = null
    const publish = (room: string | null) => {
      if (room === published) return
      published = room
      if (room === null) root.style.removeProperty('--toast-composer-room')
      else root.style.setProperty('--toast-composer-room', room)
    }
    const measure = () => {
      if (composer === null || composer.getClientRects().length === 0) {
        publish(null)
        return
      }
      const reach = frame.getBoundingClientRect().bottom - composer.getBoundingClientRect().top
      publish(`${String(Math.max(0, Math.ceil(reach)))}px`)
    }
    const sizes = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(measure)
    let composerSize: ResizeObserver | null = null
    const find = () => {
      const found = frame.querySelector<HTMLElement>('.m-session > .m-composer')
      if (found !== composer) {
        composerSize?.disconnect()
        composer = found
        composerSize = found !== null && typeof ResizeObserver !== 'undefined' ? new ResizeObserver(measure) : null
        if (found !== null) composerSize?.observe(found, { box: 'border-box' })
      }
      measure()
    }
    find()
    sizes?.observe(frame)
    if (place !== null) sizes?.observe(place)
    const arrivals = place === null ? null : new MutationObserver(find)
    if (place !== null) arrivals?.observe(place, { childList: true })
    place?.addEventListener('scroll', measure, { passive: true })
    return () => {
      sizes?.disconnect()
      composerSize?.disconnect()
      arrivals?.disconnect()
      place?.removeEventListener('scroll', measure)
      root.style.removeProperty('--toast-composer-room')
    }
  }, [shell])

  // Only the final placement changes motion. Probing the one-line form must not
  // cancel the entrance of a notice that has room to travel.
  useLayoutEffect(() => {
    const element = card.current
    const frame = element?.offsetParent
    if (!shell || element === null || !(frame instanceof HTMLElement)) return
    const measure = () => {
      const bar = frame.querySelector('.m-topbar')
      const title = bar?.querySelector('.m-sessionbar-title')
      const session = frame.querySelector('.m-main > .m-session')
      // Review can replace the entire session. Never send its fading card across the new screen.
      if (element.hasAttribute('data-leaving') && !title && element.hasAttribute('data-exit')) return
      const probe = document.createElement('span')
      probe.style.cssText = 'position:absolute;visibility:hidden;pointer-events:none;inline-size:var(--gap-2);block-size:max(var(--keyboard),var(--safe-bottom))'
      element.append(probe)
      const { width: gap, height: inset } = probe.getBoundingClientRect()
      probe.remove()
      const frameBox = frame.getBoundingClientRect()
      const origin = frameBox.top + frame.clientTop
      const start = bar?.getBoundingClientRect().bottom ?? origin
      element.removeAttribute('data-compact')
      element.style.removeProperty('--notice-floor')
      element.style.removeProperty('--notice-space')
      element.setAttribute('data-held', '')
      const down = start - origin + gap - element.offsetTop + 0.5
      if (down <= 0) {
        element.removeAttribute('data-held')
        element.style.removeProperty('--toast-down')
      } else {
        element.style.setProperty('--toast-down', `${String(down)}px`)
      }
      if (!title || !session) {
        element.removeAttribute('data-still')
        return
      }
      const cardBox = element.getBoundingClientRect()
      const free = noticeRoom(session, cardBox, start, frameBox.bottom - inset)
      const foot = frameBox.bottom - parseFloat(getComputedStyle(element).bottom) + Math.max(0, down)
      const travel = down > 0 ? 0 : gap
      if (free.some((band) => foot - cardBox.height >= band.top && foot + travel <= band.bottom)) {
        element.toggleAttribute('data-still', down > 0)
        return
      }

      if (down <= 0) {
        const anchored = message.action === undefined && session.querySelector('.m-composer .m-attachments') !== null
        const room = fullNoticeRoom(free, foot, gap, anchored)
        if (room !== null) {
          const floor = room.bottom
          const space = floor - room.top
          element.style.setProperty('--notice-floor', `${String(frameBox.bottom - floor)}px`)
          element.style.setProperty('--notice-space', `${String(space)}px`)
          if (element.getBoundingClientRect().height <= space) {
            element.removeAttribute('data-still')
            return
          }
          element.style.removeProperty('--notice-floor')
          element.style.removeProperty('--notice-space')
        }
      }

      const target = element.querySelector<HTMLElement>('.toast-controls .icon-btn')?.offsetHeight
      if (!target) return
      element.setAttribute('data-still', '')
      element.setAttribute('data-held', '')
      const band = free.find(({ top, bottom }) => bottom - top >= target)
      if (band !== undefined) {
        const top = band.top - origin + Math.min(gap, (band.bottom - band.top - target) / 2)
        element.style.setProperty('--notice-top', `${String(top)}px`)
        element.setAttribute('data-compact', 'row')
      } else {
        const box = title.getBoundingClientRect()
        const top = box.top - origin + (box.height - target) / 2
        element.style.setProperty('--notice-top', `${String(top)}px`)
        element.style.setProperty('--notice-left', `${String(box.left - frameBox.left - frame.clientLeft)}px`)
        element.style.setProperty('--notice-width', `${String(box.width)}px`)
        element.setAttribute('data-compact', 'title')
      }
    }
    const sizes = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(measure)
    const observed = new Set<Element>()
    const bind = () => {
      const nodes = new Set<Element>([frame, element, ...frame.querySelectorAll('.m-topbar, .m-sessionbar-title, .m-main')])
      const session = frame.querySelector('.m-main > .m-session')
      if (session !== null) {
        for (const node of session.querySelectorAll(`${sessionTargets}, .ms-body, .m-pane, .ms-above, .ms-tray, .m-composer`)) {
          nodes.add(node)
        }
      }
      for (const node of observed) {
        if (nodes.has(node)) continue
        sizes?.unobserve(node)
        observed.delete(node)
      }
      for (const node of nodes) {
        if (observed.has(node)) continue
        sizes?.observe(node, { box: 'border-box' })
        observed.add(node)
      }
      measure()
    }
    element.removeAttribute('data-exit')
    bind()
    const changes = new MutationObserver((records) => {
      if (records.some(({ target, attributeName }) => attributeName !== 'style' && !element.contains(target))) bind()
      else if (records.some(({ target }) => target instanceof Element && target.matches('.ms-tray, .m-session, .ms-field textarea'))) measure()
    })
    changes.observe(frame, {
      childList: true, subtree: true, attributes: true,
      attributeFilter: [
        'class', 'hidden', 'inert', 'style', 'tabindex', 'data-pane', 'data-keyboard', 'data-composer', 'data-count'
      ]
    })
    const published = new MutationObserver(measure)
    published.observe(document.documentElement, { attributes: true, attributeFilter: ['style'] })
    const scroll = (event: Event) => {
      if (event.target instanceof Element && event.target.closest('.m-main') && frame.querySelector('.m-sessionbar')) measure()
    }
    frame.addEventListener('scroll', scroll, true)
    frame.addEventListener('readerplacechange', measure)
    window.addEventListener('resize', measure)
    const moved = (event: Event) => {
      if (event.target instanceof Element && event.target.matches('.ms-tray')) measure()
    }
    frame.addEventListener('animationend', moved)
    frame.addEventListener('transitionend', moved)
    return () => {
      sizes?.disconnect()
      changes.disconnect()
      frame.removeEventListener('animationend', moved)
      frame.removeEventListener('transitionend', moved)
      published.disconnect()
      frame.removeEventListener('scroll', scroll, true)
      frame.removeEventListener('readerplacechange', measure)
      window.removeEventListener('resize', measure)
    }
  }, [shell, message])

  // A card on its way out is taken away when its fade has ended: it stays in the page, taking pointer
  // input, for as long as any part of it is drawn, and no longer. Where no end comes (a motion that
  // takes no time, or one that is cut short), the card goes when the time its transition takes has run
  // and a little more.
  const gone = useRef(onGone)
  useEffect(() => {
    gone.current = onGone
  })
  useEffect(() => {
    const element = card.current
    if (!leaving || element === null) return
    const handle = setTimeout(() => {
      gone.current?.()
    }, transitionTime(getComputedStyle(element)) + 50)
    return () => {
      clearTimeout(handle)
    }
  }, [leaving])
  return (
    <div
      ref={card}
      className="toast"
      data-leaving={leaving ? 'true' : undefined}
      aria-hidden={leaving ? true : undefined}
      onMouseDown={(event) => {
        // A pointer dismissal leaves the keyboard, selection and composition with the draft.
        if (shell && document.activeElement?.matches('.m-composer textarea')) event.preventDefault()
      }}
      data-with-action={action === undefined ? undefined : ''}
      onTransitionEnd={(event) => {
        // The fade is what is drawn to the last: the card is gone when it has ended.
        if (leaving && event.target === event.currentTarget && event.propertyName === 'opacity') gone.current?.()
      }}
      onPointerEnter={() => {
        onPointer(true)
      }}
      onPointerLeave={() => {
        onPointer(false)
      }}
      onFocus={(event) => {
        if (!event.currentTarget.contains(event.relatedTarget)) onFocus(true, event.relatedTarget)
      }}
      onBlur={(event) => {
        if (!event.currentTarget.contains(event.relatedTarget)) onFocus(false, null)
      }}
    >
      <div className="toast-main">
        <span
          className={
            message.tone === 'danger'
              ? 'danger-text'
              : message.tone === 'pending' || message.tone === 'neutral'
                ? 'faint'
                : 'success-text'
          }
          aria-hidden="true"
        >
          {message.tone === 'danger'
            ? '!'
            : message.tone === 'pending'
              ? '…'
              : message.tone === 'neutral'
                ? 'i'
                : '✓'}
        </span>
        <span
          className="toast-text"
          ref={words}
          // A card on its way out is no stop for the keyboard: it is hidden from readers, and a stop
          // inside it would let the focus rest on what is going. (It is not `inert`: an inert card lets a
          // press through to what lies under it, and a card that leaves takes presses until it is gone.)
          tabIndex={overflowing && !leaving ? 0 : undefined}
          role={overflowing ? 'region' : undefined}
          aria-label={overflowing ? 'Message' : undefined}
        >
          {message.held && shell ? (
            <>
              <span className="toast-detail">{message.text}</span>
              <span className="toast-file" aria-hidden="true">
                <span className="toast-result">{message.held.result}</span>
                <bdi>{message.held.file}</bdi>
              </span>
            </>
          ) : message.spoken === undefined ? (
            message.text
          ) : (
            <>
              {/* The words said in place of the written ones, as the spoken form of an address is. */}
              <span className="visually-hidden spoken-form">{message.spoken}</span>
              <span aria-hidden="true">{message.text}</span>
            </>
          )}
        </span>
      </div>
      <div className="toast-controls">
        {action === undefined ? null : (
          <CommitButton
            disabled={leaving}
            guard={{ begin: () => message, end: (_, began) => began === message }}
            onCommit={() => {
              leave(action.act)
            }}
          >
            {action.label}
            {shell && action.label === 'Review' ? <span className="toast-reason"> request</span> : null}
          </CommitButton>
        )}
        <IconButton
          label="Dismiss"
          disabled={leaving}
          onClick={() => {
            leave()
          }}
        >
          <CloseGlyph />
        </IconButton>
      </div>
    </div>
  )
}

/* ---- The sheet ------------------------------------------------------------------------------- */

/** How long the reduced-motion cross-fade lasts. */
const REDUCED_MOTION_FADE_MS = 120

/**
 * Where a sheet's own motion has got to, published as `data-presentation`.
 *
 * `arriving` while the surface is coming in or on its way back to where it sits, `here` once it has
 * come to rest over the screen, and `leaving` from the moment it is dismissed until it is taken
 * away. This is what the surface is doing, not what was asked of it: `data-open` says whether it
 * has been dismissed, and the two differ for as long as the motion lasts. A drag takes the surface
 * off its rest, so it reads `arriving` again from the moment a finger lands on it until it has
 * settled back.
 *
 * It is here because the surface arrives and leaves over a number of animation frames, and how
 * long a frame lasts is the machine's answer rather than this application's. Anything that has to
 * know whether the surface has settled — a screen reader announcement, a measurement, a browser
 * test taking a picture of what a person sees — would otherwise have to read the transform back
 * and guess.
 */
export type SheetPresentation = 'arriving' | 'here' | 'leaving'

/**
 * The close of each sheet that is open, so that the application can ask them all to go.
 *
 * This list and the phone's stack of open surfaces (`back-stack.tsx`) both stand, for two different
 * jobs: the application-wide close of `closeSheets` closes every open sheet at once, and the Back
 * closes one surface, the one on top. The Back never goes through this list, and this list is not a
 * second way to take a Back.
 */
const openSheets = new Set<() => void>()

/**
 * Asks every open sheet to close, as the control that closes it does. A request that takes the
 * person to another screen uses it, so that what it shows is not behind a sheet.
 */
export function closeSheets(): void {
  for (const close of Array.from(openSheets)) close()
}

/**
 * Lets a surface that is not a sheet go with the sheets: `closeSheets` asks it to close for as long
 * as it is registered. Returns the way to take it back.
 */
export function closeWithSheets(close: () => void): () => void {
  openSheets.add(close)
  return () => {
    openSheets.delete(close)
  }
}

/** What a surface that opens over the screen asks of `useModalSurface` beyond the keyboard. */
export interface ModalSurfaceOptions {
  /** The control that takes the focus as the surface comes, in place of its first one. */
  readonly firstStop?: () => HTMLElement | null
  /**
   * Where the focus goes as the surface goes when the element that had it as the surface came cannot
   * hold the focus now (a control that the window's new form took away, or one that it hid): a surface
   * that went to the page's body would leave the person nowhere.
   */
  readonly whenGone?: () => HTMLElement | null
  /**
   * The control the focus goes to as the surface goes, in place of the one that had it as the
   * surface came: a press does not give a button the focus in every engine, so that one can be the
   * page's body. It is read as the surface goes, so what closes the surface can say where.
   */
  readonly returnTo?: RefObject<HTMLElement | null>
  /**
   * The scroller that holds the control named by `returnTo`. Where it is given, the focus goes back with
   * no scroll at all, and only to a control that can be seen in that scroller's box: a control that is
   * kept but lies out of the box, or has gone, sends the focus to `whenGone` instead, so that closing
   * the surface never moves what the person was reading.
   */
  readonly returnWithin?: RefObject<HTMLElement | null>
  /**
   * The parts of the page behind the surface that take no focus, no press and no reader while it is
   * open: the parts named, or `'page'` for all of it. All of it is everything outside the branch the
   * surface is in: what the surface's own parent holds (the surface and what belongs to it, as its
   * scrim) stays, and so does the page's announcement region, since what is said to it is still said.
   * Which parts those are is found as the surface opens, and each goes back to how it was found.
   */
  readonly inactive?: readonly RefObject<HTMLElement | null>[] | 'page'
  /**
   * Holds the page behind still: a wheel or a touch that is not on the surface moves nothing, and one
   * on it moves what it holds, as far as that goes. A key that scrolls (Space, Page Up, Page Down,
   * Home, End, the up and down arrows) does the same, unless the part that has the focus reads it
   * for itself. Both options last for as long as they are given, which can be shorter than the
   * surface is mounted.
   */
  readonly still?: boolean
}

/** The surfaces that hold a wheel or a touch now, oldest first: only the newest of them holds. */
const stillSurfaces: HTMLElement[] = []

/**
 * A part of the page that surfaces hold inert, with what the page itself made it. Each held part
 * has one of these however many surfaces hold it: what the page made the part is kept apart from
 * what the surfaces do to it, so that a surface that comes while another holds the part does not
 * take the other's hold for the page's own value, and the part goes back to the page's value as the
 * last surface lets go, whichever of them that is.
 */
interface HeldPart {
  /** What the page itself last made the part: the value it goes back to as the last hold ends. */
  page: boolean
  /** How many surfaces hold the part now. */
  holds: number
  /** Tells of a change to the part's `inert` that the page made while it is held. */
  readonly watch: MutationObserver
}

const heldParts = new Map<HTMLElement, HeldPart>()

/**
 * Reads what the page made the part, when the records say that it wrote the part since the last
 * look, and keeps the part inert when `again` says so. The only writes to the part that the records
 * can hold are the page's: the surface's own are taken from the observer as they are made.
 */
function followPage(part: HTMLElement, held: HeldPart, records: readonly MutationRecord[], again: boolean): void {
  if (records.length === 0) return
  held.page = part.inert
  if (again && !part.inert) {
    part.inert = true
    // That write is the surface's own.
    held.watch.takeRecords()
  }
}

/** Holds a part inert for one more surface. The part is written only when it is not already inert. */
function holdPart(part: HTMLElement): void {
  const held = heldParts.get(part)
  if (held !== undefined) {
    held.holds += 1
    return
  }
  const fresh: HeldPart = {
    page: part.inert,
    holds: 1,
    watch: new MutationObserver((records) => {
      followPage(part, fresh, records, true)
    })
  }
  if (!part.inert) part.inert = true
  fresh.watch.observe(part, { attributes: true, attributeFilter: ['inert'] })
  heldParts.set(part, fresh)
}

/**
 * Lets one surface's hold on a part go. The part stays inert while another surface holds it, and
 * goes back to what the page last made it as the last one lets go, written only when that differs.
 */
function releasePart(part: HTMLElement): void {
  const held = heldParts.get(part)
  if (held === undefined) return
  held.holds -= 1
  if (held.holds > 0) return
  // A change that the page made in the same render that ends the hold has not been told yet.
  followPage(part, held, held.watch.takeRecords(), false)
  held.watch.disconnect()
  heldParts.delete(part)
  if (part.inert !== held.page) part.inert = held.page
}

/**
 * Every part of the page outside the branch `surface` is in: each other child of each of the
 * surface's ancestors, below the document's body. The surface's own parent is the branch's
 * first part, so what it holds besides the surface stays as it is. The page's announcement region
 * is not one of them.
 */
function pageBehind(surface: HTMLElement): HTMLElement[] {
  const behind: HTMLElement[] = []
  for (let branch = surface.parentElement; branch !== null && branch !== document.body; branch = branch.parentElement) {
    for (const part of Array.from(branch.parentElement?.children ?? [])) {
      if (part === branch || !(part instanceof HTMLElement) || part.hasAttribute('data-announcements')) continue
      behind.push(part)
    }
  }
  return behind
}

/**
 * Whether a wheel turned by (`dx`, `dy`) over `target` moves something inside `surface`: the
 * nearest part between the two that scrolls that way and has room left in that direction.
 */
function movesWithin(surface: HTMLElement, target: Node, dx: number, dy: number): boolean {
  const across = Math.abs(dx) > Math.abs(dy)
  const delta = across ? dx : dy
  if (delta === 0) return false
  let part: Element | null = target instanceof Element ? target : target.parentElement
  for (; part !== null; part = part === surface ? null : part.parentElement) {
    const style = getComputedStyle(part)
    const overflow = across ? style.overflowX : style.overflowY
    if (overflow !== 'auto' && overflow !== 'scroll') continue
    const at = across ? part.scrollLeft : part.scrollTop
    const room = across ? part.scrollWidth - part.clientWidth : part.scrollHeight - part.clientHeight
    if (delta < 0 ? at > 0 : at < room - 1) return true
  }
  return false
}

/**
 * Which way a key scrolls a page: towards its end (1), towards its start (-1), or not at all (0).
 * Space, Page Up, Page Down, Home, End and the up and down arrows do; the left and right arrows do
 * too where a page is wider than its window, which the product's pages are not.
 */
function scrollWay(event: KeyboardEvent): -1 | 0 | 1 {
  switch (event.key) {
    case 'ArrowDown':
    case 'PageDown':
    case 'End':
      return 1
    case 'ArrowUp':
    case 'PageUp':
    case 'Home':
      return -1
    case ' ':
      if (event.ctrlKey || event.metaKey || event.altKey) return 0
      return event.shiftKey ? -1 : 1
    default:
      return 0
  }
}

/** The kinds of input that a press takes: they read no scroll key of their own, and Space presses them. */
const PRESSED_INPUTS = ['button', 'submit', 'reset', 'checkbox', 'image', 'file', 'color']

/** The parts that read these keys for themselves: a field, a choice, a list, a slider, a tab. */
const KEY_READERS = [
  `input${PRESSED_INPUTS.map((kind) => `:not([type=${kind}])`).join('')}`,
  'textarea',
  'select',
  '[contenteditable=""],[contenteditable=true],[contenteditable=plaintext-only]',
  '[role=radio],[role=slider],[role=spinbutton],[role=tab],[role=listbox],[role=option],[role=combobox]',
  '[role=textbox],[role=searchbox],[role=menu],[role=menuitem],[role=menuitemradio],[role=menuitemcheckbox]',
  '[role=tree],[role=treeitem],[role=grid],[role=scrollbar]'
].join(',')

/** The parts that Space presses. A link is not one: Space does not follow it, and scrolls. */
const SPACE_PRESSES = [
  'button,summary,[role=button],[role=checkbox],[role=switch]',
  ...PRESSED_INPUTS.map((kind) => `input[type=${kind}]`)
].join(',')

/** Whether this web view has the `inert` attribute. Where it has not, the surface's own Tab cycle holds the keyboard. */
export const INERT_SUPPORTED = typeof HTMLElement !== 'undefined' && 'inert' in HTMLElement.prototype

/** Whether any of `element`'s box lies in the visible box of `scroller`. */
function inBox(element: HTMLElement, scroller: HTMLElement): boolean {
  const box = element.getBoundingClientRect()
  const frame = scroller.getBoundingClientRect()
  return box.bottom > frame.top && box.top < frame.bottom && box.right > frame.left && box.left < frame.right
}

/**
 * What a surface that opens over the screen does for the keyboard while it is mounted.
 *
 * It takes the focus and keeps it. Without this a keyboard is still operating the session behind a
 * consequence the person has not answered. The first control inside takes the focus as the surface
 * comes; Tab goes round inside it; Escape asks it to close; and when it goes, the control that
 * opened it has the focus again, unless the focus is already somewhere the surface did not take it
 * from: something put it there on purpose while the surface was going, and the surface's leaving
 * does not take it away.
 *
 * What a surface that is not alone on the screen needs more is asked for by options, and a surface
 * that passes none has the above and nothing else.
 */
export function useModalSurface(
  surface: RefObject<HTMLElement | null>,
  mounted: boolean,
  close: () => void,
  options: ModalSurfaceOptions = {}
): void {
  const restoreFocus = useRef<HTMLElement | null>(null)
  const latest = useRef(options)
  useEffect(() => {
    latest.current = options
  })

  // Where the focus was as the surface came, for it to go back to. It is read ahead of the effects
  // below: the page that holds the control that had it is made inert next, which takes the focus off it.
  useEffect(() => {
    if (!mounted) return
    restoreFocus.current = document.activeElement as HTMLElement | null
  }, [mounted])

  // The page behind the surface is held for as long as the options say so, which can be shorter
  // than the surface is mounted: a surface that is on its way out is not modal, and what the focus
  // is sent to as it goes has to take it. This effect comes before the focus below, so that what it
  // holds is let go before the focus goes back to a control that may be one of those parts.
  const holding = mounted && (options.still === true || options.inactive === 'page' || (options.inactive?.length ?? 0) > 0)
  useEffect(() => {
    if (!holding) return
    const element = surface.current
    if (!element) return
    const asked = latest.current
    // A part that the page makes inert or reachable by its own rule while it is held (the sidebar, as
    // the window changes form) stays inert for as long as any surface holds it, and goes back to what
    // the page last made it, not to what it was as a surface came.
    const found: HTMLElement[] = []
    if (INERT_SUPPORTED) {
      const behind =
        asked.inactive === 'page'
          ? pageBehind(element)
          : (asked.inactive ?? []).flatMap((part) => (part.current === null ? [] : [part.current]))
      for (const part of behind) {
        holdPart(part)
        found.push(part)
      }
    }

    // A wheel or a touch moves what is inside the surface, as far as that goes, and nothing else:
    // where the surface has no more to scroll that way it moves nothing, so the page behind does not
    // move, and nothing is taken from the page (a scroll bar is neither added nor removed) that
    // would make it shift. With two surfaces open the newest holds, and the one under it waits.
    const hold = (event: WheelEvent | TouchEvent): void => {
      if (stillSurfaces.at(-1) !== element) return
      if (!event.cancelable || ('ctrlKey' in event && event.ctrlKey)) return
      const on = event.target instanceof Node && element.contains(event.target)
      if (event instanceof WheelEvent) {
        if (on && event.target instanceof Node && movesWithin(element, event.target, event.deltaX, event.deltaY)) return
      } else if (on) return
      event.preventDefault()
    }
    // A key that scrolls the page moves nothing either, and `inert` cannot stop it: the window scrolls
    // whatever has the focus. A key that the focused part reads for itself is its own (a field's
    // caret, a radio's choice, Space on a button), and one that a scroller inside the surface can
    // still follow is the scroller's; every other one would go to the page behind, and does not.
    const keep = (event: KeyboardEvent): void => {
      if (stillSurfaces.at(-1) !== element) return
      const way = scrollWay(event)
      const target = event.target
      if (way === 0 || !(target instanceof Element)) return
      if (target.closest(KEY_READERS) !== null) return
      if (event.key === ' ' && target.closest(SPACE_PRESSES) !== null) return
      if (element.contains(target) && movesWithin(element, target, 0, way)) return
      event.preventDefault()
    }
    if (asked.still === true) {
      stillSurfaces.push(element)
      document.addEventListener('wheel', hold, { passive: false, capture: true })
      document.addEventListener('touchmove', hold, { passive: false, capture: true })
      document.addEventListener('keydown', keep, { capture: true })
    }
    return () => {
      document.removeEventListener('wheel', hold, { capture: true })
      document.removeEventListener('touchmove', hold, { capture: true })
      document.removeEventListener('keydown', keep, { capture: true })
      const at = stillSurfaces.lastIndexOf(element)
      if (at >= 0) stillSurfaces.splice(at, 1)
      // Each part is let go, last first. One that no other surface holds goes back to what the page
      // last made it: a part that was inert for its own reason, as a drawer that is closed, stays inert.
      for (const part of found.reverse()) releasePart(part)
    }
  }, [holding, surface])

  useEffect(() => {
    if (!mounted) return
    const element = surface.current
    if (!element) return
    const asked = latest.current
    // The parts the surface sits in, read now, while it is in the page: once it is removed they are
    // no longer its parents, and the press that closed it may have put the focus on one of them.
    const around: Element[] = []
    for (let part = element.parentElement; part !== null && part !== document.body; part = part.parentElement) {
      around.push(part)
    }
    const focusable = () => stopsOf(element)
    ;(asked.firstStop?.() ?? focusable()[0])?.focus()

    const onKey = (event: KeyboardEvent) => {
      if (event.key !== 'Tab') return
      const targets = focusable()
      if (targets.length === 0) return
      const first = targets[0]
      const last = targets[targets.length - 1]
      if (!first || !last) return
      if (event.shiftKey && document.activeElement === first) {
        event.preventDefault()
        last.focus()
      } else if (!event.shiftKey && document.activeElement === last) {
        event.preventDefault()
        first.focus()
      }
    }
    document.addEventListener('keydown', onKey)

    // Where the web view has no `inert`, the parts behind the surface stay in the tab order, and the
    // Tab cycle above holds the keyboard only from the surface's own edges: a press that began on a
    // message's action and ended elsewhere leaves the focus outside the surface, and a Shift+Tab from
    // there lands behind it. The focus that lands in a part that the surface excludes goes to the
    // surface's first control. A message's own controls are in none of those parts and stay reachable.
    // A focus that the page puts into one of those parts on purpose while the surface is open goes
    // back too, so code that does so closes the surface first and puts the focus after the close has
    // taken effect, as a message's action does. A handler that closes the surface and then calls
    // `focus()` in the same turn still meets the listener: the close is committed later.
    const excluded =
      asked.inactive === 'page'
        ? []
        : (asked.inactive ?? []).flatMap((part) => (part.current === null ? [] : [part.current]))
    const onFocus = (event: FocusEvent): void => {
      const target = event.target
      if (target instanceof Node && excluded.some((part) => part.contains(target))) focusable()[0]?.focus()
    }
    if (excluded.length > 0) document.addEventListener('focusin', onFocus)
    return () => {
      document.removeEventListener('focusin', onFocus)
      document.removeEventListener('keydown', onKey)
      const active = document.activeElement
      // The focus is lost when it is on the page's body, or on a part the surface sat in: an engine
      // that gives a pressed button no focus puts it on the nearest part that takes it. It is not lost
      // when it is on anything else, a control or a field the person went to: that stays as it is.
      const lost = active === null || active === document.body || around.includes(active)
      if (asked.returnTo === undefined) {
        const from = restoreFocus.current
        if (lost && from !== null) {
          // Whether the control can hold the focus now is asked of the page, not of the control: it can
          // be in the page and still be hidden or inert, as the sidebar is once the window has narrowed.
          from.focus()
          if (document.activeElement !== from) asked.whenGone?.()?.focus()
        }
      } else if (lost || element.contains(active)) {
        // What closed the surface said where the focus goes; a focus left inside it would be lost
        // to the page's body as the surface is hidden. A control that has gone from the page since,
        // or cannot hold the focus now, leaves the focus to where the page says it goes then.
        const back = asked.returnTo.current
        const within = asked.returnWithin?.current ?? null
        // Where a scroller is named, the focus makes no scroll and goes only to a control that is in its box.
        const quiet: FocusOptions | undefined = asked.returnWithin === undefined ? undefined : { preventScroll: true }
        if (back !== null && back.isConnected && (asked.returnWithin === undefined || (within !== null && inBox(back, within)))) {
          back.focus(quiet)
          if (document.activeElement !== back) asked.whenGone?.()?.focus(quiet)
        } else {
          ;(asked.whenGone?.() ?? restoreFocus.current)?.focus(quiet)
        }
      }
    }
  }, [mounted, surface])

  useEffect(() => {
    if (!mounted) return
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') close()
    }
    document.addEventListener('keydown', onKey)
    return () => {
      document.removeEventListener('keydown', onKey)
    }
  }, [mounted, close])
}

/**
 * A surface that opens over the screen it belongs to, and can be dragged away.
 *
 * It arrives from the bottom and leaves to the bottom, so the gesture that dismisses it is the
 * reverse of the motion that brought it. While a finger is on it the transform is set directly from
 * the pointer; on release a critically damped spring takes over with the velocity the finger had,
 * and it can be caught again mid-flight.
 *
 * With reduced motion nothing moves by itself: it cross-fades in and out. A drag is still the
 * person's own motion, so the surface follows the finger and back, but it stops dead at its edge
 * rather than stretching past it, goes back at once when let go short of a dismissal, and fades
 * where a dismissal leaves it.
 */
export function Sheet({
  open,
  title,
  description,
  closeLabel,
  onClose,
  children,
  footer,
  messageAt = 'foot',
  focusWhenGone,
  returnTo,
  returnWithin,
  held = false,
  layer = BACK_LAYER.sheet
}: {
  readonly open: boolean
  readonly title: string
  readonly description?: string
  /** What the control that closes the surface is called: it names the surface, as "Close settings". */
  readonly closeLabel: string
  readonly onClose: () => void
  readonly children: ReactNode
  readonly footer?: ReactNode
  /**
   * Where a message in passing is drawn while this surface is open: inside it, in a row of its own
   * under the body and above the footer, where what the surface asks of the person is, so that nothing
   * is under it and the body gives it the room. A surface whose decisions are at the foot of its body,
   * above a footer that only leads elsewhere, puts it above the body instead, away from them. A
   * surface whose header, body and footer all hold controls that nothing may cover, at any size of
   * text, puts it first in the body: it is part of what scrolls, takes its own room there, and lies
   * over nothing.
   */
  readonly messageAt?: 'foot' | 'head' | 'body'
  /** Where the focus goes as the surface closes when the control that opened it has gone from the page. */
  readonly focusWhenGone?: () => HTMLElement | null
  /** The control the focus goes to as the surface closes, in place of the one that had it as it opened. */
  readonly returnTo?: RefObject<HTMLElement | null>
  /** The scroller that holds that control: the focus then goes back with no scroll, and only to a control seen in it. */
  readonly returnWithin?: RefObject<HTMLElement | null>
  /**
   * Whether the surface may not be dismissed now, as while a request that it started is still out.
   * Nothing of its own dismisses it for as long as this is set: a drag does not move it, its cross is
   * disabled, and the scrim and Escape ask nothing of `onClose`. The platform's Back is not one of
   * its own controls: it closes the surface, held or not.
   */
  readonly held?: boolean
  /**
   * Where the surface stands in the phone's stack of open surfaces, which the platform's Back closes
   * from the top. Every sheet stands in it while it is open; the shell's settings sheet stands above
   * the place's sheets. The desktop has no stack, so a desktop sheet stands in none.
   */
  readonly layer?: number
}): ReactNode {
  useReviewHold(held)
  const sheetRef = useRef<HTMLDivElement | null>(null)
  const scrimRef = useRef<HTMLDivElement | null>(null)
  const animation = useRef<Animation | null>(null)
  const tracker = useRef(new VelocityTracker())
  const dragStart = useRef<{ pointer: number; offset: number } | null>(null)
  // Where the surface is now, and how fast it is moving. Every animation starts from these, so a
  // gesture caught mid-flight continues from what is on the screen rather than from where the last
  // animation thought it was.
  const presented = useRef({ offset: 0, velocity: 0 })
  const titleId = useId()
  const [mounted, setMounted] = useState(open)
  // Whether the motion this surface is in the middle of has finished. Each run of the effect below
  // is one piece of motion and clears it; whatever ends that motion sets it again.
  const [atRest, setAtRest] = useState(false)
  const reduced = prefersReducedMotion()

  // Opening is a render-phase adjustment rather than an effect: the surface has to exist in the
  // same commit that starts its motion, or its first frame is missing.
  if (open && !mounted) setMounted(true)

  const place = useCallback((offset: number) => {
    const sheet = sheetRef.current
    if (!sheet) return
    const height = sheet.offsetHeight || 1
    presented.current.offset = offset
    sheet.style.transform = `translate3d(0, ${offset}px, 0)`
    if (scrimRef.current) {
      scrimRef.current.style.setProperty(
        '--scrim-opacity',
        String(Math.max(0, 1 - offset / height))
      )
    }
  }, [])

  // Every way of dismissing the surface comes through here, so a surface that is held is dismissed
  // by none of them.
  const close = useCallback(() => {
    if (held) return
    onClose()
  }, [onClose, held])

  // The platform's Back is not held: it closes the surface even while `held` is set, and the owner of
  // what is out says its outcome in passing.
  useBackItem(layer, open, onClose)

  // Back to where it sits from wherever it is on the screen now, with the velocity it has.
  const returnToRest = useCallback(
    (velocity: number) => {
      if (reduced) {
        place(0)
        setAtRest(true)
        return
      }
      animation.current?.stop()
      presented.current.velocity = velocity
      animation.current = animateSpring({
        from: presented.current.offset,
        velocity,
        to: 0,
        onFrame: (value, speed) => {
          presented.current.velocity = speed
          place(value)
        },
        onDone: () => {
          presented.current.velocity = 0
          setAtRest(true)
        }
      })
    },
    [place, reduced]
  )

  // Whether the surface is open as it was last drawn: a dismissal that was asked for is answered
  // once the update that may have closed it has been drawn.
  const drawnOpen = useRef(open)
  useLayoutEffect(() => {
    drawnOpen.current = open
  })

  // A surface that becomes held under a finger lets go of the drag and goes back to rest.
  useEffect(() => {
    if (!held || dragStart.current === null) return
    dragStart.current = null
    returnToRest(0)
  }, [held, returnToRest])

  useEffect(() => {
    if (!open) return
    openSheets.add(close)
    return () => {
      openSheets.delete(close)
    }
  }, [open, close])

  // A message in passing is drawn inside an open surface, in the place the surface keeps for it, and
  // goes back to the screen as the surface starts to leave. The place is offered as the surface is
  // drawn, before anything that is said in the same update asks where to say it, and it comes with the
  // announcements of the surface: a screen reader inside a modal surface hears only the live region
  // that is in it.
  const dockRef = useRef<HTMLDivElement | null>(null)
  const [announcements] = useState(() => new Announcer())
  useLayoutEffect(() => {
    const dock = dockRef.current
    if (!open || dock === null) return
    return offerToastDock(dock, announcements)
  }, [open, announcements, messageAt])

  useEffect(() => {
    if (!mounted) {
      // No surface, so no grab: a finger that was on one when it was taken away never gets its
      // release, and a grab that outlived its surface must not decide anything about the next one.
      dragStart.current = null
      return
    }
    const sheet = sheetRef.current
    if (!sheet) return
    const height = sheet.offsetHeight || 1
    setAtRest(false)

    if (reduced) {
      // No travel: the surface cross-fades, arriving where it sits and leaving from wherever a
      // drag left it, and is taken away once the fade is over.
      if (open) place(0)
      sheet.style.opacity = open ? '1' : '0'
      const handle = setTimeout(() => {
        // A finger that landed during the fade owns the surface now, and the release will say
        // when it is at rest again. This timer is not what stops a drag.
        if (open) {
          if (dragStart.current === null) setAtRest(true)
        } else setMounted(false)
      }, REDUCED_MOTION_FADE_MS)
      return () => {
        clearTimeout(handle)
      }
    }

    // Always from the value on screen, with the velocity it already has: a sheet caught while
    // closing reverses from where it is rather than jumping back to where it started.
    animation.current?.stop()
    const from = animation.current ? presented.current.offset : open ? height : 0
    const velocity = animation.current ? presented.current.velocity : 0
    presented.current.offset = from
    animation.current = animateSpring({
      from,
      velocity,
      to: open ? 0 : height,
      onFrame: (value, speed) => {
        presented.current.velocity = speed
        place(value)
      },
      onDone: () => {
        presented.current.velocity = 0
        if (open) setAtRest(true)
        else setMounted(false)
      }
    })
    return () => {
      animation.current?.stop()
    }
  }, [open, mounted, place, reduced])

  // The page behind is held while the sheet is open, and let go as it is dismissed: from then on it is
  // not modal, and what the focus is sent to as the sheet goes is a control of the page.
  useModalSurface(sheetRef, mounted, close, {
    whenGone: focusWhenGone,
    returnTo,
    returnWithin,
    inactive: open ? 'page' : undefined,
    still: open
  })

  if (!mounted) return null

  const presentation: SheetPresentation = !open ? 'leaving' : atRest ? 'here' : 'arriving'

  /**
   * Carries a surface that was closed while a finger held it the rest of the way out: whatever ends
   * the hold, it is on its way out and nothing else could take it there, since closing it again has
   * no effect. With reduced motion the fade that began at the close is what takes it away.
   */
  const carryOut = (from: number, velocity: number) => {
    if (reduced) return
    const height = sheetRef.current?.offsetHeight || 1
    animation.current?.stop()
    presented.current.offset = from
    presented.current.velocity = velocity
    animation.current = animateSpring({
      from,
      velocity,
      to: height,
      onFrame: (value, speed) => {
        presented.current.velocity = speed
        place(value)
      },
      onDone: () => {
        presented.current.velocity = 0
        setMounted(false)
      }
    })
  }

  /**
   * Ends a drag the platform took away, a cancelled touch or a lost capture, as a release that
   * dismisses nothing: the surface goes back where it sits, and the grab is over.
   */
  const cancelDrag = () => {
    const start = dragStart.current
    dragStart.current = null
    if (!start) return
    if (!open) {
      carryOut(presented.current.offset, 0)
      return
    }
    returnToRest(0)
  }

  // The scrim and the dialog are one branch of the page, so that the rest of it can be held without
  // the scrim: a press on it closes the sheet. The layer draws no box and holds no role or name.
  return (
    <div className="sheet-layer">
      <div
        ref={scrimRef}
        className="scrim"
        onClick={close}
        role="presentation"
        data-testid="sheet-scrim"
      />
      <div
        ref={sheetRef}
        className="sheet"
        role="dialog"
        aria-modal={open ? 'true' : 'false'}
        aria-labelledby={titleId}
        data-testid="sheet"
        data-open={open ? 'true' : 'false'}
        data-presentation={presentation}
        // From the moment it is dismissed the whole surface takes no press and no focus, however long
        // its leaving lasts. Where the web view has no `inert`, the stylesheet takes the press away.
        inert={!open}
      >
        <div
          className="sheet-grip"
          data-testid="sheet-grip"
          role="presentation"
          onPointerDown={(event) => {
            const sheet = sheetRef.current
            // A surface that is held does not move for a finger: there is nothing it could be dragged to.
            if (!sheet || event.button !== 0 || held) return
            event.currentTarget.setPointerCapture(event.pointerId)
            animation.current?.stop()
            // The surface is under a finger, so it is not where it was left and is not at rest.
            // Stopping the animation above also takes away whatever would have said so later.
            setAtRest(false)
            const currentOffset = animation.current?.value ?? 0
            // The grab offset is respected: the surface does not jump to centre under the finger.
            dragStart.current = { pointer: event.clientY, offset: currentOffset }
            tracker.current.reset()
            tracker.current.add(event.clientY, event.timeStamp)
          }}
          onPointerMove={(event) => {
            const start = dragStart.current
            const sheet = sheetRef.current
            if (!start || !sheet) return
            tracker.current.add(event.clientY, event.timeStamp)
            const height = sheet.offsetHeight || 1
            const raw = start.offset + (event.clientY - start.pointer)
            // Upward is past the boundary: it resists rather than stopping. With reduced motion it
            // still follows the finger, which is the person's own motion, and stops at the edge,
            // since stretching past it is motion of the surface's own.
            place(raw >= 0 ? raw : reduced ? 0 : -rubberband(-raw, height))
          }}
          onPointerUp={(event) => {
            const start = dragStart.current
            const sheet = sheetRef.current
            dragStart.current = null
            if (!start || !sheet) return
            tracker.current.add(event.clientY, event.timeStamp)
            const height = sheet.offsetHeight || 1
            const offset = Math.max(0, start.offset + (event.clientY - start.pointer))
            const velocity = tracker.current.velocity()
            // Recorded before either branch: a dismissal that discarded the release velocity would
            // stop dead where the finger left, which is the one thing a thrown surface must not do.
            presented.current.offset = offset
            presented.current.velocity = velocity
            if (!open) {
              carryOut(offset, velocity)
              return
            }
            if (Math.abs(offset - start.offset) < DRAG_THRESHOLD && velocity === 0) {
              // A tap can catch the sheet before it reaches its resting place.
              if (start.offset !== 0) returnToRest(0)
              else {
                place(0)
                setAtRest(true)
              }
              return
            }
            if (shouldDismiss(offset, velocity, height)) {
              close()
              // A dismissal that was asked for and refused leaves the surface where the finger let
              // go: it goes back to rest, without the velocity of the flick that was refused, which
              // would throw it off the screen before it came back.
              queueMicrotask(() => {
                if (drawnOpen.current) returnToRest(0)
              })
              return
            }
            returnToRest(velocity)
          }}
          onPointerCancel={cancelDrag}
          onLostPointerCapture={cancelDrag}
        />
        <header className="dialog-header">
          <div>
            <h2 id={titleId}>{title}</h2>
            {description ? <p className="muted">{description}</p> : null}
          </div>
          <IconButton label={closeLabel} onClick={close} disabled={held} data-sheet-close>
            <CloseGlyph />
          </IconButton>
        </header>
        {messageAt === 'head' ? <div className="toast-dock" ref={dockRef} /> : null}
        {/* A screen reader inside a modal dialog does not reach a region outside it, so the
            banners in the dialog, and a message drawn in its row, say their words to a region of
            its own. */}
        <div className="dialog-body">
          {messageAt === 'body' ? <div className="toast-dock" ref={dockRef} /> : null}
          <AnnouncementScope announcer={announcements}>{children}</AnnouncementScope>
        </div>
        {messageAt === 'foot' ? <div className="toast-dock" ref={dockRef} /> : null}
        {footer ? <footer className="dialog-footer">{footer}</footer> : null}
      </div>
    </div>
  )
}

/* ---- Appearance ------------------------------------------------------------------------------ */

/**
 * Light, dark or the device's own setting.
 *
 * The mode is native code's to keep: a choice is applied at once, so the window answers the press,
 * and asked for from the backend, which keeps it before it says so. A choice the backend could not
 * keep is taken back and said. A change another device made, which the backend followed, arrives
 * on the same listener and is shown as it is; the window's own mode follows it at the application's
 * root, whether or not this control is on screen.
 *
 * While a version from another device differs from this one and waits for a choice, settings are
 * not synced, and the control says so.
 */
export function ThemeChooser({ port }: { readonly port: HostPort }): ReactNode {
  const [mode, setMode] = useState<ColourMode>(() => shownMode())
  const [problem, setProblem] = useState<string | null>(null)
  const [waiting, setWaiting] = useState(false)
  const problemId = useId()

  useEffect(() => {
    let stop: (() => void) | null = null
    let ended = false
    let heard = false
    void port
      .onSettings((view) => {
        heard = true
        setMode(view.colour_mode)
        setWaiting(view.sync.conflicts > 0)
      })
      .then(
        (unlisten) => {
          if (ended) unlisten()
          else stop = unlisten
        },
        () => undefined
      )
      .then(() => {
        if (ended) return
        // Read once the listener is live, so a change cannot fall between the two, and dropped
        // when one was heard since: a change is newer than the answer. A preference applied since
        // the read was asked for (a press, or the root's own read) is newer than its mode, and
        // the document holds the last one applied, so the radio is set from the document then.
        const asked = modeApplications()
        port
          .settingsView()
          .then((view) => {
            if (ended || heard) return
            setMode(modeApplications() === asked ? view.colour_mode : shownMode())
            setWaiting(view.sync.conflicts > 0)
          })
          .catch(() => undefined)
      })
    return () => {
      ended = true
      stop?.()
    }
  }, [port])

  const choose = (next: ColourMode) => {
    const before = mode
    setProblem(null)
    setMode(next)
    applyMode(next)
    port.settingsSetColourMode(next).catch((error: unknown) => {
      setMode(before)
      applyMode(before)
      setProblem(failureMessage(error))
    })
  }

  return (
    <>
    <fieldset
      className="theme-options"
      aria-describedby={problem === null ? undefined : problemId}
    >
      <legend className="visually-hidden">Appearance</legend>
      {(['light', 'dark', 'system'] as const).map((option) => (
        <label key={option} className="theme-option">
          <input
            type="radio"
            name="appearance"
            value={option}
            checked={mode === option}
            onChange={() => {
              choose(option)
            }}
          />
          <span className={`theme-preview ${option}`} aria-hidden="true">
            <span className="mini-sidebar">
              <i />
              <i />
            </span>
            <span className="mini-content">
              <i />
              <b />
            </span>
          </span>
          <span className="theme-caption">
            {option === 'light' ? 'Light' : option === 'dark' ? 'Dark' : 'System'}
            <span className="theme-check" aria-hidden="true" />
          </span>
        </label>
      ))}
    </fieldset>
    {problem === null ? null : (
      <p className="form-hint" id={problemId} role="status" data-testid="theme-problem">
        {problem}
      </p>
    )}
    {waiting ? (
      <p className="form-hint" data-testid="theme-waiting">
        Another phone or computer changed this too, so it does not sync yet. Choose which version to
        keep in your account.
      </p>
    ) : null}
    </>
  )
}
