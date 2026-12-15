import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react'
import { afterEach, expect, it, vi } from 'vitest'

import { AGENT_READ_CADENCE_MS } from '../../src/app/agent'
import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { failureCode, type HostPort } from '../../src/host/port'
import { MobileApp } from '../../src/mobile/MobileApp'

const session = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const list = () => screen.getByTestId('palette-commands')

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  vi.useRealTimers()
})

async function settle() {
  await act(async () => { await vi.advanceTimersByTimeAsync(0) })
}

async function enter() {
  const row = screen.getByRole('button', { name: /Session 1\b/ })
  expect(row).toHaveAttribute('data-session', session)
  fireEvent.click(row)
  await settle()
}

async function back() {
  fireEvent.click(screen.getByRole('button', { name: /^Back to sessions/ }))
  await settle()
  expect(screen.queryByTestId('palette-commands')).toBeNull()
}

async function phone() {
  vi.useFakeTimers({ toFake: ['Date', 'setTimeout', 'clearTimeout', 'setInterval', 'clearInterval'] })
  const { port, controls } = fakeHost()
  controls.reachAsPairedDevice()
  controls.records.bindPlugin(session, 'kalareach/claude-code')
  controls.records.setTerminalCommands(session, 'listed')
  const reads: string[] = []
  // Observe the actual port response without changing it or recording the opening token.
  const host: HostPort = {
    ...port,
    launchSurface(params, opening) {
      const phase = opening && controls.standings.tokenOf(session) === opening ? 'open' : 'early'
      const answer = port.launchSurface(params, opening)
      void answer.then(
        (value) => {
          const names = value.state === 'served' ? value.surface.offers.map((offer) => offer.label).join(',') : value.state
          reads.push(phase + '/' + names)
        },
        (error: unknown) => { reads.push(phase + '/' + (failureCode(error) ?? 'unknown')) }
      )
      return answer
    }
  }
  render(<AppProvider port={host}><MobileApp surface="ios" storage={null} /></AppProvider>)
  await settle()
  fireEvent.click(within(screen.getByRole('navigation', { name: 'Sections' })).getByRole('button', { name: 'Sessions' }))
  await settle()
  await enter()
  expect(list()).toHaveAccessibleName('Claude Code commands')
  expect(reads).toHaveLength(1)
  expect(reads[0]).toMatch(/^open\/Claude Code/)
  await back()
  const noActions = () => {
    expect(controls.terminalViews).toHaveLength(0)
    expect(controls.launches).toHaveLength(0)
    expect(controls.submissions).toBe(0)
  }
  return { controls, reads, noActions }
}

it('reads the name only after the reopened session confirms its current binding', async () => {
  const { controls, reads, noActions } = await phone()
  const registered = controls.holdRegistrations()
  const commands = controls.hold('agentTerminalCommands')
  await enter()
  expect(controls.standings.opens).toHaveLength(1)
  const pending = reads.slice(1)
  await act(async () => registered())
  expect(controls.standings.opens).toHaveLength(2)
  expect(commands.count).toBe(1)
  const beforeBinding = reads.slice(1)
  const labels = controls.hold('launchSurface')
  await act(async () => commands.release())
  expect(list()).toHaveAccessibleName('Commands')
  await act(async () => labels.release())
  const heading = screen.getByTestId('palette-commands-heading').textContent
  console.log('LABEL-ORDER', JSON.stringify({ pending, beforeBinding, reads, heading }))
  noActions()
  expect(list(), 'reopened list with the same named offer').toHaveAccessibleName('Claude Code commands')
  expect(pending).toEqual([])
  expect(beforeBinding).toEqual([])
  expect(labels.count).toBe(1)
  expect(reads).toEqual([reads[0], reads[0]])
})

it('keeps a late name out of the next visit when the same plugin has no offer', async () => {
  const { controls, reads, noActions } = await phone()
  const delayed = controls.hold('launchSurface')
  await enter()
  expect(delayed.count).toBe(1)
  expect(list()).toHaveAccessibleName('Commands')
  await back()
  controls.offerAgents(0)
  const current = controls.hold('launchSurface')
  await enter()
  expect(current.count).toBe(1)
  await act(async () => current.release())
  expect(reads[1]).toBe('open/')
  expect(list()).toHaveAccessibleName('Commands')
  await act(async () => delayed.release())
  expect(reads[2]).toBe(reads[0])
  expect(list()).toHaveAccessibleName('Commands')
  noActions()
})

it('uses only the replacement plugin even when the old offer is still listed', async () => {
  const { controls, noActions } = await phone()
  controls.records.restartAgent(session)
  controls.records.bindPlugin(session, 'kalareach/codex')
  controls.offerAgents(1)
  await enter()
  expect(list()).toHaveAccessibleName('Commands')
  await back()
  controls.offerAgents(2)
  await enter()
  expect(list()).toHaveAccessibleName('Codex CLI commands')
  noActions()
})

it.each(['served', 'absent'] as const)('withholds cached commands after a failed reopen with conversation service %s', async (service) => {
  const { controls, reads, noActions } = await phone()
  controls.records.setConversation(session, service)
  controls.records.refuseHistory('Snapshot unavailable')
  const snapshots = controls.hold('agentSnapshot')
  const labels = controls.hold('launchSurface')
  const exposed: string[] = []
  const check = (phase: string) => {
    if (screen.queryByTestId('palette-commands') !== null) exposed.push(phase + ' list')
    if (screen.queryByTestId('palette-commands-heading') !== null) exposed.push(phase + ' heading')
    expect(screen.queryByTestId('palette-terminal')).toBeNull()
    expect(labels.count).toBe(0)
  }

  await enter()
  expect(controls.standings.opens).toHaveLength(2)
  expect(snapshots.count).toBe(1)
  check('pending')
  await act(async () => { snapshots.answer(0) })
  expect(screen.getByText('This conversation could not be read')).toBeInTheDocument()
  expect(screen.getByText('Looking into why the reconnect test is flaky.')).toBeInTheDocument()
  check('failed')

  controls.records.refuseHistory(null)
  await act(async () => { await vi.advanceTimersByTimeAsync(AGENT_READ_CADENCE_MS) })
  expect(snapshots.count).toBe(2)
  check('retry')
  await act(async () => { snapshots.answer(1) })
  expect(screen.queryByText('This conversation could not be read')).toBeNull()
  expect(list()).toHaveAccessibleName('Commands')
  expect(labels.count).toBe(1)
  await act(async () => { labels.release() })
  expect(list()).toHaveAccessibleName('Claude Code commands')

  // An ordinary poll leaves this visit's confirmed list and name in place.
  await act(async () => { await vi.advanceTimersByTimeAsync(AGENT_READ_CADENCE_MS) })
  expect(snapshots.count).toBe(3)
  expect(list()).toHaveAccessibleName('Claude Code commands')
  await act(async () => { snapshots.release() })
  expect(list()).toHaveAccessibleName('Claude Code commands')
  expect(reads).toEqual([reads[0], reads[0]])
  noActions()
  expect(exposed, 'Unconfirmed list or heading on reopen').toEqual([])
})
