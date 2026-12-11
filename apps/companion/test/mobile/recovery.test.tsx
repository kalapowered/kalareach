/**
 * A draft that came back through a break is bound to its conversation again, once the host says
 * where that conversation stands (KR-ACC-012).
 *
 * The draft is durable and the association is not: a suspension, a network change and a restart
 * each take the association away and leave the text. These render the shell that ships against the
 * scripted host and hold it to the other half: when contact is back the shell asks the host about
 * every draft it is keeping, in or out of the session on screen, and a draft whose conversation is
 * unchanged can be sent from again, a moved one is the person's to settle, and one whose read
 * failed is left exactly as it was. Nothing here ever sends anything on the person's behalf.
 */

import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it, vi } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { FakeDraftStore } from '../../src/host/fake-drafts'
import type { HostPort } from '../../src/host/port'
import { MobileApp } from '../../src/mobile/MobileApp'
import { openRow } from './open-row'

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/**
 * The observation's own seam. The session's bar reads the session too, with the same call and the
 * same arguments, so a count of the host's reads or a failure armed on them cannot say whose they
 * are. The observation is told apart where it starts: each start is counted, and `inside` is true
 * while it makes its first call, which it makes before it first waits.
 */
const observation = vi.hoisted(() => ({ started: [] as string[], inside: false }))

vi.mock('../../src/mobile/model/rebind', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../src/mobile/model/rebind')>()
  return {
    ...actual,
    observeSession: (...given: Parameters<typeof actual.observeSession>) => {
      observation.started.push(given[1])
      observation.inside = true
      try {
        return actual.observeSession(...given)
      } finally {
        observation.inside = false
      }
    }
  }
})

/** A port whose read of a session fails the first `times` times the observation makes it, as a host out of reach does. */
function observationUnreachableAtFirst(port: HostPort, times: number): HostPort {
  let failures = 0
  return {
    ...port,
    sessionRead: (params) => {
      if (observation.inside && failures < times) {
        failures += 1
        return Promise.reject({ code: 'UNAVAILABLE', message: 'The host did not answer.', user_action: 'retry' })
      }
      return port.sessionRead(params)
    }
  }
}

/** A storage that behaves like the device's own, so a test can restart the application over it. */
function fakeStorage(): Storage {
  const values = new Map<string, string>()
  return {
    get length() {
      return values.size
    },
    clear: () => {
      values.clear()
    },
    getItem: (key: string) => values.get(key) ?? null,
    key: (index: number) => [...values.keys()][index] ?? null,
    removeItem: (key: string) => {
      values.delete(key)
    },
    setItem: (key: string, value: string) => {
      values.set(key, value)
    }
  }
}

/** The page coming back to the front, which is what a suspension and a resume look like to it. */
function comeBack(): void {
  act(() => {
    document.dispatchEvent(new Event('visibilitychange'))
  })
}

/** A read of a session that fails the first `times` times it is asked, as a host out of reach does. */
function unreachableAtFirst(port: HostPort, times: number): { port: HostPort; asked: string[] } {
  const asked: string[] = []
  let failures = 0
  return {
    asked,
    port: {
      ...port,
      sessionRead: (params) => {
        asked.push((params as { session_id?: string }).session_id ?? '')
        if (failures < times) {
          failures += 1
          return Promise.reject({ code: 'UNAVAILABLE', message: 'The host did not answer.', user_action: 'retry' })
        }
        return port.sessionRead(params)
      }
    }
  }
}

/** A read of a session that fails until the case lets it through, as a host out of reach does. */
function unreachableUntilReached(port: HostPort): { port: HostPort; asked: string[]; reach: () => void } {
  const asked: string[] = []
  let reached = false
  return {
    asked,
    reach: () => {
      reached = true
    },
    port: {
      ...port,
      sessionRead: (params) => {
        asked.push((params as { session_id?: string }).session_id ?? '')
        if (!reached) {
          return Promise.reject({ code: 'UNAVAILABLE', message: 'The host did not answer.', user_action: 'retry' })
        }
        return port.sessionRead(params)
      }
    }
  }
}

