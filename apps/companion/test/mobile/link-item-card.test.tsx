/**
 * A quiet item that asks this phone to open a link, in the place "Needs you": it is a card with one
 * control, Review, whose words are true of the item by its data, and it is never a question.
 */

import { cleanup, render, screen, within } from '@testing-library/react'
import { afterEach, describe, expect, it } from 'vitest'

import type { AttentionItem } from '@kalareach/protocol'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import type { HostPort } from '../../src/host/port'
import { MobileApp } from '../../src/mobile/MobileApp'
import { QuestionRequests } from '../../src/views/Questions'

afterEach(() => {
  cleanup()
})

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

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

/** The quiet item that a computer raises for a session: the host serves no text for it. */
function quietItem(items: readonly AttentionItem[]): AttentionItem {
  const first = items.find((each) => each.rule === 'attention.pending_approval')
  if (first === undefined) throw new Error('the scripted host holds no approval item')
  return { ...first, key: 'attention.quiet_item|~link', rule: 'attention.quiet_item', summary: null }
}

describe('a quiet link item in the place of requests', () => {
  it('draws_the_item_as_a_card_with_one_control_that_says_what_is_true_of_it', async () => {
    const { port, controls } = fakeHost()
    controls.reachAsPairedDevice()
    controls.questions.raiseItem(SESSION_MAIN)
    const raised = withItems(port, (items) => [...items, quietItem(items)])
    render(
      <AppProvider port={raised}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    const list = await screen.findByTestId('needs-you-list')
    const card = within(list)
      .getAllByTestId('needs-you-card')
      .find((each) => each.getAttribute('data-rule') === 'attention.quiet_item')
    expect(card, 'the item is a card in the list of what waits').toBeDefined()
    if (card === undefined) return
    expect(card.querySelector('.nu-title')?.textContent, 'the card says what waits and nothing of who asked').toBe(
      'A link is waiting'
    )
    expect(card.querySelector('.nu-who')?.textContent, 'the session and its computer').toMatch(
      /^Session \d+ · .+/
    )
    const buttons = within(card).getAllByRole('button')
    expect(buttons, 'the card has one control').toHaveLength(1)
    expect(buttons[0]).toHaveAttribute('data-review')
    expect(buttons[0]).toHaveTextContent('Review')
    expect(card.querySelector('a, input, textarea'), 'it draws no address and no field').toBeNull()
  })

  it('keeps_the_item_out_of_the_questions_of_its_session', async () => {
    const { port, controls } = fakeHost()
    controls.reachAsPairedDevice()
    controls.questions.raiseItem(SESSION_MAIN)
    render(
      <AppProvider port={port}>
        <QuestionRequests sessionId={SESSION_MAIN} />
      </AppProvider>
    )
    const questions = await screen.findAllByTestId('question')
    expect(questions, 'the session’s one question is listed, and its item is not').toHaveLength(1)
    expect(questions[0]).toHaveAttribute('data-kind', 'input')
    expect(screen.queryByText('A program asked to open a link.')).toBeNull()
  })
})
