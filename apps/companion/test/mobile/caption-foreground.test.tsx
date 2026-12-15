import { Profiler, useEffect } from 'react'
import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react'
import { afterEach, expect, it, vi } from 'vitest'

import listed from '../../../../fixtures/agent-terminal-commands/listed.json'
import { AGENT_READ_CADENCE_MS } from '../../src/app/agent'
import { AppProvider, useApp } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { ATTENTION_READ_CADENCE_MS } from '../../src/model/attention'
import { MobileApp } from '../../src/mobile/MobileApp'
import { useSessionStatus } from '../../src/mobile/model/session-status'
import { whereNow, type Where } from '../../src/mobile/model/where'
import { useLifecycle } from '../../src/mobile/useLifecycle'
import { MobileSession } from '../../src/mobile/views/MobileSession'

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  vi.useRealTimers()
})

async function advance(ms = 0) {
  await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
}

type Answers = ReturnType<typeof useApp>['sessionAnswers']
type Foreground = ReturnType<typeof useSessionStatus>['application']
type Ready = (answers: Answers, application: Foreground) => void

function Chat({ id, where, ready }: { id: string; where: Where; ready: Ready }) {
  const lifecycle = useLifecycle(null)
  const { sessionAnswers } = useApp()
  const { application, instanceAtRequest } = useSessionStatus(id, true, null, where.listedAt)
  useEffect(() => ready(sessionAnswers, application), [ready, sessionAnswers, application])
  return (
    <MobileSession sessionId={id} surface="ios" lifecycle={lifecycle} connected={true}
      where={whereNow(where, application)} instanceAtRequest={instanceAtRequest} onBack={() => undefined} />
  )
}

const caption = () => screen.getByTestId('mobile-conversation').querySelector(':scope > .m-caption')?.textContent
const heading = () => screen.getByTestId('palette-commands-heading').textContent

function phone() {
  vi.useFakeTimers({ toFake: ['Date', 'setTimeout', 'clearTimeout', 'setInterval', 'clearInterval'] })
  return fakeHost()
}

function workingSession(controls: ReturnType<typeof fakeHost>['controls']) {
  controls.offerAgents(2)
  const id = controls.addWorkingSession()
  const { records } = controls
  const bind = (plugin: string, command: (typeof listed.commands)[number]) => {
    records.restartAgent(id)
    records.bindPlugin(id, plugin)
    const { binding } = records.agentOf(id)
    records.setTerminalCommands(id, { raw: { ...listed, binding, commands: [command] } })
  }
  bind('kalareach/claude-code', listed.commands[1])
  return { id, bind }
}

async function visit() {
  const { port, controls } = phone()
  controls.reachAsPairedDevice()
  const { id, bind } = workingSession(controls)
  const where = { title: 'Work', application: 'Claude Code', listedAt: Date.now(), computer: 'Studio', folder: 'project-1' }
  // A paired screen reads the epoch to reconcile files even while its opening is pending.
  // Keep this read out of the status cadence.
  const opening = controls.hold('openSession')
  const files = controls.hold('sessionRead')
  const kept = vi.spyOn(port, 'draftCreate')
  let answers: Answers | undefined
  let foreground: Foreground
  const frames: string[] = []
  render(
    <AppProvider port={port}>
      <Profiler id="Chat" onRender={() => {
        const code = document.querySelector('[data-testid="palette-commands"] code')
        if (code) frames.push(`${code.textContent} ${caption()}`)
      }}>
        <Chat id={id} where={where} ready={(value, application) => {
          answers = value
          foreground = application
        }} />
      </Profiler>
    </AppProvider>
  )
  await advance()
  expect(opening.count).toBe(1)
  expect(files.count).toBe(1)
  expect(kept).not.toHaveBeenCalled()
  await act(async () => { files.release() })
  await advance()
  expect(kept).toHaveBeenCalledTimes(1)
  expect(kept.mock.calls[0][1]).toEqual({ sessionId: id, sessionEpoch: '1' })
  const reads = controls.hold('sessionRead')
  expect(reads.count).toBe(0)
  await act(async () => { opening.release() })
  await advance()
  expect(reads.count).toBe(1)
  expect(kept).toHaveBeenCalledTimes(1)
  expect(heading()).toBe('Claude Code commands')
  expect(caption()).toBe('Claude Code · Studio · project-1')
  return {
    id, controls, reads, frames, bind,
    foreground: () => foreground,
    draftRead: () => answers?.begin(id),
    current: async () => (await port.sessionRead({ session_id: id })).session
  }
}

it('starts the next ordinary foreground read one cadence after the previous reply', async () => {
  const { reads } = await visit()
  await advance(AGENT_READ_CADENCE_MS)
  expect(reads.count).toBe(1)
  await act(async () => { reads.answer(0) })
  await advance(ATTENTION_READ_CADENCE_MS - 1)
  expect(reads.count).toBe(1)
  await advance(1)
  expect(reads.count).toBe(2)
  await act(async () => { reads.release() })
})

