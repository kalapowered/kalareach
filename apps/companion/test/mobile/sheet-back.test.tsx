/**
 * The phone's sheets when they may not be dismissed, and when the platform's Back is pressed.
 *
 * The shared sheet stays whole while its close is refused, with no drag that moves it and a cross that
 * is disabled. A sheet that asks for it holds one history entry while it is open, so that the
 * platform's Back closes that sheet and nothing else, and a sheet that its own controls close takes
 * the entry away. The sheet that starts a session holds while the host is being asked.
 *
 * The scripted host stands in for native code and answers what the page asks of it.
 */

import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { createRef, useEffect, useState, type ReactNode } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'

import { AppProvider, useApp } from '../../src/app/state'
import { takeSheetPop } from '../../src/components/sheet-back'
import { Sheet } from '../../src/components/ui'
import { fakeHost } from '../../src/host/fake'
import type { HostPort } from '../../src/host/port'
import { MobileApp } from '../../src/mobile/MobileApp'
import { ANSWER_BOUND_MS, NewSessionSheet } from '../../src/mobile/places/new-session'
import type { Connection } from '../../src/mobile/places/reach'

/** The entry the history stands on before any sheet pushes one. */
const HISTORY_AT_REST: unknown = window.history.state

/**
 * Lets every pop that a sheet asks for as it leaves arrive, before the next case begins. The history
 * drops a pop that is still on its way when an entry is pushed, and the sheets count the pops they
 * asked for: a case that opened a sheet straight after the one before it left one pop counted that
 * never arrived. A case can leave more than one pop on its way (a sheet that left in the case, and the
 * one that the unmount takes away), so the wait is for the history to stand on its entry again, and not
 * for the first `popstate`. A pop that never comes fails the case that lost it, at its own end.
 */
async function historySettled(): Promise<void> {
  await act(async () => {
    await vi.waitFor(
      () => {
        expect(window.history.state, 'a pop that a sheet asked for did not arrive').toBe(HISTORY_AT_REST)
      },
      { timeout: 1000, interval: 5 }
    )
  })
}

afterEach(async () => {
  vi.useRealTimers()
  cleanup()
  localStorage.clear()
  await historySettled()
})

/** The records that are taken now: each call of `say` is added to every one of them, as it is made. */
const records = vi.hoisted(() => new Set<string[]>())

// The application's hook, with its `say` recorded where it is called. Two calls in one task draw one
// message, so a record of what is drawn counts them once: these records count each call.
vi.mock('../../src/app/state', async (importOriginal) => {
  const real = await importOriginal<{ useApp: typeof useApp }>()
  const { useMemo } = await import('react')
  function useRecordedApp(): ReturnType<typeof useApp> {
    const app = real.useApp()
    const { say } = app
    const recording = useMemo<typeof say>(
      () =>
        (...call) => {
          for (const record of records) record.push(call[0])
          say(...call)
        },
      [say]
    )
    return useMemo(() => ({ ...app, say: recording }), [app, recording])
  }
  return { ...real, useApp: useRecordedApp }
})

/** Where a sheet sits at rest. */
const AT_REST = 'translate3d(0, 0px, 0)'

/** A pointer event at a height, with the time it happened, so a gesture means the same on every machine. */
function gesture(type: string, clientY: number, timeStamp: number): PointerEvent {
  const event = new PointerEvent(type, { bubbles: true, clientY })
  Object.defineProperty(event, 'timeStamp', { value: timeStamp })
  return event
}

/** Waits until a sheet has come to rest over the screen. */
async function arrived(sheet: HTMLElement): Promise<void> {
  await waitFor(() => {
    expect(sheet).toHaveAttribute('data-presentation', 'here')
  })
}

/** The phone application on Android, with a person ready to drive it. */
function startApp(answer?: 'held' | 'unknown', told: string[] = []) {
  const { port, controls } = fakeHost()
  controls.withDefaultShell('managed', 'default')
  if (answer !== undefined) controls.withCreateAnswer(answer)
  const person = userEvent.setup()
  render(
    <AppProvider port={port}>
      <MobileApp surface="android" storage={null} />
      <Told into={told} />
    </AppProvider>
  )
  return { person, controls }
}

