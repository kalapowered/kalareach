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
import { useCompositionGuard } from '../../src/mobile/session/composition-guard'
import { LONG_PRESS_MS } from '../../src/mobile/session/long-press'
import { STOP_QUIET_MS } from '../../src/mobile/session/SendControl'
import { MobileSession } from '../../src/mobile/views/MobileSession'
import { useLifecycle } from '../../src/mobile/useLifecycle'

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
// The build session's agent offers neither Steer nor Queue, and runs no turn: nothing stands behind Send.
const SESSION_BUILD = '8a7b6c50-22bb-4c3d-8e4f-000000000102'

type Host = ReturnType<typeof fakeHost>

function OnSession({ sessionId }: { readonly sessionId: string }): ReactNode {
  const lifecycle = useLifecycle(null)
  return (
    <MobileSession sessionId={sessionId} surface="ios" lifecycle={lifecycle} connected={true} onBack={() => undefined} />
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
  /** Shows another session in the same screen, as the app does: no new mount. */
  rerender: (sessionId: string) => void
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
  const under = (id: string) => (
    <AppProvider port={port}>
      <OnSession sessionId={id} />
    </AppProvider>
  )
  const view = render(under(sessionId))
  if (sessionId === SESSION_MAIN) await screen.findByText('Find why the reconnect test is flaky.')
  else await screen.findByLabelText('Message this session')
  return {
    host,
    seen,
    person,
    rerender: (next) => {
      view.rerender(under(next))
    }
  }
}

const FINGER = { pointerId: 1, isPrimary: true, pointerType: 'touch', clientX: 10, clientY: 10 } as const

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

describe("the phone's Stop beside Send", () => {
  it('ignores the second tap of a double tap, and interrupts once after the quiet time', async () => {
    const { seen, person } = await open()
    await person.type(screen.getByLabelText('Message this session'), 'ls')
    const send = screen.getByRole('button', { name: 'Send' })
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })

    // The host takes the text while the turn runs, the field empties, and Stop stands in Send's place.
    tap(send)
    await until(stopShown)
    const stop = screen.getByTestId('composer-interrupt')
    tap(stop)
    await turns(50)
    expect(seen.interrupted).toEqual([])
    expect(stop).toHaveAttribute('aria-disabled', 'true')

    act(() => {
      vi.advanceTimersByTime(STOP_QUIET_MS)
    })
    expect(stop).not.toHaveAttribute('aria-disabled')
    tap(stop)
    await until(() => seen.interrupted.length > 0)
    expect(seen.interrupted).toHaveLength(1)
  })

  it('ignores the click of a press that was already down when Stop took the slot', async () => {
    const { seen, person } = await open()
    const field = screen.getByLabelText('Message this session')
    await person.type(field, 'ls')
    const send = screen.getByRole('button', { name: 'Send' })
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })

    // The finger goes down on Send, the field empties under it, and Stop takes the slot.
    fireEvent.pointerDown(send, FINGER)
    fireEvent.change(field, { target: { value: '' } })
    await until(stopShown)
    const stop = screen.getByTestId('composer-interrupt')
    act(() => {
      vi.advanceTimersByTime(STOP_QUIET_MS)
    })
    fireEvent.pointerUp(stop, FINGER)
    fireEvent.click(stop, { detail: 1 })
    await turns(50)
    expect(seen.interrupted).toEqual([])

    // The next press begins on Stop and is a press on Stop.
    tap(stop)
    await until(() => seen.interrupted.length > 0)
    expect(seen.interrupted).toHaveLength(1)
  })

  it('acts on a click that has no pointer press before it, on Send and on an armed Stop', async () => {
    const { seen, person } = await open()
    await person.type(screen.getByLabelText('Message this session'), 'ls')
    act(() => {
      screen.getByRole('button', { name: 'Send' }).click()
    })
    await waitFor(() => {
      expect(seen.submitted).toEqual(['ls'])
    })

    const stop = await screen.findByTestId('composer-interrupt')
    await waitFor(
      () => {
        expect(stop).not.toHaveAttribute('aria-disabled')
      },
      { timeout: 3000 }
    )
    act(() => {
      stop.click()
    })
    await waitFor(() => {
      expect(seen.interrupted).toHaveLength(1)
    })
  })

  it('puts the focus on the field when Stop takes the slot from under Send, so a second Enter interrupts nothing', async () => {
    const { seen, person } = await open()
    const field = screen.getByLabelText('Message this session')
    await person.type(field, 'ls')
    const send = screen.getByRole('button', { name: 'Send' })
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })

    // Enter on a focused button is a click with no pointer press.
    act(() => {
      send.focus()
    })
    fireEvent.click(send)
    await until(stopShown)
    expect(document.activeElement).toBe(field)

    // The second Enter goes where the focus is: a button would take it as a click.
    const second = document.activeElement
    fireEvent.keyDown(second ?? document.body, { key: 'Enter' })
    if (second instanceof HTMLButtonElement) fireEvent.click(second)
    await turns(50)
    expect(seen.interrupted).toEqual([])
  })

  it('sends nothing for a press that began on Stop as the turn ends', async () => {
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
    await act(async () => {
      await new Promise<void>((done) => setTimeout(done, 0))
    })
    expect(seen.submitted).toEqual([])
    expect(seen.interrupted).toEqual([])
  })
})

