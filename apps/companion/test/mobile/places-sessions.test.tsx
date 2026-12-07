/**
 * The sessions place of a phone: one row for each session, one status on it, every fact the list has
 * always given still on it, and the sessions of another computer grouped under that computer.
 *
 * The scripted host stands in for native code and answers what the page asks of it.
 */

import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import type { HostInbox, HostPort, OtherHost } from '../../src/host/port'
import { MobileSessions } from '../../src/mobile/views/Places'

afterEach(() => {
  cleanup()
})

type Listed = Awaited<ReturnType<HostPort['sessionList']>>['sessions'][number]

/** The scripted host's first session, which the cases change to what they need. */
async function firstSession(port: HostPort): Promise<Listed> {
  const [first] = (await port.sessionList({ environment_id: null, include_closed: false })).sessions
  if (first === undefined) throw new Error('the scripted host lists sessions')
  return first
}

/** The same host, listing exactly these sessions. */
function listing(port: HostPort, sessions: readonly Listed[]): HostPort {
  return { ...port, sessionList: () => Promise.resolve({ sessions: [...sessions] }) }
}

function show(
  port: HostPort,
  onOpen: (sessionId: string) => void = () => undefined,
  onOpenComputers: () => void = () => undefined
): void {
  render(
    <AppProvider port={port}>
      <MobileSessions surface="ios" onOpen={onOpen} onOpenComputers={onOpenComputers} />
    </AppProvider>
  )
}

describe('the sessions place of a phone', () => {
  // The host says what a session's foreground is doing, and a row claims no more than that.
  it('says Working only where the host says an agent is busy', async () => {
    const { port } = fakeHost()
    const first = await firstSession(port)
    const row = (number: string, over: Partial<Listed>): Listed => ({
      ...first,
      display_number: number,
      session_id: `8a7b6c50-22bb-4c3d-8e4f-0000000008${number.padStart(2, '0')}`,
      state: 'live',
      ...over
    })
    show(
      listing(port, [
        row('1', { application_state: 'agent_busy' }),
        row('2', { application_state: 'shell_ready' }),
        row('3', { application_state: null }),
        row('4', { application_state: 'awaiting_approval' }),
        row('5', { application_state: 'awaiting_input' }),
        row('6', { state: 'creating', application_state: 'agent_busy' }),
        row('7', { state: 'closed', application_state: 'agent_busy' })
      ])
    )
    await waitFor(() => {
      expect(screen.getAllByTestId('status-pill').map((pill) => pill.textContent)).toEqual([
        'Working',
        'Live',
        'Live',
        'Needs you',
        'Needs you',
        'Starting',
        'Closed'
      ])
    })
  })

  // KR-REQ-13.10: a row shows the number, the description, the directory, the application, the
  // views attached and the state, and a stock shell is labelled. Each stands on the row.
  it('keeps every fact the list gives on the session row', async () => {
    const { port, controls } = fakeHost()
    const first = await firstSession(port)
    const session: Listed = {
      ...first,
      state: 'live',
      application: 'Claude Code',
      application_state: 'agent_busy',
      attachment_count: '2',
      shell_mode: 'native_compat'
    }
    controls.describe(session.session_id, {
      title: 'KalaReach pairing',
      source: 'generated',
      activity_text: 'Checks the code-entry flow',
      freshness: 'stale'
    })
    show(listing(port, [session]))
    const facts = [
      `Session ${session.display_number}`,
      session.cwd,
      'KalaReach pairing',
      'Generated',
      'Checks the code-entry flow',
      'Out of date',
      'Claude Code',
      '2 views attached',
      'Stock shell',
      'Working'
    ]
    await waitFor(() => {
      const row = document.querySelector(`[data-session="${session.session_id}"]`)
      expect(row).not.toBeNull()
      const said = (row?.textContent ?? '').replace(/\s+/g, ' ')
      for (const fact of facts) expect(said).toContain(fact)
    })
  })

  it('opens a session with a tap on its row', async () => {
    const { port } = fakeHost()
    const first = await firstSession(port)
    const opened: string[] = []
    show(listing(port, [first]), (sessionId) => opened.push(sessionId))
    await userEvent.click(await screen.findByText(`Session ${first.display_number}`))
    expect(opened).toEqual([first.session_id])
  })

  // The sessions of another computer arrive by number only. A computer out of contact is Offline
  // and calm: its rows are muted, and nothing is drawn in the colours of a failure.
  it('lists another computer’s sessions by number, muted and offline when it is out of contact', async () => {
    const { port, controls } = fakeHost()
    const inbox: HostInbox = {
      reference: 'laptop-reference',
      name: 'laptop',
      inbox_epoch: 3,
      read_serial: 7,
      read_at_ms: Date.now(),
      result: {
        items: [],
        more: false,
        dropped: '0',
        gaps: [],
        quiet_hours: null,
        quiet_hours_provable: true,
        quiet_now: false
      },
      sessions: [{ session_id: '8a7b6c50-22bb-4c3d-8e4f-000000000931', display_number: '9' }]
    }
    const other: OtherHost = {
      reference: 'laptop-reference',
      name: 'laptop',
      contact: {
        state: 'out_of_contact',
        since_ms: Date.now() - 18 * 60_000,
        escalates_at_ms: Date.now() + 3_600_000
      },
      inbox_epoch: 3
    }
    act(() => {
      controls.setInboxHosts([inbox])
      controls.setOtherHosts([other])
    })
    show(port)
    // The computer in use is first, then the other, with how long it has been out of contact.
    await waitFor(() => {
      expect(screen.getAllByRole('heading', { level: 2 }).length).toBeGreaterThan(1)
    })
    const [inUse, elsewhere] = screen.getAllByRole('heading', { level: 2 })
    expect(inUse).not.toHaveTextContent('laptop')
    expect(elsewhere).toHaveTextContent('laptop')
    expect(elsewhere).toHaveTextContent('Offline for 18 minutes')
    const row = within(document.body).getByText('Session 9').closest('button')
    expect(row).toHaveAttribute('data-status', 'offline')
    expect(document.querySelector('[data-status="failed"]')).toBeNull()
  })
})
