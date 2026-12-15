/**
 * The phone's composer presses: Stop never takes a press that was meant for Send, a long press
 * owns its whole press, and a panel never comes back by itself or crosses a session (KR-REQ-13.12).
 *
 * The cases that need a moment to pass fake `setTimeout` and `clearTimeout` only, and move them by
 * hand: nothing here waits on the clock. A case under fake timers uses `fireEvent` and these
 * helpers, never `waitFor` or the user-event library, which wait on a timer of their own.
 */

import { useRef, useState, type ReactNode } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { GUARD_WAIT_MS, useCompositionGuard } from '../../src/mobile/session/composition-guard'
import { LONG_PRESS_MS, useLongPress } from '../../src/mobile/session/long-press'
import { AttachControl } from '../../src/mobile/session/AttachControl'
import { SendControl, createPressRecord, type DroppedPress, type PressRecord, type Role, type SendAction } from '../../src/mobile/session/SendControl'
import { CLICK_WAIT_MS, SETTLE_MS } from '../../src/mobile/session/settle'
import { MobileSession } from '../../src/mobile/views/MobileSession'
import { useLifecycle } from '../../src/mobile/useLifecycle'

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
// The build session's agent offers neither Steer nor Queue, and runs no turn: nothing stands behind Send.
const SESSION_BUILD = '8a7b6c50-22bb-4c3d-8e4f-000000000102'
// A share under which the main session is opened again: the same session, a new opening.
const GRANT = '5d0e2a40-77aa-4b2c-9d3e-000000000901'
// The most that a case waits for a sheet's leave to end, which gives the focus back.
const LEAVE_MS = 3000

type Host = ReturnType<typeof fakeHost>

function OnSession({
  sessionId,
  grantId = null
}: {
  readonly sessionId: string
  readonly grantId?: string | null
}): ReactNode {
  const lifecycle = useLifecycle(null)
  return (
    <MobileSession
      sessionId={sessionId}
      grantId={grantId}
      surface="ios"
      lifecycle={lifecycle}
      connected={true}
      onBack={() => undefined}
    />
  )
}

afterEach(() => {
  vi.useRealTimers()
  cleanup()
})

/** What reached the host's port from the composer, in order. */
interface Seen {
  readonly submitted: string[]
  readonly interrupted: string[]
}

/** Opens a session once its composer is there; the main session once its conversation has been read. */
async function open(
  prepare: (host: Host) => void = () => undefined,
  sessionId: string = SESSION_MAIN
): Promise<{
  host: Host
  seen: Seen
  person: ReturnType<typeof userEvent.setup>
  /** Shows another session, or the same one under another opening, in the same screen: no new mount. */
  rerender: (sessionId: string, grantId?: string | null) => void
}> {
  const host = fakeHost()
  prepare(host)
  const seen: Seen = { submitted: [], interrupted: [] }
  const port: Host['port'] = {
    ...host.port,
    composerSubmit: (params, opening, supersedes, mark) => {
      seen.submitted.push(params.text ?? '')
      return host.port.composerSubmit(params, opening, supersedes, mark)
    },
    composerInterrupt: (params, opening) => {
      seen.interrupted.push(params.turn_id)
      return host.port.composerInterrupt(params, opening)
    }
  }
  const person = userEvent.setup()
  const under = (id: string, grantId: string | null = null) => (
    <AppProvider port={port}>
      <OnSession sessionId={id} grantId={grantId} />
    </AppProvider>
  )
  const view = render(under(sessionId))
  if (sessionId === SESSION_MAIN) await screen.findByText('Looking into why the reconnect test is flaky.')
  else await screen.findByLabelText('Message this session')
  return {
    host,
    seen,
    person,
    rerender: (next, grantId = null) => {
      view.rerender(under(next, grantId))
    }
  }
}

const FINGER = { pointerId: 1, isPrimary: true, pointerType: 'touch', clientX: 10, clientY: 10 } as const
// A page with no layout has every box at the origin: a finger at ON stands on a control, one at OFF does not.
const ON = { ...FINGER, clientX: 0, clientY: 0 } as const
const OFF = { ...FINGER, clientX: 300, clientY: 300 } as const
const MORE = { name: 'More ways to send' }

/** A click that carries the type and the id of the pointer that made it, as an engine does that makes clicks pointer events. */
function clickBy(pointerType: string, pointerId: number, detail = 1): MouseEvent {
  const click = new MouseEvent('click', { bubbles: true, cancelable: true, detail })
  Object.defineProperties(click, { pointerType: { value: pointerType }, pointerId: { value: pointerId } })
  return click
}

/** A finger that rests on `target` and lifts again, and the click that the browser makes of it. */
function tap(target: Element): void {
  fireEvent.pointerDown(target, FINGER)
  fireEvent.pointerUp(target, FINGER)
  fireEvent.click(target, { detail: 1 })
}

/** Moves fake time on, a millisecond at a time, until `done` holds or `limit` milliseconds have passed. */
async function until(done: () => boolean, limit = 100): Promise<void> {
  for (let turn = 0; turn < limit && !done(); turn += 1) {
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1)
    })
  }
}

/** Lets what a press started run to its end, in at most `limit` milliseconds of fake time. */
async function turns(limit: number): Promise<void> {
  for (let turn = 0; turn < limit; turn += 1) {
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1)
    })
  }
}

const stopShown = () => screen.queryByTestId('composer-interrupt') !== null

/** Lets the settle time of a control that has just taken the place pass, in real time. */
async function settled(): Promise<void> {
  await act(async () => {
    await new Promise<void>((done) => setTimeout(done, SETTLE_MS + 50))
  })
}

/** Lets what a press started run to its end in real time; a press that commits nothing has nothing to wait for. */
async function quiet(): Promise<void> {
  await act(async () => {
    await new Promise<void>((done) => setTimeout(done, 20))
  })
}

const DROPPED = 'That press did nothing: the button had just changed.'

describe("an edit while Send is held", () => {
  for (const undo of [false, true]) {
    it(undo ? 'keeps the press cancelled if the edit is undone' : 'requires a fresh press for the edited text', async () => {
      const { seen, person } = await open()
      const field = screen.getByLabelText('Message this session')
      await person.type(field, 'Review the file')
      await settled()
      const send = screen.getByRole('button', { name: 'Send' })
      fireEvent.pointerDown(send, FINGER)
      expect(field).toHaveFocus()
      await person.keyboard('s')
      expect(field).toHaveValue('Review the files')
      if (undo) await person.keyboard('{Backspace}')
      const text = undo ? 'Review the file' : 'Review the files'
      expect(field).toHaveValue(text)
      expect(send).toBeEnabled()
      fireEvent.pointerUp(send, FINGER)
      fireEvent.click(send, { detail: 1 })
      await quiet()
      expect(seen.submitted, 'A held Send must not submit after an edit').toEqual([])
      expect(field).toHaveValue(text)
      expect(screen.getByTestId('press-dropped')).toHaveTextContent('The draft changed, so this press sent nothing.')

      tap(send)
      await waitFor(() => { expect(field).toHaveValue('') })
      expect(seen.submitted).toEqual([text])
      expect(seen.interrupted).toEqual([])
    })
  }

  it('sends the marked text once when composition ends without changing it', async () => {
    const { seen } = await open()
    const field = screen.getByLabelText<HTMLTextAreaElement>('Message this session')
    field.focus()
    fireEvent.compositionStart(field, { data: '' })
    fireEvent.change(field, { target: { value: 'はい' } })
    field.setSelectionRange(2, 2)
    fireEvent.compositionUpdate(field, { data: 'はい' })
    const send = screen.getByRole('button', { name: 'Send' })
    fireEvent.pointerDown(send, FINGER)
    fireEvent.compositionEnd(field, { data: 'はい' })
    fireEvent.pointerUp(send, FINGER)
    fireEvent.click(send, { detail: 1 })
    await waitFor(() => { expect(field).toHaveValue('') })
    expect(seen.submitted).toEqual(['はい'])
    expect(seen.interrupted).toEqual([])
  })
})

