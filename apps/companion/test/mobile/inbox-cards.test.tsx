/**
 * The place "Needs you": what waits for the person is drawn as cards that answer nothing, a host
 * that cannot be reached is never drawn as a failure, and the list says only what the host's own
 * summaries say (KR-REQ-13.01, KR-REQ-13.02).
 */

import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it, vi } from 'vitest'

import type { AttentionItem } from '@kalareach/protocol'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import type { ConfirmationRequest, ConnectionState, HostContact, HostPort, HostRow } from '../../src/host/port'
import { kindOf } from '../../src/model/attention'
import { MobileApp } from '../../src/mobile/MobileApp'
import { Inbox } from './with-reader'
import { KeptAnswers } from '../../src/views/Questions'
import { stoodStill } from '../answers-stood-still'

afterEach(() => {
  cleanup()
})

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

/** The port with its inbox read changed by `change`, as a host that held other items would answer. */
function withItems(
  port: HostPort,
  change: (items: AttentionItem[]) => AttentionItem[]
): HostPort {
  const read = port.attentionRead.bind(port)
  return {
    ...port,
    attentionRead: async (params) => {
      const answered = await read(params)
      return { key: answered.key, value: { ...answered.value, items: change([...answered.value.items]) } }
    }
  }
}

/** The first item the host raised for a decision, raised again under `key`. */
function again(items: readonly AttentionItem[], key: string): AttentionItem {
  const first = items.find((each) => each.rule === 'attention.pending_approval')
  if (first === undefined) throw new Error('the scripted host holds no approval item')
  return { ...first, key }
}

