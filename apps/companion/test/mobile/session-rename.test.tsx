import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react'
import { afterEach, expect, it, vi } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { BackStackProvider } from '../../src/components/back-stack'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
import { ATTENTION_READ_CADENCE_MS } from '../../src/model/attention'

const session = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const oldName = 'Release notes'
const newName = 'Store review'

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  vi.useRealTimers()
})

async function advance(ms = 0) {
  await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
}

async function section(name: 'Sessions' | 'Computers') {
  const nav = within(screen.getByRole('navigation', { name: 'Sections' }))
  fireEvent.click(nav.getByRole('button', { name }))
  await advance()
  expect(screen.getByRole('heading', { level: 1, name })).toBeVisible()
}

function row() {
  const button = screen.getByRole('button', { name: /Session 1\b/ })
  expect(button).toHaveAttribute('data-session', session)
  const fields = within(button)
  const title = fields.getByTestId('description-title')
  expect(title).toBeVisible()
  expect(fields.getByTestId('session-second-line').textContent).toBe('Session 1 · /Users/rs/work/kalareach')
  expect(button.querySelector('.pl-meta')?.textContent).toBe('Claude Code · Open on 2 screens')
  return {
    button,
    label: {
      title: title.textContent,
      source: fields.getByTestId('description-source').textContent?.trim(),
      activity: fields.queryByTestId('description-activity')?.textContent ?? null
    }
  }
}

