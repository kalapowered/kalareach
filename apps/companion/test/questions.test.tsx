/**
 * An agent's questions, answered the way a person answers them.
 *
 * These render the real application against the scripted host. The questions are the worker's: the
 * page shows who the worker verified asked, sends an answer only on a completed press and names the
 * revision it was shown, and an answer the worker could not take is kept on this device and is not
 * sent again by anything but the person.
 */

import { describe, expect, it } from 'vitest'
import { act, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

import { App } from '../src/App'
import { AppProvider, type Place } from '../src/app/state'
import { FakeHostError, fakeHost, type FakeHostControls } from '../src/host/fake'
import type { HostPort } from '../src/host/port'
import { QUESTION_CONFIRM, QUESTION_SELECT } from '../src/host/fake-questions'
import {
  earlierWords,
  KEPT_UNSURE_WORDS,
  keptRefusalWords,
  landedWords,
  refusalWords
} from '../src/model/questions'
import { ANSWER_UNKNOWN_WORDS } from '../src/model/receipts'

const SESSION_BUILD = '8a7b6c50-22bb-4c3d-8e4f-000000000102'

function start(initialPlace: Place = { view: 'attention' }): { controls: FakeHostControls } {
  const { port, controls } = fakeHost()
  render(
    <AppProvider port={port} initialPlace={initialPlace}>
      <App />
    </AppProvider>
  )
  return { controls }
}

/** The question articles shown now, by the question each asks. */
async function questionAbout(text: string): Promise<HTMLElement> {
  const asked = await screen.findAllByTestId('question')
  const found = asked.find((each) => within(each).queryByText(text) !== null)
  if (found === undefined) throw new Error(`no question asks "${text}"`)
  return found
}

const WHICH_BRANCH = 'Which branch should the release be cut from?'
const PUSH_ANYWAY = 'Push the branch anyway?'

describe('who asked, and what', () => {
  it('names the program the worker verified, and the name it gave itself as its own', async () => {
    start()
    const question = await questionAbout(WHICH_BRANCH)
    const asker = within(question).getByTestId('question-asker')
    expect(asker.textContent).toContain('claude')
    expect(asker.textContent).toContain('process 4242')
    expect(asker.textContent).toMatch(/calls itself “Claude Code” \(not verified\)/)
    expect(within(question).getByTestId('question-context').textContent).toContain(
      'two failing tests'
    )
  })
})

describe('the inbox lists a session’s questions once', () => {
  it('shows one panel of questions for a session, however many rows the host raised for them', async () => {
    const { port } = fakeHost()
    // The host raises a row for each question, and another for the same question when it has waited
    // for a while: two rows, one session.
    const doubled: HostPort = {
      ...port,
      attentionRead: async (params) => {
        const answered = await port.attentionRead(params)
        const read = answered.value
        const asked = read.items.find((item) => item.rule === 'attention.pending_input')
        if (asked === undefined) return answered
        return {
          key: answered.key,
          value: {
            ...read,
            items: [
              ...read.items,
              { ...asked, key: `${asked.key}|idle`, rule: 'attention.input_idle_reminder' as const }
            ]
          }
        }
      }
    }
    render(
      <AppProvider port={doubled}>
        <App />
      </AppProvider>
    )
    await questionAbout(WHICH_BRANCH)
    await waitFor(() => {
      expect(screen.getAllByTestId('attention-pending_decision').length).toBeGreaterThan(1)
    })
    expect(screen.getAllByTestId('questions')).toHaveLength(1)
    expect(screen.getAllByRole('radio', { name: 'main' })).toHaveLength(1)
  })
})

describe('an answer half made', () => {
  it('is still there when the person leaves the inbox for another screen and comes back', async () => {
    start()
    const person = userEvent.setup()
    const question = await questionAbout(WHICH_BRANCH)
    await person.click(within(question).getByRole('radio', { name: 'release/2026-09' }))
    expect(within(question).getByRole('radio', { name: 'release/2026-09' })).toBeChecked()

    await person.click(screen.getByRole('button', { name: 'Sessions' }))
    await screen.findByTestId('session-row-1')
    expect(screen.queryByTestId('question')).toBeNull()
    await person.click(screen.getByRole('button', { name: 'Attention' }))

    const again = await questionAbout(WHICH_BRANCH)
    expect(within(again).getByRole('radio', { name: 'release/2026-09' })).toBeChecked()
  })

  it('is the same answer in the conversation of the session it is for', async () => {
    start()
    const person = userEvent.setup()
    const question = await questionAbout(WHICH_BRANCH)
    await person.click(within(question).getByRole('radio', { name: 'release/2026-09' }))

    const row = question.closest<HTMLElement>('[data-testid^="attention-"]')
    if (row === null) throw new Error('the question is not in an inbox row')
    await person.click(within(row).getByRole('button', { name: 'Open session' }))
    const inSession = await questionAbout(WHICH_BRANCH)
    expect(within(inSession).getByRole('radio', { name: 'release/2026-09' })).toBeChecked()
  })
})

describe('answering on a completed press (KR-REQ-13.07)', () => {
  it('sends nothing on pointer-down, and one answer naming the revision shown on the release', async () => {
    const { controls } = start()
    const question = await questionAbout(WHICH_BRANCH)
    const person = userEvent.setup()
    await person.click(within(question).getByRole('radio', { name: 'release/2026-09' }))
    const send = within(question).getByRole('button', { name: 'Send answer' })

    await person.pointer({ keys: '[MouseLeft>]', target: send })
    expect(controls.questions.sent).toHaveLength(0)

    await person.pointer({ keys: '[/MouseLeft]', target: send })
    expect(await screen.findByText('Your answer was recorded.')).toBeInTheDocument()
    expect(controls.questions.sent).toEqual([
      {
        session_id: SESSION_BUILD,
        question_id: QUESTION_SELECT,
        expected_revision: '2',
        answer: { kind: 'choice', choice_id: 'release' }
      }
    ])
    await waitFor(() => {
      expect(screen.queryByText(WHICH_BRANCH)).toBeNull()
    })
  })

  it('offers no Send until the form makes an answer', async () => {
    start()
    const question = await questionAbout(WHICH_BRANCH)
    const person = userEvent.setup()
    const send = within(question).getByRole('button', { name: 'Send answer' })
    expect(send).toBeDisabled()
    await person.click(within(question).getByRole('radio', { name: 'Something else' }))
    expect(send).toBeDisabled()
    await person.type(within(question).getByLabelText('What you would say instead'), 'a tag')
    expect(send).toBeEnabled()
  })

  it('sends the free-text option as its own answer, never as a listed choice', async () => {
    const { controls } = start()
    const question = await questionAbout(WHICH_BRANCH)
    const person = userEvent.setup()
    await person.click(within(question).getByRole('radio', { name: 'Something else' }))
    await person.type(
      within(question).getByLabelText('What you would say instead'),
      'cut it from the v2 tag'
    )
    await person.click(within(question).getByRole('button', { name: 'Send answer' }))
    await screen.findByText('Your answer was recorded.')
    expect(controls.questions.sent[0]?.answer).toEqual({
      kind: 'other',
      text: 'cut it from the v2 tag'
    })
  })

  it('reads a yes or a no as a decision, and Something else as text and not as a yes', async () => {
    const { controls } = start()
    const question = await questionAbout(PUSH_ANYWAY)
    const person = userEvent.setup()
    await person.click(within(question).getByRole('radio', { name: 'No' }))
    await person.click(within(question).getByRole('button', { name: 'Send answer' }))
    await screen.findByText('Your answer was recorded.')
    expect(controls.questions.sent[0]).toMatchObject({
      question_id: QUESTION_CONFIRM,
      answer: { kind: 'decision', decided: false }
    })
  })
})

describe('a question that changed or ended while a person was answering', () => {
  it('keeps what was chosen when another device answered first, without a press, and says so', async () => {
    const { controls } = start()
    const question = await questionAbout(WHICH_BRANCH)
    const person = userEvent.setup()
    await person.click(within(question).getByRole('radio', { name: 'main' }))
    act(() => {
      controls.questions.answerElsewhere(QUESTION_SELECT)
    })
    // The next read stops listing the question. Its form must not go with it: the page says how it
    // ended and what had been chosen, whether or not the person pressed Send first.
    const closed = await screen.findByTestId('question-ended', undefined, { timeout: 20_000 })
    expect(within(closed).getByTestId('question-refusal')).toHaveTextContent(
      'answered by someone else'
    )
    expect(closed).toHaveTextContent('You had chosen “main”.')
    expect(controls.questions.sent).toHaveLength(0)
    await person.click(within(closed).getByRole('button', { name: 'Dismiss' }))
    expect(screen.queryByTestId('question-ended')).toBeNull()
  })

  it('does not say another device answered when a read finds the question gone before the person’s own answer is confirmed', async () => {
    const { controls } = start()
    const question = await questionAbout(WHICH_BRANCH)
    const person = userEvent.setup()
    await person.click(within(question).getByRole('radio', { name: 'main' }))
    // The host takes the answer at once, and the page hears nothing of it until the test says so.
    const held = controls.holdMutation()
    await person.click(within(question).getByRole('button', { name: 'Send answer' }))
    await waitFor(() => expect(held.count).toBe(1))
    // A read on the page's own cadence comes back first, and no longer lists the question.
    const listed = () =>
      screen
        .queryAllByTestId('question')
        .some((each) => within(each).queryByText(WHICH_BRANCH) !== null)
    await waitFor(() => expect(listed()).toBe(false), { timeout: 20_000 })
    held.release()
    await screen.findByText('Your answer was recorded.')
    // Whatever the read that found the question gone set going has had time to draw.
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 500))
    })
    expect(screen.queryByTestId('question-ended')).toBeNull()
    expect(screen.queryByText(/answered by someone else/)).toBeNull()
    expect(controls.questions.sent).toHaveLength(1)
  })

  it('shows the worker’s own refusal when the press comes before the next read', async () => {
    const { controls } = start()
    const question = await questionAbout(WHICH_BRANCH)
    const person = userEvent.setup()
    // The next reads are held, so the question is still listed when the person presses Send.
    const held = controls.hold('questionRead')
    await person.click(within(question).getByRole('radio', { name: 'main' }))
    act(() => {
      controls.questions.answerElsewhere(QUESTION_SELECT)
    })
    await person.click(within(question).getByRole('button', { name: 'Send answer' }))
    const closed = await screen.findByTestId('question-ended')
    expect(within(closed).getByTestId('question-refusal')).toHaveTextContent(
      'already answered or withdrawn'
    )
    expect(closed).toHaveTextContent('You had chosen “main”.')
    expect(controls.questions.sent).toHaveLength(0)
    held.release()
  })

  it('does not answer a revised question until the person has seen it', async () => {
    const { controls } = start()
    const question = await questionAbout(WHICH_BRANCH)
    const person = userEvent.setup()
    await person.click(within(question).getByRole('radio', { name: 'main' }))
    act(() => {
      controls.questions.revise(QUESTION_SELECT, { question: 'Which tag should it be cut from?' })
    })
    // The next read shows the revision; the answer was begun against the one before.
    await screen.findByText('Which tag should it be cut from?', undefined, { timeout: 20_000 })
    const revised = await questionAbout('Which tag should it be cut from?')
    await person.click(within(revised).getByRole('button', { name: 'Send answer' }))
    expect(await within(revised).findByTestId('question-refusal')).toHaveTextContent(
      'changed while you were answering'
    )
    expect(controls.questions.sent).toHaveLength(0)
    await person.click(within(revised).getByRole('button', { name: 'Send answer' }))
    await screen.findByText('Your answer was recorded.')
    expect(controls.questions.sent[0]?.expected_revision).toBe('3')
  })
})

