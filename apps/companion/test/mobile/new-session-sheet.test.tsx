/**
 * The sheet that starts a session from the phone: the computer it starts on, the folders it offers
 * and the one chosen first, the switch for a terminal window that the phone keeps, the exact request
 * that `Start` makes, one request for two quick presses, and what each of the three answers does.
 *
 * The scripted host stands in for native code and answers what the page asks of it.
 */

import type { SessionCreateParams } from '@kalareach/protocol'
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import type { ReactNode } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'

import { AppProvider, useApp } from '../../src/app/state'
import { FakeHostError, fakeHost } from '../../src/host/fake'
import { FAILED_WORDS, type HostPort, type HostRow } from '../../src/host/port'
import type { SessionVisit } from '../../src/mobile/model/back'
import {
  ANSWER_BOUND_MS,
  MOST_FOLDERS,
  NOT_KNOWN,
  NOT_STARTED,
  NO_ANSWER,
  NO_WINDOW,
  WINDOW_KEY,
  startFolders
} from '../../src/mobile/places/new-session'
import { MobileSessions } from './with-reader'

afterEach(() => {
  vi.useRealTimers()
  cleanup()
  localStorage.clear()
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

type Listed = Awaited<ReturnType<HostPort['sessionList']>>['sessions'][number]
type Answer = Awaited<ReturnType<HostPort['sessionCreate']>>

/** The scripted host's first session, which the cases change to what they need. */
async function firstSession(port: HostPort): Promise<Listed> {
  const [first] = (await port.sessionList({ environment_id: null, include_closed: false })).sessions
  if (first === undefined) throw new Error('the scripted host lists sessions')
  return first
}

/** A live session that started in `folder` at the time `createdAtMs`. */
function startedIn(first: Listed, number: number, folder: string, createdAtMs: number): Listed {
  return {
    ...first,
    display_number: String(number),
    session_id: `8a7b6c50-22bb-4c3d-8e4f-0000000009${String(number).padStart(2, '0')}`,
    state: 'live',
    cwd: `/Users/rs/work/${folder}`,
    created_at_ms: String(createdAtMs)
  }
}

/** The same host, listing exactly these sessions. */
function listing(port: HostPort, sessions: readonly Listed[]): HostPort {
  return { ...port, sessionList: () => Promise.resolve({ sessions: [...sessions] }) }
}

/** A promise that the case settles when it chooses. */
function deferred(): { promise: Promise<void>; resolve: () => void } {
  let resolve: () => void = () => undefined
  const promise = new Promise<void>((done) => {
    resolve = done
  })
  return { promise, resolve }
}

/** The message in passing, as the application holds it: the phone shell draws it, a place by itself does not. */
function Said(): ReactNode {
  const { toast } = useApp()
  return <p data-testid="said">{toast?.text ?? ''}</p>
}

function place(
  port: HostPort,
  on: {
    onOpen?: (visit: SessionVisit) => void
    onOpenStarted?: (sessionId: string) => void
    onOpenComputers?: () => void
  } = {}
): void {
  render(
    <AppProvider port={port}>
      <MobileSessions
        surface="ios"
        onOpen={on.onOpen ?? (() => undefined)}
        onOpenStarted={on.onOpenStarted ?? (() => undefined)}
        onOpenComputers={on.onOpenComputers ?? (() => undefined)}
        connected
      />
      <Said />
    </AppProvider>
  )
}

/** Opens the sheet from the control at the end of the place. */
async function openSheet(): Promise<HTMLElement> {
  await userEvent.click(await screen.findByTestId('new-session-control'))
  return await screen.findByRole('dialog', { name: 'New session' })
}

const START = { name: 'Start' } as const
const WINDOW = { name: 'Window on the computer' } as const

/** Takes the clock in hand: the page's timers, so that the wait for an answer is the case's to pass. */
function takeTheClock(): void {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
}

/** Lets what a press started run, with the clock in hand and no time passing. */
async function flush(): Promise<void> {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(0)
  })
}

/** Lets time pass on the case's clock, and what is then due run. */
async function pass(milliseconds: number): Promise<void> {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(milliseconds)
  })
}

/** The passing message, where it says `words`: the one the application holds, drawn by `Said`. */
function said(words: string | RegExp): HTMLElement[] {
  return screen.queryAllByText(words)
}

/** The names of the choices under `Start in`, in order. */
function choiceNames(dialog: HTMLElement): (string | null)[] {
  const group = within(dialog).getByRole('radiogroup', { name: 'Start in' })
  return within(group)
    .getAllByRole('radio')
    .map((radio) => radio.getAttribute('aria-label'))
}

