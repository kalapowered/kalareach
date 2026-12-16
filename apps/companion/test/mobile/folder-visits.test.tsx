import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { Profiler } from 'react'
import { afterEach, expect, it } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { BackStackProvider } from '../../src/components/back-stack'
import { fakeHost } from '../../src/host/fake'
import type { HostPort, HostRow } from '../../src/host/port'
import { MobileApp } from '../../src/mobile/MobileApp'

afterEach(() => {
  cleanup()
  localStorage.clear()
})

const east: HostRow = {
  reference: 'studio-reference', name: 'Studio', mark: '3fa9-1c07-b2e4-77ab', in_use: true,
  owner: false, authority: 'shared sessions only', grant_expires_at_ms: null, in_contact: true
}
const west = { ...east, reference: 'build-reference', mark: '41b2-9c0d-77e1-02aa', in_use: false }
const first = ['/srv/east/draft/dashboard', '/srv/east/live/dashboard', '/srv/east/notes']
const second = ['/srv/west/draft/dashboard', '/srv/west/live/dashboard', '/srv/west/notes']
const returned = ['/srv/east/new/draft/dashboard', '/srv/east/new/live/dashboard', '/srv/east/new/notes']
const reportedEast = '/home/east/Studio member'
const reportedWest = '/home/Studio member'

// Each Studio creates Session 4 with the same ID in the same environment. The phone owns the draft store.
function studios() {
  const earlier = fakeHost()
  const { port, controls } = fakeHost()
  for (const host of [earlier.controls, controls]) {
    host.reachAsPhone({ host: 'Studio', rights: ['session.view', 'session.create', 'agent.prompt'] })
    host.withDefaultShell('managed', 'default')
  }
  controls.setHostInUse({ kind: 'paired', reference: east.reference, name: east.name })
  controls.setPairing({ hosts: [east, west] })

  function active() {
    const state = controls.connectionHistory().at(-1)
    if (!state?.connected || state.host?.kind !== 'paired' || !state.environment_id) throw new Error('No paired host')
    return { reference: state.host.reference, environment: state.environment_id, revision: state.revision }
  }

  const original = active()
  const lists: string[][] = []
  const requests: (ReturnType<typeof active> & { cwd: string | null })[] = []
  const replies: { reference: string; cwd: string; sessionId: string; number: string; environment: string }[] = []
  const phone: HostPort = {
    ...port,
    async sessionList(params) {
      // A held read must describe the computer and visit at the time of the request.
      const { reference, revision } = active()
      const paths = reference === west.reference ? second : revision === original.revision ? first : returned
      const list = await port.sessionList(params)
      const sessions = list.sessions.map((row, index) => index < paths.length ? { ...row, cwd: paths[index] } : row)
      lists.push(sessions.map((row) => row.cwd))
      return { ...list, sessions }
    },
    async sessionCreate(params, subject) {
      const at = active()
      requests.push({ ...at, cwd: params.cwd })
      const fromEast = at.reference === east.reference
      const result = await (fromEast ? earlier.port : port).sessionCreate(params, subject)
      if (!result.value) return result
      // The stock fixture can hold a reply or change its folder. East needs both.
      const row = result.value.session
      const session = fromEast ? { ...row, cwd: reportedEast } : row
      replies.push({
        reference: at.reference, cwd: session.cwd, sessionId: session.session_id,
        number: session.display_number, environment: session.environment_id
      })
      return { ...result, value: { ...result.value, session } }
    }
  }
  const person = userEvent.setup()
  const observer: { check?: () => void } = {}
  render(
    <AppProvider port={phone}>
      <BackStackProvider source={phone}>
        <Profiler id="phone" onRender={() => observer.check?.()}>
          <MobileApp surface="android" storage={null} />
        </Profiler>
      </BackStackProvider>
    </AppProvider>
  )

  async function tab(name: string) {
    const tabs = await screen.findByRole('navigation', { name: 'Sections' })
    await person.click(within(tabs).getByRole('button', { name }))
  }

  async function open(computer: HostRow) {
    const mark = computer.mark.slice(0, 4)
    await waitFor(() => expect(screen.getByTestId('computer-heading')).toHaveTextContent(mark))
    expect(active()).toMatchObject({ reference: computer.reference, environment: original.environment })
    await person.click(screen.getByTestId('new-session-control'))
    const sheet = await screen.findByRole('dialog', { name: 'New session' })
    await waitFor(() => expect(sheet).toHaveAttribute('data-presentation', 'here'))
    expect(within(sheet).getByRole('button', { name: 'Start' })).toHaveAccessibleDescription('On Studio ' + mark)
    return sheet
  }

  async function choose(path: string) {
    const folder = await screen.findByRole('radio', { name: 'dashboard', description: path })
    expect(folder).not.toBeChecked()
    await person.click(folder)
    expect(folder).toBeChecked()
  }

  async function start() {
    await person.click(screen.getByRole('button', { name: 'Start' }))
  }

  return {
    eastHost: earlier.controls, controls, active, original, lists, requests, replies,
    person, observer, tab, open, choose, start
  }
}

