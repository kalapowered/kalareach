/**
 * One raw terminal view of a session, from the moment its pane shows until it is left.
 *
 * Native code holds the view: its link to the session, its attachment and its screen. This holds
 * what the page draws from it. Each state is kept with the view and the session it came from and
 * shown only there, so a state that arrives late for a view the page has left is never shown in
 * another. The last complete screen is kept while the view waits for the next, so a buffer switch
 * or a zoom step changes nothing on screen until the new one is whole.
 *
 * The desktop's terminal and the phone's each draw through this, so both views open, wait, end and
 * open again the same way and say the same things.
 *
 * It also keeps the moves the page made that native code has not yet said are settled, in order,
 * and draws the last frame shifted to where they will put the window (`pan.ts`). Native code says a
 * move is settled only with a screen that holds it, so the shift is dropped exactly as the frame
 * that holds the move replaces the one it was drawn over.
 *
 * And it asks for control of the program and gives it back, numbering each request in the order the
 * person makes them. Until native code has answered the newest, the page shows that request's own
 * state at once: taking control, or watching. It sends the program a wheel turn, a key, text or a
 * paste only while native code says the view controls the program under the newest take, and names
 * that take, so nothing made in one period of control is written in another. Every input of an
 * opening, its takes and releases included, goes to native code one at a time, the next once the
 * last is answered: native code takes each call as a task of its own, so two sent together could
 * reach the view in either order. An input that did not reach the program says why, until the next
 * one that does.
 *
 * What the program gets is for its live screen. While the window stands above it, every act that
 * sends the program something (an input, a launch) first brings the window back, and is sent once
 * native code has answered that move: where the move fails, nothing is sent.
 */

import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'

import type { ShellLaunchResult } from '@kalareach/protocol'

import type { InputCounts } from '../app/launch-surface'

import {
  failureCode,
  failureMessage,
  type ConnectionState,
  type HostPort,
  type LaunchPress,
  type LaunchSurfaceReading,
  type ProgramInput,
  type TerminalControl,
  type TerminalGrid,
  type TerminalInput,
  type TerminalMove,
  type TerminalNote,
  type TerminalPlace,
  type TerminalRoom,
  type TerminalScreen,
  type TerminalView,
  type TerminalViewState
} from '../host/port'
import type { KeptPlace } from '../app/state'
import { SLOW_MS } from './modes'
import { aboveAfter, replay, roomLeft, STILL, within, type Cells } from './pan'

