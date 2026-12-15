/**
 * What the mobile inbox shows, and when: every row is derived from the connection's latest state,
 * and a cache is shown only under the owner's key (KR-REQ-13.01, KR-REQ-13.02).
 *
 * The scripted host stands in for native code. A case holds the reads it needs to order and answers
 * them by index, or holds the connection's publications, so what decides each outcome is the order
 * of the calls and never the time a call takes. The cases of a loss's escalation, and the six that
 * count reads (after a numbers-only drop or a superseded reply, with a change of host during a dropped
 * read, during its retry or on its own, and under a persistent refusal), run on a clock that only the
 * test moves; the others run on the real one.
 */

import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'

import type { AttentionItem, AttentionReadResult } from '@kalareach/protocol'

import { AppProvider } from '../../src/app/state'
import { fakeHost, type FakeHostControls, type HeldReads } from '../../src/host/fake'
import type {
  ConnectionState,
  HostContact,
  HostError,
  HostInbox,
  HostPort,
  HostRow,
  OtherHost
} from '../../src/host/port'
import { receivedFailure } from '../../src/host/tauri'
import { MobileApp } from '../../src/mobile/MobileApp'

afterEach(() => {
  cleanup()
  vi.useRealTimers()
})

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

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
const LAPTOP: HostRow = {
  ...STUDIO,
  reference: 'laptop-reference',
  in_use: false,
  name: 'laptop',
  mark: '77bc-db3b-2424-b1f2'
}

const REFUSAL: HostError = receivedFailure({
  code: 'PERMISSION_DENIED',
  message: 'this device may not read this host',
  user_action: 'fix_configuration',
  retry: 'configuration_change'
})

function item(key: string, summary: string): AttentionItem {
  const now = Date.now()
  return {
    key,
    rule: 'attention.review_ready',
    source: 'semantic',
    level: 'informational',
    session_id: SESSION,
    summary,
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
    automation: null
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

/** What a pass holds of the laptop: one item named `summary`, read under `epoch` as the `serial`th read. */
function laptopRow(epoch: number, serial: number, summary: string): HostInbox {
  return {
    reference: LAPTOP.reference,
    name: 'laptop',
    inbox_epoch: epoch,
    read_serial: serial,
    read_at_ms: Date.now(),
    session_list_empty: false,
    result: inboxOf([item(`attention.review_ready|~${summary}`, summary)]),
    sessions: [{ session_id: SESSION, display_number: '7' }]
  }
}

function laptopOther(epoch: number, contact: HostContact = { state: 'in_contact' }): OtherHost {
  return { reference: LAPTOP.reference, name: 'laptop', contact, inbox_epoch: epoch }
}

interface Started {
  readonly controls: FakeHostControls
  readonly port: HostPort
}

/**
 * A phone paired with the studio, which is in use, and with the laptop. The connection's state names
 * the studio, so what the page shows of it is the state's. `others` is what a pass finds of the laptop.
 */
function start(
  others: { readonly row: HostInbox; readonly other: OtherHost } | null = {
    row: laptopRow(3, 7, 'laptop first'),
    other: laptopOther(3)
  },
  before: (controls: FakeHostControls) => void = () => undefined
): Started {
  const { port, controls } = fakeHost()
  controls.setPairing({ hosts: [STUDIO, LAPTOP] })
  controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: 'studio' })
  controls.setInboxHosts(others === null ? [] : [others.row])
  controls.setOtherHosts(others === null ? [] : [others.other])
  before(controls)
  render(
    <AppProvider port={port}>
      <MobileApp surface="ios" storage={null} />
    </AppProvider>
  )
  // The inbox opens on what waits for the person; these cases are about every kind it holds.
  act(() => {
    screen.getByRole('button', { name: 'All' }).click()
  })
  return { controls, port }
}

/**
 * The same, on a clock that only the test moves: no cadence timer fires and no time passes until the
 * test advances it, so the reads a case counts are the ones its own calls make. The first read has
 * answered when it returns.
 */
async function startOnFakeClock(...args: Parameters<typeof start>): Promise<Started> {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'Date'] })
  const started = start(...args)
  await act(async () => {
    await vi.advanceTimersByTimeAsync(0)
  })
  expect(rowsOf('studio').length).toBeGreaterThan(0)
  return started
}

