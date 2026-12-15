/**
 * What waits for the person is read once, above the tab switch: the bar's badge follows the host in
 * every place with no visit to "Needs you", and the places that list the other computers start no
 * second read of them.
 */

import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'

import type { AttentionItem } from '@kalareach/protocol'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import type { HostPort } from '../../src/host/port'
import { ATTENTION_READ_CADENCE_MS } from '../../src/model/attention'
import { MobileApp } from '../../src/mobile/MobileApp'

afterEach(() => {
  cleanup()
  vi.useRealTimers()
})

/** The port with its inbox read changed by `change`, as a host that held other items would answer. */
function withItems(port: HostPort, change: (items: AttentionItem[]) => AttentionItem[]): HostPort {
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
function agentItem(items: readonly AttentionItem[], key: string, sessionId: string | null): AttentionItem {
  const first = items.find((each) => each.rule === 'attention.pending_approval')
  if (first === undefined) throw new Error('the scripted host holds no approval item')
  return {
    ...first,
    key,
    rule: 'attention.agent_waiting',
    source: 'host_events',
    session_id: sessionId,
    summary: 'An agent needs you'
  }
}

/** The tab bar's section buttons. */
const bar = () => within(screen.getByRole('navigation', { name: 'Sections' }))

/** The number that the bar's badge on 'Needs you' says. */
function inBar(): number {
  const words = bar().getByRole('button', { name: /^Needs you/ }).textContent
  return Number(/(\d+) waiting for you/.exec(words ?? '')?.[1] ?? 0)
}

describe('the bar’s count is current in every place', () => {
  it('counts a renewed wait once across pages and keeps a new turn in the same session', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'Date'] })
    const { port, controls } = fakeHost()
    const { records } = controls
    const session = records.attentionItem('attention.review_ready').session_id
    if (session === null) throw new Error('the scripted turn has no session')
    records.raiseAgentWaiting(session, 'prompt', 'An agent needs you')
    const { key, revision } = records.attentionItem('attention.agent_waiting')
    render(
      <AppProvider port={port}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0)
    })
    expect(screen.getByTestId('needs-you-agent-card')).toHaveTextContent('An agent needs you')
    const before = inBar()

    // The first notice ends the page. Its cursor stays valid when the wait before it ends.
    const first = await port.attentionRead({
      session_id: null, include_acknowledged: false, max_items: '200', after: null
    })
    controls.pageInboxBy(first.value.items.length + 1)
    records.raiseNotices(session, 2)
    const held = controls.hold('attentionRead')
    await act(async () => {
      document.dispatchEvent(new Event('visibilitychange'))
    })
    expect(held.count).toBe(1)

    // Retire the old wait in the fixture. A later page now holds its replacement and a distinct turn.
    records.attentionAcknowledge({ items: [{ key, revision }] })
    records.raiseAgentWaiting(session, 'prompt', 'Claude Code needs you')
    records.raiseFinishedTurn(session, 'next', 'Codex finished a turn')
    await act(async () => {
      held.release()
    })
    const chip = within(screen.getByRole('group', { name: 'Filter the inbox' })).getByRole('button', {
      name: /^Needs you/
    })
    const next = screen.getByText('Codex finished a turn').closest('article')
    expect(next).toHaveAttribute('data-attention', 'attention.review_ready|~next')
    expect(screen.getAllByTestId('needs-you-finished-card')).toHaveLength(2)
    const waits = screen.getAllByTestId('needs-you-agent-card').map((card) => within(card).getByRole('heading').textContent)
    const badge = bar().getByRole('button', { name: /^Needs you/ }).querySelector('.m-tab-badge')
    const shown = { waits, badge: badge?.textContent, spoken: inBar(), chip: chip.textContent }
    expect(shown, 'one current waiting card across pages').toEqual({
      waits: ['Claude Code needs you'],
      badge: String(before + 1),
      spoken: before + 1,
      chip: `Needs you (${before + 1})`
    })
  })

  for (const place of ['Sessions', 'Computers']) {
    it(`follows_the_host_with_${place}_drawn_with_no_visit_to_needs_you`, async () => {
      const { port, controls } = fakeHost()
      const sessionId = controls.records.attentionItem('attention.pending_approval').session_id
      let raised = false
      const shown = withItems(port, (items) =>
        raised ? [...items, agentItem(items, 'agent|~late', sessionId)] : items
      )
      render(
        <AppProvider port={shown}>
          <MobileApp surface="ios" storage={null} />
        </AppProvider>
      )
      await waitFor(() => {
        expect(inBar()).toBeGreaterThan(0)
      })
      const before = inBar()

      // The person leaves 'Needs you' for another place, and stays there.
      act(() => {
        bar().getByRole('button', { name: place }).click()
      })
      expect(screen.queryByTestId('needs-you-list'), 'the place is not drawn').toBeNull()

      // A request arrives: the badge says so, and the place has not been drawn since.
      raised = true
      act(() => {
        document.dispatchEvent(new Event('visibilitychange'))
      })
      await waitFor(() => {
        expect(inBar()).toBe(before + 1)
      })
      expect(screen.queryByTestId('needs-you-list'), 'the place is still not drawn').toBeNull()

      // The request goes: the badge falls.
      raised = false
      act(() => {
        document.dispatchEvent(new Event('visibilitychange'))
      })
      await waitFor(() => {
        expect(inBar()).toBe(before)
      })
    })
  }
})

describe('the other computers are read on one cadence', () => {
  it('counts_the_reads_of_one_cadence_and_not_two_with_sessions_drawn', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'Date'] })
    const { port } = fakeHost()
    let passes = 0
    const counting: HostPort = {
      ...port,
      inboxHosts: () => {
        passes += 1
        return port.inboxHosts()
      }
    }
    render(
      <AppProvider port={counting}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0)
    })
    act(() => {
      bar().getByRole('button', { name: 'Sessions' }).click()
    })
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0)
    })
    expect(passes, 'the first pass has run').toBeGreaterThan(0)
    const before = passes
    // Three periods pass: one read each from one reader, six or more from two.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3 * ATTENTION_READ_CADENCE_MS)
    })
    expect(passes - before).toBeGreaterThanOrEqual(3)
    expect(passes - before).toBeLessThanOrEqual(4)
  })
})