describe('a question panel that opens after contact with the host ended', () => {
  it('can be answered on the rights this device last held, and the answer goes to the worker', async () => {
    const { controls } = start({ view: 'sessions' })
    const person = userEvent.setup()
    // The rights are read while the host is in contact.
    await screen.findByTestId('session-row-2')
    act(() => {
      controls.setConnected(false)
    })
    await person.click(screen.getByTestId('session-row-2'))
    const question = await questionAbout(WHICH_BRANCH)
    await person.click(within(question).getByRole('radio', { name: 'main' }))
    expect(within(question).getByRole('button', { name: 'Send answer' })).toBeEnabled()
    await person.click(within(question).getByRole('button', { name: 'Send answer' }))
    expect(await screen.findByText('Your answer was recorded.')).toBeInTheDocument()
    expect(controls.questions.sent).toHaveLength(1)
  })
})

/** Lets every answer that is on its way reach the page: a macrotask passes after every microtask. */
async function settle(): Promise<void> {
  await act(async () => {
    await new Promise<void>((resolve) => setTimeout(resolve, 0))
  })
}

// What is known of an answer whose send failed decides what the question offers: the computer's
// word, and a send that never left, give the question back; a failure of which nothing is known
// holds it, in the page's own words, since the answer may have arrived.
describe('an answer whose send failed', () => {
  for (const known of ['refused', 'not_sent', 'unknown'] as const) {
    it(`${known === 'unknown' ? 'holds the question and says that nothing is known' : 'gives the question back with the failure’s words'} where the failure says ${known}`, async () => {
      const { port } = fakeHost()
      let sends = 0
      render(
        <AppProvider
          port={{
            ...port,
            questionAnswer: () => {
              sends += 1
              return Promise.reject(
                new FakeHostError('STORAGE_UNAVAILABLE', 'The host store is full.', known).toPayload()
              )
            }
          }}
          initialPlace={{ view: 'attention' }}
        >
          <App />
        </AppProvider>
      )
      const question = await questionAbout(WHICH_BRANCH)
      const person = userEvent.setup()
      await person.click(within(question).getByRole('radio', { name: 'main' }))
      await person.click(within(question).getByRole('button', { name: 'Send answer' }))

      if (known === 'unknown') {
        expect(await within(question).findByText(ANSWER_UNKNOWN_WORDS)).toBeInTheDocument()
        expect(within(question).queryByText(/The host store is full\./)).toBeNull()
        await settle()
        expect(within(question).getByRole('button', { name: 'Send answer' })).toBeDisabled()
      } else {
        expect(await within(question).findByText(/The host store is full\./)).toBeInTheDocument()
        expect(within(question).queryByText(ANSWER_UNKNOWN_WORDS)).toBeNull()
        await settle()
        expect(within(question).getByRole('button', { name: 'Send answer' })).toBeEnabled()
      }
      expect(sends).toBe(1)
    })
  }

  // A kept answer is sent only when the person sends it. After a failure of which nothing is known
  // its row stays locked until a read no longer lists it; a host that did not take it keeps it
  // listed, so the row stays locked until the person leaves the view and comes back.
  for (const known of ['refused', 'not_sent', 'unknown'] as const) {
    it(`${known === 'unknown' ? 'holds the kept answer and says that nothing is known' : 'gives the kept answer back with the failure’s words'} where its send fails and the failure says ${known}`, async () => {
      const { port, controls } = fakeHost()
      let sends = 0
      render(
        <AppProvider
          port={{
            ...port,
            questionSendKept: () => {
              sends += 1
              return Promise.reject(
                new FakeHostError('STORAGE_UNAVAILABLE', 'The host store is full.', known).toPayload()
              )
            }
          }}
          initialPlace={{ view: 'attention' }}
        >
          <App />
        </AppProvider>
      )
      const question = await questionAbout(WHICH_BRANCH)
      const person = userEvent.setup()
      await person.click(within(question).getByRole('radio', { name: 'main' }))
      act(() => {
        controls.questions.setReachable(false)
      })
      await person.click(within(question).getByRole('button', { name: 'Send answer' }))
      await screen.findByTestId('kept-answer')
      act(() => {
        controls.questions.setReachable(true)
      })
      await waitFor(() => {
        expect(screen.getByTestId('kept-answer')).toHaveAttribute('data-standing', 'offered')
      })
      await person.click(screen.getByRole('button', { name: 'Send it now' }))

      if (known === 'unknown') {
        // The passing message and the row's own line say the same words: one way on, and no word of
        // the host confirming or of sending again.
        expect((await screen.findAllByText(KEPT_UNSURE_WORDS)).length).toBeGreaterThan(0)
        expect(KEPT_UNSURE_WORDS).toBe(
          'Not known if it was sent. Discard it, or reopen this list to send it checked.'
        )
        expect(KEPT_UNSURE_WORDS).not.toMatch(/again|confirm/i)
        expect(screen.queryByText(/The host store is full\./)).toBeNull()
        await settle()
        expect(screen.getByRole('button', { name: 'Send it now' })).toBeDisabled()
        // The row says that nothing is known, and the copy can still be discarded: a local way out.
        expect(screen.getByTestId('kept-answer-standing')).toHaveTextContent(KEPT_UNSURE_WORDS)
        expect(screen.getByRole('button', { name: 'Discard' })).toBeEnabled()
        // The next press sends nothing.
        await person.click(screen.getByRole('button', { name: 'Send it now' }))
        await settle()
        await person.click(screen.getByRole('button', { name: 'Discard' }))
        await waitFor(() => {
          expect(screen.queryByTestId('kept-answer')).toBeNull()
        })
      } else {
        expect(await screen.findByText(/The host store is full\./)).toBeInTheDocument()
        expect(screen.queryByText(KEPT_UNSURE_WORDS)).toBeNull()
        await settle()
        expect(screen.getByRole('button', { name: 'Send it now' })).toBeEnabled()
      }
      expect(sends).toBe(1)
    })
  }
})

