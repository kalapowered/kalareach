import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react'
import { afterEach, expect, it, vi } from 'vitest'

import listed from '../../../../fixtures/agent-terminal-commands/listed.json'
import { AGENT_READ_CADENCE_MS } from '../../src/app/agent'
import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { SETTLE_MS } from '../../src/mobile/session/settle'
import { useLifecycle } from '../../src/mobile/useLifecycle'
import { MobileSession } from '../../src/mobile/views/MobileSession'

const CODEX = { plugin: 'kalareach/codex', label: 'Codex CLI', command: listed.commands[0] }
const CLAUDE = { plugin: 'kalareach/claude-code', label: 'Claude Code', command: listed.commands[1] }
type Agent = typeof CODEX

function Chat({ session }: { readonly session: string }) {
  const lifecycle = useLifecycle(null)
  return (
    <MobileSession
      sessionId={session}
      grantId={null}
      surface="ios"
      lifecycle={lifecycle}
      connected={true}
      onBack={() => undefined}
    />
  )
}

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  vi.useRealTimers()
})

async function openChat(initial?: Agent) {
  vi.useFakeTimers()
  const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible')
  const { port, controls } = fakeHost()
  const { records } = controls
  const session = controls.addShellSession()
  controls.offerAgents(2)

  // Give the two instances distinct lists at the same binding revision, with no chat history.
  const switchTo = (agent: Agent) => {
    controls.setForeground(session, agent.label)
    records.restartAgent(session)
    records.forget(session, 1)
    records.bindPlugin(session, agent.plugin)
    records.setTerminalCommands(session, {
      raw: { ...listed, binding: records.agentOf(session).binding, commands: [agent.command] }
    })
  }
  const exit = () => {
    controls.setForeground(session, null)
    // The worker counts the exit and removes the instance from the live list.
    const live = records.sessionAgents(session)
    vi.spyOn(records, 'sessionAgents').mockReturnValue({
      ...live,
      instances: { sequence: String(BigInt(live.instances.sequence) + 1n), instances: [] }
    })
  }
  if (initial) switchTo(initial)
  render(<AppProvider port={port}><Chat session={session} /></AppProvider>)
  await act(async () => { await vi.advanceTimersByTimeAsync(0) })

  // The new answer must reach Chat on return, before any poll can run.
  const away = async (change: () => void) => {
    visibility.mockReturnValue('hidden')
    fireEvent(document, new Event('visibilitychange'))
    change()
    visibility.mockReturnValue('visible')
    await act(async () => { document.dispatchEvent(new Event('visibilitychange')) })
  }
  return { controls, away, switchTo, exit }
}

function expectCommands(agent: Agent, heading = `${agent.label} commands`) {
  const list = screen.getByTestId('palette-commands')
  expect(list).toHaveAccessibleName(heading)
  const entries = within(list).getAllByRole('button')
  expect(entries.map((entry) => entry.textContent)).toEqual([`/${agent.command.name}${agent.command.summary}`])
  expect(entries[0]).toHaveAccessibleDescription('Shows Terminal')
  expect(screen.getByText('No messages to show.')).toBeInTheDocument()
  expect(screen.queryByRole('group', { name: 'Terminal shortcuts' })).toBeNull()
  return entries[0]
}

function expectShortcuts() {
  const group = screen.getByRole('group', { name: 'Terminal shortcuts' })
  expect(within(group).getAllByRole('button').map((button) => button.textContent)).toEqual([
    'Try Claude Code', 'Try Codex CLI'
  ])
  expect(screen.queryByTestId('palette-commands')).toBeNull()
  expect(screen.queryByTestId('palette-commands-heading')).toBeNull()
  expect(screen.queryByText('No messages to show.')).toBeNull()
}

it('restores the unchanged list when the host returns the same command document', async () => {
  const { controls, away } = await openChat(CODEX)
  expectCommands(CODEX)
  const commands = controls.hold('agentTerminalCommands')
  await away(() => undefined)
  expect(commands.count).toBe(1)
  expect(screen.queryByTestId('palette-commands')).toBeNull()
  await act(async () => { commands.release() })
  expectCommands(CODEX)
})

