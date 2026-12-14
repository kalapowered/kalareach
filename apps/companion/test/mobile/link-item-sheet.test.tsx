/**
 * The sheet for a quiet item that asks this phone to open a link, through the real inbox, card and
 * sheet with the scripted host's stand-in for the commands. The stand-in opens no address: it records
 * the lines the page drew. Each case names what the person sees or what the phone is asked to do.
 */

import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import type { AttentionItem } from '@kalareach/protocol'

import { AGENT_READ_CADENCE_MS } from '../../src/app/agent'
import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { failureMessage, type HostPort, type LinkFacts, type LinkRefusalKind } from '../../src/host/port'
import { MobileApp } from '../../src/mobile/MobileApp'
import { ANSWERS_SETTLE_MS } from '../../src/mobile/needs-you/settle'
import { CANNOT_OPEN, DISMISSED, OPENED, OPENED_NOT_ENDED, NO_LONGER_WAITING } from '../../src/model/link-item'

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const ENVIRONMENT: LinkFacts['environment_id'] = 'e1000000-0000-4000-8000-000000000001'
const CARD = /^Review\. Application notice\. A link is waiting\./
/** What of the address the facts hold: the host and the path. Nothing of it may be stored. */
const ADDRESS_CONTENT = /shop\.example\.com|\/inbox/

beforeEach(() => {
  window.localStorage.clear()
  window.sessionStorage.clear()
})

afterEach(() => {
  cleanup()
  vi.useRealTimers()
  vi.restoreAllMocks()
})

/** The facts of the item whose host is `shop.example.com`, the registrable domain `example.com`. */
function factsOf(questionId: string, over: Partial<LinkFacts> = {}): LinkFacts {
  return {
    session_id: SESSION_MAIN,
    environment_id: ENVIRONMENT,
    question_id: questionId,
    revision: '2',
    expires_at_ms: String(Date.now() + 1_800_000),
    host: 'shop.example.com',
    domain_start: 5,
    domain_end: 16,
    port: null,
    path: '/inbox',
    drawn: 'shop.example.com/inbox',
    ...over
  }
}

/** The quiet item that a computer raises for a session: the host serves no text for it. */
function quietItem(items: readonly AttentionItem[]): AttentionItem {
  const first = items.find((each) => each.rule === 'attention.pending_approval')
  if (first === undefined) throw new Error('the scripted host holds no approval item')
  return {
    ...first,
    key: 'attention.quiet_item|~link',
    rule: 'attention.quiet_item',
    session_id: SESSION_MAIN,
    summary: null
  }
}

/** A paired device's host with one quiet link item in the main session, whose view shows `shop.example.com`. */
function linkWorld() {
  const { port, controls } = fakeHost()
  controls.reachAsPairedDevice()
  const questionId = controls.questions.raiseItem(SESSION_MAIN)
  controls.linkItems.script(questionId, { outcome: 'facts', facts: factsOf(questionId) })
  const read = port.attentionRead.bind(port)
  const gate = { held: null as Promise<void> | null }
  const dismissalGate = { held: null as Promise<void> | null }
  const viewGate = { held: null as Promise<void> | null }
  const calls = { open: 0, dismiss: 0 }
  const wrapped: HostPort = {
    ...port,
    attentionRead: async (params) => {
      const answered = await read(params)
      const items = [...answered.value.items, quietItem(answered.value.items)]
      return { key: answered.key, value: { ...answered.value, items } }
    },
    linkItemOpen: async (params, opening) => {
      calls.open += 1
      if (gate.held !== null) await gate.held
      return port.linkItemOpen(params, opening)
    },
    linkItemDismiss: async (params, opening) => {
      calls.dismiss += 1
      if (dismissalGate.held !== null) await dismissalGate.held
      return port.linkItemDismiss(params, opening)
    },
    linkItemView: async (params, opening) => {
      if (viewGate.held !== null) await viewGate.held
      return port.linkItemView(params, opening)
    }
  }
  return { port: wrapped, controls, questionId, gate, dismissalGate, viewGate, calls }
}

function start(port: HostPort, storage: Storage | null = null): void {
  render(
    <AppProvider port={port}>
      <MobileApp surface="ios" storage={storage} />
    </AppProvider>
  )
}

function inFoot() {
  return within(screen.getByTestId('needs-you-foot'))
}

/** The card's one control is pressed, and the sheet that holds the item comes up with its host drawn. */
async function openSheet(): Promise<void> {
  await userEvent.click(await screen.findByRole('button', { name: CARD }))
  await screen.findByTestId('link-host')
}