/** What `Start` sends for a host that creates managed sessions, with `over` changed. */
async function sentParams(port: HostPort, over: Partial<SessionCreateParams>): Promise<SessionCreateParams> {
  const info = await port.hostInfo()
  return {
    environment_id: info.environment_id,
    cwd: null,
    presentation: 'invisible',
    shell: null,
    shell_mode: 'managed',
    dimensions: null,
    worker_profile: info.default_worker_profile,
    environment_snapshot: [],
    palette: null,
    launch_profile: { startup: 'host_default', fenced_launch: true, command_integrations: [] },
    terminal: null,
    ...over
  }
}

describe('the folders the sheet offers', () => {
  const at = (cwd: string, createdAtMs: number, number: string) => ({ cwd, createdAtMs, number })

  it('lists each start folder once, the newest session first', () => {
    expect(
      startFolders([at('/a', 100, '1'), at('/b', 300, '2'), at('/a', 200, '3'), at('/c', 200, '4')])
    ).toEqual(['/b', '/c', '/a'])
  })

  it('offers at most five, and none that is empty', () => {
    const sessions = ['/1', '/2', '/3', '/4', '/5', '/6', '/7'].map((cwd, index) => at(cwd, index, String(index)))
    const offered = startFolders([at('', 99, '99'), ...sessions])
    expect(MOST_FOLDERS).toBe(5)
    expect(offered).toEqual(['/7', '/6', '/5', '/4', '/3'])
  })

  it('tells sessions of one moment apart by their number, the higher first', () => {
    expect(startFolders([at('/old', 5, '2'), at('/new', 5, '9')])).toEqual(['/new', '/old'])
  })
})