it('keeps the initial list application and ordinary foreground changes for the same agent', async () => {
  const { controls, id, reads } = await visit()
  await act(async () => { reads.release() })
  await advance(AGENT_READ_CADENCE_MS)
  expect(caption()).toBe('Claude Code · Studio · project-1')
  controls.setForeground(id, 'node')
  await advance(ATTENTION_READ_CADENCE_MS - AGENT_READ_CADENCE_MS)
  expect(heading()).toBe('Claude Code commands')
  expect(caption()).toBe('node · Studio · project-1')
})

it('keeps an earlier foreground out of every commit after each confirmed switch', async () => {
  const { id, controls, reads, frames, bind } = await visit()
  await act(async () => { reads.answer(0) })
  await advance(ATTENTION_READ_CADENCE_MS)
  expect(reads.count).toBe(2)
  controls.setForeground(id, 'Codex')
  bind('kalareach/codex', listed.commands[0])
  await advance(AGENT_READ_CADENCE_MS)
  expect(heading()).toBe('Codex CLI commands')
  await act(async () => { reads.answer(1) })
  expect(caption(), 'late foreground after the switch').toBe('Studio · project-1')
  await advance(ATTENTION_READ_CADENCE_MS - 1)
  expect(reads.count).toBe(2)
  await advance(1)
  expect(reads.count).toBe(3)
  await act(async () => { reads.answer(2) })
  expect(caption()).toBe('Codex · Studio · project-1')
  expect(frames).toContain('/help Studio · project-1')
  expect(frames).not.toContain('/help Claude Code · Studio · project-1')

  frames.length = 0
  controls.setForeground(id, 'node')
  bind('kalareach/claude-code', listed.commands[1])
  await advance(AGENT_READ_CADENCE_MS)
  expect(heading()).toBe('Claude Code commands')
  expect(caption()).toBe('Studio · project-1')
  await advance(ATTENTION_READ_CADENCE_MS - AGENT_READ_CADENCE_MS)
  expect(reads.count).toBe(4)
  await act(async () => { reads.release() })
  expect(caption()).toBe('node · Studio · project-1')
  expect(frames).toContain('/compact Studio · project-1')
  expect(frames).not.toContain('/compact Codex · Studio · project-1')
})

it('distinguishes foreground requests in the same millisecond on either side of confirmation', async () => {
  const { id, controls, reads, bind, draftRead, current } = await visit()
  await act(async () => { reads.release() })
  const snapshot = controls.hold('agentSnapshot')
  bind('kalareach/codex', listed.commands[0])
  await advance(AGENT_READ_CADENCE_MS)
  expect(snapshot.count).toBe(1)
  expect(caption()).toBe('Claude Code · Studio · project-1')
  const at = Date.now()
  const old = draftRead()
  expect(old).toBeDefined()
  const before = await current()
  controls.setForeground(id, 'Codex')
  await act(async () => { snapshot.release() })
  expect(heading()).toBe('Codex CLI commands')
  act(() => old?.(before))
  expect(caption(), 'previous draft read in the same millisecond').toBe('Studio · project-1')
  const fresh = draftRead()
  expect(fresh).toBeDefined()
  const after = await current()
  expect(Date.now()).toBe(at)
  act(() => fresh?.(after))
  expect(caption()).toBe('Codex · Studio · project-1')
})

it('rejects a read from the first time A was current when B ends and A returns', async () => {
  const { id, controls, reads, frames, foreground } = await visit()
  const { records } = controls
  const original = records.sessionAgents(id)
  const a = original.instances.instances[0]
  await act(async () => { reads.answer(0) })
  expect(foreground()).toBe('Claude Code')
  await advance(ATTENTION_READ_CADENCE_MS)
  expect(reads.count).toBe(2)

  // The fixture stores one agent per session. Supply a second live instance for one poll
  // without restarting A. The second set of records allocates IDs from the same starting point.
  const second = fakeHost().controls.records
  second.restartAgent(id)
  const b = second.restartAgent(id)
  second.bindPlugin(id, 'kalareach/codex')
  second.forget(id, 1)
  const { binding } = second.agentOf(id)
  second.setTerminalCommands(id, { raw: { ...listed, binding, commands: [listed.commands[0]] } })
  const newer = second.sessionAgents(id).instances.instances[0]
  expect(b).not.toBe(a.application_instance_id)
  expect(binding.binding_revision).toBe(records.agentOf(id).binding.binding_revision)
  expect(Number(newer.started_at)).toBeGreaterThan(Number(a.started_at))
  vi.spyOn(records, 'sessionAgents')
    .mockReturnValueOnce({ ...original, instances: { sequence: '2', instances: [a, newer] } })
    .mockReturnValue({ ...original, instances: { sequence: '3', instances: [a] } })
  vi.spyOn(records, 'capabilities').mockImplementationOnce((params) => second.capabilities(params))
  vi.spyOn(records, 'terminalCommands').mockImplementationOnce((params) => second.terminalCommands(params))
  vi.spyOn(records, 'snapshot').mockImplementationOnce((params) => second.snapshot(params))
  controls.setForeground(id, 'Codex')
  await advance(AGENT_READ_CADENCE_MS)
  expect(heading()).toBe('Codex CLI commands')
  frames.length = 0
  controls.setForeground(id, 'node')
  await advance(AGENT_READ_CADENCE_MS)
  expect(heading()).toBe('Claude Code commands')
  await act(async () => { reads.answer(1) })
  expect(caption(), 'first A reply after A returns').toBe('Studio · project-1')
  // Chat also guards its list fallback. Check what the bar receives independently.
  const firstReply = foreground()
  expect(frames).not.toContain('/compact Claude Code · Studio · project-1')
  await advance(ATTENTION_READ_CADENCE_MS)
  expect(reads.count).toBe(3)
  await act(async () => { reads.release() })
  expect(caption()).toBe('node · Studio · project-1')
  expect(foreground()).toBe('node')
  expect(firstReply, 'bar name from the first A after A returns').toBeNull()
})