/** Moves the clock a case holds still, with everything that settles on the way. */
async function advance(ms: number): Promise<void> {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms)
  })
}

/** A promise a test settles when it chooses, for a read that is on its way. */
function deferred(): { promise: Promise<void>; release: () => void } {
  let release: () => void = () => undefined
  const promise = new Promise<void>((resolve) => {
    release = resolve
  })
  return { promise, release }
}

/** Lets what a settled promise sets off run, inside the act it is called from. */
async function flush(): Promise<void> {
  for (let tick = 0; tick < 50; tick += 1) {
    await Promise.resolve()
  }
}

async function openMainSession(person: ReturnType<typeof userEvent.setup>): Promise<HTMLElement> {
  await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
  await openRow(person)
  return await screen.findByLabelText('Message this session')
}

function shell(port: HostPort, storage: Storage) {
  return (
    <AppProvider port={port}>
      <MobileApp surface="ios" storage={storage} />
    </AppProvider>
  )
}

afterEach(() => {
  cleanup()
  observation.started.length = 0
  vi.useRealTimers()
  window.history.replaceState(null, '', '/')
})

describe('a draft that came back is bound again when the host has said where it stands (KR-ACC-012)', () => {
  it('binds a draft kept across a restart, and sends nothing to do it', async () => {
    const person = userEvent.setup()
    const storage = fakeStorage()
    const device = new FakeDraftStore()
    const first = fakeHost({ drafts: device })
    const run = render(shell(first.port, storage))
    await person.type(await openMainSession(person), 'half a thought')
    run.unmount()

    // The next run is a new process. The host is out of reach, so the draft is kept and detached,
    // and says so.
    const second = fakeHost({ drafts: device })
    const { port, asked, reach } = unreachableUntilReached(second.port)
    render(shell(port, storage))
    expect(await openMainSession(person)).toHaveValue('half a thought')
    await waitFor(() => {
      expect(screen.getByText(/1 draft kept/)).toBeInTheDocument()
    })
    expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled()
    expect(screen.queryByText(/checked the session again/)).toBeInTheDocument()

    // The host is reached and the application comes back to the front, and the draft binds.
    reach()
    comeBack()
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Send' })).toBeEnabled()
    })
    expect(screen.queryByText(/draft kept/)).toBeNull()
    expect(screen.getByLabelText('Message this session')).toHaveValue('half a thought')
    expect(asked).toContain(SESSION_MAIN)
    expect(second.controls.actions).toEqual([])
  })

  it('binds a draft again after a suspension that left the connection up', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    render(shell(port, fakeStorage()))
    await person.type(await openMainSession(person), 'kept through a suspension')
    expect(screen.getByRole('button', { name: 'Send' })).toBeEnabled()

    comeBack()
    // The suspension took the association away, and it stays away until the host has been asked.
    expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled()

    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Send' })).toBeEnabled()
    })
    expect(screen.getByLabelText('Message this session')).toHaveValue('kept through a suspension')
    expect(controls.actions).toEqual([])
  })

  it('binds a draft again after the network changed under a connection that stayed up', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    render(shell(port, fakeStorage()))
    await person.type(await openMainSession(person), 'kept through a network change')
    expect(screen.getByRole('button', { name: 'Send' })).toBeEnabled()

    act(() => {
      window.dispatchEvent(new Event('offline'))
    })
    // The change took the association away, and it stays away until the host has been asked.
    expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled()
    act(() => {
      window.dispatchEvent(new Event('online'))
    })

    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Send' })).toBeEnabled()
    })
    expect(screen.getByLabelText('Message this session')).toHaveValue('kept through a network change')
    expect(controls.actions).toEqual([])
  })

  it('asks the host about a draft in a session that is not on screen', async () => {
    const person = userEvent.setup()
    const { port } = fakeHost()
    const counted = unreachableAtFirst(port, 0)
    render(shell(counted.port, fakeStorage()))
    await person.type(await openMainSession(person), 'written in session one')
    await person.click(screen.getByRole('button', { name: /^Back to sessions/ }))
    counted.asked.length = 0

    comeBack()

    await waitFor(() => {
      expect(counted.asked).toContain(SESSION_MAIN)
    })
    await openRow(person)
    expect(await screen.findByLabelText('Message this session')).toHaveValue('written in session one')
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Send' })).toBeEnabled()
    })
  })

  it('leaves a moved conversation to the person rather than sending the draft to it', async () => {
    const person = userEvent.setup()
    const storage = fakeStorage()
    const device = new FakeDraftStore()
    const first = fakeHost({ drafts: device })
    const run = render(shell(first.port, storage))
    await person.type(await openMainSession(person), 'for the old conversation')
    // The conversation is read once, so the draft learns which one it was written for.
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Send' })).toBeEnabled()
    })
    run.unmount()

    const second = fakeHost({ drafts: device })
    second.controls.records.moveBinding(SESSION_MAIN)
    render(shell(second.port, storage))
    await openMainSession(person)

    await waitFor(() => {
      expect(screen.getByText(/The conversation changed since this was written/)).toBeInTheDocument()
    })
    expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled()
    expect(screen.getByText(/1 needs a new destination/)).toBeInTheDocument()
    expect(second.controls.actions).toEqual([])
  })

  it('orphans a draft whose session the host no longer knows', async () => {
    const person = userEvent.setup()
    const storage = fakeStorage()
    const device = new FakeDraftStore()
    const first = fakeHost({ drafts: device })
    const run = render(shell(first.port, storage))
    await person.type(await openMainSession(person), 'for a session that went')
    run.unmount()

    const second = fakeHost({ drafts: device })
    const gone: HostPort = {
      ...second.port,
      sessionRead: () =>
        Promise.reject({ code: 'UNKNOWN_SESSION', message: 'That session is not on this host.', user_action: 'none' })
    }
    render(shell(gone, storage))
    await openMainSession(person)

    await waitFor(() => {
      expect(screen.getByText(/1 lost its session/)).toBeInTheDocument()
    })
    expect(screen.getByLabelText('Message this session')).toHaveValue('for a session that went')
    expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled()
  })

  it('asks again by itself after a failed read, with a pause that grows, and no more once the draft binds', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'Date'] })
    const { port, controls } = fakeHost()
    // The observation's first two reads fail. The bar's reads of the session answer, and are not
    // counted: what is counted is each time the observation asks.
    const flaky = observationUnreachableAtFirst(port, 2)
    const asked = observation.started
    // The session is opened by its address, and the page is written to and queried without waiting:
    // on a clock held still there is no turn on which a wait could end.
    window.history.replaceState(null, '', `?session=${SESSION_MAIN}`)
    render(shell(flaky, fakeStorage()))
    await advance(0)
    fireEvent.click(screen.getByRole('tab', { name: 'Chat' }))
    fireEvent.change(screen.getByLabelText('Message this session'), {
      target: { value: 'kept through two failed reads' }
    })

    comeBack()
    await advance(0)
    expect(asked).toHaveLength(1)
    expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled()

    // The read failed, so the draft is as it was, and the host is asked again after a second.
    await advance(999)
    expect(asked).toHaveLength(1)
    await advance(1)
    expect(asked).toHaveLength(2)
    expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled()

    // That failed too, and the next ask is two seconds on.
    await advance(1_999)
    expect(asked).toHaveLength(2)
    await advance(1)
    expect(asked).toHaveLength(3)
    expect(screen.getByRole('button', { name: 'Send' })).toBeEnabled()

    // Bound, it asks no more, and nothing was sent on its account.
    await advance(60_000)
    expect(asked).toHaveLength(3)
    expect(controls.actions).toEqual([])
  })

  it('says the draft is kept and waits for the next check while contact holds, and does not say contact is lost', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'Date'] })
    const { port } = fakeHost()
    const flaky = observationUnreachableAtFirst(port, 2)
    const asked = observation.started
    window.history.replaceState(null, '', `?session=${SESSION_MAIN}`)
    render(shell(flaky, fakeStorage()))
    await advance(0)
    fireEvent.click(screen.getByRole('tab', { name: 'Chat' }))
    fireEvent.change(screen.getByLabelText('Message this session'), {
      target: { value: 'kept through two failed reads' }
    })

    // The first read failed. The header says the host is in contact, so the line over Send does not
    // say that it is not: it says what the page knows, which is that the draft waits for a check.
    comeBack()
    await advance(0)
    expect(asked).toHaveLength(1)
    expect(screen.queryByText('Offline')).toBeNull()
    expect(screen.queryByText(/checked the session again/)).toBeInTheDocument()
    expect(screen.queryByText(/Not in contact/)).toBeNull()
    expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled()
    expect(screen.getByLabelText('Message this session')).toHaveValue('kept through two failed reads')

    // The second read failed too: the same line, the same Send, the same text.
    await advance(1_000)
    expect(asked).toHaveLength(2)
    expect(screen.queryByText(/checked the session again/)).toBeInTheDocument()
    expect(screen.queryByText(/Not in contact/)).toBeNull()
    expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled()

    // The third read answered: the draft is bound, the line is gone and Send is on.
    await advance(2_000)
    expect(asked).toHaveLength(3)
    expect(screen.queryByText(/checked the session again/)).toBeNull()
    expect(screen.getByRole('button', { name: 'Send' })).toBeEnabled()
    expect(screen.getByLabelText('Message this session')).toHaveValue('kept through two failed reads')
  })

  it('gives the field and Send the line that says why Send is off as their description, and puts it in no live region', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'Date'] })
    const { port, controls } = fakeHost()
    const { port: flaky } = unreachableAtFirst(port, 100)
    window.history.replaceState(null, '', `?session=${SESSION_MAIN}`)
    render(shell(flaky, fakeStorage()))
    await advance(0)
    fireEvent.click(screen.getByRole('tab', { name: 'Chat' }))
    const field = (): HTMLElement => screen.getByLabelText('Message this session')
    const send = (): HTMLElement => screen.getByRole('button', { name: 'Send' })

    // A bound draft that has text gives no reason, so a description would point at nothing: there is none.
    fireEvent.change(field(), { target: { value: 'kept through a failed read' } })
    expect(field()).not.toHaveAttribute('aria-describedby')
    expect(send()).not.toHaveAttribute('aria-describedby')
    expect(send()).toBeEnabled()

    // The draft waits for a check and the host is in contact: each control names the line that says so.
    comeBack()
    await advance(0)
    expect(send()).toBeDisabled()
    for (const control of [field(), send()]) {
      const named = (control.getAttribute('aria-describedby') ?? '').split(' ').filter((token) => token !== '')
      expect(named.length).toBeGreaterThan(0)
      for (const id of named) {
        expect(document.getElementById(id)).not.toBeNull()
        expect(document.getElementById(id)?.closest('[role="status"], [aria-live]')).toBeNull()
      }
      expect(control).toHaveAccessibleDescription(/checked the session again/)
    }

    // Out of contact, the old sentence stands, and it is still what each control is described by.
    act(() => {
      controls.setConnected(false)
    })
    await advance(0)
    expect(screen.queryByText('Not in contact with this host. The draft is kept here.')).toBeInTheDocument()
    expect(screen.queryByText(/checked the session again/)).toBeNull()
    expect(send()).toBeDisabled()
    expect(send()).toHaveAccessibleDescription(/Not in contact with this host\. The draft is kept here\./)
    expect(field()).toHaveValue('kept through a failed read')
  })

  it('keeps the draft waiting for a check, and does not say contact is lost, while no answer has said where contact stands', async () => {
    const person = userEvent.setup()
    const storage = fakeStorage()
    const device = new FakeDraftStore()
    const first = fakeHost({ drafts: device })
    const run = render(shell(first.port, storage))
    await person.type(await openMainSession(person), 'half a thought')
    run.unmount()

    // The next run is a new process whose connection read has not answered: the draft was kept and
    // is detached, the session's bar says nothing of the connection, and nothing has shown contact to be lost.
    const second = fakeHost({ drafts: device })
    const unanswered: HostPort = { ...second.port, watchConnection: () => () => undefined }
    render(shell(unanswered, storage))
    expect(await openMainSession(person)).toHaveValue('half a thought')
    await waitFor(() => {
      expect(screen.queryByText(/checked the session again/)).toBeInTheDocument()
    })
    expect(screen.queryByText('Checking the connection…')).toBeNull()
    expect(screen.queryByText(/Not in contact/)).toBeNull()
    expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled()
    expect(screen.getByLabelText('Message this session')).toHaveValue('half a thought')
    expect(second.controls.actions).toEqual([])
  })

  it('binds a draft once contact is back after a suspension that came while the host was out of reach', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    render(shell(port, fakeStorage()))
    await person.type(await openMainSession(person), 'kept through a lost connection')

    act(() => {
      controls.setConnected(false)
    })
    comeBack()
    await act(flush)
    expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled()

    act(() => {
      controls.setConnected(true)
    })
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Send' })).toBeEnabled()
    })
    expect(controls.actions).toEqual([])
  })

  it('drops an answer that arrives after contact was lost', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    const held = deferred()
    const reached = deferred()
    let holding = false
    // The last read of the three answers late, so only its own continuation is left to run.
    const slow: HostPort = {
      ...port,
      agentCapabilities: async (params) => {
        const read = await port.agentCapabilities(params)
        if (holding) {
          reached.release()
          await held.promise
        }
        return read
      }
    }
    render(shell(slow, fakeStorage()))
    await person.type(await openMainSession(person), 'kept through a dropped answer')

    holding = true
    comeBack()
    await reached.promise
    act(() => {
      controls.setConnected(false)
    })
    holding = false
    await act(async () => {
      held.release()
      await flush()
    })
    // The answer was for a connection that is gone, so it binds nothing: the draft is still kept.
    expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled()
    expect(screen.getByText(/1 draft kept/)).toBeInTheDocument()

    act(() => {
      controls.setConnected(true)
    })
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Send' })).toBeEnabled()
    })
  })

  it('keeps what was typed while the host was being asked', async () => {
    const person = userEvent.setup()
    const { port } = fakeHost()
    const held = deferred()
    let holding = false
    const slow: HostPort = {
      ...port,
      sessionRead: async (params) => {
        if (holding) await held.promise
        return await port.sessionRead(params)
      }
    }
    render(shell(slow, fakeStorage()))
    await person.type(await openMainSession(person), 'before')
    holding = true
    comeBack()
    await act(flush)

    await person.type(screen.getByLabelText('Message this session'), ' and after')
    await act(async () => {
      held.release()
      await flush()
    })
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Send' })).toBeEnabled()
    })
    expect(screen.getByLabelText('Message this session')).toHaveValue('before and after')
  })

  it('does not let a key pressed as the host answers undo the binding', async () => {
    const person = userEvent.setup()
    const { port } = fakeHost()
    const held = deferred()
    let holding = false
    const slow: HostPort = {
      ...port,
      sessionRead: async (params) => {
        if (holding) await held.promise
        return await port.sessionRead(params)
      }
    }
    render(shell(slow, fakeStorage()))
    await person.type(await openMainSession(person), 'before')
    holding = true
    comeBack()
    await act(flush)

    // The answer is applied and a key press is handled before the page renders either.
    await act(async () => {
      held.release()
      await flush()
      fireEvent.change(screen.getByLabelText('Message this session'), { target: { value: 'before!' } })
    })
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Send' })).toBeEnabled()
    })
    expect(screen.getByLabelText('Message this session')).toHaveValue('before!')
  })

  it('orphans a draft whose session the host reports as closed', async () => {
    const person = userEvent.setup()
    const storage = fakeStorage()
    const device = new FakeDraftStore()
    const first = fakeHost({ drafts: device })
    const run = render(shell(first.port, storage))
    await person.type(await openMainSession(person), 'for a session that closed')
    run.unmount()

    const second = fakeHost({ drafts: device })
    const closed: HostPort = {
      ...second.port,
      sessionRead: async (params) => {
        const read = await second.port.sessionRead(params)
        return { ...read, session: { ...read.session, state: 'closed' } }
      },
      sessionAgents: () =>
        Promise.reject({ code: 'UNKNOWN_SESSION', message: 'No worker holds that session.', user_action: 'none' })
    }
    render(shell(closed, storage))
    // The session opens on the conversation, where no field or Send stands for a session with no agent bound.
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)

    await waitFor(() => {
      expect(screen.getByText(/1 lost its session/)).toBeInTheDocument()
    })
    expect(screen.queryByLabelText('Message this session')).toBeNull()
    expect(screen.queryByRole('button', { name: 'Send' })).toBeNull()
    // The text is kept where it was, and nothing was sent to anywhere on its account.
    expect(device.all().map((draft) => draft.text)).toEqual(['for a session that closed'])
    expect(second.controls.submissions).toBe(0)
  })
})