/** Opens the sheet that starts a session from the sessions place, and waits until it is at rest. */
async function openNewSession(person: ReturnType<typeof userEvent.setup>): Promise<HTMLElement> {
  await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
  await person.click(await screen.findByTestId('new-session-control'))
  const sheet = await screen.findByRole('dialog', { name: 'New session' })
  await arrived(sheet)
  return sheet
}

/** Presses the platform's Back. */
function pressBack(): void {
  act(() => {
    window.history.back()
  })
}

describe('a sheet that may not be dismissed now', () => {
  it('does not follow a drag, has a disabled cross, and ignores Escape and its scrim', async () => {
    const onClose = vi.fn()
    render(
      <Sheet open held title="Waiting" closeLabel="Close waiting" onClose={onClose}>
        <p>Body</p>
      </Sheet>
    )
    const sheet = await screen.findByRole('dialog', { name: 'Waiting' })
    await arrived(sheet)
    expect(screen.getByRole('button', { name: 'Close waiting' })).toBeDisabled()

    const grip = screen.getByTestId('sheet-grip')
    act(() => {
      grip.dispatchEvent(gesture('pointerdown', 200, 1_000))
    })
    act(() => {
      grip.dispatchEvent(gesture('pointermove', 380, 1_016))
    })
    expect(sheet.style.transform).toBe(AT_REST)
    act(() => {
      grip.dispatchEvent(gesture('pointerup', 380, 1_032))
    })
    expect(sheet.style.transform).toBe(AT_REST)
    expect(sheet).toHaveAttribute('data-presentation', 'here')

    fireEvent.keyDown(document, { key: 'Escape' })
    fireEvent.click(screen.getByTestId('sheet-scrim'))
    expect(onClose).not.toHaveBeenCalled()
  })

  it('asks for the close again once it is no longer held', async () => {
    const onClose = vi.fn()
    const { rerender } = render(
      <Sheet open held title="Waiting" closeLabel="Close waiting" onClose={onClose}>
        <p>Body</p>
      </Sheet>
    )
    const sheet = await screen.findByRole('dialog', { name: 'Waiting' })
    await arrived(sheet)
    rerender(
      <Sheet open title="Waiting" closeLabel="Close waiting" onClose={onClose}>
        <p>Body</p>
      </Sheet>
    )
    const cross = screen.getByRole('button', { name: 'Close waiting' })
    expect(cross).toBeEnabled()
    fireEvent.click(cross)
    expect(onClose).toHaveBeenCalledTimes(1)
  })

  it('goes back to rest where a dismissal that was asked for is refused for another reason', async () => {
    const onClose = vi.fn()
    render(
      <Sheet open title="Refusing" closeLabel="Close refusing" onClose={onClose}>
        <p>Body</p>
      </Sheet>
    )
    const sheet = await screen.findByRole('dialog', { name: 'Refusing' })
    await arrived(sheet)
    const grip = screen.getByTestId('sheet-grip')
    act(() => {
      grip.dispatchEvent(gesture('pointerdown', 100, 1_000))
    })
    act(() => {
      grip.dispatchEvent(gesture('pointermove', 450, 1_016))
    })
    expect(sheet.style.transform).toBe('translate3d(0, 350px, 0)')
    act(() => {
      grip.dispatchEvent(gesture('pointerup', 450, 1_032))
    })
    // The sheet was asked to close, and the one who owns it did not.
    expect(onClose).toHaveBeenCalledTimes(1)
    await arrived(sheet)
    expect(sheet.style.transform).toBe(AT_REST)
    expect(sheet).toHaveAttribute('data-open', 'true')
  })

  it('lets go of a drag that is under a finger when it becomes held', async () => {
    const onClose = vi.fn()
    const { rerender } = render(
      <Sheet open title="Waiting" closeLabel="Close waiting" onClose={onClose}>
        <p>Body</p>
      </Sheet>
    )
    const sheet = await screen.findByRole('dialog', { name: 'Waiting' })
    await arrived(sheet)
    const grip = screen.getByTestId('sheet-grip')
    act(() => {
      grip.dispatchEvent(gesture('pointerdown', 200, 1_000))
    })
    act(() => {
      grip.dispatchEvent(gesture('pointermove', 320, 1_016))
    })
    expect(sheet.style.transform).toBe('translate3d(0, 120px, 0)')

    rerender(
      <Sheet open held title="Waiting" closeLabel="Close waiting" onClose={onClose}>
        <p>Body</p>
      </Sheet>
    )
    await arrived(sheet)
    expect(sheet.style.transform).toBe(AT_REST)
    // The finger lets go far down the screen: it holds nothing now, and nothing is asked.
    act(() => {
      grip.dispatchEvent(gesture('pointerup', 600, 1_048))
    })
    expect(onClose).not.toHaveBeenCalled()
    expect(sheet.style.transform).toBe(AT_REST)
  })
})

