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
 * What the program gets is for its live screen. Every act that sends the program something (an
 * input, a launch, a command of the session's composer) goes through one function, which waits for
 * the window to be back at the live screen: while it stands above, the act is sent once native code
 * has answered the move that brings it back, and where that move fails, nothing is sent.
 */

import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'

import type { ShellLaunchResult } from '@kalareach/protocol'

import type { InputCounts } from '../app/launch-surface'

import {
  failureCode,
  failureMessage,
  type ConnectionState,
  type HostError,
  type HostPort,
  type LaunchPress,
  type LaunchSurfaceReading,
  type PhoneShortcut,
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
  /** Each visit owns a different link, even when the same tab opens twice. */
  readonly currentVisit: () => symbol | null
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
  /**
   * Brings a window in the history back to the live screen, behind the moves already made. It is a
   * return like any act's: an act made while it waits is sent behind its answer, and a failed one no
   * longer waits.
   */
  readonly live: () => void
  /**
   * Whether the view can take a move now: it is attached and has not ended. It is false while a view
   * that was open attaches again, though the frame it drew is kept, and once the view has ended. It
   * decides only whether the way back to the live screen is offered: the tray's moves stay on while
   * a frame is kept (`room`), and a drag or a wheel turn is sent once the open has answered.
   */
  readonly movable: boolean
  /**
   * Runs `act`, which sends the host something for the program's live screen, once the window is
   * back at it: at once where it is, and otherwise after the return that brings it back has been
   * answered, as `dispatch` below says. `act` makes the one send and awaits nothing before it: what
   * the send needs from the host is asked before `atLive` is called. It rejects, without running
   * `act`, where the window did not come back, with a failure of the page's own
   * (`LIVE_RETURN_FAILED`), and otherwise with what `act` rejects with. For the commands of the
   * session's composer, which are no input of the view and go whether or not the view is still open
   * or holds control.
   */
  readonly atLive: <T>(act: () => Promise<T>) => Promise<T>
  /**
   * Whether the view controls the program, as the page shows it: native code's word once it has
   * answered the person's newest request, and that request's own state until then. Null before the
   * first state and once the view has ended.
   */
  readonly control: TerminalControl | null
  /**
   * Takes control: brings a window in the history back to the live screen, and asks for control. With
   * a shortcut generation the take also requires the same foreground and a free input lease.
   */
  readonly takeControl: (shortcut?: PhoneShortcut) => void
  /** Cancel the pending shortcut, or only one that predates a reported pause. */
  readonly cancelShortcut: (reason?: { beforeForeground: number } | { only: number }) => void
  /** Gives control back, and sends the program nothing more from this moment. */
  readonly lookAround: () => void
  /**
   * Sends the program a wheel turn, a key, text or a paste, under the newest take, while the view
   * controls the program; otherwise sends nothing. It goes once the window is back at the live
   * screen, as `atLive` says, and is not sent where the view is left or the take is lost meanwhile.
   * Rejects with native code's refusal, or with the page's own failure where the return failed.
   */
  readonly toProgram: (input: ProgramInput) => Promise<void>
  /**
   * The take an input would go under now: the newest, while the view controls the program under it.
   * Null while it does not, when nothing would go.
   */
  readonly controlTake: () => number | null
  /** The pending shortcut while this visit still holds its take, including through a delayed loss. */
  readonly currentShortcut: () => number | null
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
    /**
     * Presses a launch once the window is back at the live screen, as `atLive` says. It rejects
     * without a call where the view is left or the take is lost meanwhile (`LEASE_LOST`, as native
     * code says it), and with the page's own failure where the return failed.
     */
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
  readonly visit: symbol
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
  shortcut: PhoneShortcut | null
  queuedTake: ControlRequest | null
  cancelledThrough: number
  /** How many of its inputs native code has not yet answered. */
  unanswered: number
  /** Settles once the last input sent to native code is answered, whatever the answer. */
  sending: Promise<void>
  /**
   * The answer to the newest return to the live screen, whoever made it (an act that sends the
   * program something, the Live control, a take), until native code has given it: what is sent
   * meanwhile goes behind it, in the order it was made.
   */
  returning: Promise<void> | null
}

/**
 * The code of the failure that an act ends with when the window did not come back to the live
 * screen. It belongs to the page: native code never sends it, and a record that carries it says that
 * nothing was sent.
 */
export const LIVE_RETURN_FAILED = 'LIVE_RETURN_FAILED'

/** What a person reads of that failure: twelve words. */
export const LIVE_RETURN_FAILED_WORDS = 'Not sent: the terminal could not go back to the live screen.'

/** The failure of an act whose window did not come back, whatever failure the return itself gave. */
function liveReturnFailed(): HostError {
  return { code: LIVE_RETURN_FAILED, message: LIVE_RETURN_FAILED_WORDS, retry: 'transient' }
}

/** The failure of an act made through a view that has gone, or whose take is lost, as native code says it. */
function leaseLost(): HostError {
  return { code: 'LEASE_LOST', message: 'This view does not hold the terminal any more.', retry: 'no_retry' }
}

/** An act that ends with `failure`, which is data as native code's failures are, and no Error. */
function fail(failure: HostError): Promise<never> {
  // eslint-disable-next-line @typescript-eslint/prefer-promise-reject-errors -- a command's failure crosses as data
  return Promise.reject(failure)
}

/** How many returns the dispatch makes or waits for, for one act, before it sends nothing. */
const MOST_RETURNS = 3

/** What an act made through this view needs to be still true when the window is back. */
interface Needs<T> {
  /** Only a pending phone launch can outdate a delayed permission report. */
  readonly shortcut: number | null
  /** The take the act was made under, or null where it is made under none. */
  readonly take: number | null
  /** The answer where the view has gone or the take is lost: the act is not made. */
  readonly lost: () => Promise<T>
}

/**
 * Sends an input once every input the opening sent before it is answered: at once when
 * none waits, so an input goes as soon as the person makes it.
 */
function inTurn(open: Opening, send: () => Promise<void>): Promise<void> {
  const answer = open.unanswered === 0 ? send() : open.sending.then(send)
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
  mayControl: (pendingShortcut: number | null) => boolean,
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
      visit: Symbol(),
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
      shortcut: null,
      queuedTake: null,
      cancelledThrough: 0,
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

  const currentVisit = useCallback(() => {
    const open = opening.current
    return open && !open.ended ? open.visit : null
  }, [])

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

  /**
   * Sends one return to the live screen and records it as the return on its way, whoever asks for
   * it: the Live control, a take, or an act that sends the program something. What is made while it
   * waits goes behind its answer (`returning`). A return whose call fails is taken out of the
   * waiting moves in every case: native code moved nothing, so it no longer stands for a window
   * that is back, and the next act brings the window back again.
   */
  const returnTo = useCallback(
    (open: Opening, view: TerminalView): Promise<void> => {
      const answer = send(open, view, (number) => ({ number, live: true }))
      const made = open.number
      open.liveNumber = made
      open.returning = answer
      const answered = () => {
        if (open.returning === answer) open.returning = null
      }
      void answer.then(answered, () => {
        answered()
        if (opening.current !== open) return
        if (open.liveNumber === made) open.liveNumber = null
        keepMoves(
          open,
          open.pending.filter((move) => move.number !== made)
        )
      })
      return answer
    },
    [send, keepMoves]
  )

  const live = useCallback(() => {
    const open = opening.current
    if (open?.view == null || open.ended) return
    void returnTo(open, open.view)
  }, [returnTo])

  /**
   * Whether an act made now waits for a return: the window stands above the live screen once the
   * moves made are applied, or a return is on its way. A view that is not attached has no window to
   * move, and one that has ended has no live screen to return to, in any position of its window.
   */
  const returnNeeded = useCallback((open: Opening): boolean => {
    if (open.view === null || open.ended) return false
    const shown = frameNow.current
    return open.returning !== null || (shown !== null && aboveAfter(shown, open.pending))
  }, [])

  /** The answer of the return an act made now waits for, which it makes where none is on its way. Null where none is needed. */
  const returnOn = useCallback(
    (open: Opening): Promise<void> | null => {
      const view = open.view
      if (view === null || !returnNeeded(open)) return null
      return open.returning ?? returnTo(open, view)
    },
    [returnNeeded, returnTo]
  )

  // A pending writer can hold the next input's answer. Cancellation must bypass that queue.
  const cancelShortcut = useCallback<TerminalViewing['cancelShortcut']>((reason) => {
    const open = opening.current
    if (!open?.view || open.ended || !open.shortcut) return
    if (reason && ('only' in reason
      ? open.shortcut.shortcut !== reason.only
      : open.shortcut.expected_foreground >= reason.beforeForeground)) return
    open.cancelledThrough = Math.max(open.cancelledThrough, open.shortcut.shortcut)
    open.shortcut = null
    // A take still behind another input has no native state to settle the switch.
    if (open.queuedTake === open.asked) {
      open.asked = { number: open.asked.number, take: false }
      setAskedControl({ sessionId: open.sessionId, attempt: open.attempt, asked: open.asked })
    }
    void open.view.cancelShortcut(open.cancelledThrough).catch(() => {
      // A closed view cancels its own work. The launch reports its own outcome.
    })
  }, [])

  /** Makes the person's next control request, and sends it. */
  const ask = useCallback((take: boolean, shortcut?: PhoneShortcut) => {
    const open = opening.current
    if (open?.view == null || open.ended) return
    const view = open.view
    const asked = { number: open.asked.number + 1, take }
    open.asked = asked
    setAskedControl({ sessionId: open.sessionId, attempt: open.attempt, asked })
    if (shortcut) {
      open.shortcut = shortcut
      open.queuedTake = asked
    }
    const input: TerminalInput = !take
      ? { kind: 'release', number: asked.number }
      : shortcut === undefined
        ? { kind: 'take', number: asked.number }
        : { kind: 'take', number: asked.number, only_if_free: true, ...shortcut }
    void inTurn(open, () => {
      if (open.queuedTake === asked) open.queuedTake = null
      if (shortcut && (opening.current !== open || open.ended || open.shortcut !== shortcut)) return Promise.resolve()
      return view.input(input)
    }).catch(() => {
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
    (shortcut?: PhoneShortcut) => {
      if (!shortcut) cancelShortcut()
      if (!mayNow.current(null)) return
      // Control mode shows the program's live screen: a window in the history comes back first.
      live()
      ask(true, shortcut)
    },
    [live, ask, cancelShortcut]
  )

  const lookAround = useCallback(() => {
    cancelShortcut()
    ask(false)
  }, [ask, cancelShortcut])

  const published = state?.state === 'waiting' || state?.state === 'showing' ? state.control : null
  const asked =
    askedControl?.sessionId === scope && askedControl.attempt === attempt ? askedControl.asked : NOTHING_ASKED
  const control = published === null ? null : shownControl(published, asked)
  // Kept at each commit, so no event after it reads the control before it.
  const controlNow = useRef(control)
  useLayoutEffect(() => {
    controlNow.current = control
  }, [control])

  const checkedTake = useCallback((pending: number | null): number | null => {
    const open = opening.current
    const shown = controlNow.current
    if (!mayNow.current(pending)) return null
    if (open?.view == null || open.ended || shown?.state !== 'controlling') return null
    return shown.number === open.asked.number && open.asked.take ? open.asked.number : null
  }, [])

  const controlTake = useCallback(() => checkedTake(null), [checkedTake])
  const currentShortcut = useCallback(() => {
    const pending = opening.current?.shortcut?.shortcut
    return pending !== undefined && checkedTake(pending) !== null ? pending : null
  }, [checkedTake])

  /**
   * The one function every act that sends the program something goes through: the inputs of
   * `toProgram`, a launch's press, and the commands of the session's composer (`atLive`). It holds
   * an act until the window is back at the live screen, and sends nothing where it did not come
   * back. It holds no move of the window (a drag, a wheel turn that moves it, the Live control),
   * which keeps its response, and no request for control or release of it.
   *
   * The act takes its turn among the view's acts in the order they were made: each waits on the
   * answer of the return on its way, and those answers are given in that order. At its turn it reads
   * the window: where rows above show, or a return is on its way, it makes or awaits the return.
   * After the answer it reads the window again, since a drag or a wheel turn made meanwhile can have
   * put it above once more, and returns once more; after three returns for one act it is not sent.
   * Where a return fails, whatever it failed with, nothing is sent and the act ends with a failure of
   * the page's own. Before it sends, an act made through this view makes the same two checks: the
   * opening is still this view's, and the take it was made under still holds; the composer's
   * commands are the session's and are made under neither. A view that has ended has no live screen
   * to return to, in any position of its window: the composer's commands go from it at once, as they
   * go from a view at the live screen, and the inputs and launches, which need a view that holds the
   * program, are not made.
   *
   * What it does not do, each named. A view that attaches again has no link until native code gives
   * it one, and until then it is as an ended view for the composer: its commands go with no move, even
   * where the screen kept from before shows rows above. Where an earlier input is unanswered, an input
   * waits until the earlier inputs are answered, and that wait comes after the last reading of the
   * window. A key's release is held like its press, so where its return fails the release is not sent
   * and the program can keep the key down. The take's move is sent at the live screen too, and an act
   * made until it answers waits for it. No time bound stands: a move that never answers holds every
   * act that waits for it.
   */
  const dispatch = useCallback(
    <T>(open: Opening | null, act: () => Promise<T>, needs: Needs<T> | null): Promise<T> => {
      const stands = (): boolean =>
        needs === null ||
        (open !== null && opening.current === open && (needs.take === null || checkedTake(needs.shortcut) === needs.take))
      const made = (): Promise<T> => (needs !== null && !stands() ? needs.lost() : act())
      if (open === null) return made()
      const first = returnOn(open)
      if (first === null) return made()
      const here: Opening = open
      return (async (): Promise<T> => {
        let back: Promise<void> | null = first
        for (let returns = 1; back !== null; returns += 1) {
          try {
            await back
          } catch {
            // A view that has gone, or a take that is lost, is what the act answers with: it said so
            // before the return failed, and the person is told of it as of any other.
            if (needs !== null && !stands()) return await needs.lost()
            return await fail(liveReturnFailed())
          }
          if (!returnNeeded(here)) break
          if (returns === MOST_RETURNS) return await fail(liveReturnFailed())
          back = returnOn(here)
        }
        return await made()
      })()
    },
    [checkedTake, returnNeeded, returnOn]
  )

  const atLive = useCallback(<T>(act: () => Promise<T>): Promise<T> => dispatch(opening.current, act, null), [dispatch])

  const toProgram = useCallback(
    (input: ProgramInput): Promise<void> => {
      const open = opening.current
      const take = controlTake()
      if (open?.view == null || take === null) return Promise.resolve()
      cancelShortcut()
      // The program's input is for the live screen: it is sent once the window is back there, as the
      // dispatch says. Where the window stands never changes who holds the input, so the return is
      // a move and nothing else. The input is not sent where the view is left or the take is lost
      // while the window comes back: it ends with no failure then, as it does where no take is held.
      const view = open.view
      let reached = false
      const answer: Promise<void> = dispatch(
        open,
        () => {
          reached = true
          return inTurn(open, () => view.input({ ...input, take }))
        },
        { take, shortcut: null, lost: () => Promise.resolve() }
      )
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
    [controlTake, counting, dispatch, cancelShortcut]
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
            // What the launch types is for the live screen: it is pressed through the dispatch, which
            // sends it once the window is back there, and not at all where the view is left or the
            // take is lost meanwhile. The host says that as it says it for a view that does not hold
            // the input, and the chips word it.
            press: (press: LaunchPress) => {
              const open = opening.current
              const take = controlTake()
              if (press.shortcut === undefined) {
                return dispatch(open, () => openView.launch(press), { take, shortcut: null, lost: () => fail(leaseLost()) })
              }
              if (!open || open.view !== openView || take === null || take !== press.expected_take ||
                  press.shortcut <= open.cancelledThrough) return fail(leaseLost())
              open.shortcut = press
              return dispatch(
                open,
                () => open.shortcut === press
                  ? openView.launch(press)
                  : fail({ code: 'TERMINAL_UNAVAILABLE', message: 'Start cancelled.', retry: 'no_retry' }),
                { take, shortcut: press.shortcut, lost: () => fail(leaseLost()) }
              ).finally(() => {
                if (open.shortcut === press) open.shortcut = null
              })
            }
          },
    [openView, dispatch, controlTake]
  )

  return {
    state,
    frame,
    slow: waitingOnAFrame && slowStamp === stamp,
    resize,
    again,
    openingKey: `${scope}:${attempt}`,
    currentVisit,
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
    atLive,
    control,
    takeControl,
    cancelShortcut,
    lookAround,
    toProgram,
    controlTake,
    currentShortcut,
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
