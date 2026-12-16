import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react'
import { afterEach, expect, it, vi } from 'vitest'

import { AGENT_READ_CADENCE_MS } from '../../src/app/agent'
import { LAUNCH_SURFACE_CADENCE_MS } from '../../src/app/launch-surface'
import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { SETTLE_MS } from '../../src/mobile/session/settle'
import { useLifecycle } from '../../src/mobile/useLifecycle'
import { MobileSession } from '../../src/mobile/views/MobileSession'

function Session({ id }: { readonly id: string }) {
  const lifecycle = useLifecycle(null)
  return <MobileSession sessionId={id} surface="android" lifecycle={lifecycle} connected={true} onBack={() => undefined} />
}

afterEach(() => {
  cleanup()
  document.documentElement.removeAttribute('data-native-ime')
  vi.restoreAllMocks()
  vi.useRealTimers()
})

async function advance(ms = 0) {
  await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
}

async function keyboard(up: boolean) {
  document.documentElement.toggleAttribute('data-native-ime', up)
  await advance()
  expect(document.querySelector('.m-session')?.hasAttribute('data-keyboard')).toBe(up)
}

it('keeps a typed Chat draft with its original agent across an IME interruption and a returning shortcut', async () => {
  vi.useFakeTimers()
  const { port, controls } = fakeHost()
  const { records, drafts } = controls
  controls.reachAsPairedDevice()
  const id = controls.addShellSession()
  controls.offerAgents(2)
  controls.setForeground(id, 'Claude Code')
  const original = records.restartAgent(id)
  records.bindPlugin(id, 'kalareach/claude-code')
  records.forget(id, 1)
  records.setTerminalCommands(id, 'listed')
  const revision = records.agentOf(id).binding.binding_revision
  render(<AppProvider port={port}><Session id={id} /></AppProvider>)
  await advance()

  const tab = (name: string) => screen.getByRole('tab', { name })
  const field = () => screen.getByLabelText('Message this session')
  const send = () => screen.getByRole('button', { name: 'Send' })
  const shortcuts = () => screen.getByRole('group', { name: 'Terminal shortcuts' })
  const prefix = 'Check the route to '
  const text = prefix + '東京'
  expect(tab('Chat')).toHaveAttribute('aria-selected', 'true')
  expect(screen.getByTestId('palette-commands-heading')).toHaveTextContent('Claude Code commands')
  expect(drafts.all()).toEqual([])
  const area = field()
  act(() => { area.focus() })
  await keyboard(true)
  expect(area).toHaveFocus()
  fireEvent.input(area, { target: { value: prefix } })
  await advance()
  expect(drafts.all()).toMatchObject([{
    sessionId: id, applicationInstanceId: original, agentBindingRevision: revision, text: prefix
  }])
  const [saved] = drafts.all()
  const intact = () => expect(drafts.all()).toMatchObject([{
    id: saved.id, sessionId: id, applicationInstanceId: original, agentBindingRevision: revision, text
  }])
  fireEvent.compositionStart(area, { data: '' })
  fireEvent.compositionUpdate(area, { data: 'とうきょう' })
  fireEvent.input(area, { target: { value: prefix + 'とうきょう' }, isComposing: true })
  expect(area).toHaveValue(prefix + 'とうきょう')

  // The IME commits the conversion as the tab takes focus. The keyboard closes after the switch.
  const terminal = tab('Terminal')
  fireEvent.pointerDown(terminal)
  fireEvent.compositionEnd(area, { data: '東京' })
  fireEvent.input(area, { target: { value: text } })
  act(() => { terminal.focus() })
  fireEvent.pointerUp(terminal)
  fireEvent.click(terminal)
  await advance(100)
  expect(tab('Terminal')).toHaveAttribute('aria-selected', 'true')
  await keyboard(false)
  expect(field()).toHaveValue(text)
  intact()
  fireEvent.click(tab('Chat'))
  await advance()
  expect(tab('Chat')).toHaveAttribute('aria-selected', 'true')
  expect(field()).toHaveValue(text)
  expect(send()).toBeEnabled()
  intact()

  // The agent exits while the keyboard is up. The shell has no message field.
  act(() => { field().focus() })
  await keyboard(true)
  const live = records.sessionAgents(id)
  const shell = vi.spyOn(records, 'sessionAgents').mockReturnValue({
    ...live, instances: { sequence: String(BigInt(live.instances.sequence) + 1n), instances: [] }
  })
  controls.setForeground(id, null)
  await advance(AGENT_READ_CADENCE_MS)
  expect(screen.queryByLabelText('Message this session')).toBeNull()
  expect(within(shortcuts()).getByRole('button', { name: 'Try Codex CLI' })).toBeEnabled()
  intact()
  controls.offerAgents(0)
  await advance(LAUNCH_SURFACE_CADENCE_MS)
  expect(screen.queryByRole('group', { name: 'Terminal shortcuts' })).toBeNull()
  expect(screen.getByText('No terminal shortcuts for this session.')).toBeInTheDocument()
  await keyboard(false)
  intact()

  controls.offerAgents(2)
  await advance(LAUNCH_SURFACE_CADENCE_MS)
  await advance(SETTLE_MS + 1)
  expect(controls.launches).toEqual([])
  const codex = within(shortcuts()).getByRole('button', { name: 'Try Codex CLI' })
  expect(codex).toBeEnabled()
  fireEvent.click(codex)
  expect(tab('Terminal')).toHaveAttribute('aria-selected', 'true')
  // The scripted terminal grants control first and verifies the prompt on a later read.
  for (let step = 0; step < 30 && controls.launches.length === 0; step++) await advance(200)
  expect(controls.launches).toMatchObject([{ sessionId: id, command: { arguments: ['codex'] } }])
  intact()

  shell.mockRestore()
  controls.setForeground(id, 'Codex CLI')
  const next = records.restartAgent(id)
  expect(next).not.toBe(original)
  records.bindPlugin(id, 'kalareach/codex')
  expect(records.agentOf(id).binding.binding_revision).toBe(revision)
  const pending = controls.hold('agentSnapshot')
  await advance(AGENT_READ_CADENCE_MS)
  expect(pending.count).toBe(1)
  fireEvent.click(tab('Chat'))
  await advance()
  expect(tab('Chat')).toHaveAttribute('aria-selected', 'true')
  expect(screen.queryByLabelText('Message this session')).toBeNull()
  intact()
  await act(async () => { pending.release() })
  await advance(LAUNCH_SURFACE_CADENCE_MS)
  expect(screen.getByTestId('palette-commands-heading')).toHaveTextContent('Codex CLI commands')
  expect(field()).toHaveValue(text)
  expect(send()).toBeDisabled()
  expect(screen.getByRole('button', { name: 'Move draft here' })).toBeEnabled()
  intact()
  expect(drafts.calls.filter((call) => call.kind !== 'save')).toEqual([])
  expect(controls.standings.opens).toMatchObject([{ sessionId: id }])
  expect(controls.standings.leaves).toEqual([])
  expect(controls.standings.carried.filter((call) => call.command.startsWith('composer'))).toEqual([])
  expect(controls.submissions).toBe(0)
  expect(controls.interrupts).toBe(0)
  expect(controls.shortcutPresses).toHaveLength(1)
  expect(controls.launches).toHaveLength(1)
  const inputs = controls.terminalViews.flatMap((view) => view.inputs.map((input) => input.kind))
  expect(inputs.filter((kind) => kind !== 'release')).toEqual(['take'])
})
