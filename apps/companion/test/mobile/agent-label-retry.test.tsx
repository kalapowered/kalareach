import { act, cleanup, fireEvent, render, renderHook, screen, within } from '@testing-library/react'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import { AGENT_READ_CADENCE_MS } from '../../src/app/agent'
import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
import { PROCESSING_KEY, SUBMISSIONS_KEY } from '../../src/mobile/model/store'
import { SETTLE_MS } from '../../src/mobile/session/settle'
import { useAgentLabel } from '../../src/mobile/session/useAgentLabel'

const session = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const plugin = 'kalareach/claude-code'
const cadence = AGENT_READ_CADENCE_MS
const dropped = new Error('The connection ended before the host replied.')

beforeEach(() => { vi.useFakeTimers() })
afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  vi.useRealTimers()
  for (const key of ['kr.mobile.run', SUBMISSIONS_KEY, PROCESSING_KEY]) localStorage.removeItem(key)
})

async function advance(ms = 0) {
  await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
}

async function fixture() {
  const { controls, port } = fakeHost()
  controls.reachAsPhone({ rights: ['session.view'] })
  controls.offerAgents(2)
  const open = (opening: string) => port.openSession({ sessionId: session, opening, grantId: null })
  await open('first')
  const read = vi.spyOn(port, 'launchSurface')
  const target = {
    sessionId: session,
    applicationInstanceId: controls.records.sessionAgents(session).instances.instances[0].application_instance_id,
    agentBindingRevision: controls.records.agentOf(session).binding.binding_revision
  }
  const start = (wanted = true) => renderHook(
    ({ opening, active }) => useAgentLabel(port, target, opening, plugin, active),
    { initialProps: { opening: 'first', active: wanted } }
  )
  return { controls, read, start, open }
}

it('retries a rejected label once per agent cadence until a real offer arrives', async () => {
  const { read, start } = await fixture()
  read.mockRejectedValueOnce(dropped).mockRejectedValueOnce(dropped)
  const label = start()
  await advance(cadence - 1)
  expect(read).toHaveBeenCalledTimes(1)
  expect(label.result.current).toBeNull()
  await advance(1)
  expect(read).toHaveBeenCalledTimes(2)
  expect(label.result.current).toBeNull()
  await advance(cadence)
  expect(label.result.current).toBe('Claude Code')
  await advance(3 * cadence)
  expect(read).toHaveBeenCalledTimes(3)
  for (const args of read.mock.calls) expect(args).toEqual([{ session_id: session }, 'first'])
})

it('stops retrying after an answer with no matching offer', async () => {
  const { controls, read, start } = await fixture()
  controls.offerAgents(0)
  read.mockRejectedValueOnce(dropped)
  const label = start()
  await advance(cadence)
  expect(read).toHaveBeenCalledTimes(2)
  expect(label.result.current).toBeNull()
  controls.offerAgents(2)
  await advance(3 * cadence)
  expect(label.result.current).toBeNull()
  expect(read).toHaveBeenCalledTimes(2)
})

it('does not poll when the host does not serve the launch surface', async () => {
  const { controls, read, start } = await fixture()
  controls.launchScenario('not_served')
  const label = start()
  await advance(3 * cadence)
  expect(label.result.current).toBeNull()
  expect(read).toHaveBeenCalledTimes(1)
})

it('cancels a scheduled retry when the reader becomes disabled or disappears', async () => {
  const { read, start } = await fixture()
  read.mockRejectedValue(dropped)
  const label = start(false)
  await advance(cadence)
  expect(read).not.toHaveBeenCalled()
  label.rerender({ opening: 'first', active: true })
  await advance(1)
  label.rerender({ opening: 'first', active: false })
  await advance(3 * cadence)
  expect(read).toHaveBeenCalledTimes(1)
  label.rerender({ opening: 'first', active: true })
  await advance(1)
  label.unmount()
  await advance(3 * cadence)
  expect(read).toHaveBeenCalledTimes(2)
})