describe("the phone's long press on Send", () => {
  it('owns its whole press: a pointer that left and came back sends nothing at its release', async () => {
    const { seen, person } = await open()
    await person.type(screen.getByLabelText('Message this session'), 'ls')
    const send = screen.getByRole('button', { name: 'Send' })
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })

    fireEvent.pointerDown(send, FINGER)
    act(() => {
      vi.advanceTimersByTime(LONG_PRESS_MS + 1)
    })
    fireEvent.pointerLeave(send, FINGER)
    act(() => {
      vi.advanceTimersByTime(5000)
    })
    fireEvent.pointerUp(send, FINGER)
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
    // The pointer is released over the page, and the click goes to what holds both ends of the press.
    fireEvent.pointerUp(document.body, FINGER)
    fireEvent.click(document.body, { detail: 1 })
    await turns(50)
    expect(seen.submitted).toEqual([])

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
})

const MORE = { name: 'More ways to send' }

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
    expect(screen.queryAllByRole('group', MORE)).toHaveLength(1)

    // The field empties, Stop takes the slot and the panel cannot show; a letter after it is no press.
    await person.clear(field)
    await person.type(field, 'x')
    expect(screen.queryAllByRole('group', MORE)).toHaveLength(0)
    expect(screen.getByRole('button', MORE)).toHaveAttribute('aria-expanded', 'false')
    expect(screen.getByRole('button', MORE)).not.toHaveAttribute('aria-haspopup')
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
    await screen.findByText('Find why the reconnect test is flaky.')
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
    await screen.findByText('Find why the reconnect test is flaky.')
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
  })

  it('puts the focus back on the control that opened the Send panel after a choice', async () => {
    const { person } = await open()
    await person.type(screen.getByLabelText('Message this session'), 'ls')
    const more = screen.getByRole('button', MORE)
    await person.click(more)
    await person.click(screen.getByRole('button', { name: 'Steer' }))
    expect(document.activeElement).toBe(more)
  })

  it('puts the focus on the field when a choice takes the control that opened the panel away', async () => {
    const { person } = await open()
    const field = screen.getByLabelText('Message this session')
    await person.type(field, 'ls')
    await person.click(screen.getByRole('button', MORE))
    await person.click(screen.getByRole('button', { name: 'Queue' }))
    // The host takes the queued text, the field empties, and Stop takes Send's place with its control.
    await waitFor(() => {
      expect(screen.queryByRole('button', MORE)).toBeNull()
    })
    expect(document.activeElement).toBe(field)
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
    expect(document.activeElement).toBe(attach)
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
    true,
    scope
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