it('keeps Codex commands hidden when its last snapshot arrives after the return to Claude', async () => {
  const { controls, away, switchTo } = await openChat(CODEX)
  expectCommands(CODEX)

  // The poll already has the Codex commands. Only the final snapshot is still in flight.
  const snapshot = controls.hold('agentSnapshot')
  await act(async () => { await vi.advanceTimersByTimeAsync(AGENT_READ_CADENCE_MS) })
  expect(snapshot.count).toBe(1)
  const commands = controls.hold('agentTerminalCommands')
  await away(() => switchTo(CLAUDE))
  expect(screen.queryByTestId('palette-commands')).toBeNull()

  await act(async () => { snapshot.release() })
  expect(commands.count).toBe(1)
  expect(screen.queryByTestId('palette-commands'), 'Codex list after the late snapshot').toBeNull()
  expect(screen.queryByTestId('palette-commands-heading')).toBeNull()
  await act(async () => { commands.release() })
  expectCommands(CLAUDE)
  expect(controls.standings.opens).toHaveLength(1)
})

it('withdraws Codex while Claude commands are delayed and restores the empty shell on return', async () => {
  const { controls, away, switchTo, exit } = await openChat()
  expectShortcuts()
  await away(() => switchTo(CODEX))
  expectCommands(CODEX)

  const commands = controls.hold('agentTerminalCommands')
  await away(() => switchTo(CLAUDE))
  expect(commands.count).toBe(1)
  expect(screen.queryByTestId('palette-commands'), 'Codex list while Claude is pending').toBeNull()
  expect(screen.queryByTestId('palette-commands-heading')).toBeNull()
  await act(async () => { commands.release() })
  expectCommands(CLAUDE)

  const agents = controls.hold('sessionAgents')
  const shortcuts = controls.hold('launchSurface')
  await away(exit)
  expect(agents.count).toBe(1)
  expect(shortcuts.count).toBe(0)
  expect(screen.queryByTestId('palette')).toBeNull()

  await act(async () => { agents.release() })
  expect(shortcuts.count).toBe(1)
  expect(screen.queryByTestId('palette')).toBeNull()
  expect(screen.queryByText('No messages to show.')).toBeNull()
  expect(screen.queryByText('No terminal shortcuts for this session.')).toBeNull()
  await act(async () => { shortcuts.release() })
  expectShortcuts()
  expect(screen.getByRole('button', { name: 'Try Codex CLI' })).toBeEnabled()
  expect(controls.standings.opens).toHaveLength(1)
  expect(controls.terminalViews).toEqual([])
  expect(controls.launches).toEqual([])
  expect(controls.submissions).toBe(0)
})

it('does not reuse a previous Claude label when the new offer is absent', async () => {
  const { controls, away, switchTo } = await openChat(CLAUDE)
  expectCommands(CLAUDE)
  const codex = controls.hold('launchSurface')
  await away(() => switchTo(CODEX))
  expect(codex.count).toBe(1)
  expectCommands(CODEX, 'Commands')

  const claude = controls.hold('launchSurface')
  await away(() => {
    controls.offerAgents(0)
    switchTo(CLAUDE)
  })
  expect(claude.count).toBe(1)
  expect(screen.getByTestId('palette-commands-heading').textContent, 'previous Claude label before the new reply')
    .toBe('Commands')
  await act(async () => { claude.release() })
  expectCommands(CLAUDE, 'Commands')
  await act(async () => { codex.release() })
  expectCommands(CLAUDE, 'Commands')
})

it('keeps the empty shell after a late Claude label', async () => {
  const { controls, away, switchTo, exit } = await openChat(CODEX)
  expectCommands(CODEX)
  const claude = controls.hold('launchSurface')
  await away(() => switchTo(CLAUDE))
  expect(claude.count).toBe(1)
  expectCommands(CLAUDE, 'Commands')
  const shell = controls.hold('launchSurface')
  await away(() => {
    controls.offerAgents(0)
    exit()
  })
  expect(shell.count).toBe(1)
  await act(async () => { shell.release() })
  expect(screen.getByText('No terminal shortcuts for this session.')).toBeInTheDocument()
  await act(async () => { claude.release() })
  expect(screen.getByText('No terminal shortcuts for this session.')).toBeInTheDocument()
  expect(screen.queryByTestId('palette-commands')).toBeNull()
  expect(screen.queryByTestId('palette-commands-heading')).toBeNull()
  expect(screen.queryByText('No messages to show.')).toBeNull()
})