function rowsOf(host: string): HTMLElement[] {
  return [...document.querySelectorAll<HTMLElement>(`[data-attention][data-host="${host}"]`)]
}

/** Has every cadence that reads while the page is shown read now. */
function readNow(): void {
  act(() => {
    document.dispatchEvent(new Event('visibilitychange'))
  })
}

/** Lets every call that is waiting on another settle, in the order the calls were made. */
async function settle(): Promise<void> {
  await act(async () => {
    for (let turn = 0; turn < 40; turn += 1) await Promise.resolve()
  })
}

async function shown(host: string): Promise<void> {
  await waitFor(() => {
    expect(rowsOf(host).length).toBeGreaterThan(0)
  })
}

function contactRows(): HTMLElement[] {
  return [...document.querySelectorAll<HTMLElement>('[data-testid="inbox-contact"]')]
}

function refusalRows(): HTMLElement[] {
  return [...document.querySelectorAll<HTMLElement>('[data-testid="inbox-refusal"]')]
}

const NOT_READ = 'The inbox could not be read'

describe('the contact rows come from the connection state', () => {
  // A choice and a forget start no loss, and a lease stop is a refusal: none is contact lost.
  it('a_choice_a_forget_and_a_lease_stop_start_no_loss_row', async () => {
    const { controls } = start()
    await shown('studio')
    const cases: readonly { readonly name: string; readonly contact: HostContact }[] = [
      { name: 'a choice', contact: { state: 'unknown' } },
      { name: 'a forget', contact: { state: 'unknown' } },
      {
        name: 'a lease stop',
        contact: { state: 'refused', refusal: REFUSAL, request: 'connection' }
      }
    ]
    for (const each of cases) {
      act(() => {
        controls.setConnected(false)
        controls.setContact(each.contact)
      })
      await settle()
      expect(contactRows().map((row) => row.getAttribute('data-host')), each.name).toEqual([])
    }
  })

  it('a_failed_read_of_the_state_claims_no_loss', async () => {
    start(null, (controls) => {
      controls.failConnectionReads('the connection cannot be read')
    })
    await settle()
    expect(contactRows()).toHaveLength(0)
    expect(document.body).not.toHaveTextContent(/out of contact/)
  })

  // The state names the host in use; a row of the others that names it as well is the same row.
  it('one_host_in_use_is_one_row', async () => {
    const { controls, port } = start()
    await shown('studio')
    const latest: ConnectionState = await port.connectionState()
    const lost: HostContact = { state: 'out_of_contact', since_ms: Date.now() - 1_000, escalates_at_ms: Date.now() + 59_000 }
    // The pairing screen already says the laptop is in use; the connection's state, which is held
    // back, still names the studio, and what the page shows is the state's.
    controls.holdPublications()
    act(() => {
      controls.setPairing({ hosts: [{ ...STUDIO, in_use: false }, { ...LAPTOP, in_use: true }] })
    })
    act(() => {
      controls.tellConnection({
        ...latest,
        revision: latest.revision + 1,
        connected: false,
        contact: lost,
        others: [{ reference: STUDIO.reference, name: 'studio', contact: lost, inbox_epoch: 1 }]
      })
    })
    await settle()
    expect(contactRows().map((row) => row.getAttribute('data-host'))).toEqual(['studio'])
  })

  it('a_lower_revision_never_replaces_a_higher_one', async () => {
    const { controls, port } = start()
    await shown('studio')
    const latest: ConnectionState = await port.connectionState()
    act(() => {
      controls.tellConnection({
        ...latest,
        revision: latest.revision - 1,
        connected: false,
        contact: { state: 'out_of_contact', since_ms: 1, escalates_at_ms: 2 }
      })
    })
    await settle()
    expect(contactRows()).toHaveLength(0)
    expect(rowsOf('studio').length).toBeGreaterThan(0)
  })

  it('a_refusal_then_a_recovery_both_apply', async () => {
    const { controls } = start(null)
    await shown('studio')
    act(() => {
      controls.setContact({ state: 'refused', refusal: REFUSAL, request: 'attention_read' })
      controls.setInboxEpoch(2)
    })
    await waitFor(() => {
      expect(refusalRows().map((row) => row.getAttribute('data-host'))).toEqual(['studio'])
    })
    act(() => {
      controls.setContact(null)
      controls.setInboxEpoch(3)
    })
    await waitFor(() => {
      expect(refusalRows()).toHaveLength(0)
    })
    await shown('studio')
  })
})

