import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, expect, it } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import type { HostPort, HostRow } from '../../src/host/port'
import { MobileApp } from '../../src/mobile/MobileApp'

afterEach(cleanup)

const studio: HostRow = {
  reference: 'studio-reference',
  name: 'Studio',
  mark: '3fa9-1c07-b2e4-77ab',
  in_use: true,
  owner: true,
  authority: 'view sessions',
  grant_expires_at_ms: null,
  in_contact: true
}
const laptop: HostRow = {
  ...studio,
  reference: 'laptop-reference',
  name: 'Laptop',
  mark: '41b2-9c0d-77e1-02aa',
  in_use: false
}

function tab(name: string) {
  fireEvent.click(within(screen.getByRole('navigation', { name: 'Sections' })).getByRole('button', { name }))
}

/** Each computer has a session numbered 4. The phone uses one port for both. */
async function phone() {
  const { port, controls } = fakeHost()
  controls.reachAsPairedDevice()
  controls.setHostInUse({ kind: 'paired', reference: studio.reference, name: studio.name })
  controls.setPairing({ hosts: [studio, laptop] })
  const job = controls.addWorkingSession()
  const shell = controls.addShellSession()
  controls.describe(job, {
    title: 'Release checks',
    source: 'generated',
    activity_text: 'Checks the archive',
    freshness: 'current'
  })
  controls.describe(shell, { title: 'Notes', source: 'pinned' })
  const paired: HostPort = {
    ...port,
    sessionList: async (params) => {
      const host = port.connectionLatest()?.host
      const id = host?.kind === 'paired' && host.reference === laptop.reference ? shell : job
      const { sessions } = await port.sessionList(params)
      const own = sessions.filter((row) => row.session_id === id)
      return { sessions: own.map((row) => ({ ...row, display_number: '4' })) }
    }
  }
  render(
    <AppProvider port={paired}>
      <MobileApp surface="ios" storage={null} />
    </AppProvider>
  )
  await waitFor(() => expect(port.connectionLatest()?.connected).toBe(true))
  return { controls, port, job, shell }
}

function rowOn(computer: HostRow, id: string) {
  const list = screen.getByRole('list', { name: computer.name })
  const row = within(list).getByRole('button', { name: /Session 4/ })
  expect(row).toHaveAttribute('data-session', id)
  return row
}

it('drops a closing session from Working when the filter returns to Needs you', async () => {
  const { port, controls } = fakeHost()
  controls.reachAsPairedDevice()
  const first = controls.addWorkingSession()
  let closing = false
  const host: HostPort = {
    ...port,
    sessionNumbers: async () => {
      const answer = await port.sessionNumbers()
      // The worker retains the last foreground state until the session closes.
      const sessions = answer.value.sessions.map((session) =>
        closing && session.session_id === first ? { ...session, state: 'closing' as const } : session
      )
      return { ...answer, value: { sessions } }
    }
  }
  render(
    <AppProvider port={host}>
      <MobileApp surface="ios" storage={null} />
    </AppProvider>
  )
  const before = within(await screen.findByTestId('needs-you-working'))
  const original = before.getByRole('button', { name: /^Session 4\s*Claude Code\s*Working$/ })
  expect(original).toHaveAttribute('data-session', first)
  const filters = within(screen.getByRole('group', { name: 'Filter the inbox' }))
  fireEvent.click(filters.getByRole('button', { name: 'All' }))
  expect(screen.queryByTestId('needs-you-working')).toBeNull()
  closing = true
  const next = controls.addWorkingSession()
  fireEvent(document, new Event('visibilitychange'))
  fireEvent.click(filters.getByRole('button', { name: /^Needs you/ }))
  const after = within(await screen.findByTestId('needs-you-working'))
  const current = await after.findByRole('button', { name: /^Session 5\s*Claude Code\s*Working$/ })
  expect(current).toHaveAttribute('data-session', next)
  const ids = after.getAllByRole('button').map((row) => row.getAttribute('data-session'))
  expect(ids, 'closing session in Working').not.toContain(first)
})