/** Waits (on the real clock) until the sheet's answers take a press. */
async function stoodStill(): Promise<void> {
  await waitFor(() => {
    expect(screen.getByTestId('needs-you-sheet')).toHaveAttribute('data-settled', 'true')
  })
}

describe('the card and the sheet of a link item', () => {
  it('shows_the_item_as_a_card_whose_one_control_only_opens_the_sheet_and_opens_nothing', async () => {
    const world = linkWorld()
    start(world.port)
    const card = (await screen.findAllByTestId('needs-you-card')).find(
      (each) => each.getAttribute('data-rule') === 'attention.quiet_item'
    )
    expect(card, 'the item is a card').toBeDefined()
    if (card === undefined) return
    expect(within(card).getAllByRole('button'), 'the card has one control').toHaveLength(1)
    await userEvent.click(within(card).getByRole('button', { name: CARD }))
    expect(await screen.findByTestId('link-host')).toBeInTheDocument()
    expect(world.controls.linkItems.opened, 'a press on the card opens no address').toEqual([])
    expect(world.controls.linkItems.dismissed).toEqual([])
  })

  it('shows_the_session_and_computer_the_whole_host_with_its_domain_marked_one_line_and_two_answers', async () => {
    const world = linkWorld()
    start(world.port)
    await openSheet()
    const sheet = screen.getByTestId('sheet')
    expect(sheet, 'the head names the session').toHaveTextContent(/Session \d+/)
    const host = screen.getByTestId('link-host')
    expect(host.textContent, 'the whole host is drawn').toBe('shop.example.com')
    expect(screen.getByTestId('link-domain').textContent, 'the facts’ span is marked').toBe('example.com')
    expect(screen.getByTestId('link-path').textContent).toBe('/inbox')
    expect(screen.getByTestId('link-item')).toHaveTextContent(
      'A program in this session asks to open this address on this phone.'
    )
    expect(
      screen.getByTestId('link-item').textContent,
      'the line never says that the computer asks, nor what Open does on this platform'
    ).not.toMatch(/computer|browser|Safari/i)
    expect(
      screen.getByTestId('link-item').querySelector('a, input, textarea'),
      'the address is plain text, never a link'
    ).toBeNull()
    expect(inFoot().getByRole('button', { name: 'Open' }), 'the control reads Open and nothing longer').toBeInTheDocument()
    expect(inFoot().getByRole('button', { name: 'Dismiss' })).toBeInTheDocument()
    expect(
      screen.queryByRole('button', { name: /Open the session/ }),
      'no second control that reads Open stands beside the guarded one'
    ).toBeNull()
    // No word names a program or an agent: the item comes from the session's own helper.
    expect(sheet.textContent ?? '').not.toMatch(/claude|agent|asked by/i)
  })

  it('draws_no_name_of_the_program_that_asked_though_the_item_carries_one', async () => {
    const world = linkWorld()
    // The item names a program, as any program of the session can, and nothing verified the name.
    world.controls.questions.callItself(world.questionId, 'Aurora Agent')
    start(world.port)
    const card = await screen.findByRole('button', { name: CARD })
    expect(document.body.textContent ?? '', 'the card names no program').not.toContain('Aurora Agent')
    await userEvent.click(card)
    await screen.findByTestId('link-host')
    expect(screen.getByTestId('sheet'), 'the head names the session and the computer').toHaveTextContent(/Session \d+/)
    expect(document.body.textContent ?? '', 'the sheet names no program').not.toContain('Aurora Agent')
    expect(screen.getByTestId('sheet').textContent ?? '').not.toMatch(/asked by/i)
  })

  it('shows_a_port_beside_the_host_and_marks_the_span_the_facts_give', async () => {
    const world = linkWorld()
    world.controls.linkItems.script(world.questionId, {
      outcome: 'facts',
      facts: factsOf(world.questionId, {
        host: 'a.b.example.co.uk',
        domain_start: 4,
        domain_end: 17,
        port: 8443,
        path: '/',
        drawn: 'a.b.example.co.uk:8443/'
      })
    })
    start(world.port)
    await openSheet()
    expect(screen.getByTestId('link-host').textContent).toBe('a.b.example.co.uk:8443')
    expect(screen.getByTestId('link-domain').textContent).toBe('example.co.uk')
    expect(screen.queryByTestId('link-path'), 'a path of one slash draws nothing').toBeNull()
  })

  it('offers_no_open_where_the_facts_disagree_with_themselves', async () => {
    const world = linkWorld()
    // The line that would be sent is not the line that would be drawn from the parts.
    world.controls.linkItems.script(world.questionId, {
      outcome: 'facts',
      facts: factsOf(world.questionId, { drawn: 'evil.example.net/inbox' })
    })
    start(world.port)
    await userEvent.click(await screen.findByRole('button', { name: CARD }))
    await screen.findByTestId('link-said')
    expect(screen.getByTestId('link-said')).toHaveTextContent(CANNOT_OPEN)
    expect(inFoot().queryByRole('button', { name: 'Open' })).toBeNull()
    expect(screen.queryByTestId('link-host')).toBeNull()
    expect(inFoot().getByRole('button', { name: 'Dismiss' })).toBeInTheDocument()
  })

  it('offers_no_open_where_the_span_is_outside_the_host', async () => {
    const world = linkWorld()
    world.controls.linkItems.script(world.questionId, {
      outcome: 'facts',
      facts: factsOf(world.questionId, { domain_end: 99 })
    })
    start(world.port)
    await userEvent.click(await screen.findByRole('button', { name: CARD }))
    await screen.findByTestId('link-said')
    expect(inFoot().queryByRole('button', { name: 'Open' })).toBeNull()
  })

  it('draws_the_second_item_only_after_next_request', async () => {
    const world = linkWorld()
    const second = world.controls.questions.raiseItem(SESSION_MAIN)
    world.controls.linkItems.script(
      second,
      {
        outcome: 'facts',
        facts: factsOf(second, { host: 'other.example.org', domain_start: 6, domain_end: 17, drawn: 'other.example.org/inbox' })
      }
    )
    start(world.port)
    await openSheet()
    expect(screen.getByTestId('link-host').textContent, 'the first item is the one that is held').toBe('shop.example.com')
    expect(screen.getByTestId('needs-you-step')).toHaveTextContent('Request 1 of 2')
    await stoodStill()
    await userEvent.click(inFoot().getByRole('button', { name: 'Dismiss' }))
    await screen.findByTestId('needs-you-ended')
    expect(screen.getByTestId('needs-you-ended')).toHaveTextContent(DISMISSED)
    await userEvent.click(screen.getByRole('button', { name: 'Next request' }))
    await waitFor(() => {
      expect(screen.getByTestId('link-host').textContent).toBe('other.example.org')
    })
    expect(world.controls.linkItems.opened, 'no press on the first item opened the second').toEqual([])
  })
})