/** What the page draws of one view. */
export interface TerminalViewing {
  /** The view's newest state, or null while it attaches. */
  readonly state: TerminalViewState | null
  /** The last complete screen of this session, kept while the view waits and after it ends. */
  readonly frame: TerminalScreen | null
  /** Whether the view has waited without a complete screen long enough to say so. */
  readonly slow: boolean
  /** Reports the page's grid. A grid equal to the one last reported sends nothing. */
  readonly resize: (grid: TerminalGrid) => void
  /** Opens the view again after it has ended. */
  readonly again: () => void
  /**
   * Which opening of which session this is. A drag or a wheel's part belongs to one, and ends
   * with it.
   */
  readonly openingKey: string
  /**
   * What native code says of the place this opening restored, when it is not the place the person
   * left; null once a move is made after it, and when none was restored.
   */
  readonly note: TerminalNote | null
  /**
   * Whether this opening was asked to restore a place and no screen has come yet: the window has
   * no frame to move, and the surface says so.
   */
  readonly restoring: boolean
  /** Where the frame is drawn from its own place: moved by the moves not yet settled. */
  readonly shift: Cells
  /** How far the window can still move each way once those moves are applied, or null with none. */
  readonly room: TerminalRoom | null
  /** Whether moves wait for the screen that settles them. */
  readonly moving: boolean
  /** Whether moves have waited long enough, without a break, to say so. */
  readonly movingSlow: boolean
  /** How far the window can move each way right now, once every unsettled move is applied. */
  readonly roomNow: () => TerminalRoom | null
  /** Moves the window by whole cells, as far as its room lets it, and says how far it asked for. */
  readonly pan: (cells: Cells) => Cells
  /** Brings a window in the history back to the live screen, behind the moves already made. */
  readonly live: () => void
  /**
   * Whether the view can take a move now: it is attached and has not ended. It is false while a view
   * that was open attaches again, though the frame it drew is kept, and once the view has ended: a
   * move made then goes nowhere, so nothing offers one.
   */
  readonly movable: boolean
  /**
   * Brings a window above the live screen back to it and says when native code has answered that
   * move, which an act that sends the program something waits for before it sends. Null where there
   * is nothing to wait for: no window above, and no return on its way. Rejects with native code's
   * refusal of the move.
   */
  readonly backToLive: () => Promise<void> | null
  /**
   * Whether the view controls the program, as the page shows it: native code's word once it has
   * answered the person's newest request, and that request's own state until then. Null before the
   * first state and once the view has ended.
   */
  readonly control: TerminalControl | null
  /**
   * Takes control: brings a window in the history back to the live screen, and asks for control. With
   * `onlyWhereFree` the take is made only where the view's own read shows no holder of the input.
   */
  readonly takeControl: (onlyWhereFree?: boolean) => void
  /** Gives control back, and sends the program nothing more from this moment. */
  readonly lookAround: () => void
  /**
   * Sends the program a wheel turn, a key, text or a paste, under the newest take, while the view
   * controls the program; otherwise sends nothing. Rejects with native code's refusal.
   */
  readonly toProgram: (input: ProgramInput) => Promise<void>
  /**
   * The take an input would go under now: the newest, while the view controls the program under it.
   * Null while it does not, when nothing would go.
   */
  readonly controlTake: () => number | null
  /**
   * Says why an input the page itself held back did not reach the program, as a refusal of native
   * code's is said.
   */
  readonly refuse: (words: string) => void
  /**
   * Why the person's last input did not reach the program, while the view still controls it under
   * the take it was made under and no press, repeat, text or paste has reached the program since;
   * null otherwise.
   */
  readonly unsent: string | null
  /**
   * The launch surface on this view's own link, the link that holds the session's input once the
   * person takes control, and a launch pressed there; null until the view is open and once it has
   * ended. The functions are the same for as long as this opening is open.
   */
  readonly launch: {
    readonly read: () => Promise<LaunchSurfaceReading>
    readonly press: (press: LaunchPress) => Promise<ShellLaunchResult>
  } | null
  /**
   * How many inputs that reach the program the person has made through this view, and how many of
   * them native code has answered. `now` is current before the page renders, so a read started in
   * the frame of an input records it; `rendered` is what the page has drawn. An input that sends
   * nothing, as a modifier pressed alone does, is not counted.
   */
  readonly inputs: { readonly now: () => InputCounts; readonly rendered: InputCounts }
  /** How many states this opening has published, which grows with each: a screen, a move, a control change. */
  readonly stamp: number
  /**
   * The promise of the newest close of a view of this hook, which settles when that close ends or fails, and a
   * settled one where no view was closed. The view's link may hold the session's input until its close ends, so a
   * read of the launch surface on another link waits for it, for one cadence at most: the computer can still name
   * the closed view as the holder for a short time.
   */
  readonly closed: () => Promise<void>
}

/** Before the person has made an input. */
const NO_INPUTS: InputCounts = { submitted: 0, settled: 0 }

/** The grid a view opens at when its surface cannot be measured yet. */
export const FALLBACK_GRID: TerminalGrid = { columns: 80, rows: 24 }

/** One opening of a view: what the page last reported, and the view once native code holds it. */
interface Opening {
  /**
   * The place native code last said the window is at, and where a return to the live screen would
   * put it: what is kept when the pane is left. It starts as the place the opening restores.
   */
  place: TerminalPlace
  /**
   * The number of the opening's return to the live screen that native code has not said is
   * settled, while there is one. What is kept then is the live place, not the window's.
   */
  liveNumber: number | null
  grid: TerminalGrid
  view: TerminalView | null
  /** Whether the page measured a grid before the view was held, which goes once it is. */
  owed: boolean
  /** The session and the attempt it opened for. */
  readonly sessionId: string
  readonly attempt: number
  /** The number of this opening's last move. */
  number: number
  /** Its moves native code has not yet said are settled, in order. */
  pending: TerminalMove[]
  /** When its moves began to wait without a break, while any wait. */
  since: number | null
  /**
   * Whether the view has ended, by native code's word or because its open was refused: nothing
   * settles a move made after that, and the page opens it again when the host connection returns.
   */
  ended: boolean
  /** The person's newest control request: its number, and whether it takes control. */
  asked: ControlRequest
  /** How many of its inputs native code has not yet answered. */
  unanswered: number
  /** Settles once the last input sent to native code is answered, whatever the answer. */
  sending: Promise<void>
  /**
   * The answer to the return to the live screen that an act sending the program something began,
   * until native code has given it: what is sent meanwhile goes behind it, in the order it was made.
   */
  returning: Promise<void> | null
}