describe('who may answer (KR-REQ-23.32)', () => {
  it('offers no answer to a device that was not granted the right, and says why', async () => {
    const { controls } = start()
    act(() => {
      controls.setRights(['session.view'])
    })
    const question = await questionAbout(WHICH_BRANCH)
    expect(within(question).getByRole('button', { name: 'Send answer' })).toBeDisabled()
    expect(within(question).getByTestId('question-unavailable')).toHaveTextContent(
      'not given the right to answer questions'
    )
  })
})

describe('what a refusal or an earlier send means for the person (KR-REQ-11.63)', () => {
  it('keeps the explanation of a conflict on the send of a kept answer, which is not a changed question', () => {
    const conflict = {
      code: 'DRAFT_CONFLICT',
      message: 'an earlier send of this answer ended with an outcome the host could not establish'
    }
    expect(keptRefusalWords(conflict, conflict.message)).toBe(conflict.message)
    expect(refusalWords(conflict, conflict.message)).not.toBe(conflict.message)
    // Any other refusal reads as it does for an answer.
    const resolved = { code: 'QUESTION_RESOLVED', message: 'resolved' }
    expect(keptRefusalWords(resolved, 'x')).toBe(refusalWords(resolved, 'x'))
  })

  it('names the action the host took, and says whether the press sent an answer of its own', () => {
    const taken = 'c2000000-0000-4000-8000-000000000001'
    expect(landedWords(taken, null)).toContain(taken)
    expect(landedWords(taken, null)).toContain('Nothing was sent')
    expect(landedWords(taken, null)).not.toContain('reply was lost')
    expect(landedWords(taken, null)).not.toContain('earlier')
    const own = 'c2000000-0000-4000-8000-000000000002'
    const refused = landedWords(taken, own)
    expect(refused).toContain(taken)
    expect(refused).toContain(own)
    expect(refused).toContain('refused')
    expect(refused).not.toContain('Nothing was sent')
    // It names the send the host took and the one it refused, and claims neither that a reply was
    // lost nor which of the two went out first.
    expect(refused).not.toContain('reply was lost')
    expect(refused).not.toContain('earlier')
  })

  it('gives the code of an earlier send the host refused, when it gave one', () => {
    const send = 'c2000000-0000-4000-8000-000000000003'
    expect(
      earlierWords([{ action_id: send, state: 'refused', code: 'PERMISSION_DENIED' }])
    ).toContain('PERMISSION_DENIED')
    expect(earlierWords([{ action_id: send, state: 'refused', code: null }])).toContain('refused')
  })
})

