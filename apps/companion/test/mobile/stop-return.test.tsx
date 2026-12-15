import { act, cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, expect, it, vi } from 'vitest'

import { AGENT_READ_CADENCE_MS } from '../../src/app/agent'
import { useRebind } from '../../src/app/drafts'
import { AppProvider } from '../../src/app/state'
import { fakeHost, type FakeHostControls } from '../../src/host/fake'
import { useLifecycle } from '../../src/mobile/useLifecycle'
import { MobileSession } from '../../src/mobile/views/MobileSession'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const HISTORY = 'Looking into why the reconnect test is flaky.'
const stop = () => screen.queryByTestId('composer-interrupt')

function Session() {
  const lifecycle = useLifecycle(null)
  useRebind(true, lifecycle)
  return (
    <MobileSession sessionId={SESSION} surface="ios" lifecycle={lifecycle} connected={true} onBack={() => undefined} />
  )
}

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  vi.useRealTimers()
})

async function advance(ms: number) {
  await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
}

function expectNoActions(controls: FakeHostControls) {
  expect(controls.standings.opens).toHaveLength(1)
  expect(controls.standings.leaves).toHaveLength(0)
  expect(controls.standings.carried.filter(({ command }) => command.startsWith('composer'))).toEqual([])
  expect(controls.interrupts).toBe(0)
  expect(controls.submissions).toBe(0)
  expect(controls.launches).toEqual([])
  expect(controls.terminalViews.flatMap((view) => view.inputs)).toEqual([])
}

it.each(['Chat', 'the terminal tray'])('withholds Stop in %s until a read after return confirms the turn', async (place) => {
  vi.useFakeTimers()
  const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible')
  const { port, controls } = fakeHost()
  const { records } = controls
  render(<AppProvider port={port}><Session /></AppProvider>)
  await advance(0)
  expect(stop()).toBeEnabled()
  fireEvent.click(screen.getByRole('tab', { name: 'Terminal' }))
  await advance(0)
  fireEvent.click(screen.getByRole('button', { name: 'More keys and options' }))
  expect(stop()).toBeEnabled()
  if (place === 'Chat') fireEvent.click(screen.getByTestId('tray-output'))

  // The host answers at request time. Keep the old turn in flight while the agent changes.
  const snapshots = controls.hold('agentSnapshot')
  await advance(AGENT_READ_CADENCE_MS)
  expect(snapshots.count).toBe(1)
  visibility.mockReturnValue('hidden')
  fireEvent(document, new Event('visibilitychange'))
  records.restartAgent(SESSION)
  records.forget(SESSION, 1) // Drop the fixture's greeting so recovery takes one snapshot.
  records.refuseHistory('Snapshot unavailable')
  visibility.mockReturnValue('visible')
  await act(async () => { document.dispatchEvent(new Event('visibilitychange')) })
  if (place === 'Chat') {
    expect(screen.getByTestId('retained-output')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('tab', { name: 'Chat' }))
  }

  const stale: string[] = []
  const checkPending = (phase: string) => {
    if (place === 'Chat') expect(screen.getByText(HISTORY)).toBeInTheDocument()
    else expect(screen.getByTestId('tray-output')).toBeInTheDocument()
    if (stop() !== null) stale.push(phase)
    else expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled()
  }
  checkPending('before the old reply')
  await act(async () => { snapshots.answer(0) })
  expect(snapshots.count).toBe(2)
  checkPending('after the old reply')
  await act(async () => { snapshots.answer(1) })
  checkPending('after the failed read')
  if (place === 'Chat') expect(screen.getByText('This conversation could not be read')).toBeInTheDocument()

  records.refuseHistory(null)
  records.startTurn(SESSION)
  await advance(AGENT_READ_CADENCE_MS)
  expect(snapshots.count).toBe(3)
  checkPending('during the retry')
  await act(async () => { snapshots.release() })
  expect(stop()).toHaveAccessibleName('Stop')
  expect(stop()).toBeEnabled()
  if (place === 'Chat') expect(screen.queryByText('This conversation could not be read')).toBeNull()
  else expect(stop()?.closest('.ms-tray')).toBeInTheDocument()
  expectNoActions(controls)
  expect(stale, 'Stop appeared without a confirmed turn').toEqual([])
})