describe('Open on a link item', () => {
  it('opens_the_line_the_page_drew_once_and_the_item_leaves', async () => {
    const world = linkWorld()
    start(world.port)
    await openSheet()
    await stoodStill()
    await userEvent.click(inFoot().getByRole('button', { name: 'Open' }))
    await screen.findByTestId('needs-you-ended')
    expect(world.controls.linkItems.opened).toEqual([
      {
        session_id: SESSION_MAIN,
        question_id: world.questionId,
        expected_revision: '2',
        drawn: 'shop.example.com/inbox'
      }
    ])
    expect(screen.getByTestId('needs-you-ended')).toHaveTextContent(OPENED)
    expect(inFoot().queryByRole('button', { name: 'Open' }), 'Open is gone with the item').toBeNull()
  })

  it('opens_nothing_for_a_second_press_while_the_first_open_runs', async () => {
    const world = linkWorld()
    let release: () => void = () => undefined
    world.gate.held = new Promise<void>((resolve) => {
      release = resolve
    })
    start(world.port)
    await openSheet()
    await stoodStill()
    const open = inFoot().getByRole('button', { name: 'Open' })
    await userEvent.click(open)
    await waitFor(() => {
      expect(world.calls.open).toBe(1)
      expect(open).toBeDisabled()
    })
    await userEvent.click(open)
    fireEvent.click(open)
    expect(world.calls.open, 'a press while an open runs asks for nothing').toBe(1)
    expect(inFoot().getByRole('button', { name: 'Dismiss' }), 'Dismiss is locked too').toBeDisabled()
    act(() => {
      release()
    })
    await screen.findByTestId('needs-you-ended')
    expect(world.controls.linkItems.opened, 'the stand-in opened it once').toHaveLength(1)
    expect(world.calls.open).toBe(1)
  })

  it('says_the_computer_may_still_list_the_item_and_offers_only_dismiss_where_the_end_was_not_confirmed', async () => {
    const world = linkWorld()
    world.controls.linkItems.answerNextOpen({ outcome: 'opened', ended: false })
    start(world.port)
    await openSheet()
    await stoodStill()
    await userEvent.click(inFoot().getByRole('button', { name: 'Open' }))
    await screen.findByTestId('link-said')
    expect(screen.getByTestId('link-said')).toHaveTextContent(OPENED_NOT_ENDED)
    expect(inFoot().queryByRole('button', { name: 'Open' }), 'nothing opens again').toBeNull()
    expect(inFoot().getByRole('button', { name: 'Dismiss' })).toBeEnabled()
    expect(world.controls.linkItems.opened).toHaveLength(1)
  })

  it('draws_the_consumed_words_with_dismiss_alone_for_a_sheet_whose_view_says_the_open_was_consumed', async () => {
    const world = linkWorld()
    world.controls.linkItems.script(world.questionId, { outcome: 'consumed' })
    start(world.port)
    await userEvent.click(await screen.findByRole('button', { name: CARD }))
    await screen.findByTestId('link-said')
    expect(screen.getByTestId('link-said')).toHaveTextContent(OPENED_NOT_ENDED)
    expect(inFoot().queryByRole('button', { name: 'Open' }), 'nothing opens again').toBeNull()
    expect(inFoot().getByRole('button', { name: 'Dismiss' })).toBeEnabled()
    expect(screen.queryByTestId('link-host'), 'the view gave no address, so none is drawn').toBeNull()
    expect(world.controls.linkItems.opened).toEqual([])
    await userEvent.click(inFoot().getByRole('button', { name: 'Dismiss' }))
    await screen.findByTestId('needs-you-ended')
    expect(screen.getByTestId('needs-you-ended')).toHaveTextContent(DISMISSED)
    expect(world.controls.linkItems.dismissed).toHaveLength(1)
  })

  it('keeps_dismiss_alone_where_the_end_was_not_confirmed_through_a_close_and_a_new_opening_of_the_sheet', async () => {
    const world = linkWorld()
    world.controls.linkItems.answerNextOpen({ outcome: 'opened', ended: false })
    start(world.port)
    await openSheet()
    await stoodStill()
    await userEvent.click(inFoot().getByRole('button', { name: 'Open' }))
    await screen.findByTestId('link-said')
    expect(screen.getByTestId('link-said')).toHaveTextContent(OPENED_NOT_ENDED)
    // The sheet is closed and, once it has gone, opened anew: nothing of the first sheet's state is left.
    await userEvent.click(screen.getByRole('button', { name: 'Close item' }))
    await waitFor(
      () => {
        expect(screen.queryByTestId('needs-you-sheet'), 'the sheet has gone').toBeNull()
      },
      { timeout: 3000 }
    )
    await userEvent.click(await screen.findByRole('button', { name: CARD }))
    await screen.findByTestId('link-said')
    expect(screen.getByTestId('link-said'), 'the new sheet says what the first one said').toHaveTextContent(OPENED_NOT_ENDED)
    expect(inFoot().queryByRole('button', { name: 'Open' }), 'a new sheet offers no Open for it').toBeNull()
    expect(inFoot().getByRole('button', { name: 'Dismiss' })).toBeEnabled()
    expect(world.controls.linkItems.opened, 'the address was handed over once').toHaveLength(1)
    await userEvent.click(inFoot().getByRole('button', { name: 'Dismiss' }))
    await screen.findByTestId('needs-you-ended')
    expect(world.controls.linkItems.dismissed).toEqual([
      { session_id: SESSION_MAIN, question_id: world.questionId, expected_revision: '2' }
    ])
    expect(world.controls.linkItems.opened).toHaveLength(1)
  })

  it('keeps an opened item consumed when the reply arrives in another section', async () => {
    const world = linkWorld()
    world.controls.linkItems.answerNextOpen({ outcome: 'opened', ended: false })
    let reply!: () => void
    const held = new Promise<void>((resolve) => {
      reply = resolve
    })
    start({
      ...world.port,
      linkItemOpen: async (params, opening) => {
        // The phone has opened the link. Hold only the reply to this sheet.
        const result = await world.port.linkItemOpen(params, opening)
        await held
        return result
      }
    })
    await openSheet()
    await stoodStill()
    await userEvent.click(inFoot().getByRole('button', { name: 'Open' }))
    await waitFor(() => expect(world.controls.linkItems.opened).toHaveLength(1))
    expect(inFoot().getByRole('button', { name: 'Dismiss' })).toBeDisabled()
    await userEvent.click(screen.getByRole('button', { name: 'Close item' }))
    await waitFor(() => expect(screen.queryByTestId('needs-you-sheet')).toBeNull(), { timeout: 3000 })
    const bar = () => within(screen.getByRole('navigation', { name: 'Sections' }))
    await userEvent.click(bar().getByRole('button', { name: /^Sessions/ }))
    await screen.findByRole('heading', { name: 'Sessions', level: 1 })
    await act(async () => {
      reply()
      await held
    })
    expect(screen.getByRole('heading', { level: 1 })).toHaveTextContent('Sessions')
    expect(screen.queryByTestId('needs-you-sheet')).toBeNull()

    await userEvent.click(bar().getByRole('button', { name: /^Needs you/ }))
    await userEvent.click(await screen.findByRole('button', { name: CARD }))
    expect(await screen.findByTestId('link-said')).toHaveTextContent(OPENED_NOT_ENDED)
    expect(inFoot().queryByRole('button', { name: 'Open' })).toBeNull()
    expect(world.calls).toEqual({ open: 1, dismiss: 0 })
    await userEvent.click(inFoot().getByRole('button', { name: 'Dismiss' }))
    expect(await screen.findByTestId('needs-you-ended')).toHaveTextContent(DISMISSED)
    expect(world.calls).toEqual({ open: 1, dismiss: 1 })
  })

  it.each<[LinkRefusalKind, string]>([
    ['ended', NO_LONGER_WAITING],
    ['unreachable', 'The computer cannot be reached.'],
    ['no_browser', 'This phone has no default browser.'],
    ['hand_off_failed', 'This phone could not open it.'],
    ['busy', 'This is already opening.']
  ])('says_one_sentence_for_an_open_that_the_phone_refused_as_%s', async (kind, words) => {
    const world = linkWorld()
    world.controls.linkItems.answerNextOpen({ outcome: 'refused', refusal: { kind } })
    start(world.port)
    await openSheet()
    await stoodStill()
    await userEvent.click(inFoot().getByRole('button', { name: 'Open' }))
    if (kind === 'ended') {
      await screen.findByTestId('needs-you-ended')
      expect(screen.getByTestId('needs-you-ended')).toHaveTextContent(words)
    } else {
      await screen.findByTestId('link-said')
      expect(screen.getByTestId('link-said')).toHaveTextContent(words)
      expect(inFoot().getByRole('button', { name: 'Dismiss' })).toBeEnabled()
    }
    expect(world.controls.linkItems.opened, 'a refused open leaves no open').toEqual([])
  })

  it('keeps_the_item_and_offers_open_again_where_the_phone_has_no_default_browser', async () => {
    const world = linkWorld()
    world.controls.linkItems.answerNextOpen({ outcome: 'refused', refusal: { kind: 'no_browser' } })
    start(world.port)
    await openSheet()
    await stoodStill()
    await userEvent.click(inFoot().getByRole('button', { name: 'Open' }))
    await screen.findByTestId('link-said')
    expect(screen.getByTestId('link-said')).toHaveTextContent('This phone has no default browser.')
    expect(screen.queryByTestId('needs-you-ended'), 'the item is not ended').toBeNull()
    expect(world.controls.linkItems.dismissed, 'nothing is dismissed or ended for it').toEqual([])
    expect(world.controls.linkItems.opened).toEqual([])
    expect(inFoot().getByRole('button', { name: 'Dismiss' })).toBeEnabled()
    // The person chose a browser and came back: Open stands again, and a press after the sheet's time opens.
    await stoodStill()
    await userEvent.click(inFoot().getByRole('button', { name: 'Open' }))
    await screen.findByTestId('needs-you-ended')
    expect(world.controls.linkItems.opened, 'the second press opened the line that was drawn').toHaveLength(1)
  })

  it('says_the_failure_in_its_own_words_where_the_request_itself_failed_and_opens_nothing', async () => {
    const world = linkWorld()
    const failing: HostPort = {
      ...world.port,
      linkItemOpen: () => Promise.reject(new Error('The host cannot be reached.'))
    }
    start(failing)
    await openSheet()
    await stoodStill()
    await userEvent.click(inFoot().getByRole('button', { name: 'Open' }))
    await screen.findByTestId('link-said')
    expect(screen.getByTestId('link-said')).toHaveTextContent(failureMessage(new Error('The host cannot be reached.')))
    expect(world.controls.linkItems.opened).toEqual([])
  })

  it('reads_the_item_again_where_it_changed_and_says_so', async () => {
    const world = linkWorld()
    world.controls.linkItems.answerNextOpen({ outcome: 'refused', refusal: { kind: 'changed' } })
    start(world.port)
    await openSheet()
    await stoodStill()
    let views = 0
    const view = world.port.linkItemView.bind(world.port)
    world.port.linkItemView = (params, opening) => {
      views += 1
      return view(params, opening)
    }
    await userEvent.click(inFoot().getByRole('button', { name: 'Open' }))
    await screen.findByTestId('link-said')
    expect(screen.getByTestId('link-said')).toHaveTextContent('This link changed. Check it again.')
    await waitFor(() => {
      expect(views, 'the facts are read again').toBeGreaterThan(0)
    })
    expect(world.controls.linkItems.opened).toEqual([])
  })
})