describe("the phone's Stop beside Send", () => {
  it('ignores the second tap of a double tap, says so, and interrupts once after the settle time', async () => {
    const { seen, person } = await open()
    await person.type(screen.getByLabelText('Message this session'), 'ls')

    // The host takes the text while the turn runs, the field empties, and Stop stands in Send's place.
    tap(screen.getByRole('button', { name: 'Send' }))
    const stop = await screen.findByTestId('composer-interrupt')
    tap(stop)
    await quiet()
    expect(seen.interrupted).toEqual([])
    expect(screen.getByTestId('press-dropped').textContent).toBe(DROPPED)

    await settled()
    tap(stop)
    await waitFor(() => {
      expect(seen.interrupted).toHaveLength(1)
    })
    expect(screen.getByTestId('press-dropped').textContent).toBe('')
  })

  it('announces each dropped press, two of one kind in a row, as words that the status draws anew', async () => {
    const { seen, person } = await open()
    await person.type(screen.getByLabelText('Message this session'), 'ls')
    tap(screen.getByRole('button', { name: 'Send' }))
    const stop = await screen.findByTestId('composer-interrupt')
    const status = screen.getByTestId('press-dropped')
    const added: string[] = []
    const watch = new MutationObserver((records) => {
      for (const record of records) {
        for (const node of Array.from(record.addedNodes)) added.push(node.textContent ?? '')
      }
    })
    watch.observe(status, { childList: true })

    // Two taps inside the settle time of Stop: a screen reader says a live region's new nodes, not an equal text.
    tap(stop)
    await quiet()
    tap(stop)
    await quiet()
    watch.disconnect()
    expect(added).toEqual([DROPPED, DROPPED])
    expect(seen.interrupted).toEqual([])
  })

  it('draws the words of a dropped press only where they are whole in view, and keeps the line for a screen reader either way', async () => {
    const { seen, person } = await open()
    await person.type(screen.getByLabelText('Message this session'), 'ls')
    tap(screen.getByRole('button', { name: 'Send' }))
    const stop = await screen.findByTestId('composer-interrupt')
    const status = screen.getByTestId('press-dropped')
    // jsdom lays nothing out: the box that the words would be drawn in is given by hand, 60 px high above the composer.
    // The top of what a person sees is 0, so a box that begins above it is not whole in view.
    let top = -40
    vi.spyOn(status, 'getBoundingClientRect').mockImplementation(() => ({
      x: 0,
      y: top,
      top,
      bottom: top + 60,
      left: 0,
      right: 300,
      width: 300,
      height: 60,
      toJSON: () => ({})
    }))
    const resize = async () => {
      await act(async () => {
        window.dispatchEvent(new Event('resize'))
        await Promise.resolve()
      })
    }

    // The press is dropped where the words do not fit: no box is drawn, and the line still says the words.
    tap(stop)
    await quiet()
    expect(status.textContent).toBe(DROPPED)
    expect(status.hasAttribute('data-unseen'), 'no box where the words are not whole in view').toBe(true)
    expect(status.getAttribute('role')).toBe('status')

    // The room grows while the line stands: the words are drawn; it shrinks again: they are put away.
    top = 100
    await resize()
    expect(status.hasAttribute('data-unseen'), 'a box where the words are whole in view').toBe(false)
    top = -40
    await resize()
    expect(status.hasAttribute('data-unseen'), 'no box again when the room is gone').toBe(true)
    expect(status.textContent).toBe(DROPPED)

    // A press after the quiet time acts as always, and the line is empty again.
    await settled()
    tap(stop)
    await waitFor(() => {
      expect(seen.interrupted).toHaveLength(1)
    })
    await quiet()
    expect(status.textContent).toBe('')
    expect(status.hasAttribute('data-unseen')).toBe(false)
  })

  it('keeps the line of a dropped press while the next press is down and lifts, and takes it away at the commit, which interrupts once', async () => {
    const { seen, person } = await open()
    await person.type(screen.getByLabelText('Message this session'), 'ls')
    tap(screen.getByRole('button', { name: 'Send' }))
    const stop = await screen.findByTestId('composer-interrupt')

    // A press inside the settle time is dropped, and the line says so.
    tap(stop)
    await quiet()
    expect(screen.getByTestId('press-dropped').textContent).toBe(DROPPED)

    // The next press goes down and lifts with the line in place, so no control moves under the finger.
    await settled()
    fireEvent.pointerDown(stop, FINGER)
    expect(screen.getByTestId('press-dropped').textContent).toBe(DROPPED)
    fireEvent.pointerUp(stop, FINGER)
    expect(screen.getByTestId('press-dropped').textContent).toBe(DROPPED)
    expect(seen.interrupted).toEqual([])

    // The click is the commit: the turn is interrupted once, and the line is empty.
    fireEvent.click(stop, { detail: 1 })
    await waitFor(() => {
      expect(seen.interrupted).toHaveLength(1)
    })
    await quiet()
    expect(seen.interrupted).toHaveLength(1)
    expect(screen.getByTestId('press-dropped').textContent).toBe('')
  })

  it('commits nothing for a press that was already down when Stop took the slot, and says so', async () => {
    const { seen, person } = await open()
    const field = screen.getByLabelText('Message this session')
    await person.type(field, 'ls')
    const send = screen.getByRole('button', { name: 'Send' })

    // The finger goes down on Send, the field empties under it, and Stop takes the slot.
    fireEvent.pointerDown(send, FINGER)
    fireEvent.change(field, { target: { value: '' } })
    const stop = await screen.findByTestId('composer-interrupt')
    await settled()
    fireEvent.pointerUp(stop, FINGER)
    fireEvent.click(stop, { detail: 1 })
    await quiet()
    expect(seen.interrupted).toEqual([])
    expect(screen.getByTestId('press-dropped').textContent).toBe(DROPPED)

    // The next press begins on Stop and is a press on Stop.
    tap(stop)
    await waitFor(() => {
      expect(seen.interrupted).toHaveLength(1)
    })
  })

  it('acts on a click that has no pointer press before it, on Send and on Stop once it has settled', async () => {
    const { seen, person } = await open()
    await person.type(screen.getByLabelText('Message this session'), 'ls')
    act(() => {
      screen.getByRole('button', { name: 'Send' }).click()
    })
    await waitFor(() => {
      expect(seen.submitted).toEqual(['ls'])
    })

    const stop = await screen.findByTestId('composer-interrupt')
    await settled()
    act(() => {
      stop.click()
    })
    await waitFor(() => {
      expect(seen.interrupted).toHaveLength(1)
    })
  })

  it('puts the focus on the line of the send when Stop takes the slot from under Send, so a second Enter interrupts nothing', async () => {
    const { seen, person } = await open()
    await person.type(screen.getByLabelText('Message this session'), 'ls')
    const send = screen.getByRole('button', { name: 'Send' })

    // Enter on a focused button is a click with no pointer press.
    act(() => {
      send.focus()
    })
    fireEvent.click(send)
    await waitFor(() => {
      expect(stopShown()).toBe(true)
    })
    await waitFor(() => {
      expect(document.activeElement).toBe(screen.getByTestId('send-state'))
    })

    // The second Enter goes where the focus is: a button would take it as a click.
    const second = document.activeElement
    fireEvent.keyDown(second ?? document.body, { key: 'Enter' })
    if (second instanceof HTMLButtonElement) fireEvent.click(second)
    await quiet()
    expect(seen.interrupted).toEqual([])
  })

  it('sends nothing for a press that began on Stop as the turn ends, and says so', async () => {
    const { host, seen } = await open()
    const stop = await screen.findByTestId('composer-interrupt')
    fireEvent.pointerDown(stop, FINGER)
    act(() => {
      host.controls.records.endTurn(SESSION_MAIN)
    })
    await act(async () => {
      document.dispatchEvent(new Event('visibilitychange'))
      await Promise.resolve()
    })
    await waitFor(() => {
      expect(screen.queryByTestId('composer-interrupt')).toBeNull()
    })

    // Send is in the slot now, off because the field is empty, and the release does nothing.
    const send = screen.getByRole('button', { name: 'Send' })
    fireEvent.pointerUp(send, FINGER)
    fireEvent.click(send, { detail: 1 })
    await quiet()
    expect(seen.submitted).toEqual([])
    expect(seen.interrupted).toEqual([])
    expect(screen.getByTestId('press-dropped').textContent).toBe(DROPPED)
  })

  // A tap that lands on a control that a new mount has just drawn is the second tap of a double tap as much as
  // one that lands after a change of the slot: it is dropped and said, and the next one after the settle time acts.
  it('drops the tap on the Stop that a new opening draws, says so, and interrupts once after the settle time', async () => {
    const { seen, rerender } = await open()
    const before = await screen.findByTestId('composer-interrupt')
    await settled()
    rerender(SESSION_MAIN, GRANT)
    await waitFor(() => {
      expect(before.isConnected).toBe(false)
    })
    const stop = await screen.findByTestId('composer-interrupt')
    tap(stop)
    await quiet()
    expect(seen.interrupted).toEqual([])
    expect(screen.getByTestId('press-dropped').textContent).toBe(DROPPED)

    await settled()
    tap(stop)
    await waitFor(() => {
      expect(seen.interrupted).toHaveLength(1)
    })
  })

  it('drops the tap on the Stop that the way back from the terminal view draws, and acts after the settle time', async () => {
    const { seen, person } = await open()
    await screen.findByTestId('composer-interrupt')
    await settled()
    await person.click(screen.getByRole('tab', { name: 'Terminal' }))
    await person.click(screen.getByRole('tab', { name: 'Chat' }))
    const stop = await screen.findByTestId('composer-interrupt')
    tap(stop)
    await quiet()
    expect(seen.interrupted).toEqual([])
    expect(screen.getByTestId('press-dropped').textContent).toBe(DROPPED)

    await settled()
    tap(stop)
    await waitFor(() => {
      expect(seen.interrupted).toHaveLength(1)
    })
  })

  it('drops the tap on the Send that another session shows with its draft, and sends it once after the settle time', async () => {
    const { person, rerender, seen } = await open((host) => {
      host.controls.records.endTurn(SESSION_MAIN)
    })
    await person.type(screen.getByLabelText('Message this session'), 'x')
    rerender(SESSION_BUILD)
    await waitFor(() => {
      expect(shows(SESSION_BUILD)).toBe(true)
    })
    await person.type(screen.getByLabelText('Message this session'), 'ls')
    rerender(SESSION_MAIN)
    await waitFor(() => {
      expect(shows(SESSION_MAIN)).toBe(true)
    })
    // The draft of the session that is shown again stands in the field, and no letter has been typed in this mount.
    const send = await screen.findByRole('button', { name: 'Send' })
    expect(screen.getByLabelText('Message this session')).toHaveValue('x')
    tap(send)
    await quiet()
    expect(seen.submitted).toEqual([])
    expect(screen.getByTestId('press-dropped').textContent).toBe(DROPPED)

    await settled()
    tap(send)
    await waitFor(() => {
      expect(seen.submitted).toEqual(['x'])
    })
  })
})

const SECOND = { pointerId: 2, isPrimary: false, pointerType: 'touch', clientX: 0, clientY: 0 } as const

interface Log {
  readonly sent: string[]
  readonly stopped: string[]
  readonly pressed: string[]
  readonly dropped: (DroppedPress | null)[]
}

const logged = (): Log => ({ sent: [], stopped: [], pressed: [], dropped: [] })

/** What a click can name of the pointer that made it: no pointer, the mouse, a finger, another finger, a pen. */
const CLICK_NAMES = [
  { label: 'no pointer', type: '', id: 0 },
  { label: 'the mouse', type: 'mouse', id: 1 },
  { label: 'a finger', type: 'touch', id: 2 },
  { label: 'another finger', type: 'touch', id: 3 },
  { label: 'a pen', type: 'pen', id: 1 }
] as const

/** The names that the press of FINGER (touch, id 1) meets: no pointer, the mouse, and the finger's own. */
const NAMES_AT_A_RELEASE = [
  { label: 'no pointer', type: '', id: 0 },
  { label: 'the mouse', type: 'mouse', id: 1 },
  { label: 'the finger itself', type: 'touch', id: 1 }
] as const

/** The two controls of the place: Send while the field holds text, Stop while it is empty. */
const PLACES = [
  { name: 'Send', empty: false },
  { name: 'Stop', empty: true }
] as const

/** A click of a plain event, with detail one, that names no pointer at all. */
const PLAIN_CLICK = (): MouseEvent => new MouseEvent('click', { bubbles: true, cancelable: true, detail: 1 })

/** What the control of the place has committed so far. */
const committed = (log: Log, name: 'Send' | 'Stop'): string[] => (name === 'Send' ? log.sent : log.stopped)

/** The presses that the screen has said were dropped, in order: a clearing of the line is no saying. */
const said = (log: Log): DroppedPress[] => log.dropped.filter((each): each is DroppedPress => each !== null)

function actionOf(id: string, run: () => void, disabled = false): SendAction {
  return { id, testId: id, disabled, run }
}

/**
 * The send control on its own, with a record of what it was asked to do. With `choices` off nothing stands
 * behind Send, and `onLeave` runs where the sheet takes the focus from the field.
 */
function Bare({
  empty,
  log,
  choices = true,
  sendOff = false,
  stopOff = false,
  onLeave,
  typed,
  record
}: {
  readonly empty: boolean
  readonly log: Log
  readonly choices?: boolean
  /** Whether Send is off, as a send the host does not take now is. */
  readonly sendOff?: boolean
  /** Whether Stop is off. */
  readonly stopOff?: boolean
  readonly onLeave?: () => void
  /** The mark of a typed letter, which a case sets before a drawing and which the drawing clears. */
  readonly typed?: { current: boolean }
  /** The screen's record of the press, which a case holds to read it; the control has one of its own otherwise. */
  readonly record?: PressRecord
}): ReactNode {
  const [ownRecord] = useState(createPressRecord)
  const [ownMark] = useState(() => ({ current: false }))
  return (
    <SendControl
      sendId="send"
      describedBy={undefined}
      sendDisabled={sendOff}
      onSend={() => log.sent.push('send')}
      fieldEmpty={empty}
      steer={null}
      queue={choices ? actionOf('queue', () => undefined) : null}
      stop={choices || empty ? { ...actionOf('stop', () => log.stopped.push('stop'), stopOff), turn: 'turn' } : null}
      target={44}
      leaveField={() => onLeave?.()}
      onPress={() => log.pressed.push('press')}
      typedRef={typed ?? ownMark}
      pressed={record ?? ownRecord}
      onDropped={(dropped) => log.dropped.push(dropped)}
      focusWhenGone={() => null}
    />
  )
}

/**
 * An event that carries `stamp` as its own time, on the clock that `performance.now()` reads, as an engine's
 * events do. An event of the test library's own carries no such stamp, and the control then takes the time
 * at which its handler runs.
 */
function stamped<E extends Event>(event: E, stamp: number): E {
  Object.defineProperty(event, 'timeStamp', { value: stamp })
  return event
}

/** The press of FINGER that goes down or lifts, begun at `stamp`. */
const fingerAt = (type: 'pointerdown' | 'pointerup', stamp: number): Event =>
  stamped(new PointerEvent(type, { bubbles: true, cancelable: true, ...FINGER }), stamp)

/** A key that goes down or lifts, begun at `stamp`. */
const keyAt = (type: 'keydown' | 'keyup', key: string, stamp: number): Event =>
  stamped(new KeyboardEvent(type, { key, bubbles: true, cancelable: true }), stamp)

/** A click begun at `stamp`: with detail above zero it ends a pointer's press, with detail zero it is a key's. */
const clickAt = (detail: number, stamp: number): Event =>
  stamped(new MouseEvent('click', { bubbles: true, cancelable: true, detail }), stamp)

/** The words of a press that was dropped, for the control of `name`. */
const wordsOf = (name: 'Send' | 'Stop'): Role => (name === 'Send' ? 'send' : 'stop')

/**
 * A Send (field filled) or a Stop (field empty) drawn on a clock that only the case moves, and left 50
 * milliseconds after the time that it is ready from. `readyFrom` is that time: the mount's own plus the settle time.
 */
function readyPast(
  empty: boolean,
  typed?: { current: boolean }
): { log: Log; readyFrom: number; view: ReturnType<typeof render> } {
  vi.useFakeTimers({ toFake: ['performance'] })
  const log = logged()
  const readyFrom = performance.now() + SETTLE_MS
  const view = render(<Bare empty={empty} log={log} typed={typed} />)
  act(() => {
    vi.advanceTimersByTime(SETTLE_MS + 50)
  })
  return { log, readyFrom, view }
}

