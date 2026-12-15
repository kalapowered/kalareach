import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react'
import { afterEach, expect, it, vi } from 'vitest'

import { AGENT_READ_CADENCE_MS } from '../../src/app/agent'
import { AppProvider } from '../../src/app/state'
import { fakeHost, type FakeHostControls, type HeldReads } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'

const session = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const text = 'Written early'
const all = ['Send', 'Steer', 'Queue']

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  vi.useRealTimers()
})

async function advance(ms = 0) {
  await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
}

async function phone(bound = true) {
  vi.useFakeTimers({ toFake: ['Date', 'setTimeout', 'clearTimeout', 'setInterval', 'clearInterval'] })
  const { port, controls } = fakeHost()
  controls.reachAsPairedDevice()
  const instance = controls.records.sessionAgents(session).instances.instances[0].application_instance_id
  const revision = controls.records.agentOf(session).binding.binding_revision
  controls.drafts.save({
    id: null, expectedRevision: null, sessionId: session, state: 'open', text, attachments: [],
    applicationInstanceId: bound ? instance : null, agentBindingRevision: bound ? revision : null
  })
  if (!bound) expect(controls.drafts.all()).toMatchObject([{ applicationInstanceId: null, agentBindingRevision: null }])
  render(<AppProvider port={port}><MobileApp surface="ios" storage={null} /></AppProvider>)
  await advance()
  fireEvent.click(within(screen.getByRole('navigation', { name: 'Sections' })).getByRole('button', { name: 'Sessions' }))
  await advance()
  return { controls, instance, revision }
}

async function enter() {
  const row = screen.getByRole('button', { name: /Session 1\b/ })
  expect(row).toHaveAttribute('data-session', session)
  fireEvent.click(row)
  await advance()
  expect(document.querySelector('.m-session')).toHaveAttribute('data-pane', 'semantic')
}

function expectQuiet(controls: FakeHostControls, opens: number) {
  const commands = controls.standings.carried.map(({ command }) => command)
  expect(commands.filter((name) =>
    name.startsWith('composer') || name === 'approvalRespond' || name === 'questionAnswer'
  )).toEqual([])
  expect(controls.interrupts).toBe(0)
  expect(controls.submissions).toBe(0)
  expect(controls.launches).toHaveLength(0)
  expect(controls.sessionCreates).toHaveLength(0)
  expect(controls.terminalViews).toHaveLength(0)
  expect(controls.standings.opens.length).toBe(opens)
  expect(controls.standings.opens.every((o) => o.sessionId === session && o.grantId === null)).toBe(true)
  expect(controls.standings.leaves.length).toBe(opens - 1)
  expect(controls.drafts.all()).toMatchObject([{ sessionId: session, text }])
  expect(controls.drafts.calls.some((call) => call.kind === 'retarget' || call.kind === 'discard')).toBe(false)
}

// The sheet makes the field and Send inert. Read the native disabled property on both sides of it.
function showChoices() {
  expect(screen.getByLabelText('Message this session')).toHaveValue(text)
  const send = screen.getByRole('button', { name: 'Send' })
  const disabled = send.hasAttribute('disabled')
  fireEvent.click(screen.getByRole('button', { name: 'More ways to send' }))
  expect(send).toBeInTheDocument()
  expect(send.hasAttribute('disabled')).toBe(disabled)
}

function enabled(stop: boolean) {
  expect(document.querySelector('.ms-field textarea')).toHaveValue(text)
  const send = document.querySelector('.ms-send-button')
  if (!(send instanceof HTMLButtonElement)) throw new Error('Missing Send')
  const buttons = [send, screen.getByTestId('composer-steer'), screen.getByTestId('composer-queue')]
  if (stop) expect(screen.getByTestId('composer-interrupt')).toBeEnabled()
  else expect(screen.queryByTestId('composer-interrupt')).toBeNull()
  return buttons.flatMap((button, i) => {
    if (!(button instanceof HTMLButtonElement)) throw new Error('Missing ' + all[i])
    return button.disabled ? [] : [all[i]]
  })
}

// The old snapshot predates Back or wake. The next read fails and the retry succeeds.
async function recover(controls: FakeHostControls, snapshots: HeldReads) {
  const pending = enabled(false)
  await act(async () => { snapshots.answer(0) })
  expect(snapshots.count).toBe(2)
  const late = enabled(false)
  await act(async () => { snapshots.answer(1) })
  expect(screen.getByText('This conversation could not be read')).toBeInTheDocument()
  const failed = enabled(false)
  controls.records.refuseHistory(null)
  await advance(AGENT_READ_CADENCE_MS)
  expect(snapshots.count).toBe(3)
  const retry = enabled(false)
  await act(async () => { snapshots.release() })
  expect(screen.queryByText('This conversation could not be read')).toBeNull()
  return { pending, late, failed, retry }
}

// Check every phase and the recovery before reporting any premature offers.
function expectBlocked(phases: Record<string, string[]>) {
  const early = Object.entries(phases).filter(([, names]) => names.length > 0)
    .map(([phase, names]) => phase + '=' + names.join(','))
  expect(early, 'Draft controls enabled before a current snapshot at ' + early.join(' / ')).toEqual([])
}

