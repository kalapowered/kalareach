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
import type { ConnectionState, HostContact, HostPort, HostRow } from '../../src/host/port'
import { MobileApp } from '../../src/mobile/MobileApp'
import { Inbox } from '../../src/mobile/views/Inbox'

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
    const { port } = fakeHost()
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
    // An approval says what it wants to run, with the command in a code box and no second copy of
    // the host's sentence around it.
    const approval = cards.find((card) => card.getAttribute('data-rule') === 'attention.pending_approval')
    expect(approval?.querySelector('pre code')?.textContent).toBe('scripts/release.sh --publish')
    // Nothing in the list decides, answers or sends.
    expect(within(list).queryByRole('button', { name: /^(Allow|Deny|Send)/ })).toBeNull()
    expect(list.querySelectorAll('button:not([data-review])')).toHaveLength(0)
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

  it('draws_three_or_more_waiting_items_as_one_line_each', async () => {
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
    expect(within(list).queryByTestId('needs-you-card')).toBeNull()
    for (const line of within(list).getAllByTestId('needs-you-line')) {
      expect(line).toHaveAttribute('data-review')
    }
  })

  it('says_in_one_calm_line_that_nothing_waits_and_points_to_the_sessions', async () => {
    const { port } = fakeHost()
    const empty = withItems(port, () => [])
    const onOpenSessions = vi.fn()
    render(
      <AppProvider port={empty}>
        <Inbox surface="ios" onOpenSession={() => undefined} onOpenSessions={onOpenSessions} />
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
    expect(document.querySelector('[data-kind="failed_action"]')).toBeNull()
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
    render(
      <AppProvider port={port}>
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
    expect(contact).toHaveAttribute('data-kind', 'disconnected')
    expect(contact).toHaveAttribute('data-tone', 'muted')
    expect(contact).toHaveTextContent('studio is out of contact')
    expect(contact).toHaveTextContent('may still be running')
    expect(contact.textContent?.toLowerCase()).not.toMatch(/failed|stuck|crashed|hung/)
    expect(document.querySelector('[data-kind="failed_action"]')).toBeNull()
  })
})

describe('what the list says of a running session', () => {
  it('shows_working_only_where_the_summary_says_an_agent_is_busy', async () => {
    const { port } = fakeHost()
    const listed = port.sessionNumbers.bind(port)
    const summaries: HostPort = {
      ...port,
      sessionNumbers: async () => {
        const answered = await listed()
        return {
          key: answered.key,
          value: {
            ...answered.value,
            sessions: answered.value.sessions.map((session, index) => ({
              ...session,
              state: 'live' as const,
              application_state: index === 0 ? ('agent_busy' as const) : ('shell_ready' as const)
            }))
          }
        }
      }
    }
    render(
      <AppProvider port={summaries}>
        <Inbox surface="ios" onOpenSession={() => undefined} />
      </AppProvider>
    )
    const working = await screen.findByTestId('needs-you-working')
    expect(within(working).getAllByRole('button')).toHaveLength(1)
    // One session carries the word, beside the heading that names the part.
    expect(working.querySelectorAll('.nu-pill')).toHaveLength(1)
    expect(working.querySelector('.nu-pill')).toHaveTextContent('Working')
  })
})