it('shows the number once when the new title matches it on return to Sessions', async () => {
  const { controls, job } = await phone()
  tab('Sessions')
  await screen.findByText('Checks the archive')
  const row = rowOn(studio, job)
  expect(within(row).getByTestId('session-second-line')).toHaveTextContent('Session 4 · /Users/rs/work/project-1')
  fireEvent.click(row)
  const back = await screen.findByRole('button', { name: /^Back to sessions/ })
  controls.setForeground(job, null)
  controls.describe(job, { title: 'Session 4', activity_text: 'Checked the installer' })
  fireEvent.click(back)

  const activity = await screen.findByText('Checked the installer')
  const returned = rowOn(studio, job)
  expect(returned).toContainElement(activity)
  expect(within(returned).getByTestId('description-title')).toHaveTextContent(/^Session 4 Generated$/)
  expect(within(returned).queryByTestId('status-pill')).toBeNull()
  expect(returned).toHaveTextContent('Terminal')
  expect(returned).not.toHaveTextContent('Checks the archive')
  const second = within(returned).getByTestId('session-second-line')
  expect(second.textContent, 'repeated session number').toBe('/Users/rs/work/project-1')
  expect(returned).not.toHaveAccessibleName(/Session 4(?!\d).*Session 4(?!\d)/)
})

it('keeps the laptop summary when the previous tab visits return a list and a description late', async () => {
  const { controls, job, shell } = await phone()
  const words = controls.hold('sessionDescribe')
  tab('Sessions')
  await waitFor(() => expect(words.count).toBe(1))
  expect(rowOn(studio, job)).toHaveTextContent('Working')

  tab('Computers')
  const lists = controls.hold('sessionList')
  tab('Sessions')
  await waitFor(() => expect(lists.count).toBe(1))
  tab('Computers')
  fireEvent.click(await screen.findByTestId('use-host'))
  await waitFor(() => expect(screen.getByTestId('host-in-use')).toHaveTextContent('Laptop'))
  tab('Sessions')
  await waitFor(() => expect(lists.count).toBe(2))
  await act(async () => lists.answer(1))
  await waitFor(() => expect(words.count).toBe(2))
  await act(async () => words.answer(1))
  expect(rowOn(laptop, shell)).toHaveTextContent('Notes Pinned')

  await act(async () => {
    lists.release()
    words.release()
  })
  const row = rowOn(laptop, shell)
  expect(row).toHaveTextContent('Notes Pinned')
  expect(row).toHaveTextContent('Terminal')
  expect(within(row).queryByTestId('status-pill')).toBeNull()
  expect(screen.queryByTestId('description-activity')).toBeNull()
})

it('drops a pending activity line when the phone returns to the same session on the first computer', async () => {
  const { controls, port, job, shell } = await phone()
  const words = controls.hold('sessionDescribe')
  tab('Sessions')
  await waitFor(() => expect(words.count).toBe(1))
  expect(rowOn(studio, job)).toHaveTextContent('Working')
  await act(async () => {
    await port.hostsUse(laptop.reference)
  })
  await waitFor(() => expect(words.count).toBe(2))
  await act(async () => words.answer(1))
  expect(rowOn(laptop, shell)).toHaveTextContent('Notes Pinned')

  controls.setForeground(job, null)
  controls.describe(job, { title: 'Release', source: 'pinned', activity_text: null, freshness: 'none' })
  await act(async () => {
    await port.hostsUse(studio.reference)
  })
  expect(rowOn(studio, job)).toHaveTextContent('Terminal')
  await act(async () => words.answer(0))
  expect(rowOn(studio, job), 'the previous visit must not supply the activity').not.toHaveTextContent(
    'Checks the archive'
  )
  await act(async () => words.release())
  expect(rowOn(studio, job)).toHaveTextContent('Release Pinned')
  expect(within(rowOn(studio, job)).queryByTestId('status-pill')).toBeNull()
})

it('retires the working state and description when the same computer replaces its connection', async () => {
  const { controls, job } = await phone()
  tab('Sessions')
  await screen.findByText('Checks the archive')
  expect(rowOn(studio, job)).toHaveTextContent('Working')

  const lists = controls.hold('sessionList')
  fireEvent(document, new Event('visibilitychange'))
  await waitFor(() => expect(lists.count).toBe(1))
  const words = controls.hold('sessionDescribe')
  controls.setForeground(job, null)
  controls.describe(job, { title: 'Archive', source: 'pinned', activity_text: null, freshness: 'none' })
  await act(async () => controls.replaceConnection())
  expect(screen.queryByText('Working'), 'the replacement has not listed any sessions').toBeNull()
  await waitFor(() => expect(lists.count).toBe(2))
  const retained = rowOn(studio, job)
  expect(retained).toHaveAttribute('data-status', 'unknown')
  expect(within(retained).getByTestId('description-title')).toHaveTextContent(/^project-1$/)
  expect(within(retained).getByTestId('session-second-line')).toHaveTextContent('Session 4 · /Users/rs/work/project-1')
  expect(within(retained).queryByTestId('description-activity')).toBeNull()
  expect(retained.querySelector('.pl-meta')).toBeNull()
  expect(words.count).toBe(0)
  await act(async () => lists.answer(1))
  const row = rowOn(studio, job)
  expect(row).toHaveTextContent('Terminal')
  expect(within(row).getByTestId('description-title')).toHaveTextContent(/^project-1$/)
  expect(within(row).queryByTestId('description-activity')).toBeNull()
  await act(async () => words.release())
  await act(async () => lists.release())
  expect(rowOn(studio, job)).toHaveTextContent('Archive Pinned')
  expect(rowOn(studio, job)).toHaveTextContent('Terminal')
  expect(within(rowOn(studio, job)).queryByTestId('status-pill')).toBeNull()
})

