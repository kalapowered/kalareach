import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react'
import { afterEach, expect, it, vi } from 'vitest'

import type { SessionListResult } from '@kalareach/protocol'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import type { HostPort } from '../../src/host/port'
import { MobileApp } from '../../src/mobile/MobileApp'
import { ATTENTION_READ_CADENCE_MS } from '../../src/model/attention'

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  vi.useRealTimers()
})

async function advance(ms: number) {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms)
  })
}

it('refreshes the open sessions, generated activity and finished turn on wake before the next poll', async () => {
  vi.useFakeTimers({ toFake: ['Date', 'setTimeout', 'clearTimeout', 'setInterval', 'clearInterval'] })
  const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible')
  const { port, controls } = fakeHost()
  controls.reachAsPairedDevice()
  const closing = controls.addWorkingSession()
  const active = controls.addWorkingSession()
  const reviewing = controls.addWorkingSession()
  const open = new Set([closing, active, reviewing, controls.addShellSession()])
  // Both lists omit a closed session. A finished turn leaves its session open.
  const listed = (list: SessionListResult) => ({
    sessions: list.sessions.filter((session) => open.has(session.session_id))
  })
  const host: HostPort = {
    ...port,
    sessionList: async (params) => listed(await port.sessionList(params)),
    sessionNumbers: async () => {
      const answer = await port.sessionNumbers()
      return { ...answer, value: listed(answer.value) }
    }
  }
  controls.describe(closing, { title: 'Old build', source: 'pinned' })
  controls.describe(active, {
    title: 'Release checks',
    source: 'generated',
    activity_text: 'Checks the archive',
    freshness: 'stale'
  })
  render(
    <AppProvider port={host}>
      <MobileApp surface="ios" storage={null} />
    </AppProvider>
  )
  await advance(0)
  const sections = within(screen.getByRole('navigation', { name: 'Sections' }))
  fireEvent.click(sections.getByRole('button', { name: 'Sessions' }))
  await advance(0)
  const row = (number: number) => screen.getByRole('button', { name: new RegExp(`Session ${number}\\b`) })
  expect(row(4)).toHaveAttribute('data-session', closing)
  expect(row(4)).toHaveTextContent('Old build Pinned')
  expect(row(5)).toHaveAttribute('data-session', active)
  expect(row(5)).toHaveTextContent('Checks the archive')
  expect(within(row(5)).getByTestId('description-freshness')).toHaveTextContent('Out of date')
  expect(row(6)).toHaveAttribute('data-session', reviewing)
  for (const n of [4, 5, 6]) expect(within(row(n)).getByTestId('status-pill')).toHaveTextContent('Working')

  // Leave all four reads from the next list in flight through sleep.
  const button = row(5)
  const start = controls.described.length
  const descriptions = controls.hold('sessionDescribe')
  await advance(ATTENTION_READ_CADENCE_MS)
  expect(descriptions.count).toBe(4)
  const pending = controls.described.slice(start).indexOf(active)
  expect(pending).toBeGreaterThanOrEqual(0)
  visibility.mockReturnValue('hidden')
  fireEvent(document, new Event('visibilitychange'))
  const lists = controls.hold('sessionList')
  open.delete(closing)
  controls.setForeground(reviewing, null)
  controls.records.raiseFinishedTurn(reviewing, 'wake', 'Claude Code finished a turn')
  controls.describe(active, { activity_text: 'Checks the installer', freshness: 'current' })
  await advance(60_000)
  expect([lists.count, descriptions.count]).toEqual([0, 4])
  expect(screen.queryAllByTestId('status-pill')).toHaveLength(0)

  visibility.mockReturnValue('visible')
  fireEvent(document, new Event('visibilitychange'))
  await advance(0)
  expect(lists.count).toBe(1)
  await act(async () => lists.release())
  expect(screen.queryByTestId('list-read-at')).toBeNull()
  expect(screen.queryByRole('button', { name: /Session 4\b/ })).toBeNull()
  expect(row(6)).toHaveAttribute('data-session', reviewing)
  expect(row(6)).toHaveTextContent('Terminal')
  expect(within(row(6)).queryByTestId('status-pill')).toBeNull()
  expect(row(5)).toBe(button)
  expect(descriptions.count).toBe(4)
  expect(within(button).queryByTestId('description-activity')).toBeNull()
  await act(async () => descriptions.answer(pending))
  expect(within(button).queryByTestId('description-activity')).toBeNull()
  expect(descriptions.count, 'one free slot for one refresh').toBe(5)
  await act(async () => descriptions.answer(4))
  expect(within(button).getByTestId('status-pill')).toHaveTextContent('Working')
  expect(within(button).getByTestId('description-source')).toHaveTextContent('Generated')
  expect(within(button).getByTestId('description-activity')).toHaveTextContent(/^Checks the installer$/)
  await act(async () => descriptions.release())
  expect(controls.described.slice(start).filter((id) => id === closing)).toHaveLength(1)
  expect(screen.queryByRole('button', { name: /Old build/ })).toBeNull()
  expect(screen.queryByText('Checks the archive')).toBeNull()
  expect(screen.queryByTestId('description-freshness')).toBeNull()

  // Keep the inbox at its wake answer while the list reaches its next scheduled read.
  const inbox = controls.hold('attentionRead')
  const reads = () => controls.described.slice(start).filter((id) => id === active).length
  await advance(ATTENTION_READ_CADENCE_MS - 1)
  expect(reads()).toBe(2)
  await advance(1)
  expect(reads()).toBe(3)
  fireEvent.click(sections.getByRole('button', { name: /^Needs you/ }))
  const card = within(screen.getByTestId('needs-you-list')).getByText('Claude Code finished a turn').closest('article')
  expect(card).toHaveTextContent('Session 6')
  const working = within(screen.getByTestId('needs-you-working'))
  expect(working.getByRole('button')).toHaveAttribute('data-session', active)
  await act(async () => inbox.release())
})