it('keeps the draft and the other send choices when a failed read withdraws Stop', async () => {
  vi.useFakeTimers()
  const { port, controls } = fakeHost()
  const text = 'Written early'
  controls.drafts.save({
    id: null, expectedRevision: null, sessionId: SESSION, applicationInstanceId: null,
    agentBindingRevision: null, state: 'open', text, attachments: []
  })
  render(<AppProvider port={port}><Session /></AppProvider>)
  await advance(0)
  const field = screen.getByLabelText('Message this session')
  const [draft] = controls.drafts.all()
  fireEvent.click(screen.getByRole('button', { name: 'More ways to send' }))
  expect(stop()).toBeEnabled()

  const expectDraft = () => {
    expect(field).toBeInTheDocument()
    expect(field).toHaveValue(text)
    expect(controls.drafts.all()).toMatchObject([{ id: draft.id, text }])
    expect(screen.getByTestId('composer-steer')).toBeInTheDocument()
    expect(screen.getByTestId('composer-queue')).toBeInTheDocument()
  }
  const pending = controls.hold('agentSnapshot')
  controls.records.refuseHistory('Snapshot unavailable')
  await advance(AGENT_READ_CADENCE_MS)
  expect(pending.count).toBe(1)
  expect(stop()).toBeEnabled()
  expectDraft()
  await act(async () => { pending.release() })
  const afterFailure = stop()
  expectDraft()
  controls.records.refuseHistory(null)
  await advance(AGENT_READ_CADENCE_MS)
  expect(stop()).toBeEnabled()
  expectDraft()
  expectNoActions(controls)
  expect(afterFailure, 'Stop in the sheet after a failed read').toBeNull()
})

for (const place of ['Chat', 'the send sheet', 'the terminal tray']) {
  for (const changed of [false, true]) {
    const rule = changed ? 'does not stop the next turn' : 'stops the same turn once'
    it('a Stop press in ' + place + ' across a poll ' + rule, async () => {
      vi.useFakeTimers({ toFake: ['performance', 'Date', 'setTimeout', 'clearTimeout', 'setInterval', 'clearInterval'] })
      const { port, controls } = fakeHost()
      const { records } = controls
      const binding = () => records.agentOf(SESSION).binding
      const first = binding()
      expect(first.turn_id).not.toBeNull()
      const read: (string | null)[] = []
      const interrupted: string[] = []
      const observed: typeof port = {
        ...port,
        agentSnapshot: async (params, opening) => {
          const result = await port.agentSnapshot(params, opening)
          read.push(result.binding.turn_id)
          return result
        },
        composerInterrupt: (params, opening) => {
          interrupted.push(params.turn_id)
          return port.composerInterrupt(params, opening)
        }
      }
      render(<AppProvider port={observed}><Session /></AppProvider>)
      await advance(0)
      if (place === 'the send sheet') {
        fireEvent.change(screen.getByLabelText('Message this session'), { target: { value: 'Keep this draft' } })
        await advance(0)
        fireEvent.click(screen.getByRole('button', { name: 'More ways to send' }))
      } else if (place === 'the terminal tray') {
        fireEvent.click(screen.getByRole('tab', { name: 'Terminal' }))
        await advance(0)
        fireEvent.click(screen.getByRole('button', { name: 'More keys and options' }))
      }

      // One ordinary poll spans the press. The phone never sees an idle turn.
      await advance(AGENT_READ_CADENCE_MS - 40)
      const button = screen.getByRole('button', { name: 'Stop' })
      expect(button).toBeEnabled()
      expect(button).toBe(stop())
      expect(read.at(-1)).toBe(first.turn_id)
      const count = read.length
      const finger = { pointerId: 1, isPrimary: true, pointerType: 'touch', button: 0, clientX: 0, clientY: 0 }
      fireEvent.pointerDown(button, finger)
      if (changed) {
        records.endTurn(SESSION)
        records.startTurn(SESSION)
      }
      const next = binding()
      expect(next.binding_revision).toBe(first.binding_revision)
      expect(next.turn_id).not.toBeNull()
      expect(next.turn_id !== first.turn_id).toBe(changed)
      await advance(80)
      expect(read.slice(count)).toEqual([next.turn_id])
      expect(stop()).toBeEnabled()
      expectNoActions(controls)

      // A replacement button cannot receive the old button's click.
      fireEvent.pointerUp(button, finger)
      if (button.isConnected) fireEvent.click(button, { detail: 1 })
      await advance(0)
      expect(controls.submissions).toBe(0)
      expect(controls.launches).toEqual([])
      expect(controls.terminalViews.flatMap((view) => view.inputs)).toEqual([])
      expect(interrupted, 'Interrupt targets after the poll').toEqual(changed ? [] : [first.turn_id])
      expect(controls.interrupts).toBe(changed ? 0 : 1)
      expect(binding().turn_id).toBe(changed ? next.turn_id : null)
    })
  }
}