describe('a sheet that was told to close, while it leaves', () => {
  it('takes no press and no focus from the moment it is dismissed', async () => {
    const onClose = vi.fn()
    const { rerender } = render(
      <Sheet open title="Leaving" closeLabel="Close leaving" onClose={onClose}>
        <button type="button">Inside</button>
      </Sheet>
    )
    const sheet = await screen.findByRole('dialog', { name: 'Leaving' })
    await arrived(sheet)
    expect(sheet).not.toHaveAttribute('inert')
    rerender(
      <Sheet open={false} title="Leaving" closeLabel="Close leaving" onClose={onClose}>
        <button type="button">Inside</button>
      </Sheet>
    )
    expect(sheet).toHaveAttribute('data-open', 'false')
    expect(sheet).toHaveAttribute('inert')
  })

  it('sends no second request where Start is pressed after an outcome that nobody knows', async () => {
    const { person, controls } = startApp('unknown')
    const sheet = await openNewSession(person)
    const start = within(sheet).getByRole('button', { name: 'Start' })
    await person.click(start)
    await waitFor(() => {
      expect(sheet).toHaveAttribute('data-open', 'false')
    })
    // The sheet stands while it leaves, and Start is ready in it: a press now is no request.
    expect(start).toBeEnabled()
    fireEvent.click(start)
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 30))
    })
    expect(controls.sessionCreates).toHaveLength(1)
  })
})

describe('the sheet that starts a session, while the host is asked', () => {
  it('has a disabled cross and no drag that moves it', async () => {
    const { person, controls } = startApp('held')
    const sheet = await openNewSession(person)
    await person.click(within(sheet).getByRole('button', { name: 'Start' }))
    await within(sheet).findByRole('button', { name: 'Starting…' })
    expect(within(sheet).getByRole('button', { name: 'Close new session' })).toBeDisabled()

    const grip = screen.getByTestId('sheet-grip')
    act(() => {
      grip.dispatchEvent(gesture('pointerdown', 200, 1_000))
    })
    act(() => {
      grip.dispatchEvent(gesture('pointermove', 380, 1_016))
    })
    expect(sheet.style.transform).toBe(AT_REST)
    act(() => {
      grip.dispatchEvent(gesture('pointerup', 380, 1_032))
    })
    expect(sheet).toHaveAttribute('data-open', 'true')
    expect(sheet.style.transform).toBe(AT_REST)
    expect(controls.sessionCreates).toHaveLength(1)
  })

  it('lets go of a drag that was under the finger when the wait began, and returns to rest', async () => {
    const { person } = startApp('held')
    const sheet = await openNewSession(person)
    const grip = screen.getByTestId('sheet-grip')
    act(() => {
      grip.dispatchEvent(gesture('pointerdown', 200, 1_000))
    })
    act(() => {
      grip.dispatchEvent(gesture('pointermove', 320, 1_016))
    })
    expect(sheet.style.transform).toBe('translate3d(0, 120px, 0)')
    fireEvent.click(within(sheet).getByRole('button', { name: 'Start' }))
    await within(sheet).findByRole('button', { name: 'Starting…' })
    await arrived(sheet)
    expect(sheet.style.transform).toBe(AT_REST)
  })
})