describe("the phone's record of a press on Send or Stop", () => {
  /**
   * A press begun on Send, with Stop standing in its place by the time the settle time has passed. A case that
   * reads the record gives it.
   */
  function pressedOnSendThenStop(record?: PressRecord): { log: Log; stop: HTMLElement } {
    vi.useFakeTimers({ toFake: ['performance'] })
    const log = logged()
    const view = render(<Bare empty={false} log={log} record={record} />)
    act(() => {
      vi.advanceTimersByTime(2000)
    })
    fireEvent.pointerDown(screen.getByRole('button', { name: 'Send' }), FINGER)
    view.rerender(<Bare empty log={log} record={record} />)
    act(() => {
      vi.advanceTimersByTime(SETTLE_MS + 100)
    })
    return { log, stop: screen.getByRole('button', { name: 'Stop' }) }
  }

  it('belongs to its own pointer: another finger that lifts or cancels changes nothing', () => {
    const { log, stop } = pressedOnSendThenStop()
    fireEvent.pointerDown(stop, SECOND)
    fireEvent.pointerCancel(stop, SECOND)
    fireEvent.pointerUp(stop, FINGER)
    fireEvent.click(stop, { detail: 1 })
    expect(log.stopped).toEqual([])
  })

  it('ends a key press at the change of the place, so a later activation is not refused by it', () => {
    vi.useFakeTimers({ toFake: ['performance'] })
    const log = logged()
    const view = render(<Bare empty={false} log={log} />)
    act(() => {
      vi.advanceTimersByTime(2000)
    })
    // Space goes down on Send, Stop takes the place, and the key's release lands on the new control.
    fireEvent.keyDown(screen.getByRole('button', { name: 'Send' }), { key: ' ' })
    view.rerender(<Bare empty log={log} />)
    const stop = screen.getByRole('button', { name: 'Stop' })
    fireEvent.keyUp(stop, { key: ' ' })
    act(() => {
      vi.advanceTimersByTime(SETTLE_MS + 100)
    })
    fireEvent.click(stop)
    expect(log.stopped).toEqual(['stop'])
  })

  it('refuses the click of a press that began on Send and ended on Stop, though it names another finger: the change of role decides', () => {
    const { log, stop } = pressedOnSendThenStop()
    fireEvent.pointerUp(stop, FINGER)
    fireEvent(stop, clickBy('touch', SECOND.pointerId))
    expect(log.stopped).toEqual([])
  })

  it('refuses the click that the press\'s own pointer made after it ended on the control', () => {
    const { log, stop } = pressedOnSendThenStop()
    fireEvent.pointerUp(stop, FINGER)
    fireEvent(stop, clickBy('touch', FINGER.pointerId))
    expect(log.stopped).toEqual([])
  })

  it('takes a click that no pointer made as a person\'s own activation, though a press has just ended on the control', () => {
    const { log, stop } = pressedOnSendThenStop()
    fireEvent.pointerUp(stop, FINGER)
    fireEvent(stop, clickBy('', -1, 0))
    expect(log.stopped).toEqual(['stop'])
  })

  // The click of a press is known by the order of events, never by the pointer that it names: an engine or a library
  // may name its click in any way. The press began on Send and the place is Stop's at its release: the record says so.
  it.each(NAMES_AT_A_RELEASE)(
    'refuses the click of a press that began on Send and ended on Stop, whatever pointer the click names: $label',
    ({ type, id }) => {
      const { log, stop } = pressedOnSendThenStop()
      fireEvent.pointerUp(stop, FINGER)
      fireEvent(stop, clickBy(type, id))
      expect(log.stopped).toEqual([])
      expect(log.sent).toEqual([])
      expect(log.dropped.at(-1)).toBe('send')
    }
  )

  it('finds no press for a click that comes after another pointer has begun anywhere, and commits nothing', () => {
    const { log, stop } = pressedOnSendThenStop()
    fireEvent.pointerUp(stop, FINGER)
    fireEvent.pointerDown(document.body, SECOND)
    fireEvent.click(stop, { detail: 1 })
    expect(log.stopped).toEqual([])
  })

  it('finds no press for a click that comes after a key has begun anywhere, and commits nothing', () => {
    const { log, stop } = pressedOnSendThenStop()
    fireEvent.pointerUp(stop, FINGER)
    fireEvent.keyDown(document.body, { key: 'a' })
    fireEvent.click(stop, { detail: 1 })
    expect(log.stopped).toEqual([])
  })

  it('reads no pointer record for a click with detail zero: it acts by the control that stands there, and uses the record up', () => {
    const record = createPressRecord()
    const { log, stop } = pressedOnSendThenStop(record)
    fireEvent.pointerUp(stop, FINGER)
    // The press has ended and its record stands, for a click to find.
    expect(record.read()).toMatchObject({ role: 'send', by: 'pointer', ended: true })
    fireEvent.click(stop, { detail: 0 })
    expect(log.stopped).toEqual(['stop'])
    // The click of detail zero used the record up.
    expect(record.read()).toBeNull()
    // The click of the same press that follows has no record left: it commits nothing.
    fireEvent.click(stop, { detail: 1 })
    expect(log.stopped).toEqual(['stop'])
  })

  // A press that began while the control was off recorded nothing. Where the control turns on before the release, the
  // click of that release is a pointer's click with no press behind it: it commits nothing, on Send and on Stop.
  it('commits no pointer click whose press began while Send was off and which met Send on at the release', () => {
    vi.useFakeTimers({ toFake: ['performance'] })
    const log = logged()
    const view = render(<Bare empty={false} log={log} sendOff />)
    act(() => {
      vi.advanceTimersByTime(2000)
    })
    const send = screen.getByRole('button', { name: 'Send' })
    fireEvent.pointerDown(send, FINGER)
    view.rerender(<Bare empty={false} log={log} />)
    act(() => {
      vi.advanceTimersByTime(SETTLE_MS + 100)
    })
    fireEvent.pointerUp(screen.getByRole('button', { name: 'Send' }), FINGER)
    fireEvent.click(screen.getByRole('button', { name: 'Send' }), { detail: 1 })
    expect(log.sent).toEqual([])
    // The activation of a key or an assistive tool (no pointer, detail zero) is the person's own, and acts.
    fireEvent.click(screen.getByRole('button', { name: 'Send' }), { detail: 0 })
    expect(log.sent).toEqual(['send'])
  })

  it('commits no pointer click whose press began while Stop was off and which met Stop on at the release', () => {
    vi.useFakeTimers({ toFake: ['performance'] })
    const log = logged()
    const view = render(<Bare empty log={log} stopOff />)
    act(() => {
      vi.advanceTimersByTime(2000)
    })
    fireEvent.pointerDown(screen.getByRole('button', { name: 'Stop' }), FINGER)
    view.rerender(<Bare empty log={log} />)
    act(() => {
      vi.advanceTimersByTime(SETTLE_MS + 100)
    })
    fireEvent.pointerUp(screen.getByRole('button', { name: 'Stop' }), FINGER)
    fireEvent.click(screen.getByRole('button', { name: 'Stop' }), { detail: 1 })
    expect(log.stopped).toEqual([])
    fireEvent.click(screen.getByRole('button', { name: 'Stop' }), { detail: 0 })
    expect(log.stopped).toEqual(['stop'])
  })

  it('leaves no record behind a click that lands beside the control, so a later activation acts', () => {
    const { log, stop } = pressedOnSendThenStop()
    fireEvent.pointerUp(stop, FINGER)
    // The control was re-made under the press: the click lands on the wrapper, not on the control.
    const wrapper = stop.closest('.ms-send')
    if (wrapper === null) throw new Error('no wrapper')
    fireEvent.click(wrapper, { detail: 1 })
    fireEvent.click(stop)
    expect(log.stopped).toEqual(['stop'])
  })

  it('drops an ended press that got no click after the click wait, never sooner, so a later activation acts', () => {
    vi.useFakeTimers({ toFake: ['performance', 'setTimeout', 'clearTimeout'] })
    // A press begun on Send with Stop in its place by the time the settle time has passed, on this case's own clock.
    // Nothing stands behind Send, so the time that passes is no long press and no click is owned by one.
    const begin = () => {
      const log = logged()
      const view = render(<Bare empty={false} log={log} choices={false} />)
      act(() => {
        vi.advanceTimersByTime(2000)
      })
      fireEvent.pointerDown(screen.getByRole('button', { name: 'Send' }), FINGER)
      view.rerender(<Bare empty log={log} choices={false} />)
      act(() => {
        vi.advanceTimersByTime(SETTLE_MS + 100)
      })
      return { log, view, stop: screen.getByRole('button', { name: 'Stop' }) }
    }

    // The click comes as late as the wait allows: it is still the click of that press, which Send began, and stops nothing.
    const late = begin()
    fireEvent.pointerUp(late.stop, FINGER)
    act(() => {
      vi.advanceTimersByTime(CLICK_WAIT_MS - 1)
    })
    fireEvent.click(late.stop, { detail: 1 })
    expect(late.log.stopped).toEqual([])
    late.view.unmount()

    // No click comes: once the wait has passed no record is left, and an activation that no pointer made acts.
    const never = begin()
    fireEvent.pointerUp(never.stop, FINGER)
    act(() => {
      vi.advanceTimersByTime(CLICK_WAIT_MS + 1)
    })
    fireEvent.click(never.stop)
    expect(never.log.stopped).toEqual(['stop'])
  })

  it('drops an ended press that got no click at the next pointer start anywhere', () => {
    const { log, stop } = pressedOnSendThenStop()
    fireEvent.pointerUp(stop, FINGER)
    // Another finger goes down elsewhere on the page, which is a later press than the one that ended.
    fireEvent.pointerDown(document.body, SECOND)
    fireEvent.click(stop)
    expect(log.stopped).toEqual(['stop'])
  })

  it('ends at a release outside the wrapper where the place changed hands, says so, and leaves no record', () => {
    const { log, stop } = pressedOnSendThenStop()
    // The finger lifts where Send stood, which is no longer the control's: no click comes of it.
    fireEvent.pointerUp(document.body, FINGER)
    expect(log.dropped.at(-1)).toBe('send')
    expect(log.stopped).toEqual([])
    // A later activation that no pointer made begins when it comes, and acts.
    fireEvent.click(stop)
    expect(log.stopped).toEqual(['stop'])
  })

  it('says nothing for a release outside the wrapper where the place kept its control, and commits nothing', () => {
    vi.useFakeTimers({ toFake: ['performance'] })
    const log = logged()
    render(<Bare empty={false} log={log} />)
    act(() => {
      vi.advanceTimersByTime(2000)
    })
    const send = screen.getByRole('button', { name: 'Send' })
    // A person who slides away from Send and lifts elsewhere has cancelled.
    fireEvent.pointerDown(send, FINGER)
    fireEvent.pointerUp(document.body, FINGER)
    expect(log.dropped.filter((each) => each !== null)).toEqual([])
    expect(log.sent).toEqual([])
    // A later activation that no pointer made acts.
    fireEvent.click(send, { detail: 0 })
    expect(log.sent).toEqual(['send'])
  })

  it('ends at the cancel of its own pointer outside the wrapper, and says so where the place changed hands', () => {
    const { log, stop } = pressedOnSendThenStop()
    fireEvent.pointerCancel(document.body, FINGER)
    expect(log.dropped.at(-1)).toBe('send')
    fireEvent.click(stop)
    expect(log.stopped).toEqual(['stop'])
  })

  it('ends at the window losing the pointer, and says so where the place changed hands', () => {
    const { log, stop } = pressedOnSendThenStop()
    window.dispatchEvent(new Event('blur'))
    expect(log.dropped.at(-1)).toBe('send')
    fireEvent.click(stop)
    expect(log.stopped).toEqual(['stop'])
  })

  it('ends at the page being hidden, and says so where the place changed hands', () => {
    const { log, stop } = pressedOnSendThenStop()
    const state = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('hidden')
    try {
      document.dispatchEvent(new Event('visibilitychange'))
    } finally {
      state.mockRestore()
    }
    expect(log.dropped.at(-1)).toBe('send')
    fireEvent.click(stop)
    expect(log.stopped).toEqual(['stop'])
  })

  it('takes its snapshot at a click that no pointer press came before, on every control that can take the focus', () => {
    const log = logged()
    const view = render(<Bare empty={false} log={log} />)
    fireEvent.click(screen.getByRole('button', { name: 'Send' }))
    fireEvent.click(screen.getByRole('button', { name: 'More ways to send' }))
    expect(log.pressed).toHaveLength(2)
    view.rerender(<Bare empty log={log} />)
    fireEvent.click(screen.getByRole('button', { name: 'Stop' }))
    expect(log.pressed).toHaveLength(3)
    cleanup()
    const attached: string[] = []
    render(
      <AttachControl
        session="main"
        drawn
        disabled={false}
        target={44}
        leaveField={() => undefined}
        onPress={() => attached.push('press')}
        focusWhenGone={() => null}
      >
        {() => null}
      </AttachControl>
    )
    fireEvent.click(screen.getByRole('button', { name: 'Attach a photo or file' }))
    expect(attached).toHaveLength(1)
  })
})

