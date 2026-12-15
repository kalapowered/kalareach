import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react'
import { afterEach, expect, it, vi } from 'vitest'

import { AGENT_READ_CADENCE_MS } from '../../src/app/agent'
import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'

const session = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const text = 'Check the attached file'
const move = () => screen.getByRole('button', { name: 'Move draft here' })
const field = () => screen.getByLabelText('Message this session')

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  vi.useRealTimers()
})

async function advance(ms = 0) {
  await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
}

async function openDraft() {
  vi.useFakeTimers()
  const { port, controls } = fakeHost()
  controls.reachAsPairedDevice()
  const { records, drafts, pairedUploads } = controls
  const target = () => ({
    applicationInstanceId: records.sessionAgents(session).instances.instances[0].application_instance_id,
    agentBindingRevision: records.agentOf(session).binding.binding_revision
  })
  const before = target()
  const info = await port.sessionRead({ session_id: session })
  const file = await port.attachmentUpload('draft.png', { sessionId: session, sessionEpoch: info.session.session_epoch })
  pairedUploads.keep(session, file)
  const saved = drafts.save({
    id: null, expectedRevision: null, sessionId: session, ...before, state: 'open', text, attachments: [file]
  }).draft
  const replace = () => {
    records.restartAgent(session)
    records.forget(session, 1)
    records.startTurn(session)
  }
  replace()
  const moves = vi.spyOn(port, 'deviceDraftRetarget')
  render(<AppProvider port={port}><MobileApp surface="ios" storage={null} /></AppProvider>)
  await advance()
  fireEvent.click(within(screen.getByRole('navigation', { name: 'Sections' })).getByRole('button', { name: 'Sessions' }))
  await advance()
  const enter = async (row: RegExp) => {
    fireEvent.click(screen.getByRole('button', { name: row }))
    await advance()
  }
  const back = async () => {
    fireEvent.click(screen.getByRole('button', { name: /^Back to sessions/ }))
    await advance()
  }
  await enter(/Session 1\b/)
  const intact = (words = text) => {
    expect(field()).toHaveValue(words)
    expect(screen.getByTestId('draft-attachments')).toBeInTheDocument()
    expect(drafts.all()).toMatchObject([{ id: saved.id, sessionId: session, text: words, attachments: saved.attachments }])
    expect(pairedUploads.kept(session).attachments).toHaveLength(1)
    expect(pairedUploads.ended).toEqual([])
    expect(controls.standings.carried.filter(({ command }) => command.startsWith('composer'))).toEqual([])
    expect(controls.terminalViews).toEqual([])
    expect(controls.launches).toEqual([])
    expect(controls.submissions).toBe(0)
    expect(controls.interrupts).toBe(0)
  }
  const untouched = () => {
    intact()
    expect(moves).not.toHaveBeenCalled()
    expect(drafts.all()).toMatchObject([before])
    expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled()
  }
  const moved = (words = text) => {
    intact(words)
    expect(moves).toHaveBeenCalledTimes(1)
    expect(moves.mock.calls[0][0]).toMatchObject({ id: saved.id, sessionId: session, ...target() })
    expect(drafts.all()).toMatchObject([{ ...target(), state: 'open' }])
    expect(screen.queryByTestId('composer-retarget')).toBeNull()
  }
  untouched()
  expect(move()).toBeEnabled()
  return { controls, records, replace, target, moves, moved, untouched, enter, back }
}

for (const change of ['turn', 'agent', 'conversation']) {
  it('checks a draft move across a change of ' + change, async () => {
    const { records, replace, target, moves, moved, untouched } = await openDraft()
    const button = move()
    const shown = target()
    const finger = { pointerId: 1, isPrimary: true, pointerType: 'touch', button: 0, clientX: 0, clientY: 0 }
    await advance(AGENT_READ_CADENCE_MS - 40)
    fireEvent.pointerDown(button, finger)
    if (change === 'agent') replace()
    else if (change === 'conversation') records.moveBinding(session)
    else {
      records.endTurn(session)
      records.startTurn(session)
    }
    await advance(80)
    expect(target().applicationInstanceId !== shown.applicationInstanceId).toBe(change === 'agent')
    expect(target().agentBindingRevision !== shown.agentBindingRevision).toBe(change === 'conversation')
    expect(move()).toBeEnabled()
    fireEvent.pointerUp(button, finger)
    if (button.isConnected) fireEvent.click(button, { detail: 1 })
    await advance()
    if (change !== 'turn') {
      expect(moves.mock.calls.length, 'Moved to a destination that changed during the press').toBe(0)
      untouched()
      fireEvent.click(move(), { detail: 0 })
      await advance()
    }
    moved()
  })
}

it('holds the draft move after a failed poll and keeps edits during recovery', async () => {
  const { records, moved } = await openDraft()
  records.refuseHistory('Read failed')
  await advance(AGENT_READ_CADENCE_MS)
  expect(screen.getByText('This conversation could not be read')).toBeInTheDocument()
  expect(move(), 'Move after a failed poll').toBeDisabled()
  const edited = text + ' first'
  fireEvent.change(field(), { target: { value: edited } })
  records.refuseHistory(null)
  await advance(AGENT_READ_CADENCE_MS)
  expect(field()).toHaveValue(edited)
  expect(move()).toBeEnabled()
  fireEvent.click(move(), { detail: 0 })
  await advance()
  moved(edited)
})

it('waits for a fresh destination after wake even when the old agent answers late', async () => {
  const { controls, replace, moved, untouched } = await openDraft()
  const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible')
  const snapshots = controls.hold('agentSnapshot')
  await advance(AGENT_READ_CADENCE_MS)
  expect(snapshots.count).toBe(1)
  visibility.mockReturnValue('hidden')
  fireEvent(document, new Event('visibilitychange'))
  replace()
  visibility.mockReturnValue('visible')
  fireEvent(document, new Event('visibilitychange'))
  await advance()
  expect(move(), 'Move on return before a fresh read').toBeDisabled()
  await act(async () => { snapshots.answer(0) })
  expect(snapshots.count).toBe(2)
  expect(move(), 'Move after an old reply').toBeDisabled()
  untouched()
  await act(async () => { snapshots.release() })
  expect(move()).toBeEnabled()
  fireEvent.click(move(), { detail: 0 })
  await advance()
  moved()
})

it('leaves the draft in its original session when the old reply arrives elsewhere', async () => {
  const { controls, replace, moves, untouched, enter, back } = await openDraft()
  const snapshots = controls.hold('agentSnapshot')
  await advance(AGENT_READ_CADENCE_MS)
  expect(snapshots.count).toBe(1)
  await back()
  replace()
  await enter(/Session 2\b/)
  await act(async () => { snapshots.release() })
  expect(controls.standings.opens.at(-1)?.sessionId).not.toBe(session)
  expect(screen.queryByDisplayValue(text)).toBeNull()
  expect(screen.queryByTestId('composer-retarget')).toBeNull()
  expect(moves).not.toHaveBeenCalled()
  await back()
  await enter(/Session 1\b/)
  untouched()
  expect(move()).toBeEnabled()
})