describe('the history entry of a sheet', () => {
  it('is held only by a sheet that asks for it, and a Back asks that sheet to close', async () => {
    const before: unknown = window.history.state
    const plain = vi.fn()
    const first = render(
      <Sheet open title="Plain" closeLabel="Close plain" onClose={plain}>
        <p>Body</p>
      </Sheet>
    )
    await screen.findByRole('dialog', { name: 'Plain' })
    expect(window.history.state).toEqual(before)
    first.unmount()

    const onClose = vi.fn()
    render(
      <Sheet open backEntry title="Entry" closeLabel="Close entry" onClose={onClose}>
        <p>Body</p>
      </Sheet>
    )
    await screen.findByRole('dialog', { name: 'Entry' })
    expect(window.history.state).toEqual({ kr: 'sheet' })
    pressBack()
    await waitFor(() => {
      expect(onClose).toHaveBeenCalledTimes(1)
    })
  })

  it('closes only the sheet that opened last where two are open, and the next Back the other', async () => {
    const lower = vi.fn()
    const upper = vi.fn()
    render(
      <>
        <Sheet open backEntry title="Lower" closeLabel="Close lower" onClose={lower}>
          <p>One</p>
        </Sheet>
        <Sheet open backEntry title="Upper" closeLabel="Close upper" onClose={upper}>
          <p>Two</p>
        </Sheet>
      </>
    )
    await screen.findByRole('dialog', { name: 'Upper' })
    pressBack()
    await waitFor(() => {
      expect(upper).toHaveBeenCalledTimes(1)
    })
    expect(lower).not.toHaveBeenCalled()
    pressBack()
    await waitFor(() => {
      expect(lower).toHaveBeenCalledTimes(1)
    })
    expect(upper).toHaveBeenCalledTimes(1)
  })

  it('closes the sheet that starts a session on the platform’s Back, and the place stays', async () => {
    const { person } = startApp()
    await openNewSession(person)
    pressBack()
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'New session' })).toBeNull()
    })
    expect(screen.getByRole('heading', { level: 1 })).toHaveTextContent('Sessions')
    expect(screen.getByTestId('new-session-control')).toBeInTheDocument()
  })

  it('takes its entry away when its cross closes it, so that no stray entry stays', async () => {
    const before: unknown = window.history.state
    const { person } = startApp()
    const sheet = await openNewSession(person)
    expect(window.history.state).toEqual({ kr: 'sheet' })
    await person.click(within(sheet).getByRole('button', { name: 'Close new session' }))
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'New session' })).toBeNull()
    })
    await waitFor(() => {
      expect(window.history.state).toEqual(before)
    })
    expect(screen.getByRole('heading', { level: 1 })).toHaveTextContent('Sessions')
  })
})

const HERE: Connection = { connected: true, environmentId: 'env-a', reference: 'ref-a' }
const ELSEWHERE: Connection = { connected: true, environmentId: 'env-b', reference: 'ref-b' }
const opener = createRef<HTMLElement>()

/** The message in passing, as the application holds it. */
function Said(): ReactNode {
  const { toast } = useApp()
  return <p data-testid="said">{toast?.text ?? ''}</p>
}

/** The sheet that starts a session, over `connection`, with the message in passing beside it and the record of each one said. */
function sheetOver(
  port: HostPort,
  connection: Connection,
  onClose: () => void,
  told: string[]
): ReactNode {
  return (
    <AppProvider port={port}>
      <NewSessionSheet
        open
        surface="android"
        computer="studio"
        several={false}
        folders={[]}
        connection={connection}
        mayStart
        opener={opener}
        onClose={onClose}
        onOpenComputers={() => undefined}
        onStarted={() => undefined}
        onUnknown={() => undefined}
      />
      <Said />
      <Told into={told} />
    </AppProvider>
  )
}

/** Gives a second message the time that it would need to come. */
async function later(): Promise<void> {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 100))
  })
}

/**
 * Waits until what was said in passing, as `read` gives it, is exactly `words`, and shows that nothing
 * more is said after it (`pause` gives a second message the time that it would need). The record is
 * made at each call of `say`, and a message that comes later is not in it yet: every case that asserts
 * what was said reads the record through this, or through `toldNothing`.
 */
