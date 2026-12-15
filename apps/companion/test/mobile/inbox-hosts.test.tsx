/**
 * The attention inbox of a phone paired with more than one host, and with a host it cannot reach
 * (KR-REQ-13.01).
 *
 * The inbox is one across hosts and sessions. The host in use is read as ever; every other host this
 * phone is paired with is visited by native code and its rows are named by their host. A host that
 * does not answer is drawn as exactly that, with the rows it was last read to hold, and says nothing
 * of what its sessions are doing. The scripted host stands in for native code; the visits themselves
 * are proved against real hosts in the backend's own suite.
 */

import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it } from 'vitest'

import type { AttentionItem, AttentionReadResult } from '@kalareach/protocol'

import { AppProvider } from '../../src/app/state'
import { fakeHost, type FakeHostControls } from '../../src/host/fake'
import type { HostError, HostInbox, HostPort, HostRow, OtherHost, RefusedRequest } from '../../src/host/port'
import { receivedFailure } from '../../src/host/tauri'
import { MobileApp } from '../../src/mobile/MobileApp'
import capacityRefusals from '../fixtures/capacity-refusals.json'

afterEach(() => {
  cleanup()
})

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

const STUDIO: HostRow = {
  reference: 'studio-reference',
  in_use: true,
  name: 'studio',
  mark: '3fa9-1c07-b2e4-77ab',
  owner: false,
  authority: 'view sessions',
  grant_expires_at_ms: null,
  in_contact: null
}

const LAPTOP: HostRow = { ...STUDIO, reference: 'laptop-reference', in_use: false, name: 'laptop' }

/** An item a host's inbox holds. */
function item(over: Partial<AttentionItem> & Pick<AttentionItem, 'key' | 'rule'>): AttentionItem {
  const now = Date.now()
  return {
    source: 'semantic',
    level: 'notable',
    session_id: SESSION_MAIN,
    summary: null,
    trusted: true,
    routing: 'owner_policy',
    occurrences: '1',
    first_seen_ms: String(now - 90_000),
    last_seen_ms: String(now - 90_000),
    notification: 'delivered',
    awaiting_delivery: false,
    acknowledged: false,
    uncertain: false,
    revision: '1',
    automation: null,
    ...over
  }
}

function inboxOf(items: AttentionItem[]): AttentionReadResult {
  return {
    items,
    more: false,
    dropped: '0',
    gaps: [],
    quiet_hours: null,
    quiet_hours_provable: true,
    quiet_now: false
  }
}

/** What a pass answers for the laptop, and how the connection's state says contact with it stands. */
interface Found {
  readonly row: HostInbox
  readonly other: OtherHost
}

/** Tells the scripted host what a pass finds and what the connection's state says of each host. */
function find(controls: FakeHostControls, founds: readonly Found[]): void {
  controls.setInboxHosts(founds.map((each) => each.row))
  controls.setOtherHosts(founds.map((each) => each.other))
}

/** The inbox native code holds of the laptop: one thing to review and one decision. */
function laptopRows(): HostInbox {
  return {
    reference: LAPTOP.reference,
    name: 'laptop',
    inbox_epoch: 3,
    read_serial: 7,
    read_at_ms: Date.now(),
    session_list_empty: false,
    result: inboxOf([
      item({
        key: 'attention.pending_approval|~laptop-1',
        rule: 'attention.pending_approval',
        level: 'urgent',
        summary: 'Claude asks to push the release branch'
      }),
      item({
        key: 'attention.review_ready|~laptop-2',
        rule: 'attention.review_ready',
        level: 'informational',
        summary: 'Three files changed on the laptop'
      })
    ]),
    sessions: [{ session_id: SESSION_MAIN, display_number: '7' }]
  }
}

/** What a visit finds of the laptop when it answers. */
function laptopRead(): Found {
  return {
    row: laptopRows(),
    other: { reference: LAPTOP.reference, name: 'laptop', contact: { state: 'in_contact' }, inbox_epoch: 3 }
  }
}