function chat() {
  expect(screen.getByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
  const caption = screen.getByTestId('mobile-conversation').querySelector(':scope > .m-caption')
  const title = screen.getByRole('heading', { level: 1 })
  expect(caption).toBeVisible()
  expect(title).toBeVisible()
  expect(title).toHaveAccessibleName(title.textContent ?? '')
  return { bar: title.textContent, caption: caption?.textContent }
}

async function closeControl() {
  fireEvent.click(screen.getByRole('button', { name: 'Session actions' }))
  await advance(1200)
  const sheet = screen.getByRole('dialog', { name: 'Session actions' })
  expect(sheet).toHaveAttribute('data-presentation', 'here')
  const close = within(sheet).getByRole('button', { name: 'Close session' })
  expect(close).toBeVisible()
  expect(close).toBeEnabled()
  expect(close).toBe(within(sheet).getByTestId('close-session-action'))
  expect(screen.queryByTestId('close-session-confirm')).toBeNull()
  const label = close.textContent
  fireEvent.click(within(sheet).getByRole('button', { name: 'Dismiss the actions' }))
  await advance(1200)
  expect(sheet).not.toBeInTheDocument()
  return label
}

it('shows the new pinned session name on return from Terminal to Chat', async () => {
  vi.useFakeTimers()
  const { port, controls } = fakeHost()
  controls.reachAsPhone({ host: 'Studio', rights: ['session.view', 'session.close'] })
  const close = vi.spyOn(port, 'sessionClose')
  const read = vi.spyOn(port, 'sessionRead')
  const descriptions = () => controls.described.filter(id => id === session).length
  // Model only what session.describe returns after the user pins a name on Studio.
  const pin = (title: string) => controls.describe(session, {
    title, source: 'pinned', activity_text: null, freshness: 'none', provenance: null, last_success_ms: null
  })
  controls.describe(session, {
    title: 'Build logs', source: 'generated', activity_text: 'Checks the build log', freshness: 'current'
  })
  render(
    <AppProvider port={port}>
      <BackStackProvider source={port}>
        <MobileApp surface="ios" storage={null} />
      </BackStackProvider>
    </AppProvider>
  )
  await advance()
  await section('Sessions')
  const generated = row().label
  expect(generated).toEqual({ title: 'Build logs Generated', source: 'Generated', activity: 'Checks the build log' })

  await section('Computers')
  const computers = screen.getByTestId('computer-cards')
  expect(computers.querySelectorAll('.pl-card')).toHaveLength(1)
  expect(within(computers).getByTestId('host-in-use')).toHaveTextContent('Studio')
  pin(oldName)
  await section('Sessions')
  const first = row()
  expect(first.label).toEqual({ title: oldName + ' Pinned', source: 'Pinned', activity: null })
  fireEvent.click(first.button)
  await advance()
  const opening = controls.standings.tokenOf(session)
  expect(opening).toBeDefined()
  const before = { ...chat(), close: await closeControl() }
  expect(before).toEqual({ bar: oldName, caption: 'Claude Code · kalareach', close: 'Close session' })

  fireEvent.click(screen.getByRole('tab', { name: 'Terminal' }))
  await advance(100)
  expect(screen.getByRole('tab', { name: 'Terminal' })).toHaveAttribute('aria-selected', 'true')
  expect(screen.getByTestId('mobile-terminal')).toBeVisible()
  expect(screen.queryByTestId('mobile-conversation')).toBeNull()
  const describedAtPin = descriptions()
  const readAtPin = read.mock.calls.length
  pin(newName)
  fireEvent.click(screen.getByRole('tab', { name: 'Chat' }))
  await advance()
  const immediate = chat()
  // Allow a full list description interval on the same opening. Summary reads carry no title.
  for (let i = 0; i < 6; i++) await advance(ATTENTION_READ_CADENCE_MS)
  const summaryReads = read.mock.calls.slice(readAtPin)
  expect(summaryReads).toContainEqual([{ session_id: session }])
  const titleReads = descriptions() - describedAtPin
  const returned = { ...chat(), close: await closeControl() }
  const readsBeforeBack = descriptions()
  expect(controls.standings.tokenOf(session)).toBe(opening)
  expect(controls.standings.opens).toHaveLength(1)
  expect(controls.standings.leaves).toEqual([])

  // A new visit supplies an independent reading of the same pin on the same computer.
  fireEvent.click(screen.getByRole('button', { name: /^Back to sessions/ }))
  await advance()
  const next = row()
  expect(descriptions()).toBeGreaterThan(readsBeforeBack)
  expect(next.label).toEqual({ title: newName + ' Pinned', source: 'Pinned', activity: null })
  fireEvent.click(next.button)
  await advance()
  const reopened = { ...chat(), close: await closeControl() }
  expect(controls.standings.opens.map(visit => visit.sessionId)).toEqual([session, session])
  expect(controls.standings.leaves).toEqual([{ sessionId: session, opening }])
  expect(port.connectionLatest()?.host).toEqual({ kind: 'paired', reference: 'studio-reference', name: 'Studio' })
  expect(controls.usedHosts).toEqual([])
  expect(controls.terminalViews.map(view => view.sessionId)).toEqual([session])
  const actions = {
    inputs: controls.terminalViews.flatMap(view => view.inputs).length,
    creates: controls.sessionCreates.length, launches: controls.launches.length,
    shortcuts: controls.shortcutPresses.length, sends: controls.submissions, closes: close.mock.calls.length
  }
  console.log('Session title reads ' + JSON.stringify({
    session, computer: port.connectionLatest()?.host, generated, first: first.label, before, immediate,
    elapsedMs: 6 * ATTENTION_READ_CADENCE_MS, summaryReads: summaryReads.length, titleReads,
    returned, next: next.label, reopened, actions
  }))
  expect(actions).toEqual({ inputs: 0, creates: 0, launches: 0, shortcuts: 0, sends: 0, closes: 0 })
  expect(immediate.caption).toBe(before.caption)
  expect(reopened).toEqual({ ...before, bar: newName })
  expect(returned, 'Chat after the second pin on Studio').toEqual(reopened)
})

async function switchTab(name: 'Terminal' | 'Chat') {
  fireEvent.click(screen.getByRole('tab', { name }))
  await advance(100)
  expect(screen.getByRole('tab', { name })).toHaveAttribute('aria-selected', 'true')
}

async function visit(source: 'pinned' | 'generated' | 'metadata' = 'pinned') {
  vi.useFakeTimers()
  const { port, controls } = fakeHost()
  controls.reachAsPhone({ host: 'Studio', rights: ['session.view'] })
  controls.describe(session, { source, title: oldName })
  const reads = vi.spyOn(port, 'sessionDescribe')
  render(<AppProvider port={port}><MobileApp surface="ios" storage={null} /></AppProvider>)
  await advance()
  await section('Sessions')
  const button = screen.getByRole('button', { name: /Session 1\b/ })
  expect(button).toHaveAttribute('data-session', session)
  const label = within(button).queryByTestId('description-source')
  expect(label?.textContent?.trim()).toBe(source === 'pinned' ? 'Pinned' : source === 'generated' ? 'Generated' : undefined)
  reads.mockClear()
  fireEvent.click(button)
  await advance()
  expect(chat().bar).toBe(oldName)
  await switchTab('Terminal')
  expect(reads).not.toHaveBeenCalled()
  return { controls, reads }
}

it('waits for the selected pin and ignores an earlier return that answers last', async () => {
  const { controls, reads } = await visit()
  const held = controls.hold('sessionDescribe')
  controls.describe(session, { source: 'pinned', title: 'First edit' })
  await switchTab('Chat')
  expect(held.count).toBe(1)
  expect(chat().bar).toBe(oldName)
  await switchTab('Terminal')
  controls.describe(session, { source: 'pinned', title: newName })
  await switchTab('Chat')
  expect(held.count).toBe(2)
  expect(chat().bar).toBe(oldName)
  await act(async () => { held.answer(1) })
  expect(chat().bar).toBe(newName)
  await act(async () => { held.release() })
  await switchTab('Chat')
  await advance(30_000)
  expect(chat().bar).toBe(newName)
  expect(reads.mock.calls).toEqual([[{ session_id: session }], [{ session_id: session }]])
  expect(controls.standings.opens).toHaveLength(1)
  expect(controls.launches).toEqual([])
  expect(controls.terminalViews.flatMap(view => view.inputs)).toEqual([])
})

it.each(['generated', 'metadata'] as const)('keeps an ordinary %s title without another description read', async source => {
  const { reads } = await visit(source)
  await switchTab('Chat')
  await advance(30_000)
  expect(chat().bar).toBe(oldName)
  expect(reads).not.toHaveBeenCalled()
})

it.each(['computer', 'epoch', 'link', 'view', 'opening'] as const)('drops a late name after a change of %s', async event => {
  const { controls, reads } = await visit()
  const held = controls.hold('sessionDescribe')
  controls.describe(session, { source: 'pinned', title: newName })
  await switchTab('Chat')
  expect(held.count).toBe(1)
  act(() => {
    if (event === 'computer') controls.setHostInUse({ kind: 'paired', reference: 'other', name: 'Studio' })
    if (event === 'epoch') controls.setInboxEpoch(2)
    if (event === 'link') controls.replaceConnection()
    if (event === 'view') controls.setRights([])
    if (event === 'opening') controls.standings.say(session, { state: 'ended', reason: 'revoked' })
  })
  await act(async () => { held.release() })
  const bar = () => screen.getByRole('heading', { level: 1 }).textContent
  expect(bar()).toBe(event === 'link' || event === 'opening' ? oldName : 'Session')
  await switchTab('Terminal')
  await switchTab('Chat')
  expect(reads).toHaveBeenCalledTimes(1)
  expect(bar()).not.toBe(newName)
})

it('rejects another session’s reply and keeps the pin after a refused read', async () => {
  const { controls, reads } = await visit()
  controls.describe(session, { source: 'pinned', title: newName, session_id: '8a7b6c50-22bb-4c3d-8e4f-000000000102' })
  await switchTab('Chat')
  expect(chat().bar).toBe(oldName)
  await switchTab('Terminal')
  reads.mockRejectedValueOnce(new Error('Description unavailable'))
  await switchTab('Chat')
  expect(chat().bar).toBe(oldName)
  expect(reads).toHaveBeenCalledTimes(2)
})

it('keeps a late pin out of the next session selected from the list', async () => {
  const { controls } = await visit()
  const held = controls.hold('sessionDescribe')
  controls.describe(session, { source: 'pinned', title: newName })
  await switchTab('Chat')
  expect(held.count).toBe(1)
  fireEvent.click(screen.getByRole('button', { name: /^Back to sessions/ }))
  await advance()
  const second = screen.getByRole('button', { name: /Session 2\b/ })
  fireEvent.click(second)
  await advance()
  const current = chat()
  expect(current.bar).toBe('kalareach-web')
  await act(async () => { held.release() })
  expect(chat()).toEqual(current)
  expect(controls.standings.opens.map(visit => visit.sessionId)).toEqual([session, second.dataset.session])
})
