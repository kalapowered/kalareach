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
