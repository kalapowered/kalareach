/**
 * The sheet in which one request is answered: it answers the request it opened with, however the
 * list of requests changes while it is open, it locks while an answer is on its way and after it was
 * taken, and it steps to the next request only when the person asks (KR-REQ-13.07).
 */

import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it } from 'vitest'

import type { AgentApprovalInspectResult, PendingResource } from '@kalareach/protocol'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { QUESTION_SELECT } from '../../src/host/fake-questions'
import type { HostPort } from '../../src/host/port'
import { MobileApp } from '../../src/mobile/MobileApp'

afterEach(() => {
  cleanup()
})

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const SECOND = 'second-request'
const SECOND_WORDS = 'pnpm lint'

/** The card of the approval in the inbox: a paired device is served the host's words alone. */
const APPROVAL_CARD = /Review\. Waiting for you\. An approval is waiting for you\./
const QUESTION_CARD = /Review\. Waiting for you\. A question is waiting for an answer\./

/**
 * A paired device's host, whose session can come to hold a second approval, newer than the first, and
 * whose first approval can leave the list, or stay in it after it was answered. Answers are written
 * down and can be held back.
 */
function scripted({ channel = false }: { readonly channel?: boolean } = {}) {
  const { port, controls } = fakeHost()
  controls.reachAsPairedDevice()
  if (channel) controls.records.useChannel(SESSION_MAIN, 0)
  const state = { second: false, gone: false, stale: false }
  const answers: string[] = []
  const answered: string[] = []
  const questionsAsked: string[] = []
  let gate: Promise<void> | null = null
  let open: () => void = () => undefined
  let template: PendingResource | null = null
  let firstRead: AgentApprovalInspectResult | null = null

  const listed = port.sessionAgents.bind(port)
  const inspect = port.approvalInspect.bind(port)
  const respond = port.approvalRespond.bind(port)
  const answerQuestion = port.questionAnswer.bind(port)

  const wrapped: HostPort = {
    ...port,
    sessionAgents: async (sessionId, opening) => {
      const found = await listed(sessionId, opening)
      template ??=
        found.resources.find((each) => each.kind === 'approval' && each.state === 'pending') ?? null
      if (template === null) return found
      const first = template
      let resources = found.resources
      // The first request is no longer listed: another device answered it.
      if (state.gone) resources = resources.filter((each) => each.resource_id !== first.resource_id)
      // The host still lists the first request, as it does until its next read, though it was answered.
      if (state.stale && !resources.some((each) => each.resource_id === first.resource_id && each.state === 'pending')) {
        resources = [...resources.filter((each) => each.resource_id !== first.resource_id), first]
      }
      if (state.second) {
        const newer: PendingResource = {
          ...first,
          resource_id: SECOND,
          recorded_at: String(Number(first.recorded_at) + 1000)
        }
        resources = [...resources, newer]
      }
      return { ...found, resources }
    },
    approvalInspect: async (params) => {
      if (params.resource_id !== SECOND) {
        const found = await inspect(params)
        firstRead ??= found
        return found
      }
      if (firstRead === null) throw new Error('the first request was never read')
      return {
        ...firstRead,
        decoding: {
          ...firstRead.decoding,
          projection: { ...firstRead.decoding.projection, summary: SECOND_WORDS }
        }
      }
    },
    approvalRespond: async (params) => {
      answers.push(params.resource_id)
      if (gate !== null) await gate
      const settled = await respond(params)
      answered.push(params.resource_id)
      return settled
    },
    questionAnswer: async (params, opening, acknowledged) => {
      questionsAsked.push(params.question_id)
      if (gate !== null) await gate
      return answerQuestion(params, opening, acknowledged)
    }
  }

  return {
    port: wrapped,
    controls,
    state,
    answers,
    answered,
    questionsAsked,
    /** From now on an answer waits until `release` is called. */
    hold: () => {
      gate = new Promise<void>((resolve) => {
        open = resolve
      })
    },
    release: () => {
      open()
    }
  }
}

/** Starts the phone on its inbox. */
function start(port: HostPort): void {
  render(
    <AppProvider port={port}>
      <MobileApp surface="ios" storage={null} />
    </AppProvider>
  )
}