// One tap of a finger as WebKit delivers it: the finger is pointer 2 (type touch), and the click that follows names the
// mouse pointer (type mouse, id 1), the engine's compatibility click. Chromium names the touch pointer in that click.
const WEBKIT_FINGER = { ...ON, pointerId: 2 } as const
const MOUSE_CLICK = (): MouseEvent => clickBy('mouse', 1)

/** Send (field filled) or Stop (field empty) as a control that has stood past its settle time on its own clock. */
function stood(empty: boolean, off = false): { log: Log; view: ReturnType<typeof render> } {
  vi.useFakeTimers({ toFake: ['performance'] })
  const log = logged()
  const view = render(<Bare empty={empty} log={log} sendOff={!empty && off} stopOff={empty && off} />)
  act(() => {
    vi.advanceTimersByTime(2000)
  })
  return { log, view }
}

describe("the phone's click that an engine makes in the name of the mouse for a finger's tap", () => {
  it('is the click of the touch press that ended on Send: it sends once, and the record goes with that click', () => {
    const { log } = stood(false)
    const send = screen.getByRole('button', { name: 'Send' })
    fireEvent.pointerDown(send, WEBKIT_FINGER)
    fireEvent.pointerUp(send, WEBKIT_FINGER)
    fireEvent(send, MOUSE_CLICK())
    expect(log.sent).toEqual(['send'])
    // No press stands any more: a second click in the name of the mouse has nothing behind it.
    fireEvent(send, MOUSE_CLICK())
    expect(log.sent).toEqual(['send'])
  })

  it('is the click of the touch press that ended on Stop: it interrupts once, and the record goes with that click', () => {
    const { log } = stood(true)
    const stop = screen.getByRole('button', { name: 'Stop' })
    fireEvent.pointerDown(stop, WEBKIT_FINGER)
    fireEvent.pointerUp(stop, WEBKIT_FINGER)
    fireEvent(stop, MOUSE_CLICK())
    expect(log.stopped).toEqual(['stop'])
    fireEvent(stop, MOUSE_CLICK())
    expect(log.stopped).toEqual(['stop'])
  })

  it('commits nothing where no press of a finger stands before it, on Send and on Stop', () => {
    const { log, view } = stood(false)
    fireEvent(screen.getByRole('button', { name: 'Send' }), MOUSE_CLICK())
    expect(log.sent).toEqual([])
    view.rerender(<Bare empty log={log} />)
    act(() => {
      vi.advanceTimersByTime(SETTLE_MS + 100)
    })
    fireEvent(screen.getByRole('button', { name: 'Stop' }), MOUSE_CLICK())
    expect(log.stopped).toEqual([])
  })

  it('commits nothing for a touch press that began while Send was off: no record was written, so the click has no press', () => {
    const { log, view } = stood(false, true)
    fireEvent.pointerDown(screen.getByRole('button', { name: 'Send' }), WEBKIT_FINGER)
    view.rerender(<Bare empty={false} log={log} />)
    act(() => {
      vi.advanceTimersByTime(SETTLE_MS + 100)
    })
    fireEvent.pointerUp(screen.getByRole('button', { name: 'Send' }), WEBKIT_FINGER)
    fireEvent(screen.getByRole('button', { name: 'Send' }), MOUSE_CLICK())
    expect(log.sent).toEqual([])
    // An activation with no pointer is the person's own, and acts.
    fireEvent.click(screen.getByRole('button', { name: 'Send' }), { detail: 0 })
    expect(log.sent).toEqual(['send'])
  })

  it('commits nothing for a touch press that began while Stop was off: no record was written, so the click has no press', () => {
    const { log, view } = stood(true, true)
    fireEvent.pointerDown(screen.getByRole('button', { name: 'Stop' }), WEBKIT_FINGER)
    view.rerender(<Bare empty log={log} />)
    act(() => {
      vi.advanceTimersByTime(SETTLE_MS + 100)
    })
    fireEvent.pointerUp(screen.getByRole('button', { name: 'Stop' }), WEBKIT_FINGER)
    fireEvent(screen.getByRole('button', { name: 'Stop' }), MOUSE_CLICK())
    expect(log.stopped).toEqual([])
    fireEvent.click(screen.getByRole('button', { name: 'Stop' }), { detail: 0 })
    expect(log.stopped).toEqual(['stop'])
  })

  it('drops the press of Send with its words where Stop took the place before the click, and commits nothing', () => {
    const { log, view } = stood(false)
    fireEvent.pointerDown(screen.getByRole('button', { name: 'Send' }), WEBKIT_FINGER)
    view.rerender(<Bare empty log={log} />)
    act(() => {
      vi.advanceTimersByTime(SETTLE_MS + 100)
    })
    const stop = screen.getByRole('button', { name: 'Stop' })
    fireEvent.pointerUp(stop, WEBKIT_FINGER)
    fireEvent(stop, MOUSE_CLICK())
    expect(log.stopped).toEqual([])
    expect(log.sent).toEqual([])
    expect(log.dropped[log.dropped.length - 1]).toBe('send')
    // The press and its record are over: an activation with no pointer acts.
    fireEvent.click(stop, { detail: 0 })
    expect(log.stopped).toEqual(['stop'])
  })

  it('is no change for a mouse: its own press and its own click send once', () => {
    const { log } = stood(false)
    const send = screen.getByRole('button', { name: 'Send' })
    const mouse = { pointerId: 1, isPrimary: true, pointerType: 'mouse', button: 0, clientX: 0, clientY: 0 } as const
    fireEvent.pointerDown(send, mouse)
    fireEvent.pointerUp(send, mouse)
    fireEvent(send, MOUSE_CLICK())
    expect(log.sent).toEqual(['send'])
  })
})

// The click of a press is known by the order of events: it is the click of the press whose end the control holds,
// whatever pointer it names, and it uses that press up. A pointer's click with no press of its own to end commits
// nothing, and says nothing.
describe("the phone's click of a press, known by the order of events", () => {
  it.each(PLACES)(
    'is the click of the press that ended on $name, whatever pointer the click names',
    ({ name, empty }) => {
      const { log } = stood(empty)
      const control = screen.getByRole('button', { name })
      CLICK_NAMES.forEach(({ type, id }, turn) => {
        fireEvent.pointerDown(control, WEBKIT_FINGER)
        fireEvent.pointerUp(control, WEBKIT_FINGER)
        fireEvent(control, clickBy(type, id))
        expect(committed(log, name)).toHaveLength(turn + 1)
      })
    }
  )

  it.each(PLACES)('gives one press one click: a second click with no press between commits nothing, on $name', ({ name, empty }) => {
    for (const { type, id } of [CLICK_NAMES[0], CLICK_NAMES[1]]) {
      cleanup()
      vi.useRealTimers()
      const { log } = stood(empty)
      const control = screen.getByRole('button', { name })
      fireEvent.pointerDown(control, WEBKIT_FINGER)
      fireEvent.pointerUp(control, WEBKIT_FINGER)
      fireEvent(control, clickBy(type, id))
      expect(committed(log, name)).toHaveLength(1)
      fireEvent(control, clickBy(type, id))
      expect(committed(log, name)).toHaveLength(1)
    }
  })

  // A press that began while the control was off writes no record, and says nothing: its click commits nothing and says
  // nothing either, however it is named. An activation with no pointer (detail zero) is the person's own, and acts.
  it.each(PLACES)('commits nothing, and says nothing, for a press that began while $name was off', ({ name, empty }) => {
    for (const click of [PLAIN_CLICK, MOUSE_CLICK, () => clickBy('', 0)]) {
      cleanup()
      vi.useRealTimers()
      const { log, view } = stood(empty, true)
      fireEvent.pointerDown(screen.getByRole('button', { name }), FINGER)
      view.rerender(<Bare empty={empty} log={log} />)
      act(() => {
        vi.advanceTimersByTime(SETTLE_MS + 100)
      })
      const control = screen.getByRole('button', { name })
      fireEvent.pointerUp(control, FINGER)
      fireEvent(control, click())
      expect(committed(log, name)).toEqual([])
      expect(said(log)).toEqual([])
      fireEvent.click(control, { detail: 0 })
      expect(committed(log, name)).toHaveLength(1)
    }
  })

  it('says nothing for a press that began while Send was off and lifted with no click', () => {
    const { log } = stood(false, true)
    const send = screen.getByRole('button', { name: 'Send' })
    fireEvent.pointerDown(send, FINGER)
    fireEvent.pointerUp(send, FINGER)
    expect(said(log)).toEqual([])
  })

  it('says nothing for a press that began while Stop was off and lifted on the Send that took its place', () => {
    const { log, view } = stood(true, true)
    fireEvent.pointerDown(screen.getByRole('button', { name: 'Stop' }), FINGER)
    // The turn ends: nothing stands behind Send, and it takes the place under the finger.
    view.rerender(<Bare empty={false} log={log} choices={false} />)
    fireEvent.pointerUp(screen.getByRole('button', { name: 'Send' }), FINGER)
    expect(said(log)).toEqual([])
  })

  it('commits nothing for a press that began and lifted on More, though a click then lands on Send', () => {
    const { log } = stood(false)
    fireEvent.pointerDown(screen.getByRole('button', MORE), FINGER)
    fireEvent.pointerUp(screen.getByRole('button', MORE), FINGER)
    fireEvent.click(screen.getByRole('button', { name: 'Send' }), { detail: 1 })
    expect(log.sent).toEqual([])
    expect(screen.queryByRole('dialog', MORE)).toBeNull()
  })

  it('finds no press for a click that comes after another pointer has begun, on a Send that did not change', () => {
    const { log } = stood(false)
    const send = screen.getByRole('button', { name: 'Send' })
    fireEvent.pointerDown(send, FINGER)
    fireEvent.pointerUp(send, FINGER)
    fireEvent.pointerDown(document.body, SECOND)
    fireEvent.click(send, { detail: 1 })
    expect(log.sent).toEqual([])
  })

  it('finds no press for a click that comes after the click wait, though the press has ended on Stop', () => {
    vi.useFakeTimers({ toFake: ['performance', 'setTimeout', 'clearTimeout'] })
    const log = logged()
    // Nothing stands behind Send, so the time that passes is no long press and no click is owned by one.
    const record = createPressRecord()
    const view = render(<Bare empty={false} log={log} choices={false} record={record} />)
    act(() => {
      vi.advanceTimersByTime(2000)
    })
    fireEvent.pointerDown(screen.getByRole('button', { name: 'Send' }), FINGER)
    view.rerender(<Bare empty log={log} choices={false} record={record} />)
    act(() => {
      vi.advanceTimersByTime(SETTLE_MS + 100)
    })
    const stop = screen.getByRole('button', { name: 'Stop' })
    fireEvent.pointerUp(stop, FINGER)
    // The press has ended and its record stands, for a click to find, until the click wait has passed.
    expect(record.read()).toMatchObject({ role: 'send', ended: true })
    act(() => {
      vi.advanceTimersByTime(CLICK_WAIT_MS + 1)
    })
    expect(record.read()).toBeNull()
    fireEvent.click(stop, { detail: 1 })
    expect(log.stopped).toEqual([])
  })

  it('commits nothing for a press that began one millisecond inside the settle time and lifted after it', () => {
    vi.useFakeTimers({ toFake: ['performance'] })
    const log = logged()
    render(<Bare empty={false} log={log} />)
    act(() => {
      vi.advanceTimersByTime(SETTLE_MS - 1)
    })
    const send = screen.getByRole('button', { name: 'Send' })
    fireEvent.pointerDown(send, FINGER)
    act(() => {
      vi.advanceTimersByTime(100)
    })
    fireEvent.pointerUp(send, FINGER)
    fireEvent.click(send, { detail: 1 })
    expect(log.sent).toEqual([])
    expect(log.dropped.at(-1)).toBe('send')
  })

  it('commits once for a press that began at the settle time', () => {
    vi.useFakeTimers({ toFake: ['performance'] })
    const log = logged()
    render(<Bare empty={false} log={log} />)
    act(() => {
      vi.advanceTimersByTime(SETTLE_MS)
    })
    const send = screen.getByRole('button', { name: 'Send' })
    fireEvent.pointerDown(send, FINGER)
    fireEvent.pointerUp(send, FINGER)
    fireEvent.click(send, { detail: 1 })
    expect(log.sent).toEqual(['send'])
  })

  it('commits nothing from a press that began on Send while the place changed to Stop and back before it lifted', () => {
    vi.useFakeTimers({ toFake: ['performance'] })
    const log = logged()
    const view = render(<Bare empty={false} log={log} />)
    act(() => {
      vi.advanceTimersByTime(2000)
    })
    fireEvent.pointerDown(screen.getByRole('button', { name: 'Send' }), FINGER)
    view.rerender(<Bare empty log={log} />)
    act(() => {
      vi.advanceTimersByTime(100)
    })
    view.rerender(<Bare empty={false} log={log} />)
    act(() => {
      vi.advanceTimersByTime(SETTLE_MS + 100)
    })
    const send = screen.getByRole('button', { name: 'Send' })
    fireEvent.pointerUp(send, FINGER)
    fireEvent.click(send, { detail: 1 })
    expect(log.sent).toEqual([])
    expect(log.stopped).toEqual([])
    expect(log.dropped.at(-1)).toBe('send')
  })

  // The Send that a typed letter brings back is a new Send for a press that was already down: the press began on the
  // Send before, and a letter frees only a press that begins at or after it.
  it('commits nothing from a press that began on Send while Stop took the place and a typed letter brought Send back', () => {
    vi.useFakeTimers({ toFake: ['performance'] })
    const log = logged()
    const typed = { current: false }
    const view = render(<Bare empty={false} log={log} typed={typed} />)
    act(() => {
      vi.advanceTimersByTime(2000)
    })
    fireEvent(screen.getByRole('button', { name: 'Send' }), fingerAt('pointerdown', performance.now()))
    view.rerender(<Bare empty log={log} typed={typed} />)
    act(() => {
      vi.advanceTimersByTime(100)
    })
    expect(screen.queryByRole('button', { name: 'Stop' })).not.toBeNull()
    // The letter's mark is read and cleared by the drawing that brings Send back.
    typed.current = true
    view.rerender(<Bare empty={false} log={log} typed={typed} />)
    expect(typed.current).toBe(false)
    const send = screen.getByRole('button', { name: 'Send' })
    fireEvent(send, fingerAt('pointerup', performance.now()))
    fireEvent(send, clickAt(1, performance.now()))
    expect(log.sent).toEqual([])
    expect(log.stopped).toEqual([])
    expect(said(log)).toEqual(['send'])
    // A fresh press begins at or after the letter, and sends at once.
    fireEvent(send, fingerAt('pointerdown', performance.now()))
    fireEvent(send, fingerAt('pointerup', performance.now()))
    fireEvent(send, clickAt(1, performance.now()))
    expect(log.sent).toEqual(['send'])
  })

  it('keeps the record of the first finger whole while a second pointer lifts or is cancelled', () => {
    const { log } = stood(false)
    const send = screen.getByRole('button', { name: 'Send' })
    fireEvent.pointerDown(send, FINGER)
    fireEvent.pointerDown(send, SECOND)
    fireEvent.pointerUp(send, SECOND)
    fireEvent.pointerCancel(send, SECOND)
    fireEvent.pointerUp(document.body, SECOND)
    fireEvent.pointerUp(send, FINGER)
    fireEvent.click(send, { detail: 1 })
    expect(log.sent).toEqual(['send'])
  })
})

