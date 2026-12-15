/**
 * A waiting agent has a session link and one terminal button. Its card shows the host's own words,
 * the session and a pill that says "Needs you". It has no way to answer.
 * The tab's number counts it, and it goes when the host's item goes.
 */

import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it, vi } from 'vitest'

import type { AttentionItem } from '@kalareach/protocol'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import type { HostPort } from '../../src/host/port'
import { MobileApp } from '../../src/mobile/MobileApp'
import { Inbox } from './with-reader'

afterEach(() => {
  cleanup()
})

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

/** An item that says an agent waits, built on an item the scripted host raised for an approval. */
function agentItem(
  items: readonly AttentionItem[],
  key: string,
  sessionId: string | null,
  summary: string | null
): AttentionItem {
  const first = items.find((each) => each.rule === 'attention.pending_approval')
  if (first === undefined) throw new Error('the scripted host holds no approval item')
  return {
    ...first,
    key,
    rule: 'attention.agent_waiting',
    source: 'host_events',
    session_id: sessionId,
    summary
  }
}

/** An item that raises the approval again under `key`. */
function approvalAgain(items: readonly AttentionItem[], key: string): AttentionItem {
  const first = items.find((each) => each.rule === 'attention.pending_approval')
  if (first === undefined) throw new Error('the scripted host holds no approval item')
  return { ...first, key }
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

const WORDS = 'Claude Code needs you'

describe('an agent that waits for the person has one card', () => {
  it('draws_the_hosts_words_the_session_a_wait_pill_and_one_open_terminal_button', async () => {
    const { port, controls } = fakeHost()
    const [sessionId] = twoSessions(controls)
    const number = (await port.sessionNumbers()).value.sessions.find(
      (each) => each.session_id === sessionId
    )?.display_number
    const shown = withItems(port, (items) => [...items, agentItem(items, 'agent|~one', sessionId, WORDS)])
    render(
      <AppProvider port={shown}>
        <Inbox surface="ios" place={{ tab: 'attention' }} onOpenSession={() => undefined} onVisitAgent={() => undefined} />
      </AppProvider>
    )
    const card = await screen.findByTestId('needs-you-agent-card')
    expect(card.getAttribute('data-rule')).toBe('attention.agent_waiting')
    expect(card.getAttribute('data-kind')).toBe('agent_waiting')
    expect(card.querySelector('.nu-title')?.textContent, 'the host’s own words are the title').toBe(WORDS)
    expect(
      card.querySelector('.nu-pill'),
      'no pill under the chip that holds only what needs the person'
    ).toBeNull()
    const computer = card.getAttribute('data-host') ?? ''
    expect(computer.length).toBeGreaterThan(0)
    expect(card.querySelector('.nu-who')?.textContent, 'the session and its computer').toBe(
      `Session ${number} · ${computer}`
    )
    expect(
      (card.querySelector('.nu-wait')?.textContent ?? '').length,
      'how long it has waited, at the right of the title'
    ).toBeGreaterThan(0)
    const buttons = within(card).getAllByRole('button')
    expect(buttons).toHaveLength(1)
    expect(buttons[0]?.textContent).toBe('Open terminal')
    // The filled look is the first card's alone; any other card's action is the tonal one.
    const isFirst = card.closest('li') === screen.getByTestId('needs-you-list').firstElementChild
    expect(buttons[0]?.classList.contains('btn-primary'), 'the filled look is the first card’s').toBe(isFirst)
    expect(buttons[0]?.classList.contains('nu-tonal'), 'every other card’s action is tonal').toBe(!isFirst)

    // Under 'All' the card says that it waits for the person.
    await userEvent.click(screen.getByRole('button', { name: 'All' }))
    const listed = await screen.findByTestId('needs-you-agent-card')
    expect(listed.querySelector('.nu-pill')?.textContent).toBe('Needs you')
  })

  it('says_in_the_rules_words_what_waits_when_the_host_withheld_its_own_line', async () => {
    const { port, controls } = fakeHost()
    const [sessionId] = twoSessions(controls)
    const shown = withItems(port, (items) => [...items, agentItem(items, 'agent|~one', sessionId, null)])
    render(
      <AppProvider port={shown}>
        <Inbox surface="ios" place={{ tab: 'attention' }} onOpenSession={() => undefined} onVisitAgent={() => undefined} />
      </AppProvider>
    )
    const card = await screen.findByTestId('needs-you-agent-card')
    expect(card.querySelector('.nu-title')?.textContent).toBe('An agent is waiting for you')
  })

  it('opens_the_terminal_of_the_items_own_session_from_each_of_two_cards', async () => {
    const { port, controls } = fakeHost()
    const [first, second] = twoSessions(controls)
    const shown = withItems(port, (items) => [
      ...items,
      agentItem(items, 'agent|~first', first, 'First agent is waiting'),
      agentItem(items, 'agent|~second', second, 'Second agent is waiting')
    ])
    const opened: string[] = []
    const panes: string[] = []
    const notice = vi.fn()
    render(
      <AppProvider port={shown}>
        <Inbox
          surface="ios"
          place={{ tab: 'attention' }}
          onOpenSession={() => undefined}
          onOpenTerminal={notice}
          onVisitAgent={({ sessionId, pane }) => {
            panes.push(pane)
            opened.push(sessionId)
          }}
        />
      </AppProvider>
    )
    await waitFor(() => {
      expect(screen.getAllByTestId('needs-you-agent-card')).toHaveLength(2)
    })
    const cards = screen.getAllByTestId('needs-you-agent-card')
    const of = (words: string): HTMLElement => {
      const found = cards.find((each) => each.querySelector('.nu-title')?.textContent === words)
      if (found === undefined) throw new Error(`no card says ${words}`)
      return found
    }
    await userEvent.click(within(of('Second agent is waiting')).getByRole('button', { name: /^Open terminal/ }))
    await waitFor(() => {
      expect(opened).toEqual([second])
    })
    await userEvent.click(within(of('First agent is waiting')).getByRole('button', { name: /^Open terminal/ }))
    await waitFor(() => {
      expect(opened).toEqual([second, first])
    })
    expect(panes).toEqual(['terminal', 'terminal'])
    await userEvent.click(within(of('Second agent is waiting')).getByRole('link', { name: /Chat\.$/ }))
    expect(opened).toEqual([second, first, second])
    expect(panes).toEqual(['terminal', 'terminal', 'chat'])
    expect(notice).not.toHaveBeenCalled()
  })

  it('has_no_answer_control_and_no_sheet_and_a_tap_on_the_card_does_nothing', async () => {
    const { port, controls } = fakeHost()
    const [sessionId] = twoSessions(controls)
    const shown = withItems(port, (items) => [...items, agentItem(items, 'agent|~one', sessionId, WORDS)])
    const opened = vi.fn()
    render(
      <AppProvider port={shown}>
        <Inbox surface="ios" place={{ tab: 'attention' }} onOpenSession={() => undefined} onVisitAgent={opened} />
      </AppProvider>
    )
    const card = await screen.findByTestId('needs-you-agent-card')
    // Nothing on the card answers, decides or asks: one button, and no field, radio or checkbox.
    expect(within(card).getAllByRole('button')).toHaveLength(1)
    expect(card.querySelectorAll('button:not([data-open-terminal])')).toHaveLength(0)
    expect(card.querySelectorAll('input, textarea, select, [role="radio"], [role="checkbox"]')).toHaveLength(0)
    expect(within(card).queryByRole('button', { name: /^(Allow|Deny|Send|Review)/ })).toBeNull()
    await userEvent.click(card.querySelector('.nu-title') as HTMLElement)
    expect(screen.queryByTestId('sheet')).toBeNull()
    expect(opened).not.toHaveBeenCalled()
  })

  it('draws_no_button_where_the_item_names_no_session_or_no_terminal_can_be_opened', async () => {
    const { port, controls } = fakeHost()
    const [sessionId] = twoSessions(controls)
    const shown = withItems(port, (items) => [
      ...items,
      agentItem(items, 'agent|~none', null, 'Nobody’s session'),
      agentItem(items, 'agent|~named', sessionId, 'A named session')
    ])
    // The terminal can be opened, but the first item names no session.
    const { rerender } = render(
      <AppProvider port={shown}>
        <Inbox surface="ios" place={{ tab: 'attention' }} onOpenSession={() => undefined} onVisitAgent={() => undefined} />
      </AppProvider>
    )
    await waitFor(() => {
      expect(screen.getAllByTestId('needs-you-agent-card')).toHaveLength(2)
    })
    const buttons = (): number[] =>
      screen
        .getAllByTestId('needs-you-agent-card')
        .map((each) => each.querySelectorAll('button').length)
        .sort()
    expect(buttons()).toEqual([0, 1])
    const links = screen.getAllByTestId('needs-you-agent-card').map((card) => within(card).queryAllByRole('link').length)
    expect(links.sort()).toEqual([0, 1])
    // Without a visit callback, the terminal handler for notices cannot open an agent card.
    rerender(
      <AppProvider port={shown}>
        <Inbox
          surface="ios"
          place={{ tab: 'attention' }}
          onVisitAgent={null}
          onOpenSession={() => undefined}
          onOpenTerminal={() => undefined}
        />
      </AppProvider>
    )
    await waitFor(() => {
      expect(buttons()).toEqual([0, 0])
      for (const card of screen.getAllByTestId('needs-you-agent-card')) {
        expect(within(card).queryByRole('link')).toBeNull()
      }
    })
  })

  it('counts_in_the_places_number_and_in_the_needs_you_view', async () => {
    const { port, controls } = fakeHost()
    const [first, second] = twoSessions(controls)
    // The number the bar's badge shows, and the chip's words, of the shell as it stands.
    const inBar = (): number => {
      const bar = screen.getByRole('navigation', { name: 'Sections' })
      const words = within(bar).getByRole('button', { name: /^Needs you/ }).textContent
      return Number(/(\d+) waiting for you/.exec(words ?? '')?.[1] ?? 0)
    }
    const chip = (): string | null =>
      within(screen.getByRole('group', { name: 'Filter the inbox' })).getByRole('button', {
        name: /^Needs you/
      }).textContent
    const base = render(
      <AppProvider port={port}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    await screen.findByTestId('needs-you-list')
    await waitFor(() => {
      expect(inBar()).toBeGreaterThan(0)
    })
    const before = inBar()
    const viewBefore = chip()
    base.unmount()

    const shown = withItems(port, (items) => [
      ...items,
      agentItem(items, 'agent|~first', first, 'First agent is waiting'),
      agentItem(items, 'agent|~second', second, 'Second agent is waiting')
    ])
    render(
      <AppProvider port={shown}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    await waitFor(() => {
      expect(inBar()).toBe(before + 2)
    })
    const viewAfter = chip()
    expect(viewBefore).not.toBe(viewAfter)
    const digits = (words: string | null): number => Number(/\((\d+)\)/.exec(words ?? '')?.[1] ?? 0)
    expect(digits(viewAfter)).toBe(digits(viewBefore) + 2)
  })

  it('goes_when_the_hosts_item_goes', async () => {
    const { port, controls } = fakeHost()
    const [sessionId] = twoSessions(controls)
    let raised = true
    const shown = withItems(port, (items) =>
      raised ? [...items, agentItem(items, 'agent|~one', sessionId, WORDS)] : items
    )
    render(
      <AppProvider port={shown}>
        <Inbox surface="ios" place={{ tab: 'attention' }} onOpenSession={() => undefined} onVisitAgent={() => undefined} />
      </AppProvider>
    )
    await screen.findByTestId('needs-you-agent-card')
    raised = false
    act(() => {
      document.dispatchEvent(new Event('visibilitychange'))
    })
    await waitFor(() => {
      expect(screen.queryByTestId('needs-you-agent-card')).toBeNull()
    })
  })

  it('stays_a_card_beside_approvals_and_questions_drawn_as_one_line_each', async () => {
    const { port, controls } = fakeHost()
    const [sessionId] = twoSessions(controls)
    const crowded = withItems(port, (items) => [
      ...items,
      approvalAgain(items, 'attention.pending_approval|~third'),
      approvalAgain(items, 'attention.pending_approval|~fourth'),
      agentItem(items, 'agent|~one', sessionId, WORDS)
    ])
    render(
      <AppProvider port={crowded}>
        <Inbox surface="ios" place={{ tab: 'attention' }} onOpenSession={() => undefined} onVisitAgent={() => undefined} />
      </AppProvider>
    )
    await waitFor(() => {
      expect(screen.getAllByTestId('needs-you-line').length).toBeGreaterThanOrEqual(3)
    })
    expect(screen.getAllByTestId('needs-you-agent-card')).toHaveLength(1)
  })
})
