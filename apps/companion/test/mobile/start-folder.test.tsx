import { cleanup, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, expect, it } from 'vitest'
import { AppProvider } from '../../src/app/state'
import { BackStackProvider } from '../../src/components/back-stack'
import { fakeHost } from '../../src/host/fake'
import type { HostPort } from '../../src/host/port'
import { MobileApp } from '../../src/mobile/MobileApp'

afterEach(() => {
  cleanup()
  localStorage.clear()
})

const HOME = '/home/a folder'

function expectFolder(choice: HTMLElement, path: string) {
  expect(choice).toBeChecked()
  expect(choice).toHaveAccessibleDescription(path)
  const detail = choice.closest('label')?.querySelector('.ms-row-detail')
  expect(detail).toBeVisible()
  expect(detail?.textContent).toBe(path)
}

async function studio(empty: boolean, home?: string) {
  const { port, controls } = fakeHost()
  controls.reachAsPhone({ host: 'Studio', rights: ['session.view', 'session.create'] })
  controls.withDefaultShell('managed', 'default')
  const requests: Parameters<HostPort['sessionCreate']>[0][] = []
  const made: string[] = []
  const returned: string[] = []
  const host: HostPort = {
    ...port,
    async sessionCreate(params, subject) {
      // Record what the phone sent. Only Studio knows where its default starts a session.
      requests.push(params)
      const start = params.cwd === null && home !== undefined ? { ...params, cwd: home } : params
      const result = await port.sessionCreate(start, subject)
      if (!result.value) throw new Error('Missing scripted creation')
      made.push(result.value.session.session_id)
      returned.push(result.value.session.cwd)
      return result
    },
    async sessionList(params) {
      const result = await port.sessionList(params)
      if (!empty) return result
      // Hide the three example rows. Every folder in the visible list came from a creation.
      return { ...result, sessions: result.sessions.filter((row) => made.includes(row.session_id)) }
    }
  }
  const person = userEvent.setup()
  render(
    <AppProvider port={host}>
      <BackStackProvider source={host}>
        <MobileApp surface="android" storage={null} />
      </BackStackProvider>
    </AppProvider>
  )
  await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
  if (empty) await screen.findByText('No sessions yet.')
  else await screen.findByText('Session 3')

  const open = async () => {
    await person.click(await screen.findByTestId('new-session-control'))
    const sheet = await screen.findByRole('dialog', { name: 'New session' })
    await waitFor(() => expect(sheet).toHaveAttribute('data-presentation', 'here'))
    expect(within(sheet).getByTestId('new-session-computer')).toHaveTextContent('On Studio')
    const folders = within(sheet).getByRole('radiogroup', { name: 'Start in' })
    return within(folders)
  }
  const start = async (requested: string | null, expected: string) => {
    const count = made.length
    await person.click(screen.getByRole('button', { name: 'Start' }))
    expect(await screen.findByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
    expect(controls.sessionCreates).toHaveLength(count + 1)
    expect(requests[count]).toMatchObject({ cwd: requested, presentation: 'invisible', shell_mode: 'managed' })
    expect(controls.standings.opens.map((opening) => opening.sessionId)).toEqual(made)
    expect(returned[count], 'folder reported by Studio').toBe(expected)
    await person.click(await screen.findByRole('button', { name: /^Back to sessions/ }))
    const number = await screen.findByText('Session ' + String(4 + count))
    const rows = Array.from(document.querySelectorAll<HTMLButtonElement>('button.pl-row[data-session]'))
    expect(rows).toHaveLength((empty ? 0 : 3) + made.length)
    expect(new Set(rows.map((item) => item.dataset.session)).size).toBe(rows.length)
    const row = number.closest('button')!
    expect(row).toHaveAttribute('data-session', made[count])
    expect(row).toBeVisible()
    const line = within(row).getByTestId('session-second-line')
    expect(line).toBeVisible()
    // A folder with no name of its own (the root) leaves the session number as the row's title, which shows it once.
    expect(line.textContent).toBe(expected === '/' ? expected : 'Session ' + String(4 + count) + ' · ' + expected)
    expect(controls.terminalViews).toHaveLength(0)
    expect(controls.launches).toHaveLength(0)
  }
  return { open, person, start, requests }
}

for (const folder of ['/', HOME]) {
  it('offers the folder Studio returned for the first default Start in ' + folder, async () => {
    const { open, start, requests } = await studio(true, folder === '/' ? undefined : folder)
    const first = await open()
    expect(first.getAllByRole('radio')).toHaveLength(1)
    expect(first.getByRole('radio', { name: 'Default folder' })).toBeChecked()
    await start(null, folder)

    const next = await open()
    expect(next.getAllByRole('radio')).toHaveLength(2)
    const chosen = next.getByRole('radio', { name: folder === HOME ? 'a folder' : '/' })
    expectFolder(chosen, folder)
    expect(next.getByRole('radio', { name: 'Default folder' })).not.toBeChecked()
    await start(folder, folder)
    expect(requests.map((p) => p.cwd)).toEqual([null, folder])
    const again = await open()
    expect(again.getAllByRole('radio')).toHaveLength(2)
    expectFolder(again.getAllByRole('radio')[0], folder)
  })
}

it('keeps an explicit folder as the next choice even when Studio has a different default', async () => {
  const { open, person, start } = await studio(false, HOME)
  const first = await open()
  expect(first.getByRole('radio', { name: 'notes' })).toBeChecked()
  const chosen = first.getByRole('radio', { name: 'kalareach' })
  const path = '/Users/rs/work/kalareach'
  expect(chosen).toHaveAccessibleDescription(path)
  await person.click(chosen)
  await start(path, path)
  const next = await open()
  expect(next.getByRole('radio', { name: 'kalareach' })).toBeChecked()
  expectFolder(next.getAllByRole('radio')[0], path)
  expect(next.getByRole('radio', { name: 'Default folder' })).not.toBeChecked()
  expect(next.queryByRole('radio', { name: 'a folder' })).toBeNull()
})
