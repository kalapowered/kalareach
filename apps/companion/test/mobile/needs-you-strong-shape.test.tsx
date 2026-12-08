/**
 * The place "Needs you" has one filled control: the action of the first waiting card, the next thing
 * to do. Every other card's action is tonal, the chosen chip is tonal, and the compact lines carry no
 * filled shape. The first item is always a card.
 */

import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, describe, expect, it } from 'vitest'

import type { AttentionItem } from '@kalareach/protocol'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import type { HostPort } from '../../src/host/port'
import { MobileApp } from '../../src/mobile/MobileApp'

afterEach(() => {
  cleanup()
})

/**
 * The port with an inbox of approvals under `keys()`, each raised again from the first approval the
 * scripted host holds. The first key is the most recent, so it is the first the place draws.
 */
function approvals(port: HostPort, keys: () => readonly string[]): HostPort {
  const read = port.attentionRead.bind(port)
  return {
    ...port,
    attentionRead: async (params) => {
      const answered = await read(params)
      const first = answered.value.items.find((each) => each.rule === 'attention.pending_approval')
      if (first === undefined) throw new Error('the scripted host holds no approval item')
      const base = Number(first.last_seen_ms)
      const items: AttentionItem[] = keys().map((key, index) => ({
        ...first,
        key,
        last_seen_ms: String(base - index * 1_000)
      }))
      return { key: answered.key, value: { ...answered.value, items } }
    }
  }
}

const key = (name: string): string => `attention.pending_approval|~${name}`

function renderPlace(port: HostPort): void {
  render(
    <AppProvider port={port}>
      <MobileApp surface="ios" storage={null} />
    </AppProvider>
  )
}

/** The first card or line that the list draws, by the item it is for. */
const firstItem = (list: HTMLElement): string | null =>
  list.firstElementChild?.querySelector('[data-attention]')?.getAttribute('data-attention') ?? null

describe('the first waiting item is the next thing to do', () => {
  for (const waiting of [1, 2, 3]) {
    it(`gives_the_filled_look_to_the_first_card_alone_with_${String(waiting)}_waiting`, async () => {
      const { port } = fakeHost()
      const keys = Array.from({ length: waiting }, (_, index) => key(`item-${String(index)}`))
      renderPlace(approvals(port, () => keys))
      const list = await screen.findByTestId('needs-you-list')
      await waitFor(() => {
        expect(list.querySelectorAll('[data-review]')).toHaveLength(waiting)
      })
      const filled = Array.from(list.querySelectorAll('.btn-primary'))
      expect(filled.length, 'exactly one filled control in the place').toBe(1)
      expect(list.firstElementChild?.contains(filled[0] ?? null), 'it is the first card’s action').toBe(true)
      expect(firstItem(list)).toBe(keys[0])

      // A card has one action, filled or tonal, and the compact form keeps the first item a card.
      const cards = within(list).getAllByTestId('needs-you-card')
      const lines = within(list).queryAllByTestId('needs-you-line')
      expect(cards.length + lines.length).toBe(waiting)
      expect(cards.length, 'the first item is always a card').toBe(waiting >= 3 ? 1 : waiting)
      expect(lines.length).toBe(waiting >= 3 ? waiting - 1 : 0)
      expect(list.querySelectorAll('.btn.nu-tonal.nu-review')).toHaveLength(cards.length - 1)
      for (const line of lines) {
        expect(line.classList.contains('btn-primary'), 'a line carries no filled shape').toBe(false)
        expect(line.classList.contains('nu-tonal'), 'a line carries no tonal shape').toBe(false)
      }
    })
  }

  it('moves_the_filled_look_to_a_new_first_item_that_a_re_read_brings', async () => {
    const { port } = fakeHost()
    let keys = [key('older'), key('oldest')]
    renderPlace(approvals(port, () => keys))
    const list = await screen.findByTestId('needs-you-list')
    await waitFor(() => {
      expect(firstItem(list)).toBe(keys[0])
    })
    const filledFor = (): string | null =>
      list.querySelector('.btn-primary')?.closest('[data-attention]')?.getAttribute('data-attention') ?? null
    expect(filledFor()).toBe(key('older'))

    // A newer request arrives: it is the first, and the filled look goes to it, off the older one.
    keys = [key('newest'), ...keys]
    act(() => {
      document.dispatchEvent(new Event('visibilitychange'))
    })
    await waitFor(() => {
      expect(firstItem(list)).toBe(key('newest'))
    })
    expect(filledFor()).toBe(key('newest'))
    expect(list.querySelectorAll('.btn-primary')).toHaveLength(1)
    expect(
      list.querySelector(`[data-attention="${key('older')}"] [data-review]`)?.classList.contains('nu-tonal'),
      'the older request’s action is now tonal'
    ).toBe(true)
  })

  it('gives_the_chosen_chip_the_tonal_look_and_not_the_filled_one', async () => {
    const { port } = fakeHost()
    renderPlace(port)
    await screen.findByTestId('needs-you-list')
    const chips = within(screen.getByRole('group', { name: 'Filter the inbox' }))
    const chosen = chips.getByRole('button', { name: /^Needs you/ })
    const other = chips.getByRole('button', { name: 'All' })
    expect(chosen.getAttribute('aria-pressed')).toBe('true')
    expect(chosen.classList.contains('nu-tonal')).toBe(true)
    expect(chosen.classList.contains('btn-primary')).toBe(false)
    expect(other.classList.contains('nu-tonal'), 'a chip that is not chosen is plain').toBe(false)
  })
})
