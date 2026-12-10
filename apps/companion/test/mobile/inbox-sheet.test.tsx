/**
 * The sheet in which one request is answered: it answers the request it opened with, however the
 * list of requests changes while it is open, it locks while an answer is on its way and after it was
 * taken, and it steps to the next request only when the person asks (KR-REQ-13.07).
 */

import {
  act,
  cleanup,
  render,
  screen,
  waitFor,
  within,
  type BoundFunctions,
  type queries
} from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it } from 'vitest'

import type { AgentApprovalInspectResult, PendingResource, Receipt } from '@kalareach/protocol'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { QUESTION_SELECT } from '../../src/host/fake-questions'
import type { HostInbox, HostPort, HostRow } from '../../src/host/port'
import { receivedFailure } from '../../src/host/tauri'
import { MobileApp } from '../../src/mobile/MobileApp'
import { KEPT_UNSURE_WORDS } from '../../src/model/questions'

afterEach(() => {
  cleanup()
})

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const SECOND = 'second-request'
const SECOND_WORDS = 'pnpm lint'
const LATER_QUESTION = 'b1000000-0000-4000-8000-0000000000ff'
const REVISED_WORDS = 'Which branch should the hotfix be cut from?'
/** The item of a question that the main session waits on, beside its approval. */
const MAIN_QUESTION = 'attention.pending_input|~main-session'
const ON_ITS_WAY = 'Your answer is on its way.'
const MAY_HAVE_ARRIVED =
  'Your answer may have reached the host. This request stays locked until the host confirms what happened.'
const KEPT_HERE =
  'A copy of your answer is kept on this phone. The host has not confirmed it. Review it under Answers kept on this device.'
const NOT_TAKEN = 'The host did not take your answer. You can answer again.'
const COPY_GONE = 'The saved copy is gone. The host still lists this request.'
const HOST_TOOK = 'The host took your answer.'
/** The action that the host makes of an answer that it holds and has not finished with. */
const HELD_ACTION = 'c1000000-0000-4000-8000-0000000000aa'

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
const LAPTOP: HostRow = { ...STUDIO, reference: 'laptop-reference', in_use: false, name: 'laptop' }
/** The key of the card that the laptop's own approval has. */
const LAPTOP_APPROVAL = 'attention.pending_approval|~laptop-1'