describe('what the host in use shows is stored and shown under the owner’s key', () => {
  it('refreshes the waiting card and badge before the next poll when session numbers fail last', async () => {
    const { controls, port } = await startOnFakeClock(null, (host) => {
      host.reachAsPairedDevice()
      host.records.raiseAgentWaiting(SESSION, 'prompt', 'Claude Code needs you')
    })
    const epoch = (await port.connectionState()).inbox_epoch
    const badge = () => document.querySelector('.m-tab-badge')?.textContent
    const before = badge()
    expect(before).toBeTruthy()
    expect(screen.getByTestId('needs-you-agent-card')).toHaveTextContent(/Session \d/)

    const numbers = controls.hold('sessionNumbers')
    controls.failSessionListsByVersion('newer')
    readNow()
    await settle()
    expect(numbers.count).toBe(1)

    // An unread reply advances the epoch. Only a fresh inbox can restore the card.
    const inbox = controls.hold('attentionRead')
    act(() => {
      controls.setUnreadContact('newer')
      controls.setInboxEpoch(epoch + 1)
      numbers.release()
    })
    await settle()
    expect(rowsOf('studio')).toHaveLength(0)
    expect(badge()).toBeUndefined()
    expect(inbox.count, 'refresh before the next poll').toBe(1)
    act(() => inbox.release())
    await settle()
    expect(screen.getByTestId('inbox-unread')).toHaveAttribute('data-host', 'studio')
    expect(screen.getByTestId('needs-you-agent-card')).toHaveTextContent('A session')
    expect(badge()).toBe(before)
  })

  it('a_refusal_hides_the_host_in_uses_items_counts_and_notes_in_every_filter', async () => {
    const { controls } = start(null)
    await shown('studio')
    act(() => {
      controls.setContact({ state: 'refused', refusal: REFUSAL, request: 'attention_read' })
      controls.setInboxEpoch(2)
    })
    await waitFor(() => {
      expect(refusalRows()).toHaveLength(1)
    })
    const filters = [...document.querySelectorAll<HTMLButtonElement>('.m-filters button')]
    expect(filters.length).toBeGreaterThan(1)
    for (const filter of filters) {
      act(() => {
        filter.click()
      })
      await settle()
      expect(rowsOf('studio'), filter.textContent ?? '').toHaveLength(0)
      expect(refusalRows(), filter.textContent ?? '').toHaveLength(1)
      expect(screen.queryByTestId('inbox-notes')).toBeNull()
      expect(filter.textContent ?? '').not.toMatch(/\(\d+\)/)
    }
  })

  // A read answers with the key it began under: one that ends after a refusal moved the epoch is
  // another epoch's and shows nothing.
  it('a_read_that_ends_after_the_refusal_restores_nothing', async () => {
    const { controls } = start(null)
    await shown('studio')
    const held = controls.hold('attentionRead')
    const first = held.count
    readNow()
    await settle()
    expect(held.count).toBe(first + 1)
    act(() => {
      controls.setContact({ state: 'refused', refusal: REFUSAL, request: 'attention_read' })
      controls.setInboxEpoch(2)
    })
    await settle()
    act(() => {
      held.answer(first)
    })
    await settle()
    expect(rowsOf('studio')).toHaveLength(0)
    expect(refusalRows()).toHaveLength(1)
  })

  it('a_read_that_began_before_a_refusal_and_ends_after_its_recovery_shows_nothing', async () => {
    const { controls } = start(null)
    await shown('studio')
    const held = controls.hold('attentionRead')
    const first = held.count
    readNow()
    await settle()
    act(() => {
      controls.setContact({ state: 'refused', refusal: REFUSAL, request: 'attention_read' })
      controls.setInboxEpoch(2)
    })
    await settle()
    act(() => {
      controls.setContact(null)
    })
    await settle()
    act(() => {
      held.answer(first)
    })
    await settle()
    expect(refusalRows()).toHaveLength(0)
    expect(rowsOf('studio')).toHaveLength(0)
  })

  // The host B is chosen and its publication is held: a read made then is answered under B's key, and
  // the page, which still holds A, files nothing of it under A. It reads again once B is applied.
  it('a_read_of_b_completed_while_b_is_unpublished_is_not_filed_under_a', async () => {
    const { controls } = start(null)
    await shown('studio')
    const release = controls.holdPublications()
    act(() => {
      controls.setPairing({ hosts: [{ ...STUDIO, in_use: false }, { ...LAPTOP, in_use: true }] })
    })
    readNow()
    await settle()
    expect(rowsOf('laptop')).toHaveLength(0)
    expect(rowsOf('studio').length).toBeGreaterThan(0)
    act(() => {
      release()
    })
    await shown('laptop')
    expect(rowsOf('studio')).toHaveLength(0)
  })

  it('a_page_of_the_read_with_another_key_discards_the_whole_read', async () => {
    const { controls } = start(null)
    await shown('studio')
    controls.pageInboxBy(1)
    const held = controls.hold('attentionRead')
    const first = held.count
    readNow()
    await settle()
    expect(held.count).toBe(first + 1)
    act(() => {
      held.answer(first)
      // The next page is asked after the first is answered, and the epoch moves before it is.
      controls.setInboxEpoch(2)
    })
    await settle()
    expect(held.count).toBeGreaterThan(first + 1)
    act(() => {
      held.answer(first + 1)
    })
    await settle()
    expect(screen.queryByText(NOT_READ)).toBeNull()
    expect(rowsOf('studio')).toHaveLength(0)
  })

  it('the_numbers_and_the_date_follow_the_same_key_but_a_failed_numbers_read_leaves_the_inbox', async () => {
    let numbers: HeldReads | null = null
    const { controls } = start(null, (scripted) => {
      numbers = scripted.hold('sessionNumbers')
    })
    await shown('studio')
    // The numbers of the first read are held; a reconnection moves the connection's number, so the
    // answer they make is under a key that is no longer the connection's.
    act(() => {
      controls.replaceConnection()
    })
    await settle()
    act(() => {
      numbers?.answer(0)
    })
    await settle()
    const row = rowsOf('studio')[0]
    expect(row).toHaveTextContent('A session')
    expect(row).not.toHaveTextContent(/Session \d/)
  })

  // A numbers read that fails leaves the inbox and clears the numbers the rows were drawn with, so
  // they say "A session" and never the number of an earlier read.
  it('a_failed_numbers_read_after_a_successful_one_clears_the_numbers', async () => {
    const { controls } = start(null)
    await waitFor(() => {
      expect(rowsOf('studio')[0]).toHaveTextContent(/Session \d/)
    })
    controls.failNextSessionList('the host could not list its sessions')
    readNow()
    await waitFor(() => {
      expect(rowsOf('studio')[0]).toHaveTextContent('A session')
    })
    expect(rowsOf('studio')[0]).not.toHaveTextContent(/Session \d/)
    expect(screen.queryByText(NOT_READ)).toBeNull()
  })

  // A numbers read that is dropped, under another key than the connection's, is a drop like the
  // inbox's: one new read follows and a second drop waits for the cadence.
  it('a_numbers_only_drop_makes_one_new_read_and_then_waits_for_the_cadence', async () => {
    const { controls } = await startOnFakeClock(null)
    const numbers = controls.hold('sessionNumbers')
    const first = numbers.count
    readNow()
    await settle()
    expect(numbers.count).toBe(first + 1)
    // The epoch moves with no trigger, so the answer the read makes is under a key that is gone.
    act(() => {
      controls.setInboxEpoch(2)
    })
    await settle()
    act(() => {
      numbers.answer(first)
    })
    await settle()
    expect(numbers.count).toBe(first + 2)
    act(() => {
      controls.setInboxEpoch(3)
    })
    await settle()
    act(() => {
      numbers.answer(first + 1)
    })
    await settle()
    expect(numbers.count).toBe(first + 2)
    readNow()
    await settle()
    expect(numbers.count).toBe(first + 3)
  })

  it('a_superseded_reply_makes_one_new_read_and_then_waits_for_the_cadence', async () => {
    const { controls } = await startOnFakeClock(null)
    controls.supersedeNextInboxReads(2)
    const held = controls.hold('attentionRead')
    const first = held.count
    readNow()
    await settle()
    act(() => {
      held.answer(first)
    })
    await settle()
    // One read follows the one that was superseded; the second supersession starts none.
    expect(held.count).toBe(first + 2)
    act(() => {
      held.answer(first + 1)
    })
    await settle()
    expect(held.count).toBe(first + 2)
    expect(screen.queryByText(NOT_READ)).toBeNull()
    readNow()
    await settle()
    expect(held.count).toBe(first + 3)
  })

  // A change of host that comes while a read is on its way asks for a read of its own. The one new
  // read that follows a dropped answer is that read, so two drops across the change make two reads.
  it('a_change_of_host_during_a_dropped_read_is_read_by_the_retry_and_not_again', async () => {
    const { controls } = await startOnFakeClock(null)
    controls.supersedeNextInboxReads(2)
    const held = controls.hold('attentionRead')
    const first = held.count
    readNow()
    await settle()
    expect(held.count).toBe(first + 1)
    act(() => {
      controls.setPairing({ hosts: [{ ...STUDIO, in_use: false }, { ...LAPTOP, in_use: true }] })
    })
    await settle()
    // The change asks for no read while one is on its way.
    expect(held.count).toBe(first + 1)
    act(() => {
      held.answer(first)
    })
    await settle()
    expect(held.count).toBe(first + 2)
    act(() => {
      held.answer(first + 1)
    })
    await settle()
    expect(held.count).toBe(first + 2)
  })

  // The retry covers the change that came before it began and no later one.
  it('a_change_of_host_during_the_retry_still_makes_a_read_of_its_own', async () => {
    const { controls } = await startOnFakeClock(null)
    controls.supersedeNextInboxReads(1)
    const held = controls.hold('attentionRead')
    const first = held.count
    readNow()
    await settle()
    act(() => {
      held.answer(first)
    })
    await settle()
    expect(held.count).toBe(first + 2)
    act(() => {
      controls.setPairing({ hosts: [{ ...STUDIO, in_use: false }, { ...LAPTOP, in_use: true }] })
    })
    await settle()
    expect(held.count).toBe(first + 2)
    act(() => {
      held.answer(first + 1)
    })
    await settle()
    expect(held.count).toBe(first + 3)
  })

  // The numbers of an epoch are not the numbers of the next: a replacement moves it, the inbox is
  // read again, and the numbers' read has not answered, so the rows say "A session".
  it('a_replacement_leaves_the_old_numbers_unshown_while_the_new_numbers_are_unread', async () => {
    const { controls } = start(null)
    await waitFor(() => {
      expect(rowsOf('studio')[0]).toHaveTextContent(/Session \d/)
    })
    controls.hold('sessionNumbers')
    act(() => {
      controls.setInboxEpoch(2)
      controls.replaceConnection()
    })
    await shown('studio')
    expect(rowsOf('studio')[0]).toHaveTextContent('A session')
  })

  it('a_change_of_host_starts_a_read_at_once', async () => {
    const { controls } = await startOnFakeClock(null)
    const held = controls.hold('attentionRead')
    const first = held.count
    act(() => {
      controls.setPairing({ hosts: [{ ...STUDIO, in_use: false }, { ...LAPTOP, in_use: true }] })
    })
    await settle()
    expect(held.count).toBe(first + 1)
  })

  it('a_reconnection_keeps_the_items_and_a_replacement_hides_them', async () => {
    const { controls } = start(null)
    await shown('studio')
    // Reads that begin from here on are held, so only what the page stored is on show.
    controls.hold('attentionRead')
    act(() => {
      controls.replaceConnection()
    })
    await settle()
    expect(rowsOf('studio').length).toBeGreaterThan(0)
    act(() => {
      controls.setInboxEpoch(2)
    })
    await settle()
    expect(rowsOf('studio')).toHaveLength(0)
  })

  // A refusal costs one read for each cadence and no more: it moves no trigger.
  it('a_persistent_refusal_costs_one_read_per_cadence_and_no_more', async () => {
    const { controls } = await startOnFakeClock(null)
    const held: HeldReads = controls.hold('attentionRead')
    const first = held.count
    act(() => {
      controls.setContact({ state: 'refused', refusal: REFUSAL, request: 'attention_read' })
      controls.setInboxEpoch(2)
    })
    await settle()
    act(() => {
      controls.setInboxEpoch(3)
    })
    await settle()
    expect(held.count).toBe(first)
    readNow()
    await settle()
    expect(held.count).toBe(first + 1)
  })
})

