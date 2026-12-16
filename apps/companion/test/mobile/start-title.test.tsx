import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, expect, it } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import type { HostPort } from '../../src/host/port'
import { MobileApp } from '../../src/mobile/MobileApp'

afterEach(() => {
  cleanup()
  localStorage.clear()
})

async function start(number: string, wrongEnvironment = false) {
  const { port, controls } = fakeHost()
  controls.reachAsPhone({ rights: ['session.view', 'session.create', 'session.close'] })
  controls.withDefaultShell('managed', 'default')
  const wrapped: HostPort = {
    ...port,
    async sessionCreate(...args) {
      const response = await port.sessionCreate(...args)
      if (!response.value) throw new Error('Missing creation result')
      const session = response.value.session
      const environment = wrongEnvironment ? '3f1a2c40-11aa-4b2c-9d3e-000000000002' : session.environment_id
      return {
        ...response,
        value: { ...response.value, session: { ...session, environment_id: environment, display_number: number } }
      }
    }
  }
  render(<AppProvider port={wrapped}><MobileApp surface="ios" storage={null} /></AppProvider>)
  const sections = await screen.findByRole('navigation', { name: 'Sections' })
  await userEvent.click(within(sections).getByRole('button', { name: 'Sessions' }))
  await userEvent.click(await screen.findByTestId('new-session-control'))
  const sheet = await screen.findByRole('dialog', { name: 'New session' })
  await userEvent.click(within(sheet).getByRole('button', { name: 'Start' }))
  await screen.findByRole('button', { name: 'Session actions' })
  expect(controls.sessionCreates).toHaveLength(1)
  expect(screen.getByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
  return controls
}

it('keeps every digit of the confirmed number on this computer only', async () => {
  const number = '9007199254740993'
  const host = await start(number)
  const heading = await screen.findByRole('heading', { level: 1, name: 'Session ' + number })
  expect(heading).toHaveTextContent('Session ' + number)
  expect(JSON.stringify(localStorage)).not.toContain(number)
  const before = host.connectionHistory().at(-1)!
  act(() => host.replaceConnection())
  const after = host.connectionHistory().at(-1)!
  expect(after.link).not.toBe(before.link)
  expect(after.inbox_epoch).toBe(before.inbox_epoch)
  expect(heading).toHaveAccessibleName('Session ' + number)
  act(() => host.setHostInUse({ kind: 'paired', reference: 'second-reference', name: 'Studio' }))
  await waitFor(() => expect(screen.getByRole('heading', { level: 1 })).toHaveAccessibleName('Session'))
  expect(host.sessionCreates).toHaveLength(1)
  expect(host.launches).toEqual([])
})

it.each([
  ['zero', '0', false],
  ['absent', '', false],
  ['invalid', '42a', false],
  ['out of range', '18446744073709551616', false],
  ['another environment', '42', true]
] as const)('leaves the new heading unnamed for %s', async (_, number, mismatch) => {
  await start(number, mismatch)
  expect(screen.getByRole('heading', { level: 1 })).toHaveAccessibleName('Session')
})

it('hides a number when a new epoch keeps the same computer reference', async () => {
  const host = await start('42')
  await screen.findByRole('heading', { level: 1, name: 'Session 42' })
  const state = host.connectionHistory().at(-1)!
  act(() => host.tellConnection({ ...state, revision: state.revision + 1, inbox_epoch: state.inbox_epoch + 1 }))
  await waitFor(() => expect(screen.getByRole('heading', { level: 1 })).toHaveAccessibleName('Session'))
})

it('hides the number while the phone cannot view the session', async () => {
  const host = await start('42')
  await screen.findByRole('heading', { level: 1, name: 'Session 42' })
  act(() => host.setRights(['session.create']))
  await waitFor(() => expect(screen.getByRole('heading', { level: 1 })).toHaveAccessibleName('Session'))
})

it.each(['empty', 'refresh failed', 'already listed'])('opens the listed session once after a lost start reply (%s)', async (scenario) => {
  const { port, controls } = fakeHost()
  controls.reachAsPhone({ rights: ['session.view', 'session.create'] })
  controls.withDefaultShell('managed', 'default')
  const created = new Set<string>()
  const phone: HostPort = {
    ...port,
    async sessionList(params) {
      const listed = await port.sessionList(params)
      if (scenario === 'already listed') return listed
      return { ...listed, sessions: (listed.sessions ?? []).filter((row) => created.has(row.session_id)) }
    },
    async sessionCreate(...args) {
      const done = await port.sessionCreate(...args)
      if (!done.value) throw new Error('The host did not start the session')
      created.add(done.value.session.session_id)
      // The host created the session. The phone receives only the action ID.
      return { receipt: null, value: null, action_id: 'a8888888-0000-4000-8000-000000000001', answer_lost: true }
    }
  }
  render(<AppProvider port={phone}><MobileApp surface="ios" storage={null} /></AppProvider>)
  const sections = await screen.findByRole('navigation', { name: 'Sections' })
  await userEvent.click(within(sections).getByRole('button', { name: 'Sessions' }))
  const toolbar = await screen.findByTestId('new-session-control')
  const existing = scenario === 'already listed'
  const first = existing ? (await screen.findAllByTestId('session-number'))[0] : await screen.findByText('No sessions yet.')
  const wake = () => {
    act(() => { document.dispatchEvent(new Event('visibilitychange')) })
  }
  if (scenario === 'empty') {
    const normal = controls.hold('sessionList')
    wake()
    await waitFor(() => expect(normal.count).toBe(1))
    expect(first).toBeInTheDocument()
    expect(screen.queryByText('Reading the sessions…')).toBeNull()
    await act(async () => { normal.release() })
  }
  const entry = screen.getAllByRole('button', { name: 'New session' }).find((button) => button !== toolbar)
  if (!existing && !entry) throw new Error('Missing empty list button')
  await userEvent.click(entry ?? toolbar)
  const sheet = await screen.findByRole('dialog', { name: 'New session' })
  const list = controls.hold('sessionList')
  if (scenario === 'refresh failed') controls.failNextSessionList('The first refresh failed.')
  await userEvent.click(within(sheet).getByRole('button', { name: 'Start' }))
  await waitFor(() => expect(sheet).not.toBeInTheDocument())
  expect(list.count).toBe(1)
  expect(controls.standings.opens).toEqual([])
  expect(screen.queryByText('No sessions yet.')).toBeNull()
  expect(toolbar).toBeEnabled()
  expect(toolbar).toHaveFocus()
  if (existing) expect(first).toBeInTheDocument()
  else expect(screen.getByText('Reading the sessions…')).toBeInTheDocument()
  act(() => list.release())
  if (scenario === 'refresh failed') {
    await screen.findByText('Could not load your sessions. They load again when your computer answers.')
    expect(screen.queryByText('No sessions yet.')).toBeNull()
    expect(toolbar).toBeEnabled()
    wake()
  }
  const number = await screen.findByText('Session 4', { selector: '[data-testid="session-number"]' })
  expect(controls.standings.opens).toEqual([])
  await userEvent.click(number)
  expect(await screen.findByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
  await waitFor(() => expect(controls.standings.opens.map((open) => open.sessionId)).toEqual([...created]))
  expect(controls.sessionCreates).toHaveLength(1)
  expect(controls.terminalViews).toEqual([])
  expect(controls.launches).toEqual([])
  expect(controls.submissions).toBe(0)
})