function expectFolders(paths: string[], chosen: string | null) {
  const group = screen.getByRole('radiogroup', { name: 'Start in' })
  const radios = within(group).getAllByRole('radio')
  const expected = [...paths.slice().reverse(), null]
  const shown = radios.map((radio, index) => {
    const detail = radio.closest('label')?.querySelector('.ms-row-detail')
    if (detail) expect(detail).toBeVisible()
    expect(radio).toHaveAccessibleDescription(expected[index] ?? '')
    return { path: detail?.textContent ?? null, checked: radio.matches(':checked') }
  })
  expect(shown).toEqual(expected.map((path) => ({ path, checked: path === chosen })))
  expect(radios.at(-1)).toHaveAccessibleName('Default folder')
  expect(screen.queryAllByTestId('session-second-line').map((line) => line.textContent)).toEqual(
    paths.map((path, index) => 'Session ' + String(index + 1) + ' · ' + path)
  )
}

it('keeps the exact folder on return to Studio when both earlier lists arrive late', async () => {
  const app = studios()
  app.eastHost.withCreateAnswer('refused')
  const id = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
  const title = () => document.querySelector('button[data-session="' + id + '"] [data-testid="description-title"]')
  app.controls.describe(id, { source: 'pinned', title: 'East archive' })
  await app.tab('Sessions')
  const initial = await app.open(east)
  await waitFor(() => expect(title()).toHaveTextContent('East archive Pinned'))
  await app.choose(first[0])
  expectFolders(first, first[0])

  function hold(paths: string[]) {
    const gate = app.controls.hold('sessionList')
    return {
      asked: () => waitFor(() => expect(gate.count).toBe(1)),
      async answer() {
        const count = app.lists.length
        await act(async () => { gate.answer(0) })
        expect(app.lists.slice(count)).toEqual([paths])
      }
    }
  }

  // The connection changes while Sessions stays mounted. Keep each old refresh in flight.
  async function switchTo(sheet: HTMLElement, target: HostRow, before: string[], after: string[]) {
    const old = hold(before)
    fireEvent(document, new Event('visibilitychange'))
    await old.asked()
    const next = hold(after)
    const opener = screen.getByTestId('new-session-control')
    const hosts = [east, west].map((row) => ({ ...row, in_use: row.reference === target.reference }))
    act(() => { app.controls.setPairing({ hosts }) })
    await waitFor(() => expect(sheet).not.toBeInTheDocument())
    await next.asked()
    expect(screen.getByTestId('new-session-control')).toBe(opener)
    expect(screen.queryAllByTestId('session-second-line')).toHaveLength(0)
    return { old, next }
  }

  const away = await switchTo(initial, west, first, second)
  // East already answered. Hold only the new title while West shows its own paths.
  function delayPin(name: string) {
    app.controls.describe(id, { source: 'pinned', title: name })
    const count = app.controls.described.length
    const gate = app.controls.hold('sessionDescribe')
    return async (stale: string, path: string) => {
      await waitFor(() => expect(app.controls.described.slice(count)).toContain(id))
      expect(gate.count).toBeGreaterThan(0)
      expect(title()?.closest('button')).toHaveTextContent(path)
      expect.soft(title()).not.toHaveTextContent(stale)
      await act(async () => { gate.release() })
      await waitFor(() => expect(title()).toHaveTextContent(name + ' Pinned'))
    }
  }
  const westPin = delayPin('West archive')
  await away.next.answer()
  await westPin('East archive', second[0])
  const other = await app.open(west)
  await app.choose(second[1])
  expectFolders(second, second[1])
  const back = await switchTo(other, east, second, returned)
  await app.open(east)
  expectFolders([], null)
  const eastPin = delayPin('East return')
  await back.next.answer()
  expectFolders(returned, null)
  await app.choose(returned[0])
  const picked = screen.getByRole('radio', { name: 'dashboard', description: returned[0] })
  expect(picked).toHaveFocus()
  await eastPin('West archive', returned[0])
  expect(picked).toHaveFocus()
  expect(picked).toBeChecked()
  expectFolders(returned, returned[0])
  await back.old.answer()
  expectFolders(returned, returned[0])
  await away.old.answer()
  expectFolders(returned, returned[0])

  const current = app.active()
  expect(current.revision).toBeGreaterThan(app.original.revision)
  await app.start()
  await screen.findByText('The session was not started')
  expect(app.requests).toEqual([{ ...current, cwd: returned[0] }])
  expect(app.eastHost.sessionCreates).toMatchObject([{ cwd: returned[0], environment_id: current.environment }])
  expect(app.controls.sessionCreates).toEqual([])
  expect(app.controls.standings.opens).toEqual([])
})