/** The laptop out of contact since `sinceMs`: what it last held is kept, dated, as native code keeps it. */
function lostLaptop(sinceMs: number): Found {
  return {
    row: { ...laptopRows(), read_at_ms: sinceMs - 60_000 },
    other: {
      reference: LAPTOP.reference,
      name: 'laptop',
      contact: { state: 'out_of_contact', since_ms: sinceMs, escalates_at_ms: sinceMs + 3_600_000 },
      inbox_epoch: 3
    }
  }
}

/**
 * What a visit finds of the laptop when it answers and refuses: the host is in contact, and native
 * code holds no inbox of it. The request it refused is the inbox's unless the case says another.
 */
function refusingLaptop(
  refusal: HostError,
  request: RefusedRequest = 'attention_read'
): Found {
  return {
    row: {
      reference: LAPTOP.reference,
      name: 'laptop',
      inbox_epoch: 4,
      read_serial: null,
      read_at_ms: null,
      session_list_empty: false,
      result: null,
      sessions: []
    },
    other: {
      reference: LAPTOP.reference,
      name: 'laptop',
      contact: { state: 'refused', refusal, request },
      inbox_epoch: 4
    }
  }
}

function start(): { controls: FakeHostControls } {
  const { port, controls } = fakeHost()
  controls.setPairing({ hosts: [STUDIO, LAPTOP] })
  controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: 'studio' })
  find(controls, [laptopRead()])
  render(
    <AppProvider port={port}>
      <MobileApp surface="ios" storage={null} />
    </AppProvider>
  )
  // The inbox opens on what waits for the person; these cases are about every kind of every host.
  act(() => {
    screen.getByRole('button', { name: 'All' }).click()
  })
  return { controls }
}

/** The rows of the list, by the host each is from. */
function rowsOf(host: string): HTMLElement[] {
  return [...document.querySelectorAll<HTMLElement>(`[data-attention][data-host="${host}"]`)]
}

/** Has every cadence that reads while the page is shown read now. */
function readNow(): void {
  act(() => {
    document.dispatchEvent(new Event('visibilitychange'))
  })
}

