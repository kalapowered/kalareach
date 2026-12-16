import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react'
import { afterEach, expect, it, vi } from 'vitest'
import listed from '../../../../fixtures/agent-terminal-commands/listed.json'
import { AGENT_READ_CADENCE_MS } from '../../src/app/agent'
import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { useLifecycle } from '../../src/mobile/useLifecycle'
import { MobileSession } from '../../src/mobile/views/MobileSession'

const cadence = AGENT_READ_CADENCE_MS
const plugin = 'kalareach/codex'
const named = 'Codex CLI commands'
const generic = 'Commands'
type Surface = 'ios' | 'android'

function Session({ session, surface }: { session: string; surface: Surface }) {
  const lifecycle = useLifecycle(null)
  return <MobileSession sessionId={session} surface={surface} grantId={null} connected={true}
    lifecycle={lifecycle} onBack={() => undefined} />
}

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  vi.useRealTimers()
})

async function advance(ms = 0) {
  await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
}

function commands(index: number) {
  const list = screen.getByTestId('palette-commands')
  const button = within(list).getByRole('button')
  const command = listed.commands[index]
  expect(button.textContent).toBe('/' + command.name + command.summary)
  expect(button).toHaveAccessibleDescription('Shows Terminal')
  const heading = screen.getByTestId('palette-commands-heading').textContent
  expect(list).toHaveAccessibleName(heading ?? '')
  return { list, button, heading }
}

async function open(surface: Surface, reject: boolean, delayed: boolean) {
  vi.useFakeTimers()
  const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible')
  const { port, controls } = fakeHost()
  const { records } = controls
  const session = controls.addShellSession()
  controls.offerAgents(2)
  const install = (index: number) => {
    controls.setForeground(session, 'Codex CLI')
    const instance = records.restartAgent(session)
    records.forget(session, 1)
    records.bindPlugin(session, plugin)
    const binding = records.agentOf(session).binding
    records.setTerminalCommands(session, { raw: { ...listed, binding, commands: [listed.commands[index]] } })
    return { instance, revision: binding.binding_revision }
  }
  const initial = install(0)
  const original = port.launchSurface.bind(port)
  const answers: string[][] = []
  const reads = vi.spyOn(port, 'launchSurface').mockImplementation(async (...args) => {
    const result = await original(...args)
    if (result.state !== 'served') throw new Error('Expected the scripted offers')
    answers.push(result.surface.offers.filter(row => row.plugin_id === plugin).map(row => row.label))
    return result
  })
  if (reject) reads.mockRejectedValueOnce(new Error('Label read interrupted'))
  const old = delayed ? controls.hold('launchSurface') : null
  render(<AppProvider port={port}><Session session={session} surface={surface} /></AppProvider>)
  await advance()
  const token = controls.standings.tokenOf(session)
  expect(token).toBeTruthy()
  expect(reads).toHaveBeenCalledTimes(1)
  expect(commands(0).heading).toBe(generic)
  const unchanged = () => {
    expect(controls.standings.tokenOf(session)).toBe(token)
    expect(controls.standings.opens).toHaveLength(1)
    expect(controls.standings.leaves).toHaveLength(0)
    for (const call of reads.mock.calls) expect(call).toEqual([{ session_id: session }, token])
    expect(controls.launches).toEqual([])
    expect(controls.terminalViews).toEqual([])
    expect(controls.submissions).toBe(0)
    expect(screen.queryByRole('dialog')).toBeNull()
  }
  const replace = async (returning: boolean) => {
    if (returning) {
      visibility.mockReturnValue('hidden')
      fireEvent(document, new Event('visibilitychange'))
    }
    controls.offerAgents(0)
    const next = install(1)
    expect(next.instance).not.toBe(initial.instance)
    expect(next.revision).toBe(initial.revision)
    if (returning) {
      visibility.mockReturnValue('visible')
      await act(async () => { document.dispatchEvent(new Event('visibilitychange')) })
      await advance()
    } else await advance(cadence)
  }
  // Ask the same fixture separately. A missing label lookup must not stand in for an empty answer.
  const currentOffers = async () => {
    const result = await original({ session_id: session }, token)
    if (result.state !== 'served') throw new Error('Missing current launch surface')
    return result.surface.offers.map(offer => offer.plugin_id)
  }
  return { controls, reads, answers, old, replace, unchanged, currentOffers }
}

for (const surface of ['ios', 'android'] as const) {
  for (const empty of [false, true]) {
    it(surface + ' keeps the focused palette command after a rejected read and ' + (empty ? 'an empty answer' : 'a named answer'), async () => {
      const p = await open(surface, true, false)
      const first = commands(0)
      act(() => { first.button.focus() })
      expect(first.button).toHaveFocus()
      if (empty) p.controls.offerAgents(0)
      await advance(cadence - 1)
      expect(p.reads).toHaveBeenCalledTimes(1)
      expect(commands(0).heading).toBe(generic)
      await advance(1)
      const next = commands(0)
      expect(p.reads.mock.calls.length, 'the palette must retry at the next cadence').toBe(2)
      expect(p.answers).toEqual([empty ? [] : ['Codex CLI']])
      expect(next.heading).toBe(empty ? generic : named)
      expect(next.list).toBe(first.list)
      expect(next.button).toBe(first.button)
      expect(next.button).toHaveFocus()
      p.controls.offerAgents(empty ? 2 : 0)
      await advance(3 * cadence)
      expect(p.reads).toHaveBeenCalledTimes(2)
      expect(commands(0).heading).toBe(next.heading)
      expect(first.button).toHaveFocus()
      p.unchanged()
    })
  }

  for (const retry of [false, true]) {
    for (const returning of [false, true]) {
      it(surface + ' excludes a late ' + (retry ? 'retry' : 'first answer') +
        ' from a replacement palette on ' + (returning ? 'foreground return' : 'an ordinary poll'), async () => {
        const p = await open(surface, retry, true)
        const old = p.old
        if (!old) throw new Error('Missing label hold')
        const before = commands(0)
        if (retry) {
          expect(old.count).toBe(0)
          await advance(cadence)
        }
        expect(old.count, 'the palette must start the held label read').toBe(1)
        expect(p.answers).toEqual([])
        const fresh = p.controls.hold('launchSurface')
        await p.replace(returning)
        const replacement = commands(1)
        expect(replacement.button).not.toBe(before.button)
        expect(replacement.heading).toBe(generic)
        await act(async () => { fresh.release() })
        await advance()
        expect(commands(1).heading).toBe(generic)
        const current = await p.currentOffers()
        expect(current).toEqual([])
        await act(async () => { old.release() })
        await advance()
        const final = commands(1)
        p.unchanged()
        expect(final.button).toBe(replacement.button)
        expect(final.heading, 'an old label must not name the replacement command list').toBe(generic)
        expect(fresh.count).toBe(1)
        expect(p.answers).toEqual([[], ['Codex CLI']])
        await advance(2 * cadence)
        expect(commands(1).heading).toBe(generic)
        expect(p.reads).toHaveBeenCalledTimes(retry ? 3 : 2)
        p.unchanged()
      })
    }
  }
}
