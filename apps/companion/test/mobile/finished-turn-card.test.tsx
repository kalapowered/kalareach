/**
 * A finished turn has a session link, a terminal button and Dismiss. The card shows the host's words,
 * the session and how long ago the turn ended. It has no way to answer.
 * The tab counts it until the host clears it. A tap on a push opens the list. An item without a
 * session has no card, and an empty line is never the heading.
 */

import type { ReactNode } from 'react'

import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it } from 'vitest'

import type { AttentionAcknowledgeParams, AttentionItem, AttentionReadResult } from '@kalareach/protocol'

import { AppProvider, useApp } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import type { HostPort } from '../../src/host/port'
import { count } from '../../src/model/attention'
import { MobileApp } from '../../src/mobile/MobileApp'
import type { AgentVisit } from '../../src/mobile/needs-you/cards'
import { Inbox } from './with-reader'

afterEach(() => {
  cleanup()
})

/** The words the host gives a finished turn: a product's sentence, and the sentence without one. */
const CODEX_DONE = 'Codex finished a turn'
const AGENT_DONE = 'An agent finished a turn'
const AGENT_WAITS = 'Claude Code needs you'

/** The rule's own words for finished work, which stand where the host's line is none. */
const RULE_DONE = 'Finished work is ready to review'

/** The port with its inbox read replaced by what `build` makes of the items the scripted host held. */
function holding(port: HostPort, build: (items: readonly AttentionItem[]) => AttentionItem[]): HostPort {
  const read = port.attentionRead.bind(port)
  return {
    ...port,
    attentionRead: async (params) => {
      const answered = await read(params)
      return { key: answered.key, value: { ...answered.value, items: build(answered.value.items) } }
    }
  }
}

/** An item of `rule`, in the form the host raises it, built on an item the scripted host raised. */
function raised(
  items: readonly AttentionItem[],
  rule: AttentionItem['rule'],
  key: string,
  sessionId: string | null,
  summary: string | null
): AttentionItem {
  const first = items.find((each) => each.rule === 'attention.pending_approval')
  if (first === undefined) throw new Error('the scripted host holds no approval item')
  return {
    ...first,
    key: `${rule}|~${key}`,
    rule,
    source: 'host_events',
    level: 'notable',
    routing: rule === 'attention.review_ready' ? 'owner_policy' : 'lease_holder',
    session_id: sessionId,
    summary
  }
}

/** The two sessions that the scripted host holds items for. */
function twoSessions(controls: ReturnType<typeof fakeHost>['controls']): readonly [string, string] {
  const first = controls.records.attentionItem('attention.pending_approval').session_id
  const second = controls.records.attentionItem('attention.pending_input').session_id
  if (first === null || second === null || first === second) {
    throw new Error('the scripted host holds no two sessions with items')
  }
  return [first, second]
}

/** The inbox with both destinations available. */
function placeOf(port: HostPort, onVisitAgent: (visit: AgentVisit) => void = () => undefined): void {
  render(
    <AppProvider port={port}>
      <Inbox surface="ios" place={{ tab: 'attention' }} onOpenSession={() => undefined} onVisitAgent={onVisitAgent} />
    </AppProvider>
  )
}