describe('the inbox of a phone paired with two hosts', () => {
  it('lists the rows of the host in use and of the other, each named by its host', async () => {
    start()
    await waitFor(() => {
      expect(rowsOf('laptop')).toHaveLength(2)
    })
    expect(rowsOf('studio').length).toBeGreaterThan(0)
    const [decision] = rowsOf('laptop')
    expect(decision).toHaveTextContent('Claude asks to push the release branch')
    // The row says which host and which of its sessions, and the tab counts what waits on the person
    // on every host.
    expect(within(decision).getByText('Session 7 · laptop')).toBeInTheDocument()
    expect(decision).toHaveTextContent('laptop')
    expect(decision.querySelector('[data-review]')?.getAttribute('aria-label') ?? '').toContain('laptop · Session 7')
    expect(rowsOf('studio')[0]).toHaveTextContent(/studio/)
  })

  // KR-REQ-13.01: an unreachable host is drawn as out of contact, never as failed.
  it('draws a host it cannot reach as out of contact, keeps the rows it last read, and says nothing of its sessions', async () => {
    const { controls } = start()
    await waitFor(() => {
      expect(rowsOf('laptop')).toHaveLength(2)
    })
    find(controls, [lostLaptop(Date.now() - 5 * 60_000)])
    readNow()
    await waitFor(() => {
      expect(screen.queryByTestId('inbox-contact')).not.toBeNull()
    })
    const contact = screen.getByTestId('inbox-contact')
    expect(contact).toHaveAttribute('data-kind', 'disconnected')
    expect(contact).toHaveAttribute('data-host', 'laptop')
    expect(contact).toHaveTextContent('laptop is out of contact')
    expect(contact).toHaveTextContent('No contact for 5 minutes')
    expect(contact).toHaveTextContent('may still be running')
    // What it last held is still listed, said to be from the read before.
    expect(contact).toHaveTextContent(/was read .* ago/)
    expect(rowsOf('laptop')).toHaveLength(2)
    // It is drawn as out of contact and never among the failures.
    expect(contact).not.toHaveAttribute('data-kind', 'failed_action')
    expect(contact).toHaveAttribute('data-tone', 'muted')
  })

  // KR-REQ-13.01: a host that answers and refuses is not out of contact. It is drawn as having
  // refused, in the host's words and with what the person can do, and is never counted as lost.
  it('draws a host that refused the visit as having refused, not as out of contact', async () => {
    const { controls } = start()
    await waitFor(() => {
      expect(rowsOf('laptop')).toHaveLength(2)
    })
    find(controls, [
      refusingLaptop(
        receivedFailure({
          code: 'PERMISSION_DENIED',
          message: 'this device may not read this host',
          user_action: 'fix_configuration',
          retry: 'configuration_change'
        })
      )
    ])
    readNow()
    const refusal = await screen.findByTestId('inbox-refusal')
    expect(refusal).toHaveAttribute('data-kind', 'refused')
    expect(refusal).toHaveAttribute('data-host', 'laptop')
    // The host's own words, and what the person can do about them.
    expect(refusal).toHaveTextContent('this device may not read this host')
    expect(refusal).toHaveTextContent('Change a setting on this device or on the host.')
    // The host answered: the row says so, and does not say that contact is gone.
    expect(refusal).not.toHaveTextContent(/No contact/)
    expect(screen.queryByTestId('inbox-contact')).toBeNull()
    expect(refusal).toHaveTextContent('may still be running')
    // Not drawn as out of contact, and not among the failures. What the host held before it
    // refused is not listed: the host decided this phone is not shown its inbox.
    expect(refusal).not.toHaveAttribute('data-kind', 'failed_action')
    expect(rowsOf('laptop')).toHaveLength(0)
    // It hides what the host holds in every view, so it is told in every view.
    const views = within(screen.getByRole('group', { name: 'Filter the inbox' }))
    await userEvent.setup().click(views.getByRole('button', { name: /^Needs you/ }))
    expect(screen.getByTestId('inbox-refusal')).toBeInTheDocument()
  })

  // A host under a lapsed bound refuses every request of a visit alike, so the words the host gives
  // cannot say which request it was. The row says what was refused: the host's identity, the
  // connection, the session or the inbox, and gives the host's words under it.
  it('says which request the host refused, with the host’s own words', async () => {
    const { controls } = start()
    await waitFor(() => {
      expect(rowsOf('laptop')).toHaveLength(2)
    })
    const lapsed: HostError = receivedFailure({
      code: 'PERMISSION_DENIED',
      message: 'this host’s bounded offline-validity policy has lapsed',
      user_action: 'nothing',
      retry: 'configuration_change'
    })
    const cases: readonly (readonly [RefusedRequest, string])[] = [
      ['connection', 'laptop did not take this device’s connection'],
      ['host_info', 'laptop refused to say who it is'],
      ['session_open', 'laptop refused to open a session for this device'],
      ['attention_read', 'laptop refused to show its inbox']
    ]
    for (const [request, title] of cases) {
      find(controls, [refusingLaptop(lapsed, request)])
      readNow()
      await waitFor(() => {
        expect(screen.getByTestId('inbox-refusal')).toHaveAttribute('data-refused', request)
      })
      const refusal = screen.getByTestId('inbox-refusal')
      expect(within(refusal).getByText(title), request).toBeInTheDocument()
      // Only the refused request is named: no other title is on the row.
      for (const [other, otherTitle] of cases) {
        if (other !== request) expect(refusal, other).not.toHaveTextContent(otherTitle)
      }
      expect(refusal, request).toHaveTextContent('offline-validity policy has lapsed')
      expect(refusal, request).toHaveTextContent('It answered, so contact is not lost')
    }
  })

  // A failure whose words say their own next step says it once: native code sends the words with an
  // action of `nothing`, and the row adds no line of its own to them. Each stop of the lease is one,
  // and the golden file holds its whole text.
  it.each(Object.entries(capacityRefusals.inbox))(
    'tells the whole text native code sent for a refused connection, with no line of the page after it: %s',
    async (_kind, sent) => {
      const { controls } = start()
      await waitFor(() => {
        expect(rowsOf('laptop')).toHaveLength(2)
      })
      find(controls, [
        refusingLaptop(
          receivedFailure({
            code: sent.code,
            message: sent.message,
            user_action: sent.user_action,
            retry: 'transient'
          }),
          'connection'
        )
      ])
      readNow()
      await waitFor(() => {
        expect(screen.getByTestId('inbox-refusal')).toHaveAttribute('data-refused', 'connection')
      })
      const detail = screen.getByTestId('inbox-refusal').querySelector('.m-row-detail')
      expect(detail?.textContent).toBe(sent.row)
    }
  )

  // Where the words state only a fact, the action native code names is said after them, once.
  it('says the action native code names after words that state only a fact', async () => {
    const { controls } = start()
    await waitFor(() => {
      expect(rowsOf('laptop')).toHaveLength(2)
    })
    find(controls, [
      refusingLaptop(
        receivedFailure({
          code: 'RESOURCE_UNAVAILABLE',
          message: 'the connection to this host ended before a lease was held',
          user_action: 'wait',
          retry: 'transient'
        }),
        'connection'
      )
    ])
    readNow()
    await waitFor(() => {
      expect(screen.getByTestId('inbox-refusal')).toHaveAttribute('data-refused', 'connection')
    })
    const detail = screen.getByTestId('inbox-refusal').querySelector('.m-row-detail')
    expect(detail?.textContent).toBe(
      'the connection to this host ended before a lease was held. Wait a moment and try again. It answered, so contact is not lost. Its sessions may still be running; nothing here says they are not.'
    )
  })

  it('stops drawing the refusal once the host shows its inbox again', async () => {
    const { controls } = start()
    await waitFor(() => {
      expect(rowsOf('laptop')).toHaveLength(2)
    })
    find(controls, [
      refusingLaptop(
        receivedFailure({
          code: 'PERMISSION_DENIED',
          message: 'not for this device',
          user_action: 'nothing',
          retry: 'configuration_change'
        })
      )
    ])
    readNow()
    // The host's words run into the next sentence only after a full stop.
    expect(await screen.findByTestId('inbox-refusal')).toHaveTextContent('not for this device. It answered')
    find(controls, [laptopRead()])
    readNow()
    await waitFor(() => {
      expect(screen.queryByTestId('inbox-refusal')).toBeNull()
    })
    expect(rowsOf('laptop')).toHaveLength(2)
  })

  it('draws the host in use as out of contact when it stops answering, and shows no generic failure', async () => {
    const { controls } = start()
    await waitFor(() => {
      expect(rowsOf('studio').length).toBeGreaterThan(0)
    })
    act(() => {
      controls.setConnected(false)
    })
    const contacts = await screen.findAllByTestId('inbox-contact')
    expect(contacts.map((each) => each.getAttribute('data-host'))).toContain('studio')
    const studio = contacts.find((each) => each.getAttribute('data-host') === 'studio')
    expect(studio).toHaveTextContent('studio is out of contact')
    expect(studio).toHaveTextContent(/^.*No contact/)
    expect(screen.queryByText('The inbox could not be read')).toBeNull()
    expect(rowsOf('studio').length).toBeGreaterThan(0)
  })

  // A host that answers its visit slowly holds up the pass, not the news of which host is in use.
  it('shows nothing of the host that was in use once another is, while a slow host holds the visits', async () => {
    const { controls } = start()
    await waitFor(() => {
      expect(rowsOf('studio').length).toBeGreaterThan(0)
    })
    const release = controls.holdInboxHosts()
    readNow()
    act(() => {
      controls.setPairing({
        hosts: [
          { ...STUDIO, in_use: false },
          { ...LAPTOP, in_use: true }
        ]
      })
      controls.setConnected(false)
    })
    await waitFor(() => {
      expect(rowsOf('studio')).toHaveLength(0)
    })
    expect(await screen.findByTestId('inbox-contact')).toHaveAttribute('data-host', 'laptop')
    release()
  })

  it('shows nothing of the host that was in use once another is, whatever the new one answers', async () => {
    const { controls } = start()
    await waitFor(() => {
      expect(rowsOf('studio').length).toBeGreaterThan(0)
    })
    // The person chooses the laptop elsewhere, and it does not answer.
    act(() => {
      controls.setPairing({
        hosts: [
          { ...STUDIO, in_use: false },
          { ...LAPTOP, in_use: true }
        ]
      })
      controls.setConnected(false)
    })
    readNow()
    await waitFor(() => {
      expect(rowsOf('studio')).toHaveLength(0)
    })
    const contact = await screen.findByTestId('inbox-contact')
    expect(contact).toHaveAttribute('data-host', 'laptop')
  })

  // A visit's answer is as old as the visit: a host the person forgot since shows nothing of what
  // that visit found, whichever way it ended.
  it('shows nothing of a host the person forgot, whatever the visit before it found', async () => {
    const { controls } = start()
    await waitFor(() => {
      expect(rowsOf('laptop')).toHaveLength(2)
    })
    act(() => {
      controls.setPairing({ hosts: [STUDIO] })
    })
    await waitFor(() => {
      expect(rowsOf('laptop')).toHaveLength(0)
    })

    // Lost, refused or read, the stale answer shows no contact, no refusal and no row.
    for (const stale of [
      lostLaptop(Date.now() - 5 * 60_000),
      refusingLaptop(
        receivedFailure({
          code: 'PERMISSION_DENIED',
          message: 'this device may not read this host',
          user_action: 'fix_configuration',
          retry: 'configuration_change'
        })
      ),
      laptopRead()
    ]) {
      find(controls, [stale])
      readNow()
      await waitFor(() => {
        expect(rowsOf('studio').length).toBeGreaterThan(0)
      })
      expect(document.querySelector('[data-testid="inbox-contact"][data-host="laptop"]')).toBeNull()
      expect(document.querySelector('[data-testid="inbox-refusal"][data-host="laptop"]')).toBeNull()
      expect(rowsOf('laptop')).toHaveLength(0)
    }
  })

  // The first pass of the other hosts starts when the connection listener's registration completes,
  // so the connection it begins with is the one the pass is made for.
  it('starts the first pass of the other hosts when the registration completes, not before', async () => {
    const { port, controls } = fakeHost()
    controls.setPairing({ hosts: [STUDIO, LAPTOP] })
    find(controls, [laptopRead()])
    let passes = 0
    const counting: HostPort = {
      ...port,
      inboxHosts: () => {
        passes += 1
        return port.inboxHosts()
      }
    }
    const complete = controls.holdRegistrations()
    render(
      <AppProvider port={counting}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    act(() => {
      screen.getByRole('button', { name: 'All' }).click()
    })
    await act(async () => {
      await Promise.resolve()
    })
    expect(passes).toBe(0)
    complete()
    await waitFor(() => {
      expect(rowsOf('laptop')).toHaveLength(2)
    })
    expect(passes).toBeGreaterThan(0)
  })

  // Nothing is claimed before the host in use has answered, whatever another host has.
  it('says it is reading until the host in use has answered, though another host has', async () => {
    const { port, controls } = fakeHost()
    controls.setPairing({ hosts: [STUDIO, LAPTOP] })
    find(controls, [laptopRead()])
    // The host in use has not answered: its inbox read is held.
    const held = controls.hold('attentionRead')
    render(
      <AppProvider port={port}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    act(() => {
      screen.getByRole('button', { name: 'All' }).click()
    })
    await waitFor(() => {
      expect(rowsOf('laptop')).toHaveLength(2)
    })
    // The laptop's rows are listed, so the list is not empty; with them gone it would not say it is
    // empty either, since the host in use has not been heard.
    // The next read of the laptop takes the next place in the order of reads.
    find(controls, [
      { ...laptopRead(), row: { ...laptopRows(), read_serial: 8, result: inboxOf([]), sessions: [] } }
    ])
    readNow()
    await waitFor(() => {
      expect(rowsOf('laptop')).toHaveLength(0)
    })
    expect(screen.getByText('Reading the inbox…')).toBeInTheDocument()
    expect(screen.queryByText(/No item here says that anything needs you/)).toBeNull()
    held.release()
  })

  it('says_nothing_needs_you_only_once_the_inbox_of_every_paired_computer_is_held', async () => {
    const { port, controls } = fakeHost()
    // The owner's visit has read the list of hosts, and nothing waits to be confirmed.
    controls.setConfirmations({ ceremony: 'touch_id', requests: [], hosts_known: true })
    controls.setPairing({ hosts: [STUDIO, LAPTOP] })
    controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: 'studio' })
    // The laptop's inbox holds nothing that waits, and its first read comes late.
    find(controls, [{ ...laptopRead(), row: { ...laptopRows(), result: inboxOf([]), sessions: [] } }])
    const release = controls.holdInboxHosts()
    // The studio, the host in use, has been read and holds nothing that waits.
    const readStudio = port.attentionRead.bind(port)
    let studioReads = 0
    const empty: HostPort = {
      ...port,
      attentionRead: async (params) => {
        const answered = await readStudio(params)
        studioReads += 1
        return { key: answered.key, value: { ...answered.value, items: [] } }
      }
    }
    render(
      <AppProvider port={empty}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    await waitFor(() => {
      expect(studioReads).toBeGreaterThan(0)
    })
    await act(async () => {
      await Promise.resolve()
    })
    expect(screen.queryByText('Nothing needs you.')).toBeNull()

    // Once the laptop has been read too, the calm line is true.
    release()
    readNow()
    expect(await screen.findByText('Nothing needs you.')).toBeInTheDocument()
  })

  it('lists the rows of the host in use as soon as the connection says which it is, not at the next round', async () => {
    const { port, controls } = fakeHost()
    render(
      <AppProvider port={port}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    await act(async () => {
      await Promise.resolve()
    })
    act(() => {
      controls.reachAsPhone({ rights: ['session.view'] })
    })
    await waitFor(
      () => {
        expect(rowsOf('Studio').length).toBeGreaterThan(0)
      },
      { timeout: 2_000 }
    )
  })

  it('takes the other host into use before it opens one of its rows', async () => {
    const person = userEvent.setup()
    const { controls } = start()
    await waitFor(() => {
      expect(rowsOf('laptop')).toHaveLength(2)
    })
    // The finished work of a session is a card, and the way into its session is the card's control.
    const review = rowsOf('laptop')[1]
    expect(review).toHaveTextContent('Three files changed on the laptop')
    await person.click(within(review).getByRole('button', { name: /^Open terminal/ }))
    await waitFor(() => {
      expect(controls.usedHosts).toEqual([LAPTOP.reference])
    })
    // The session opens on the host that is now in use.
    expect(await screen.findByRole('button', { name: /^Back to Needs you/ })).toBeInTheDocument()
  })

  for (const change of ['computer', 'tab'] as const) {
    it(`ignores a late session link after the person changes the ${change}`, async () => {
      const { port, controls } = fakeHost()
      controls.setPairing({ hosts: [STUDIO, LAPTOP] })
      controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: 'studio' })
      find(controls, [laptopRead()])
      let release: () => void = () => undefined
      const pending = new Promise<void>((resolve) => { release = resolve })
      const delayed: HostPort = {
        ...port,
        hostsUse: async (reference) => {
          const selected = await port.hostsUse(reference)
          await pending
          return selected
        }
      }
      render(
        <AppProvider port={delayed}>
          <MobileApp surface="ios" storage={null} />
        </AppProvider>
      )
      const title = await screen.findByText('Three files changed on the laptop')
      const card = title.closest('article')
      if (!card) throw new Error('Missing finished turn')
      await userEvent.click(within(card).getByText('Session 7 · laptop'))
      expect(controls.usedHosts, 'the session link selects the computer').toEqual([LAPTOP.reference])
      expect(controls.standings.opens).toHaveLength(0)
      if (change === 'computer') {
        await act(async () => { await port.hostsUse(STUDIO.reference) })
      } else {
        await userEvent.click(screen.getByRole('button', { name: 'Computers' }))
      }
      await act(async () => {
        release()
        await pending
      })
      expect(screen.getByRole('heading', { level: 1 })).toHaveTextContent(change === 'tab' ? 'Computers' : 'Needs you')
      expect(controls.standings.opens).toHaveLength(0)
      expect(controls.terminalViews).toHaveLength(0)
    })
  }

  it('reports a failed Chat choice on the inbox and accepts a later retry', async () => {
    const { port, controls } = fakeHost()
    controls.setPairing({ hosts: [STUDIO, LAPTOP] })
    controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: 'studio' })
    find(controls, [laptopRead()])
    const reason = 'This computer is not paired with that host.'
    let failed = false
    const firstFails: HostPort = {
      ...port,
      hostsUse: async (reference) => {
        if (failed) return port.hostsUse(reference)
        failed = true
        throw new Error(reason)
      }
    }
    render(
      <AppProvider port={firstFails}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    const link = await screen.findByRole('link', { name: 'Open the session. Session 7 · laptop. Chat.' })
    await userEvent.click(link)
    expect(await screen.findByText(reason, { selector: '.toast-text' })).toBeVisible()
    expect(screen.getByRole('heading', { level: 1 })).toHaveTextContent('Needs you')
    expect(controls.standings.opens).toHaveLength(0)
    expect(controls.terminalViews).toHaveLength(0)
    await userEvent.click(link)
    await screen.findByRole('button', { name: /^Back to Needs you/ })
    expect(controls.usedHosts).toEqual([LAPTOP.reference])
    expect(document.querySelector('.m-session')).toHaveAttribute('data-pane', 'semantic')
  })

  it('takes the other host into use before it opens the terminal of its notice', async () => {
    const person = userEvent.setup()
    const { controls } = start()
    await waitFor(() => {
      expect(rowsOf('laptop')).toHaveLength(2)
    })
    // The laptop raises a notice that a program in one of its sessions printed.
    const read = laptopRead()
    const held = read.row.result?.items ?? []
    find(controls, [
      {
        ...read,
        row: {
          ...read.row,
          // A later visit of native code: a read that is not newer than the one held is not taken.
          read_serial: 8,
          result: inboxOf([
            ...held,
            item({
              key: 'attention.application_notice|~laptop-3',
              rule: 'attention.application_notice',
              source: 'host_events',
              level: 'informational',
              summary: 'Build finished on the laptop',
              trusted: false,
              routing: 'lease_holder'
            })
          ])
        }
      }
    ])
    readNow()
    const notice = await screen.findByText('Build finished on the laptop')
    const entry = notice.closest('li')
    expect(entry).not.toBeNull()
    expect(controls.usedHosts).toEqual([])
    await person.click(within(entry as HTMLElement).getByRole('button', { name: 'Open terminal' }))
    await waitFor(() => {
      expect(controls.usedHosts).toEqual([LAPTOP.reference])
    })
    expect(await screen.findByRole('button', { name: /^Back to Needs you/ })).toBeInTheDocument()
  })

  for (const count of [1, 2]) {
    it(`keeps notices from ${count} new same-name computers until their pairing details arrive`, async () => {
      const { port, controls } = fakeHost()
      const studio = { ...STUDIO, name: 'Studio' }
      const peers = [
        { ...LAPTOP, name: 'STUDIO', mark: '41b2-9c0d-77e1-02aa' },
        { ...LAPTOP, name: 'Studio', reference: 'build-reference', mark: '5abc-9c0d-77e1-02aa' }
      ].slice(0, count)
      const office = { ...LAPTOP, name: 'Office', reference: 'office-reference', mark: '6def-9c0d-77e1-02aa' }
      controls.setPairing({ hosts: [studio] })
      controls.setHostInUse({ kind: 'paired', reference: studio.reference, name: studio.name })
      controls.records.raiseNotices(SESSION_MAIN, 1)
      const notice = controls.records.attentionRead({
        session_id: null, include_acknowledged: false, max_items: '200', after: null
      }).items.find(row => row.rule === 'attention.application_notice' && row.summary === 'Notice 1')!
      const noSession = { ...notice, key: 'attention.application_notice|~no-session', session_id: null }
      const pending: (() => void)[] = []
      const delayed: HostPort = {
        ...port,
        onPairing: listener => port.onPairing(view => { pending.push(() => listener(view)) })
      }
      render(
        <AppProvider port={delayed}>
          <MobileApp surface="ios" storage={null} />
        </AppProvider>
      )
      await userEvent.click(screen.getByRole('button', { name: 'All' }))
      const rows = () => [...document.querySelectorAll<HTMLButtonElement>(`button[data-attention="${notice.key}"]`)]
      const locations = () => rows().map(row => row.querySelector('.m-row-where')?.textContent)
      await waitFor(() => expect(locations()).toEqual(['Session 1']))

      const arriving = [...peers, office]
      act(() => {
        controls.setPairing({ hosts: [studio, ...arriving] })
        find(controls, arriving.map(({ name, reference }) => {
          const host = { name, reference, inbox_epoch: 3 }
          return {
            other: { ...host, contact: { state: 'in_contact' } },
            row: {
              ...laptopRows(), ...host,
              result: inboxOf(reference === peers[0].reference ? [notice, noSession] : [notice]),
              sessions: [{ session_id: SESSION_MAIN, display_number: '1' }]
            }
          }
        }))
      })
      readNow()
      await waitFor(() => expect(rows()).toHaveLength(arriving.length + 1))
      expect(pending).toHaveLength(1)
      const terminal = (row: HTMLElement) =>
        within(row.parentElement!).getByRole('button', { name: 'Open terminal' })
      const check = (row: HTMLElement, location: string, linked: boolean) => {
        const where = row.querySelector('.m-row-where')!
        expect(where.textContent).toBe(location)
        expect(row.getAttribute('aria-label')).toMatch(new RegExp(` ${location}\\.$`))
        const button = terminal(row)
        expect(button).toHaveAccessibleDescription(linked ? location : '')
        if (linked) expect(document.getElementById(button.getAttribute('aria-describedby')!)).toBe(where)
        else expect(button).not.toHaveAttribute('aria-describedby')
      }
      const withoutSession = () => {
        const row = document.querySelector(`button[data-attention="${noSession.key}"]`)!
        expect(row.parentElement!.querySelectorAll('button')).toHaveLength(1)
      }
      withoutSession()
      const [here, ...others] = rows()
      check(here, 'Studio · Session 1', false)
      const unique = others.pop()!
      check(unique, 'Office · Session 1', false)
      for (const row of others) check(row, 'A computer · Session 1', true)
      expect(new Set(others.map(row => terminal(row).getAttribute('aria-describedby'))).size).toBe(count)
      act(() => { pending[0]() })
      withoutSession()
      check(here, 'Studio 3fa9 · Session 1', true)
      for (const [index, peer] of peers.entries()) {
        check(others[index], `${peer.name} ${peer.mark.slice(0, 4)} · Session 1`, true)
      }
      check(unique, 'Office · Session 1', false)
      expect(controls.usedHosts).toEqual([])
      expect(controls.forgottenHosts).toEqual([])
      expect(controls.standings.opens).toHaveLength(0)
      expect(controls.terminalViews).toHaveLength(0)
    })
  }
})
