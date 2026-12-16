/**
 * The conversation of a session that an agent holds lists the agent's own terminal commands at its foot,
 * where the agent's package declares them for the installed version (KR-REQ-12.25).
 *
 * An entry shows the session's terminal and writes nothing to it, and takes no control: the scripted host
 * records every input that a terminal view takes, and these cases hold that it records none. A version
 * that the package is not qualified for gets one line and the act that shows the terminal; a package that
 * declares none, and a document outside the shape, draw nothing.
 */

import { afterEach, describe, expect, it } from 'vitest'
import { act, cleanup, render, renderHook, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import type { ReactNode } from 'react'

import listed from '../../../../fixtures/agent-terminal-commands/listed.json'
import { AppProvider } from '../../src/app/state'
import { fakeHost, type FakeHostControls } from '../../src/host/fake'
import type { TerminalCommandsAnswer } from '../../src/host/fake-state'
import type { SessionStanding } from '../../src/host/port'
import { SETTLE_MS } from '../../src/mobile/session/settle'
import { MobileSession } from '../../src/mobile/views/MobileSession'
import { UNLISTED_WORDS } from '../../src/mobile/session/palette-rules'
import { useAgentLabel } from '../../src/mobile/session/useAgentLabel'
import { useLifecycle } from '../../src/mobile/useLifecycle'

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const SHARE = '5d0e2a40-77aa-4b2c-9d3e-000000000901'
const HISTORY = 'Looking into why the reconnect test is flaky.'

/** The standing of a share that holds the view and the input and not the live screen. */
const SHARE_WITHOUT_LIVE_SCREEN: SessionStanding = {
  state: 'open',
  via: 'share',
  grant_id: SHARE,
  actions: ['session.view', 'terminal.input'],
  includes_live_screen: false,
  history_from_ms: null,
  ends_at_ms: null
}

afterEach(() => {
  cleanup()
})

function OnSession({ grantId = null }: { readonly grantId?: string | null }): ReactNode {
  const lifecycle = useLifecycle(null)
  return (
    <MobileSession
      sessionId={SESSION_MAIN}
      grantId={grantId}
      surface="ios"
      lifecycle={lifecycle}
      connected={true}
      onBack={() => undefined}
    />
  )
}

const paneShown = () => document.querySelector('[data-pane]')?.getAttribute('data-pane') ?? null

/** Every input that a terminal view of the scripted host took: a take, a key, text, a paste or a wheel turn. */
const inputsTaken = (controls: FakeHostControls) => controls.terminalViews.flatMap((view) => [...view.inputs])

/** Opens the session whose agent is Claude Code, with the host's answer to the read of its terminal commands. */
function openWith(answer: TerminalCommandsAnswer, grantId: string | null = null, absent = false) {
  const host = fakeHost()
  if (absent) host.controls.records.setConversation(SESSION_MAIN, 'absent')
  host.controls.records.setTerminalCommands(SESSION_MAIN, answer)
  host.controls.records.bindPlugin(SESSION_MAIN, 'kalareach/claude-code')
  if (grantId !== null) host.controls.standings.answerOpens(SESSION_MAIN, SHARE_WITHOUT_LIVE_SCREEN)
  render(
    <AppProvider port={host.port}>
      <OnSession grantId={grantId} />
    </AppProvider>
  )
  return host
}

/** Waits out the time after a list comes in which a press begins nothing. */
const afterSettle = () => new Promise<void>((done) => setTimeout(done, SETTLE_MS + 100))

describe("a bound agent's terminal commands in the conversation", () => {
  it('lists the commands under the agents name, keeps the history, and shows the terminal from an entry without writing to it', async () => {
    const person = userEvent.setup()
    const { controls } = openWith('listed')
    const list = await screen.findByTestId('palette-commands', {}, { timeout: 8000 })
    expect(await screen.findByText('Claude Code commands')).toBeInTheDocument()
    expect(within(list).getAllByRole('button').map((each) => each.textContent)).toEqual([
      '/helpShows the shortcuts the agent takes.',
      '/compactShortens the conversation so far.'
    ])
    // The history stands, and the list is no message of it.
    expect(screen.getByText(HISTORY)).toBeInTheDocument()
    expect(screen.getByTestId('palette')).toHaveAttribute('data-state', 'commands')

    await afterSettle()
    await person.click(within(list).getByRole('button', { name: /\/compact/ }))

    await waitFor(() => {
      expect(paneShown()).toBe('terminal')
    })
    expect(inputsTaken(controls), 'what the terminal took').toEqual([])
  })

  it('withdraws the list when the host changes qualification at the same revision', async () => {
    const { controls } = openWith('listed')
    expect(await screen.findByTestId('palette-commands', {}, { timeout: 8000 })).toBeInTheDocument()
    controls.records.setTerminalCommands(SESSION_MAIN, 'build_not_qualified')
    expect(await screen.findByText(UNLISTED_WORDS, {}, { timeout: 8000 })).toBeInTheDocument()
    expect(screen.queryByTestId('palette-commands')).toBeNull()
    expect(inputsTaken(controls)).toEqual([])
  }, 20000)

  it('says the entry shows the terminal, to assistive technology', async () => {
    openWith('listed')
    const list = await screen.findByTestId('palette-commands', {}, { timeout: 8000 })
    expect(screen.getByText('Shows Terminal')).toBeVisible()
    for (const entry of within(list).getAllByRole('button')) {
      expect(entry).toHaveAccessibleDescription('Shows Terminal')
    }
  })

  it('says commands alone where the page has no name for the agent', async () => {
    const host = fakeHost()
    host.controls.records.setTerminalCommands(SESSION_MAIN, 'listed')
    // The scripted agent is not one that the launch surface offers a start for.
    render(
      <AppProvider port={host.port}>
        <OnSession />
      </AppProvider>
    )
    expect(await screen.findByTestId('palette-commands-heading', {}, { timeout: 8000 })).toHaveTextContent(/^Commands$/)
  })

  it('says the one line for a version that is not listed, with the act that shows the terminal and nothing written to it', async () => {
    const person = userEvent.setup()
    const { controls } = openWith('build_not_qualified')
    expect(await screen.findByText(UNLISTED_WORDS, {}, { timeout: 8000 })).toBeInTheDocument()
    expect(screen.queryByTestId('palette-commands')).toBeNull()
    expect(screen.getByText(HISTORY)).toBeInTheDocument()

    await person.click(screen.getByTestId('palette-terminal'))

    await waitFor(() => {
      expect(paneShown()).toBe('terminal')
    })
    expect(inputsTaken(controls), 'what the terminal took').toEqual([])
  })

  it.each<readonly [string, TerminalCommandsAnswer]>([
    ['a list from another revision', { raw: { ...listed, binding: { ...listed.binding, binding_revision: '3' } } }],
    ['a package that declares none', 'none_declared'],
    ['a worker of an earlier release', 'older-worker'],
    ['a host that does not allow the read', 'refused'],
    ['a state that the page does not know', { raw: { binding: { ...listed.binding, binding_revision: '4' }, state: 'qualified', commands: [] } }],
    [
      'a name with the marker',
      { raw: { binding: { ...listed.binding, binding_revision: '4' }, state: 'listed', commands: [{ name: '/compact', summary: 'Shorten' }] } }
    ],
    [
      'a name with white space',
      { raw: { binding: { ...listed.binding, binding_revision: '4' }, state: 'listed', commands: [{ name: 'com pact', summary: 'Shorten' }] } }
    ]
  ])('draws nothing for %s', async (_what, answer) => {
    openWith(answer)
    expect(await screen.findByText(HISTORY, {}, { timeout: 8000 })).toBeInTheDocument()
    // Past the read of the agent, which answers before the history is drawn: nothing of the commands stands.
    await afterSettle()
    expect(screen.queryByTestId('palette')).toBeNull()
    expect(screen.queryByTestId('palette-commands')).toBeNull()
  })

  it('lists the commands with no act where the share does not hold the live screen', async () => {
    openWith('listed', SHARE)
    const list = await screen.findByTestId('palette-commands', {}, { timeout: 8000 })
    expect(within(list).getAllByRole('listitem').map((each) => each.textContent)).toEqual([
      '/helpShows the shortcuts the agent takes.',
      '/compactShortens the conversation so far.'
    ])
    expect(within(list).queryAllByRole('button')).toEqual([])
    expect(screen.queryByText('Shows Terminal')).toBeNull()
    expect(screen.queryByTestId('palette-terminal')).toBeNull()
  })

  it('says the one line with no act for a version that is not listed where the share does not hold the live screen', async () => {
    openWith('build_not_qualified', SHARE)
    expect(await screen.findByText(UNLISTED_WORDS, {}, { timeout: 8000 })).toBeInTheDocument()
    expect(screen.queryByTestId('palette-terminal')).toBeNull()
  })
})

describe('commands without conversation service', () => {
  for (const answer of ['listed', 'build_not_qualified', 'none_declared'] as const) {
    it(`keeps the current declaration and only shows Terminal for ${answer}`, async () => {
      const person = userEvent.setup()
      const { controls } = openWith(answer, null, true)
      if (answer === 'build_not_qualified') {
        expect(await screen.findByText(UNLISTED_WORDS)).toBeInTheDocument()
      }
      if (answer === 'none_declared') {
        expect(await screen.findByText('This agent shows in Terminal.')).toBeInTheDocument()
      }
      const action = answer === 'listed'
        ? within(await screen.findByTestId('palette-commands', {}, { timeout: 8000 })).getByRole('button', { name: /\/help/ })
        : await screen.findByTestId('palette-terminal', {}, { timeout: 8000 })
      await afterSettle()
      await person.click(action)
      await waitFor(() => {
        expect(paneShown()).toBe('terminal')
      })
      expect(inputsTaken(controls)).toEqual([])
      expect(controls.launches).toEqual([])
      expect(controls.submissions).toBe(0)
    }, 15_000)
  }
})

it('reads the shared agent label on the session opening without pairing access', async () => {
  const { port, controls } = fakeHost()
  controls.reachAsPhone({ rights: [] })
  controls.records.setTerminalCommands(SESSION_MAIN, 'listed')
  controls.records.bindPlugin(SESSION_MAIN, 'kalareach/claude-code')
  controls.standings.answerOpens(SESSION_MAIN, { ...SHARE_WITHOUT_LIVE_SCREEN, includes_live_screen: true })
  render(<AppProvider port={port}><OnSession grantId={SHARE} /></AppProvider>)
  expect(await screen.findByText('Claude Code commands', {}, { timeout: 8000 })).toBeInTheDocument()
  const token = controls.standings.opens[0]?.opening
  expect(token).toBeTruthy()
  const reads = controls.standings.carried.filter((item) => item.command === 'launchSurface')
  expect(reads.length).toBeGreaterThan(0)
  expect(reads.every((item) => item.sessionId === SESSION_MAIN && item.opening === token)).toBe(true)
})

it('discards a late agent label across two openings of one paired session', async () => {
  const { port, controls } = fakeHost()
  controls.reachAsPhone({ rights: ['session.view'] })
  const open = (opening: string) => port.openSession({ sessionId: SESSION_MAIN, opening, grantId: null })
  await open('old')
  const old = controls.hold('launchSurface')
  const target = {
    sessionId: SESSION_MAIN,
    applicationInstanceId: controls.records.sessionAgents(SESSION_MAIN).instances.instances[0].application_instance_id,
    agentBindingRevision: controls.records.agentOf(SESSION_MAIN).binding.binding_revision
  }
  const label = renderHook((opening: string) => useAgentLabel(port, target, opening, 'kalareach/claude-code', true), {
    initialProps: 'old'
  })
  await waitFor(() => { expect(old.count).toBe(1) })
  await open('new')
  controls.offerAgents(0)
  const fresh = controls.hold('launchSurface')
  label.rerender('new')
  await waitFor(() => { expect(fresh.count).toBe(1) })
  await act(async () => { fresh.release(); await Promise.resolve() })
  await act(async () => { old.release(); await Promise.resolve() })
  expect(label.result.current).toBeNull()
  expect(controls.standings.carried.filter((item) => item.command === 'launchSurface').map((item) => item.opening))
    .toEqual(['old', 'new'])
})