describe('what another host shows is cached by epoch and serial', () => {
  it('keeps a waiting item without announcing it again when the session list becomes unknown', async () => {
    const { controls } = await startOnFakeClock(null)
    const turn = item('attention.review_ready|~shared', 'Codex finished a turn')
    const laptop: HostInbox = {
      ...laptopRow(3, 7, 'turn'), result: inboxOf([turn]), sessions: [], session_list_empty: true
    }
    const badge = () => Number(document.querySelector('.m-tab-badge')?.textContent)
    const before = badge()
    const visit = async (row: HostInbox) => {
      act(() => {
        controls.setInboxHosts([row])
        controls.setOtherHosts([laptopOther(3)])
      })
      readNow()
      await settle()
    }
    const announcement = () => {
      const lines = document.querySelectorAll('[data-announcements][aria-live="polite"] > p')
      return [...lines].filter((line) => line.textContent === 'Something new needs you.')
    }
    await visit(laptop)
    expect(announcement()).toHaveLength(1)
    const first = announcement()[0]
    expect(badge()).toBe(before + 1)
    // An incomplete visit returns serial 7. A refused list can accompany a new inbox at serial 8.
    for (const serial of [7, 8]) {
      await visit({ ...laptop, read_serial: serial, session_list_empty: false })
      expect(rowsOf('laptop')).toHaveLength(1)
      expect(rowsOf('laptop')[0]).toHaveAttribute('data-attention', turn.key)
      expect(badge()).toBe(before + 1)
      expect(announcement()).toHaveLength(1)
      expect(announcement()[0]).toBe(first)
    }
  })

  it('announces a new turn but stays silent when the same turn returns after an unread reply', async () => {
    const { controls } = await startOnFakeClock(null)
    const turn = item('attention.review_ready|~shared', 'Codex finished a turn')
    // The usual text queries omit the live region to avoid counting visible words twice.
    const announcement = () => {
      const paragraphs = document.querySelectorAll('[data-announcements][aria-live="polite"] > p')
      const matches = [...paragraphs].filter((node) => node.textContent === 'Something new needs you.')
      expect(matches).toHaveLength(1)
      return matches[0]
    }
    const visit = async (row: HostInbox, contact: HostContact) => {
      act(() => {
        controls.setOtherHosts([laptopOther(row.inbox_epoch, contact)])
        controls.setInboxHosts([row])
      })
      readNow()
      await settle()
    }

    const laptop = { ...laptopRow(3, 7, 'turn'), result: inboxOf([turn]) }
    await visit(laptop, { state: 'in_contact' })
    const first = announcement()
    await visit({
      ...laptop, inbox_epoch: 4, read_serial: null, read_at_ms: null, result: null, sessions: []
    }, { state: 'unread' })
    expect(rowsOf('laptop')).toHaveLength(0)
    expect(announcement()).toBe(first)

    // The studio reuses the laptop's key and session while the laptop is unread.
    controls.records.raiseFinishedTurn(SESSION, 'shared', 'Codex finished a turn')
    readNow()
    await settle()
    const studio = announcement()
    expect(studio).not.toBe(first)

    const recovered = { ...laptop, inbox_epoch: 4, read_serial: 8 }
    await visit(recovered, { state: 'in_contact' })
    expect(rowsOf('laptop')).toHaveLength(1)
    // Each announcement replaces its live paragraph, even when the words are the same.
    expect(announcement(), 'the recovered turn was already announced').toBe(studio)

    const next = { ...turn, key: 'attention.review_ready|~next' }
    await visit({ ...recovered, read_serial: 9, result: inboxOf([next]) }, { state: 'in_contact' })
    expect(rowsOf('laptop')[0]).toHaveAttribute('data-attention', next.key)
    expect(announcement()).not.toBe(studio)
  })

  it('keeps one turn per computer when a late wait returns after a switch', async () => {
    const { controls } = await startOnFakeClock(null)
    const badge = () => Number(document.querySelector('.m-tab-badge')?.textContent)
    const before = badge()
    const { records } = controls
    records.raiseAgentWaiting(SESSION, 'late', 'Claude Code needs you')
    const held = controls.hold('attentionRead')
    readNow()
    await settle()
    expect(held.count).toBe(1)

    // The switch leaves a read of the studio in flight. Its next visit spans two versions of
    // the same turn. Revision numbers on a device with limited history have no numeric order.
    const { key, revision } = records.attentionItem('attention.agent_waiting')
    records.attentionAcknowledge({ items: [{ key, revision }] })
    const turn = records.attentionItem('attention.review_ready')
    const studio: OtherHost = {
      reference: STUDIO.reference, name: 'studio', inbox_epoch: 4, contact: { state: 'in_contact' }
    }
    act(() => {
      controls.setInboxHosts([
        {
          ...studio,
          read_serial: 8,
          read_at_ms: Date.now(),
          session_list_empty: false,
          sessions: [{ session_id: SESSION, display_number: '7' }],
          result: inboxOf([
            { ...turn, revision: '90', summary: 'Earlier work' },
            { ...turn, revision: '2', summary: 'Latest work' }
          ])
        }
      ])
      controls.setOtherHosts([studio])
      controls.setPairing({ hosts: [{ ...STUDIO, in_use: false }, { ...LAPTOP, in_use: true }] })
    })
    await settle()
    act(() => held.answer(0))
    await settle()
    expect(held.count).toBe(2)
    expect(rowsOf('laptop')).toHaveLength(0)
    expect(screen.queryByTestId('needs-you-agent-card')).toBeNull()
    const titles = rowsOf('studio').map((card) => within(card).getByRole('heading').textContent)
    expect({ titles, badge: badge() }, 'only the latest studio turn after the switch').toEqual({
      titles: ['Latest work'], badge: 1
    })

    // The laptop has a turn with the same key and session. Both computers count.
    act(() => held.release())
    await settle()
    expect(rowsOf('laptop').filter((row) => row.dataset.attention === turn.key)).toHaveLength(1)
    expect(rowsOf('studio')).toHaveLength(1)
    expect(badge()).toBe(before + 1)
  })

  it('a_refused_other_host_shows_no_cached_items', async () => {
    const { controls } = start()
    await shown('laptop')
    act(() => {
      // The visit before the refusal answers again after it: its row is of the epoch it was read under.
      controls.setOtherHosts([laptopOther(4, { state: 'refused', refusal: REFUSAL, request: 'attention_read' })])
    })
    await waitFor(() => {
      expect(refusalRows().map((row) => row.getAttribute('data-host'))).toEqual(['laptop'])
    })
    readNow()
    await settle()
    expect(rowsOf('laptop')).toHaveLength(0)
  })

  // A cache is shown only while the state gives the host the epoch it was read under: the state moved
  // to another, and no pass has read the host since.
  it('a_cache_of_another_epoch_than_the_hosts_shows_nothing', async () => {
    const { controls } = start()
    await shown('laptop')
    act(() => {
      controls.setOtherHosts([laptopOther(5)])
    })
    await settle()
    expect(rowsOf('laptop')).toHaveLength(0)
    act(() => {
      controls.setOtherHosts([laptopOther(3)])
    })
    await shown('laptop')
  })

  it('a_forgotten_host_leaves_no_cache_after_a_repair', async () => {
    const { controls } = start()
    await shown('laptop')
    const release = controls.holdInboxHosts()
    act(() => {
      controls.setPairing({ hosts: [STUDIO] })
    })
    await waitFor(() => {
      expect(rowsOf('laptop')).toHaveLength(0)
    })
    act(() => {
      controls.setPairing({ hosts: [STUDIO, LAPTOP] })
      controls.setOtherHosts([laptopOther(3)])
    })
    await settle()
    // The host is paired again, at the epoch the old cache was read under, and no pass has read it:
    // nothing of the earlier pairing is shown.
    expect(rowsOf('laptop')).toHaveLength(0)
    release()
  })

  it('an_omitted_host_that_stays_paired_keeps_its_cache_while_its_epoch_holds', async () => {
    const { controls } = start()
    await shown('laptop')
    act(() => {
      controls.setInboxHosts([])
    })
    readNow()
    await settle()
    expect(rowsOf('laptop')).toHaveLength(1)
  })

  it('an_older_read_row_never_replaces_a_newer_cache', async () => {
    const { controls } = start({ row: laptopRow(3, 9, 'newer'), other: laptopOther(3) })
    await waitFor(() => {
      expect(rowsOf('laptop')[0]).toHaveTextContent('newer')
    })
    act(() => {
      controls.setInboxHosts([laptopRow(3, 7, 'older')])
    })
    readNow()
    await settle()
    expect(rowsOf('laptop')[0]).toHaveTextContent('newer')
    act(() => {
      controls.setInboxHosts([laptopRow(3, 10, 'newest')])
    })
    readNow()
    await waitFor(() => {
      expect(rowsOf('laptop')[0]).toHaveTextContent('newest')
    })
  })

  // The serial is the owner's and counts up across pairings, so a real new pairing's first read is above
  // an old cache's. The case gives it a lower one all the same, so that only the epoch rule (another
  // epoch replaces the cache whatever its serial) can put it in place.
  it('a_new_pairings_first_read_replaces_an_old_cache_of_another_epoch', async () => {
    const { controls } = start({ row: laptopRow(3, 90, 'old pairing'), other: laptopOther(3) })
    await waitFor(() => {
      expect(rowsOf('laptop')[0]).toHaveTextContent('old pairing')
    })
    act(() => {
      controls.setOtherHosts([laptopOther(5)])
      controls.setInboxHosts([laptopRow(5, 2, 'new pairing')])
    })
    readNow()
    await waitFor(() => {
      expect(rowsOf('laptop')[0]).toHaveTextContent('new pairing')
    })
    expect(rowsOf('laptop')).toHaveLength(1)
  })
})

