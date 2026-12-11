/**
 * What the scripted host's questions say of a failed request: what native code says.
 *
 * A request the phone refused before anything was sent (the draft conflict, the answer's form, a
 * kept answer that is gone or changed, a read that cannot be made) is `not_sent`. The worker's own
 * refusal of a question that has ended, or of a revision that is no longer current, is `refused`.
 * The page reads this member and nothing else, so a stand-in that gives one value to every failure
 * lets a case pass that no real host would.
 */

import { describe, expect, it } from 'vitest'
import type { QuestionAnswerParams } from '@kalareach/protocol'

import { fakeHost } from '../src/host/fake'
import { QUESTION_CONFIRM, QUESTION_SELECT } from '../src/host/fake-questions'

const SESSION_BUILD = '8a7b6c50-22bb-4c3d-8e4f-000000000102'
const NEVER_READ = 'b1000000-0000-4000-8000-0000000000ff'

function answerTo(questionId: string, answer: QuestionAnswerParams['answer']): QuestionAnswerParams {
  return { session_id: SESSION_BUILD, question_id: questionId, expected_revision: '2', answer }
}

/** What a rejected command carries: data, with the three-valued member and the code. */
async function failureOf(request: () => Promise<unknown>): Promise<{ code: string; outcome: string }> {
  try {
    // The scripted host refuses some requests as it takes them, and some after.
    await request()
  } catch (failure) {
    return failure as { code: string; outcome: string }
  }
  throw new Error('the request was taken')
}

describe('the failures of the scripted host’s questions', () => {
  it('say not_sent for an answer to a question that was never read here', async () => {
    const { port } = fakeHost()
    const failure = await failureOf(() =>
      port.questionAnswer(answerTo(NEVER_READ, { kind: 'choice', choice_id: 'main' }))
    )
    expect(failure).toMatchObject({ code: 'DRAFT_CONFLICT', outcome: 'not_sent' })
  })

  it('say not_sent for an answer that does not fit the question', async () => {
    const { port } = fakeHost()
    const failure = await failureOf(() =>
      port.questionAnswer(answerTo(QUESTION_SELECT, { kind: 'input', text: 'main' }))
    )
    expect(failure).toMatchObject({ code: 'INVALID_ARGUMENT', outcome: 'not_sent' })
  })

  it('say refused for the worker’s refusal of a question that another device answered first', async () => {
    const { port, controls } = fakeHost()
    controls.questions.answerElsewhere(QUESTION_CONFIRM)
    const failure = await failureOf(() =>
      port.questionAnswer(answerTo(QUESTION_CONFIRM, { kind: 'decision', decided: true }))
    )
    expect(failure).toMatchObject({ code: 'QUESTION_RESOLVED', outcome: 'refused' })
  })

  it('say refused for the worker’s refusal of a revision that is no longer current', async () => {
    const { port, controls } = fakeHost()
    controls.questions.revise(QUESTION_SELECT, { question: 'Which branch now?' })
    const failure = await failureOf(() =>
      port.questionAnswer(answerTo(QUESTION_SELECT, { kind: 'choice', choice_id: 'main' }))
    )
    expect(failure).toMatchObject({ code: 'DRAFT_CONFLICT', outcome: 'refused' })
  })

  it('say not_sent for the send of a kept answer that is not kept', async () => {
    const { port } = fakeHost()
    const failure = await failureOf(() =>
      port.questionSendKept({ questionId: QUESTION_SELECT, draftedAtMs: '1' })
    )
    expect(failure).toMatchObject({ code: 'INVALID_ARGUMENT', outcome: 'not_sent' })
  })

  it('say not_sent for the send of a kept answer when the worker cannot be reached', async () => {
    const { port, controls } = fakeHost()
    controls.questions.setReachable(false)
    const kept = await port.questionAnswer(
      answerTo(QUESTION_SELECT, { kind: 'choice', choice_id: 'main' })
    )
    if (kept.outcome !== 'kept') throw new Error('the answer was not kept')
    const failure = await failureOf(() =>
      port.questionSendKept({ questionId: QUESTION_SELECT, draftedAtMs: kept.draft.drafted_at_ms })
    )
    expect(failure).toMatchObject({ code: 'RESOURCE_UNAVAILABLE', outcome: 'not_sent' })
  })

  it('say not_sent for the read of a session’s kept answers when the worker cannot be reached', async () => {
    const { port, controls } = fakeHost()
    controls.questions.setReachable(false)
    const failure = await failureOf(() => port.questionSettle(SESSION_BUILD))
    expect(failure).toMatchObject({ code: 'RESOURCE_UNAVAILABLE', outcome: 'not_sent' })
  })
})
