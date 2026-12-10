/**
 * The page of every approval and question, which the phone's sheet draws once with a request pinned,
 * is drawn and behaves as it always did when nothing is pinned (KR-REQ-13.07).
 */

import { cleanup, render, screen, waitFor, within, act } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it } from 'vitest'

import { App } from '../src/App'
import { AppProvider } from '../src/app/state'
import { fakeHost } from '../src/host/fake'
import { QUESTION_SELECT } from '../src/host/fake-questions'
import type { HostPort } from '../src/host/port'
import { receivedFailure } from '../src/host/tauri'

afterEach(() => {
  cleanup()
})

const WHICH_BRANCH = 'Which branch should the release be cut from?'

/** A host whose answers to a question fail with an outcome that nobody can establish. */
function failingSends() {
  const { port, controls } = fakeHost()
  const wrapped: HostPort = {
    ...port,
    questionAnswer: async () => {
      // eslint-disable-next-line @typescript-eslint/only-throw-error -- native code's refusal is data
      throw receivedFailure({
        code: 'OUTCOME_UNKNOWN',
        message: 'The host could not confirm what became of the answer',
        user_action: 'none',
        retry: 'outcome_unknown',
        outcome: 'unknown'
      })
    }
  }
  return { port: wrapped, controls }
}

function start(port: HostPort): void {
  render(
    <AppProvider port={port} initialPlace={{ view: 'attention' }}>
      <App />
    </AppProvider>
  )
}

/** The question articles shown now, by the question each asks. */
async function questionAbout(text: string): Promise<HTMLElement> {
  const asked = await screen.findAllByTestId('question')
  const found = asked.find((each) => within(each).queryByText(text) !== null)
  if (found === undefined) throw new Error(`no question asks "${text}"`)
  return found
}

describe('the page of every question, with nothing pinned', () => {
  it('closes_a_question_whose_send_failed_with_an_unknown_outcome_when_a_read_no_longer_lists_it', async () => {
    const { port, controls } = failingSends()
    start(port)
    const question = await questionAbout(WHICH_BRANCH)
    const person = userEvent.setup()
    // The reads are held, so the question is still listed when the send fails.
    const held = controls.hold('questionRead')
    await person.click(within(question).getByRole('radio', { name: 'main' }))
    await person.click(within(question).getByRole('button', { name: 'Send answer' }))
    // Another device has answered it by the time the next read comes back.
    act(() => {
      controls.questions.answerElsewhere(QUESTION_SELECT)
    })
    held.release()
    const ended = () => screen.queryAllByTestId('question-ended')
    await waitFor(
      () => {
        expect(ended().length).toBe(1)
      },
      { timeout: 20_000 }
    )
    expect(ended()[0]?.textContent ?? '').toContain('You had chosen “main”.')
  })

  it('says_how_long_ago_an_approval_was_asked', async () => {
    const { port } = fakeHost()
    start(port)
    const approvals = await screen.findAllByTestId('approval')
    expect(approvals.some((each) => /asked .+ ago/.test(each.textContent ?? ''))).toBe(true)
  })

  it('says_when_a_question_expires', async () => {
    const { port } = fakeHost()
    start(port)
    const question = await questionAbout(WHICH_BRANCH)
    expect(/It (expires in|has expired)/.test(question.textContent ?? '')).toBe(true)
  })
})