describe('the sheet that starts a session from the phone', () => {
  it('names the computer in use, and says "your computer" where none is named yet', async () => {
    const { port } = fakeHost()
    place(port)
    const dialog = await openSheet()
    expect(within(dialog).getByTestId('new-session-computer')).toHaveTextContent('On your computer')
    expect(within(dialog).queryByRole('button', { name: 'Change' })).toBeNull()
  })

  it('names the computer, and Change closes the sheet and opens the computers place', async () => {
    const { port, controls } = fakeHost()
    controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: 'studio' })
    controls.setPairing({ hosts: [STUDIO, LAPTOP] })
    const went: string[] = []
    place(port, {
      onOpenComputers: () => {
        went.push('computers')
      }
    })
    const dialog = await openSheet()
    await waitFor(() => {
      expect(within(dialog).getByTestId('new-session-computer')).toHaveTextContent('On studio')
    })
    await userEvent.click(await within(dialog).findByRole('button', { name: 'Change' }))
    expect(went).toEqual(['computers'])
    await waitFor(() => {
      expect(dialog).toHaveAttribute('data-open', 'false')
    })
  })

  it('offers the distinct folders of the listed sessions, the newest chosen first, and the default folder last', async () => {
    const { port } = fakeHost()
    const first = await firstSession(port)
    place(
      listing(port, [
        startedIn(first, 1, 'kalareach', 100),
        startedIn(first, 2, 'docs', 200),
        startedIn(first, 3, 'kalareach', 300),
        startedIn(first, 4, 'site', 400),
        startedIn(first, 5, 'tools', 500),
        startedIn(first, 6, 'notes', 600),
        startedIn(first, 7, 'extras', 700),
        startedIn(first, 8, 'old', 50)
      ])
    )
    const dialog = await openSheet()
    expect(choiceNames(dialog)).toEqual(['extras', 'notes', 'tools', 'site', 'kalareach', 'Default folder'])
    const radios = within(dialog).getAllByRole('radio')
    expect(radios.map((radio) => (radio as HTMLInputElement).checked)).toEqual([
      true,
      false,
      false,
      false,
      false,
      false
    ])
    // The default folder's path is the host's own, and the sheet does not know it: its row is its name.
    expect(radios[5]?.closest('label')?.textContent).toBe('Default folder')
    // A folder says its last name, and under it the whole path.
    expect(within(dialog).getByText('/Users/rs/work/extras')).toBeInTheDocument()
    expect(radios[0]).toHaveAccessibleDescription('/Users/rs/work/extras')
    // Nobody types a path.
    expect(within(dialog).queryByRole('textbox')).toBeNull()
  })

  it('offers only the default folder, chosen, where the list holds no folder', async () => {
    const { port } = fakeHost()
    place(listing(port, []))
    const dialog = await openSheet()
    expect(choiceNames(dialog)).toEqual(['Default folder'])
    expect(within(dialog).getByRole('radio', { name: 'Default folder' })).toBeChecked()
  })

  it('cuts a long path in the middle and keeps the whole of it on the row', async () => {
    const { port } = fakeHost()
    const first = await firstSession(port)
    const long = '/Users/rs/work/clients/acme/very-long-project-name/packages/web/application'
    place(listing(port, [{ ...startedIn(first, 1, 'x', 100), cwd: long }]))
    const dialog = await openSheet()
    const radio = within(dialog).getByRole('radio', { name: 'application' })
    const line = radio.closest('label')?.querySelector('.ms-row-detail')?.textContent ?? ''
    expect(line).toContain('…')
    expect(line.startsWith(long.slice(0, 20))).toBe(true)
    expect(line.endsWith(long.slice(-27))).toBe(true)
    expect(line.length).toBeLessThan(long.length)
    expect(radio.closest('label')).toHaveAttribute('title', long)
  })

  it('distinguishes folders when a refresh adds a path with the same shortened form', async () => {
    const { port, controls } = fakeHost()
    controls.withDefaultShell('managed', 'default')
    const first = await firstSession(port)
    const east = '/srv/customer projects/east/releases/current/packages/dashboard'
    const west = '/srv/customer projects/west/releases/current/packages/dashboard'
    const rows = [{ ...startedIn(first, 1, 'dashboard', 100), cwd: east }]
    place(listing(port, rows))
    const dialog = await openSheet()
    const group = within(dialog).getByRole('radiogroup', { name: 'Start in' })
    expect(within(group).getByRole('radio', { name: 'dashboard' })).toBeChecked()

    rows.push({ ...startedIn(first, 2, 'dashboard', 200), cwd: west })
    fireEvent(document, new Event('visibilitychange'))
    await waitFor(() => expect(within(group).getAllByRole('radio', { name: 'dashboard' })).toHaveLength(2))
    const [newer, original] = within(group).getAllByRole('radio', { name: 'dashboard' })
    expect(original).toBeChecked()
    expect(newer).not.toBeChecked()
    for (const [choice, path] of [[original, east], [newer, west]] as const) {
      const detail = choice.closest('label')?.querySelector('.ms-row-detail')
      expect(detail).toBeVisible()
      expect(detail?.textContent).toBe(path)
    }
    expect(original).toHaveAccessibleDescription(east)
    expect(newer).toHaveAccessibleDescription(west)
    await userEvent.click(newer)
    await userEvent.click(within(dialog).getByRole('button', START))
    const sent = await sentParams(port, { cwd: west })
    await waitFor(() => expect(controls.sessionCreates).toEqual([sent]))
  })

  it.each(['folder', 'switch', 'none'] as const)(
    'removes the selected folder on refresh with focus on %s',
    async (focus) => {
      const { port, controls } = fakeHost()
      const first = await firstSession(port)
      const rows = [startedIn(first, 1, 'docs', 100), startedIn(first, 2, 'site', 200)]
      place(listing(port, rows))
      const dialog = await openSheet()
      const folder = within(dialog).getByRole('radio', { name: 'docs' })
      const fallback = within(dialog).getByRole('radio', { name: 'Default folder' })
      const toggle = within(dialog).getByRole('switch', WINDOW)
      await userEvent.click(folder)
      expect(folder).toBeChecked()
      expect(folder).toHaveFocus()
      if (focus === 'switch') toggle.focus()
      if (focus === 'none') folder.blur()
      const before = { folder, switch: toggle, none: document.body }[focus]
      expect(before).toHaveFocus()

      rows.shift()
      fireEvent(document, new Event('visibilitychange'))
      await waitFor(() => expect(folder).not.toBeInTheDocument())
      expect(fallback).toBeChecked()
      expect(within(dialog).getByRole('radio', { name: 'site' })).not.toBeChecked()
      expect(focus === 'folder' ? fallback : before, 'focus after folder removal').toHaveFocus()
      expect(controls.sessionCreates).toHaveLength(0)
    }
  )

  it('chooses one folder at a time, and a new opening starts on the newest folder again', async () => {
    const { port } = fakeHost()
    const first = await firstSession(port)
    place(listing(port, [startedIn(first, 1, 'docs', 100), startedIn(first, 2, 'site', 200)]))
    const dialog = await openSheet()
    expect(within(dialog).getByRole('radio', { name: 'site' })).toBeChecked()
    await userEvent.click(within(dialog).getByRole('radio', { name: 'docs' }))
    expect(within(dialog).getByRole('radio', { name: 'docs' })).toBeChecked()
    expect(within(dialog).getByRole('radio', { name: 'site' })).not.toBeChecked()
    await userEvent.click(within(dialog).getByRole('radio', { name: 'Default folder' }))
    expect(within(dialog).getByRole('radio', { name: 'Default folder' })).toBeChecked()
    await userEvent.click(within(dialog).getByRole('radio', { name: 'docs' }))
    await userEvent.click(within(dialog).getByRole('button', { name: 'Close new session' }))
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull()
    }, { timeout: 3000 })
    const again = await openSheet()
    expect(within(again).getByRole('radio', { name: 'site' })).toBeChecked()
    expect(within(again).getByRole('radio', { name: 'docs' })).not.toBeChecked()
  })

  it('has the switch for a terminal window off at first, keeps it, and reads it again at the next start', async () => {
    const { port } = fakeHost()
    place(port)
    const dialog = await openSheet()
    const toggle = within(dialog).getByRole('switch', WINDOW)
    expect(toggle).toHaveAttribute('aria-checked', 'false')
    await userEvent.click(toggle)
    expect(toggle).toHaveAttribute('aria-checked', 'true')
    expect(JSON.parse(localStorage.getItem(WINDOW_KEY) ?? 'null')).toEqual({ version: 1, value: true })

    // The next start of the phone's application finds the choice where it was kept.
    cleanup()
    place(port)
    const next = await openSheet()
    expect(within(next).getByRole('switch', WINDOW)).toHaveAttribute('aria-checked', 'true')

    // A sheet that opens again reads it again: what is kept now is what shows.
    await userEvent.click(within(next).getByRole('button', { name: 'Close new session' }))
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull()
    }, { timeout: 3000 })
    localStorage.setItem(WINDOW_KEY, JSON.stringify({ version: 1, value: false }))
    const last = await openSheet()
    expect(within(last).getByRole('switch', WINDOW)).toHaveAttribute('aria-checked', 'false')
  })

  it('asks the host for a session in the default folder, with no window, and opens the new session', async () => {
    const { port, controls } = fakeHost()
    controls.withDefaultShell('managed', 'default')
    const opened: string[] = []
    const listOpened: SessionVisit[] = []
    place(listing(port, []), {
      onOpen: (visit) => {
        listOpened.push(visit)
      },
      onOpenStarted: (sessionId) => {
        opened.push(sessionId)
      }
    })
    const dialog = await openSheet()
    await userEvent.click(within(dialog).getByRole('button', START))
    await waitFor(() => {
      expect(opened).toEqual(['8a7b6c50-22bb-4c3d-8e4f-000000000204'])
    })
    // The start opens the session as a started one: the list's own way into a session is not used.
    expect(listOpened).toEqual([])
    expect(controls.sessionCreates).toEqual([await sentParams(port, {})])
    await waitFor(() => {
      expect(dialog).toHaveAttribute('data-open', 'false')
    })
  })

  it('asks for another folder with a window, in the stock shell the host chose', async () => {
    const { port, controls } = fakeHost()
    controls.withDefaultShell('native_compat', 'host_configuration')
    const first = await firstSession(port)
    place(listing(port, [startedIn(first, 1, 'docs', 100), startedIn(first, 2, 'site', 200)]))
    const dialog = await openSheet()
    await userEvent.click(within(dialog).getByRole('radio', { name: 'docs' }))
    await userEvent.click(within(dialog).getByRole('switch', WINDOW))
    await userEvent.click(within(dialog).getByRole('button', START))
    await waitFor(() => {
      expect(controls.sessionCreates).toHaveLength(1)
    })
    // The request carries the switch for a window as it stood at the press.
    expect(controls.sessionCreates[0]).toEqual(
      await sentParams(port, {
        cwd: '/Users/rs/work/docs',
        presentation: 'terminal',
        shell_mode: 'native_compat',
        launch_profile: { startup: 'host_default', fenced_launch: false, command_integrations: [] }
      })
    )
  })

  it('reads Starting… and makes one request for two quick presses, and the backdrop does not close it', async () => {
    const { port, controls } = fakeHost()
    controls.withDefaultShell('managed', 'default')
    const gate = deferred()
    const calls: SessionCreateParams[] = []
    const held: HostPort = {
      ...port,
      sessionCreate: (...args: Parameters<HostPort['sessionCreate']>) => {
        calls.push(args[0])
        return gate.promise.then(() => port.sessionCreate(...args))
      }
    }
    const opened: string[] = []
    place(held, {
      onOpenStarted: (sessionId) => {
        opened.push(sessionId)
      }
    })
    const dialog = await openSheet()
    const start = within(dialog).getByRole('button', START)
    // Both presses reach the button before it has rendered as disabled, so only the sheet's own guard
    // can stop the second.
    act(() => {
      start.click()
      start.click()
    })
    expect(await within(dialog).findByRole('button', { name: 'Starting…' })).toBeDisabled()
    expect(within(dialog).getByTestId('new-session-sheet')).toHaveAttribute('data-busy', 'true')
    await waitFor(() => {
      expect(calls).toHaveLength(1)
    })
    await userEvent.click(within(dialog).getByRole('button', { name: 'Starting…' }))
    await userEvent.click(screen.getByTestId('sheet-scrim'))
    await act(async () => {
      await Promise.resolve()
    })
    expect(calls).toHaveLength(1)
    expect(dialog).toHaveAttribute('data-open', 'true')

    await act(async () => {
      gate.resolve()
      await gate.promise
    })
    await waitFor(() => {
      expect(opened).toHaveLength(1)
    })
    expect(controls.sessionCreates).toHaveLength(1)
  })

  it('keeps the sheet and says the reason that the host’s receipt carries, and Start is ready again', async () => {
    const { port, controls } = fakeHost()
    controls.withCreateAnswer('refused')
    const opened: string[] = []
    place(port, {
      onOpenStarted: (sessionId) => {
        opened.push(sessionId)
      }
    })
    const dialog = await openSheet()
    await userEvent.click(within(dialog).getByRole('button', START))
    const banner = await within(dialog).findByText(NOT_STARTED)
    // The reason is the receipt's own, not the line that says only that the host refused.
    expect(banner.parentElement).toHaveTextContent('This computer is at its limit of sessions.')
    expect(banner.parentElement).not.toHaveTextContent('The host refused that.')
    expect(within(dialog).getByRole('button', START)).toBeEnabled()
    expect(dialog).toHaveAttribute('data-open', 'true')
    expect(opened).toEqual([])
  })

  it('says that the host refused where the receipt carries no reason', async () => {
    const { port } = fakeHost()
    const refused: Answer = {
      receipt: { state: 'refused', error: null },
      action_id: null,
      value: null
    } as unknown as Answer
    place({ ...port, sessionCreate: () => Promise.resolve(refused) })
    const dialog = await openSheet()
    await userEvent.click(within(dialog).getByRole('button', START))
    const banner = await within(dialog).findByText(NOT_STARTED)
    expect(banner.parentElement).toHaveTextContent('The host refused that.')
    expect(within(dialog).getByRole('button', START)).toBeEnabled()
  })

  it('says the host’s own words where the request is refused outright', async () => {
    const { port, controls } = fakeHost()
    controls.withDefaultShell('managed', 'default')
    controls.withoutQualifiedShell()
    place(port)
    const dialog = await openSheet()
    await userEvent.click(within(dialog).getByRole('button', START))
    const banner = await within(dialog).findByText(NOT_STARTED)
    expect(banner.parentElement?.textContent).toMatch(/qualified shell/)
    expect(within(dialog).getByRole('button', START)).toBeEnabled()
    expect(dialog).toHaveAttribute('data-open', 'true')
  })

  it('closes the sheet where it is not known whether a session started, says so once, and reads the list again', async () => {
    const { port } = fakeHost()
    let reads = 0
    let creates = 0
    const unknown: Answer = { receipt: null, action_id: 'action-9', value: null }
    const opened: string[] = []
    place(
      {
        ...port,
        sessionList: (...args: Parameters<HostPort['sessionList']>) => {
          reads += 1
          return port.sessionList(...args)
        },
        sessionCreate: () => {
          creates += 1
          return Promise.resolve(unknown)
        }
      },
      {
        onOpenStarted: (sessionId) => {
          opened.push(sessionId)
        }
      }
    )
    const dialog = await openSheet()
    const before = reads
    await userEvent.click(within(dialog).getByRole('button', START))
    await waitFor(() => {
      expect(dialog).toHaveAttribute('data-open', 'false')
    })
    // The fact is one passing message, short; the heading of a refusal is never shown for it.
    expect(NOT_KNOWN).toBe('Not known whether the session started. The list shows it if it did.')
    expect(said(NOT_KNOWN).length).toBeGreaterThan(0)
    expect(screen.queryByText(NOT_STARTED)).toBeNull()
    await waitFor(() => {
      expect(reads).toBeGreaterThan(before)
    })
    expect(opened).toEqual([])
    // Nothing on the screen offers a second request for what may be a first that arrived.
    await waitFor(
      () => {
        expect(screen.queryByRole('dialog')).toBeNull()
      },
      { timeout: 3000 }
    )
    expect(screen.queryByRole('button', START)).toBeNull()
    expect(creates).toBe(1)
  })

  it('closes the sheet the same way where the host says the outcome is unknown, or the answer is lost on the way', async () => {
    const { port } = fakeHost()
    const lost = Object.assign(new Error('The host did not say what became of it.'), {
      code: 'OUTCOME_UNKNOWN',
      retry: 'outcome_unknown'
    })
    const failures: Error[] = [lost, new TypeError('Failed to fetch')]
    for (const failure of failures) {
      let creates = 0
      place({
        ...port,
        sessionCreate: () => {
          creates += 1
          return Promise.reject(failure)
        }
      })
      const dialog = await openSheet()
      await userEvent.click(within(dialog).getByRole('button', START))
      await waitFor(() => {
        expect(dialog).toHaveAttribute('data-open', 'false')
      })
      expect(said(NOT_KNOWN).length).toBeGreaterThan(0)
      expect(screen.queryByText(NOT_STARTED)).toBeNull()
      expect(creates).toBe(1)
      cleanup()
    }
  })

  it('closes the sheet the same way where a failure that has the host’s shape but did not come through the boundary follows the request', async () => {
    const { port } = fakeHost()
    let creates = 0
    place({
      ...port,
      sessionCreate: () => {
        creates += 1
        return Promise.reject({ code: 'SESSION_LIMIT', message: 'No room for another session.' })
      }
    })
    const dialog = await openSheet()
    await userEvent.click(within(dialog).getByRole('button', START))
    await waitFor(() => {
      expect(dialog).toHaveAttribute('data-open', 'false')
    })
    expect(said(NOT_KNOWN).length).toBeGreaterThan(0)
    expect(screen.queryByText(NOT_STARTED)).toBeNull()
    expect(creates).toBe(1)
  })

  it('closes the sheet the same way where a failure that came through the boundary says the outcome is unknown', async () => {
    const { port } = fakeHost()
    let creates = 0
    place({
      ...port,
      sessionCreate: () => {
        creates += 1
        return Promise.reject(new FakeHostError('OUTCOME_UNKNOWN', 'The host did not say what became of it.').toPayload())
      }
    })
    const dialog = await openSheet()
    await userEvent.click(within(dialog).getByRole('button', START))
    await waitFor(() => {
      expect(dialog).toHaveAttribute('data-open', 'false')
    })
    expect(said(NOT_KNOWN).length).toBeGreaterThan(0)
    expect(screen.queryByText(NOT_STARTED)).toBeNull()
    expect(creates).toBe(1)
  })

  it('keeps the sheet with the reason, and Start ready again, where a failure that came through the boundary refuses the request', async () => {
    const { port } = fakeHost()
    let creates = 0
    place({
      ...port,
      sessionCreate: () => {
        creates += 1
        return Promise.reject(new FakeHostError('SESSION_LIMIT', 'No room for another session.').toPayload())
      }
    })
    const dialog = await openSheet()
    await userEvent.click(within(dialog).getByRole('button', START))
    const banner = await within(dialog).findByText(NOT_STARTED)
    expect(banner.parentElement?.textContent).toMatch(/No room for another session\./)
    expect(within(dialog).getByRole('button', START)).toBeEnabled()
    expect(dialog).toHaveAttribute('data-open', 'true')
    expect(said(NOT_KNOWN)).toHaveLength(0)
    expect(creates).toBe(1)
  })

  it('has sent nothing where a failure comes before the call: the sheet stays with its failure, and Start is ready again', async () => {
    const { port, controls } = fakeHost()
    // A read of the host with nothing in it, once the sheet is open: the request's parameters cannot be made.
    let empty = false
    place({ ...port, hostInfo: () => (empty ? Promise.resolve(null as never) : port.hostInfo()) })
    const dialog = await openSheet()
    empty = true
    await userEvent.click(within(dialog).getByRole('button', START))
    await within(dialog).findByText(NOT_STARTED)
    expect(within(dialog).getByRole('button', START)).toBeEnabled()
    expect(dialog).toHaveAttribute('data-open', 'true')
    expect(said(NOT_KNOWN)).toHaveLength(0)
    expect(controls.sessionCreates).toHaveLength(0)
  })

  it('says its own words, and none of the engine’s, where its own code throws before the call', async () => {
    const { port, controls } = fakeHost()
    let empty = false
    place({ ...port, hostInfo: () => (empty ? Promise.resolve(null as never) : port.hostInfo()) })
    const dialog = await openSheet()
    empty = true
    await userEvent.click(within(dialog).getByRole('button', START))
    const banner = await within(dialog).findByText(NOT_STARTED)
    const words = banner.parentElement?.textContent ?? ''
    expect(words).toContain(FAILED_WORDS)
    expect(words, 'no word of the engine’s').not.toMatch(/null|undefined|TypeError|Cannot/)
    expect(controls.sessionCreates).toHaveLength(0)
  })

  it('has sent nothing where the port’s own call throws before it returns a promise: the sheet stays, and Start is ready again', async () => {
    const { port } = fakeHost()
    let calls = 0
    place({
      ...port,
      sessionCreate: () => {
        calls += 1
        throw new Error('the port threw')
      }
    })
    const dialog = await openSheet()
    await userEvent.click(within(dialog).getByRole('button', START))
    const banner = await within(dialog).findByText(NOT_STARTED)
    expect(banner.parentElement?.textContent).toContain(FAILED_WORDS)
    expect(within(dialog).getByRole('button', START)).toBeEnabled()
    expect(dialog).toHaveAttribute('data-open', 'true')
    expect(said(NOT_KNOWN), 'not an outcome that is not known').toHaveLength(0)
    expect(calls).toBe(1)
  })

  it('stops waiting 20 seconds after the press: the outcome is not known, and a late answer is only said', async () => {
    const { port, controls } = fakeHost()
    controls.withDefaultShell('managed', 'default')
    const gate = deferred()
    const opened: string[] = []
    place(
      {
        ...port,
        sessionCreate: (...args: Parameters<HostPort['sessionCreate']>) =>
          gate.promise.then(() => port.sessionCreate(...args))
      },
      {
        onOpenStarted: (sessionId) => {
          opened.push(sessionId)
        }
      }
    )
    const dialog = await openSheet()
    takeTheClock()
    act(() => {
      fireEvent.click(within(dialog).getByRole('button', START))
    })
    await flush()
    expect(within(dialog).getByRole('button', { name: 'Starting…' })).toBeDisabled()
    expect(ANSWER_BOUND_MS).toBe(20_000)
    await pass(ANSWER_BOUND_MS - 1)
    expect(within(dialog).getByRole('button', { name: 'Starting…' }), 'still waiting 1 ms short').toBeDisabled()
    expect(said(NOT_KNOWN)).toHaveLength(0)

    await pass(1)
    expect(dialog, 'the sheet gave up and closed').toHaveAttribute('data-open', 'false')
    expect(said(NOT_KNOWN).length).toBeGreaterThan(0)
    expect(screen.queryByText(NOT_STARTED)).toBeNull()

    // The host answers at last: the session is made, the screen does not move, and one message says it.
    await act(async () => {
      gate.resolve()
      await gate.promise
    })
    await flush()
    expect(said(/^Session \d+ started\.$/).length).toBeGreaterThan(0)
    expect(opened).toEqual([])
    expect(controls.sessionCreates).toHaveLength(1)
  })

  it('says the host’s refusal that comes after the sheet gave up, and moves nothing', async () => {
    const { port } = fakeHost()
    const gate = deferred()
    const refused: Answer = {
      receipt: { state: 'refused', error: { code: 'SESSION_LIMIT', message: 'No room for another session.', retry: 'no_retry' } },
      action_id: null,
      value: null
    } as unknown as Answer
    const opened: string[] = []
    place(
      { ...port, sessionCreate: () => gate.promise.then(() => refused) },
      {
        onOpenStarted: (sessionId) => {
          opened.push(sessionId)
        }
      }
    )
    const dialog = await openSheet()
    takeTheClock()
    act(() => {
      fireEvent.click(within(dialog).getByRole('button', START))
    })
    await flush()
    await pass(ANSWER_BOUND_MS)
    expect(dialog).toHaveAttribute('data-open', 'false')
    await act(async () => {
      gate.resolve()
      await gate.promise
    })
    await flush()
    expect(said('No room for another session.').length).toBeGreaterThan(0)
    expect(opened).toEqual([])
  })

  it('says that the computer did not answer where nothing was sent, keeps the sheet, and sends nothing later', async () => {
    const { port, controls } = fakeHost()
    controls.withDefaultShell('managed', 'default')
    const gate = deferred()
    let holding = false
    const opened: string[] = []
    place(
      {
        ...port,
        hostInfo: () => (holding ? gate.promise.then(() => port.hostInfo()) : port.hostInfo())
      },
      {
        onOpenStarted: (sessionId) => {
          opened.push(sessionId)
        }
      }
    )
    const dialog = await openSheet()
    holding = true
    takeTheClock()
    act(() => {
      fireEvent.click(within(dialog).getByRole('button', START))
    })
    await flush()
    await pass(ANSWER_BOUND_MS)
    expect(within(dialog).getByText(NOT_STARTED).parentElement).toHaveTextContent(NO_ANSWER)
    expect(within(dialog).getByRole('button', START)).toBeEnabled()
    expect(dialog).toHaveAttribute('data-open', 'true')

    await act(async () => {
      gate.resolve()
      await gate.promise
    })
    await flush()
    expect(controls.sessionCreates, 'the wait is over: the late answer of the host sends nothing').toHaveLength(0)
    expect(opened).toEqual([])
  })

  it('closes and sends nothing where the computer in use changes while the sheet is open', async () => {
    const { port, controls } = fakeHost()
    controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: 'studio' })
    controls.setPairing({ hosts: [STUDIO, LAPTOP] })
    place(port)
    const dialog = await openSheet()
    await waitFor(() => {
      expect(within(dialog).getByTestId('new-session-computer')).toHaveTextContent('On studio')
    })
    act(() => {
      controls.setHostInUse({ kind: 'paired', reference: LAPTOP.reference, name: 'laptop' })
      controls.setPairing({ hosts: [{ ...STUDIO, in_use: false }, { ...LAPTOP, in_use: true }] })
    })
    await waitFor(() => {
      expect(dialog).toHaveAttribute('data-open', 'false')
    })
    expect(controls.sessionCreates).toHaveLength(0)
  })

  it('closes and sends nothing where the right to start goes while the sheet is open', async () => {
    const { port, controls } = fakeHost()
    place(port)
    const dialog = await openSheet()
    act(() => {
      controls.setRights(['session.view'])
    })
    await waitFor(() => {
      expect(dialog).toHaveAttribute('data-open', 'false')
    })
    expect(controls.sessionCreates).toHaveLength(0)
  })

  it('sends nothing where the computer changes while the host is asked about itself', async () => {
    const { port, controls } = fakeHost()
    controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: 'studio' })
    controls.setPairing({ hosts: [STUDIO, LAPTOP] })
    const gate = deferred()
    let holding = false
    place({
      ...port,
      hostInfo: () => (holding ? gate.promise.then(() => port.hostInfo()) : port.hostInfo())
    })
    const dialog = await openSheet()
    await waitFor(() => {
      expect(within(dialog).getByTestId('new-session-computer')).toHaveTextContent('On studio')
    })
    holding = true
    await userEvent.click(within(dialog).getByRole('button', START))
    act(() => {
      controls.setHostInUse({ kind: 'paired', reference: LAPTOP.reference, name: 'laptop' })
      controls.setPairing({ hosts: [{ ...STUDIO, in_use: false }, { ...LAPTOP, in_use: true }] })
    })
    await act(async () => {
      gate.resolve()
      await gate.promise
    })
    await act(async () => {
      await Promise.resolve()
    })
    expect(controls.sessionCreates, 'the request names a computer that is no longer the one in use').toHaveLength(0)
  })

  it('says the session that started after the person left, and opens nothing', async () => {
    const { port, controls } = fakeHost()
    controls.withDefaultShell('managed', 'default')
    controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: 'studio' })
    controls.setPairing({ hosts: [STUDIO, LAPTOP] })
    const gate = deferred()
    let asked = 0
    const opened: string[] = []
    place(
      {
        ...port,
        sessionCreate: (...args: Parameters<HostPort['sessionCreate']>) => {
          asked += 1
          return gate.promise.then(() => port.sessionCreate(...args))
        }
      },
      {
        onOpenStarted: (sessionId) => {
          opened.push(sessionId)
        }
      }
    )
    const dialog = await openSheet()
    await waitFor(() => {
      expect(within(dialog).getByTestId('new-session-computer')).toHaveTextContent('On studio')
    })
    await userEvent.click(within(dialog).getByRole('button', START))
    await waitFor(() => {
      expect(asked).toBe(1)
    })
    // The person goes to another computer while the host is still making the session.
    act(() => {
      controls.setHostInUse({ kind: 'paired', reference: LAPTOP.reference, name: 'laptop' })
      controls.setPairing({ hosts: [{ ...STUDIO, in_use: false }, { ...LAPTOP, in_use: true }] })
    })
    await waitFor(() => {
      expect(dialog).toHaveAttribute('data-open', 'false')
    })
    await act(async () => {
      gate.resolve()
      await gate.promise
    })
    await waitFor(() => {
      expect(said(/^Session \d+ started\.$/).length).toBeGreaterThan(0)
    })
    expect(opened, 'the screen did not move').toEqual([])
  })

  it('opens the session and says that the window did not open, where the host made it without one', async () => {
    const { port, controls } = fakeHost()
    controls.withDefaultShell('managed', 'default')
    controls.withCreateAnswer('window_failed')
    const opened: string[] = []
    place(port, {
      onOpenStarted: (sessionId) => {
        opened.push(sessionId)
      }
    })
    const dialog = await openSheet()
    await userEvent.click(within(dialog).getByRole('switch', WINDOW))
    await userEvent.click(within(dialog).getByRole('button', START))
    await waitFor(() => {
      expect(opened).toHaveLength(1)
    })
    await waitFor(() => {
      expect(said(NO_WINDOW).length).toBeGreaterThan(0)
    })
    expect(NO_WINDOW).toBe('The terminal window did not open on the computer.')
  })

  it('gives the focus back to the control that opened the sheet, which a touch browser did not focus', async () => {
    const { port } = fakeHost()
    place(port)
    const control = await screen.findByTestId('new-session-control')
    // A press that gives its button no focus, as touch Safari does.
    fireEvent.click(control)
    const dialog = await screen.findByRole('dialog', { name: 'New session' })
    expect(control).not.toHaveFocus()
    await userEvent.click(within(dialog).getByRole('button', { name: 'Close new session' }))
    await waitFor(
      () => {
        expect(control).toHaveFocus()
      },
      { timeout: 3000 }
    )
  })
})
