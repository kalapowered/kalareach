import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react'
import { afterEach, expect, it, vi } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { BackStackProvider } from '../../src/components/back-stack'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'

const id = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const first = 'Release notes'
const second = 'Store review'

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  vi.useRealTimers()
})

async function advance(ms = 0) {
  await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
}

async function phone() {
  vi.useFakeTimers()
  const { port, controls } = fakeHost()
  controls.reachAsPhone({ host: 'Studio', rights: ['session.view', 'session.close'] })
  controls.describe(id, { source: 'pinned', title: first })
  const describe = vi.spyOn(port, 'sessionDescribe')
  const close = vi.spyOn(port, 'sessionClose')
  render(
    <AppProvider port={port}>
      <BackStackProvider source={port}>
        <MobileApp surface="ios" storage={null} />
      </BackStackProvider>
    </AppProvider>
  )
  await advance()
  const sessions = async () => {
    fireEvent.click(within(screen.getByRole('navigation', { name: 'Sections' })).getByRole('button', { name: 'Sessions' }))
    await advance()
  }
  const quiet = () => {
    expect(close).not.toHaveBeenCalled()
    expect(controls.standings.opens.map(o => o.sessionId)).toEqual([id])
    expect(controls.standings.leaves).toEqual([])
    expect(controls.launches).toEqual([])
    expect(controls.shortcutPresses).toEqual([])
    expect(controls.terminalViews.flatMap(view => view.inputs)).toEqual([])
    expect(controls.sessionCreates).toEqual([])
    expect(controls.submissions).toBe(0)
  }
  return { port, controls, describe, sessions, quiet }
}

function row() {
  const button = screen.getByRole('button', { name: /Session 1\b/ })
  expect(button).toHaveAttribute('data-session', id)
  return button
}

async function tab(name: 'Terminal' | 'Chat') {
  fireEvent.click(screen.getByRole('tab', { name }))
  await advance(100)
  expect(screen.getByRole('tab', { name })).toHaveAttribute('aria-selected', 'true')
}

function heading() {
  const bar = screen.getByRole('heading', { level: 1 })
  expect(bar).toBeVisible()
  return bar.textContent
}

async function question(computer: string) {
  fireEvent.click(screen.getByRole('button', { name: 'Session actions' }))
  await advance(1200)
  fireEvent.click(screen.getByTestId('close-session-action'))
  await advance()
  const dialog = screen.getByRole('dialog', { name: 'Close this session?' })
  const cancel = within(dialog).getByRole('button', { name: 'Cancel' })
  expect(cancel).toHaveFocus()
  const words = within(dialog).getByTestId('close-session-words')
  expect(words).toHaveTextContent('Its terminal on ' + computer + ' ends.')
  return {
    label: () => dialog.querySelector('.dialog-header p')?.textContent ?? null,
    cancel: async () => {
      expect(words).toBeVisible()
      expect(words).toHaveTextContent('Its terminal on ' + computer + ' ends.')
      fireEvent.click(cancel)
      await advance(1200)
      expect(dialog).not.toBeInTheDocument()
    }
  }
}

it.each(['metadata', 'generated'] as const)('retires the second pin when the latest reply is %s', async source => {
  const { controls, describe, sessions, quiet } = await phone()
  await sessions()
  fireEvent.click(row())
  await advance()
  expect(heading()).toBe(first)
  await tab('Terminal')
  controls.describe(id, { source: 'pinned', title: second })
  await tab('Chat')
  expect(heading()).toBe(second)

  // The host snapshots each reply when asked. Hold the second pin across an explicit clear.
  const held = controls.hold('sessionDescribe')
  describe.mockClear()
  await tab('Terminal')
  await tab('Chat')
  expect(held.count).toBe(1)
  const title = source === 'metadata' ? 'kalareach' : 'Build logs'
  controls.describe(id, {
    source, title, activity_text: source === 'generated' ? 'Checks the build log' : null,
    freshness: source === 'generated' ? 'current' : 'none'
  })
  await tab('Terminal')
  await tab('Chat')
  expect(held.count).toBe(2)
  const pending = heading()
  const sheet = await question('Studio')
  await act(async () => { held.answer(1) })
  await expect(describe.mock.results[1].value).resolves.toMatchObject({ session_id: id, source, title })
  const latest = sheet.label()
  await act(async () => { held.release() })
  await expect(describe.mock.results[0].value).resolves.toMatchObject({ session_id: id, source: 'pinned', title: second })
  const late = sheet.label()
  await sheet.cancel()
  const returned = heading()
  expect(describe.mock.calls).toEqual([[{ session_id: id }], [{ session_id: id }]])
  await tab('Terminal')
  await tab('Chat')
  const extraReads = describe.mock.calls.length - 2
  quiet()

  fireEvent.click(screen.getByRole('button', { name: /^Back to sessions/ }))
  await advance()
  const listed = within(row()).getByTestId('description-title').textContent
  expect(listed).toBe(title + (source === 'generated' ? ' Generated' : ''))
  const observed = { latest, late, returned, extraReads }
  console.log('PIN-SOURCE ' + JSON.stringify({ source, title, pending, listed, observed }))
  expect(observed, 'a cleared pin must retire in Close and Chat').toEqual({ latest: null, late: null, returned: title, extraReads: 0 })
})

it('rejects a list pin that answers after a computer change with the same session ID', async () => {
  const { port, controls, describe, sessions, quiet } = await phone()
  const lists = vi.spyOn(port, 'sessionList')
  const held = controls.hold('sessionDescribe')
  await sessions()
  expect(row()).toBeVisible()
  lists.mockClear()
  const index = describe.mock.calls.findIndex(([params]) => params.session_id === id)
  expect(index).toBeGreaterThanOrEqual(0)
  const [studio] = (await port.pairingView()).hosts
  const office = { ...studio, reference: 'office-reference', name: 'Office', mark: '41b2-9c0d-77e1-02aa' }
  // The scripted computers reuse the same IDs. The earlier reply is already in flight.
  act(() => {
    controls.describe(id, { source: 'metadata', title: 'kalareach' })
    controls.setPairing({ hosts: [office] })
    controls.setHostInUse({ kind: 'paired', reference: office.reference, name: office.name })
  })
  await advance()
  expect(port.connectionLatest()?.host).toMatchObject({ reference: office.reference })
  expect(lists).toHaveBeenCalled()
  expect(row()).toBeVisible()
  expect(row()).not.toHaveTextContent(first)
  await act(async () => { held.answer(index) })
  await expect(describe.mock.results[index].value).resolves.toMatchObject({ session_id: id, source: 'pinned', title: first })
  const listed = within(row()).getByTestId('description-title').textContent
  fireEvent.click(row())
  await advance()
  const bar = heading()
  const sheet = await question('Office')
  const close = sheet.label()
  await sheet.cancel()
  await act(async () => { held.release() })
  quiet()
  const observed = { listed, bar, close }
  console.log('PIN-SOURCE ' + JSON.stringify({ source: 'other-computer', observed }))
  expect(observed, 'Studio must not name the session on Office').toEqual({ listed: 'kalareach', bar: 'kalareach', close: null })
})
