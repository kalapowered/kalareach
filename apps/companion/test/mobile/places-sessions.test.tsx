/**
 * The sessions place of a phone: one row for each session, one status on it, every fact the list has
 * always given still on it, and the sessions of another computer grouped under that computer.
 *
 * The scripted host stands in for native code and answers what the page asks of it.
 */

import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it, vi } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import type { HostError, HostInbox, HostPort, HostRow, OtherHost } from '../../src/host/port'
import { receivedFailure } from '../../src/host/tauri'
import type { SessionVisit } from '../../src/mobile/model/back'
import { THIS_COMPUTER } from '../../src/mobile/needs-you/locks'
import { FRESH_FOR_MS } from '../../src/mobile/places/reach'
import { bookOf } from '../../src/model/held-shares'
import { MobileSessions } from './with-reader'

afterEach(() => {
  cleanup()
  vi.useRealTimers()
})

const STUDIO: HostRow = {
  reference: 'studio-reference',
  in_use: true,
  name: 'studio',
  mark: '3fa9-1c07-b2e4-77ab',
  owner: true,
  authority: 'view sessions',
  grant_expires_at_ms: null,
  in_contact: true
}

const LAPTOP: HostRow = {
  ...STUDIO,
  reference: 'laptop-reference',
  in_use: false,
  name: 'laptop',
  mark: '41b2-9c0d-77e1-02aa',
  in_contact: null
}

const REFUSAL: HostError = receivedFailure({
  code: 'PERMISSION_DENIED',
  message: 'this device may not read this host',
  user_action: 'fix_configuration',
  retry: 'configuration_change'
})

/** What a visit to the laptop found: the sessions it holds, by number. */
function inboxOf(sessions: readonly { session_id: string; display_number: string }[]): HostInbox {
  return {
    reference: LAPTOP.reference,
    name: 'laptop',
    inbox_epoch: 1,
    read_serial: 1,
    read_at_ms: Date.now(),
    session_list_empty: false,
    result: {
      items: [],
      more: false,
      dropped: '0',
      gaps: [],
      quiet_hours: null,
      quiet_hours_provable: true,
      quiet_now: false
    },
    sessions: [...sessions]
  }
}

/** A promise that the case settles when it chooses. */
function deferred(): { promise: Promise<void>; resolve: () => void } {
  let resolve: () => void = () => undefined
  const promise = new Promise<void>((done) => {
    resolve = done
  })
  return { promise, resolve }
}

/** The place with the connection's state, as the phone's shell hands it over. */
function showConnected(port: HostPort, connected: boolean, onOpenComputers: () => void = () => undefined): void {
  render(
    <AppProvider port={port}>
      <MobileSessions
        surface="ios"
        onOpen={() => undefined}
        onOpenStarted={() => undefined}
        onOpenComputers={onOpenComputers}
        connected={connected}
      />
    </AppProvider>
  )
}

/** The words of every status pill on the screen, in order. */
function pillWords(): (string | null)[] {
  return screen.queryAllByTestId('status-pill').map((pill) => pill.textContent)
}

type Listed = Awaited<ReturnType<HostPort['sessionList']>>['sessions'][number]

/** The scripted host's first session, which the cases change to what they need. */
async function firstSession(port: HostPort): Promise<Listed> {
  const [first] = (await port.sessionList({ environment_id: null, include_closed: false })).sessions
  if (first === undefined) throw new Error('the scripted host lists sessions')
  return first
}

/** The same host, listing exactly these sessions. */
function listing(port: HostPort, sessions: readonly Listed[]): HostPort {
  return { ...port, sessionList: () => Promise.resolve({ sessions: [...sessions] }) }
}

function show(
  port: HostPort,
  onOpen: (visit: SessionVisit) => void = () => undefined,
  onOpenComputers: () => void = () => undefined
): void {
  render(
    <AppProvider port={port}>
      <MobileSessions
        surface="ios"
        onOpen={onOpen}
        onOpenStarted={() => undefined}
        onOpenComputers={onOpenComputers}
      />
    </AppProvider>
  )
}