describe('what waits for the person is drawn as cards that answer nothing', () => {
  it('draws_each_waiting_item_with_one_control_and_no_answer_control_in_the_list', async () => {
    // A paired device is served the host's own words for an approval and no item text.
    const { port, controls } = fakeHost()
    controls.reachAsPairedDevice()
    render(
      <AppProvider port={port}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    const list = await screen.findByTestId('needs-you-list')
    const cards = within(list).getAllByTestId('needs-you-card')
    expect(cards.length).toBeGreaterThan(0)
    for (const card of cards) {
      const controls = within(card).getAllByRole('button')
      expect(controls).toHaveLength(1)
      expect(controls[0]).toHaveAttribute('data-review')
      expect(controls[0]).toHaveTextContent('Review')
    }
    // An approval says what the host says of it, as it arrives; what the request holds is read in
    // the sheet, and the card makes no claim of its own about it.
    const approval = cards.find((card) => card.getAttribute('data-rule') === 'attention.pending_approval')
    expect(approval?.querySelector('.nu-title')?.textContent, 'what is asked is the title').toBe(
      'An approval is waiting for you'
    )
    // The first card of the place has the filled action; any other card has the tonal one.
    const filled = approval?.closest('li') === list.firstElementChild
    expect(
      Array.from(approval?.children ?? []).map((each) => each.className),
      'the title and its age, one quiet line, then the card’s one action'
    ).toEqual(['nu-head', 'nu-who', filled ? 'btn btn-primary nu-review' : 'btn nu-tonal nu-review'])
    expect(approval?.querySelector('pre, code')).toBeNull()
    // Nothing in the list decides, answers or sends.
    expect(within(list).queryByRole('button', { name: /^(Allow|Deny|Send)/ })).toBeNull()
    // The only other controls are the way to a terminal and the quiet Dismiss, on the card of a turn
    // that an agent finished.
    expect(
      list.querySelectorAll('button:not([data-review]):not([data-open-terminal]):not([data-dismiss])')
    ).toHaveLength(0)
    for (const other of list.querySelectorAll('[data-open-terminal], [data-dismiss]')) {
      expect(other.closest('[data-testid="needs-you-finished-card"]')).not.toBeNull()
    }
    expect(list.querySelector('textarea, input')).toBeNull()
  })

  it('opens_the_sheet_from_a_tap_anywhere_on_the_card', async () => {
    const { port } = fakeHost()
    render(
      <AppProvider port={port}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    const [card] = await screen.findAllByTestId('needs-you-card')
    const title = card.querySelector('.nu-title')
    expect(title).not.toBeNull()
    await userEvent.click(title as HTMLElement)
    expect(await screen.findByTestId('sheet')).toBeInTheDocument()
  })

  it('draws_three_or_more_waiting_items_as_a_first_card_and_one_line_each_for_the_rest', async () => {
    const { port } = fakeHost()
    const crowded = withItems(port, (items) => [
      ...items,
      again(items, 'attention.pending_approval|~third'),
      again(items, 'attention.pending_approval|~fourth')
    ])
    render(
      <AppProvider port={crowded}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    const list = await screen.findByTestId('needs-you-list')
    await waitFor(() => {
      expect(within(list).getAllByTestId('needs-you-line').length).toBeGreaterThanOrEqual(3)
    })
    // The first waiting item is still a card, so that the next thing to do has its filled action.
    expect(within(list).getAllByTestId('needs-you-card')).toHaveLength(1)
    expect(list.firstElementChild?.querySelector('[data-testid="needs-you-card"]')).not.toBeNull()
    for (const line of within(list).getAllByTestId('needs-you-line')) {
      expect(line).toHaveAttribute('data-review')
    }
  })

  it('says_in_one_calm_line_that_nothing_waits_and_points_to_the_sessions', async () => {
    const { port, controls } = fakeHost()
    // The owner's visit has read the list of hosts, and nothing waits to be confirmed.
    controls.setConfirmations({ ceremony: 'touch_id', requests: [], hosts_known: true })
    const empty = withItems(port, () => [])
    const onOpenSessions = vi.fn()
    render(
      <AppProvider port={empty}>
        <Inbox surface="ios" place={{ tab: 'attention' }} onVisitAgent={null} onOpenSession={() => undefined} onOpenSessions={onOpenSessions} />
      </AppProvider>
    )
    expect(await screen.findByText('Nothing needs you.')).toBeInTheDocument()
    expect(screen.queryByTestId('needs-you-card')).toBeNull()
    await userEvent.click(screen.getByRole('button', { name: 'Open sessions' }))
    expect(onOpenSessions).toHaveBeenCalledTimes(1)
  })

  it('keeps_every_other_kind_in_all_in_its_own_words', async () => {
    const { port } = fakeHost()
    render(
      <AppProvider port={port}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    await screen.findByTestId('needs-you-list')
    // A failed action needs the person, so it stands under the chip that lists what needs them.
    const needing = document.querySelector('[data-kind="failed_action"]')
    expect(needing).not.toBeNull()
    expect(needing).toHaveTextContent('Did not finish')
    await userEvent.click(screen.getByRole('button', { name: 'All' }))
    const failed = document.querySelector('[data-kind="failed_action"]')
    expect(failed).not.toBeNull()
    expect(failed).toHaveTextContent('Did not finish')
  })
})

describe('a host that cannot be reached', () => {
  it('out_of_contact_is_never_drawn_as_failed', async () => {
    const { port, controls } = fakeHost()
    controls.setPairing({ hosts: [STUDIO] })
    controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: 'studio' })
    controls.setInboxHosts([])
    controls.setOtherHosts([])
    // The host holds no failed action of its own, so a failed item that stands could only be the loss.
    render(
      <AppProvider port={withItems(port, (items) => items.filter((each) => kindOf(each) !== 'failed_action'))}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    await screen.findByTestId('needs-you-list')
    const latest: ConnectionState = await port.connectionState()
    const lost: HostContact = {
      state: 'out_of_contact',
      since_ms: Date.now() - 60_000,
      escalates_at_ms: Date.now() + 3_600_000
    }
    act(() => {
      controls.tellConnection({ ...latest, revision: latest.revision + 1, connected: false, contact: lost })
    })
    // It is told in the view the person opens on, where what waits is.
    const contact = await screen.findByTestId('inbox-contact')
    expect(contact.getAttribute('data-kind')).toBe('disconnected')
    expect(contact.getAttribute('data-tone')).toBe('muted')
    expect(contact).toHaveTextContent('studio is out of contact')
    expect(contact).toHaveTextContent('may still be running')
    expect(contact.textContent?.toLowerCase()).not.toMatch(/failed|stuck|crashed|hung/)
    expect(document.querySelector('[data-kind="failed_action"]')).toBeNull()

    // After the time at which the loss reaches its next level it is more urgent, and still no failure.
    act(() => {
      controls.tellConnection({
        ...latest,
        revision: latest.revision + 2,
        connected: false,
        contact: { ...lost, escalates_at_ms: Date.now() - 1_000 }
      })
    })
    await waitFor(() => {
      expect(screen.getByTestId('inbox-contact')).toHaveAttribute('data-level', 'urgent')
    })
    const urgent = screen.getByTestId('inbox-contact')
    expect(within(urgent).getByText('Urgent')).toBeInTheDocument()
    expect(urgent.querySelector('.badge.danger')).toBeNull()
    expect(urgent).toHaveAttribute('data-tone', 'muted')
  })

  it('says_nothing_needs_you_only_where_no_computer_is_out_of_contact_or_refusing', async () => {
    const { port, controls } = fakeHost()
    // The owner's visit has read the list of hosts, and nothing waits to be confirmed.
    controls.setConfirmations({ ceremony: 'touch_id', requests: [], hosts_known: true })
    controls.setPairing({ hosts: [STUDIO] })
    controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: 'studio' })
    controls.setInboxHosts([])
    controls.setOtherHosts([])
    render(
      <AppProvider port={withItems(port, () => [])}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    expect(await screen.findByText('Nothing needs you.')).toBeInTheDocument()
    const latest: ConnectionState = await port.connectionState()
    act(() => {
      controls.tellConnection({
        ...latest,
        revision: latest.revision + 1,
        connected: false,
        contact: { state: 'out_of_contact', since_ms: Date.now() - 60_000, escalates_at_ms: Date.now() + 3_600_000 }
      })
    })
    await screen.findByTestId('inbox-contact')
    expect(screen.queryByText('Nothing needs you.')).toBeNull()
  })

  it('does_not_say_nothing_needs_you_under_the_banner_of_a_read_that_failed', async () => {
    const { port, controls } = fakeHost()
    // The owner's visit has read the list of hosts, and nothing waits to be confirmed.
    controls.setConfirmations({ ceremony: 'touch_id', requests: [], hosts_known: true })
    const empty = withItems(port, () => [])
    const readEmpty = empty.attentionRead.bind(empty)
    let failing = false
    // The read fails, and the phone keeps the older list, which was empty.
    const flaky: HostPort = {
      ...empty,
      attentionRead: async (params) => {
        if (failing) throw new Error('the connection to the host was lost')
        return readEmpty(params)
      }
    }
    render(
      <AppProvider port={flaky}>
        <Inbox surface="ios" place={{ tab: 'attention' }} onVisitAgent={null} onOpenSession={() => undefined} />
      </AppProvider>
    )
    expect(await screen.findByText('Nothing needs you.')).toBeInTheDocument()
    failing = true
    act(() => {
      document.dispatchEvent(new Event('visibilitychange'))
    })
    await screen.findByText('The inbox could not be read')
    expect(screen.queryByText('Nothing needs you.')).toBeNull()
  })
})

describe('what the list says of a running session', () => {
  /** The port with every session live, and busy where `busy` says so. */
  function summarised(port: HostPort, busy: (sessionId: string) => boolean): HostPort {
    const listed = port.sessionNumbers.bind(port)
    return {
      ...port,
      sessionNumbers: async () => {
        const answered = await listed()
        return {
          key: answered.key,
          value: {
            ...answered.value,
            sessions: answered.value.sessions.map((session) => ({
              ...session,
              state: 'live' as const,
              application_state: busy(session.session_id) ? ('agent_busy' as const) : ('shell_ready' as const)
            }))
          }
        }
      }
    }
  }

  it('shows_working_only_where_the_summary_says_an_agent_is_busy', async () => {
    const { port, controls } = fakeHost()
    // The sessions that a card tells of are not told again as working.
    const waits = new Set([
      controls.records.attentionItem('attention.pending_approval').session_id,
      controls.records.attentionItem('attention.pending_input').session_id
    ])
    const free = (await port.sessionNumbers()).value.sessions.find((each) => !waits.has(each.session_id))
    expect(free).toBeDefined()
    render(
      <AppProvider port={summarised(port, (sessionId) => sessionId === free?.session_id)}>
        <Inbox surface="ios" place={{ tab: 'attention' }} onVisitAgent={null} onOpenSession={() => undefined} />
      </AppProvider>
    )
    const working = await screen.findByTestId('needs-you-working')
    expect(within(working).getAllByRole('button')).toHaveLength(1)
    // One session carries the word, beside the heading that names the part.
    expect(working.querySelectorAll('.nu-pill')).toHaveLength(1)
    expect(working.querySelector('.nu-pill')).toHaveTextContent('Working')
  })

  it('does_not_tell_a_session_that_waits_as_working_nor_any_while_the_computer_is_out_of_contact', async () => {
    const { port, controls } = fakeHost()
    controls.setPairing({ hosts: [STUDIO] })
    controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: 'studio' })
    controls.setInboxHosts([])
    controls.setOtherHosts([])
    const waits = new Set([
      controls.records.attentionItem('attention.pending_approval').session_id,
      controls.records.attentionItem('attention.pending_input').session_id
    ])
    const sessions = (await port.sessionNumbers()).value.sessions
    const free = sessions.find((each) => !waits.has(each.session_id))
    expect(free).toBeDefined()
    // Every session is busy by its summary: only the one that nothing waits on is told as working.
    render(
      <AppProvider port={summarised(port, () => true)}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    const working = await screen.findByTestId('needs-you-working')
    const told = [...working.querySelectorAll('[data-session]')].map((each) => each.getAttribute('data-session'))
    expect(told).toEqual(sessions.filter((each) => !waits.has(each.session_id)).map((each) => each.session_id))

    // What the computer in use was last read to say is not "working" now that it is out of contact.
    const latest: ConnectionState = await port.connectionState()
    act(() => {
      controls.tellConnection({
        ...latest,
        revision: latest.revision + 1,
        connected: false,
        contact: { state: 'out_of_contact', since_ms: Date.now() - 60_000, escalates_at_ms: Date.now() + 3_600_000 }
      })
    })
    await screen.findByTestId('inbox-contact')
    expect(screen.queryByTestId('needs-you-working')).toBeNull()
  })
})

describe('answers kept on this device', () => {
  it('holds_the_send_of_a_kept_answer_in_its_own_row_where_no_lock_is_given', async () => {
    // Without the lock the phone's sheet gives, the kept answers draw and act as they always did.
    const { port, controls } = fakeHost()
    controls.reachAsPairedDevice()
    controls.questions.setReachable(false)
    const held = port.questionSendKept.bind(port)
    let open: () => void = () => undefined
    const gate = new Promise<void>((resolve) => {
      open = resolve
    })
    const sends: string[] = []
    const gated: HostPort = {
      ...port,
      questionSendKept: async (which) => {
        sends.push(which.questionId)
        await gate
        return held(which)
      }
    }
    await port.questionAnswer(
      {
        session_id: '8a7b6c50-22bb-4c3d-8e4f-000000000101',
        question_id: 'b1000000-0000-4000-8000-000000000003',
        expected_revision: '2',
        answer: { kind: 'input', text: 'v1.2' }
      },
      undefined,
      undefined
    )
    controls.questions.setReachable(true)
    render(
      <AppProvider port={gated}>
        <KeptAnswers />
      </AppProvider>
    )
    const send = await screen.findByRole('button', { name: 'Send it now' })
    await userEvent.click(send)
    await waitFor(() => {
      expect(sends).toHaveLength(1)
    })
    expect(send).toBeDisabled()
    open()
    await waitFor(() => {
      expect(screen.queryByTestId('kept-answer')).toBeNull()
    })
  })

  it('no_answer_control_stands_in_the_place_outside_the_sheet', async () => {
    const { port, controls } = fakeHost()
    controls.reachAsPairedDevice()
    const { container } = render(
      <AppProvider port={port}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    // An answer is given while the worker cannot be reached, so it is kept on this device.
    await userEvent.click(await screen.findByRole('button', { name: /Review\. .*A question is waiting for an answer\./ }))
    const question = await screen.findByTestId('question')
    await userEvent.click(within(question).getByRole('radio', { name: 'main' }))
    act(() => {
      controls.questions.setReachable(false)
    })
    // The answer takes a press only after it has stood still.
    await stoodStill()
    await userEvent.click(within(screen.getByTestId('needs-you-foot')).getByRole('button', { name: 'Send answer' }))
    await waitFor(() => {
      expect(document.querySelector('[data-testid="kept-answers"]')).not.toBeNull()
    })
    await userEvent.click(screen.getByRole('button', { name: 'Close item' }))
    await waitFor(() => {
      expect(screen.queryByTestId('sheet')).toBeNull()
    })

    // Contact is back, so the kept answer can be sent. The place only counts it.
    act(() => {
      controls.questions.setReachable(true)
      document.dispatchEvent(new Event('visibilitychange'))
    })
    const outside = (): string[] =>
      [...container.querySelectorAll('button')]
        .filter((each) => each.closest('[role="dialog"]') === null)
        .map((each) => each.textContent.trim())
    // No answer control stands in the place, whenever the kept answer is drawn; and the place counts it.
    await waitFor(() => {
      expect(outside().filter((name) => /^(Allow|Deny|Send|Discard)/.test(name))).toEqual([])
      expect(screen.queryByTestId('kept-answers-summary')).not.toBeNull()
    })
    expect(container.querySelector('[data-testid="kept-answer"]')).toBeNull()
    expect(controls.questions.sent).toHaveLength(0)

    // The answer is sent from the sheet that Review opens.
    await userEvent.click(screen.getByRole('button', { name: 'Review' }))
    const dialog = await screen.findByRole('dialog')
    await userEvent.click(await within(dialog).findByRole('button', { name: 'Send it now' }))
    await waitFor(() => {
      expect(controls.questions.sent).toHaveLength(1)
    })
  })
})

describe('what needs the person is counted once', () => {
  const owed: ConfirmationRequest = {
    reference: 'r-1',
    host_name: 'studio',
    title: 'Add a device',
    detail: 'Confirm adding Pixel 8 (Android) to studio, which may view sessions for 60 minutes.',
    value: 'f3c1 46fd',
    facts: [],
    notice: null,
    statement: null,
    placement: null,
    reading: null,
    expires_at_ms: Date.now() + 110_000,
    checkable: true
  }

  it('counts_one_item_of_each_of_five_kinds_as_five_for_the_chip_and_for_the_badge', async () => {
    const { port, controls } = fakeHost()
    controls.reachAsPhone({ rights: ['session.view'] })
    controls.records.raiseAgentWaiting('8a7b6c50-22bb-4c3d-8e4f-000000000101', 'counted', 'Claude Code needs you')
    controls.sharing.offer({ role: 'controller', live: true })
    controls.setConfirmations({ ceremony: 'touch_id', requests: [owed] })
    // The host holds one item of each kind that it raises: a decision, a waiting agent, a failed action.
    const kinds = ['pending_decision', 'agent_waiting', 'failed_action']
    const oneOfEach = withItems(port, (items) =>
      kinds.flatMap((kind) => {
        const found = items.find((each) => kindOf(each) === kind)
        return found === undefined ? [] : [found]
      })
    )
    render(
      <AppProvider port={oneOfEach}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    const list = await screen.findByTestId('needs-you-list')
    await waitFor(() => {
      expect(screen.queryByTestId('offers')).not.toBeNull()
      expect(screen.queryByTestId('confirm-request')).not.toBeNull()
    })
    // Under the chip 'Needs you' the place holds the three actionable kinds: the decision and the
    // waiting agent as cards, and the failed action as the row under them.
    expect(
      [
        ...new Set(
          Array.from(document.querySelectorAll('[data-attention][data-kind]')).map((each) => each.getAttribute('data-kind'))
        )
      ].sort()
    ).toEqual(['agent_waiting', 'failed_action', 'pending_decision'])
    // The invitation and the owed confirmation stand above the list, outside it.
    for (const above of [screen.getByTestId('offers'), screen.getByTestId('confirm-request')]) {
      expect(list.contains(above)).toBe(false)
      expect(above.compareDocumentPosition(list) & Node.DOCUMENT_POSITION_FOLLOWING).not.toBe(0)
    }
    const chip = within(screen.getByRole('group', { name: 'Filter the inbox' })).getByRole('button', {
      name: /^Needs you/
    })
    const bar = await screen.findByRole('navigation', { name: 'Sections' })
    const tab = within(bar).getByRole('button', { name: /^Needs you/ })
    const number = (text: string, pattern: RegExp): number => Number(pattern.exec(text)?.[1] ?? Number.NaN)
    const inChip = number(chip.textContent, /\((\d+)\)/)
    const inBadge = number(tab.textContent, /(\d+) waiting for you/)
    expect(inChip, 'the chip says five').toBe(5)
    expect(inBadge, 'the badge says five').toBe(5)
    expect(inChip, 'the chip and the badge are one number').toBe(inBadge)
  })
})