async function toldExactly(
  read: () => readonly string[],
  words: readonly unknown[],
  pause: () => Promise<void> = later
): Promise<void> {
  await waitFor(() => {
    expect(read()).toEqual(words)
  })
  await pause()
  expect(read()).toEqual(words)
}

/** Shows that nothing was said in passing: it gives a message the time that it would need to come, then reads the record. */
async function toldNothing(told: readonly string[]): Promise<void> {
  await later()
  expect(told).toEqual([])
}

function gate(): { readonly promise: Promise<void>; readonly open: () => void } {
  let open: () => void = () => undefined
  const promise = new Promise<void>((resolve) => {
    open = resolve
  })
  return { promise, open }
}

describe('the sheet that starts a session, where the connection changes under it', () => {
  it('says once that nothing was started where the connection changed before the request left', async () => {
    const { port, controls } = fakeHost()
    controls.withDefaultShell('managed', 'default')
    const wait = gate()
    const slow: HostPort = { ...port, hostInfo: () => wait.promise.then(() => port.hostInfo()) }
    const onClose = vi.fn()
    const told: string[] = []
    const { rerender } = render(sheetOver(slow, HERE, onClose, told))
    const sheet = await screen.findByRole('dialog', { name: 'New session' })
    await arrived(sheet)
    fireEvent.click(within(sheet).getByRole('button', { name: 'Start' }))
    await within(sheet).findByRole('button', { name: 'Starting…' })
    rerender(sheetOver(slow, ELSEWHERE, onClose, told))
    expect(onClose).toHaveBeenCalled()
    await act(async () => {
      wait.open()
      await wait.promise
    })
    await waitFor(() => {
      expect(screen.getByTestId('said').textContent).toBe('Not started. The connection changed.')
    })
    // The message was said once.
    await toldExactly(() => told, ['Not started. The connection changed.'])
    expect(controls.sessionCreates).toHaveLength(0)
  })

  it('says the same once where the first read failed after the connection changed, and not the failure’s words', async () => {
    const { port, controls } = fakeHost()
    controls.withDefaultShell('managed', 'default')
    const wait = gate()
    const failing: HostPort = {
      ...port,
      hostInfo: () => wait.promise.then(() => Promise.reject(new Error('the link broke')))
    }
    const onClose = vi.fn()
    const told: string[] = []
    const { rerender } = render(sheetOver(failing, HERE, onClose, told))
    const sheet = await screen.findByRole('dialog', { name: 'New session' })
    await arrived(sheet)
    fireEvent.click(within(sheet).getByRole('button', { name: 'Start' }))
    await within(sheet).findByRole('button', { name: 'Starting…' })
    rerender(sheetOver(failing, ELSEWHERE, onClose, told))
    await act(async () => {
      wait.open()
      await wait.promise
    })
    await waitFor(() => {
      expect(screen.getByTestId('said').textContent).toBe('Not started. The connection changed.')
    })
    // The message was said once.
    await toldExactly(() => told, ['Not started. The connection changed.'])
    expect(controls.sessionCreates).toHaveLength(0)
  })

  it('says the same once where the first read ran into its time limit after the connection changed, and not that the computer did not answer', async () => {
    const { port, controls } = fakeHost()
    controls.withDefaultShell('managed', 'default')
    const wait = gate()
    const slow: HostPort = { ...port, hostInfo: () => wait.promise.then(() => port.hostInfo()) }
    const onClose = vi.fn()
    const told: string[] = []
    const { rerender } = render(sheetOver(slow, HERE, onClose, told))
    const sheet = await screen.findByRole('dialog', { name: 'New session' })
    await arrived(sheet)
    // The case's clock takes the wait for an answer; the page's other timers stay as they are.
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    act(() => {
      fireEvent.click(within(sheet).getByRole('button', { name: 'Start' }))
    })
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0)
    })
    rerender(sheetOver(slow, ELSEWHERE, onClose, told))
    await act(async () => {
      await vi.advanceTimersByTimeAsync(ANSWER_BOUND_MS)
    })
    expect(screen.getByTestId('said').textContent).toBe('Not started. The connection changed.')
    // The message was said once. The waits of the helper are the page's own time from here on, which the
    // case's clock would stand in the way of.
    vi.useRealTimers()
    await toldExactly(() => told, ['Not started. The connection changed.'])
    expect(controls.sessionCreates).toHaveLength(0)
  })

  it('says only that it is not known where the connection changed while the request was out', async () => {
    const { port, controls } = fakeHost()
    controls.withDefaultShell('managed', 'default')
    controls.withCreateAnswer('unknown')
    const wait = gate()
    let sent = false
    const slow: HostPort = {
      ...port,
      sessionCreate: (...args: Parameters<HostPort['sessionCreate']>) => {
        sent = true
        return wait.promise.then(() => port.sessionCreate(...args))
      }
    }
    // The connection names the environment that the stand-in host owns, as a paired computer's does:
    // the host refuses a request for any other, and its refusal is not an answer that is not known.
    const own: Connection = { ...HERE, environmentId: (await port.hostInfo()).environment_id }
    const told: string[] = []
    const { rerender } = render(sheetOver(slow, own, vi.fn(), told))
    const sheet = await screen.findByRole('dialog', { name: 'New session' })
    await arrived(sheet)
    fireEvent.click(within(sheet).getByRole('button', { name: 'Start' }))
    await waitFor(() => {
      expect(sent).toBe(true)
    })
    rerender(sheetOver(slow, ELSEWHERE, vi.fn(), told))
    await act(async () => {
      wait.open()
      await wait.promise
    })
    await waitFor(() => {
      expect(screen.getByTestId('said').textContent).toBe('Not known whether the session started.')
    })
  })
})