/** Opens the sheet of the first approval, and gives its card. */
async function openApproval(port: HostPort): Promise<HTMLElement> {
  start(port)
  await userEvent.click(await screen.findByRole('button', { name: APPROVAL_CARD }))
  return screen.findByTestId('approval')
}

/** Opens the sheet of the question the build session waits on, and gives its card. */
async function openQuestion(port: HostPort): Promise<HTMLElement> {
  start(port)
  await userEvent.click(await screen.findByRole('button', { name: QUESTION_CARD }))
  return screen.findByTestId('question')
}

/** Has every read that happens while the page is shown happen now. */
async function readNow(): Promise<void> {
  await act(async () => {
    document.dispatchEvent(new Event('visibilitychange'))
    await Promise.resolve()
  })
}

/** Waits until the sheet has left the screen. */
async function sheetGone(): Promise<void> {
  await waitFor(() => {
    expect(screen.queryByTestId('sheet')).toBeNull()
  })
}

describe('the sheet holds one request', () => {
  it('the_sheet_answers_the_request_it_shows_when_a_newer_one_arrives', async () => {
    const { port, state, answers } = scripted()
    const approval = await openApproval(port)
    const opened = approval.getAttribute('data-resource')
    expect(opened).not.toBeNull()
    expect(opened).not.toBe(SECOND)

    // A newer request arrives, and the sheet reads the session's requests again.
    state.second = true
    await readNow()
    await waitFor(() => {
      expect(screen.getByTestId('needs-you-step')).toHaveTextContent(/^Request \d of 2$/)
    })

    // It still shows the request it opened with, and only that one.
    const shown = screen.getAllByTestId('approval')
    expect(shown).toHaveLength(1)
    expect(shown[0]).toHaveAttribute('data-resource', opened)
    expect(screen.queryByText(SECOND_WORDS)).toBeNull()

    await userEvent.click(within(shown[0]).getByRole('button', { name: 'Allow once' }))
    await waitFor(() => {
      expect(answers).toHaveLength(1)
    })
    expect(answers[0]).toBe(opened)
  })

  it('the_question_sheet_answers_the_question_it_shows_while_another_is_listed', async () => {
    const { port, controls, questionsAsked } = scripted()
    const question = await openQuestion(port)
    // The build session waits on two questions: the sheet opened with the first of them.
    await waitFor(() => {
      expect(screen.getByTestId('needs-you-step')).toHaveTextContent(/^Request 1 of 2$/)
    })
    expect(question).toHaveAttribute('data-question', QUESTION_SELECT)
    expect(screen.getAllByTestId('question')).toHaveLength(1)

    await userEvent.click(within(question).getByRole('radio', { name: 'main' }))
    await userEvent.click(within(question).getByRole('button', { name: 'Send answer' }))
    await waitFor(() => {
      expect(controls.questions.sent).toHaveLength(1)
    })
    expect(questionsAsked).toEqual([QUESTION_SELECT])
    expect(controls.questions.sent[0]?.question_id).toBe(QUESTION_SELECT)
  })

  it('a_second_press_sends_nothing_while_an_answer_is_on_its_way', async () => {
    const { port, answers, hold, release } = scripted()
    hold()
    const approval = await openApproval(port)
    const allow = await within(approval).findByRole('button', { name: 'Allow once' })
    await userEvent.click(allow)
    await waitFor(() => {
      expect(answers).toHaveLength(1)
    })
    // A second and a third press send no second answer.
    await userEvent.click(allow)
    await userEvent.click(allow)
    expect(answers).toHaveLength(1)
    // The decision is locked until the host has answered.
    expect(allow).toBeDisabled()
    release()
  })

  it('a_second_press_of_send_sends_nothing_while_a_question_answer_is_on_its_way', async () => {
    const { port, questionsAsked, hold, release } = scripted()
    hold()
    const question = await openQuestion(port)
    await userEvent.click(within(question).getByRole('radio', { name: 'main' }))
    const send = within(question).getByRole('button', { name: 'Send answer' })
    await userEvent.click(send)
    await waitFor(() => {
      expect(questionsAsked).toHaveLength(1)
    })
    await userEvent.click(send)
    await userEvent.click(send)
    expect(questionsAsked).toHaveLength(1)
    expect(send).toBeDisabled()
    release()
  })

  it('keeps_a_request_locked_after_the_sheet_is_closed_and_opened_and_until_a_read_drops_it', async () => {
    const { port, state, answers, answered, hold, release } = scripted()
    hold()
    const approval = await openApproval(port)
    await userEvent.click(await within(approval).findByRole('button', { name: 'Allow once' }))
    await waitFor(() => {
      expect(answers).toHaveLength(1)
    })

    // The sheet is closed and opened again while the answer is on its way.
    await userEvent.click(screen.getByRole('button', { name: 'Close item' }))
    await sheetGone()
    await userEvent.click(await screen.findByRole('button', { name: APPROVAL_CARD }))
    const again = await screen.findByTestId('approval')
    const allow = await within(again).findByRole('button', { name: 'Allow once' })
    await userEvent.click(allow)
    expect(answers).toHaveLength(1)
    expect(allow).toBeDisabled()

    // The host takes the answer but still lists the request until its next read: the request stays
    // locked, and a press sends nothing.
    state.stale = true
    release()
    await waitFor(() => {
      expect(answered).toHaveLength(1)
    })
    await readNow()
    await userEvent.click(within(await screen.findByTestId('approval')).getByRole('button', { name: 'Allow once' }))
    expect(answers).toHaveLength(1)
    expect(within(screen.getByTestId('approval')).getByRole('button', { name: 'Allow once' })).toBeDisabled()

    // A read that no longer lists it drops it.
    state.stale = false
    await readNow()
    await screen.findByTestId('needs-you-ended')
  })

  it('steps_to_the_next_request_only_after_the_present_one_has_ended', async () => {
    const { port, state, answers } = scripted()
    const approval = await openApproval(port)
    const opened = approval.getAttribute('data-resource')
    state.second = true
    await readNow()
    await waitFor(() => {
      expect(screen.getByTestId('needs-you-step')).toHaveTextContent(/^Request \d of 2$/)
    })
    // Nothing offers the next request while the present one waits.
    expect(screen.queryByRole('button', { name: /^Next request/ })).toBeNull()
    const live = screen.getByTestId('needs-you-live')
    expect(live).toBeEmptyDOMElement()

    await userEvent.click(within(approval).getByRole('button', { name: 'Allow once' }))
    await waitFor(() => {
      expect(answers).toEqual([opened])
    })
    await screen.findByTestId('needs-you-ended')
    // The place for what changes was there from the first draw, and now says what happened.
    expect(screen.getByTestId('needs-you-live')).toBe(live)
    expect(live).toHaveTextContent('This request is no longer waiting.')
    // The next request has not taken the place of the one that ended: the person steps to it, and
    // the focus is on the control that does it, not on the page behind.
    expect(screen.queryByText(SECOND_WORDS)).toBeNull()
    const next = await screen.findByRole('button', { name: /^Next request/ })
    await waitFor(() => {
      expect(next).toHaveFocus()
    })
    await userEvent.click(next)
    expect(await screen.findByText(SECOND_WORDS)).toBeInTheDocument()
    expect(screen.getByTestId('approval')).toHaveAttribute('data-resource', SECOND)
    // And the focus goes to the new request's heading.
    await waitFor(() => {
      expect(screen.getByRole('heading', { name: SECOND_WORDS })).toHaveFocus()
    })
  })

  it('stays_on_the_line_that_says_another_device_answered_and_closes_only_on_a_press', async () => {
    const { port, state } = scripted()
    await openApproval(port)
    state.gone = true
    await readNow()
    await screen.findByTestId('needs-you-ended')
    // Nothing is left to step to, so the line offers Close.
    expect(screen.queryByRole('button', { name: /^Next request/ })).toBeNull()
    const close = screen.getByRole('button', { name: 'Close' })
    await readNow()
    await readNow()
    expect(screen.getByTestId('sheet')).toHaveAttribute('data-open', 'true')
    expect(screen.getByTestId('needs-you-ended')).toBeInTheDocument()
    await userEvent.click(close)
    await sheetGone()
  })

  it('shows_a_request_that_arrives_after_an_empty_first_read_only_after_next_request', async () => {
    const { port, state } = scripted()
    // The first read of the session lists no request.
    state.gone = true
    start(port)
    await userEvent.click(await screen.findByRole('button', { name: APPROVAL_CARD }))
    await screen.findByTestId('needs-you-nothing')

    state.gone = false
    state.second = true
    await readNow()
    const next = await screen.findByRole('button', { name: /^Next request/ })
    expect(screen.queryByTestId('approval')).toBeNull()
    await userEvent.click(next)
    expect(await screen.findByTestId('approval')).toBeInTheDocument()
  })

  it('clears_the_ended_mark_when_the_held_request_is_listed_again', async () => {
    const { port, state } = scripted()
    const approval = await openApproval(port)
    const opened = approval.getAttribute('data-resource')
    state.gone = true
    await readNow()
    await screen.findByTestId('needs-you-ended')
    state.gone = false
    await readNow()
    await waitFor(() => {
      expect(screen.queryByTestId('needs-you-ended')).toBeNull()
    })
    expect(screen.getByTestId('approval')).toHaveAttribute('data-resource', opened)
  })

  it('says_that_a_channel_took_the_answer_and_the_host_cannot_confirm_it', async () => {
    const { port } = scripted({ channel: true })
    const approval = await openApproval(port)
    await userEvent.click(within(approval).getByRole('button', { name: 'Allow once' }))
    const line = await screen.findByTestId('approval-unconfirmed')
    expect(line).toHaveTextContent('The host cannot tell whether Claude Code took the answer to this request.')
  })
})

