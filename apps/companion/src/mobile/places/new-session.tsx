/**
 * Starting a session from the phone: the control in the sessions place and the sheet it opens.
 *
 * The session is made on the computer this phone is connected to. The sheet names that computer, lets
 * the person choose where the session starts from the folders of the sessions the list already shows,
 * newest first and chosen at first, and the host's default folder (no path is typed), and says
 * whether the computer opens a terminal window
 * of its own for it. That last choice belongs to this phone and is kept on it. `Start` asks the host
 * for the session with the parameters the desktop's sheet builds, and opens the new session's screen
 * when the host applies it.
 *
 * A refusal keeps the sheet and says the host's reason. An answer that does not say whether the
 * session was made is never taken for either: the sheet closes, the list is read again, which shows
 * the session if there is one, and one passing message says that it is not known. The sheet waits
 * for an answer only so long; an answer that comes after the person has left changes nothing on
 * the screen, and a passing message says what it was.
 */

import {
  useCallback, useId, useImperativeHandle, useLayoutEffect, useRef, useState,
  type ReactNode, type RefCallback, type RefObject
} from 'react'

import type { SessionCreateParams } from '@kalareach/protocol'

import { useApp } from '../../app/state'
import { TechnicalWord } from '../../components/TechnicalWord'
import { Banner, CommitButton, Sheet, Switch, type PressGuard } from '../../components/ui'
import { FAILED_WORDS, cameThroughBoundary, failureMessage } from '../../host/port'
import { directoryName } from '../../model/describe'
import { answeredState, leavesOutcomeUnknown, outcomeMessage } from '../../model/receipts'
import { ask } from '../model/call'
import { deviceStore, readRecord, writeRecord, type DurableStore } from '../model/store'
import { minimumTarget, type Surface } from '../platform'
import { ControlRow, Group } from '../settings/rows'

import { sameConnection, type Connection } from './reach'

import './new-session.css'

/** The list now on screen, for a Start reply that outlives its original list. */
export interface StartList {
  readonly connection: Connection
  readonly reload: () => void
}

/** The most folders the sheet offers besides the default folder. */
export const MOST_FOLDERS = 5

/** The key this phone keeps the choice of a terminal window under. */
export const WINDOW_KEY = 'kr.mobile.new-session.window'

/** What the sheet says when the session was not started, whichever way that is known. */
export const NOT_STARTED = 'The session was not started'

/** What is said when the host did not say whether the session was started. */
export const NOT_KNOWN = 'Not known whether the session started. The list shows it if it did.'

/**
 * What is said of the same, where the connection is no longer the one the sheet was opened under: the
 * list that is read now is another computer's, and shows nothing of it.
 */
export const NOT_KNOWN_ELSEWHERE = 'Not known whether the session started.'

/** What is said where the connection changed before the request left, so that nothing was sent. */
export const NOT_STARTED_CHANGED = 'Not started. The connection changed.'

/** What is said where the person pressed Start and left by Back before the request left, so that nothing was sent. */
export const NOT_STARTED_LEFT = 'Not started.'

/** What is said of a session that was made while the terminal window on the computer did not open. */
export const NO_WINDOW = 'The terminal window did not open on the computer.'

/** What the sheet says when the computer did not answer before any request was sent. */
export const NO_ANSWER = 'The computer did not answer.'

/** How long the sheet waits for the host after the press, in milliseconds, before it stops waiting. */
export const ANSWER_BOUND_MS = 20_000

/** The shell a host without an answer of its own starts a session in. */
const DEFAULT_SHELL_MODE: SessionCreateParams['shell_mode'] = 'managed'

/** Shorten longer paths unless that would make two choices look alike. */
const MOST_SHOWN = 48

/** One session of the list, as far as the folders are concerned. */
export interface StartedSession {
  readonly cwd: string
  readonly createdAtMs: number
  readonly number: string
}

/**
 * The folders to offer: where the listed sessions started, each once, the newest session first, and
 * at most `MOST_FOLDERS` of them.
 */