/**
 * Sends `input` to `view` once every input the opening sent before it is answered: at once when
 * none waits, so an input goes as soon as the person makes it.
 */
function inTurn(open: Opening, view: TerminalView, input: TerminalInput): Promise<void> {
  const answer = open.unanswered === 0 ? view.input(input) : open.sending.then(() => view.input(input))
  open.unanswered += 1
  open.sending = answer.then(
    () => {
      open.unanswered -= 1
    },
    () => {
      open.unanswered -= 1
    }
  )
  return answer
}

/** One of the person's requests for control, numbered in the order they made them. */
interface ControlRequest {
  readonly number: number
  readonly take: boolean
}

/** Before the person has asked for anything: watching. */
const NOTHING_ASKED: ControlRequest = { number: 0, take: false }

/**
 * What the page shows of control: native code's word once it names the person's newest request, and
 * that request's own state until then.
 */
function shownControl(published: TerminalControl, asked: ControlRequest): TerminalControl {
  if (published.number >= asked.number) return published
  return { number: asked.number, state: asked.take ? 'taking' : 'watching', ended: null }
}

/** No moves waiting. */
const NO_MOVES: readonly TerminalMove[] = []

function sameGrid(one: TerminalGrid, other: TerminalGrid): boolean {
  return one.columns === other.columns && one.rows === other.rows
}

/**
 * Opens a view of `sessionId` at the grid `measure` gives, while `showing` holds, and closes it when
 * the pane is left, the session changes or the port does.
 *
 * Over a host this device is paired with the view belongs to the screen's opening, which `token`
 * names: the host attaches it on a connection of its own under the grant the screen runs under,
 * and it ends with the opening. A different opening is a different view.
 */