// A press begins at its event's own stamp and is judged there, so that an event that was handled late is judged as of
// the time it began, a later letter frees no press that was already down, and a control that went off and came
// back is not the control that the press began on. Each case carries its stamps by hand: an event with none begins
// when its handler runs, and tests nothing here.
describe("the phone's press that is judged at its begin", () => {
  it.each(PLACES)(
    'commits nothing for a pointer-down on $name that began a millisecond before it was ready and was handled after it',
    ({ name, empty }) => {
      const { log, readyFrom } = readyPast(empty)
      const control = screen.getByRole('button', { name })
      fireEvent(control, fingerAt('pointerdown', readyFrom - 1))
      fireEvent(control, fingerAt('pointerup', performance.now()))
      fireEvent(control, clickAt(1, performance.now()))
      expect(committed(log, name)).toEqual([])
      expect(said(log)).toEqual([wordsOf(name)])
      // A press that begins exactly at the time that the control is ready from commits.
      fireEvent(control, fingerAt('pointerdown', readyFrom))
      fireEvent(control, fingerAt('pointerup', performance.now()))
      fireEvent(control, clickAt(1, performance.now()))
      expect(committed(log, name)).toHaveLength(1)
    }
  )

  it.each(PLACES)(
    'commits nothing for a key-down on $name that began a millisecond before it was ready, with Enter and with Space',
    ({ name, empty }) => {
      for (const key of ['Enter', ' ']) {
        cleanup()
        vi.useRealTimers()
        const { log, readyFrom } = readyPast(empty)
        const control = screen.getByRole('button', { name })
        // Enter clicks at the key's down, Space at its up.
        const press = (stamp: number) => {
          fireEvent(control, keyAt('keydown', key, stamp))
          if (key === ' ') fireEvent(control, keyAt('keyup', key, performance.now()))
          fireEvent(control, clickAt(0, performance.now()))
        }
        press(readyFrom - 1)
        expect(committed(log, name)).toEqual([])
        expect(said(log)).toEqual([wordsOf(name)])
        press(readyFrom)
        expect(committed(log, name)).toHaveLength(1)
      }
    }
  )

  it('drops a settled press across a typed edit and takes the next press immediately', () => {
    const typed = { current: false }
    const { log, view } = readyPast(false, typed)
    const send = screen.getByRole('button', { name: 'Send' })
    fireEvent(send, fingerAt('pointerdown', performance.now()))
    typed.current = true
    view.rerender(<Bare empty={false} log={log} typed={typed} />)
    fireEvent(send, fingerAt('pointerup', performance.now()))
    fireEvent(send, clickAt(1, performance.now()))
    expect(log.sent).toEqual([])
    expect(said(log)).toEqual(['edit'])

    fireEvent(send, fingerAt('pointerdown', performance.now()))
    fireEvent(send, fingerAt('pointerup', performance.now()))
    fireEvent(send, clickAt(1, performance.now()))
    expect(log.sent).toEqual(['send'])
  })

  it('commits nothing for a press that began inside the mount\'s settle time, though a typed letter came before its click', () => {
    vi.useFakeTimers({ toFake: ['performance'] })
    const log = logged()
    const typed = { current: false }
    const view = render(<Bare empty={false} log={log} typed={typed} />)
    act(() => {
      vi.advanceTimersByTime(100)
    })
    const send = screen.getByRole('button', { name: 'Send' })
    fireEvent(send, fingerAt('pointerdown', performance.now()))
    act(() => {
      vi.advanceTimersByTime(50)
    })
    typed.current = true
    view.rerender(<Bare empty={false} log={log} typed={typed} />)
    expect(typed.current).toBe(false)
    fireEvent(send, fingerAt('pointerup', performance.now()))
    fireEvent(send, clickAt(1, performance.now()))
    expect(log.sent).toEqual([])
    expect(said(log)).toEqual(['send'])
    // A press that begins at or after the letter commits at once, though the mount's settle time has not passed.
    fireEvent(send, fingerAt('pointerdown', performance.now()))
    fireEvent(send, fingerAt('pointerup', performance.now()))
    fireEvent(send, clickAt(1, performance.now()))
    expect(log.sent).toEqual(['send'])
  })

  it.each(PLACES)(
    'commits nothing for a press that began on $name while it went off and came back before the click',
    ({ name, empty }) => {
      const { log, view } = stood(empty)
      const control = screen.getByRole('button', { name })
      fireEvent(control, fingerAt('pointerdown', performance.now()))
      view.rerender(<Bare empty={empty} log={log} sendOff={!empty} stopOff={empty} />)
      view.rerender(<Bare empty={empty} log={log} />)
      fireEvent(control, fingerAt('pointerup', performance.now()))
      fireEvent(control, clickAt(1, performance.now()))
      expect(committed(log, name)).toEqual([])
      expect(said(log)).toEqual([wordsOf(name)])
      // A press that begins on the control now that it is live again commits.
      fireEvent(control, fingerAt('pointerdown', performance.now()))
      fireEvent(control, fingerAt('pointerup', performance.now()))
      fireEvent(control, clickAt(1, performance.now()))
      expect(committed(log, name)).toHaveLength(1)
    }
  )

  // The control that comes back is a new control for a press. A press whose own stamp lies before the moment that it
  // came back commits nothing, though its handler ran after that moment and read the mount's new version.
  it.each(PLACES)(
    'commits nothing for a pointer-down on $name that began before it went off and came back and was handled after it',
    ({ name, empty }) => {
      const { log, view } = stood(empty)
      const began = performance.now()
      act(() => {
        vi.advanceTimersByTime(10)
      })
      view.rerender(<Bare empty={empty} log={log} sendOff={!empty} stopOff={empty} />)
      act(() => {
        vi.advanceTimersByTime(10)
      })
      view.rerender(<Bare empty={empty} log={log} />)
      const back = performance.now()
      act(() => {
        vi.advanceTimersByTime(10)
      })
      const control = screen.getByRole('button', { name })
      fireEvent(control, fingerAt('pointerdown', began))
      fireEvent(control, fingerAt('pointerup', performance.now()))
      fireEvent(control, clickAt(1, performance.now()))
      expect(committed(log, name)).toEqual([])
      expect(said(log)).toEqual([wordsOf(name)])
      // A press that begins at the moment that the control came back commits.
      fireEvent(control, fingerAt('pointerdown', back))
      fireEvent(control, fingerAt('pointerup', performance.now()))
      fireEvent(control, clickAt(1, performance.now()))
      expect(committed(log, name)).toHaveLength(1)
    }
  )

  // A control that goes off and comes back inside its mount's own settle time is ready from the later of the two times:
  // the mount's. A press that begins after the return and before the mount's settle time has passed commits nothing.
  it.each(PLACES)(
    'commits nothing for a pointer-down on $name that began after it went off and came back inside the settle time of its mount',
    ({ name, empty }) => {
      vi.useFakeTimers({ toFake: ['performance'] })
      const log = logged()
      const mounted = performance.now()
      const view = render(<Bare empty={empty} log={log} />)
      act(() => {
        vi.advanceTimersByTime(100)
      })
      view.rerender(<Bare empty={empty} log={log} sendOff={!empty} stopOff={empty} />)
      act(() => {
        vi.advanceTimersByTime(100)
      })
      view.rerender(<Bare empty={empty} log={log} />)
      act(() => {
        vi.advanceTimersByTime(50)
      })
      const control = screen.getByRole('button', { name })
      expect(performance.now() - mounted, 'the press begins inside the mount’s settle time').toBeLessThan(SETTLE_MS)
      fireEvent(control, fingerAt('pointerdown', performance.now()))
      fireEvent(control, fingerAt('pointerup', performance.now()))
      fireEvent(control, clickAt(1, performance.now()))
      expect(committed(log, name)).toEqual([])
      expect(said(log)).toEqual([wordsOf(name)])
      // A press that begins once the mount's settle time has passed commits.
      act(() => {
        vi.advanceTimersByTime(SETTLE_MS)
      })
      fireEvent(control, fingerAt('pointerdown', performance.now()))
      fireEvent(control, fingerAt('pointerup', performance.now()))
      fireEvent(control, clickAt(1, performance.now()))
      expect(committed(log, name)).toHaveLength(1)
    }
  )

  it.each(PLACES)(
    'commits nothing for a click with no press that began a millisecond before $name was ready and was handled after it',
    ({ name, empty }) => {
      const { log, readyFrom } = readyPast(empty)
      const control = screen.getByRole('button', { name })
      fireEvent(control, clickAt(0, readyFrom - 1))
      expect(committed(log, name)).toEqual([])
      expect(said(log)).toEqual([wordsOf(name)])
      fireEvent(control, clickAt(0, readyFrom))
      expect(committed(log, name)).toHaveLength(1)
    }
  )

  // A named limit: a press whose role changed says its words at its release, and says them again at its click. The
  // refusal of a changed version speaks at the click only, so no third place says them.
  it('says the words twice for a press whose role changed, once at its release and once at its click', () => {
    const { log, view } = stood(false)
    fireEvent(screen.getByRole('button', { name: 'Send' }), fingerAt('pointerdown', performance.now()))
    view.rerender(<Bare empty log={log} />)
    act(() => {
      vi.advanceTimersByTime(SETTLE_MS + 100)
    })
    const stop = screen.getByRole('button', { name: 'Stop' })
    fireEvent(stop, fingerAt('pointerup', performance.now()))
    expect(said(log)).toEqual(['send'])
    fireEvent(stop, clickAt(1, performance.now()))
    expect(said(log)).toEqual(['send', 'send'])
    expect(log.stopped).toEqual([])
  })
})