/** The inbox native code holds of the laptop: one approval, which waits in the same session id as the studio's. */
function laptopInbox(): HostInbox {
  const now = Date.now()
  return {
    reference: LAPTOP.reference,
    name: 'laptop',
    inbox_epoch: 3,
    read_serial: 7,
    read_at_ms: now,
    result: {
      items: [
        {
          key: LAPTOP_APPROVAL,
          rule: 'attention.pending_approval',
          source: 'semantic',
          level: 'urgent',
          session_id: SESSION_MAIN,
          summary: 'Claude asks to push the release branch',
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
      ],
      more: false,
      dropped: '0',
      gaps: [],
      quiet_hours: null,
      quiet_hours_provable: true,
      quiet_now: false
    },
    sessions: [{ session_id: SESSION_MAIN, display_number: '7' }]
  }
}

/** What the host's record of an action says: a state, at a revision. */
function recordOf(action: string, state: Receipt['state'], revision: string): Receipt {
  return {
    accepted_deadline_ms: null,
    action_id: action,
    actor_id: 'device-1',
    error: null,
    method: 'agent.approval.respond',
    method_version: 1,
    payload_digest: 'f'.repeat(64),
    reason: null,
    revision,
    state,
    updated_at_ms: '1'
  }
}

/** The card of the approval in the inbox: a paired device is served the host's words alone. */
const APPROVAL_CARD = /Review\. Waiting for you\. An approval is waiting for you\./
const QUESTION_CARD = /Review\. Waiting for you\. A question is waiting for an answer\./

/**
 * A paired device's host, whose session can come to hold a second approval, newer than the first, and
 * whose first approval can leave the list, or stay in it after it was answered. Answers are written
 * down and can be held back.
 */
function scripted({
  channel = false,
  mainQuestion = false
}: { readonly channel?: boolean; readonly mainQuestion?: boolean } = {}) {
  const { port, controls } = fakeHost()
  controls.reachAsPairedDevice()
  if (channel) controls.records.useChannel(SESSION_MAIN, 0)
  const state = {
    second: false,
    gone: false,
    stale: false,
    /** A later question is listed beside the question that the sheet shows. */
    later: false,
    /** The host cannot say what became of an approval's answer. */
    unknown: false,
    /** The host answers an approval's answer with a result that states no outcome. */
    unknownResult: false,
    /** The host has an approval's answer and has not finished with it: the receipts script the rest. */
    holdsAnswer: false,
    /** An answer to the question fails and the host cannot say what became of it. */
    questionUnknown: false,
    /** The send of a kept answer fails and the host cannot say what became of it. */
    keptUnknown: false,
    /** The host still lists the question that was answered, as it does until its next read. */
    questionStale: false,
    /** The question is revised as the answer reaches the host, so the host refuses it. */
    reviseOnSend: false,
    /** The approval's card has left the list. */
    cardGone: false
  }
  const sentKept: string[] = []
  const answers: string[] = []
  const answered: string[] = []
  const questionsAsked: string[] = []
  let gate: Promise<void> | null = null
  let open: () => void = () => undefined
  let template: PendingResource | null = null
  let firstRead: AgentApprovalInspectResult | null = null
  let firstQuestion: Awaited<ReturnType<HostPort['questionRead']>>['questions'][number] | null = null
  /** What the next reads of the held answer's record say, one for each read, then the last for ever. */
  const receipts: Receipt['state'][] = []
  const recordsRead: string[] = []

  const listed = port.sessionAgents.bind(port)
  const inspect = port.approvalInspect.bind(port)
  const respond = port.approvalRespond.bind(port)
  const answerQuestion = port.questionAnswer.bind(port)
  const readQuestions = port.questionRead.bind(port)
  const readAttention = port.attentionRead.bind(port)
  const sendKept = port.questionSendKept.bind(port)

  const wrapped: HostPort = {
    ...port,
    attentionRead: async (params) => {
      const answered = await readAttention(params)
      const input = answered.value.items.find((each) => each.rule === 'attention.pending_input')
      let items = answered.value.items
      if (mainQuestion && input !== undefined) {
        items = [...items, { ...input, key: MAIN_QUESTION, session_id: SESSION_MAIN }]
      }
      if (state.cardGone) items = items.filter((each) => each.rule !== 'attention.pending_approval')
      return { key: answered.key, value: { ...answered.value, items } }
    },
    actionRead: (params) => {
      recordsRead.push(params.action_id)
      const next = receipts.length > 1 ? receipts.shift() : receipts[0]
      return Promise.resolve({
        receipt: recordOf(params.action_id, next ?? 'accepted', String(10 + recordsRead.length)),
        result: null
      })
    },
    questionRead: async (params, opening) => {
      const found = await readQuestions(params, opening)
      const first = found.questions.find((each) => each.state === 'pending')
      firstQuestion ??= first ?? null
      if (state.questionStale && firstQuestion !== null && params.question_id === null) {
        const held = firstQuestion
        const listedAgain = found.questions.some(
          (each) => each.question_id === held.question_id && each.state === 'pending'
        )
        if (!listedAgain) {
          // The host lists it where it listed it before, ahead of the questions that came after.
          return { ...found, questions: [held, ...found.questions.filter((each) => each.question_id !== held.question_id)] }
        }
      }
      if (!state.later || params.question_id !== null || first === undefined) return found
      const newer = {
        ...first,
        question_id: LATER_QUESTION,
        question: 'Which tag should be pushed?',
        created_at_ms: String(Number(first.created_at_ms) + 1000)
      }
      return { ...found, questions: [...found.questions, newer] }
    },
    questionSendKept: async (which) => {
      sentKept.push(which.questionId)
      if (gate !== null) await gate
      if (state.keptUnknown) {
        // eslint-disable-next-line @typescript-eslint/only-throw-error -- native code's refusal is data
        throw receivedFailure({
          code: 'OUTCOME_UNKNOWN',
          message: 'The host could not confirm what became of the answer',
          user_action: 'none',
          retry: 'outcome_unknown',
          outcome: 'unknown'
        })
      }
      return sendKept(which)
    },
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
      if (state.unknown) {
        // eslint-disable-next-line @typescript-eslint/only-throw-error -- native code's refusal is data
        throw receivedFailure({
          code: 'OUTCOME_UNKNOWN',
          message: 'The host could not confirm what became of the answer',
          user_action: 'none',
          retry: 'outcome_unknown',
          outcome: 'unknown'
        })
      }
      if (state.holdsAnswer) {
        // The host has the answer and has not finished with it: it is still listed.
        return { receipt: recordOf(HELD_ACTION, 'accepted', '1'), value: null, action_id: HELD_ACTION }
      }
      if (state.unknownResult) {
        // The host answers with the action's identity and no outcome.
        return { receipt: null, value: null, action_id: HELD_ACTION }
      }
      const settled = await respond(params)
      answered.push(params.resource_id)
      return settled
    },
    questionAnswer: async (params, opening, acknowledged) => {
      questionsAsked.push(params.question_id)
      if (gate !== null) await gate
      if (state.questionUnknown) {
        // eslint-disable-next-line @typescript-eslint/only-throw-error -- native code's refusal is data
        throw receivedFailure({
          code: 'OUTCOME_UNKNOWN',
          message: 'The host could not confirm what became of the answer',
          user_action: 'none',
          retry: 'outcome_unknown',
          outcome: 'unknown'
        })
      }
      if (state.reviseOnSend) {
        state.reviseOnSend = false
        controls.questions.revise(params.question_id, { question: REVISED_WORDS })
      }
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
    sentKept,
    receipts,
    recordsRead,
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

/** The sheet's foot, where the answers stand. */
function inFoot(): BoundFunctions<typeof queries> {
  return within(screen.getByTestId('needs-you-foot'))
}

/** The answers of the foot take a press only after they have stood still: waits until they do. */
async function stoodStill(): Promise<void> {
  await waitFor(() => {
    expect(screen.getByTestId('needs-you-sheet')).toHaveAttribute('data-settled', 'true')
  })
}

/** Opens the sheet of the first approval, and gives its card. */
async function openApproval(port: HostPort): Promise<HTMLElement> {
  start(port)
  await userEvent.click(await screen.findByRole('button', { name: APPROVAL_CARD }))
  const card = await screen.findByTestId('approval')
  await stoodStill()
  return card
}

/** Opens the sheet of the question the build session waits on, and gives its card. */
async function openQuestion(port: HostPort): Promise<HTMLElement> {
  start(port)
  await userEvent.click(await screen.findByRole('button', { name: QUESTION_CARD }))
  const card = await screen.findByTestId('question')
  await stoodStill()
  return card
}

/** The card or line of the item that `key` starts, as the list draws it. */
async function openedBy(key: string): Promise<Element> {
  return waitFor(() => {
    const found = document.querySelector(`[data-attention^="${key}"]`)
    if (found === null) throw new Error(`the list draws nothing for ${key}`)
    return found
  })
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
    expect(shown[0]?.getAttribute('data-resource')).toBe(opened)
    expect(screen.queryByText(SECOND_WORDS)).toBeNull()

    await userEvent.click(inFoot().getByRole('button', { name: 'Allow once' }))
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
    expect(question.getAttribute('data-question')).toBe(QUESTION_SELECT)
    expect(screen.getAllByTestId('question')).toHaveLength(1)

    await userEvent.click(within(question).getByRole('radio', { name: 'main' }))
    await userEvent.click(inFoot().getByRole('button', { name: 'Send answer' }))
    await waitFor(() => {
      expect(controls.questions.sent).toHaveLength(1)
    })
    expect(questionsAsked).toEqual([QUESTION_SELECT])
    expect(controls.questions.sent[0]?.question_id).toBe(QUESTION_SELECT)
  })

  it('a_second_press_sends_nothing_while_an_answer_is_on_its_way', async () => {
    const { port, answers, hold, release } = scripted()
    hold()
    await openApproval(port)
    const allow = await inFoot().findByRole('button', { name: 'Allow once' })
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
    const send = inFoot().getByRole('button', { name: 'Send answer' })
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
    await openApproval(port)
    await userEvent.click(await inFoot().findByRole('button', { name: 'Allow once' }))
    await waitFor(() => {
      expect(answers).toHaveLength(1)
    })

    // The sheet is closed and opened again while the answer is on its way.
    await userEvent.click(screen.getByRole('button', { name: 'Close item' }))
    await sheetGone()
    await userEvent.click(await screen.findByRole('button', { name: APPROVAL_CARD }))
    const allow = await inFoot().findByRole('button', { name: 'Allow once' })
    await stoodStill()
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
    await screen.findByTestId('approval')
    await userEvent.click(inFoot().getByRole('button', { name: 'Allow once' }))
    expect(answers).toHaveLength(1)
    expect(inFoot().getByRole('button', { name: 'Allow once' })).toBeDisabled()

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

    await userEvent.click(inFoot().getByRole('button', { name: 'Allow once' }))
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
    await openApproval(port)
    await userEvent.click(inFoot().getByRole('button', { name: 'Allow once' }))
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
    // The answers stand in the foot, after the body: a screen reader meets them after the message,
    // and the focus follows the same order, since nothing sets a tab index of its own.
    const foot = screen.getByTestId('needs-you-foot')
    const authority = within(foot).getByTestId('approval-authority')
    const first = within(foot).getAllByRole('button', { name: /^Allow|^Deny/ })[0]
    expect(readBy).toHaveTextContent(/Read by .* from .*/)
    expect(source.textContent).toContain('scripts/release.sh')
    // The source stands in the page itself, not behind a control that has to be opened.
    expect(source.closest('details')).toBeNull()
    const follows = (earlier: Element, later: Element | undefined): boolean =>
      later !== undefined && (earlier.compareDocumentPosition(later) & Node.DOCUMENT_POSITION_FOLLOWING) !== 0
    expect(follows(within(approval).getByRole('heading'), readBy)).toBe(true)
    expect(follows(readBy, source)).toBe(true)
    expect(follows(source, foot)).toBe(true)
    expect(follows(source, authority)).toBe(true)
    expect(follows(authority, first)).toBe(true)
    expect(document.querySelectorAll('.sheet [tabindex]:not([tabindex="-1"]):not([tabindex="0"])')).toHaveLength(0)
  })

  it('names_the_foots_answers_by_the_heading_of_the_request_they_answer', async () => {
    const { port } = scripted()
    const approval = await openApproval(port)
    const heading = within(approval).getByRole('heading')
    expect(heading.id, 'the heading can be named').not.toBe('')
    // The group's label is a reference to the heading, not words of its own.
    const group = inFoot().getByRole('group', { name: heading.textContent })
    expect(group.getAttribute('aria-labelledby')).toBe(heading.id)
    expect(within(group).getByRole('button', { name: 'Allow once' })).toBeInTheDocument()
    // The sentence about what an answer allows is the first part of the block that commits, before the
    // group of answers that it speaks of: it is no longer one of the group's rows.
    const sentence = inFoot().getByTestId('approval-authority')
    expect(group.contains(sentence)).toBe(false)
    expect(
      sentence.compareDocumentPosition(group) & Node.DOCUMENT_POSITION_FOLLOWING,
      'the sentence comes before the answers'
    ).toBeGreaterThan(0)
  })

  it('draws_every_decision_as_a_neutral_button_and_none_as_the_strong_one', async () => {
    const { port } = scripted()
    await openApproval(port)
    const decisions = Array.from(
      screen.getByTestId('needs-you-foot').querySelectorAll('.approval-decisions [data-option]')
    )
    const strong = decisions
      .filter((each) => each.classList.contains('btn-primary'))
      .map((each) => each.getAttribute('data-option'))
    expect(strong, 'no decision takes the strong look').toEqual([])
    expect(decisions.length, 'the decisions stand in the foot, each as a button of its own').toBeGreaterThan(1)
  })

  it('keeps_the_foot_the_same_set_of_children_before_and_after_an_answer_is_sent', async () => {
    const { port, answers, hold, release } = scripted()
    hold()
    await openApproval(port)
    const shape = (): string =>
      Array.from(screen.getByTestId('needs-you-foot').querySelectorAll('*'))
        .map((each) => `${each.tagName}:${each.getAttribute('data-testid') ?? each.getAttribute('data-option') ?? ''}`)
        .join(' ')
    const before = shape()
    await userEvent.click(await inFoot().findByRole('button', { name: 'Allow once' }))
    await waitFor(() => {
      expect(answers).toHaveLength(1)
    })
    expect(shape(), 'the foot holds the same set of children after the answer is sent').toBe(before)
    release()
  })

  it('names_the_asker_of_the_request_in_the_header_and_not_the_program_in_the_session', async () => {
    const { port } = scripted()
    await openApproval(port)
    const header = document.querySelector('.dialog-header')
    expect(header).not.toBeNull()
    // An approval is named by the instance it came from, once the sheet has read the request.
    await waitFor(() => {
      expect(header).toHaveTextContent(/openai\.codex · /)
    })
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

  it('keeps_the_time_the_request_has_waited_under_details_and_not_above_the_decisions', async () => {
    const { port } = scripted()
    const approval = await openApproval(port)
    // What stands above the decisions has the same words at every read.
    expect(within(approval).getByTestId('approval-read-by').textContent).not.toMatch(/asked|ago/)
    expect(within(approval).getByTestId('approval-asked').closest('details')).not.toBeNull()
    expect(within(approval).getByTestId('approval-asked')).toHaveTextContent(/^Asked .+ ago$/)
    await userEvent.click(screen.getByRole('button', { name: 'Close item' }))
    await sheetGone()
    await userEvent.click(await screen.findByRole('button', { name: QUESTION_CARD }))
    const question = await screen.findByTestId('question')
    expect(question.textContent).toContain('Which branch should the release be cut from?')
    expect(within(question).getByTestId('question-expiry').closest('details')).not.toBeNull()
    expect(within(question).getByTestId('question-expiry')).toHaveTextContent(/^It expires in /)
    // Outside Details the question says nothing of the time left.
    const outside = [...question.querySelectorAll('p')].filter((each) => each.closest('details') === null)
    expect(outside.map((each) => each.textContent).join(' ')).not.toMatch(/expires in/)
  })

  it('names_the_computer_alone_on_the_card_where_the_sheet_names_the_asker', async () => {
    const { port } = scripted()
    start(port)
    const cards = await screen.findAllByTestId('needs-you-card')
    const asking = cards.find((each) => each.getAttribute('data-rule') === 'attention.pending_input')
    // The card's quiet line reads "<session> · <computer>": the computer is what follows the dot.
    const who = asking?.querySelector('.nu-who')?.textContent ?? ''
    expect(who).not.toBe('')
    expect(who).not.toMatch(/Codex|claude/i)
    const computer = who.split(' · ').slice(1).join(' · ')
    expect(computer).not.toBe('')
    await userEvent.click(within(asking as HTMLElement).getByRole('button', { name: /^Review/ }))
    await screen.findByTestId('question')
    // The sheet's header names who asked, beside the computer the card names.
    await waitFor(() => {
      expect(document.querySelector('.dialog-header')).toHaveTextContent(`claude · ${computer}`)
    })
  })

  it('moves_the_focus_into_the_list_when_the_card_that_opened_the_sheet_is_gone_at_the_close', async () => {
    const { port, state } = scripted()
    start(port)
    await userEvent.click(await screen.findByRole('button', { name: APPROVAL_CARD }))
    await screen.findByTestId('approval')
    // The approval leaves the list while its sheet is open.
    state.cardGone = true
    await readNow()
    await waitFor(() => {
      expect(document.querySelector('[data-attention^="attention.pending_approval"]')).toBeNull()
    })
    await userEvent.click(screen.getByRole('button', { name: 'Close item' }))
    await sheetGone()
    const active = document.activeElement
    expect(active).not.toBe(document.body)
    // A card that is still there, or the heading of the place: never the body of the page.
    expect(active?.closest('[data-testid="needs-you-list"], .m-filters')).not.toBeNull()
  })
})

describe('the locks of the sheet', () => {
  it('a_read_of_questions_keeps_the_lock_of_an_approval_in_the_same_session', async () => {
    const { port, answers, hold, release } = scripted({ mainQuestion: true })
    hold()
    start(port)
    await userEvent.click(await openedBy('attention.pending_approval'))
    await stoodStill()
    await userEvent.click(await inFoot().findByRole('button', { name: 'Allow once' }))
    await waitFor(() => {
      expect(answers).toHaveLength(1)
    })
    await userEvent.click(screen.getByRole('button', { name: 'Close item' }))
    await sheetGone()

    // The session's question is read while the approval's answer is still on its way.
    await userEvent.click(await openedBy(MAIN_QUESTION))
    await screen.findByTestId('question')
    await userEvent.click(screen.getByRole('button', { name: 'Close item' }))
    await sheetGone()

    await userEvent.click(await openedBy('attention.pending_approval'))
    const allow = await inFoot().findByRole('button', { name: 'Allow once' })
    expect((allow as HTMLButtonElement).disabled).toBe(true)
    await userEvent.click(allow)
    expect(answers).toHaveLength(1)
    release()
  })

  it('an_approval_read_keeps_the_lock_of_a_question_in_the_same_session', async () => {
    const { port, questionsAsked, hold, release } = scripted({ mainQuestion: true })
    hold()
    start(port)
    await userEvent.click(await openedBy(MAIN_QUESTION))
    const question = await screen.findByTestId('question')
    await stoodStill()
    await userEvent.type(within(question).getByRole('textbox'), 'v1.2')
    await userEvent.click(inFoot().getByRole('button', { name: 'Send answer' }))
    await waitFor(() => {
      expect(questionsAsked).toHaveLength(1)
    })
    await userEvent.click(screen.getByRole('button', { name: 'Close item' }))
    await sheetGone()

    await userEvent.click(await openedBy('attention.pending_approval'))
    await screen.findByTestId('approval')
    await userEvent.click(screen.getByRole('button', { name: 'Close item' }))
    await sheetGone()

    await userEvent.click(await openedBy(MAIN_QUESTION))
    const again = await screen.findByTestId('question')
    expect(within(again).getByRole('textbox')).toBeDisabled()
    release()
  })

  it('keeps_a_request_locked_when_the_place_is_left_while_its_answer_is_on_its_way', async () => {
    const { port, answers, hold, release } = scripted()
    hold()
    await openApproval(port)
    await userEvent.click(await inFoot().findByRole('button', { name: 'Allow once' }))
    await waitFor(() => {
      expect(answers).toHaveLength(1)
    })
    await userEvent.click(screen.getByRole('button', { name: 'Close item' }))
    await sheetGone()

    // The person leaves the place, and comes back to it.
    // The inbox has a view of its own named "Needs you", so the places are found on the bar.
    const onTheBar = () => within(screen.getByRole('navigation', { name: 'Sections' }))
    await userEvent.click(onTheBar().getByRole('button', { name: /^Sessions/ }))
    await waitFor(() => {
      expect(screen.queryByTestId('needs-you-list')).toBeNull()
    })
    await userEvent.click(onTheBar().getByRole('button', { name: /^Needs you/ }))
    await userEvent.click(await screen.findByRole('button', { name: APPROVAL_CARD }))
    const allow = await inFoot().findByRole('button', { name: 'Allow once' })
    expect((allow as HTMLButtonElement).disabled).toBe(true)
    await userEvent.click(allow)
    expect(answers).toHaveLength(1)
    release()
  })

  it('keeps_a_request_locked_when_the_host_cannot_say_what_became_of_the_answer', async () => {
    const { port, state, answers } = scripted()
    state.unknown = true
    await openApproval(port)
    const allow = await inFoot().findByRole('button', { name: 'Allow once' })
    await userEvent.click(allow)
    await waitFor(() => {
      expect(answers).toHaveLength(1)
    })
    // The failure is shown, and the request stays locked, with the reason in one plain line.
    await waitFor(() => {
      expect(screen.queryByTestId('needs-you-locked')?.textContent ?? null).toBe(MAY_HAVE_ARRIVED)
    })
    // The button is found again: the one pressed may have been drawn anew by the failure.
    const again = inFoot().getByRole('button', { name: 'Allow once' })
    expect((again as HTMLButtonElement).disabled).toBe(true)
    await userEvent.click(again)
    expect(answers).toHaveLength(1)
  })

  it('says_in_one_line_that_the_answer_is_on_its_way_while_it_is', async () => {
    const { port, hold, release, answers } = scripted()
    hold()
    await openApproval(port)
    expect(screen.queryByTestId('needs-you-locked')).toBeNull()
    await userEvent.click(await inFoot().findByRole('button', { name: 'Allow once' }))
    await waitFor(() => {
      expect(answers).toHaveLength(1)
    })
    expect(screen.getByTestId('needs-you-locked')).toHaveTextContent(ON_ITS_WAY)
    // The line stands in the body and not in the foot, so the foot's height does not change.
    const line = screen.getByTestId('needs-you-locked')
    expect(screen.getByTestId('needs-you-foot').contains(line)).toBe(false)
    expect(screen.getByTestId('needs-you-sheet').contains(line)).toBe(true)
    release()
  })

  it('frees_the_lock_of_a_kept_answer_once_the_kept_copy_is_discarded', async () => {
    const { port, controls } = scripted()
    const question = await openQuestion(port)
    await userEvent.click(within(question).getByRole('radio', { name: 'main' }))
    // The worker cannot be reached, so the answer is kept on this device.
    act(() => {
      controls.questions.setReachable(false)
    })
    await userEvent.click(inFoot().getByRole('button', { name: 'Send answer' }))
    await waitFor(() => {
      expect(document.querySelector('[data-testid="kept-answers-summary"]')).not.toBeNull()
    })
    expect(within(screen.getByTestId('question')).getByRole('radio', { name: 'main' })).toBeDisabled()
    await userEvent.click(screen.getByRole('button', { name: 'Close item' }))
    await sheetGone()

    // The copy is discarded, and the worker is back: the question's controls work.
    act(() => {
      controls.questions.setReachable(true)
    })
    await userEvent.click(screen.getByRole('button', { name: 'Review' }))
    const kept = await screen.findByRole('dialog')
    await userEvent.click(await within(kept).findByRole('button', { name: 'Discard' }))
    await waitFor(() => {
      expect(screen.queryByTestId('kept-answers-summary')).toBeNull()
    })
    await userEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: /^Close/ }))
    await sheetGone()
    await userEvent.click(await screen.findByRole('button', { name: QUESTION_CARD }))
    const again = await screen.findByTestId('question')
    await waitFor(() => {
      expect(within(again).getByRole('radio', { name: 'main' })).toBeEnabled()
    })
    expect(screen.queryByTestId('needs-you-locked')?.textContent ?? null).toBe(COPY_GONE)
  })

  it('keeps_the_send_of_a_kept_answer_locked_after_the_kept_sheet_is_closed_and_opened', async () => {
    const { port, controls, hold, release, sentKept } = scripted()
    const question = await openQuestion(port)
    await userEvent.click(within(question).getByRole('radio', { name: 'main' }))
    act(() => {
      controls.questions.setReachable(false)
    })
    await userEvent.click(inFoot().getByRole('button', { name: 'Send answer' }))
    await waitFor(() => {
      expect(document.querySelector('[data-testid="kept-answers-summary"]')).not.toBeNull()
    })
    await userEvent.click(screen.getByRole('button', { name: 'Close item' }))
    await sheetGone()
    act(() => {
      controls.questions.setReachable(true)
    })
    hold()
    await userEvent.click(screen.getByRole('button', { name: 'Review' }))
    const first = await screen.findByRole('dialog')
    await userEvent.click(await within(first).findByRole('button', { name: 'Send it now' }))
    await waitFor(() => {
      expect(sentKept).toHaveLength(1)
    })
    await userEvent.click(within(first).getByRole('button', { name: /^Close/ }))
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull()
    })
    // The sheet is opened again while the first send is still on its way.
    await userEvent.click(screen.getByRole('button', { name: 'Review' }))
    const second = await screen.findByRole('dialog')
    const send = await within(second).findByRole('button', { name: 'Send it now' })
    expect(send).toBeDisabled()
    await userEvent.click(send)
    expect(sentKept).toHaveLength(1)
    release()
  })

  it('opens_the_lock_when_the_record_of_an_answer_on_its_way_later_says_it_was_refused', async () => {
    const { port, state, answers, receipts, recordsRead } = scripted()
    state.holdsAnswer = true
    receipts.push('accepted', 'refused')
    await openApproval(port)
    await userEvent.click(await inFoot().findByRole('button', { name: 'Allow once' }))
    await waitFor(() => {
      expect(answers).toHaveLength(1)
    })
    // The record is read as the answer is taken in, and says that the host has it and is not done.
    await waitFor(() => {
      expect(recordsRead.length).toBeGreaterThan(0)
    })
    expect(screen.queryByTestId('needs-you-locked')?.textContent ?? null).toBe(ON_ITS_WAY)
    // Later it says that the host refused the answer: the decisions work again, and the line says why.
    await readNow()
    await waitFor(() => {
      expect(screen.queryByTestId('needs-you-locked')?.textContent ?? null).toBe(NOT_TAKEN)
    })
    const allow = inFoot().getByRole('button', { name: 'Allow once' })
    expect((allow as HTMLButtonElement).disabled).toBe(false)
    // The end of the lock starts the answers' clock again: a press comes after it has run.
    await waitFor(() => {
      expect(screen.getByTestId('needs-you-sheet')).toHaveAttribute('data-settled', 'false')
    })
    await waitFor(() => {
      expect(screen.getByTestId('needs-you-sheet')).toHaveAttribute('data-settled', 'true')
    })
    await userEvent.click(inFoot().getByRole('button', { name: 'Allow once' }))
    expect(answers).toHaveLength(2)
  })

  it('reads_the_answer_as_taken_when_its_record_says_it_was_applied', async () => {
    const { port, state, answers, receipts, recordsRead } = scripted()
    state.holdsAnswer = true
    receipts.push('accepted', 'applied')
    await openApproval(port)
    await userEvent.click(await inFoot().findByRole('button', { name: 'Allow once' }))
    await waitFor(() => {
      expect(recordsRead.length).toBeGreaterThan(0)
    })
    expect(screen.queryByTestId('needs-you-locked')?.textContent ?? null).toBe(ON_ITS_WAY)
    await readNow()
    await waitFor(() => {
      expect(screen.queryByTestId('needs-you-locked')?.textContent ?? null).toBe(HOST_TOOK)
    })
    // The host took it, and still lists the request until a read drops it: nothing is sent twice.
    const allow = inFoot().getByRole('button', { name: 'Allow once' })
    expect((allow as HTMLButtonElement).disabled).toBe(true)
    await userEvent.click(allow)
    expect(answers).toHaveLength(1)
  })

  it('keeps_a_question_locked_when_its_answer_fails_and_the_host_cannot_say_what_became_of_it', async () => {
    const { port, state, questionsAsked } = scripted()
    state.questionUnknown = true
    const question = await openQuestion(port)
    await userEvent.click(within(question).getByRole('radio', { name: 'main' }))
    await userEvent.click(inFoot().getByRole('button', { name: 'Send answer' }))
    await waitFor(() => {
      expect(questionsAsked).toHaveLength(1)
    })
    await waitFor(() => {
      expect(screen.queryByTestId('needs-you-locked')?.textContent ?? null).toBe(MAY_HAVE_ARRIVED)
    })
    const send = inFoot().getByRole('button', { name: 'Send answer' })
    expect((send as HTMLButtonElement).disabled).toBe(true)
    await userEvent.click(send)
    expect(questionsAsked).toHaveLength(1)
  })

  it('keeps_a_request_locked_when_the_result_of_its_answer_states_no_outcome', async () => {
    const { port, state, answers } = scripted()
    state.unknownResult = true
    await openApproval(port)
    await userEvent.click(await inFoot().findByRole('button', { name: 'Allow once' }))
    await waitFor(() => {
      expect(answers).toHaveLength(1)
    })
    await waitFor(() => {
      expect(screen.queryByTestId('needs-you-locked')?.textContent ?? null).toBe(MAY_HAVE_ARRIVED)
    })
    const allow = inFoot().getByRole('button', { name: 'Allow once' })
    expect((allow as HTMLButtonElement).disabled).toBe(true)
    await userEvent.click(allow)
    expect(answers).toHaveLength(1)
  })

  it('reads_a_lost_answer_as_taken_when_its_record_later_says_applied', async () => {
    const { port, state, answers, receipts, recordsRead } = scripted()
    state.unknownResult = true
    receipts.push('unknown', 'applied')
    await openApproval(port)
    await userEvent.click(await inFoot().findByRole('button', { name: 'Allow once' }))
    await waitFor(() => {
      expect(answers).toHaveLength(1)
    })
    // The host's word is unknown for now: the request stays locked, and the record is read.
    await waitFor(() => {
      expect(recordsRead.length).toBeGreaterThan(0)
    })
    expect(screen.queryByTestId('needs-you-locked')?.textContent ?? null).toBe(MAY_HAVE_ARRIVED)
    await readNow()
    await waitFor(() => {
      expect(screen.queryByTestId('needs-you-locked')?.textContent ?? null).toBe(HOST_TOOK)
    })
    const allow = inFoot().getByRole('button', { name: 'Allow once' })
    expect((allow as HTMLButtonElement).disabled).toBe(true)
  })

  it('opens_the_request_of_a_lost_answer_when_its_record_later_says_refused', async () => {
    const { port, state, answers, receipts, recordsRead } = scripted()
    state.unknownResult = true
    receipts.push('unknown', 'refused')
    await openApproval(port)
    await userEvent.click(await inFoot().findByRole('button', { name: 'Allow once' }))
    await waitFor(() => {
      expect(answers).toHaveLength(1)
    })
    await waitFor(() => {
      expect(recordsRead.length).toBeGreaterThan(0)
    })
    expect(screen.queryByTestId('needs-you-locked')?.textContent ?? null).toBe(MAY_HAVE_ARRIVED)
    await readNow()
    await waitFor(() => {
      expect(screen.queryByTestId('needs-you-locked')?.textContent ?? null).toBe(NOT_TAKEN)
    })
    const allow = inFoot().getByRole('button', { name: 'Allow once' })
    expect((allow as HTMLButtonElement).disabled).toBe(false)
  })

  it('says_that_the_host_took_the_answer_before_the_list_catches_up', async () => {
    const { port, state, answered } = scripted()
    state.stale = true
    await openApproval(port)
    await userEvent.click(await inFoot().findByRole('button', { name: 'Allow once' }))
    await waitFor(() => {
      expect(answered).toHaveLength(1)
    })
    await waitFor(() => {
      expect(screen.queryByTestId('needs-you-locked')?.textContent ?? null).toBe(HOST_TOOK)
    })
    // The host still lists the request: it stays locked.
    const allow = inFoot().getByRole('button', { name: 'Allow once' })
    expect((allow as HTMLButtonElement).disabled).toBe(true)
  })

  it('does_not_lock_the_request_of_one_computer_for_the_answer_given_to_another_that_numbers_it_alike', async () => {
    const { port, controls, answers, hold, release } = scripted()
    controls.setPairing({ hosts: [STUDIO, LAPTOP] })
    controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: 'studio' })
    controls.setInboxHosts([laptopInbox()])
    controls.setOtherHosts([
      { reference: LAPTOP.reference, name: 'laptop', contact: { state: 'in_contact' }, inbox_epoch: 3 }
    ])
    hold()
    start(port)
    await userEvent.click(await openedBy('attention.pending_approval|~7f1e2d3c'))
    await stoodStill()
    await userEvent.click(await inFoot().findByRole('button', { name: 'Allow once' }))
    await waitFor(() => {
      expect(answers).toHaveLength(1)
    })
    await userEvent.click(screen.getByRole('button', { name: 'Close item' }))
    await sheetGone()

    // The laptop's request has the same identifier in the same session: it is the laptop's own.
    await userEvent.click(await openedBy(LAPTOP_APPROVAL))
    await screen.findByTestId('approval')
    const allow = await inFoot().findByRole('button', { name: 'Allow once' })
    expect((allow as HTMLButtonElement).disabled).toBe(false)
    release()
  })

  it('says_that_a_kept_answer_is_kept_on_this_phone_and_where_it_is_sent_or_discarded', async () => {
    const { port, controls } = scripted()
    const question = await openQuestion(port)
    await userEvent.click(within(question).getByRole('radio', { name: 'main' }))
    act(() => {
      controls.questions.setReachable(false)
    })
    await userEvent.click(inFoot().getByRole('button', { name: 'Send answer' }))
    await waitFor(() => {
      expect(screen.queryByTestId('needs-you-locked')?.textContent ?? null).toBe(KEPT_HERE)
    })
    // The place that the line names stands on the screen under that name: its own text holds it.
    await waitFor(() => {
      expect(document.querySelector('[data-testid="kept-answers-summary"]')).not.toBeNull()
    })
    const summary = document.querySelector('[data-testid="kept-answers-summary"]')
    expect(summary?.textContent?.includes('Answers kept on this device') ?? false).toBe(true)
  })

  it('keeps_a_question_locked_as_taken_after_its_kept_answer_is_sent_until_a_read_drops_it', async () => {
    const { port, state, controls, sentKept } = scripted()
    const question = await openQuestion(port)
    await userEvent.click(within(question).getByRole('radio', { name: 'main' }))
    act(() => {
      controls.questions.setReachable(false)
    })
    await userEvent.click(inFoot().getByRole('button', { name: 'Send answer' }))
    await waitFor(() => {
      expect(document.querySelector('[data-testid="kept-answers-summary"]')).not.toBeNull()
    })
    await userEvent.click(screen.getByRole('button', { name: 'Close item' }))
    await sheetGone()

    // The host is back and takes the kept answer, though it lists the question until its next read.
    act(() => {
      controls.questions.setReachable(true)
    })
    state.questionStale = true
    await userEvent.click(screen.getByRole('button', { name: 'Review' }))
    const kept = await screen.findByRole('dialog')
    await userEvent.click(await within(kept).findByRole('button', { name: 'Send it now' }))
    await waitFor(() => {
      expect(sentKept).toHaveLength(1)
    })
    await waitFor(() => {
      expect(screen.queryByTestId('kept-answers-summary')).toBeNull()
    })
    await userEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: /^Close/ }))
    await sheetGone()

    // The question is read as it is listed, and its decisions stay still.
    await userEvent.click(await screen.findByRole('button', { name: QUESTION_CARD }))
    const again = await screen.findByTestId('question')
    // The host lists the other question too, behind this one.
    expect(screen.getByTestId('needs-you-step').textContent).toBe('Request 1 of 2')
    const radio = within(again).getByRole<HTMLInputElement>('radio', { name: 'main' })
    // The choices stand in a fieldset that the lock disables as a whole.
    expect(radio.disabled || (radio.closest('fieldset')?.disabled ?? false)).toBe(true)
    expect(screen.queryByTestId('needs-you-locked')?.textContent ?? null).toBe(HOST_TOOK)

    // The host's next read lists no such question: the sheet says it is no longer waiting, and its
    // line is gone.
    state.questionStale = false
    await readNow()
    const ended = await screen.findByTestId('needs-you-ended')
    expect(ended.textContent?.includes('This request is no longer waiting.') ?? false).toBe(true)
    expect(screen.queryByTestId('needs-you-locked')?.textContent ?? null).toBeNull()
    // The read dropped the lock: listed again, the question stands with its choices free.
    state.questionStale = true
    await readNow()
    const back = await screen.findByTestId('question')
    const choice = within(back).getByRole<HTMLInputElement>('radio', { name: 'main' })
    expect(choice.disabled || (choice.closest('fieldset')?.disabled ?? false)).toBe(false)
    expect(screen.queryByTestId('needs-you-locked')?.textContent ?? null).toBeNull()
  })

  // The send of a kept answer ended with nothing known of it: the sheet never says that the host took
  // the answer, the question stays locked as unsure, the copy can still be discarded, and a sheet that
  // opens later reads the session and frees the send, which then names the earlier one.
  it('keeps_a_question_locked_as_unsure_after_a_kept_send_of_unknown_outcome_and_lets_the_copy_go', async () => {
    const { port, state, controls, sentKept } = scripted()
    const question = await openQuestion(port)
    await userEvent.click(within(question).getByRole('radio', { name: 'main' }))
    act(() => {
      controls.questions.setReachable(false)
    })
    await userEvent.click(inFoot().getByRole('button', { name: 'Send answer' }))
    await waitFor(() => {
      expect(document.querySelector('[data-testid="kept-answers-summary"]')).not.toBeNull()
    })
    await userEvent.click(screen.getByRole('button', { name: 'Close item' }))
    await sheetGone()

    act(() => {
      controls.questions.setReachable(true)
    })
    state.keptUnknown = true
    await userEvent.click(screen.getByRole('button', { name: 'Review' }))
    const kept = await screen.findByRole('dialog')
    await userEvent.click(await within(kept).findByRole('button', { name: 'Send it now' }))
    await waitFor(() => {
      expect(sentKept).toHaveLength(1)
    })
    // The row says that nothing is known; the send is held and the copy is not.
    await waitFor(() => {
      expect(within(kept).getByTestId('kept-answer-standing').textContent).toBe(KEPT_UNSURE_WORDS)
    })
    expect(within(kept).getByRole('button', { name: 'Send it now' })).toBeDisabled()
    expect(within(kept).getByRole('button', { name: 'Discard' })).toBeEnabled()
    await userEvent.click(within(kept).getByRole('button', { name: 'Send it now' }))
    expect(sentKept).toHaveLength(1)

    // The question is locked as unsure, and no line says that the host took the answer.
    await userEvent.click(within(kept).getByRole('button', { name: /^Close/ }))
    await sheetGone()
    await userEvent.click(await screen.findByRole('button', { name: QUESTION_CARD }))
    const again = await screen.findByTestId('question')
    const radio = within(again).getByRole<HTMLInputElement>('radio', { name: 'main' })
    expect(radio.disabled || (radio.closest('fieldset')?.disabled ?? false)).toBe(true)
    expect(screen.queryByTestId('needs-you-locked')?.textContent ?? null).toBe(MAY_HAVE_ARRIVED)
    expect(screen.queryByText(HOST_TOOK)).toBeNull()
    await userEvent.click(screen.getByRole('button', { name: 'Close item' }))
    await sheetGone()

    // A sheet that opens later reads the session, and the send is offered again.
    await userEvent.click(screen.getByRole('button', { name: 'Review' }))
    const later = await screen.findByRole('dialog')
    await waitFor(() => {
      expect(within(later).getByRole('button', { name: 'Send it now' })).toBeEnabled()
    })
    expect(sentKept).toHaveLength(1)
  })
})