export function useTerminalView(
  port: HostPort,
  sessionId: string,
  measure: () => TerminalGrid,
  showing = true,
  token: string | undefined = undefined,
  mayControl = true,
  kept: KeptPlace
): TerminalViewing {
  // What a view's state belongs to: the session, and under a paired host the opening it runs under.
  // The last frame, the moves waiting and the control asked for are an opening's: another opening of
  // the session, under another grant, starts from nothing.
  const scope = token === undefined ? sessionId : `${sessionId}#${token}`
  const [attempt, setAttempt] = useState(0)
  // Each state with the opening it came from: the session and the attempt.
  const [held, setHeld] = useState<{
    readonly sessionId: string
    readonly attempt: number
    readonly stamp: number
    readonly state: TerminalViewState
  } | null>(null)
  const [framed, setFramed] = useState<{
    readonly sessionId: string
    readonly screen: TerminalScreen
  } | null>(null)
  const [slowStamp, setSlowStamp] = useState(0)
  // The view of the opening that is open, once native code has answered the open.
  const [opened, setOpened] = useState<{
    readonly scope: string
    readonly attempt: number
    readonly view: TerminalView
  } | null>(null)
  const stamps = useRef(0)
  // The inputs the person has made, and those native code has answered, across the openings of
  // this hook: kept in a ref as well, so a read started before the page renders sees them.
  const typed = useRef<InputCounts>(NO_INPUTS)
  const [typedRendered, setTypedRendered] = useState<InputCounts>(NO_INPUTS)
  const counting = useCallback((change: (counts: InputCounts) => InputCounts) => {
    typed.current = change(typed.current)
    setTypedRendered(typed.current)
  }, [])
  const inputs = useMemo(
    () => ({ now: () => typed.current, rendered: typedRendered }),
    [typedRendered]
  )
  const opening = useRef<Opening | null>(null)
  // The newest close of a view of this hook, kept as a promise that settles whether the close ends or fails.
  const lastClose = useRef<Promise<void>>(Promise.resolve())
  const closed = useCallback(() => lastClose.current, [])
  const measuring = useRef(measure)
  useEffect(() => {
    measuring.current = measure
  }, [measure])
  // The moves waiting for their screen, with the opening they belong to and when they began to
  // wait without a break; the list itself lives with its opening.
  const [waitingMoves, setWaitingMoves] = useState<{
    readonly sessionId: string
    readonly attempt: number
    readonly moves: readonly TerminalMove[]
    readonly since: number | null
  } | null>(null)
  const [movingSlowSince, setMovingSlowSince] = useState<number | null>(null)
  // The opening that has shown a screen or ended, which is then no longer waiting for its place.
  const [settledOpening, setSettledOpening] = useState<{
    readonly sessionId: string
    readonly attempt: number
  } | null>(null)
  // The opening that was asked to restore a place: set by the opening itself, from the place it
  // read, so it never disagrees with what the open call carried.
  const [restoreOpening, setRestoreOpening] = useState<{
    readonly sessionId: string
    readonly attempt: number
  } | null>(null)
  // The person's newest control request, with the opening it belongs to.
  const [askedControl, setAskedControl] = useState<{
    readonly sessionId: string
    readonly attempt: number
    readonly asked: ControlRequest
  } | null>(null)
  // Why the person's last input did not reach the program, with the opening and the take it was
  // made under.
  const [unsentInput, setUnsentInput] = useState<{
    readonly sessionId: string
    readonly attempt: number
    readonly take: number
    readonly words: string
  } | null>(null)
  const ownMoves = waitingMoves?.sessionId === scope && waitingMoves.attempt === attempt
  const pending = ownMoves ? waitingMoves.moves : NO_MOVES
  const movingSince = ownMoves ? waitingMoves.since : null

  const state = held?.sessionId === scope && held.attempt === attempt ? held.state : null
  const stamp = held?.sessionId === scope && held.attempt === attempt ? held.stamp : 0
  const frame = framed?.sessionId === scope ? framed.screen : null
  const frameNow = useRef(frame)
  useEffect(() => {
    frameNow.current = frame
  }, [frame])

  /** Keeps `moves` as the opening's waiting moves, and when they began to wait without a break. */
  const keepMoves = useCallback((open: Opening, moves: TerminalMove[]) => {
    open.since = moves.length === 0 ? null : open.pending.length === 0 ? Date.now() : open.since
    open.pending = moves
    setWaitingMoves({ sessionId: open.sessionId, attempt: open.attempt, moves, since: open.since })
  }, [])

  useEffect(() => {
    if (!showing) return
    let current = true
    // Read once: the place the pane was left at is this opening's to restore, and nothing it does
    // until it has a screen is a reason to ask for another.
    const began = kept.begin()
    const restored = began.place
    // eslint-disable-next-line react-hooks/set-state-in-effect -- the opening's own flag, set once from the place it read
    setRestoreOpening(restored?.anchor != null ? { sessionId: scope, attempt } : null)
    const open: Opening = {
      place: restored ?? { anchor: null, live: null },
      liveNumber: null,
      grid: measuring.current(),
      view: null,
      owed: false,
      sessionId: scope,
      attempt,
      number: 0,
      pending: [],
      since: null,
      ended: false,
      asked: NOTHING_ASKED,
      unanswered: 0,
      sending: Promise.resolve(),
      returning: null
    }
    opening.current = open
    port
      .openTerminalView(
        sessionId,
        open.grid,
        (next) => {
          if (!current) return
          stamps.current += 1
          setHeld({ sessionId: scope, attempt, stamp: stamps.current, state: next })
          if (next.state === 'showing') {
            // Held at once as well, so a move made before the next render measures from this frame.
            frameNow.current = next.screen
            setFramed({ sessionId: scope, screen: next.screen })
            open.place = { anchor: next.anchor, live: next.live }
          }
          if (next.state !== 'waiting') setSettledOpening({ sessionId: scope, attempt })
          // A return to the live screen is no longer unsettled once native code says it is settled;
          // an end does not say so.
          if (next.state !== 'ended' && open.liveNumber !== null && Number(next.settled) >= open.liveNumber) {
            open.liveNumber = null
          }
          // What native code has settled goes, with the frame that holds it; an end settles all, and
          // the view takes no move after it.
          if (next.state === 'ended') open.ended = true
          const settled = next.state === 'ended' ? Infinity : Number(next.settled)
          const left = open.pending.filter((move) => move.number > settled)
          if (left.length !== open.pending.length) keepMoves(open, left)
        },
        token,
        restored?.anchor ?? null
      )
      .then(
        (view) => {
          if (!current) {
            lastClose.current = settledClose(view)
            return
          }
          open.view = view
          setOpened({ scope, attempt, view })
          if (open.owed) void view.resize(open.grid)
        },
        (failure: unknown) => {
          if (!current) return
          open.ended = true
          // A refused open ends the wait for the place as an ended channel does.
          setSettledOpening({ sessionId: scope, attempt })
          stamps.current += 1
          setHeld({
            sessionId: scope,
            attempt,
            stamp: stamps.current,
            state: { state: 'ended', reason: failureMessage(failure) }
          })
        }
      )
    return () => {
      current = false
      if (opening.current === open) opening.current = null
      // A view still opening is closed when its open answers, above.
      if (open.view !== null) lastClose.current = settledClose(open.view)
      // What is kept for the next opening of this session: the place the window was last said to be
      // at, or, when the person asked for the live screen and native code has not settled it, the
      // live place. Through the opening this effect began, never through a render's: a pane
      // that changed session has already rendered the next one. A frame left from before a live
      // that was never settled is not the place that is kept, so the next opening draws none.
      const where = open.liveNumber !== null ? open.place.live : open.place.anchor
      began.keep(where === null ? null : { anchor: where, live: open.liveNumber !== null ? where : open.place.live })
      if (open.liveNumber !== null) {
        setFramed(null)
        frameNow.current = null
      }
      setSettledOpening(null)
      setRestoreOpening(null)
      // What this opening said ends with it: the next one starts from attaching. Its last frame is
      // kept, as the session's, until the next one has a screen of its own. Its moves go with it:
      // native code closed the view that would have settled them. Its control goes too: the next
      // opening starts watching.
      setHeld(null)
      setOpened(null)
      setWaitingMoves(null)
      setAskedControl(null)
      setUnsentInput(null)
    }
  }, [port, sessionId, scope, attempt, showing, keepMoves, token, kept])

  const resize = useCallback((grid: TerminalGrid) => {
    const open = opening.current
    if (open === null || sameGrid(open.grid, grid)) return
    open.grid = grid
    if (open.view === null) {
      open.owed = true
      return
    }
    void open.view.resize(grid)
  }, [])

  const again = useCallback(() => {
    setAttempt((count) => count + 1)
  }, [])

  /**
   * Sends one move as the opening's next, and keeps it until native code says it is settled. Gives
   * the call's answer: a caller that waits on it sees a refusal, and one that does not sees none.
   */
  const send = useCallback((open: Opening, view: TerminalView, move: (number: number) => TerminalMove): Promise<void> => {
    open.number += 1
    const made = move(open.number)
    keepMoves(open, [...open.pending, made])
    const answer = view.move(made)
    void answer.catch(() => {
      // A failed call is a view that has gone; its end settles every move.
    })
    return answer
  }, [keepMoves])

  const pan = useCallback(
    (cells: Cells): Cells => {
      const open = opening.current
      const shown = frameNow.current
      if (open?.view == null || open.ended || shown === null) return STILL
      const asked = within(cells, roomLeft(shown, open.pending))
      if (asked.across === 0 && asked.down === 0) return STILL
      void send(open, open.view, (number) => ({ number, across: asked.across, down: asked.down }))
      return asked
    },
    [send]
  )

  const roomNow = useCallback((): TerminalRoom | null => {
    const open = opening.current
    const shown = frameNow.current
    return open === null || open.ended || shown === null ? null : roomLeft(shown, open.pending)
  }, [])

  const live = useCallback(() => {
    const open = opening.current
    if (open?.view == null || open.ended) return
    void send(open, open.view, (number) => ({ number, live: true }))
    open.liveNumber = open.number
  }, [send])

  const backToLive = useCallback((): Promise<void> | null => {
    const open = opening.current
    if (open?.view == null || open.ended) return null
    // A return already on its way: what follows goes behind its answer, in the order it was made.
    if (open.returning !== null) return open.returning
    const shown = frameNow.current
    if (shown === null || !aboveAfter(shown, open.pending)) return null
    const answer = send(open, open.view, (number) => ({ number, live: true }))
    const made = open.number
    open.liveNumber = made
    open.returning = answer
    const answered = () => {
      if (open.returning === answer) open.returning = null
    }
    void answer.then(answered, () => {
      answered()
      // A move native code refused moved nothing: it no longer stands for a window that is back, so
      // the next act that sends the program something brings the window back again.
      if (opening.current !== open) return
      if (open.liveNumber === made) open.liveNumber = null
      keepMoves(
        open,
        open.pending.filter((move) => move.number !== made)
      )
    })
    return answer
  }, [send, keepMoves])

  /** Makes the person's next control request, and sends it. */
  const ask = useCallback((take: boolean, onlyWhereFree = false) => {
    const open = opening.current
    if (open?.view == null || open.ended) return
    const asked = { number: open.asked.number + 1, take }
    open.asked = asked
    setAskedControl({ sessionId: open.sessionId, attempt: open.attempt, asked })
    const input: TerminalInput = take
      ? { kind: 'take', number: asked.number, ...(onlyWhereFree ? { only_if_free: true as const } : {}) }
      : { kind: 'release', number: asked.number }
    void inTurn(open, open.view, input).catch(() => {
      // A failed call is a view that has gone; its end says so.
    })
  }, [])

  // Whether the opening this view runs under lets the person take and use control now, kept at each
  // commit: a lease taken before the rights went is not used after.
  const mayNow = useRef(mayControl)
  useLayoutEffect(() => {
    mayNow.current = mayControl
  }, [mayControl])

  const takeControl = useCallback(
    (onlyWhereFree = false) => {
      if (!mayNow.current) return
      // Control mode shows the program's live screen: a window in the history comes back first.
      live()
      ask(true, onlyWhereFree === true)
    },
    [live, ask]
  )

  const lookAround = useCallback(() => {
    ask(false)
  }, [ask])

  const published = state?.state === 'waiting' || state?.state === 'showing' ? state.control : null
  const asked =
    askedControl?.sessionId === scope && askedControl.attempt === attempt ? askedControl.asked : NOTHING_ASKED
  const control = published === null ? null : shownControl(published, asked)
  // Kept at each commit, so no event after it reads the control before it.
  const controlNow = useRef(control)
  useLayoutEffect(() => {
    controlNow.current = control
  }, [control])

  const controlTake = useCallback((): number | null => {
    const open = opening.current
    const shown = controlNow.current
    if (!mayNow.current) return null
    if (open?.view == null || open.ended || shown?.state !== 'controlling') return null
    return shown.number === open.asked.number && open.asked.take ? open.asked.number : null
  }, [])

  const toProgram = useCallback(
    (input: ProgramInput): Promise<void> => {
      const open = opening.current
      const take = controlTake()
      if (open?.view == null || take === null) return Promise.resolve()
      // The program's input is for the live screen: a window above it comes back first, once, behind
      // the moves already made, and the input is sent once native code has answered that move. Where
      // the window stands never changes who holds the input, so the return is a move and nothing
      // else. The input is not sent where the move fails, nor where the control it was made under
      // has gone while the window came back.
      const view = open.view
      const back = backToLive()
      let reached = true
      const answer: Promise<void> =
        back === null
          ? inTurn(open, view, { ...input, take })
          : back.then(() => {
              if (opening.current !== open || controlTake() !== take) {
                reached = false
                return undefined
              }
              return inTurn(open, view, { ...input, take })
            })
      counting((counts) => ({ ...counts, submitted: counts.submitted + 1 }))
      const answered = () => {
        counting((counts) => ({ ...counts, settled: counts.settled + 1 }))
      }
      answer.then(answered, answered)
      // An input that reaches the program ends the words of one that did not. Native code writes a
      // press, a repeat, text and a paste whenever it takes them; it can take a release or a wheel
      // turn and write nothing, as for the release of a press it refused, so neither ends them. A
      // refusal of control that has just ended is said by the view's own state; any other refusal
      // says why here.
      const writes = input.kind === 'text' || input.kind === 'paste' || (input.kind === 'key' && input.event !== 'release')
      answer.then(
        () => {
          if (!writes || !reached) return
          setUnsentInput((current) =>
            current?.sessionId === open.sessionId && current.attempt === open.attempt ? null : current
          )
        },
        (failure: unknown) => {
          if (failureCode(failure) === 'LEASE_LOST') return
          setUnsentInput({
            sessionId: open.sessionId,
            attempt: open.attempt,
            take,
            words: failureMessage(failure)
          })
        }
      )
      return answer
    },
    [controlTake, counting, backToLive]
  )

  const refuse = useCallback(
    (words: string) => {
      const open = opening.current
      const take = controlTake()
      if (open === null || take === null) return
      setUnsentInput({ sessionId: open.sessionId, attempt: open.attempt, take, words })
    },
    [controlTake]
  )

  const unsent =
    unsentInput !== null &&
    unsentInput.sessionId === scope &&
    unsentInput.attempt === attempt &&
    control?.state === 'controlling' &&
    control.number === unsentInput.take
      ? unsentInput.words
      : null

  // Moves that wait say so only once they have waited a moment without a break: a state that
  // arrives meanwhile does not start the wait again.
  const moving = pending.length > 0
  useEffect(() => {
    if (movingSince === null) return
    const timer = setTimeout(
      () => {
        setMovingSlowSince(movingSince)
      },
      Math.max(0, movingSince + SLOW_MS - Date.now())
    )
    return () => {
      clearTimeout(timer)
    }
  }, [movingSince])

  // A view that has ended opens again when the page hears the host connection come back. A view
  // that is attached is left alone: its link to the session does not go through that connection.
  // The opening records its end when it is published, not when the page has drawn it, so a
  // connection that returns in between is not lost.
  useEffect(() => {
    let stopped = false
    let stop: (() => void) | null = null
    const reopen = (connection: ConnectionState): void => {
      if (connection.connected && opening.current?.ended === true) setAttempt((count) => count + 1)
    }
    void port.onConnection(reopen).then(
      (unlisten) => {
        if (stopped) {
          unlisten()
          return
        }
        stop = unlisten
        // The registration is told only of changes after the state it found. The connection may have
        // come back before it was complete, while the view's open was failing, so the state it
        // found is looked at once here.
        const found = port.connectionLatest()
        if (found !== null) reopen(found)
      },
      () => undefined
    )
    return () => {
      stopped = true
      stop?.()
    }
  }, [port])

  // Between a reset and the next complete screen the last frame stays as drawn, and the view says
  // it is waiting only once it has waited a moment: a buffer switch or a zoom step would otherwise
  // flicker a line of words in and out.
  const waitingOnAFrame = state?.state === 'waiting' && frame !== null
  useEffect(() => {
    if (!waitingOnAFrame) return
    const timer = setTimeout(() => {
      setSlowStamp(stamp)
    }, SLOW_MS)
    return () => {
      clearTimeout(timer)
    }
  }, [waitingOnAFrame, stamp])

  // The open is answered before native code attaches, and a view that is not attached yet has no
  // link to read or press on: it is the view's first state that says it is.
  const openView =
    opened?.scope === scope && opened.attempt === attempt && state !== null && state.state !== 'ended'
      ? opened.view
      : null
  const launch = useMemo(
    () =>
      openView === null
        ? null
        : {
            read: () => openView.launchSurface(),
            // A window above the live screen comes back first, and the launch is pressed once native
            // code has answered that move: what the launch types is for the live screen.
            press: (press: LaunchPress) => {
              const back = backToLive()
              return back === null ? openView.launch(press) : back.then(() => openView.launch(press))
            }
          },
    [openView, backToLive]
  )

  return {
    state,
    frame,
    slow: waitingOnAFrame && slowStamp === stamp,
    resize,
    again,
    openingKey: `${scope}:${attempt}`,
    note: state?.state === 'showing' ? state.note : null,
    restoring:
      restoreOpening?.sessionId === scope &&
      restoreOpening.attempt === attempt &&
      !(settledOpening?.sessionId === scope && settledOpening.attempt === attempt),
    shift: frame === null ? STILL : replay(frame, pending),
    room: frame === null || state?.state === 'ended' ? null : roomLeft(frame, pending),
    moving,
    movingSlow: moving && movingSince !== null && movingSlowSince === movingSince,
    roomNow,
    pan,
    live,
    movable: openView !== null,
    backToLive,
    control,
    takeControl,
    lookAround,
    toProgram,
    controlTake,
    refuse,
    unsent,
    launch,
    inputs,
    stamp,
    closed
  }
}

/** The close of `view` as a promise that settles when the close ends or fails: nothing waits on a failure. */
function settledClose(view: TerminalView): Promise<void> {
  return view.close().then(
    () => undefined,
    () => undefined
  )
}
