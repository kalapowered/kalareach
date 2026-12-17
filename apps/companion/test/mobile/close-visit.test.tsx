import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react'
import { afterEach, expect, it, vi } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  vi.useRealTimers()
})

async function flush() {
  await act(async () => { await vi.advanceTimersByTimeAsync(0) })
}

const session = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

async function checkSwitch(reply: string, route: 'Sessions' | 'notice' | 'terminal') {
  vi.useFakeTimers({ toFake: ['Date', 'setTimeout', 'clearTimeout', 'setInterval', 'clearInterval'] })
  const { port, controls } = fakeHost()
  controls.reachAsPhone({ rights: ['session.view', 'session.close'] })
  const [previous] = (await port.pairingView()).hosts
  const next = { ...previous, reference: 'build-reference', name: 'Build', mark: '41b2-9c0d-77e1-02aa', in_use: false }
  controls.setPairing({ hosts: [previous, next] })
  controls.setHostInUse({ kind: 'paired', reference: previous.reference, name: previous.name })
  const peer = { reference: next.reference, name: next.name, inbox_epoch: 1 }
  if (route !== 'Sessions') controls.records.raiseNotices(session, 1)
  const inbox = controls.records.attentionRead({
    session_id: null, include_acknowledged: false, max_items: '200', after: null
  })
  const notices = inbox.items.filter(item =>
    item.rule === 'attention.application_notice' && item.session_id === session && item.summary === 'Notice 1')
  controls.setInboxHosts([{
    ...peer, read_serial: 7, read_at_ms: Date.now(),
    result: { items: notices, more: false, dropped: '0', gaps: [], quiet_hours: null, quiet_hours_provable: true, quiet_now: false },
    sessions: [{ session_id: session, display_number: '1' }],
    session_list_empty: false
  }])
  controls.setOtherHosts([{ ...peer, contact: { state: 'in_contact' } }])
  const close = vi.spyOn(port, 'sessionClose')
  const select = port.hostsUse.bind(port)
  vi.spyOn(port, 'hostsUse').mockImplementation(async reference => {
    const selected = await select(reference)
    if (reply === 'paired') return selected
    return { ...selected, host: reply === 'local' ? { kind: 'local' as const } : null }
  })
  render(<AppProvider port={port}><MobileApp surface="ios" storage={null} /></AppProvider>)
  await flush()
  if (route === 'Sessions') {
    fireEvent.click(within(screen.getByRole('navigation', { name: 'Sections' })).getByRole('button', { name: 'Sessions' }))
  } else {
    expect(notices).toHaveLength(1)
    fireEvent.click(within(screen.getByRole('group', { name: 'Filter the inbox' })).getByRole('button', { name: 'All' }))
  }
  await flush()
  const row = route === 'Sessions'
    ? document.querySelector<HTMLElement>(`button[data-other-session="${session}"]`)
    : document.querySelector<HTMLElement>('button[data-kind="notice"][data-host="Build"]')
  if (!row || !row.parentElement) throw new Error('Missing remote session')
  const target = route === 'terminal' ? within(row.parentElement).getByRole('button', { name: 'Open terminal' }) : row
  const release = controls.holdPublications()
  let shown
  try {
    fireEvent.click(target)
    await flush()
    expect(controls.usedHosts).toEqual([next.reference])
    expect(screen.getByRole('tab', { name: route === 'terminal' ? 'Terminal' : 'Chat' })).toHaveAttribute('aria-selected', 'true')
    expect(port.connectionLatest()?.host).toMatchObject({ kind: 'paired', reference: previous.reference })
    fireEvent.click(screen.getByTestId('session-actions'))
    await flush()
    fireEvent.click(screen.getByTestId('close-session-action'))
    await flush()
    shown = screen.getByTestId('close-session-words').textContent
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }))
    await flush()
  } finally {
    act(release)
    await flush()
  }
  expect(close).not.toHaveBeenCalled()
  expect(controls.submissions).toBe(0)
  expect(controls.launches).toHaveLength(0)
  expect(controls.terminalViews.flatMap(view => view.inputs)).toEqual([])
  const expected = reply === 'paired' ? next.name : 'the computer'
  expect(shown).toBe(`Its terminal on ${expected} ends. Claude Code stops, and its work ends.`)
}

it.each(['paired', 'local', 'unknown'])('uses the switch reply when the computer is %s and the previous feed is visible',
  reply => checkSwitch(reply, 'Sessions'))

for (const route of ['notice', 'terminal'] as const) {
  it.each(['paired', 'local', 'unknown'])(`uses the %s switch reply from the ${route} button on an application notice`,
    reply => checkSwitch(reply, route))
}

it.each(['paired', 'local', 'unknown'])('uses the first connection for a direct visit when the computer is %s', async kind => {
  vi.useFakeTimers({ toFake: ['Date', 'setTimeout', 'clearTimeout', 'setInterval', 'clearInterval'] })
  const { port, controls } = fakeHost()
  controls.reachAsPhone({ rights: ['session.view', 'session.close'] })
  const [paired] = (await port.pairingView()).hosts
  if (kind === 'local') controls.setHostInUse({ kind: 'local' })
  if (kind === 'unknown') controls.setHostInUse(null)
  const close = vi.spyOn(port, 'sessionClose')
  const previous = window.location.href
  try {
    window.history.replaceState(null, '', `/?session=${session}`)
    render(<AppProvider port={port}><MobileApp surface="ios" storage={null} /></AppProvider>)
    await flush()
    fireEvent.click(screen.getByTestId('session-actions'))
    await flush()
    fireEvent.click(screen.getByTestId('close-session-action'))
    await flush()
    const shown = screen.getByTestId('close-session-words').textContent
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }))
    await flush()
    expect(close).not.toHaveBeenCalled()
    expect(controls.usedHosts).toEqual([])
    expect(controls.submissions).toBe(0)
    const expected = kind === 'paired' ? paired.name : 'the computer'
    expect(shown).toBe(`Its terminal on ${expected} ends. Claude Code stops, and its work ends.`)
  } finally {
    window.history.replaceState(null, '', previous)
  }
})