/**
 * The long press alone, on one button, and what it did with each click that came: `taken` gets true for a click that
 * the press took as its own and false for one that it left. This reads the mark of the press itself. No outcome of
 * the control tells that mark from a click that finds no press to end, since both commit nothing.
 */
function Marked({ taken }: { readonly taken: boolean[] }): ReactNode {
  const press = useLongPress({ canOpen: () => true, open: () => true, arm: () => undefined })
  return (
    <button
      type="button"
      onPointerDown={press.handlers.onPointerDown}
      onClick={(event) => {
        taken.push(press.swallowClick(event.nativeEvent))
      }}
    >
      Marked
    </button>
  )
}

describe("the phone's long press on Send", () => {
  it('owns its whole press: a pointer that left and came back sends nothing at its release', async () => {
    const { seen, person } = await open()
    await person.type(screen.getByLabelText('Message this session'), 'ls')
    const send = screen.getByRole('button', { name: 'Send' })
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })

    fireEvent.pointerDown(send, ON)
    act(() => {
      vi.advanceTimersByTime(LONG_PRESS_MS + 1)
    })
    // The finger leaves the control, stays away, and comes back before it lifts: the press is one press.
    fireEvent.pointerMove(send, OFF)
    act(() => {
      vi.advanceTimersByTime(5000)
    })
    fireEvent.pointerMove(send, ON)
    fireEvent.pointerUp(send, ON)
    fireEvent.click(send, { detail: 1 })
    await turns(50)
    expect(seen.submitted).toEqual([])
    expect(screen.getByRole('button', { name: 'Steer' })).toBeInTheDocument()
  })

  it('ends with a release outside the control, and the next tap sends once', async () => {
    const { seen, person } = await open()
    await person.type(screen.getByLabelText('Message this session'), 'ls')
    const send = screen.getByRole('button', { name: 'Send' })
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })

    fireEvent.pointerDown(send, FINGER)
    act(() => {
      vi.advanceTimersByTime(LONG_PRESS_MS + 1)
    })
    // The pointer is released over the page, and the click goes to the control that holds both ends of the press.
    fireEvent.pointerUp(document.body, OFF)
    fireEvent.click(send, { detail: 1 })
    await turns(50)
    expect(seen.submitted).toEqual([])
    expect(screen.queryByRole('dialog', MORE)).toBeNull()

    tap(send)
    await until(() => seen.submitted.length > 0)
    expect(seen.submitted).toEqual(['ls'])
  })

  it('is a tap when nothing stands behind Send: a slow tap sends once', async () => {
    const { seen, person } = await open(undefined, SESSION_BUILD)
    await person.type(screen.getByLabelText('Message this session'), 'ls')
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Send' })).toBeEnabled()
    })
    const send = screen.getByRole('button', { name: 'Send' })
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })

    fireEvent.pointerDown(send, FINGER)
    act(() => {
      vi.advanceTimersByTime(LONG_PRESS_MS + 1)
    })
    fireEvent.pointerUp(send, FINGER)
    fireEvent.click(send, { detail: 1 })
    await until(() => seen.submitted.length > 0)
    expect(seen.submitted).toEqual(['ls'])
    expect(screen.queryByRole('button', { name: 'Steer' })).toBeNull()
  })

  /** Fakes the clocks that the control reads, and lets a long press's time pass after its start. */
  function holdLong(send: HTMLElement, at: PointerEventInit = ON): void {
    fireEvent.pointerDown(send, at)
    act(() => {
      vi.advanceTimersByTime(LONG_PRESS_MS + 1)
    })
  }
  const fakeClocks = () => {
    vi.useFakeTimers({ toFake: ['performance', 'setTimeout', 'clearTimeout'] })
  }

  it('marks the control once the long press time is reached while the finger is down, and not before', () => {
    fakeClocks()
    const log = logged()
    render(<Bare empty={false} log={log} />)
    const send = screen.getByRole('button', { name: 'Send' })
    expect(send).not.toHaveAttribute('data-long-press-reached')
    fireEvent.pointerDown(send, ON)
    act(() => {
      vi.advanceTimersByTime(LONG_PRESS_MS - 50)
    })
    expect(send).not.toHaveAttribute('data-long-press-reached')
    act(() => {
      vi.advanceTimersByTime(100)
    })
    expect(send).toHaveAttribute('data-long-press-reached', 'true')
    // Not the two-press state, which the look draws in the danger colours: the next press here commits nothing.
    expect(send).not.toHaveAttribute('data-armed')
    // The mark is for the eye alone: nothing opened and nothing was sent while the finger is down.
    expect(screen.queryByRole('dialog')).toBeNull()
    expect(log.sent).toEqual([])
    // It goes at the release, where the sheet opens.
    fireEvent.pointerUp(send, ON)
    expect(send).not.toHaveAttribute('data-long-press-reached')
    expect(screen.queryByRole('dialog', MORE)).not.toBeNull()
  })

  it('takes the mark away at a cancel, and shows none for a lift before the time', () => {
    fakeClocks()
    const log = logged()
    render(<Bare empty={false} log={log} />)
    const send = screen.getByRole('button', { name: 'Send' })
    holdLong(send)
    expect(send).toHaveAttribute('data-long-press-reached', 'true')
    fireEvent.pointerCancel(send, ON)
    expect(send).not.toHaveAttribute('data-long-press-reached')

    // A lift before the time is a tap, and the control never showed a mark.
    fireEvent.pointerDown(send, ON)
    act(() => {
      vi.advanceTimersByTime(LONG_PRESS_MS - 50)
    })
    fireEvent.pointerUp(send, ON)
    act(() => {
      vi.advanceTimersByTime(200)
    })
    expect(send).not.toHaveAttribute('data-long-press-reached')
  })

  it('shows no mark where nothing stands behind Send, and none once the control has left the place', () => {
    fakeClocks()
    const log = logged()
    const view = render(<Bare empty={false} log={log} choices={false} />)
    holdLong(screen.getByRole('button', { name: 'Send' }))
    expect(screen.getByRole('button', { name: 'Send' })).not.toHaveAttribute('data-long-press-reached')
    fireEvent.pointerCancel(screen.getByRole('button', { name: 'Send' }), ON)

    view.rerender(<Bare empty={false} log={log} />)
    act(() => {
      vi.advanceTimersByTime(2000)
    })
    holdLong(screen.getByRole('button', { name: 'Send' }))
    expect(screen.getByRole('button', { name: 'Send' })).toHaveAttribute('data-long-press-reached', 'true')
    // The host's answer empties the field under the finger, Stop takes the place, and Send comes back.
    view.rerender(<Bare empty log={log} />)
    expect(screen.getByRole('button', { name: 'Stop' })).not.toHaveAttribute('data-long-press-reached')
    view.rerender(<Bare empty={false} log={log} />)
    expect(screen.getByRole('button', { name: 'Send' })).not.toHaveAttribute('data-long-press-reached')
  })

  it('cancels a press whose choices are gone at the release: no sheet, no tap, nothing sent', () => {
    fakeClocks()
    const log = logged()
    const view = render(<Bare empty={false} log={log} />)
    const send = screen.getByRole('button', { name: 'Send' })
    holdLong(send)
    view.rerender(<Bare empty={false} log={log} choices={false} />)
    fireEvent.pointerUp(send, ON)
    fireEvent.click(send, { detail: 1 })
    expect(log.sent).toEqual([])
    expect(screen.queryByRole('dialog')).toBeNull()
  })

  it('opens nothing where the control was re-made under the press, and the next tap acts', () => {
    fakeClocks()
    const log = logged()
    const view = render(<Bare empty={false} log={log} />)
    act(() => {
      vi.advanceTimersByTime(2000)
    })
    holdLong(screen.getByRole('button', { name: 'Send' }))
    // The host's answer empties the field under the finger and Stop takes the slot.
    view.rerender(<Bare empty log={log} />)
    act(() => {
      vi.advanceTimersByTime(SETTLE_MS + 100)
    })
    const stop = screen.getByRole('button', { name: 'Stop' })
    fireEvent.pointerUp(stop, ON)
    fireEvent.click(stop, { detail: 1 })
    expect(log.stopped).toEqual([])
    expect(log.sent).toEqual([])
    expect(screen.queryByRole('dialog')).toBeNull()
    tap(stop)
    expect(log.stopped).toEqual(['stop'])
  })

  it('blocks the click of the release before the sheet opens, so a click that comes at once sends nothing', () => {
    fakeClocks()
    const log = logged()
    const here = () => screen.getByRole('button', { name: 'Send' })
    render(
      <Bare
        empty={false}
        log={log}
        onLeave={() => {
          fireEvent.click(here(), { detail: 1 })
        }}
      />
    )
    holdLong(here())
    fireEvent.pointerUp(here(), ON)
    expect(log.sent).toEqual([])
    expect(screen.getByRole('dialog', MORE)).toBeInTheDocument()
  })

  it('takes the click that its own pointer made after the release, and leaves a click that no pointer made to act', () => {
    fakeClocks()
    const log = logged()
    render(<Bare empty={false} log={log} />)
    const send = screen.getByRole('button', { name: 'Send' })
    holdLong(send)
    fireEvent.pointerUp(document.body, OFF)
    act(() => {
      vi.advanceTimersByTime(SETTLE_MS)
    })
    // A screen reader's or a switch's activation is no click of this press: it acts, and the press keeps its mark.
    fireEvent(send, clickBy('', -1, 0))
    expect(log.sent).toEqual(['send'])
    // The click that the press's own pointer made is the press's, and is taken; the next click acts.
    fireEvent(send, clickBy('touch', ON.pointerId))
    expect(log.sent).toEqual(['send'])
    fireEvent.click(send)
    expect(log.sent).toEqual(['send', 'send'])
  })

  it('takes the click that an engine makes in the name of the mouse after a finger\'s long press, so nothing is sent where the sheet opened', () => {
    fakeClocks()
    const log = logged()
    render(<Bare empty={false} log={log} />)
    // The control has settled by the time the finger goes down, so a click that was counted would send.
    act(() => {
      vi.advanceTimersByTime(2000)
    })
    const send = screen.getByRole('button', { name: 'Send' })
    holdLong(send, WEBKIT_FINGER)
    fireEvent.pointerUp(send, WEBKIT_FINGER)
    expect(screen.getByRole('dialog', MORE)).toBeInTheDocument()
    fireEvent(send, MOUSE_CLICK())
    expect(log.sent).toEqual([])
  })

  it.each(NAMES_AT_A_RELEASE)(
    'takes the first click with detail above zero after its release, whatever pointer the click names: $label',
    ({ type, id }) => {
      fakeClocks()
      const log = logged()
      render(<Bare empty={false} log={log} />)
      act(() => {
        vi.advanceTimersByTime(2000)
      })
      const send = screen.getByRole('button', { name: 'Send' })
      holdLong(send)
      fireEvent.pointerUp(send, ON)
      expect(screen.getByRole('dialog', MORE)).toBeInTheDocument()
      fireEvent(send, clickBy(type, id))
      expect(log.sent).toEqual([])
    }
  )

  it('lets a click with detail zero act before the click of the press, and keeps the mark for that click', () => {
    fakeClocks()
    const log = logged()
    render(<Bare empty={false} log={log} />)
    act(() => {
      vi.advanceTimersByTime(2000)
    })
    const send = screen.getByRole('button', { name: 'Send' })
    holdLong(send)
    fireEvent.pointerUp(send, ON)
    // A screen reader's or a switch's activation is no click of this press: it acts, and the press keeps its mark.
    fireEvent.click(send, { detail: 0 })
    expect(log.sent).toEqual(['send'])
    // The press's own click comes after it, whatever it names, and is taken.
    fireEvent(send, MOUSE_CLICK())
    expect(log.sent).toEqual(['send'])
    // The mark is used up, and no press stands: a click with detail above zero commits nothing.
    fireEvent(send, MOUSE_CLICK())
    expect(log.sent).toEqual(['send'])

    // The mark itself: a click with detail zero leaves it (false), the first click with detail above zero takes it (true,
    // so that it stood), and the next finds none (false).
    cleanup()
    const taken: boolean[] = []
    render(<Marked taken={taken} />)
    const marked = screen.getByRole('button', { name: 'Marked' })
    holdLong(marked)
    fireEvent.pointerUp(marked, ON)
    fireEvent.click(marked, { detail: 0 })
    fireEvent.click(marked, { detail: 1 })
    fireEvent.click(marked, { detail: 1 })
    expect(taken).toEqual([false, true, false])
  })

  it('ends the mark of a click that never came at the next pointer start, and a click with no press then acts', () => {
    fakeClocks()
    const log = logged()
    render(<Bare empty={false} log={log} />)
    const send = screen.getByRole('button', { name: 'Send' })
    holdLong(send)
    fireEvent.pointerUp(document.body, OFF)
    fireEvent.pointerDown(document.body, SECOND)
    // The control has settled since it was drawn.
    act(() => {
      vi.advanceTimersByTime(SETTLE_MS)
    })
    fireEvent.click(send)
    expect(log.sent).toEqual(['send'])

    // The mark itself: with no pointer start before the click the press takes it (true, so that the mark stood); after a
    // pointer start the mark is gone and the click is left (false).
    cleanup()
    const taken: boolean[] = []
    render(<Marked taken={taken} />)
    const marked = screen.getByRole('button', { name: 'Marked' })
    holdLong(marked)
    fireEvent.pointerUp(document.body, OFF)
    fireEvent.click(marked, { detail: 1 })
    holdLong(marked)
    fireEvent.pointerUp(document.body, OFF)
    fireEvent.pointerDown(document.body, SECOND)
    fireEvent.click(marked, { detail: 1 })
    expect(taken).toEqual([true, false])
  })

  it('ends the mark of a click that never came once the click wait has passed, never sooner, so an activation with no pointer acts once', () => {
    fakeClocks()
    const log = logged()
    render(<Bare empty={false} log={log} />)
    const send = screen.getByRole('button', { name: 'Send' })
    // Inside the wait the click of the release is still the press's own, and is swallowed.
    holdLong(send)
    fireEvent.pointerUp(document.body, OFF)
    act(() => {
      vi.advanceTimersByTime(CLICK_WAIT_MS - 1)
    })
    fireEvent.click(send, { detail: 1 })
    expect(log.sent).toEqual([])

    // No click comes of the next long press: once the wait has passed the mark is gone, and one activation acts.
    holdLong(send)
    fireEvent.pointerUp(document.body, OFF)
    act(() => {
      vi.advanceTimersByTime(CLICK_WAIT_MS + 1)
    })
    fireEvent.click(send)
    expect(log.sent).toEqual(['send'])

    // The mark itself: a click just inside the wait is taken (true, so that the mark stood), and one after it is left (false).
    cleanup()
    const taken: boolean[] = []
    render(<Marked taken={taken} />)
    const marked = screen.getByRole('button', { name: 'Marked' })
    holdLong(marked)
    fireEvent.pointerUp(document.body, OFF)
    act(() => {
      vi.advanceTimersByTime(CLICK_WAIT_MS - 1)
    })
    fireEvent.click(marked, { detail: 1 })
    holdLong(marked)
    fireEvent.pointerUp(document.body, OFF)
    act(() => {
      vi.advanceTimersByTime(CLICK_WAIT_MS + 1)
    })
    fireEvent.click(marked, { detail: 1 })
    expect(taken).toEqual([true, false])
  })

  it('reads the control at its resting size: a release at its edge opens, one beyond it opens nothing', () => {
    fakeClocks()
    const log = logged()
    render(<Bare empty={false} log={log} />)
    const send = screen.getByRole('button', { name: 'Send' })
    // At rest the control is 100 by 44 points with its corner at (100, 100); pressed it is drawn 3 per cent
    // smaller about its centre, as the look's pressed scale does.
    vi.spyOn(send, 'getBoundingClientRect').mockReturnValue({
      x: 101.5,
      y: 100.66,
      left: 101.5,
      top: 100.66,
      right: 198.5,
      bottom: 143.34,
      width: 97,
      height: 42.68,
      toJSON: () => ({})
    })
    send.style.transform = 'matrix(0.97, 0, 0, 0.97, 0, 0)'
    const at = (clientX: number) => ({ ...FINGER, clientX, clientY: 120 })

    holdLong(send, at(150))
    fireEvent.pointerUp(send, at(99.5))
    fireEvent.click(send, { detail: 1 })
    expect(screen.queryByRole('dialog')).toBeNull()
    expect(log.sent).toEqual([])

    // 100.2 is inside the resting box and 1.3 points outside the drawn one.
    holdLong(send, at(150))
    fireEvent.pointerUp(send, at(100.2))
    expect(screen.getByRole('dialog', MORE)).toBeInTheDocument()
    expect(log.sent).toEqual([])
  })

  it('takes its snapshot again at the release, before the sheet takes the focus from the field', () => {
    fakeClocks()
    const log = logged()
    const order: string[] = []
    render(
      <Bare
        empty={false}
        log={log}
        onLeave={() => {
          order.push(`left after ${String(log.pressed.length)} snapshots`)
        }}
      />
    )
    const send = screen.getByRole('button', { name: 'Send' })
    holdLong(send)
    fireEvent.pointerUp(send, ON)
    expect(order).toEqual(['left after 2 snapshots'])
  })
})