it('retires the list name on a switch before the first read and honours loss of access', async () => {
  const { id, controls, reads, bind, draftRead } = await visit()
  controls.setForeground(id, 'Codex')
  bind('kalareach/codex', listed.commands[0])
  await advance(AGENT_READ_CADENCE_MS)
  expect(heading()).toBe('Codex CLI commands')
  expect(caption(), 'list name after the switch').toBe('Studio · project-1')
  await act(async () => { reads.answer(0) })
  expect(caption()).toBe('Studio · project-1')
  await advance(ATTENTION_READ_CADENCE_MS)
  expect(reads.count).toBe(2)
  act(() => controls.standings.say(id, { state: 'ended', reason: 'revoked' }))
  await act(async () => { reads.release() })
  expect(screen.getByTestId('standing-banner')).toBeInTheDocument()
  expect(caption()).toBe('Studio · project-1')
  expect(draftRead()).toBeUndefined()
  expect(controls.terminalViews).toHaveLength(0)
  expect(controls.submissions).toBe(0)
})

it('withholds the program in Close until a read under the replacement answers', async () => {
  const { port, controls } = phone()
  controls.reachAsPhone({ rights: ['session.view', 'session.close'] })
  const { id, bind } = workingSession(controls)
  const close = vi.spyOn(port, 'sessionClose')
  render(<AppProvider port={port}><MobileApp surface="ios" storage={null} /></AppProvider>)
  await advance()
  fireEvent.click(within(screen.getByRole('navigation', { name: 'Sections' })).getByRole('button', { name: 'Sessions' }))
  await advance()
  const row = document.querySelector('.pl-row[data-session="' + id + '"]')
  if (!row) throw new Error('Missing working session')
  fireEvent.click(row)
  await advance()
  expect(heading()).toBe('Claude Code commands')
  fireEvent.click(screen.getByTestId('session-actions'))
  await advance()
  fireEvent.click(screen.getByTestId('close-session-action'))
  await advance()
  const words = screen.getByTestId('close-session-words')
  const named = 'Its terminal on Studio ends. Claude Code stops, and its work ends.'
  const generic = 'Its terminal on Studio ends. A program that runs in it stops.'
  expect(words.textContent).toBe(named)
  expect(caption()).toBe('Claude Code · project-1')

  // Keep the same busy foreground even though a different agent supplies the commands.
  const reads = controls.hold('sessionRead')
  await advance(ATTENTION_READ_CADENCE_MS)
  expect(reads.count).toBe(1)
  const snapshot = controls.hold('agentSnapshot')
  bind('kalareach/codex', listed.commands[0])
  await advance(AGENT_READ_CADENCE_MS)
  expect(snapshot.count).toBe(1)
  expect(words.textContent).toBe(named)
  await act(async () => { snapshot.release() })
  expect(heading()).toBe('Codex CLI commands')
  const switchedCaption = caption()
  const switched = words.textContent
  await act(async () => { reads.answer(0) })
  const late = words.textContent
  await advance(ATTENTION_READ_CADENCE_MS)
  expect(reads.count).toBe(2)
  expect(document.querySelector('.m-sessionbar-state')).toHaveTextContent('Working')
  const held = words.textContent
  await act(async () => { reads.release() })
  expect(heading()).toBe('Codex CLI commands')
  expect(caption()).toBe('Claude Code · project-1')
  expect(screen.getByTestId('close-session-words')).toBe(words)
  expect(words.textContent).toBe(named)
  fireEvent.click(screen.getByRole('button', { name: 'Cancel' }))
  await advance()
  expect(close).not.toHaveBeenCalled()
  expect(controls.standings.leaves).toHaveLength(0)
  expect(controls.submissions).toBe(0)
  expect(controls.launches).toHaveLength(0)
  expect.soft(switchedCaption, 'Chat after confirmation').toBe('project-1')
  expect(switched, 'Close after confirmation and before a current reply').toBe(generic)
  expect(late, 'Close after the previous reply arrives').toBe(generic)
  expect(held, 'Close while the new reply is pending').toBe(generic)
})