for (const changed of [false, true]) {
  const target = changed ? 'does not steer the next turn' : 'steers the same turn once'
  it('a Steer press across a poll ' + target + ' and keeps the draft', async () => {
    vi.useFakeTimers()
    const { port, controls } = fakeHost()
    const { records } = controls
    controls.reachAsPairedDevice()
    const instance = records.sessionAgents(SESSION).instances.instances[0].application_instance_id
    const first = records.agentOf(SESSION).binding
    expect(first.turn_id).not.toBeNull()
    const revision = first.binding_revision
    const text = 'Use the other file'
    controls.drafts.save({
      id: null, expectedRevision: null, sessionId: SESSION, state: 'open', text, attachments: [],
      applicationInstanceId: instance, agentBindingRevision: revision
    })
    const steer = vi.spyOn(port, 'composerSteer')
    render(<AppProvider port={port}><Session /></AppProvider>)
    await advance(0)
    const [draft] = controls.drafts.all()
    const field = screen.getByLabelText('Message this session')
    expect(field).toHaveValue(text)
    fireEvent.click(screen.getByRole('button', { name: 'More ways to send' }))
    const button = screen.getByRole('button', { name: 'Steer' })
    expect(button).toBeEnabled()
    await advance(AGENT_READ_CADENCE_MS - 40)
    const snapshots = controls.hold('agentSnapshot')
    const finger = { pointerId: 1, isPrimary: true, pointerType: 'touch', button: 0, clientX: 0, clientY: 0 }
    fireEvent.pointerDown(button, finger)
    if (changed) {
      records.endTurn(SESSION)
      records.startTurn(SESSION)
    }
    const current = records.agentOf(SESSION).binding
    expect(current.binding_revision).toBe(revision)
    expect(current.turn_id).not.toBeNull()
    expect(current.turn_id !== first.turn_id).toBe(changed)
    await advance(80)
    expect(snapshots.count).toBe(1)
    await act(async () => { snapshots.release() })
    expect(screen.getByRole('button', { name: 'Steer' })).toBeEnabled()
    expectNoActions(controls)
    fireEvent.pointerUp(button, finger)
    if (button.isConnected) fireEvent.click(button, { detail: 1 })
    await advance(0)
    expect(field).toBeInTheDocument()
    expect(field).toHaveValue(text)
    expect(controls.drafts.all()).toMatchObject([{
      id: draft.id, text, applicationInstanceId: instance, agentBindingRevision: revision
    }])
    expect(controls.interrupts).toBe(0)
    expect(controls.submissions).toBe(0)
    expect(controls.launches).toEqual([])
    expect(controls.terminalViews).toEqual([])
    const turns = steer.mock.calls.map(([params]) => params.turn_id)
    expect(turns, 'Steer targets after the poll').toEqual(changed ? [] : [first.turn_id])
    if (changed) {
      expectNoActions(controls)
      const fresh = screen.getByRole('button', { name: 'Steer' })
      fireEvent.pointerDown(fresh, finger)
      fireEvent.pointerUp(fresh, finger)
      await advance(0)
    }
    expect(steer).toHaveBeenCalledTimes(1)
    const [params, opening] = steer.mock.calls[0]
    expect(params).toMatchObject({
      text, turn_id: current.turn_id,
      target: { binding_revision: revision, subject: { application_instance_id: instance, session_id: SESSION } }
    })
    expect(opening).toBe(controls.standings.opens[0].opening)
    expect(field).toBeInTheDocument()
    expect(field).toHaveValue(text)
    expect(controls.drafts.all()).toMatchObject([{ id: draft.id, text }])
  })
}