describe('the escalation of a loss', () => {
  // The other host is out of contact since 2,500 ms before the page opens, and the loss reaches its
  // next level 60,000 ms after it began: the mark appears at that instant, not before.
  it('the_urgent_mark_appears_at_the_escalation_instant', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'Date'] })
    const opened = Date.now()
    const since = opened - 2_500
    const lost = laptopOther(3, { state: 'out_of_contact', since_ms: since, escalates_at_ms: since + 60_000 })
    const { controls } = start({ row: laptopRow(3, 7, 'laptop first'), other: lost })
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0)
    })
    expect(rowsOf('laptop').length).toBeGreaterThan(0)
    expect(contactRows()).toHaveLength(1)
    // Every read from here on is held, so only the clock moves the row.
    controls.hold('attentionRead')
    controls.hold('sessionNumbers')
    controls.holdInboxHosts()
    expect(contactRows()[0]).toHaveAttribute('data-level', 'notable')
    expect(within(contactRows()[0]).queryByText('Urgent')).toBeNull()
    await act(async () => {
      await vi.advanceTimersByTimeAsync(57_499)
    })
    expect(within(contactRows()[0]).queryByText('Urgent')).toBeNull()
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1)
    })
    expect(Date.now()).toBe(opened + 57_500)
    expect(contactRows()[0]).toHaveAttribute('data-level', 'urgent')
    expect(within(contactRows()[0]).getByText('Urgent')).toBeInTheDocument()
    expect(contactRows()[0]).toHaveTextContent(/laptop is out of contact/)
  })

  // The host in use is told out of contact after the instant its loss reaches its next level, while
  // every read is held: the clock has no timer to wait for, so the state itself moves it.
  it('a_loss_told_after_its_instant_is_urgent_at_once', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'Date'] })
    const { controls } = start(null)
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0)
    })
    expect(rowsOf('studio').length).toBeGreaterThan(0)
    // Every read from here on is held, so only the state and the clock move the page.
    controls.hold('attentionRead')
    controls.hold('sessionNumbers')
    controls.holdInboxHosts()
    await act(async () => {
      await vi.advanceTimersByTimeAsync(10_000)
    })
    const since = Date.now() - 61_000
    act(() => {
      controls.setContact({ state: 'out_of_contact', since_ms: since, escalates_at_ms: since + 60_000 })
    })
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0)
    })
    expect(contactRows()).toHaveLength(1)
    expect(contactRows()[0]).toHaveAttribute('data-level', 'urgent')
    expect(within(contactRows()[0]).getByText('Urgent')).toBeInTheDocument()
  })
})