it('shows Terminal without typing when a person selects a command after the switch', async () => {
  const { controls, away, switchTo } = await openChat(CODEX)
  expectCommands(CODEX)
  await away(() => switchTo(CLAUDE))
  expectCommands(CLAUDE)
  await act(async () => { await vi.advanceTimersByTimeAsync(SETTLE_MS + 1) })
  fireEvent.click(expectCommands(CLAUDE))
  await act(async () => { await vi.advanceTimersByTimeAsync(100) })
  expect(screen.getByRole('tab', { name: 'Terminal' })).toHaveAttribute('aria-selected', 'true')
  expect(controls.terminalViews).toHaveLength(1)
  expect(controls.terminalViews.flatMap((view) => view.inputs)).toEqual([])
  expect(controls.submissions).toBe(0)
  expect(controls.launches).toEqual([])
})

it('withholds commands when Chat reopens from Output before the old snapshot arrives', async () => {
  const { controls, away, switchTo } = await openChat(CODEX)
  expectCommands(CODEX)
  fireEvent.click(screen.getByRole('tab', { name: 'Terminal' }))
  await act(async () => { await vi.advanceTimersByTimeAsync(100) })
  fireEvent.click(screen.getByRole('button', { name: 'More keys and options' }))
  fireEvent.click(screen.getByTestId('tray-output'))
  expect(screen.getByTestId('retained-output')).toBeInTheDocument()
  expect(screen.queryByTestId('mobile-conversation')).toBeNull()

  const snapshot = controls.hold('agentSnapshot')
  await act(async () => { await vi.advanceTimersByTimeAsync(AGENT_READ_CADENCE_MS) })
  expect(snapshot.count).toBe(1)
  const commands = controls.hold('agentTerminalCommands')
  await away(() => switchTo(CLAUDE))
  expect(screen.getByTestId('retained-output')).toBeInTheDocument()
  fireEvent.click(screen.getByRole('tab', { name: 'Chat' }))
  expect(screen.getByTestId('mobile-conversation')).toBeInTheDocument()
  expect(commands.count).toBe(0)
  expect(screen.queryByTestId('palette-commands'), 'Codex list on return from Output').toBeNull()
  expect(screen.queryByTestId('palette-commands-heading')).toBeNull()

  await act(async () => { snapshot.release() })
  expect(commands.count).toBe(1)
  expect(screen.queryByTestId('palette-commands')).toBeNull()
  expect(screen.queryByTestId('palette-commands-heading')).toBeNull()
  await act(async () => { commands.release() })
  const entry = expectCommands(CLAUDE)
  await act(async () => { await vi.advanceTimersByTimeAsync(SETTLE_MS + 1) })
  fireEvent.click(entry)
  await act(async () => { await vi.advanceTimersByTimeAsync(100) })
  expect(screen.getByRole('tab', { name: 'Terminal' })).toHaveAttribute('aria-selected', 'true')
  expect(controls.standings.opens).toHaveLength(1)
  expect(controls.terminalViews).toHaveLength(2)
  expect(controls.terminalViews.flatMap((view) => view.inputs)).toEqual([])
  expect(controls.submissions).toBe(0)
  expect(controls.launches).toEqual([])
})

it('cancels a held /help press when a new agent offers the same command', async () => {
  const { controls, switchTo } = await openChat(CODEX)
  const finger = { pointerId: 1, pointerType: 'touch', button: 0, isPrimary: true, clientX: 0, clientY: 0 }
  const advance = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms) })

  await advance(SETTLE_MS + 1)
  const previous = expectCommands(CODEX)
  fireEvent.pointerDown(previous, finger)
  expect(previous).toHaveAttribute('data-pressed')

  const next = { ...CLAUDE, command: CODEX.command }
  switchTo(next)
  await advance(AGENT_READ_CADENCE_MS)
  const current = expectCommands(next)
  fireEvent.pointerUp(current, finger)
  fireEvent.click(current, { detail: 1 })
  expect(screen.getByRole('tab', { name: 'Chat' }), 'The old press must leave Chat open').toHaveAttribute('aria-selected', 'true')
  expect(controls.terminalViews).toHaveLength(0)

  // A regular poll for the same agent must leave a fresh press intact.
  await advance(SETTLE_MS + 1)
  fireEvent.pointerDown(current, finger)
  expect(current).toHaveAttribute('data-pressed')
  await advance(AGENT_READ_CADENCE_MS)
  fireEvent.pointerUp(expectCommands(next), finger)
  await advance(100)
  expect(screen.getByRole('tab', { name: 'Terminal' })).toHaveAttribute('aria-selected', 'true')
  expect(controls.terminalViews).toHaveLength(1)
  expect(controls.terminalViews[0].inputs).toEqual([])
  expect(controls.submissions).toBe(0)
  expect(controls.launches).toEqual([])
})