for (const replacement of [false, true]) {
  it('checks the saved draft after Back and a delayed reply from the ' + (replacement ? 'replaced' : 'same') + ' agent', async () => {
    const { controls, instance, revision } = await phone()
    await enter()
    expect(screen.getByRole('button', { name: 'Send' })).toBeEnabled()
    const snapshots = controls.hold('agentSnapshot')
    await advance(AGENT_READ_CADENCE_MS)
    expect(snapshots.count).toBe(1)
    fireEvent.click(screen.getByRole('button', { name: /^Back to sessions/ }))
    await advance()
    expect(controls.standings.leaves).toHaveLength(1)

    if (replacement) {
      // A different instance can have the same binding revision and the same session number.
      expect(controls.records.restartAgent(session)).not.toBe(instance)
      controls.records.forget(session, 1)
      controls.records.startTurn(session)
      expect(controls.records.agentOf(session).binding.binding_revision).toBe(revision)
    }
    controls.records.refuseHistory('Snapshot unavailable')
    const opening = controls.hold('openSession')
    await enter()
    expect(opening.count).toBe(1)
    expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled()
    expect(screen.queryByRole('button', { name: 'More ways to send' })).toBeNull()
    await act(async () => { opening.release() })
    expect(snapshots.count).toBe(2)
    showChoices()
    const phases = await recover(controls, snapshots)
    expect(enabled(true)).toEqual(replacement ? [] : all)
    if (replacement) {
      expect(screen.getByTestId('composer-retarget')).toHaveTextContent('Move draft here')
      expect(screen.getByText(/The conversation changed since this was written/)).toBeInTheDocument()
    } else {
      expect(screen.queryByTestId('composer-retarget')).toBeNull()
    }
    expect(controls.drafts.all()).toMatchObject([{ applicationInstanceId: instance, agentBindingRevision: revision }])
    expectQuiet(controls, 2)
    expectBlocked(phases)
  })
}

it('invalidates the draft choices on wake even when the old poll answers after the return', async () => {
  const { controls } = await phone()
  const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible')
  await enter()
  showChoices()
  expect(enabled(true)).toEqual(all)
  const snapshots = controls.hold('agentSnapshot')
  await advance(AGENT_READ_CADENCE_MS)
  expect(snapshots.count).toBe(1)
  expect(enabled(true)).toEqual(all)
  visibility.mockReturnValue('hidden')
  fireEvent(document, new Event('visibilitychange'))
  controls.records.refuseHistory('Snapshot unavailable')
  visibility.mockReturnValue('visible')
  fireEvent(document, new Event('visibilitychange'))
  await advance()
  expect(snapshots.count).toBe(1)
  const phases = await recover(controls, snapshots)
  expect(enabled(true)).toEqual(all)
  expectQuiet(controls, 1)
  expectBlocked(phases)
})

it('keeps a draft with no prior binding through a failed first read and a retry', async () => {
  const { controls } = await phone(false)
  const snapshots = controls.hold('agentSnapshot')
  controls.records.refuseHistory('Snapshot unavailable')
  await enter()
  const waiting = () => {
    expect(screen.queryByLabelText('Message this session')).toBeNull()
    expect(screen.queryByRole('button', { name: 'Send' })).toBeNull()
    expect(screen.queryByRole('button', { name: 'More ways to send' })).toBeNull()
    expect(screen.queryByTestId('composer-interrupt')).toBeNull()
    expect(controls.drafts.all()).toMatchObject([{ text }])
  }
  expect(snapshots.count).toBe(1)
  waiting()
  await act(async () => { snapshots.answer(0) })
  expect(screen.getByText('This conversation could not be read')).toBeInTheDocument()
  waiting()
  controls.records.refuseHistory(null)
  await advance(AGENT_READ_CADENCE_MS)
  expect(snapshots.count).toBe(2)
  waiting()
  await act(async () => { snapshots.release() })
  showChoices()
  expect(enabled(true)).toEqual(all)

  // A later poll failure withdraws Stop alone. A new binding still conflicts with the saved text.
  controls.records.refuseHistory('Snapshot unavailable')
  await advance(AGENT_READ_CADENCE_MS)
  expect(screen.getByText('This conversation could not be read')).toBeInTheDocument()
  expect(enabled(false)).toEqual(all)
  controls.records.refuseHistory(null)
  controls.records.moveBinding(session)
  await advance(AGENT_READ_CADENCE_MS)
  expect(screen.queryByText('This conversation could not be read')).toBeNull()
  expect(document.querySelector('.ms-field textarea')).toHaveValue(text)
  expect(document.querySelector('.ms-send-button')).toBeDisabled()
  expect(screen.getByTestId('composer-queue')).toBeDisabled()
  expect(screen.queryByTestId('composer-steer')).toBeNull()
  expect(screen.queryByTestId('composer-interrupt')).toBeNull()
  expect(screen.getByTestId('composer-retarget')).toBeInTheDocument()
  expectQuiet(controls, 1)
})