it('ignores a rejected read from a replaced opening and never overlaps requests', async () => {
  const { read, start, open } = await fixture()
  let release = () => {}
  const gate = new Promise<void>(resolve => { release = resolve })
  read.mockImplementationOnce(async () => { await gate; throw dropped })
  const label = start()
  await advance(3 * cadence)
  expect(read).toHaveBeenCalledTimes(1)
  await open('second')
  label.rerender({ opening: 'second', active: true })
  await advance()
  expect(label.result.current).toBe('Claude Code')
  await act(async () => { release(); await gate })
  await advance(3 * cadence)
  expect(read.mock.calls.map(args => args[1])).toEqual(['first', 'second'])
  expect(label.result.current).toBe('Claude Code')
})

it('offers Move after a single rejected label without reopening the editor', async () => {
  const { controls, port } = fakeHost()
  controls.reachAsPhone({ rights: ['session.view', 'agent.prompt', 'files.upload'] })
  controls.offerAgents(2)
  const bind = () => {
    controls.records.bindPlugin(session, plugin)
    controls.records.setTerminalCommands(session, 'none_declared')
  }
  bind()
  controls.pairedUploads.keep(session, {
    transfer_id: '8a7b6c50-22bb-4c3d-8e4f-000000000801', environment_id: '3f1a2c40-11aa-4b2c-9d3e-000000000001',
    original_file_name: 'report.pdf', byte_len: '1024', content_digest: 'a'.repeat(43), session_id: session,
    declared_media_type: 'application/pdf', presented_as_image: false, preview: null,
    published_at_ms: '1', expires_at_ms: '4102444800000', submitted: false
  })
  const press = async (button: HTMLElement) => {
    fireEvent.click(button, { detail: 0 })
    await advance()
    await advance(SETTLE_MS + 1)
  }
  const mount = async () => {
    render(<AppProvider port={port}><MobileApp surface="ios" storage={localStorage} /></AppProvider>)
    await advance()
    await press(within(screen.getByRole('navigation', { name: 'Sections' })).getByRole('button', { name: 'Sessions' }))
    await press(screen.getByRole('button', { name: /Session 1/ }))
  }
  await mount()
  controls.leaveNextSendUnconfirmed()
  const first = controls.holdMutation()
  fireEvent.change(screen.getByRole('textbox', { name: 'Message this session' }), { target: { value: 'Check the report.' } })
  await press(screen.getByRole('button', { name: 'Send' }))
  expect(first.count).toBe(1)
  cleanup()
  await mount()
  const opening = controls.standings.tokenOf(session)
  await press(screen.getByRole('button', { name: 'Review earlier prompt' }))
  const sheet = within(screen.getByRole('dialog', { name: 'Review earlier prompt' }))
  await press(sheet.getByRole('button', { name: 'Write a new message' }))
  const field = sheet.getByRole<HTMLTextAreaElement>('textbox', { name: 'New message' })
  fireEvent.change(field, { target: { value: 'Count the tables.' } })
  field.setSelectionRange(2, 9, 'backward')
  await advance()
  const send = sheet.getByRole('button', { name: 'Send new message' })
  expect(send).toBeEnabled()
  const read = vi.spyOn(port, 'launchSurface').mockRejectedValueOnce(dropped)
  controls.records.restartAgent(session)
  bind()
  await advance(cadence + 1)
  expect(read).toHaveBeenCalledTimes(1)
  expect(send).toBeDisabled()
  const move = () => sheet.queryByRole('button', { name: 'Move new message here' })
  expect(move()).toBeNull()
  await advance(cadence)
  expect(read).toHaveBeenCalledTimes(2)
  await advance(SETTLE_MS + 1)
  expect(move()).toBeEnabled()
  expect(move()).toHaveAccessibleDescription('New agent. Send to Claude Code')
  expect(send).toBeDisabled()
  expect(field).toHaveFocus()
  expect(field).toHaveValue('Count the tables.')
  expect([field.selectionStart, field.selectionEnd, field.selectionDirection]).toEqual([2, 9, 'backward'])
  expect(controls.standings.tokenOf(session)).toBe(opening)
  expect(controls.drafts.all().map(row => row.text)).toEqual(['Check the report.'])
  expect(controls.submissions).toBe(1)
  expect(controls.launches).toEqual([])
})