for (const next of ['shell', 'listed', 'none_declared', 'build_not_qualified'] as const) {
  it(`waits for a fresh answer before describing an unqualified version on return to ${next}`, async () => {
    const { controls, away, exit } = await openChat(CODEX)
    const session = controls.standings.opens[0].sessionId
    const { records } = controls
    expectCommands(CODEX)
    const binding = records.agentOf(session).binding
    await away(() => records.setTerminalCommands(session, 'build_not_qualified'))
    const unlisted = () => {
      expect(screen.getByTestId('palette-reason')).toHaveTextContent('This version has no command list, so use Terminal.')
      expect(screen.getByTestId('palette-terminal')).toHaveAccessibleName('Terminal')
      expect(screen.queryByTestId('palette-commands')).toBeNull()
    }
    unlisted()
    const held = controls.hold(next === 'shell' ? 'sessionAgents' : 'agentSnapshot')
    await away(() => {
      if (next === 'shell') return exit()
      records.setTerminalCommands(session, next === 'listed'
        ? { raw: { ...listed, binding, commands: [CODEX.command] } }
        : next)
      records.refuseHistory('Snapshot unavailable')
    })
    const stale: string[] = []
    const check = (phase: string) => {
      if (screen.queryByTestId('palette-reason')) stale.push(phase + ' reason')
      if (screen.queryByTestId('palette-terminal')) stale.push(phase + ' Terminal')
      expect(screen.queryByTestId('palette-commands')).toBeNull()
      expect(screen.queryByRole('group', { name: 'Terminal shortcuts' })).toBeNull()
    }
    expect(held.count).toBe(1)
    check('pending')
    if (next !== 'shell') {
      await act(async () => { held.answer(0) })
      expect(screen.getByText('This conversation could not be read')).toBeInTheDocument()
      check('failed')
      records.refuseHistory(null)
      await act(async () => { await vi.advanceTimersByTimeAsync(AGENT_READ_CADENCE_MS) })
      expect(held.count).toBe(2)
      check('retry')
    }
    await act(async () => { held.release() })
    expect(screen.queryByText('This conversation could not be read')).toBeNull()
    if (next === 'shell') expectShortcuts()
    if (next === 'listed') expectCommands(CODEX)
    if (next === 'none_declared') expect(screen.queryByTestId('palette')).toBeNull()
    if (next === 'build_not_qualified') unlisted()
    expect(controls.standings.opens).toHaveLength(1)
    expect(controls.terminalViews).toHaveLength(0)
    expect(controls.launches).toEqual([])
    expect(controls.submissions).toBe(0)
    expect(stale, 'the old version and its Terminal action must wait for confirmation').toEqual([])
  })
}

it('withdraws the version warning after a failed poll until the current list arrives', async () => {
  const { controls, away } = await openChat(CLAUDE)
  const { records } = controls
  const session = controls.standings.opens[0].sessionId
  expectCommands(CLAUDE)
  await away(() => records.setTerminalCommands(session, 'build_not_qualified'))
  expect(screen.getByTestId('palette')).toHaveAttribute('data-state', 'unlisted')
  const binding = records.agentOf(session).binding
  const held = controls.hold('agentSnapshot')
  records.setTerminalCommands(session, { raw: { ...listed, binding, commands: [CLAUDE.command] } })
  records.refuseHistory('Snapshot unavailable')
  const poll = () => act(async () => { await vi.advanceTimersByTimeAsync(AGENT_READ_CADENCE_MS) })
  await poll()
  expect(held.count).toBe(1)
  await act(async () => { held.answer(0) })
  expect(screen.getByText('This conversation could not be read')).toBeInTheDocument()
  const afterFailure = screen.queryByTestId('palette')?.dataset.state ?? null
  records.refuseHistory(null)
  await poll()
  expect(held.count).toBe(2)
  const beforeRetry = screen.queryByTestId('palette')?.dataset.state ?? null
  await act(async () => { held.release() })
  expectCommands(CLAUDE)
  expect(screen.queryByTestId('palette-reason')).toBeNull()
  expect(screen.queryByTestId('palette-terminal')).toBeNull()
  expect(controls.terminalViews).toHaveLength(0)
  expect(controls.launches).toEqual([])
  expect(controls.submissions).toBe(0)
  expect([afterFailure, beforeRetry]).toEqual([null, null])
})