export function startFolders(sessions: readonly StartedSession[]): readonly string[] {
  const newest = [...sessions].sort(
    (left, right) => right.createdAtMs - left.createdAtMs || Number(right.number) - Number(left.number)
  )
  const seen = new Set<string>()
  for (const session of newest) {
    if (session.cwd.length === 0 || seen.has(session.cwd)) continue
    seen.add(session.cwd)
    if (seen.size === MOST_FOLDERS) break
  }
  return [...seen]
}

/** A path as one line of a row, cut in the middle where it is long: its two ends say most. */
function shortened(path: string): string {
  const characters = Array.from(path)
  if (characters.length <= MOST_SHOWN) return path
  return `${characters.slice(0, 20).join('')}…${characters.slice(-27).join('')}`
}

/** A middle cut can hide the only difference between two paths. Show both in full in that case. */
function folderDetails(folders: readonly string[]): readonly string[] {
  const lines = folders.map(shortened)
  return lines.map((line, index) => lines.indexOf(line) === lines.lastIndexOf(line) ? line : folders[index])
}

/** A folder's last name, which is what a row says first. */
function folderName(path: string): string {
  return directoryName(path.replaceAll('\\', '/')) ?? path
}

function readWindow(store: DurableStore): boolean {
  const kept = readRecord<boolean>(store, WINDOW_KEY)
  return kept.kind === 'read' && kept.value === true
}

/** The plus that starts a session. */
function PlusGlyph(): ReactNode {
  return (
    <svg viewBox="0 0 24 24" width="22" height="22" aria-hidden="true" focusable="false">
      <path
        d="M12 5v14M5 12h14"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.8"
        strokeLinecap="round"
      />
    </svg>
  )
}