describe('an empty session list on another computer', () => {
  async function open() {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'Date'] })
    const { port, controls } = fakeHost()
    controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: STUDIO.name })
    controls.setPairing({ hosts: [STUDIO, LAPTOP] })
    controls.setOtherHosts([{
      reference: LAPTOP.reference, name: LAPTOP.name, inbox_epoch: 1, contact: { state: 'in_contact' }
    }])
    showConnected(port, true)
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0)
    })
    const group = document.querySelector<HTMLElement>('[data-computer="laptop-reference"]')
    if (!group) throw new Error('Missing laptop group')
    const visit = async (row: HostInbox) => {
      await act(async () => {
        controls.setInboxHosts([row])
        document.dispatchEvent(new Event('visibilitychange'))
        await vi.advanceTimersByTimeAsync(0)
      })
    }
    return { controls, laptop: within(group), visit }
  }

  it('requires a successful empty list and withdraws the label when the next list is refused', async () => {
    const { controls, laptop, visit } = await open()
    const unknown = inboxOf([])
    const empty = () => laptop.queryByText('No sessions yet.')
    expect(empty()).toBeNull()
    await visit(unknown)
    expect(empty()).toBeNull()
    await visit({ ...unknown, read_serial: 2, session_list_empty: true })
    expect(empty()).toBeInTheDocument()
    expect(laptop.queryByRole('button')).toBeNull()
    expect(screen.getByTestId('new-session-control')).toBeEnabled()
    await act(async () => controls.setRights(['session.view']))
    expect(screen.queryByTestId('new-session-control')).toBeNull()
    expect(empty()).toBeInTheDocument()
    await visit({ ...unknown, read_serial: 3 })
    expect(empty()).toBeNull()
    expect(laptop.queryByRole('button')).toBeNull()
    expect(controls.sessionCreates).toEqual([])
  })

  it('requires a newer list after an incomplete visit and expires the new confirmation', async () => {
    const { laptop, visit } = await open()
    const confirmed = { ...inboxOf([]), session_list_empty: true }
    const empty = () => laptop.queryByText('No sessions yet.')
    await visit(confirmed)
    expect(empty()).toBeInTheDocument()
    await visit({ ...confirmed, session_list_empty: false })
    expect(empty()).toBeNull()
    await visit(confirmed)
    expect(empty()).toBeNull()
    await visit({ ...confirmed, read_serial: 2 })
    expect(empty()).toBeInTheDocument()
    await act(async () => {
      await vi.advanceTimersByTimeAsync(FRESH_FOR_MS + 1)
    })
    expect(empty()).toBeNull()
  })
})