describe('Dismiss on a link item', () => {
  it('ends_the_item_by_its_session_question_and_revision_and_opens_nothing', async () => {
    const world = linkWorld()
    start(world.port)
    await openSheet()
    await userEvent.click(inFoot().getByRole('button', { name: 'Dismiss' }))
    await screen.findByTestId('needs-you-ended')
    expect(world.controls.linkItems.dismissed).toEqual([
      { session_id: SESSION_MAIN, question_id: world.questionId, expected_revision: '2' }
    ])
    expect(world.controls.linkItems.opened).toEqual([])
    expect(screen.getByTestId('needs-you-ended')).toHaveTextContent(DISMISSED)
  })

  it('locks_open_while_a_dismissal_runs_and_opens_nothing', async () => {
    const world = linkWorld()
    let release: () => void = () => undefined
    world.dismissalGate.held = new Promise<void>((resolve) => {
      release = resolve
    })
    start(world.port)
    await openSheet()
    await stoodStill()
    const open = inFoot().getByRole('button', { name: 'Open' })
    await userEvent.click(inFoot().getByRole('button', { name: 'Dismiss' }))
    await waitFor(() => {
      expect(world.calls.dismiss).toBe(1)
      expect(open).toBeDisabled()
    })
    await userEvent.click(open)
    fireEvent.click(open)
    expect(world.controls.linkItems.opened, 'a press while a dismissal runs hands nothing over').toEqual([])
    expect(inFoot().getByRole('button', { name: 'Dismiss' }), 'Dismiss is locked while it runs').toBeDisabled()
    act(() => {
      release()
    })
    await screen.findByTestId('needs-you-ended')
    expect(screen.getByTestId('needs-you-ended')).toHaveTextContent(DISMISSED)
    expect(world.controls.linkItems.opened, 'nothing was opened').toEqual([])
    expect(world.controls.linkItems.dismissed, 'the item was dismissed once').toHaveLength(1)
    expect(world.calls.dismiss).toBe(1)
  })
})