/** Every message in passing, in order: one entry in each record that is taken for each call of `say`. */
function Told({ into }: { readonly into: string[] }): ReactNode {
  useEffect(() => {
    records.add(into)
    return () => {
      records.delete(into)
    }
  }, [into])
  return null
}

/** The sheet that starts a session, which stays open until it is asked to close, as a place holds it. */
function Closable({ port, told }: { readonly port: HostPort; readonly told: string[] }): ReactNode {
  const [open, setOpen] = useState(true)
  return (
    <AppProvider port={port}>
      <NewSessionSheet
        open={open}
        surface="android"
        computer="studio"
        several={false}
        folders={[]}
        connection={HERE}
        mayStart
        opener={opener}
        onClose={() => {
          setOpen(false)
        }}
        onOpenComputers={() => undefined}
        onStarted={() => undefined}
        onUnknown={() => undefined}
      />
      <Told into={told} />
    </AppProvider>
  )
}

describe('the sheet that starts a session, where the person leaves by Back before the request leaves', () => {
  it('says once that it was not started, where Start was pressed and the first read is still out', async () => {
    const { port, controls } = fakeHost()
    controls.withDefaultShell('managed', 'default')
    const wait = gate()
    let read = false
    const slow: HostPort = {
      ...port,
      hostInfo: () => {
        read = true
        return wait.promise.then(() => port.hostInfo())
      }
    }
    const told: string[] = []
    render(<Closable port={slow} told={told} />)
    const sheet = await screen.findByRole('dialog', { name: 'New session' })
    await arrived(sheet)
    fireEvent.click(within(sheet).getByRole('button', { name: 'Start' }))
    await within(sheet).findByRole('button', { name: 'Starting…' })
    await waitFor(() => {
      expect(read, 'the first read is out').toBe(true)
    })
    pressBack()
    await waitFor(() => {
      expect(sheet).toHaveAttribute('data-open', 'false')
    })
    await act(async () => {
      wait.open()
      await wait.promise
    })
    await toldExactly(() => told, ['Not started.'])
    expect(controls.sessionCreates, 'the request did not leave').toHaveLength(0)
  })

  it('sends nothing where the first read answers after the Back and before anything is drawn, and says once that it was not started', async () => {
    const { port, controls } = fakeHost()
    controls.withDefaultShell('managed', 'default')
    const wait = gate()
    let read = false
    let answered = false
    const slow: HostPort = {
      ...port,
      hostInfo: () => {
        read = true
        return wait.promise
          .then(() => port.hostInfo())
          .then((info) => {
            answered = true
            return info
          })
      }
    }
    const told: string[] = []
    render(<Closable port={slow} told={told} />)
    const sheet = await screen.findByRole('dialog', { name: 'New session' })
    await arrived(sheet)
    fireEvent.click(within(sheet).getByRole('button', { name: 'Start' }))
    await within(sheet).findByRole('button', { name: 'Starting…' })
    await waitFor(() => {
      expect(read, 'the first read is out').toBe(true)
    })
    // Nothing is drawn inside one act scope until it ends, so the sheet's own cleanup has not run when the
    // answer arrives: only the Back itself can have ended the sitting. The Back is given to the sheets as the
    // application gives it, by the event; the entry it takes is then put away by a Back of the history.
    await act(async () => {
      expect(takeSheetPop(new PopStateEvent('popstate')), 'the Back took the sheet’s entry').toBe(true)
      wait.open()
      await vi.waitFor(() => {
        expect(answered, 'the first read was answered').toBe(true)
      })
      // The rest of the answer's way is microtasks, which all run before this timer does.
      await new Promise((resolve) => setTimeout(resolve, 0))
      expect(controls.sessionCreates, 'nothing was sent before anything was drawn').toHaveLength(0)
    })
    await toldExactly(() => told, ['Not started.'])
    expect(sheet).toHaveAttribute('data-open', 'false')
    expect(controls.sessionCreates, 'the request did not leave').toHaveLength(0)
    pressBack()
  })

  it('says nothing where Start was never pressed', async () => {
    const { port, controls } = fakeHost()
    controls.withDefaultShell('managed', 'default')
    const told: string[] = []
    render(<Closable port={port} told={told} />)
    const sheet = await screen.findByRole('dialog', { name: 'New session' })
    await arrived(sheet)
    pressBack()
    await waitFor(() => {
      expect(sheet).toHaveAttribute('data-open', 'false')
    })
    await toldNothing(told)
    expect(controls.sessionCreates).toHaveLength(0)
  })
})