/** The words of the state that the session's bar draws under the title, or null where it draws none. */
function barState(): string | null {
  return document.querySelector('.m-sessionbar [data-testid="status-pill"]')?.textContent ?? null
}

describe('the state the bar of a session draws is read by the bar, once for an opening and once for each time the page is shown', () => {
  it('reads the session when the opening opens and when the page is shown again, and not while the page is hidden', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'Date'] })
    const { port } = fakeHost()
    const { port: counted, asked } = unreachableAtFirst(port, 0)
    window.history.replaceState(null, '', `?session=${SESSION_MAIN}`)
    render(shell(counted, fakeStorage()))
    await advance(0)

    // One read for the opening, and what it said is drawn. No draft is waiting for a check, so
    // nobody else reads the session.
    expect(asked).toHaveLength(1)
    expect(barState()).toBe('Needs you')

    // The page is shown again: one more read, at once.
    comeBack()
    await advance(0)
    expect(asked).toHaveLength(2)

    // A hidden page reads nothing, however long it stays hidden, and what was read ages out.
    const hidden = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('hidden')
    await advance(60_000)
    expect(asked).toHaveLength(2)
    expect(barState()).toBeNull()

    // Shown again, it reads at once and draws what the host says now.
    hidden.mockRestore()
    comeBack()
    await advance(0)
    expect(asked).toHaveLength(3)
    expect(barState()).toBe('Needs you')
  })

  it('asks nothing while an answer of the observation stands that is still fresh at the next read, and asks again once it is not', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'Date'] })
    const { port } = fakeHost()
    const { port: counted, asked } = unreachableAtFirst(port, 0)
    window.history.replaceState(null, '', `?session=${SESSION_MAIN}`)
    render(shell(counted, fakeStorage()))
    await advance(0)
    fireEvent.click(screen.getByRole('tab', { name: 'Chat' }))
    fireEvent.change(screen.getByLabelText('Message this session'), {
      target: { value: 'waiting for a check' }
    })

    // The page is shown again: the observation reads for the draft that came back, and so does the
    // bar, since nothing had answered yet. The draft binds, so the observation reads no more.
    comeBack()
    await advance(0)
    expect(observation.started).toHaveLength(1)
    expect(screen.getByRole('button', { name: 'Send' })).toBeEnabled()
    const readSoFar = asked.length

    // The observation's answer is as young as the bar's next two reads would find it: they ask nothing.
    await advance(10_000)
    expect(asked).toHaveLength(readSoFar)
    expect(barState()).toBe('Needs you')

    // At the third it is too old to be drawn at the read after, and the bar asks again, once.
    await advance(5_000)
    expect(asked).toHaveLength(readSoFar + 1)
  })
})