describe('an item whose address this phone does not offer', () => {
  it.each<[LinkRefusalKind, string]>([
    ['not_https', `${CANNOT_OPEN} It is not secure.`],
    ['bytes_outside_the_set', `${CANNOT_OPEN} It is not a web address.`],
    ['unparsable', `${CANNOT_OPEN} It is not a web address.`],
    ['unknown_suffix', `${CANNOT_OPEN} It names no known site.`],
    ['no_registrable_domain', `${CANNOT_OPEN} It names no known site.`],
    ['ip_address', `${CANNOT_OPEN} It names no known site.`],
    ['credentials', CANNOT_OPEN],
    ['bad_label', CANNOT_OPEN],
    ['trailing_dot', CANNOT_OPEN],
    ['punycode', CANNOT_OPEN],
    ['own_callback', CANNOT_OPEN]
  ])('says_the_item_cannot_be_opened_and_offers_only_dismiss_for_%s', async (kind, words) => {
    const world = linkWorld()
    // A refusal carries its kind alone. A malformed one that also carries text, which the contract no
    // longer allows, is built apart from the typed call: nothing of its text may reach the screen.
    const malformed = { kind, text: 'http://evil.example.net/‮bad' }
    world.controls.linkItems.script(world.questionId, { outcome: 'refused', refusal: malformed })
    start(world.port)
    await userEvent.click(await screen.findByRole('button', { name: CARD }))
    await screen.findByTestId('link-said')
    expect(screen.getByTestId('link-said').textContent).toBe(words)
    expect(inFoot().queryByRole('button', { name: 'Open' }), 'no control opens it').toBeNull()
    expect(inFoot().getByRole('button', { name: 'Dismiss' })).toBeInTheDocument()
    expect(screen.queryByTestId('link-host')).toBeNull()
    expect(document.body.textContent ?? '', 'the refused address never reaches the page').not.toContain('evil.example.net')
  })
})