it('keeps the second Studio folder and Chat draft when the first Studio answers Start late', async () => {
  const {
    eastHost, controls, active, original, requests, replies, person, observer, tab, open, choose, start
  } = studios()
  eastHost.withCreateAnswer('held')
  controls.withCreateAnswer('different_folder')

  await tab('Sessions')
  const held = await open(east)
  await choose(first[0])
  await start()
  await waitFor(() => expect(eastHost.sessionCreates).toHaveLength(1))
  expect(within(held).getByRole('button', { name: 'Starting…' })).toBeDisabled()
  act(() => controls.pressBack())
  await waitFor(() => expect(held).not.toBeInTheDocument())
  await tab('Computers')
  const other = await screen.findByTestId('use-host')
  expect(other).toHaveTextContent('41b2')
  await person.click(other)
  await waitFor(() => expect(screen.getByTestId('host-in-use')).toHaveTextContent('41b2'))
  const current = active()
  expect(current.revision).toBeGreaterThan(original.revision)
  expect(current.environment).toBe(original.environment)
  expect(replies).toEqual([])

  await tab('Sessions')
  await open(west)
  await choose(second[1])
  await start()
  const notice = await screen.findByTestId('start-folder-notice')
  const { sessionId, opening } = controls.standings.opens[0]
  const shared = { sessionId, number: '4', environment: current.environment }
  const westReply = { ...shared, reference: west.reference, cwd: reportedWest }
  expect(replies).toEqual([westReply])
  expect(requests).toEqual([{ ...original, cwd: first[0] }, { ...current, cwd: second[1] }])
  expect(eastHost.sessionCreates).toMatchObject([{ cwd: first[0], environment_id: original.environment }])
  expect(controls.sessionCreates).toMatchObject([{ cwd: second[1], environment_id: current.environment }])
  expect(screen.getByRole('heading', { level: 1 })).toHaveAccessibleName('Session 4')

  // Only a conversation has a draft field. Report a scripted agent without launching a program.
  controls.setForeground(sessionId, 'Claude Code')
  const instance = controls.records.restartAgent(sessionId)
  controls.records.bindPlugin(sessionId, 'kalareach/claude-code')
  controls.records.beginWith(sessionId, 'thread.started', 'The conversation began.')
  act(() => controls.setConnected(true))
  const field = await screen.findByRole('textbox', { name: 'Message this session' })
  if (!(field instanceof HTMLTextAreaElement)) throw new Error('Missing Chat field')
  const draft = 'Keep the west changes'
  await person.type(field, draft)
  await waitFor(() => expect(controls.drafts.all()).toMatchObject([
    { sessionId, applicationInstanceId: instance, text: draft, state: 'open' }
  ]))
  const saved = structuredClone(controls.drafts.all())
  field.setSelectionRange(9, 13)
  const announcements = () => Array.from(document.querySelectorAll('[aria-live] p'))
    .filter((node) => node.textContent?.includes(reportedWest))
  const [announcement] = announcements()

  const expectWest = () => {
    expect(active()).toEqual(current)
    expect(screen.getByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
    expect(screen.getByTestId('start-folder-notice')).toBe(notice)
    expect(notice).toBeVisible()
    expect(notice.querySelector('bdi')?.textContent).toBe(reportedWest)
    expect(announcements()).toHaveLength(1)
    expect(announcements()[0]).toBe(announcement)
    expect(document.body.textContent).not.toContain(reportedEast)
    expect(document.body.textContent).not.toContain(first[0])
    expect(screen.getByRole('textbox', { name: 'Message this session' })).toBe(field)
    expect(field).toHaveFocus()
    expect(field).toHaveValue(draft)
    expect([field.selectionStart, field.selectionEnd]).toEqual([9, 13])
    expect(controls.drafts.all()).toEqual(saved)
    expect(controls.standings.tokenOf(sessionId)).toBe(opening)
    expect(controls.standings.opens).toHaveLength(1)
    expect(controls.standings.leaves).toEqual([])
  }

  expectWest()
  // Check each commit during delivery, even if a later render would restore the right path.
  let commits = 0
  let interrupted = false
  observer.check = () => {
    commits += 1
    if (!notice.isConnected || notice.querySelector('bdi')?.textContent !== reportedWest ||
        !field.isConnected || field.value !== draft || document.body.textContent?.includes(reportedEast)) {
      interrupted = true
    }
  }
  await act(async () => { eastHost.answerHeldCreates() })
  await waitFor(() => expect(document.querySelector('.toast-text')).toHaveTextContent(/^Session 4 started\.$/))
  observer.check = undefined
  expect(commits).toBeGreaterThan(0)
  expect(interrupted).toBe(false)
  expect(replies).toEqual([westReply, { ...shared, reference: east.reference, cwd: reportedEast }])
  expectWest()
  expect(controls.usedHosts).toEqual([west.reference])
  expect(eastHost.standings.opens).toEqual([])
  expect(requests).toHaveLength(2)
  for (const host of [eastHost, controls]) {
    expect(host.sessionCreates).toHaveLength(1)
    expect(host.terminalViews).toEqual([])
    expect(host.launches).toEqual([])
    expect(host.submissions).toBe(0)
    expect(host.promptParams).toEqual([])
    expect(host.queuedParams).toEqual([])
    expect(host.drafts.calls.some((call) => call.kind !== 'save')).toBe(false)
  }
})