describe('the sessions place of a phone', () => {
  // The host says what a session's foreground is doing, and a row claims no more than that.
  it('says Working only where the host says an agent is busy', async () => {
    const { port } = fakeHost()
    const first = await firstSession(port)
    const row = (number: string, over: Partial<Listed>): Listed => ({
      ...first,
      display_number: number,
      session_id: `8a7b6c50-22bb-4c3d-8e4f-0000000008${number.padStart(2, '0')}`,
      state: 'live',
      ...over
    })
    show(
      listing(port, [
        row('1', { application_state: 'agent_busy' }),
        row('2', { application_state: 'shell_ready' }),
        row('3', { application_state: null }),
        row('4', { application_state: 'awaiting_approval' }),
        row('5', { application_state: 'awaiting_input' }),
        row('6', { state: 'creating', application_state: 'agent_busy' }),
        row('7', { state: 'closed', application_state: 'agent_busy' })
      ])
    )
    await waitFor(() => {
      expect(screen.getAllByTestId('status-pill').map((pill) => pill.textContent)).toEqual([
        'Working',
        'Needs you',
        'Needs you',
        'Ended'
      ])
    })
  })

  // KR-REQ-13.10: a row shows the number, the description, the directory, the application, the
  // views attached and the state, and a stock shell is labelled. Each stands on the row.
  it('keeps every fact the list gives on the session row', async () => {
    const { port, controls } = fakeHost()
    const first = await firstSession(port)
    const session: Listed = {
      ...first,
      state: 'live',
      application: 'Claude Code',
      application_state: 'agent_busy',
      attachment_count: '2',
      shell_mode: 'native_compat'
    }
    controls.describe(session.session_id, {
      title: 'KalaReach pairing',
      source: 'generated',
      activity_text: 'Checks the code-entry flow',
      freshness: 'stale'
    })
    show(listing(port, [session]))
    const facts = [
      `Session ${session.display_number}`,
      session.cwd,
      'KalaReach pairing',
      'Generated',
      'Checks the code-entry flow',
      'Out of date',
      'Claude Code',
      'Open on 2 screens',
      'Stock shell',
      'Working'
    ]
    await waitFor(() => {
      const row = document.querySelector(`[data-session="${session.session_id}"]`)
      expect(row).not.toBeNull()
      const said = (row?.textContent ?? '').replace(/\s+/g, ' ')
      for (const fact of facts) expect(said).toContain(fact)
    })
  })

  it('opens a session with a tap on its row', async () => {
    const { port, controls } = fakeHost()
    const first = await firstSession(port)
    controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: STUDIO.name })
    const title = 'KalaReach pairing'
    controls.describe(first.session_id, { title })
    const opened: SessionVisit[] = []
    show(listing(port, [first]), (visit) => opened.push(visit))
    await waitFor(() => expect(screen.getByTestId('description-title')).toHaveTextContent(title))
    await userEvent.click(await screen.findByText(`Session ${first.display_number}`))
    expect(opened).toMatchObject([{ sessionId: first.session_id, visitComputerKey: null, where: { title } }])
    expect(opened[0]).not.toHaveProperty('grantId')
  })

  // The sessions of another computer arrive by number only. A computer out of contact is Offline
  // and calm: its rows are muted, and nothing is drawn in the colours of a failure.
  it('lists another computer’s sessions by number, muted and offline when it is out of contact', async () => {
    const { port, controls } = fakeHost()
    const inbox: HostInbox = {
      reference: 'laptop-reference',
      name: 'laptop',
      inbox_epoch: 3,
      read_serial: 7,
      read_at_ms: Date.now(),
      session_list_empty: false,
      result: {
        items: [],
        more: false,
        dropped: '0',
        gaps: [],
        quiet_hours: null,
        quiet_hours_provable: true,
        quiet_now: false
      },
      sessions: [{ session_id: '8a7b6c50-22bb-4c3d-8e4f-000000000931', display_number: '9' }]
    }
    const other: OtherHost = {
      reference: 'laptop-reference',
      name: 'laptop',
      contact: {
        state: 'out_of_contact',
        since_ms: Date.now() - 18 * 60_000,
        escalates_at_ms: Date.now() + 3_600_000
      },
      inbox_epoch: 3
    }
    act(() => {
      controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: 'studio' })
      controls.setPairing({ hosts: [STUDIO, LAPTOP] })
      controls.setInboxHosts([inbox])
      controls.setOtherHosts([other])
    })
    show(port)
    // The computer in use is first, then the other, with how long it has been out of contact.
    await waitFor(() => {
      expect(screen.getAllByRole('heading', { level: 2 }).length).toBeGreaterThan(1)
    })
    const [inUse, elsewhere] = screen.getAllByRole('heading', { level: 2 })
    expect(inUse).not.toHaveTextContent('laptop')
    expect(elsewhere).toHaveTextContent('laptop')
    expect(elsewhere).toHaveTextContent('Offline for 18 minutes')
    const row = within(document.body).getByText('Session 9').closest('button')
    expect(row).toHaveAttribute('data-status', 'offline')
    expect(document.querySelector('[data-status="failed"]')).toBeNull()
  })

  // A state is a claim about now. From a list read longer ago than a state may be taken from, the
  // rows stand with no state, and one line says when the list was read.
  it('draws no state from a list that was read too long ago, and says when it was read', async () => {
    const { port } = fakeHost()
    const first = await firstSession(port)
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date'] })
    let reads = 0
    show({
      ...port,
      sessionList: () => {
        reads += 1
        // The host answers once, then stops answering.
        return reads === 1
          ? Promise.resolve({ sessions: [{ ...first, state: 'live', application_state: 'agent_busy' }] })
          : new Promise<never>(() => undefined)
      }
    })
    await act(async () => {
      await vi.advanceTimersByTimeAsync(100)
    })
    expect(pillWords()).toEqual(['Working'])

    await act(async () => {
      await vi.advanceTimersByTimeAsync(16_000)
    })
    expect(pillWords()).toEqual([])
    expect(screen.getByTestId('list-read-at').textContent).toContain('The list was read')
    // The list is asked for again on its cadence, and the answer that never came changed nothing.
    expect(reads).toBeGreaterThan(1)
  })

  // A read is as old as its request: a host that takes ten seconds to answer gives a list that may
  // be taken for how things are for five seconds more, not for fifteen.
  it('counts the age of a list from the moment it was asked for', async () => {
    const { port } = fakeHost()
    const first = await firstSession(port)
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date'] })
    let reads = 0
    show({
      ...port,
      sessionList: () => {
        reads += 1
        // The first read is answered ten seconds after it was asked for; no later one is answered.
        return reads === 1
          ? new Promise<Awaited<ReturnType<HostPort['sessionList']>>>((resolve) => {
              setTimeout(() => {
                resolve({ sessions: [{ ...first, state: 'live', application_state: 'agent_busy' }] })
              }, 10_000)
            })
          : new Promise<never>(() => undefined)
      }
    })
    await act(async () => {
      await vi.advanceTimersByTimeAsync(10_100)
    })
    expect(pillWords()).toEqual(['Working'])

    await act(async () => {
      await vi.advanceTimersByTimeAsync(3_900)
    })
    expect(pillWords()).toEqual(['Working'])

    // Sixteen seconds after the request, six after the answer: the list is too old for a state.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2_000)
    })
    expect(pillWords()).toEqual([])
    expect(reads).toBeGreaterThan(1)
  })

  // The sessions of the computer in use stand under its name. Where no name is known yet there is
  // no heading, and none that reads as the phone.
  it('draws no heading above its own sessions while the computer has no name', async () => {
    const { port, controls } = fakeHost()
    controls.sharing.asPhone()
    controls.sharing.hold({ session: '3' })
    // The shell tells what is held where the connection stands; the place alone does not.
    bookOf(port).reach({ connected: true, paired: true, environmentId: '3f1a2c40-11aa-4b2c-9d3e-000000000001' })
    show(port)
    await screen.findByTestId('shared-with-you')
    await screen.findByText('Session 1')
    expect(screen.queryAllByTestId('computer-heading').length).toBe(0)
  })

  // No computer in use says so, with one way to the place where one is chosen; it does not call
  // the phone's computer "Your computer" or say that it is offline.
  it('says that no computer is in use, with one way to the Computers place', async () => {
    const { port, controls } = fakeHost()
    controls.setHostInUse(null)
    const opened: string[] = []
    showConnected(port, false, () => opened.push('computers'))
    const block = await screen.findByTestId('no-computer-in-use')
    const said = document.body.textContent ?? ''
    expect(said.includes('Your computer')).toBe(false)
    expect(said.includes('Offline')).toBe(false)
    expect(said).toContain('No computer in use')
    expect(within(block).getAllByRole('button')).toHaveLength(1)
    await userEvent.click(within(block).getByRole('button', { name: 'Open Computers' }))
    expect(opened).toEqual(['computers'])
  })

  // Offline is said only where contact is known to be lost. While the phone is still reaching the
  // computer there is no state; where it answered and refused, that is its state, in its own words.
  it('says it is reaching a computer, and no loss, while nothing has ended the try', async () => {
    const { port, controls } = fakeHost()
    controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: 'studio' })
    controls.setContact({ state: 'unknown' })
    showConnected(port, false)
    const state = await screen.findByTestId('in-use-state')
    expect(pillWords()).toEqual([])
    expect(state.textContent).toContain('Reaching studio')
    expect(document.body.textContent).not.toContain('Offline')
  })

  it('says that a computer refused, in its own words, and never that it is connected', async () => {
    const { port, controls } = fakeHost()
    controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: 'studio' })
    controls.setContact({ state: 'refused', refusal: REFUSAL, request: 'connection' })
    showConnected(port, false)
    const state = await screen.findByTestId('in-use-state')
    expect(pillWords()).toEqual(['Refused'])
    expect(state.getAttribute('data-status')).toBe('refused')
    expect(document.body.textContent).not.toContain('Connected')
    expect(screen.getByTestId('host-refusal-words').textContent).toContain('may not read this host')
  })

  // The groups stand from the list of paired computers at once, so no heading comes later and moves
  // the rows under a finger; the computer in use is headed by its name, and two computers with one
  // name are told apart by the first group of their marks.
  it('heads each group by its computer from the paired list, with a mark where two share a name', async () => {
    const { port, controls } = fakeHost()
    controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: 'studio' })
    controls.setPairing({ hosts: [STUDIO, { ...LAPTOP, name: 'studio' }] })
    show(port)
    const heading = await screen.findByTestId('computer-heading')
    const said = heading.textContent ?? ''
    expect(said.includes('This computer')).toBe(false)
    expect(said).toContain('studio')
    expect(said).toContain('3fa9')
    const group = document.querySelector('[data-computer="laptop-reference"] h2')
    expect(group?.textContent).toContain('studio')
    expect(group?.textContent).toContain('41b2')
  })

  // A tap on a row of another computer says that the phone is reaching it, and a second tap waits.
  it.each([
    { reply: 'paired', key: LAPTOP.reference },
    { reply: 'local', key: THIS_COMPUTER },
    { reply: 'unknown', key: undefined }
  ])('says it is reaching a computer, ignores a second tap and uses the $reply reply for the visit', async ({ reply, key }) => {
    const { port, controls } = fakeHost()
    controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: 'studio' })
    controls.setPairing({ hosts: [STUDIO, LAPTOP] })
    controls.setInboxHosts([inboxOf([{ session_id: '8a7b6c50-22bb-4c3d-8e4f-000000000931', display_number: '9' }])])
    // The connection holds the laptop as one of the others, under the epoch its inbox was read under.
    const laptop: OtherHost = {
      reference: LAPTOP.reference,
      name: 'laptop',
      contact: { state: 'in_contact' },
      inbox_epoch: 1
    }
    controls.setOtherHosts([laptop])
    const gate = deferred()
    const used: string[] = []
    const opened: SessionVisit[] = []
    show(
      {
        ...port,
        hostsUse: async (reference) => {
          used.push(reference)
          await gate.promise
          const selected = await port.hostsUse(reference)
          // The connection feed still names the laptop in the local and unknown cases.
          if (reply === 'paired') return selected
          return { ...selected, host: reply === 'local' ? { kind: 'local' as const } : null }
        }
      },
      (visit) => opened.push(visit)
    )
    const row = (await screen.findByText('Session 9')).closest('button')
    if (row === null) throw new Error('the row of the laptop’s session stands')
    await userEvent.click(row)
    expect(screen.getByTestId('reaching-host').textContent).toContain('Reaching laptop')
    await userEvent.click(row)
    expect(used).toEqual([LAPTOP.reference])

    await act(async () => {
      gate.resolve()
      await gate.promise
    })
    await waitFor(() => {
      expect(opened).toStrictEqual([{ sessionId: '8a7b6c50-22bb-4c3d-8e4f-000000000931', visitComputerKey: key }])
    })
  })
})