describe('what the page keeps', () => {
  it('stores_nothing_of_the_address_after_a_view_an_open_and_a_dismissal', async () => {
    const world = linkWorld()
    const second = world.controls.questions.raiseItem(SESSION_MAIN)
    world.controls.linkItems.script(second, { outcome: 'facts', facts: factsOf(second) })
    start(world.port, window.localStorage)
    await openSheet()
    await stoodStill()
    const stored = (): string =>
      JSON.stringify([window.localStorage, window.sessionStorage].map((each) => Object.entries(each)))
    expect(stored(), 'a view stores no address content').not.toMatch(ADDRESS_CONTENT)
    await userEvent.click(inFoot().getByRole('button', { name: 'Open' }))
    await screen.findByTestId('needs-you-ended')
    expect(stored(), 'an open stores no address content').not.toMatch(ADDRESS_CONTENT)
    await userEvent.click(screen.getByRole('button', { name: 'Next request' }))
    await waitFor(() => {
      expect(inFoot().getByRole('button', { name: 'Dismiss' })).toBeEnabled()
    })
    await userEvent.click(inFoot().getByRole('button', { name: 'Dismiss' }))
    await screen.findByTestId('needs-you-ended')
    expect(world.controls.linkItems.opened).toHaveLength(1)
    expect(world.controls.linkItems.dismissed).toHaveLength(1)
    expect(stored(), 'a dismissal stores no address content').not.toMatch(ADDRESS_CONTENT)
    // An open and a dismissal are not submissions: no record of one stands in the submissions' key.
    expect(window.localStorage.getItem('kr.mobile.submissions') ?? '').not.toMatch(/link|Open|Dismiss/)
  })
})