describe('an answer given while the worker cannot be reached (KR-REQ-11.63)', () => {
  it('is kept and not sent, is sent by no reconnect, and goes only when the person sends it', async () => {
    const { controls } = start()
    const question = await questionAbout(WHICH_BRANCH)
    const person = userEvent.setup()
    await person.click(within(question).getByRole('radio', { name: 'main' }))
    // The session's worker goes while the form is open: the last rights this device was told still
    // hold, so the answer can still be given, and the host checks them again when it is sent.
    act(() => {
      controls.questions.setReachable(false)
    })
    await person.click(within(question).getByRole('button', { name: 'Send answer' }))
    expect(
      await screen.findByText(/A copy of your answer is kept on this device, and it is sent again only if you send it/)
    ).toBeInTheDocument()
    const kept = await screen.findByTestId('kept-answer')
    expect(kept).toHaveTextContent('Answers kept on this device')
    expect(controls.questions.sent).toHaveLength(0)

    // Contact is back. Nothing is sent: the answer is offered, and the person sends it.
    act(() => {
      controls.questions.setReachable(true)
    })
    await waitFor(() => {
      expect(screen.getByTestId('kept-answer')).toHaveAttribute('data-standing', 'offered')
    })
    expect(controls.questions.sent).toHaveLength(0)
    // Before the person sends it, the row names who asked: the program the worker verified, its
    // process and its path, and the name it gave itself as its own and not verified.
    const asker = within(screen.getByTestId('kept-answer')).getByTestId('kept-answer-asker')
    expect(asker).toHaveTextContent('claude')
    expect(asker).toHaveTextContent(/process \d+/)
    expect(asker).toHaveTextContent('calls itself “Claude Code” (not verified)')
    expect(within(screen.getByTestId('kept-answer')).getByTestId('kept-answer-asker-path')).toHaveTextContent(
      '/usr/local/bin/claude'
    )
    await person.click(screen.getByRole('button', { name: 'Send it now' }))
    await waitFor(() => {
      expect(controls.questions.sent).toHaveLength(1)
    })
    expect(controls.questions.sent[0]).toMatchObject({
      question_id: QUESTION_SELECT,
      expected_revision: '2',
      answer: { kind: 'choice', choice_id: 'main' }
    })
    await waitFor(() => {
      expect(screen.queryByTestId('kept-answer')).toBeNull()
    })
  })

  it('is kept when contact with the host is lost and the worker cannot be reached either, and is offered when both are back', async () => {
    const { controls } = start()
    const question = await questionAbout(WHICH_BRANCH)
    const person = userEvent.setup()
    await person.click(within(question).getByRole('radio', { name: 'main' }))
    act(() => {
      controls.setConnected(false)
      controls.questions.setReachable(false)
    })
    await person.click(within(question).getByRole('button', { name: 'Send answer' }))
    expect(await screen.findByTestId('kept-answer')).toBeInTheDocument()
    expect(controls.questions.sent).toHaveLength(0)

    act(() => {
      controls.setConnected(true)
      controls.questions.setReachable(true)
    })
    await waitFor(() => {
      expect(screen.getByTestId('kept-answer')).toHaveAttribute('data-standing', 'offered')
    })
    // Contact coming back sent nothing: the person sends it.
    expect(controls.questions.sent).toHaveLength(0)
    await person.click(screen.getByRole('button', { name: 'Send it now' }))
    await waitFor(() => {
      expect(controls.questions.sent).toHaveLength(1)
    })
  })

  it('is taken by the worker when only the connection to the daemon is lost', async () => {
    const { controls } = start()
    const question = await questionAbout(WHICH_BRANCH)
    const person = userEvent.setup()
    await person.click(within(question).getByRole('radio', { name: 'main' }))
    // The worker has a link of its own: the answer reaches it, and it is recorded.
    act(() => {
      controls.setConnected(false)
    })
    await person.click(within(question).getByRole('button', { name: 'Send answer' }))
    expect(await screen.findByText('Your answer was recorded.')).toBeInTheDocument()
    expect(controls.questions.sent).toHaveLength(1)
    expect(screen.queryByTestId('kept-answer')).toBeNull()
  })

  it('stays kept, with what became of the question, when the question ended meanwhile', async () => {
    const { controls } = start()
    const question = await questionAbout(PUSH_ANYWAY)
    const person = userEvent.setup()
    await person.click(within(question).getByRole('radio', { name: 'Yes' }))
    act(() => {
      controls.questions.setReachable(false)
    })
    await person.click(within(question).getByRole('button', { name: 'Send answer' }))
    await screen.findByTestId('kept-answer')

    act(() => {
      controls.questions.expire(QUESTION_CONFIRM)
      controls.questions.setReachable(true)
    })
    await waitFor(() => {
      expect(screen.getByTestId('kept-answer')).toHaveAttribute('data-standing', 'ended')
    })
    const row = screen.getByTestId('kept-answer')
    expect(within(row).getByTestId('kept-answer-standing')).toHaveTextContent(
      'expired while your answer was kept'
    )
    expect(within(row).queryByRole('button', { name: 'Send it now' })).toBeNull()
    expect(controls.questions.sent).toHaveLength(0)

    await person.click(within(row).getByRole('button', { name: 'Discard' }))
    await waitFor(() => {
      expect(screen.queryByTestId('kept-answer')).toBeNull()
    })
  })

  it('reads the kept answers again when a new answer is refused because the question ended', async () => {
    const { port, controls } = fakeHost()
    let keptReads = 0
    const counted: HostPort = {
      ...port,
      questionKept: () => {
        keptReads += 1
        return port.questionKept()
      }
    }
    render(
      <AppProvider port={counted} initialPlace={{ view: 'attention' }}>
        <App />
      </AppProvider>
    )
    const question = await questionAbout(WHICH_BRANCH)
    const person = userEvent.setup()
    await person.click(within(question).getByRole('radio', { name: 'main' }))
    act(() => {
      controls.questions.setReachable(false)
    })
    await person.click(within(question).getByRole('button', { name: 'Send answer' }))
    await screen.findByTestId('kept-answer')

    // Contact is back and someone else answered the question. The next reads of the questions are
    // held, so the page still offers it, and the person answers it again.
    const held = controls.hold('questionRead')
    act(() => {
      controls.questions.setReachable(true)
      controls.questions.answerElsewhere(QUESTION_SELECT)
    })
    const again = await questionAbout(WHICH_BRANCH)
    await person.click(within(again).getByRole('radio', { name: 'main' }))
    const before = keptReads
    await person.click(within(again).getByRole('button', { name: 'Send answer' }))
    await screen.findByTestId('question-ended')
    // The refusal removed the answer kept before it, and the page reads what is kept at once.
    expect(keptReads).toBeGreaterThan(before)
    await waitFor(() => {
      expect(screen.queryByTestId('kept-answer')).toBeNull()
    })
    held.release()
  })

  it('shows an earlier send that ended uncertain, and the Send it now press names it', async () => {
    const { controls } = start()
    const question = await questionAbout(WHICH_BRANCH)
    const person = userEvent.setup()
    await person.click(within(question).getByRole('radio', { name: 'main' }))
    act(() => {
      controls.questions.setReachable(false)
    })
    await person.click(within(question).getByRole('button', { name: 'Send answer' }))
    await screen.findByTestId('kept-answer')
    // An earlier send of this answer went out and its reply was lost: the worker cannot say.
    controls.questions.leaveUncertain(QUESTION_SELECT)
    act(() => {
      controls.questions.setReachable(true)
    })
    await waitFor(() => {
      expect(screen.getByTestId('kept-answer')).toHaveAttribute('data-standing', 'offered')
    })
    expect(screen.getByTestId('kept-answer-standing')).toHaveTextContent(
      'ended with an outcome the host could not establish'
    )
    expect(controls.questions.sent).toHaveLength(0)

    await person.click(screen.getByRole('button', { name: 'Send it now' }))
    await waitFor(() => {
      expect(controls.questions.sent).toHaveLength(1)
    })
  })

  it('names the newest of several uncertain earlier sends, which is not the oldest', async () => {
    const { controls } = start()
    const question = await questionAbout(WHICH_BRANCH)
    const person = userEvent.setup()
    await person.click(within(question).getByRole('radio', { name: 'main' }))
    act(() => {
      controls.questions.setReachable(false)
    })
    await person.click(within(question).getByRole('button', { name: 'Send answer' }))
    await screen.findByTestId('kept-answer')
    // Two earlier sends went out and lost their replies. The host's record of the second is the
    // newer, so a send that names the first is refused.
    controls.questions.leaveUncertain(QUESTION_SELECT)
    controls.questions.leaveUncertain(QUESTION_SELECT)
    act(() => {
      controls.questions.setReachable(true)
    })
    await waitFor(() => {
      expect(screen.getByTestId('kept-answer')).toHaveAttribute('data-standing', 'offered')
    })
    expect(controls.questions.sent).toHaveLength(0)

    await person.click(screen.getByRole('button', { name: 'Send it now' }))
    await waitFor(() => {
      expect(controls.questions.sent).toHaveLength(1)
    })
  })

  it('sends nothing for a new answer until the person has been shown an uncertain earlier send', async () => {
    const { controls } = start()
    const question = await questionAbout(WHICH_BRANCH)
    const person = userEvent.setup()
    await person.click(within(question).getByRole('radio', { name: 'main' }))
    controls.questions.leaveUncertain(QUESTION_SELECT)

    await person.click(within(question).getByRole('button', { name: 'Send answer' }))
    expect(await within(question).findByTestId('question-refusal')).toHaveTextContent(
      'ended with an outcome the host could not establish'
    )
    expect(controls.questions.sent).toHaveLength(0)
    // What was typed is still there.
    expect(within(question).getByRole('radio', { name: 'main' })).toBeChecked()

    // The next press names the send it was shown, and the answer goes.
    await person.click(within(question).getByRole('button', { name: 'Send answer' }))
    expect(await screen.findByText('Your answer was recorded.')).toBeInTheDocument()
    expect(controls.questions.sent).toHaveLength(1)
  })

  it('says the host took an earlier send, and sends nothing again, for a kept answer and for a new one', async () => {
    const { controls } = start()
    const question = await questionAbout(WHICH_BRANCH)
    const person = userEvent.setup()
    await person.click(within(question).getByRole('radio', { name: 'main' }))
    act(() => {
      controls.questions.setReachable(false)
    })
    await person.click(within(question).getByRole('button', { name: 'Send answer' }))
    await screen.findByTestId('kept-answer')
    controls.questions.leaveTaken(QUESTION_SELECT)
    act(() => {
      controls.questions.setReachable(true)
    })
    await waitFor(() => {
      expect(screen.getByTestId('kept-answer')).toHaveAttribute('data-standing', 'taken')
    })
    const row = screen.getByTestId('kept-answer')
    expect(within(row).getByTestId('kept-answer-standing')).toHaveTextContent(
      'The host took an earlier send of an answer to this question while its reply was lost'
    )
    expect(within(row).queryByRole('button', { name: 'Send it now' })).toBeNull()
    expect(controls.questions.sent).toHaveLength(0)
  })

  it('names the action the host took when a new answer finds it', async () => {
    const { controls } = start()
    const question = await questionAbout(WHICH_BRANCH)
    const person = userEvent.setup()
    await person.click(within(question).getByRole('radio', { name: 'main' }))
    const taken = controls.questions.leaveTaken(QUESTION_SELECT)
    await person.click(within(question).getByRole('button', { name: 'Send answer' }))
    const notice = new RegExp(
      `took a send of an answer to this question \\(action ${taken}\\)\\. Nothing was sent again\\.`
    )
    expect(await screen.findByText(notice)).toBeInTheDocument()
    expect(controls.questions.sent).toHaveLength(0)
  })

  it('names the action the host took when the send of a kept answer finds it', async () => {
    const { port, controls } = fakeHost()
    let taken = ''
    // The host takes the earlier send as the press reaches it, so nothing the page reads on its own
    // can show it first.
    const taking: HostPort = {
      ...port,
      questionSendKept: async (which) => {
        taken = controls.questions.leaveTaken(QUESTION_SELECT)
        return port.questionSendKept(which)
      }
    }
    render(
      <AppProvider port={taking} initialPlace={{ view: 'attention' }}>
        <App />
      </AppProvider>
    )
    const question = await questionAbout(WHICH_BRANCH)
    const person = userEvent.setup()
    await person.click(within(question).getByRole('radio', { name: 'main' }))
    act(() => {
      controls.questions.setReachable(false)
    })
    await person.click(within(question).getByRole('button', { name: 'Send answer' }))
    await screen.findByTestId('kept-answer')
    act(() => {
      controls.questions.setReachable(true)
    })
    await waitFor(() => {
      expect(screen.getByTestId('kept-answer')).toHaveAttribute('data-standing', 'offered')
    })
    await person.click(screen.getByRole('button', { name: 'Send it now' }))
    const notice = new RegExp(
      `took a send of an answer to this question \\(action ${taken}\\)\\. Nothing was sent again\\.`
    )
    expect(await screen.findByText(notice)).toBeInTheDocument()
    expect(controls.questions.sent).toHaveLength(0)
  })

  it('waits when the host has an earlier send and has not finished with it', async () => {
    const { controls } = start()
    const question = await questionAbout(WHICH_BRANCH)
    const person = userEvent.setup()
    await person.click(within(question).getByRole('radio', { name: 'main' }))
    controls.questions.leaveWaiting(QUESTION_SELECT)
    await person.click(within(question).getByRole('button', { name: 'Send answer' }))
    expect(await within(question).findByTestId('question-refusal')).toHaveTextContent(
      'has an earlier send of your answer and has not finished with it'
    )
    expect(controls.questions.sent).toHaveLength(0)
  })
})