/** The mark of the folder that is chosen. */
function CheckGlyph(): ReactNode {
  return (
    <svg className="ns-check" viewBox="0 0 24 24" width="20" height="20" aria-hidden="true" focusable="false">
      <path
        d="m5 12.5 4.5 4.5L19 7.5"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.8"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  )
}

/** The control at the end of the sessions place that opens the sheet. */
export function NewSessionControl({
  ref,
  surface,
  onPress
}: {
  readonly ref: RefObject<HTMLButtonElement | null>
  readonly surface: Surface
  /** Given the control that was pressed, which the sheet gives the focus back to as it closes. */
  readonly onPress: (opener: HTMLElement) => void
}): ReactNode {
  const target = minimumTarget(surface)
  return (
    <div className="pl-bar">
      <button
        ref={ref}
        type="button"
        className="pl-new"
        aria-label="New session"
        data-testid="new-session-control"
        style={{ minBlockSize: target, minInlineSize: target }}
        onClick={(event) => {
          onPress(event.currentTarget)
        }}
      >
        <span className="pl-new-label">New session</span>
        <PlusGlyph />
      </button>
    </div>
  )
}

/** A list refresh can omit the connected computer. Keep its mark for this sheet and reference only. */
function ComputerMark({ mark }: { readonly mark: string | null }): ReactNode {
  const [lastMark, setLastMark] = useState(mark)
  if (mark !== null && mark !== lastMark) setLastMark(mark)
  return lastMark === null ? null : (
    <>
      {' '}
      <bdi className="pl-mark">{lastMark}</bdi>
    </>
  )
}

/** One place a session can start in: its name and, where there is one, its path under it. */
function Choice({
  ref,
  surface,
  group,
  id,
  name,
  path,
  checked,
  disabled,
  onChoose
}: {
  readonly ref?: RefCallback<HTMLInputElement>
  readonly surface: Surface
  readonly group: string
  readonly id: string
  readonly name: string
  /** The folder and its visible path, or null for the host's default. */
  readonly path: { readonly full: string; readonly detail: string } | null
  readonly checked: boolean
  readonly disabled: boolean
  readonly onChoose: () => void
}): ReactNode {
  return (
    <label className="ms-row ns-choice" style={{ minBlockSize: minimumTarget(surface) }} title={path?.full}>
      <input
        ref={ref}
        type="radio"
        name={group}
        checked={checked}
        disabled={disabled}
        aria-label={name}
        aria-describedby={path === null ? undefined : id}
        onChange={onChoose}
      />
      <span className="ms-row-text">
        <span className="ms-row-title">{name}</span>
        {path === null ? null : (
          <span className="ms-row-detail" id={id}>
            <TechnicalWord text={path.detail} />
          </span>
        )}
      </span>
      <CheckGlyph />
    </label>
  )
}

/** Why the last start did not make a session, in the words the sheet shows under its title. */
interface Failure {
  readonly detail: string
}

export type OpenStarted = (
  sessionId: string, number: string, environmentId: string, differentFolder: string | null
) => void

/** How one press of `Start` ended. */
type Outcome =
  /** The host made the session. */
  | {
      readonly kind: 'started'
      readonly sessionId: string
      readonly number: string
      readonly environmentId: string
      /** The session is made, and the terminal window on the computer did not open. */
      readonly windowFailed: boolean
      readonly differentFolder: string | null
    }
  /** The host did not make it, or nothing was sent: the words say why. */
  | { readonly kind: 'failed'; readonly words: string }
  /** The request left and no answer says what became of it. */
  | { readonly kind: 'unknown' }
  /** The person had left before anything was sent. */
  | { readonly kind: 'left' }

// A turn can rewrap the choices while the whole sheet still scrolls. Reveal focus
// when the width or the scrolling area changes. Leave manual scrolling alone.
function keepFocusInView(content: HTMLDivElement | null) {
  const body = content?.closest<HTMLElement>('.dialog-body')
  const sheet = body?.closest<HTMLElement>('.sheet')
  if (!body || !sheet || typeof ResizeObserver === 'undefined') return
  const scroller = () => getComputedStyle(body).overflowY === 'visible' ? sheet : body
  let current = scroller()
  let width = body.clientWidth
  const observer = new ResizeObserver(() => {
    const next = scroller()
    const nextWidth = body.clientWidth
    if (next === current && nextWidth === width) return
    current = next
    width = nextWidth
    const active = document.activeElement
    if (!active || !next.contains(active) || active.closest('[inert]')) return

    const frame = next.getBoundingClientRect()
    const grip = next.querySelector(':scope > .sheet-grip')
    const top = grip?.getBoundingClientRect().bottom ?? frame.top
    const bottom = next === sheet ? frame.bottom - parseFloat(getComputedStyle(sheet).paddingBottom) : frame.bottom
    const control = active.closest('.ns-choice') ?? active
    const box = control.getBoundingClientRect()
    const style = getComputedStyle(control)
    const ring = Math.max(0, parseFloat(style.outlineWidth) + parseFloat(style.outlineOffset))
    // The switch has a centred press area taller than its track.
    const target = parseFloat(style.getPropertyValue('--target'))
    const reach = Number.isFinite(target) ? Math.max(ring, (target - box.height) / 2) : ring
    // Round each edge into view. If the row is taller than the space, keep its top visible.
    const alignTop = Math.floor(box.top - reach - top)
    const alignBottom = Math.ceil(box.bottom + reach - bottom)
    const by = Math.min(alignTop, Math.max(0, alignBottom))
    if (by !== 0) next.scrollTop += by
  })
  observer.observe(body)
  return () => observer.disconnect()
}

/** The sheet that starts a session on the computer in use. */
export function NewSessionSheet({
  currentList,
  open,
  surface,
  computer,
  computerMark,
  several,
  folders,
  connection,
  mayStart,
  opener,
  startControl,
  onClose,
  onOpenComputers,
  onStarted,
  onUnknown
}: {
  readonly open: boolean
  readonly surface: Surface
  /** The name of the computer in use, or null where none is known yet. */
  readonly computer: string | null
  /** The mark beside this name in Sessions when two paired computers share the name. */
  readonly computerMark: string | null
  /** Whether another computer is paired, so that the person may want to change the one in use. */
  readonly several: boolean
  /** The start folders of the listed sessions, newest first. */
  readonly folders: readonly string[]
  /**
   * The connection the computer in use is reached under, the same parts that the place's lists are
   * read under: the sheet keeps what it was opened under, and closes where this is another connection.
   * Its environment is the one the request names; where none is known the host's own is used.
   */
  readonly connection: Connection
  readonly currentList: RefObject<StartList | null>
  /** Whether this phone may start a session on that computer now: where it may not, the sheet closes. */
  readonly mayStart: boolean
  /** The control that opened the sheet, which the focus goes back to as it closes (a touch browser gives a pressed button none). */
  readonly opener: RefObject<HTMLElement | null>
  /** The list's New session button, in case a refresh removes the one in the empty list. */
  readonly startControl: RefObject<HTMLButtonElement | null>
  readonly onClose: () => void
  /** Goes to the computers place, as `Change` does after the sheet has closed. */
  readonly onOpenComputers: () => void
  /** Opens the screen of the session that was made. */
  readonly onStarted: OpenStarted
  /** Called when the host did not say whether a session was made, so that the list is read again. */
  readonly onUnknown: () => void
}): ReactNode {
  const { port, say } = useApp()
  useImperativeHandle(currentList, () => ({ connection, reload: onUnknown }), [connection, onUnknown])
  const [store] = useState<DurableStore>(() =>
    deviceStore(typeof localStorage === 'undefined' ? null : localStorage)
  )
  const group = useId()
  const heading = useId()
  const computerId = useId()
  // The folder chosen, or null for the host's default. Each opening starts on the newest folder of
  // the list, and on the default only where the list has none.
  const [chosen, setChosen] = useState<string | null>(() => folders[0] ?? null)
  const [windowOpen, setWindowOpen] = useState(() => readWindow(store))
  const [starting, setStarting] = useState(false)
  const [failure, setFailure] = useState<Failure | null>(null)
  // A second press that comes before the first has rendered is still the first press's.
  const pressed = useRef(false)
  // The press that is out now: an answer that was given up on does not end a later one's wait.
  const presses = useRef(0)
  // Which time the sheet has been open: the cleanup of the layout effect below ends it at each close of
  // the sheet and at each removal, so that an answer which comes after the person has left is told from
  // one that comes while they are here.
  const sitting = useRef(0)
  useLayoutEffect(() => {
    if (!open) return undefined
    const counter = sitting
    return () => {
      counter.current += 1
    }
  }, [open])

  const [wasOpen, setWasOpen] = useState(open)
  const [opened, setOpened] = useState<Connection | null>(() => (open ? connection : null))
  if (open !== wasOpen) {
    // Each opening starts on the newest folder, with the window as this phone last kept it, with
    // nothing said about an earlier start, and bound to the connection it was opened under.
    setWasOpen(open)
    if (open) {
      setChosen(folders[0] ?? null)
      setWindowOpen(readWindow(store))
      setFailure(null)
      setOpened(connection)
    }
  } else if (open && opened !== null && opened.reference === null && connection.reference !== null) {
    // The pairing named the computer after the sheet opened: the same connection, now with its name.
    if (sameConnection(opened, connection)) setOpened(connection)
  }

  // What the connection is now, for an answer that comes after the sheet was rendered.
  const { connected, environmentId, reference } = connection
  const now = useRef({ connected, environmentId, reference, mayStart })
  useLayoutEffect(() => {
    now.current = { connected, environmentId, reference, mayStart }
  })
  // A sheet whose connection has changed, or whose right to start has gone, names a computer that is
  // not the one in use: it closes, and sends nothing.
  useLayoutEffect(() => {
    if (open && opened !== null && (!mayStart || !sameConnection(opened, { connected, environmentId, reference }))) {
      onClose()
    }
  }, [open, opened, connected, environmentId, reference, mayStart, onClose])

  // React detaches the ref before removal, while the radio still has focus.
  const lostFrom = useRef<Element | null>(null)
  const trackFolder = useCallback<RefCallback<HTMLInputElement>>((radio) => {
    if (radio === null) return undefined
    return () => {
      if (radio === document.activeElement) lostFrom.current = radio.closest('[role="radiogroup"]')
    }
  }, [])
  // After the refresh, follow the checked choice only if the browser dropped focus.
  useLayoutEffect(() => {
    const choices = lostFrom.current
    if (choices === null) return
    lostFrom.current = null
    if (!open || starting || !mayStart || opened === null || !sameConnection(opened, connection)) return
    if (!choices.isConnected || choices.closest('[inert]') || document.activeElement !== document.body) return
    choices.querySelector<HTMLInputElement>('input:checked:enabled')?.focus()
  })

  const details = folderDetails(folders)

  // A folder that has left the list since it was chosen is no longer offered, and is not started in:
  // the default stands in its place.
  const selected = chosen !== null && folders.includes(chosen) ? chosen : null

  // Count changes to the effective choice, including a change away and back during one press.
  // A list refresh that leaves the same path selected does not cancel the press.
  const choiceRevision = useRef(0)
  useLayoutEffect(() => {
    choiceRevision.current += 1
  }, [selected, windowOpen, reference, environmentId])
  const startGuard: PressGuard = {
    begin: (button) => {
      if (!open || !mayStart || !connected || button.closest('[inert]')) return null
      return { visit: sitting.current, revision: choiceRevision.current }
    },
    end: (button, kept) => {
      const press = kept as { visit: number; revision: number }
      return press.visit === sitting.current && press.revision === choiceRevision.current && !button.closest('[inert]')
    }
  }

  const start = (): void => {
    // A sheet that was told to close stands while it leaves, and a press on it is not a request.
    if (!open || pressed.current) return
    // Compared once more at the press: a request goes only to the computer the sheet was opened for.
    const under = opened
    const stands = (): boolean => under !== null && now.current.mayStart && sameConnection(under, now.current)
    if (under === null || !stands()) {
      onClose()
      return
    }
    pressed.current = true
    setStarting(true)
    setFailure(null)
    const press = ++presses.current
    const mine = sitting.current
    // The switch as it is at the press: the request carries it.
    const windowed = windowOpen
    // Whether the request has left, and whether the sheet has stopped waiting for its answer.
    let sent = false
    let givenUp = false
    const here = (): boolean => !givenUp && sitting.current === mine && stands()

    const settle = async (): Promise<Outcome> => {
      try {
        const info = await ask(() => port.hostInfo())
        if (!here()) return { kind: 'left' }
        const mode = info.default_shell_mode?.mode ?? DEFAULT_SHELL_MODE
        const params: SessionCreateParams = {
          // The environment that was read when the sheet opened: the host refuses a request for another.
          environment_id: under.environmentId ?? info.environment_id,
          // The default folder is the host's own start: the host is told no folder.
          cwd: selected,
          presentation: windowed ? 'terminal' : 'invisible',
          shell: null,
          shell_mode: mode,
          dimensions: null,
          worker_profile: info.default_worker_profile,
          // None of this device's environment is sent: the host decides what the session starts with.
          environment_snapshot: [],
          palette: null,
          launch_profile: {
            startup: 'host_default',
            // A stock shell has no fenced launch to allow.
            fenced_launch: mode === 'managed',
            command_integrations: []
          },
          terminal: null
        }
        const answer = await ask(() => {
          // The request leaves with the call, and not before: the mark is set where the call is made, once
          // it has returned its promise. A throw on the way to it (while the parameters were made, or in
          // the code that stands before the host) left nothing.
          const answering = port.sessionCreate(params, {})
          sent = true
          return answering
        })
        const created = answer.value?.session ?? null
        const state = answeredState(answer)
        if (state === 'applied' && created !== null) {
          return {
            kind: 'started',
            sessionId: created.session_id,
            number: created.display_number,
            environmentId: created.environment_id,
            differentFolder:
              params.cwd !== null && created.state === 'live' && typeof created.cwd === 'string' &&
              created.cwd.trim() !== '' && params.cwd !== created.cwd
                ? created.cwd
                : null,
            windowFailed: (answer.value?.presentation_error ?? null) !== null
          }
        }
        if (state === 'refused' || state === 'rejected' || state === 'not_taken') {
          // The receipt's own words are the reason; the generic line is only for a receipt with none.
          const reason = answer.receipt?.error
          return { kind: 'failed', words: reason ? failureMessage(reason) : outcomeMessage('Started', answer) }
        }
        return { kind: 'unknown' }
      } catch (error: unknown) {
        // A request that left and failed in a way that is not proven to be the host's own refusal may
        // have been taken, so it is no more known than one that got no answer. A failure that came
        // through the boundary is a refusal, unless its own word is that the outcome is unknown; one
        // that did not (a thrown or page-made error) is of unknown outcome.
        // Known limit: the boundary's mark proves only that this phone's native side answered. A failure
        // of that side itself after the request left the phone reads as a refusal here, and the person may
        // start again though the computer may have started the session. The cure is on the native side:
        // its error has to say whether it is the computer's own answer and whether the request had left
        // the phone.
        if (sent && !(cameThroughBoundary(error) && !leavesOutcomeUnknown(error))) return { kind: 'unknown' }
        // Nothing was sent, and the failure is not the boundary's: a throw of the page's own code (a read
        // that holds nothing, parameters that could not be made). The sheet says it in its own words, and
        // never in an engine's.
        if (!sent && !cameThroughBoundary(error)) return { kind: 'failed', words: FAILED_WORDS }
        return { kind: 'failed', words: failureMessage(error) }
      }
    }

    // Whether no request left and the connection is no longer the one the sheet was opened under.
    const changedBeforeSending = (): boolean => !sent && !sameConnection(under, now.current)

    // What the outcome does. Where the person is still here the sheet and the screen answer it; where
    // they have left, nothing on the screen moves, and one passing message says what happened.
    const apply = (outcome: Outcome, present: boolean): void => {
      switch (outcome.kind) {
        case 'left':
          // The sheet closed before the request left, and nothing was sent. That is said once: with its
          // reason where the connection changed, and in two words where the person left by Back after
          // pressing Start. A person who never pressed Start has no request that could be left, and
          // hears nothing.
          if (changedBeforeSending()) say(NOT_STARTED_CHANGED, 'danger')
          else say(NOT_STARTED_LEFT, 'neutral')
          return
        case 'started':
          if (present) {
            onClose()
            onStarted(outcome.sessionId, outcome.number, outcome.environmentId, outcome.differentFolder)
            if (outcome.windowFailed) say(NO_WINDOW, 'danger')
          } else {
            const done = `Session ${outcome.number} started.`
            if (outcome.windowFailed) say(`${done} ${NO_WINDOW}`, 'danger')
            else say(done, 'success')
          }
          return
        case 'failed':
          if (present) setFailure({ detail: outcome.words })
          // Nothing left, and the computer in use is not the one the sheet was opened for: whatever
          // failed (the first read, or the wait for it) was about the one it was opened for, so one
          // message says the connection changed.
          else if (changedBeforeSending()) say(NOT_STARTED_CHANGED, 'danger')
          else say(outcome.words, 'danger')
          return
        case 'unknown': {
          if (present) onClose()
          const list = currentList.current
          const same = list !== null && sameConnection(under, list.connection)
          // The original list always refreshes. A replacement can answer only for the same computer.
          if (list && (same || list.reload === onUnknown)) list.reload()
          say(same ? NOT_KNOWN : NOT_KNOWN_ELSEWHERE, 'neutral')
          return
        }
      }
    }

    // The press ends when its outcome is known or when the wait is given up, and ends only its own.
    const release = (): void => {
      if (presses.current !== press) return
      pressed.current = false
      setStarting(false)
    }

    void (async () => {
      const work = settle()
      let timer: ReturnType<typeof setTimeout> | undefined
      const bound = new Promise<'bound'>((resolve) => {
        timer = setTimeout(() => {
          resolve('bound')
        }, ANSWER_BOUND_MS)
      })
      const first = await Promise.race([work, bound])
      clearTimeout(timer)
      if (first !== 'bound') {
        const present = here()
        release()
        apply(first, present)
        return
      }
      // No answer in time. A request that left is of unknown outcome; one that never left is not
      // started, and is not sent later either, since the wait is over.
      const present = here()
      const wasSent = sent
      givenUp = true
      release()
      apply(wasSent ? { kind: 'unknown' } : { kind: 'failed', words: NO_ANSWER }, present)
      // An answer that does come later is the host's word on a request that left, and no more.
      const late = await work
      if (wasSent && (late.kind === 'started' || late.kind === 'failed')) apply(late, false)
    })()
  }

  const change = (): void => {
    onClose()
    onOpenComputers()
  }

  // The sheet is dismissed by its cross, by a drag, by the escape key and by the platform's Back. While an
  // answer is out the sheet is held, so only a Back dismisses it then, and the stack commits that close
  // before it returns. The increment below ends the sitting at the dismissal itself, a moment before the
  // cleanup of the layout effect above does; no answer can come between the two, so it is a second guard
  // with no effect of its own.
  const shut = (): void => {
    sitting.current += 1
    onClose()
  }

  return (
    <Sheet
      open={open}
      title="New session"
      closeLabel="Close new session"
      returnTo={opener}
      focusWhenGone={() => {
        const current = now.current
        const button = startControl.current
        // A different computer can reuse the same button. Return to the page in that case.
        if (opened === null || opened.reference !== current.reference || !sameConnection(opened, current)) {
          return button?.closest('main') ?? null
        }
        return button
      }}
      // While the host is being asked, the sheet's own controls hold. The platform's Back still closes it,
      // and the outcome is then said in passing.
      held={starting}
      onClose={shut}
      footer={
        <div className="ns-footer">
          <CommitButton
            tone="primary"
            style={{ minBlockSize: minimumTarget(surface) }}
            disabled={starting}
            aria-busy={starting}
            aria-describedby={several ? computerId : undefined}
            guard={startGuard}
            onCommit={start}
          >
            {starting ? 'Starting…' : 'Start'}
          </CommitButton>
        </div>
      }
    >
      <div
        ref={keepFocusInView}
        className="ns-body"
        data-testid="new-session-sheet"
        data-busy={starting ? 'true' : undefined}
      >
        {failure === null ? null : <Banner tone="danger" title={NOT_STARTED} detail={failure.detail} />}

        <div className="ns-on">
          <p id={computerId} data-testid="new-session-computer">
            On {computer === null ? 'your computer' : <bdi>{computer}</bdi>}
            {several && reference !== null && computer !== null ? (
              <ComputerMark key={reference} mark={computerMark} />
            ) : null}
          </p>
          {several ? (
            <button
              type="button"
              className="ns-change"
              style={{ minBlockSize: minimumTarget(surface) }}
              disabled={starting}
              onClick={change}
            >
              Change
            </button>
          ) : null}
        </div>

        <section className="ms-group">
          <h2 className="ms-heading" id={heading}>
            Start in
          </h2>
          <div className="ms-card" role="radiogroup" aria-labelledby={heading}>
            {folders.map((path, index) => (
              <Choice
                key={path}
                ref={trackFolder}
                surface={surface}
                group={group}
                id={`${group}-${index}`}
                name={folderName(path)}
                path={{ full: path, detail: details[index] }}
                checked={selected === path}
                disabled={starting}
                onChoose={() => {
                  setChosen(path)
                }}
              />
            ))}
            <Choice
              surface={surface}
              group={group}
              id={`${group}-default`}
              name="Default folder"
              path={null}
              checked={selected === null}
              disabled={starting}
              onChoose={() => {
                setChosen(null)
              }}
            />
          </div>
        </section>

        <Group>
          <ControlRow surface={surface} title="Window on the computer" testId="new-session-window">
            <Switch
              checked={windowOpen}
              label="Window on the computer"
              disabled={starting}
              onChange={(next) => {
                setWindowOpen(next)
                writeRecord(store, WINDOW_KEY, next)
              }}
            />
          </ControlRow>
        </Group>
      </div>
    </Sheet>
  )
}