describe('the sheet of a question', () => {
  it('answers_the_question_it_shows_when_a_later_one_arrives', async () => {
    const { port, state, controls } = scripted()
    const question = await openQuestion(port)
    await waitFor(() => {
      expect(screen.getByTestId('needs-you-step')).toHaveTextContent(/^Request 1 of 2$/)
    })
    state.later = true
    await readNow()
    await waitFor(() => {
      expect(screen.getByTestId('needs-you-step')).toHaveTextContent(/^Request 1 of 3$/)
    })
    expect(screen.getAllByTestId('question')).toHaveLength(1)
    expect(screen.getByTestId('question')).toHaveAttribute('data-question', QUESTION_SELECT)
    await userEvent.click(within(question).getByRole('radio', { name: 'main' }))
    await userEvent.click(inFoot().getByRole('button', { name: 'Send answer' }))
    await waitFor(() => {
      expect(controls.questions.sent).toHaveLength(1)
    })
    expect(controls.questions.sent[0]?.question_id).toBe(QUESTION_SELECT)
  })

  it('names_the_foots_send_by_the_heading_of_the_question_it_answers', async () => {
    const { port } = scripted()
    const question = await openQuestion(port)
    const heading = within(question).getByTestId('question-text')
    expect(heading.id, 'the heading can be named').not.toBe('')
    const group = inFoot().getByRole('group', { name: heading.textContent })
    expect(group.getAttribute('aria-labelledby')).toBe(heading.id)
    expect(within(group).getByRole('button', { name: 'Send answer' })).toBeInTheDocument()
  })

  it('keeps_the_choice_of_a_question_that_is_revised_and_sends_it_only_after_a_second_press', async () => {
    const { port, controls } = scripted()
    const question = await openQuestion(port)
    await userEvent.click(within(question).getByRole('radio', { name: 'main' }))
    act(() => {
      controls.questions.revise(QUESTION_SELECT, { question: REVISED_WORDS })
    })
    await readNow()
    await screen.findByText(REVISED_WORDS)
    const revised = screen.getByTestId('question')
    expect(revised).toHaveAttribute('data-question', QUESTION_SELECT)
    expect(within(revised).getByRole('radio', { name: 'main' })).toBeChecked()
    await userEvent.click(inFoot().getByRole('button', { name: 'Send answer' }))
    expect(await screen.findByTestId('question-refusal')).toHaveTextContent(
      'This question changed while you were answering it.'
    )
    expect(controls.questions.sent).toHaveLength(0)
    await userEvent.click(inFoot().getByRole('button', { name: 'Send answer' }))
    await waitFor(() => {
      expect(controls.questions.sent).toHaveLength(1)
    })
    expect(controls.questions.sent[0]?.question_id).toBe(QUESTION_SELECT)
    expect(controls.questions.sent[0]?.expected_revision).toBe('3')
  })

  it('ends_in_the_sheet_when_another_device_answers_and_keeps_the_choice_that_was_made', async () => {
    const { port, controls } = scripted()
    const question = await openQuestion(port)
    await userEvent.click(within(question).getByRole('radio', { name: 'main' }))
    act(() => {
      controls.questions.answerElsewhere(QUESTION_SELECT)
    })
    await readNow()
    await screen.findByTestId('needs-you-ended')
    const closed = await screen.findByTestId('question-ended')
    expect(closed).toHaveAttribute('data-question', QUESTION_SELECT)
    expect(closed).toHaveTextContent(/You had chosen .*main/)
    // The question that waits behind it is offered, and nothing was sent from here.
    expect(screen.getByRole('button', { name: /^Next request/ })).toBeInTheDocument()
    expect(controls.questions.sent).toHaveLength(0)
  })

  it('frees_a_question_the_host_refused_after_send_and_says_why', async () => {
    const { port, state, controls, questionsAsked } = scripted()
    const question = await openQuestion(port)
    await userEvent.click(within(question).getByRole('radio', { name: 'main' }))
    state.reviseOnSend = true
    await userEvent.click(inFoot().getByRole('button', { name: 'Send answer' }))
    await waitFor(() => {
      expect(questionsAsked).toHaveLength(1)
    })
    expect(await screen.findByTestId('question-refusal')).toBeInTheDocument()
    expect(controls.questions.sent).toHaveLength(0)
    // The refusal means the host took nothing, so the question can be answered again.
    await waitFor(() => {
      expect(within(screen.getByTestId('question')).getByRole('radio', { name: 'main' })).toBeEnabled()
    })
    expect(screen.queryByTestId('needs-you-locked')).toBeNull()
  })
})