describe('the way to start a session in the sessions place', () => {
  /** The control at the end of the place, which the empty list's own button shares its name with. */
  const control = (): HTMLElement | null => screen.queryByTestId('new-session-control')

  /** Waits until the list has been read and its rows stand. */
  const rowsShown = (): Promise<void> =>
    waitFor(() => {
      expect(document.querySelector('.pl-row[data-session]')).not.toBeNull()
    })

  it('shows the control where a computer is reached and the right to create a session is held', async () => {
    const { port } = fakeHost()
    showConnected(port, true)
    await rowsShown()
    const found = await screen.findByTestId('new-session-control')
    expect(found).toHaveAccessibleName('New session')
    expect(found.tagName).toBe('BUTTON')
  })

  it('shows no control where the device holds no right to create a session', async () => {
    const { port, controls } = fakeHost()
    controls.setRights(['session.view'])
    showConnected(port, true)
    await rowsShown()
    expect(control()).toBeNull()
  })

  it('shows no control where no computer is reached', async () => {
    const { port } = fakeHost()
    showConnected(port, false)
    await act(async () => {
      await Promise.resolve()
    })
    expect(control()).toBeNull()
  })

  it('shows no control before the connection says what rights it holds', async () => {
    const { port } = fakeHost()
    render(
      <AppProvider port={{ ...port, watchConnection: () => () => undefined }}>
        <MobileSessions
          surface="ios"
          onOpen={() => undefined}
          onOpenStarted={() => undefined}
          onOpenComputers={() => undefined}
          connected
        />
      </AppProvider>
    )
    await rowsShown()
    expect(control()).toBeNull()
  })

  it('says, in an empty list, that there are none, then offers the button, and nothing about a terminal', async () => {
    const { port } = fakeHost()
    showConnected(listing(port, []), true)
    const first = await screen.findByText('No sessions yet.')
    const empty = first.parentElement
    if (empty === null) throw new Error('the empty list stands in a box')
    const [none, start] = Array.from(empty.children)
    expect(none).toHaveTextContent('No sessions yet.')
    expect(within(start as HTMLElement).getByRole('button', { name: 'New session' })).toBeInTheDocument()
    expect(empty.children).toHaveLength(2)
    expect(empty).not.toHaveTextContent('terminal')
  })

  it('keeps the old line, with no button, in an empty list where a session cannot be started', async () => {
    const { port, controls } = fakeHost()
    controls.setRights(['session.view'])
    showConnected(listing(port, []), true)
    const first = await screen.findByText('No sessions yet.')
    const empty = first.parentElement
    if (empty === null) throw new Error('the empty list stands in a box')
    expect(within(empty).queryByRole('button')).toBeNull()
    expect(empty).toHaveTextContent('Type kr in a terminal on your computer.')
    expect(empty).not.toHaveTextContent('Or type')
  })

  it('returns keyboard focus to the New session control when a session replaces the empty button', async () => {
    const { port, controls } = fakeHost()
    const first = await firstSession(port)
    const rows: Listed[] = []
    showConnected(listing(port, rows), true)
    await screen.findByText('No sessions yet.')
    const bar = await screen.findByTestId('new-session-control')
    const empty = screen.getAllByRole('button', { name: 'New session' }).find((button) => button !== bar)
    if (!empty) throw new Error('Missing empty list button')
    empty.focus()
    await userEvent.keyboard('{Enter}')
    const sheet = await screen.findByRole('dialog', { name: 'New session' })

    rows.push(first)
    act(() => {
      document.dispatchEvent(new Event('visibilitychange'))
    })
    await rowsShown()
    expect(empty).not.toBeInTheDocument()
    expect(within(sheet).getByRole('button', { name: 'Close new session' })).toHaveFocus()
    await userEvent.keyboard('{Escape}')
    await waitFor(() => expect(bar).toHaveFocus(), { timeout: 3000 })
    expect(sheet).not.toBeInTheDocument()
    expect(controls.sessionCreates).toEqual([])
  })

  it('opens the sheet from the control and from the empty list’s button, and gives the focus back to each', async () => {
    const { port } = fakeHost()
    showConnected(listing(port, []), true)
    const [bar, empty] = await screen.findAllByRole('button', { name: 'New session' })
    if (bar === undefined || empty === undefined) throw new Error('the place has both')
    for (const opener of [bar, empty]) {
      // A press that gives its button no focus, as touch Safari does.
      fireEvent.click(opener)
      const dialog = await screen.findByRole('dialog', { name: 'New session' })
      expect(dialog).toHaveAttribute('data-open', 'true')
      expect(opener).not.toHaveFocus()
      await userEvent.click(within(dialog).getByRole('button', { name: 'Close new session' }))
      await waitFor(
        () => {
          expect(screen.queryByRole('dialog')).toBeNull()
        },
        { timeout: 3000 }
      )
      await waitFor(() => {
        expect(opener).toHaveFocus()
      })
    }
  })
})