describe('the request, as the sheet draws it', () => {
  it('shows_what_the_decoder_read_who_read_it_and_what_the_agent_sent_before_any_decision', async () => {
    const { port } = scripted()
    const approval = await openApproval(port)
    const readBy = within(approval).getByTestId('approval-read-by')
    const source = within(approval).getByTestId('approval-source')
    const authority = within(approval).getByTestId('approval-authority')
    const first = within(approval).getAllByRole('button', { name: /^Allow|^Deny/ })[0]
    expect(readBy).toHaveTextContent(/Read by .* from .*/)
    expect(source.textContent).toContain('scripts/release.sh')
    // The source stands in the page itself, not behind a control that has to be opened.
    expect(source.closest('details')).toBeNull()
    const follows = (earlier: Element, later: Element | undefined): boolean =>
      later !== undefined && (earlier.compareDocumentPosition(later) & Node.DOCUMENT_POSITION_FOLLOWING) !== 0
    expect(follows(within(approval).getByRole('heading'), readBy)).toBe(true)
    expect(follows(readBy, source)).toBe(true)
    expect(follows(source, authority)).toBe(true)
    expect(follows(authority, first)).toBe(true)
  })

  it('names_the_asker_of_the_request_in_the_header_and_not_the_program_in_the_session', async () => {
    const { port } = scripted()
    await openApproval(port)
    const header = document.querySelector('.dialog-header')
    expect(header).not.toBeNull()
    // An approval is named by the instance it came from.
    expect(header).toHaveTextContent(/openai\.codex · /)
  })

  it('names_the_verified_asker_of_a_question_in_the_header', async () => {
    const { port } = scripted()
    await openQuestion(port)
    const header = document.querySelector('.dialog-header')
    // The program the worker verified, not the program in the session's foreground.
    await waitFor(() => {
      expect(header).toHaveTextContent(/claude · /)
    })
    expect(header).not.toHaveTextContent('Codex')
  })

  it('keeps_its_title_and_body_in_place_but_out_of_reach_while_it_leaves', async () => {
    const { port } = scripted()
    await openApproval(port)
    await userEvent.click(screen.getByRole('button', { name: 'Close item' }))
    const sheet = screen.getByTestId('sheet')
    expect(within(sheet).getByRole('heading', { level: 2 })).toHaveTextContent(/Session/)
    const body = within(sheet).getByTestId('needs-you-sheet')
    expect(body.closest('[inert]')).not.toBeNull()
    await sheetGone()
  })
})