// The test library's mouse: a press with its own pointer (id 1, type mouse) whose click names no pointer. These cases run
// in real time, as the library waits on timers of its own.
describe("the phone's Send and Stop under the test library's mouse", () => {
  it('sends once for a click on a settled Send, and interrupts once for a click on a settled Stop', async () => {
    const { seen, person } = await open()
    await person.type(screen.getByLabelText('Message this session'), 'ls')
    await person.click(screen.getByRole('button', { name: 'Send' }))
    await waitFor(() => {
      expect(seen.submitted).toEqual(['ls'])
    })
    const stop = await screen.findByTestId('composer-interrupt')
    await settled()
    await person.click(stop)
    await waitFor(() => {
      expect(seen.interrupted).toHaveLength(1)
    })
  })

  it('drops a click on Stop at once after Stop took the place, says so, and interrupts once after the settle time', async () => {
    const { seen, person } = await open()
    await person.type(screen.getByLabelText('Message this session'), 'ls')
    await person.click(screen.getByRole('button', { name: 'Send' }))
    const stop = await screen.findByTestId('composer-interrupt')
    await person.click(stop)
    await quiet()
    expect(seen.interrupted).toEqual([])
    expect(screen.getByTestId('press-dropped').textContent).toBe(DROPPED)

    await settled()
    await person.click(stop)
    await waitFor(() => {
      expect(seen.interrupted).toHaveLength(1)
    })
  })

  it('opens the sheet at the release of a long press, and sends nothing', async () => {
    const { seen, person } = await open()
    await person.type(screen.getByLabelText('Message this session'), 'ls')
    const send = screen.getByRole('button', { name: 'Send' })
    await person.pointer({ keys: '[MouseLeft>]', target: send })
    await act(async () => {
      await new Promise<void>((done) => setTimeout(done, LONG_PRESS_MS + 50))
    })
    await person.pointer({ keys: '[/MouseLeft]', target: send })
    expect(await screen.findByRole('dialog', MORE)).toBeInTheDocument()
    await quiet()
    expect(seen.submitted).toEqual([])
  })

  it('commits nothing, and says nothing, for a press that began while Send was off and was released after Send came on', async () => {
    const { seen, person } = await open(undefined, SESSION_BUILD)
    const field = screen.getByLabelText('Message this session')
    const send = screen.getByRole('button', { name: 'Send' })
    expect(send).toBeDisabled()
    await person.pointer({ keys: '[MouseLeft>]', target: send })
    fireEvent.change(field, { target: { value: 'ls' } })
    await waitFor(() => {
      expect(send).toBeEnabled()
    })
    await settled()
    await person.pointer({ keys: '[/MouseLeft]', target: send })
    await quiet()
    expect(seen.submitted).toEqual([])
    expect(screen.getByTestId('press-dropped').textContent).toBe('')
  })
})

/** Whether the composer on the screen is the one of `session`. */
const shows = (session: string) =>
  screen.getByLabelText('Message this session').getAttribute('id') === `composer-${session}`

/** The one input that takes any file, in the picker of the composer. */
function filesInput(): HTMLInputElement {
  const group = screen.getByRole('group', { name: 'Add an attachment', hidden: true })
  const input = [...(group.parentElement?.querySelectorAll<HTMLInputElement>('input[type="file"]') ?? [])].find(
    (each) => each.getAttribute('accept') === '*/*'
  )
  if (input === undefined) throw new Error('no file input')
  return input
}