describe('the platform’s Back while a sheet holds its own controls', () => {
  it('closes a held sheet, and pushes no entry back where it takes the one it holds', async () => {
    const before: unknown = window.history.state
    const onClose = vi.fn()
    render(
      <Sheet open held backEntry title="Held" closeLabel="Close held" onClose={onClose}>
        <p>Body</p>
      </Sheet>
    )
    await screen.findByRole('dialog', { name: 'Held' })
    expect(window.history.state).toEqual({ kr: 'sheet' })
    pressBack()
    await waitFor(() => {
      expect(onClose).toHaveBeenCalledTimes(1)
    })
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 30))
    })
    // The entry went with the Back and none came in its place: the Back after it is the place's own.
    expect(window.history.state).toEqual(before)
    expect(onClose).toHaveBeenCalledTimes(1)
  })

  it('closes the sheet that starts a session while the host is asked, says the outcome once in passing, and sends nothing again', async () => {
    const told: string[] = []
    const { person, controls } = startApp('held', told)
    const sheet = await openNewSession(person)
    await person.click(within(sheet).getByRole('button', { name: 'Start' }))
    await within(sheet).findByRole('button', { name: 'Starting…' })
    pressBack()
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'New session' })).toBeNull()
    })
    expect(screen.getByRole('heading', { level: 1 })).toHaveTextContent('Sessions')
    expect(controls.sessionCreates).toHaveLength(1)
    // The host answers after the person left the sheet: one message says it, and nothing moves.
    act(() => {
      controls.answerHeldCreates()
    })
    const started = (): string[] => told.filter((text) => /^Session \d+ started\.$/.test(text))
    // One message says the session started.
    await toldExactly(started, [expect.stringMatching(/^Session \d+ started\.$/)])
    expect(screen.getByRole('heading', { level: 1 })).toHaveTextContent('Sessions')
    expect(controls.sessionCreates).toHaveLength(1)
  })
})