it('reads again when a contact report moves the epoch and rejects the late replies of both earlier reads', async () => {
  const { controls, port, job } = await phone()
  tab('Sessions')
  await screen.findByText('Checks the archive')
  const epoch = (await port.connectionState()).inbox_epoch
  const lists = controls.hold('sessionList')
  const words = controls.hold('sessionDescribe')
  fireEvent(document, new Event('visibilitychange'))
  await waitFor(() => expect([lists.count, words.count]).toEqual([1, 1]))
  // Native code moves the epoch when a contact becomes unread, and the stand-in's control does not:
  // the report and the epoch are told together, as native code tells them.
  await act(async () => {
    controls.setUnreadContact()
    controls.setInboxEpoch(epoch + 1)
  })
  expect(screen.getByTestId('host-unread-words')).toHaveTextContent("Could not read Studio's answer.")
  await waitFor(() => expect([lists.count, words.count]).toEqual([2, 1]))
  const unread = rowOn(studio, job)
  expect(unread).toHaveAttribute('data-status', 'unknown')
  expect(unread).not.toHaveTextContent('Checks the archive')

  controls.setForeground(job, null)
  controls.describe(job, { title: 'Archive', source: 'pinned', activity_text: null, freshness: 'none' })
  await act(async () => {
    controls.setContact(null)
    controls.replaceConnection()
    controls.setInboxEpoch(epoch + 2)
  })
  await waitFor(() => expect([lists.count, words.count]).toEqual([3, 1]))
  await act(async () => {
    lists.answer(0)
    lists.answer(1)
    words.answer(0)
  })
  const retained = rowOn(studio, job)
  expect(retained).toHaveAttribute('data-status', 'unknown')
  expect(within(retained).getByTestId('description-title')).toHaveTextContent(/^project-1$/)
  expect(within(retained).queryByTestId('description-activity')).toBeNull()
  expect(retained.querySelector('.pl-meta')).toBeNull()
  expect(screen.queryByTestId('host-unread-words')).toBeNull()
  expect(words.count).toBe(1)

  await act(async () => lists.release())
  await waitFor(() => expect(words.count).toBe(2))
  await act(async () => words.release())
  expect(rowOn(studio, job)).toHaveTextContent('Archive Pinned')
  expect(rowOn(studio, job)).toHaveTextContent('Terminal')
})

it('drops retained rows before a different computer in the same environment answers', async () => {
  const { controls, port, job, shell } = await phone()
  tab('Sessions')
  await screen.findByText('Checks the archive')
  const lists = controls.hold('sessionList')
  await act(async () => controls.replaceConnection())
  await waitFor(() => expect(lists.count).toBe(1))
  expect(rowOn(studio, job)).toHaveAttribute('data-status', 'unknown')
  await act(async () => {
    await port.hostsUse(laptop.reference)
  })
  await waitFor(() => expect(lists.count).toBe(2))
  expect(document.querySelector('.pl-row[data-session]')).toBeNull()
  await act(async () => lists.answer(0))
  expect(document.querySelector('.pl-row[data-session]')).toBeNull()
  await act(async () => lists.release())
  expect(rowOn(laptop, shell)).toHaveTextContent('Notes Pinned')
  expect(screen.queryByText('Checks the archive')).toBeNull()
})

it('drops retained rows before a different environment on the same computer answers', async () => {
  const { controls, job } = await phone()
  tab('Sessions')
  await screen.findByText('Checks the archive')
  const lists = controls.hold('sessionList')
  await act(async () => controls.replaceConnection())
  await waitFor(() => expect(lists.count).toBe(1))
  expect(rowOn(studio, job)).toHaveAttribute('data-status', 'unknown')
  await act(async () => controls.switchHost('another-environment'))
  await waitFor(() => expect(lists.count).toBe(2))
  expect(document.querySelector('.pl-row[data-session]')).toBeNull()
  await act(async () => lists.answer(0))
  expect(document.querySelector('.pl-row[data-session]')).toBeNull()
  await act(async () => lists.release())
  expect(screen.getByText('No sessions yet.')).toBeInTheDocument()
  expect(document.querySelector('.pl-row[data-session]')).toBeNull()
})
