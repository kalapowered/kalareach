import { act, cleanup, render, screen, within } from '@testing-library/react'
import { afterEach, expect, it, vi } from 'vitest'

import listed from '../../../../fixtures/agent-terminal-commands/listed.json'
import { AGENT_READ_CADENCE_MS } from '../../src/app/agent'
import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import type { HostPort } from '../../src/host/port'
import { useLifecycle } from '../../src/mobile/useLifecycle'
import { MobileSession } from '../../src/mobile/views/MobileSession'

const codex = { plugin: 'kalareach/codex', label: 'Codex CLI', command: listed.commands[0] }
const claude = { plugin: 'kalareach/claude-code', label: 'Claude Code', command: listed.commands[1] }
type Agent = typeof codex

function Chat({ session }: { readonly session: string }) {
  const lifecycle = useLifecycle(null)
  return <MobileSession sessionId={session} surface="ios" lifecycle={lifecycle} connected={true} onBack={() => undefined} />
}

afterEach(() => {
  cleanup()
  vi.useRealTimers()
})

async function advance(ms: number) {
  await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
}

function commands(agent: Agent) {
  const list = screen.getByRole('list', { name: `${agent.label} commands` })
  const buttons = within(list).getAllByRole('button')
  expect(buttons.map((button) => button.textContent)).toEqual([`/${agent.command.name}${agent.command.summary}`])
  expect(buttons[0]).toHaveAccessibleDescription('Shows Terminal')
  expect(screen.queryByRole('group', { name: 'Terminal shortcuts' })).toBeNull()
}

function shortcuts(...agents: Agent[]) {
  expect(screen.queryByTestId('palette-commands')).toBeNull()
  expect(screen.queryByTestId('palette-commands-heading')).toBeNull()
  const group = screen.getByRole('group', { name: 'Terminal shortcuts' })
  const buttons = within(group).getAllByRole('button')
  expect(buttons).toHaveLength(agents.length)
  agents.forEach(({ label, plugin }, i) => {
    expect(buttons[i]).toHaveAccessibleName(`Try ${label}`)
    expect(buttons[i]).toHaveAccessibleDescription('Run in Terminal')
    expect(buttons[i]).toHaveAttribute('data-offer', plugin)
    expect(buttons[i]).toBeEnabled()
  })
}

it('keeps the earlier Codex history when Claude starts a new conversation', async () => {
  vi.useFakeTimers()
  const { port, controls } = fakeHost()
  const session = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
  const { records } = controls
  render(<AppProvider port={port}><Chat session={session} /></AppProvider>)
  await advance(0)
  const stream = screen.getByTestId('mobile-conversation')
  const earlier = within(stream).getByText(/^Codex started a conversation in /)
  const detail = earlier.textContent

  const instance = records.restartAgent(session)
  records.bindPlugin(session, claude.plugin)
  records.setTerminalCommands(session, {
    raw: { ...listed, binding: records.agentOf(session).binding, commands: [claude.command] }
  })
  await advance(AGENT_READ_CADENCE_MS)
  commands(claude)
  expect(stream).toContainElement(earlier)
  expect(earlier.textContent).toBe(detail)
  expect(stream.querySelector(`[data-id="${instance}:1"][data-kind="thread.started"]`)).toHaveTextContent(/^Conversation started$/)
})

it('replaces Codex and Claude commands with current shell shortcuts without leaving Chat', async () => {
  vi.useFakeTimers()
  const { port, controls } = fakeHost()
  controls.reachAsPhone({ rights: ['session.view', 'terminal.input'] })
  controls.offerAgents(2)
  const session = controls.addShellSession()
  const { records } = controls
  let ended: string | null = null
  // The session listing and the worker's live instance are separate reads.
  const host: HostPort = {
    ...port,
    async sessionAgents(id, opening) {
      const found = await port.sessionAgents(id, opening)
      const instances = found.instances.instances.map((row) =>
        row.application_instance_id === ended ? { ...row, ended_at: row.started_at } : row)
      return { ...found, instances: { ...found.instances, instances } }
    }
  }

  function running(agent: Agent, reply: string) {
    controls.setForeground(session, agent.label)
    const instance = records.restartAgent(session)
    records.forget(session, 1)
    records.appendEntry(session, 'message', reply)
    records.bindPlugin(session, agent.plugin)
    records.setTerminalCommands(session, {
      raw: { ...listed, binding: records.agentOf(session).binding, commands: [agent.command] }
    })
    return instance
  }

  const first = running(codex, 'First reply.')
  render(<AppProvider port={host}><Chat session={session} /></AppProvider>)
  await advance(0)
  const stream = screen.getByTestId('mobile-conversation')
  commands(codex)

  ended = first
  controls.setForeground(session, null)
  await advance(AGENT_READ_CADENCE_MS)
  shortcuts(claude, codex)
  expect(stream).toHaveTextContent('First reply.')

  const second = running(claude, 'Second reply.')
  await advance(AGENT_READ_CADENCE_MS)
  commands(claude)

  // The second prompt offers only Claude. Wait for its own list before showing any shortcuts.
  const offers = controls.hold('launchSurface')
  ended = second
  controls.setForeground(session, null)
  controls.offerAgents(1)
  await advance(AGENT_READ_CADENCE_MS)
  expect(offers.count).toBe(1)
  expect(screen.queryByTestId('palette')).toBeNull()
  await act(async () => { offers.release() })
  shortcuts(claude)

  expect(screen.getByTestId('mobile-conversation')).toBe(stream)
  expect(stream).toHaveTextContent('First reply.')
  expect(stream).toHaveTextContent('Second reply.')
  expect(screen.getByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
  expect(controls.standings.opens.map((request) => request.sessionId)).toEqual([session])
  expect(controls.standings.leaves).toHaveLength(0)
  expect(controls.terminalViews).toHaveLength(0)
  expect(controls.shortcutPresses).toHaveLength(0)
  expect(controls.launches).toHaveLength(0)
  expect(controls.setupCalls).toHaveLength(0)
  expect(controls.reviewed).toHaveLength(0)
  expect(controls.submissions).toBe(0)
  expect(controls.interrupts).toBe(0)
  const calls = controls.standings.carried.map(({ command }) => command)
  expect(calls.filter((name) => /^(composer|approvalRespond|pluginActionInvoke|sessionClose)/.test(name))).toEqual([])
})
