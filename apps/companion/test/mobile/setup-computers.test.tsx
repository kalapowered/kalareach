import { Profiler } from 'react'
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, expect, it, vi } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost, type FakeHostControls } from '../../src/host/fake'
import type { HostPort } from '../../src/host/port'
import { MobileApp } from '../../src/mobile/MobileApp'

const dismissed = JSON.stringify(['agent-setup', 'laptop', 'local', 'kalareach/codex'])
afterEach(() => localStorage.removeItem(dismissed))

it('offers newly installed Codex on the first return to Studio and keeps it hidden on Laptop', async () => {
  const { port, controls } = fakeHost()
  const studio = {
    reference: 'studio-reference', name: 'Studio', mark: '3fa9-1c07-b2e4-77ab', in_use: true,
    owner: true, authority: 'owner', grant_expires_at_ms: null, in_contact: true
  }
  const laptop = { ...studio, reference: 'laptop-reference', name: 'Laptop', mark: '41b2-9c0d-77e1-02aa', in_use: false }
  const computers = { studio, laptop }
  controls.reachAsPhone({ rights: ['session.view', 'terminal.input', 'host.manage'] })
  controls.setHostInUse({ kind: 'paired', reference: studio.reference, name: studio.name })
  controls.setPairing({ hosts: [studio, laptop] })
  controls.offerAgents(0)
  const shell = controls.addShellSession()
  const installed = new Set(['laptop'])
  localStorage.setItem(dismissed, '1')
  render(<AppProvider port={port}><MobileApp surface="ios" storage={null} /></AppProvider>)
  await waitFor(() => expect(port.connectionLatest()?.connected).toBe(true))

  function tab(name: string) {
    fireEvent.click(within(screen.getByRole('navigation', { name: 'Sections' })).getByRole('button', { name }))
  }

  async function open(device: keyof typeof computers, visit: string, buttons: string[]) {
    const computer = computers[device]
    tab('Sessions')
    const list = await screen.findByRole('list', { name: computer.name })
    const row = await within(list).findByRole('button', { name: /Session 4/ })
    expect(row).toHaveAttribute('data-session', shell)
    expect(port.connectionLatest()?.host).toMatchObject({ reference: computer.reference })
    // The scripted host shares one shell and one setup list across computers.
    controls.setSetup({
      visit, host_device_id: device, environment_id: 'local', not_found: [],
      rows: installed.has(device) ? [{
        plugin_id: 'kalareach/codex', label: 'Codex CLI', status: 'available',
        reference: `offer-${visit}`, attempt: visit, previous_attempt: null, earlier_unknown: false, previous: null
      }] : []
    }, { hosts_known: true, ceremony: 'none', requests: [] }, 'refused')
    fireEvent.click(row)
    const setup = within(await screen.findByRole('group', { name: 'Agent setup' }))
    expect(screen.getByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
    expect(setup.getAllByRole('button').map((button) => button.textContent)).toEqual(buttons)
    return setup
  }

  async function switchTo(computer: typeof studio) {
    fireEvent.click(screen.getByRole('button', { name: /^Back to sessions/ }))
    tab('Computers')
    fireEvent.click(await screen.findByTestId('use-host'))
    await waitFor(() => expect(screen.getByTestId('host-in-use')).toHaveTextContent(computer.name))
  }

  await open('studio', 'empty', ['Refresh setup'])
  await switchTo(laptop)
  await open('laptop', 'hidden', ['Show hidden agents'])
  installed.add('studio')
  await switchTo(studio)
  const setup = await open('studio', 'fresh', ['Set up Codex CLI', 'Not now'])
  const offer = setup.getByRole('button', { name: 'Set up Codex CLI' })
  expect(offer).toBeVisible()
  expect(offer).toBeEnabled()
  await switchTo(laptop)
  await open('laptop', 'still-hidden', ['Show hidden agents'])

  const reads = controls.standings.opens.map(({ opening }) => `list:${shell}:${opening}`)
  expect(reads).toHaveLength(4)
  expect(new Set(reads).size).toBe(4)
  expect(controls.setupCalls).toEqual([
    reads[0], 'cancel:empty', reads[1], 'cancel:hidden', reads[2], 'cancel:fresh', reads[3]
  ])
  expect(controls.reviewed).toEqual([])
  expect(controls.launches).toEqual([])
})

const codex = { plugin_id: 'kalareach/codex', label: 'Codex CLI' }
const claude = { plugin_id: 'kalareach/claude-code', label: 'Claude Code' }

for (const [agent, previous] of [[codex, claude], [claude, codex]] as const) {
  const { label } = agent
  const early = previous === claude
  it(`reads setup for ${label} again after another shell on the same computer`, async () => {
    const { port, controls } = fakeHost()
    controls.reachAsPhone({ rights: ['session.view', 'terminal.input', 'host.manage'] })
    controls.offerAgents(0)
    const first = controls.addShellSession()
    const other = controls.addShellSession()
    const pending = new Map<string, () => void>()
    const delayed: HostPort = {
      ...port,
      async setupList(id, opening) {
        const result = await port.setupList(id, opening)
        if (result.visit !== 'empty') await new Promise<void>(resolve => pending.set(result.visit, resolve))
        return result
      }
    }
    const answer = (visit: string, row?: typeof codex) => {
      controls.setSetup({
        visit, host_device_id: 'studio', environment_id: 'local', not_found: [],
        rows: row ? [{
          ...row, status: 'available',
          reference: `offer-${visit}`, attempt: visit, previous_attempt: null, earlier_unknown: false, previous: null
        }] : []
      }, { hosts_known: true, ceremony: 'none', requests: [] }, 'refused')
    }
    const release = (visit: string) => act(async () => { pending.get(visit)!() })
    const back = () => fireEvent.click(screen.getByRole('button', { name: /^Back to sessions/ }))
    const open = async (id: string) => {
      const button = await waitFor(() => {
        const row = document.querySelector<HTMLButtonElement>(`.pl-row[data-session="${id}"]`)
        expect(row).toBeVisible()
        return row!
      })
      fireEvent.click(button)
      expect(await screen.findByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
    }
    const noOffer = () => expect(screen.queryByRole('group', { name: 'Agent setup' })).toBeNull()
    const offered = () => {
      const group = within(screen.getByRole('group', { name: 'Agent setup' }))
      expect(group.getAllByRole('button').map(b => b.textContent)).toEqual([`Set up ${label}`, 'Not now'])
      expect(group.getByRole('button', { name: `Set up ${label}` })).toBeEnabled()
    }
    const page = render(<AppProvider port={delayed}><MobileApp surface="ios" storage={null} /></AppProvider>)
    await waitFor(() => expect(port.connectionLatest()?.connected).toBe(true))
    fireEvent.click(within(screen.getByRole('navigation', { name: 'Sections' })).getByRole('button', { name: 'Sessions' }))
    answer('empty')
    await open(first)
    expect(await screen.findByRole('button', { name: 'Refresh setup' })).toBeVisible()
    back()
    answer('previous', previous)
    await open(other)
    await waitFor(() => expect(pending.has('previous')).toBe(true))
    back()
    answer('fresh', agent)
    await open(first)
    await waitFor(() => expect(pending.has('fresh')).toBe(true))
    noOffer()
    if (early) {
      await release('previous')
      noOffer()
    }
    await release('fresh')
    offered()
    if (!early) {
      await release('previous')
      offered()
    }
    fireEvent.click(screen.getByRole('tab', { name: 'Terminal' }))
    await waitFor(() => expect(controls.setupCalls).toContain('cancel:fresh'))
    answer('gone')
    fireEvent.click(screen.getByRole('tab', { name: 'Chat' }))
    await waitFor(() => expect(pending.has('gone')).toBe(true), { timeout: 5000 })
    noOffer()
    await release('gone')
    expect(screen.getByRole('button', { name: 'Refresh setup' })).toBeVisible()
    expect(screen.queryByRole('button', { name: /^Set up / })).toBeNull()
    page.unmount()

    const opens = controls.standings.opens
    expect(opens.map(row => row.sessionId)).toEqual([first, other, first])
    expect(new Set(opens.map(row => row.opening)).size).toBe(3)
    const reads = opens.map(row => `list:${row.sessionId}:${row.opening}`)
    expect(controls.setupCalls).toEqual([
      reads[0], 'cancel:empty', reads[1], reads[2], 'cancel:previous', 'cancel:fresh', reads[2], 'cancel:gone'
    ])
    expect(controls.usedHosts).toEqual([])
    expect(controls.reviewed).toEqual([])
    expect(controls.shortcutPresses).toEqual([])
    expect(controls.terminalViews.flatMap(view => view.inputs)).toEqual([])
    expect(controls.launches).toEqual([])
    expect(controls.submissions).toBe(0)
  })
}

type SetupVisit = 'empty' | 'installed' | 'removed'

function studioShell() {
  const { port, controls } = fakeHost()
  controls.reachAsPhone({ rights: ['session.view', 'terminal.input', 'host.manage'] })
  controls.offerAgents(0)
  const shell = controls.addShellSession()

  function setCodexOffer(visit: SetupVisit) {
    controls.setSetup({
      visit, host_device_id: 'studio', environment_id: 'local', not_found: [],
      rows: visit === 'installed' ? [{
        plugin_id: 'kalareach/codex', label: 'Codex CLI', status: 'available',
        reference: 'offer-codex', attempt: visit, previous_attempt: null, earlier_unknown: false, previous: null
      }] : []
    }, { hosts_known: true, ceremony: 'none', requests: [] }, 'refused')
  }

  return { port, controls, shell, setCodexOffer }
}

async function showSessions(port: HostPort, profilerId: string) {
  // Include the first render of Chat, before its setup read starts.
  const counts: number[] = []
  const observe = () => {
    counts.push(document.querySelectorAll('button[data-command="kalareach/codex"]').length)
  }
  render(
    <AppProvider port={port}>
      <Profiler id={profilerId} onRender={observe}>
        <MobileApp surface="ios" storage={null} />
      </Profiler>
    </AppProvider>
  )
  await waitFor(() => expect(port.connectionLatest()?.connected).toBe(true))
  const revision = port.connectionLatest()?.revision
  expect(revision).toBeDefined()
  fireEvent.click(within(screen.getByRole('navigation', { name: 'Sections' })).getByRole('button', { name: 'Sessions' }))
  return { counts, revision }
}

function expectNoActions(controls: FakeHostControls) {
  expect(controls.usedHosts).toEqual([])
  expect(controls.reviewed).toEqual([])
  expect(controls.launches).toEqual([])
  expect(controls.terminalViews).toEqual([])
  expect(controls.sessionCreates).toEqual([])
  expect(controls.submissions).toBe(0)
  expect(controls.interrupts).toBe(0)
}

it('shows Codex once after installation and never while checking its removal on the same computer', async () => {
  const { port, controls, shell, setCodexOffer } = studioShell()

  // Let the fake record each visit and hold only the last discovery reply.
  let release: () => void = () => { throw new Error('No pending discovery') }
  const delay = new Promise<void>((resolve) => { release = resolve })
  let waiting = false
  const host: HostPort = {
    ...port,
    async setupList(sessionId, opening) {
      const list = await port.setupList(sessionId, opening)
      if (list.visit === 'removed') {
        waiting = true
        await delay
      }
      return list
    }
  }

  const { counts, revision } = await showSessions(host, 'setup')

  async function enter(visit: SetupVisit) {
    const row = await screen.findByRole('button', { name: /Session 4\b/ })
    expect(row).toHaveAttribute('data-session', shell)
    expect(port.connectionLatest()?.host).toMatchObject({ reference: 'studio-reference' })
    expect(port.connectionLatest()?.revision).toBe(revision)
    setCodexOffer(visit)
    counts.length = 0
    fireEvent.click(row)
    expect(await screen.findByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
  }

  const back = () => fireEvent.click(screen.getByRole('button', { name: /^Back to sessions/ }))
  const offer = { name: 'Set up Codex CLI' }
  async function expectEmpty() {
    const setup = within(await screen.findByRole('group', { name: 'Agent setup' }))
    expect(setup.queryByRole('status')).toBeNull()
    expect(setup.getByRole('button', { name: 'Refresh setup' })).toBeVisible()
    expect(setup.getAllByRole('button')).toHaveLength(1)
    expect(screen.queryByRole('button', offer)).toBeNull()
    expect(screen.queryByRole('group', { name: 'Terminal shortcuts' })).toBeNull()
    expect(Math.max(...counts)).toBe(0)
  }

  await enter('empty')
  await expectEmpty()
  back()
  await enter('installed')
  const codex = await screen.findByRole('button', offer)
  expect(screen.getByRole('group', { name: 'Agent setup' })).toContainElement(codex)
  expect(codex).toBeVisible()
  expect(codex).toBeEnabled()
  expect(screen.getByRole('button', { name: 'Not now: Codex CLI' })).toBeVisible()
  expect(Math.max(...counts)).toBe(1)
  expect(screen.queryByRole('group', { name: 'Terminal shortcuts' })).toBeNull()

  back()
  await enter('removed')
  await waitFor(() => expect(waiting).toBe(true))
  expect(screen.queryByRole('button', offer)).toBeNull()
  expect(screen.queryByRole('button', { name: 'Not now: Codex CLI' })).toBeNull()
  expect(screen.queryByRole('group', { name: 'Terminal shortcuts' })).toBeNull()
  expect(Math.max(...counts), 'stale offer while discovery is pending').toBe(0)
  await act(async () => { release() })
  await expectEmpty()

  const { opens, leaves } = controls.standings
  expect(opens.map(each => each.sessionId)).toEqual([shell, shell, shell])
  expect(leaves).toHaveLength(2)
  const reads = opens.map(({ opening }) => `list:${shell}:${opening}`)
  expect(new Set(reads).size).toBe(3)
  expect(controls.setupCalls.map(call => call.startsWith('list:') ? reads.indexOf(call) : call))
    .toEqual([0, 'cancel:empty', 1, 'cancel:installed', 2])
  expect(port.connectionLatest()?.revision).toBe(revision)
  expectNoActions(controls)
})

it('withdraws Codex in open Chat while the setup check on return waits and then fails', async () => {
  const { port, controls, shell, setCodexOffer } = studioShell()
  setCodexOffer('installed')

  // The fake records the read. The page never receives the empty answer from the computer.
  let failRead: () => void = () => { throw new Error('No pending setup check') }
  const host: HostPort = {
    ...port,
    async setupList(sessionId, opening) {
      const list = await port.setupList(sessionId, opening)
      if (list.visit !== 'removed') return list
      return new Promise<never>((_, reject) => {
        failRead = () => { reject(new Error('Discovery unavailable')) }
      })
    }
  }

  const { counts, revision } = await showSessions(host, 'open-chat')
  const row = await screen.findByRole('button', { name: /Session 4\b/ })
  expect(row).toHaveAttribute('data-session', shell)
  fireEvent.click(row)
  const codex = await screen.findByRole('button', { name: 'Set up Codex CLI' })
  expect(codex).toBeVisible()
  expect(codex).toBeEnabled()
  expect(Math.max(...counts)).toBe(1)
  const chat = screen.getByRole('tab', { name: 'Chat' })
  expect(chat).toHaveAttribute('aria-selected', 'true')
  const read = `list:${shell}:${controls.standings.opens[0].opening}`
  const calls = () => controls.setupCalls.map(call => {
    if (call === read) return 'list'
    return call.startsWith('cancel:') ? call : 'unexpected'
  })
  expect(calls()).toEqual(['list'])

  const visibility = vi.spyOn(document, 'visibilityState', 'get')
  try {
    visibility.mockReturnValue('hidden')
    fireEvent(document, new Event('visibilitychange'))
    expect(codex).not.toBeInTheDocument()
    expect(calls()).toEqual(['list', 'cancel:installed'])
    setCodexOffer('removed')

    counts.length = 0
    visibility.mockReturnValue('visible')
    await act(async () => { document.dispatchEvent(new Event('visibilitychange')) })
    expect(calls()).toEqual(['list', 'cancel:installed', 'list'])
    expect(screen.queryByRole('button', { name: 'Set up Codex CLI' })).toBeNull()
    expect(screen.queryByRole('button', { name: 'Not now: Codex CLI' })).toBeNull()
    expect(screen.queryByRole('button', { name: 'Refresh setup' })).toBeNull()
    expect(screen.queryByText('Could not check agent setup')).toBeNull()
    await act(async () => { failRead() })
  } finally {
    visibility.mockRestore()
  }

  const setup = within(screen.getByRole('group', { name: 'Agent setup' }))
  expect(setup.getByRole('status')).toHaveTextContent(/^Could not check agent setup$/)
  expect(setup.getByRole('status')).toBeVisible()
  const refresh = setup.getByRole('button', { name: 'Refresh setup' })
  expect(refresh).toBeVisible()
  expect(refresh).toBeEnabled()
  expect(setup.getAllByRole('button')).toHaveLength(1)
  expect(Math.max(...counts), 'Codex offers at every commit since return').toBe(0)
  expect(screen.queryByRole('group', { name: 'Terminal shortcuts' })).toBeNull()
  expect(screen.getByRole('tab', { name: 'Chat' })).toBe(chat)
  expect(chat).toHaveAttribute('aria-selected', 'true')
  expect(port.connectionLatest()?.revision).toBe(revision)
  expect(controls.standings.opens).toHaveLength(1)
  expect(controls.standings.leaves).toHaveLength(0)
  expect(calls()).toEqual(['list', 'cancel:installed', 'list'])
  expectNoActions(controls)
})

it('discards a late Studio setup offer after opening the same shell ID on Laptop', async () => {
  const { port, controls, shell } = studioShell()
  controls.offerAgents(2)
  const [studio] = (await port.pairingView()).hosts
  const laptop = { ...studio, reference: 'laptop-reference', name: 'Laptop', mark: '41b2-9c0d-77e1-02aa', in_use: false }
  controls.setHostInUse({ kind: 'paired', reference: studio.reference, name: studio.name })
  controls.setPairing({ hosts: [studio, laptop] })

  // Capture the fake's first answer before the next computer supplies its own list.
  let release!: () => void
  const delay = new Promise<void>((resolve) => { release = resolve })
  const { counts } = await showSessions({
    ...port,
    async setupList(id, opening) {
      const list = await port.setupList(id, opening)
      if (list.visit === 'first') await delay
      return list
    }
  }, 'paired-setup')

  // Where the visit's look is held, no start is drawn until the look answers or passes its bound: none is waited for.
  async function open(device: 'studio' | 'laptop', visit: string, held = false) {
    const computer = device === 'studio' ? studio : laptop
    const list = await screen.findByRole('list', { name: computer.name })
    const row = await within(list).findByRole('button', { name: /Session 4\b/ })
    expect(row).toHaveAttribute('data-session', shell)
    expect(port.connectionLatest()?.host).toMatchObject({ reference: computer.reference })
    controls.setSetup({
      visit, host_device_id: device, environment_id: 'local', not_found: [],
      rows: device === 'studio' ? [{
        plugin_id: 'kalareach/codex', label: 'Codex CLI', status: 'available',
        reference: `offer-${visit}`, attempt: visit, previous_attempt: null, earlier_unknown: false, previous: null
      }] : []
    }, { hosts_known: true, ceremony: 'none', requests: [] }, 'refused')
    fireEvent.click(row)
    if (held) {
      await waitFor(() => expect(screen.getByTestId('mobile-conversation')).toHaveTextContent(computer.name))
      expect(screen.getByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
      return null
    }
    const shortcut = await screen.findByRole('button', { name: 'Try Codex CLI' })
    await waitFor(() => expect(shortcut).toHaveAccessibleDescription('Run in Terminal'))
    expect(screen.getByTestId('mobile-conversation')).toHaveTextContent(computer.name)
    expect(screen.getByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
    return shortcut
  }

  async function switchTo(name: string) {
    fireEvent.click(screen.getByRole('button', { name: /^Back to sessions/ }))
    const tabs = within(screen.getByRole('navigation', { name: 'Sections' }))
    fireEvent.click(tabs.getByRole('button', { name: 'Computers' }))
    const other = await screen.findByTestId('use-host')
    expect(other).toHaveTextContent(name)
    fireEvent.click(other)
    await waitFor(() => expect(screen.getByTestId('host-in-use')).toHaveTextContent(name))
    fireEvent.click(tabs.getByRole('button', { name: 'Sessions' }))
  }

  await open('studio', 'first', true)
  await waitFor(() => expect(controls.setupCalls).toHaveLength(1))
  await switchTo(laptop.name)
  const shortcut = await open('laptop', 'empty')
  const setup = within(await screen.findByRole('group', { name: 'Agent setup' }))
  const refresh = setup.getByRole('button', { name: 'Refresh setup' })
  expect(setup.queryByRole('status')).toBeNull()
  expect(controls.setupCalls).toHaveLength(2)
  refresh.focus()
  await act(async () => { release() })
  expect(controls.setupCalls.at(-1)).toBe('cancel:first')
  expect(refresh).toHaveFocus()
  expect(shortcut).toBeVisible()
  expect(shortcut).toBeEnabled()
  expect(screen.queryByRole('button', { name: 'Set up Codex CLI' })).toBeNull()
  expect(Math.max(...counts), 'Codex setup offers before returning to Studio').toBe(0)

  await switchTo(studio.name)
  await open('studio', 'return')
  const offer = await screen.findByRole('button', { name: 'Set up Codex CLI' })
  expect(offer).toBeVisible()
  expect(offer).toBeEnabled()
  expect(Math.max(...counts)).toBe(1)
  const { opens, leaves } = controls.standings
  expect(opens.map(each => each.sessionId)).toEqual([shell, shell, shell])
  expect(leaves.map(each => each.opening)).toEqual(opens.slice(0, 2).map(each => each.opening))
  const reads = opens.map(({ opening }) => `list:${shell}:${opening}`)
  expect(new Set(reads).size).toBe(3)
  expect(controls.setupCalls).toEqual([reads[0], reads[1], 'cancel:first', 'cancel:empty', reads[2]])
  expect(controls.usedHosts).toEqual([laptop.reference, studio.reference])
  expect(controls.standings.carried.filter(({ command }) =>
    /^(composer|approvalRespond|pluginActionInvoke|sessionClose)/.test(command))).toEqual([])
  expect(controls.reviewed).toEqual([])
  expect(controls.shortcutPresses).toEqual([])
  expect(controls.launches).toEqual([])
  expect(controls.terminalViews).toEqual([])
  expect(controls.sessionCreates).toEqual([])
  expect(controls.submissions).toBe(0)
  expect(controls.interrupts).toBe(0)
})