describe("the phone's panels behind Send and Attach", () => {
  it('stays shut when the field empties and fills again', async () => {
    const { person } = await open()
    const field = screen.getByLabelText('Message this session')
    await person.type(field, 'ls')
    await person.click(screen.getByRole('button', MORE))
    expect(screen.queryAllByRole('dialog', MORE)).toHaveLength(1)

    // The field empties, Stop takes the slot and the sheet cannot show; a letter after it is no press.
    await person.clear(field)
    await person.type(field, 'x')
    // The sheet is in the page until its leave has ended, and then it is gone and stays gone.
    await waitFor(
      () => {
        expect(screen.queryAllByRole('dialog', MORE)).toHaveLength(0)
      },
      { timeout: LEAVE_MS }
    )
    expect(screen.getByRole('button', MORE)).toHaveAttribute('aria-expanded', 'false')
    expect(screen.getByRole('button', MORE)).toHaveAttribute('aria-haspopup', 'dialog')
  })

  it('does not cross into the next session', async () => {
    // Both sessions are idle and offer Queue behind Send, so a panel could show in either.
    const { person, rerender } = await open((host) => {
      host.controls.records.endTurn(SESSION_MAIN)
      host.controls.records.setCapability(SESSION_BUILD, 'agent.prompt.queue', 'qualified_available')
    }, SESSION_BUILD)
    await screen.findByRole('button', MORE)

    rerender(SESSION_MAIN)
    await waitFor(() => {
      expect(shows(SESSION_MAIN)).toBe(true)
    })
    await screen.findByText('Looking into why the reconnect test is flaky.')
    await person.click(await screen.findByRole('button', MORE))
    expect(screen.queryAllByRole('dialog', MORE)).toHaveLength(1)

    rerender(SESSION_BUILD)
    await waitFor(() => {
      expect(shows(SESSION_BUILD)).toBe(true)
    })
    await act(async () => {
      await new Promise<void>((done) => setTimeout(done, 0))
    })
    expect(screen.queryAllByRole('dialog', MORE)).toHaveLength(0)
    // The old controls went with the old session: one attach control stands, not two.
    expect(screen.queryAllByRole('button', { name: 'Attach a photo or file' })).toHaveLength(1)
    expect(screen.queryAllByRole('button', { name: 'Send' })).toHaveLength(1)
  })

  it('does not carry a press in flight into the next session', async () => {
    // The next session offers Queue behind Send, so a panel could show there once the press is long.
    const { person, rerender, seen } = await open((host) => {
      host.controls.records.endTurn(SESSION_MAIN)
      host.controls.records.setCapability(SESSION_BUILD, 'agent.prompt.queue', 'qualified_available')
    }, SESSION_BUILD)
    await screen.findByRole('button', MORE)
    rerender(SESSION_MAIN)
    await waitFor(() => {
      expect(shows(SESSION_MAIN)).toBe(true)
    })
    await screen.findByText('Looking into why the reconnect test is flaky.')
    await person.type(screen.getByLabelText('Message this session'), 'ls')
    const send = screen.getByRole('button', { name: 'Send' })
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })

    // The finger goes down on Send, and the screen shows the next session before the press is long.
    fireEvent.pointerDown(send, FINGER)
    rerender(SESSION_BUILD)
    await until(() => shows(SESSION_BUILD) && screen.queryByRole('button', MORE) !== null, 100)
    expect(screen.queryAllByRole('button', MORE)).toHaveLength(1)
    act(() => {
      vi.advanceTimersByTime(LONG_PRESS_MS + 1)
    })
    // The finger lifts on the next session's Send, and the sheet opens at the release: the press began
    // in the old session, so there is nothing to open.
    const next = screen.getByRole('button', { name: 'Send' })
    fireEvent.pointerUp(next, FINGER)
    fireEvent.click(next, { detail: 1 })
    await turns(5)
    expect(screen.queryAllByRole('dialog', MORE)).toHaveLength(0)
    expect(seen.submitted).toEqual([])
    expect(seen.interrupted).toEqual([])
  })

  it('commits no press that began in the previous session', async () => {
    // The main session holds a draft, so Send stands there too. The finger goes down on the build
    // session's Send, the main session is shown under it, and the finger lifts on that session's Send.
    const { person, rerender, seen } = await open((host) => {
      host.controls.records.endTurn(SESSION_MAIN)
    })
    await person.type(screen.getByLabelText('Message this session'), 'x')
    rerender(SESSION_BUILD)
    await waitFor(() => {
      expect(shows(SESSION_BUILD)).toBe(true)
    })
    await person.type(screen.getByLabelText('Message this session'), 'ls')
    fireEvent.pointerDown(screen.getByRole('button', { name: 'Send' }), FINGER)
    rerender(SESSION_MAIN)
    await waitFor(() => {
      expect(shows(SESSION_MAIN)).toBe(true)
    })
    const next = await screen.findByRole('button', { name: 'Send' })
    expect(screen.getByLabelText('Message this session')).toHaveValue('x')
    fireEvent.pointerUp(next, FINGER)
    fireEvent.click(next, { detail: 1 })
    await act(async () => {
      await new Promise<void>((done) => setTimeout(done, 20))
    })
    expect(seen.submitted).toEqual([])
    expect(seen.interrupted).toEqual([])
    // A press that crossed a session says nothing in the new one.
    expect(screen.getByTestId('press-dropped').textContent).toBe('')
  })

  it('leaves no record of a press of the previous session that lifted outside the control, so a screen reader acts', async () => {
    const { person, rerender, seen } = await open((host) => {
      host.controls.records.endTurn(SESSION_MAIN)
    })
    await person.type(screen.getByLabelText('Message this session'), 'x')
    rerender(SESSION_BUILD)
    await waitFor(() => {
      expect(shows(SESSION_BUILD)).toBe(true)
    })
    await person.type(screen.getByLabelText('Message this session'), 'ls')
    fireEvent.pointerDown(screen.getByRole('button', { name: 'Send' }), FINGER)
    rerender(SESSION_MAIN)
    await waitFor(() => {
      expect(shows(SESSION_MAIN)).toBe(true)
    })
    const next = await screen.findByRole('button', { name: 'Send' })
    // The finger lifts on the page, outside the control, and no click comes of it.
    fireEvent.pointerUp(document.body, FINGER)
    // An activation that no pointer made, as a screen reader's, acts once the control has settled: the old press
    // left no record to refuse it.
    await settled()
    fireEvent.click(next, { detail: 0 })
    await waitFor(() => {
      expect(seen.submitted).toEqual(['x'])
    })
    expect(screen.getByTestId('press-dropped').textContent).toBe('')
  })

  it('refuses nothing for a press of the previous session that never ended, so an activation by a screen reader acts', async () => {
    const { person, rerender, seen } = await open((host) => {
      host.controls.records.endTurn(SESSION_MAIN)
    })
    await person.type(screen.getByLabelText('Message this session'), 'x')
    rerender(SESSION_BUILD)
    await waitFor(() => {
      expect(shows(SESSION_BUILD)).toBe(true)
    })
    await person.type(screen.getByLabelText('Message this session'), 'ls')
    // The finger goes down on this session's Send and the main session is shown under it: the press never ends.
    fireEvent.pointerDown(screen.getByRole('button', { name: 'Send' }), FINGER)
    rerender(SESSION_MAIN)
    await waitFor(() => {
      expect(shows(SESSION_MAIN)).toBe(true)
    })
    const next = await screen.findByRole('button', { name: 'Send' })
    await settled()
    // An activation that no pointer made acts, though the press of the old mount has no end.
    fireEvent.click(next, { detail: 0 })
    await waitFor(() => {
      expect(seen.submitted).toEqual(['x'])
    })
    expect(screen.getByTestId('press-dropped').textContent).toBe('')
  })

  it('puts the focus back on the control that opened the Send panel after a choice', async () => {
    const { person } = await open()
    await person.type(screen.getByLabelText('Message this session'), 'ls')
    const more = screen.getByRole('button', MORE)
    await person.click(more)
    await person.click(screen.getByRole('button', { name: 'Steer' }))
    // The sheet gives the focus back only when its leave has ended.
    await waitFor(
      () => {
        expect(document.activeElement).toBe(more)
      },
      { timeout: LEAVE_MS }
    )
  })

  it('puts the focus on the line of the send when a choice takes the control that opened the panel away', async () => {
    const { person } = await open()
    const field = screen.getByLabelText('Message this session')
    await person.type(field, 'ls')
    await person.click(screen.getByRole('button', MORE))
    await person.click(screen.getByRole('button', { name: 'Queue' }))
    // The host takes the queued text, the field empties, and Stop takes Send's place with its control.
    await waitFor(() => {
      expect(screen.queryByRole('button', MORE)).toBeNull()
    })
    // The sheet gives the focus back only when its leave has ended, and never to the field.
    await waitFor(
      () => {
        expect(document.activeElement).toBe(screen.getByTestId('send-state'))
      },
      { timeout: LEAVE_MS }
    )
    expect(document.activeElement).not.toBe(field)
  })

  it('puts the focus on the attach control after the picker returns a file', async () => {
    const { person } = await open()
    const attach = screen.getByRole('button', { name: 'Attach a photo or file' })
    await person.click(attach)
    // The picker's return as the page sees it: the input holds the focus while the picker is open,
    // and its change event carries the file. (The upload helper of the test library moves the
    // focus onto the input again after the change, which no browser does for an input not drawn.)
    const input = filesInput()
    act(() => {
      input.focus()
    })
    fireEvent.change(input, { target: { files: [new File(['notes'], 'notes.txt', { type: 'text/plain' })] } })
    // The sheet gives the focus back only when its leave has ended.
    await waitFor(
      () => {
        expect(document.activeElement).toBe(attach)
      },
      { timeout: LEAVE_MS }
    )
  })

  it('attaches a file that returns after another session is shown to no session', async () => {
    const { person, rerender } = await open()
    await person.click(screen.getByRole('button', { name: 'Attach a photo or file' }))
    const input = filesInput()
    rerender(SESSION_BUILD)
    // The system's picker returns while the next session is shown; the file field is still in the page.
    fireEvent.change(input, { target: { files: [new File(['notes'], 'notes.txt', { type: 'text/plain' })] } })
    await waitFor(() => {
      expect(shows(SESSION_BUILD)).toBe(true)
    })
    await act(async () => {
      await new Promise<void>((done) => setTimeout(done, 20))
    })
    expect(screen.queryByText('notes.txt')).toBeNull()
    expect(screen.queryByTestId('draft-attachments')).toBeNull()
    rerender(SESSION_MAIN)
    await waitFor(() => {
      expect(shows(SESSION_MAIN)).toBe(true)
    })
    expect(screen.queryByText('notes.txt')).toBeNull()
    expect(screen.queryByTestId('draft-attachments')).toBeNull()
  })

  it('takes a file that returns after the opening changed in the same session, though attaching is not offered yet', async () => {
    const { person, rerender } = await open()
    const attach = screen.getByRole('button', { name: 'Attach a photo or file' })
    await person.click(attach)
    const input = filesInput()
    rerender(SESSION_MAIN, GRANT)
    // The new opening has not been answered: nothing is offered, and the sheet stays open under it.
    expect(attach).toBeDisabled()
    expect(attach).toHaveAttribute('aria-expanded', 'true')
    fireEvent.change(input, { target: { files: [new File(['notes'], 'notes.txt', { type: 'text/plain' })] } })
    expect(await screen.findByText('notes.txt')).toBeInTheDocument()
  })
})

/** A field and the opener that takes the focus from it, under the guard of `scope`. */
function GuardedField({ scope, restored }: { readonly scope: string; readonly restored: string[] }): ReactNode {
  const area = useRef<HTMLTextAreaElement | null>(null)
  const [text, setText] = useState('')
  const guard = useCompositionGuard(
    area,
    (value) => {
      restored.push(value)
      setText(value)
    },
    scope,
    text
  )
  return (
    <>
      <textarea
        ref={area}
        aria-label="guarded"
        value={text}
        onChange={(event) => {
          setText(event.target.value)
        }}
      />
      <button type="button" onPointerDown={guard.pressed}>
        opener
      </button>
    </>
  )
}

describe("the phone's composition guard across a change of session", () => {
  it('drops what it recorded at the change, so a late check writes nothing into the next session', async () => {
    const restored: string[] = []
    const view = render(<GuardedField scope="main" restored={restored} />)
    const field = screen.getByLabelText<HTMLTextAreaElement>('guarded')
    field.focus()
    fireEvent.compositionStart(field, { data: '' })
    fireEvent.change(field, { target: { value: 'good mornin' } })
    field.setSelectionRange(11, 11)
    fireEvent.compositionUpdate(field, { data: 'mornin' })
    fireEvent.pointerDown(screen.getByRole('button', { name: 'opener' }))

    // The next session is shown before the engine has ended the composition.
    view.rerender(<GuardedField scope="build" restored={restored} />)
    fireEvent.change(field, { target: { value: 'good ' } })
    fireEvent.compositionEnd(field, { data: '' })
    await new Promise<void>((done) => setTimeout(done, 20))
    expect(restored).toEqual([])
  })
})

describe("the phone's composition guard at a send", () => {
  it('puts nothing back after a send made while the whole draft is marked text, and sends it once', async () => {
    const { seen } = await open()
    const field = screen.getByLabelText<HTMLTextAreaElement>('Message this session')
    field.focus()
    fireEvent.compositionStart(field, { data: '' })
    fireEvent.change(field, { target: { value: 'はい' } })
    field.setSelectionRange(2, 2)
    fireEvent.compositionUpdate(field, { data: 'はい' })

    // Send takes the focus from the field with the composition open, and the host's answer empties the field.
    tap(screen.getByRole('button', { name: 'Send' }))
    await waitFor(() => {
      expect(seen.submitted).toEqual(['はい'])
    })
    await waitFor(() => {
      expect(field).toHaveValue('')
    })

    // The engine says nothing of the composition: the guard's wait for its end passes, and the field stays empty.
    await act(async () => {
      await new Promise<void>((done) => setTimeout(done, GUARD_WAIT_MS + 100))
    })
    expect(field).toHaveValue('')
    expect(seen.submitted).toEqual(['はい'])
  })
})

describe("the phone's composition guard after a trip through the terminal view", () => {
  it('guards the field that stands through the conversation, the terminal view and the conversation', async () => {
    const { person } = await open()
    const before = screen.getByLabelText<HTMLTextAreaElement>('Message this session')
    await person.click(screen.getByRole('tab', { name: 'Terminal' }))
    await person.click(screen.getByRole('tab', { name: 'Chat' }))
    const field = await screen.findByLabelText<HTMLTextAreaElement>('Message this session')
    // The terminal view keeps the composer's short form, so one field stands through the trip, with its draft.
    expect(field).toBe(before)

    // A composition in the field, and a press that takes the focus from it.
    field.focus()
    fireEvent.compositionStart(field, { data: '' })
    fireEvent.change(field, { target: { value: 'good mornin' } })
    field.setSelectionRange(11, 11)
    fireEvent.compositionUpdate(field, { data: 'mornin' })
    fireEvent.pointerDown(screen.getByRole('button', { name: 'Attach a photo or file' }))

    // The engine drops the marked text at the blur and says the composition has ended.
    fireEvent.change(field, { target: { value: 'good ' } })
    fireEvent.compositionEnd(field, { data: '' })
    await waitFor(() => {
      expect(field).toHaveValue('good mornin')
    })
  })
})