describe('an agent that finished a turn is one card with the way to its terminal', () => {
  it('lists_the_card_with_open_terminal_after_the_card_of_an_agent_that_waits', async () => {
    const { port, controls } = fakeHost()
    controls.setConfirmations({ ceremony: 'touch_id', requests: [], hosts_known: true })
    const [first, second] = twoSessions(controls)
    const number = (await port.sessionNumbers()).value.sessions.find(
      (each) => each.session_id === second
    )?.display_number
    // The finished turn is read first, and the host's order still puts the waiting agent above it.
    const shown = holding(port, (items) => [
      raised(items, 'attention.review_ready', 'one', second, CODEX_DONE),
      raised(items, 'attention.agent_waiting', 'one', first, AGENT_WAITS)
    ])
    placeOf(shown)

    const card = await screen.findByTestId('needs-you-finished-card')
    expect(card.getAttribute('data-rule')).toBe('attention.review_ready')
    expect(card.getAttribute('data-kind')).toBe('awaiting_review')
    expect(card.querySelector('.nu-title')?.textContent, 'the host’s own words are the title').toBe(CODEX_DONE)
    const computer = card.getAttribute('data-host') ?? ''
    expect(computer.length).toBeGreaterThan(0)
    expect(card.querySelector('.nu-who')?.textContent, 'the session and its computer').toBe(
      `Session ${number} · ${computer}`
    )
    expect(card.querySelector('.nu-wait')?.textContent, 'how long ago it ended, in the wait’s place').toMatch(
      /^\d+ (second|minute|hour|day)s? ago$/
    )
    expect(card.querySelector('.nu-pill'), 'a finished turn says nothing of needing the person').toBeNull()
    const buttons = within(card).getAllByRole('button')
    expect(
      buttons.map((each) => each.textContent),
      'the way to the terminal, and a quiet Dismiss beside it'
    ).toEqual(['Open terminal', 'Dismiss'])
    expect(buttons[1]?.classList.contains('btn-quiet'), 'the second control is quiet').toBe(true)
    expect(buttons[1]?.classList.contains('btn-primary')).toBe(false)
    expect(buttons[1]?.classList.contains('nu-tonal')).toBe(false)
    expect(card.querySelectorAll('input, textarea, select, [role="radio"], [role="checkbox"]')).toHaveLength(0)

    // After the waiting agent's card, in the same list, and the filled look is the first card's alone.
    const list = screen.getByTestId('needs-you-list')
    const waits = screen.getByTestId('needs-you-agent-card')
    expect(Array.from(list.children).map((each) => each.firstElementChild?.getAttribute('data-testid'))).toEqual([
      'needs-you-agent-card',
      'needs-you-finished-card'
    ])
    expect(within(waits).getByRole('button').classList.contains('btn-primary')).toBe(true)
    // A wait is not dismissed: the agent's card has the one control and no second.
    expect(within(waits).getAllByRole('button')).toHaveLength(1)
    expect(within(waits).queryByRole('button', { name: /^Dismiss/ })).toBeNull()
    expect(buttons[0]?.classList.contains('btn-primary')).toBe(false)
    expect(buttons[0]?.classList.contains('nu-tonal')).toBe(true)
    expect(screen.queryByText('Nothing needs you.'), 'a card stands where the quiet words would').toBeNull()
  })

  it('has_the_one_strong_control_when_it_is_the_only_card', async () => {
    const { port, controls } = fakeHost()
    controls.setConfirmations({ ceremony: 'touch_id', requests: [], hosts_known: true })
    const [session] = twoSessions(controls)
    placeOf(holding(port, (items) => [raised(items, 'attention.review_ready', 'one', session, AGENT_DONE)]))

    const card = await screen.findByTestId('needs-you-finished-card')
    const button = within(card).getByRole('button', { name: /^Open terminal/ })
    expect(button.classList.contains('btn-primary')).toBe(true)
    expect(screen.queryByText('Nothing needs you.')).toBeNull()
    // The strong control is the one filled shape; the other is the quiet Dismiss. A tap on the card
    // itself does nothing.
    expect(card.querySelectorAll('button')).toHaveLength(2)
    expect(card.querySelectorAll('.btn-primary')).toHaveLength(1)
    await userEvent.click(card.querySelector('.nu-title') as HTMLElement)
    expect(screen.queryByTestId('sheet')).toBeNull()
  })

  it('opens_the_terminal_of_the_items_own_session_from_each_of_two_cards', async () => {
    const { port, controls } = fakeHost()
    const [first, second] = twoSessions(controls)
    const shown = holding(port, (items) => [
      raised(items, 'attention.review_ready', 'first', first, 'First agent finished a turn'),
      raised(items, 'attention.review_ready', 'second', second, 'Second agent finished a turn')
    ])
    const opened: string[] = []
    const panes: string[] = []
    placeOf(shown, ({ sessionId, pane }) => {
      panes.push(pane)
      opened.push(sessionId)
    })
    await waitFor(() => {
      expect(screen.getAllByTestId('needs-you-finished-card')).toHaveLength(2)
    })
    const cards = screen.getAllByTestId('needs-you-finished-card')
    const of = (words: string): HTMLElement => {
      const found = cards.find((each) => each.querySelector('.nu-title')?.textContent === words)
      if (found === undefined) throw new Error(`no card says ${words}`)
      return found
    }
    await userEvent.click(within(of('Second agent finished a turn')).getByRole('button', { name: /^Open terminal/ }))
    await waitFor(() => {
      expect(opened).toEqual([second])
    })
    await userEvent.click(within(of('First agent finished a turn')).getByRole('button', { name: /^Open terminal/ }))
    await waitFor(() => {
      expect(opened).toEqual([second, first])
    })
    expect(panes).toEqual(['terminal', 'terminal'])
    await userEvent.click(within(of('Second agent finished a turn')).getByRole('link', { name: /Chat\.$/ }))
    expect(opened).toEqual([second, first, second])
    expect(panes).toEqual(['terminal', 'terminal', 'chat'])
  })

  it('counts_in_the_chip_the_badge_and_the_badges_spoken_name_and_not_an_item_without_a_session', async () => {
    const { port, controls } = fakeHost()
    const [first, second] = twoSessions(controls)
    const shown = holding(port, (items) => [
      raised(items, 'attention.agent_waiting', 'one', first, AGENT_WAITS),
      raised(items, 'attention.review_ready', 'one', second, CODEX_DONE),
      raised(items, 'attention.review_ready', 'none', null, AGENT_DONE)
    ])
    render(
      <AppProvider port={shown}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    await screen.findByTestId('needs-you-finished-card')
    const bar = await screen.findByRole('navigation', { name: 'Sections' })
    // One waiting agent and one finished turn: two. The finished work with no session is not counted.
    const tab = await within(bar).findByRole('button', { name: /^Needs you/ })
    await waitFor(() => {
      expect(within(tab).getByText('2')).toBeInTheDocument()
    })
    expect(
      within(bar).getByRole('button', { name: /^Needs you\s*, 2 waiting for you$/ }),
      'the badge’s spoken name says the same number'
    ).toBe(tab)
    const chip = within(screen.getByRole('group', { name: 'Filter the inbox' })).getByRole('button', {
      name: /^Needs you/
    })
    expect(chip.textContent, 'the chip says the same number').toBe('Needs you (2)')
  })

  it('counts_by_the_model_each_finished_turn_that_names_a_session', () => {
    const base = {
      source: 'host_events',
      level: 'notable',
      trusted: true,
      routing: 'owner_policy',
      occurrences: '1',
      first_seen_ms: '1',
      last_seen_ms: '1',
      notification: 'delivered',
      awaiting_delivery: false,
      acknowledged: false,
      uncertain: false,
      revision: '1',
      automation: null
    } as const
    const finished = (key: string, sessionId: string | null): AttentionItem => ({
      ...base,
      key,
      rule: 'attention.review_ready',
      session_id: sessionId,
      summary: CODEX_DONE
    })
    const inbox = (items: AttentionItem[]): AttentionReadResult => ({
      items,
      more: false,
      dropped: '0',
      gaps: [],
      quiet_hours: null,
      quiet_now: false,
      quiet_hours_provable: true
    })
    const counts = count(inbox([finished('a', 's-1'), finished('b', 's-2'), finished('c', null)]))
    expect(counts.actionable, 'two finished turns with a session').toBe(2)
    expect(counts.awaiting_review, 'the kind’s own count stays what it was').toBe(3)
    expect(count(inbox([finished('c', null)])).actionable, 'finished work with no session').toBe(0)
  })

  it('opens_the_place_that_shows_the_card_where_a_tap_on_a_push_lands', async () => {
    const { port, controls } = fakeHost()
    controls.setConfirmations({ ceremony: 'touch_id', requests: [], hosts_known: true })
    const [session] = twoSessions(controls)
    const shown = holding(port, (items) => [raised(items, 'attention.review_ready', 'one', session, CODEX_DONE)])
    render(
      <AppProvider port={shown}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    await userEvent.click(await screen.findByRole('button', { name: 'Computers' }))
    const current = (): string =>
      screen.getAllByRole('button').find((each) => each.getAttribute('aria-current') === 'page')?.textContent ?? ''
    await waitFor(() => {
      expect(current()).toContain('Computers')
    })
    controls.routeNextTapTo('attention')
    act(() => {
      document.dispatchEvent(new Event('visibilitychange'))
    })
    await waitFor(() => {
      expect(current()).toContain('Needs you')
    })
    // The place opens under the chip 'Needs you', and the card is there, with its control.
    const card = await screen.findByTestId('needs-you-finished-card')
    expect(within(card).getByRole('button', { name: /^Open terminal/ })).toBeVisible()
    expect(screen.queryByText('Nothing needs you.')).toBeNull()
  })

  it('is_no_card_where_the_item_names_no_session', async () => {
    const { port, controls } = fakeHost()
    // The owner's visit has read the list of hosts, and nothing waits to be confirmed.
    controls.setConfirmations({ ceremony: 'touch_id', requests: [], hosts_known: true })
    const shown = holding(port, (items) => [raised(items, 'attention.review_ready', 'none', null, CODEX_DONE)])
    placeOf(shown)
    // Under the chip 'Needs you' nothing waits, and the item stays where it was: under 'All'.
    expect(await screen.findByText('Nothing needs you.')).toBeInTheDocument()
    expect(screen.queryByTestId('needs-you-finished-card')).toBeNull()
    await userEvent.click(screen.getByRole('button', { name: 'All' }))
    const row = await waitFor(() => {
      const found = document.querySelector('.m-row[data-kind="awaiting_review"]')
      if (found === null) throw new Error('the row is not drawn yet')
      return found
    })
    expect(row.textContent).toContain(CODEX_DONE)
    expect(screen.queryByTestId('needs-you-finished-card')).toBeNull()
  })

  it('is_drawn_once_under_all_as_the_card_and_not_again_as_a_row', async () => {
    const { port, controls } = fakeHost()
    const [session] = twoSessions(controls)
    placeOf(holding(port, (items) => [raised(items, 'attention.review_ready', 'one', session, CODEX_DONE)]))
    await screen.findByTestId('needs-you-finished-card')
    await userEvent.click(screen.getByRole('button', { name: 'All' }))
    await screen.findByTestId('needs-you-finished-card')
    expect(document.querySelectorAll('[data-attention="attention.review_ready|~one"]')).toHaveLength(1)
    expect(document.querySelectorAll('.m-row[data-kind="awaiting_review"]')).toHaveLength(0)
    expect(screen.getAllByTestId('needs-you-finished-card')).toHaveLength(1)
    // Under 'All' it is still the card, and it does not claim that it needs the person.
    expect(document.querySelector('[data-testid="needs-you-finished-card"] .nu-pill')).toBeNull()
  })

  it('goes_when_the_hosts_item_goes', async () => {
    const { port, controls } = fakeHost()
    // The owner's visit has read the list of hosts, and nothing waits to be confirmed.
    controls.setConfirmations({ ceremony: 'touch_id', requests: [], hosts_known: true })
    const [session] = twoSessions(controls)
    let held = true
    const shown = holding(port, (items) =>
      held ? [raised(items, 'attention.review_ready', 'one', session, CODEX_DONE)] : []
    )
    placeOf(shown)
    await screen.findByTestId('needs-you-finished-card')
    held = false
    act(() => {
      document.dispatchEvent(new Event('visibilitychange'))
    })
    await waitFor(() => {
      expect(screen.queryByTestId('needs-you-finished-card')).toBeNull()
    })
    expect(await screen.findByText('Nothing needs you.')).toBeInTheDocument()
  })

  it('draws_the_rules_words_and_never_an_empty_heading_where_the_hosts_line_is_empty', async () => {
    const { port, controls } = fakeHost()
    const [first, second] = twoSessions(controls)
    placeOf(
      holding(port, (items) => [
        raised(items, 'attention.review_ready', 'empty', first, ''),
        raised(items, 'attention.agent_waiting', 'blank', second, '   ')
      ])
    )
    const done = await screen.findByTestId('needs-you-finished-card')
    const waits = await screen.findByTestId('needs-you-agent-card')
    expect(done.querySelector('.nu-title')?.textContent).toBe(RULE_DONE)
    expect(waits.querySelector('.nu-title')?.textContent).toBe('An agent is waiting for you')
    for (const heading of Array.from(document.querySelectorAll('.nu-title'))) {
      expect((heading.textContent ?? '').trim().length, 'no card has an empty heading').toBeGreaterThan(0)
    }
  })
})

/** What the passing message says, which the shell draws in the app and these cases do without. */
function Said(): ReactNode {
  const { toast } = useApp()
  return <p data-testid="said">{toast?.text ?? ''}</p>
}

describe('a finished turn is sent away with Dismiss, for this person, through the host', () => {
  const KEY = 'attention.review_ready|~dismiss'

  /** The card of the finished turn that these cases raise, by the host's words. */
  const cardOf = (): HTMLElement | undefined =>
    screen
      .queryAllByTestId('needs-you-finished-card')
      .find((each) => each.querySelector('.nu-title')?.textContent === CODEX_DONE)

  /** The port that remembers what it was asked to acknowledge, and answers as `answer` says. */
  function acknowledging(
    port: HostPort,
    calls: AttentionAcknowledgeParams[],
    answer: (() => ReturnType<HostPort['attentionAcknowledge']>) | null = null
  ): HostPort {
    return {
      ...port,
      attentionAcknowledge: (params) => {
        calls.push(params)
        return answer === null ? port.attentionAcknowledge(params) : answer()
      }
    }
  }

  it('asks_the_host_to_acknowledge_the_items_key_and_the_card_and_its_count_go_with_the_next_read', async () => {
    const { port, controls } = fakeHost()
    const [session] = twoSessions(controls)
    controls.records.raiseFinishedTurn(session, 'dismiss', CODEX_DONE)
    const calls: AttentionAcknowledgeParams[] = []
    render(
      <AppProvider port={acknowledging(port, calls)}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    await waitFor(() => {
      expect(cardOf()).toBeDefined()
    })
    const chip = (): number => {
      const words = within(screen.getByRole('group', { name: 'Filter the inbox' })).getByRole('button', {
        name: /^Needs you/
      }).textContent
      return Number(/\((\d+)\)/.exec(words ?? '')?.[1] ?? 0)
    }
    const before = chip()
    expect(before).toBeGreaterThan(0)
    const cards = screen.getAllByTestId('needs-you-finished-card').length

    await userEvent.click(within(cardOf() as HTMLElement).getByRole('button', { name: /^Dismiss/ }))

    // The host's own call, for the item the person looked at, once.
    await waitFor(() => {
      expect(calls).toHaveLength(1)
    })
    expect(calls[0]?.items.map((each) => each.key)).toEqual([KEY])
    expect(calls[0]?.items[0]?.revision).toMatch(/^\d+$/)
    // The host's read leaves out what this person acknowledged: the card and the count follow it.
    await waitFor(() => {
      expect(cardOf()).toBeUndefined()
    })
    await waitFor(() => {
      expect(chip()).toBe(before - 1)
    })
    // Any other finished turn stays.
    expect(screen.getAllByTestId('needs-you-finished-card')).toHaveLength(cards - 1)
  })

  it('leaves_the_card_and_says_the_hosts_words_where_the_call_fails', async () => {
    const { port, controls } = fakeHost()
    const [session] = twoSessions(controls)
    controls.records.raiseFinishedTurn(session, 'dismiss', CODEX_DONE)
    const calls: AttentionAcknowledgeParams[] = []
    const failing = acknowledging(port, calls, () => Promise.reject(new Error('The host is busy.')))
    render(
      <AppProvider port={failing}>
        <Inbox surface="ios" place={{ tab: 'attention' }} onOpenSession={() => undefined} onVisitAgent={() => undefined} />
        <Said />
      </AppProvider>
    )
    await waitFor(() => {
      expect(cardOf()).toBeDefined()
    })
    await userEvent.click(within(cardOf() as HTMLElement).getByRole('button', { name: /^Dismiss/ }))
    await waitFor(() => {
      expect(screen.getByTestId('said').textContent).toBe('The host is busy.')
    })
    expect(cardOf(), 'a failed call never hides the card').toBeDefined()
    // The press is free again: the person can try once more.
    await userEvent.click(within(cardOf() as HTMLElement).getByRole('button', { name: /^Dismiss/ }))
    await waitFor(() => {
      expect(calls).toHaveLength(2)
    })
  })

  it('leaves_the_card_and_says_so_where_the_item_moved_on_since_it_was_read', async () => {
    const { port, controls } = fakeHost()
    const [session] = twoSessions(controls)
    controls.records.raiseFinishedTurn(session, 'dismiss', CODEX_DONE)
    const calls: AttentionAcknowledgeParams[] = []
    const moved = acknowledging(port, calls, () =>
      Promise.resolve({
        receipt: null,
        value: { actor_id: 'owner:local', acknowledged: [], stale: [KEY], revision: '9' },
        action_id: null
      })
    )
    render(
      <AppProvider port={moved}>
        <Inbox surface="ios" place={{ tab: 'attention' }} onOpenSession={() => undefined} onVisitAgent={() => undefined} />
        <Said />
      </AppProvider>
    )
    await waitFor(() => {
      expect(cardOf()).toBeDefined()
    })
    await userEvent.click(within(cardOf() as HTMLElement).getByRole('button', { name: /^Dismiss/ }))
    await waitFor(() => {
      expect(screen.getByTestId('said').textContent).toBe(
        'That changed since you saw it, so it was not dismissed. It is shown as it is now.'
      )
    })
    expect(cardOf(), 'an item that moved on is still listed').toBeDefined()
  })

  it('names_the_card_in_the_dismiss_controls_spoken_name_and_keeps_the_touch_size', async () => {
    const { port, controls } = fakeHost()
    const [session] = twoSessions(controls)
    controls.records.raiseFinishedTurn(session, 'dismiss', CODEX_DONE)
    placeOf(port)
    await waitFor(() => {
      expect(cardOf()).toBeDefined()
    })
    const dismiss = within(cardOf() as HTMLElement).getByRole('button', { name: /^Dismiss\. / })
    // It starts with the word on the control, and says which finished turn it sends away and where.
    expect(dismiss.getAttribute('aria-label')).toContain(CODEX_DONE)
    expect(dismiss.getAttribute('aria-label')).toMatch(/Session \d+\.$|A session\.$/)
    expect(Number.parseInt(dismiss.style.minBlockSize || '0', 10)).toBeGreaterThanOrEqual(44)
    expect(Number.parseInt(dismiss.style.minInlineSize || '0', 10)).toBeGreaterThanOrEqual(44)
  })
})