describe('the clock of Open on the page’s own time', () => {
  it('opens_nothing_for_a_press_inside_the_time_after_the_facts_arrive_again_and_once_after_it', async () => {
    const world = linkWorld()
    start(world.port)
    await openSheet()
    await stoodStill()
    let views = 0
    const view = world.port.linkItemView.bind(world.port)
    world.port.linkItemView = (params, opening) => {
      views += 1
      return view(params, opening)
    }
    // The item is revised on the computer: the next read lists a new revision, and the facts are read again.
    world.controls.questions.revise(world.questionId, { question: 'A program asked to open another link.' })
    world.controls.linkItems.script(world.questionId, {
      outcome: 'facts',
      facts: factsOf(world.questionId, { revision: '3' })
    })
    // The read comes within one cadence. The page draws nothing of the old facts while the new ones are read,
    // so Open is away; it comes back with the facts that arrive, and those start the time again.
    await waitFor(
      () => {
        expect(views, 'the facts of the new revision are asked for').toBeGreaterThan(0)
      },
      { timeout: AGENT_READ_CADENCE_MS * 3 }
    )
    const open = await inFoot().findByRole('button', { name: 'Open' })
    await userEvent.click(open)
    expect(world.controls.linkItems.opened, 'a press just after the facts arrive opens nothing').toEqual([])
    await stoodStill()
    await userEvent.click(inFoot().getByRole('button', { name: 'Open' }))
    await screen.findByTestId('needs-you-ended')
    expect(world.controls.linkItems.opened, 'after the time it opens once').toHaveLength(1)
    expect(world.controls.linkItems.opened[0]?.expected_revision, 'it names the revision of the facts').toBe('3')
  })
})

describe('the clock of Open on a clock in hand', () => {
  /** Takes the clock in hand: the timers and `performance`, which `CommitButton` and the settle time read. */
  function takeTheClock(): void {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'performance'] })
  }

  /** Lets what a press or a read started run, with the clock in hand and no time passing. */
  async function flush(): Promise<void> {
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0)
    })
  }

  function pass(milliseconds: number): void {
    act(() => {
      vi.advanceTimersByTime(milliseconds)
    })
  }

  /** Where a control stands on a phone, which the stand-in page lacks. */
  const AT = { clientX: 195, clientY: 782 }

  function place(control: HTMLElement): HTMLElement {
    vi.spyOn(control, 'getBoundingClientRect').mockReturnValue({
      left: 24,
      top: 760,
      right: 366,
      bottom: 804,
      width: 342,
      height: 44,
      x: 24,
      y: 760,
      toJSON: () => ({})
    })
    return control
  }

  /** A complete tap of a pointer on the control. */
  function tap(control: HTMLElement): void {
    fireEvent.pointerDown(control, { ...AT, button: 0, pointerId: 1 })
    fireEvent.pointerUp(control, { ...AT, button: 0, pointerId: 1 })
    fireEvent.click(control, { ...AT, detail: 1 })
  }

  function openControl(): HTMLElement {
    return place(inFoot().getByRole('button', { name: 'Open' }))
  }

  /**
   * Takes the clock in hand and lets Open stand still on it. The sheet's own clock ran on the page's time, so
   * the moment from which a press counts is a reading of that time, and a press dated on the case's clock
   * before the clock has run on it again is refused whatever a cause does. A turn of the phone starts the
   * clock on the case's time, and one whole time later it has run on it.
   */
  async function standStillOnTheCaseClock(): Promise<void> {
    takeTheClock()
    act(() => {
      window.dispatchEvent(new Event('resize'))
    })
    await flush()
    pass(ANSWERS_SETTLE_MS)
  }

  it('opens_nothing_for_a_press_inside_the_time_after_the_sheet_opens_and_once_after_it', async () => {
    const world = linkWorld()
    start(world.port)
    await openSheet()
    await stoodStill()
    takeTheClock()
    act(() => {
      window.dispatchEvent(new Event('resize'))
    })
    await flush()
    expect(screen.getByTestId('needs-you-sheet')).toHaveAttribute('data-settled', 'false')
    pass(ANSWERS_SETTLE_MS - 1)
    tap(openControl())
    await flush()
    expect(world.controls.linkItems.opened, 'a press that began 1 ms short of the time opens nothing').toEqual([])
    // The refused press started the clock again: the next press comes one whole time after it.
    pass(ANSWERS_SETTLE_MS)
    tap(openControl())
    await flush()
    expect(world.controls.linkItems.opened, 'a press after the time opens once').toHaveLength(1)
  })

  it('opens_nothing_for_a_press_inside_the_time_after_the_application_returns_to_the_foreground', async () => {
    const world = linkWorld()
    start(world.port)
    await openSheet()
    await stoodStill()
    await standStillOnTheCaseClock()
    expect(screen.getByTestId('needs-you-sheet')).toHaveAttribute('data-settled', 'true')
    vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible')
    act(() => {
      document.dispatchEvent(new Event('visibilitychange'))
    })
    await flush()
    expect(screen.getByTestId('needs-you-sheet'), 'the return starts the time again').toHaveAttribute('data-settled', 'false')
    pass(ANSWERS_SETTLE_MS - 1)
    tap(openControl())
    await flush()
    expect(world.controls.linkItems.opened, 'a press just after the return opens nothing').toEqual([])
    pass(ANSWERS_SETTLE_MS)
    tap(openControl())
    await flush()
    expect(world.controls.linkItems.opened, 'after the time it opens once').toHaveLength(1)
  })

  /** The application comes back to the foreground, on the case's clock. */
  async function comeBack(): Promise<void> {
    vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible')
    act(() => {
      document.dispatchEvent(new Event('visibilitychange'))
    })
    await flush()
  }

  it('opens_nothing_for_a_press_inside_the_time_after_new_facts_of_the_same_size_arrive_at_the_same_revision', async () => {
    const world = linkWorld()
    start(world.port)
    await openSheet()
    await stoodStill()
    await standStillOnTheCaseClock()
    // The facts are asked for again at the return and held back: the line that stands is the old one, and it
    // takes a press, for the return's own time is over.
    let release: () => void = () => undefined
    world.viewGate.held = new Promise<void>((resolve) => {
      release = resolve
    })
    await comeBack()
    pass(600)
    const sheet = screen.getByTestId('needs-you-sheet')
    expect(sheet, 'the time that the return started is over').toHaveAttribute('data-settled', 'true')
    // The facts arrive: a host of the same length, at the same revision, so Open stays drawn and no frame moves.
    world.controls.linkItems.script(world.questionId, {
      outcome: 'facts',
      facts: factsOf(world.questionId, { host: 'mail.example.com', drawn: 'mail.example.com/inbox' })
    })
    await act(async () => {
      release()
      await vi.advanceTimersByTimeAsync(0)
    })
    expect(screen.getByTestId('link-host'), 'the new line is drawn').toHaveTextContent('mail.example.com')
    expect(sheet, 'the arrival starts the time again').toHaveAttribute('data-settled', 'false')
    tap(openControl())
    await flush()
    expect(world.controls.linkItems.opened, 'a press at once after the arrival opens nothing').toEqual([])
    pass(ANSWERS_SETTLE_MS)
    tap(openControl())
    await flush()
    expect(world.controls.linkItems.opened, 'a press 500 ms later opens the new line').toEqual([
      {
        session_id: SESSION_MAIN,
        question_id: world.questionId,
        expected_revision: '2',
        drawn: 'mail.example.com/inbox'
      }
    ])
  })

  it('opens_nothing_for_a_press_just_inside_the_time_after_a_return_while_no_facts_arrive', async () => {
    const world = linkWorld()
    start(world.port)
    await openSheet()
    await stoodStill()
    await standStillOnTheCaseClock()
    // The facts that the return asks for are held back for the whole case: nothing but the return starts the time.
    let release: () => void = () => undefined
    world.viewGate.held = new Promise<void>((resolve) => {
      release = resolve
    })
    await comeBack()
    expect(screen.getByTestId('needs-you-sheet'), 'the return starts the time again').toHaveAttribute('data-settled', 'false')
    pass(ANSWERS_SETTLE_MS - 1)
    tap(openControl())
    await flush()
    expect(world.controls.linkItems.opened, 'a press 499 ms after the return opens nothing').toEqual([])
    await act(async () => {
      release()
      await vi.advanceTimersByTimeAsync(0)
    })
  })
})
