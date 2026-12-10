/**
 * An agent's question, and what a person is told about answering it.
 *
 * A question is the worker's: it verified the program that asked, holds the question through a
 * restart of the host's daemon, and resolves it once, for whoever answers first. The page shows what
 * the worker says and names the question and the revision a person was shown when they answer.
 *
 * The identity shown above a question is the worker's own reading of the program that asked: its
 * executable and its process. The agent's name for itself is a label the program supplied, shown
 * beside it as unverified, and never in the identity's place.
 */

import type { Question, QuestionAnswer } from '@kalareach/protocol'

import { failureCode, type EarlierSend, type Standing } from '../host/port'

/** The most bytes of text one answer carries. */
export const MAX_ANSWER_BYTES = 16 * 1024

/** The free-text choice every `select` and `confirm` question carries. */
export const SOMETHING_ELSE = 'something_else'

/** The program that asked, as the worker verified it, and what it called itself. */
export interface Asker {
  /** The executable's name, or null when the platform gave none. */
  readonly executable: string | null
  /** The executable's full path, for a person who wants it. */
  readonly path: string | null
  /** The process the worker verified. */
  readonly process: string
  /** The program's own label for itself, which nothing verified. */
  readonly label: string | null
}

/** Who asked a question. */
export function askerOf(question: Question): Asker {
  const path = question.source.executable
  const name = path === null ? null : (path.split(/[\\/]/).filter(Boolean).pop() ?? path)
  return {
    executable: name,
    path,
    process: `process ${question.source.process.pid}`,
    label: question.source.agent_label
  }
}

/** The choices a person picks one of: the question's own, without the free-text option. */
export function listedChoices(question: Question): Question['choices'] {
  return question.choices.filter((choice) => choice.choice_id !== SOMETHING_ELSE)
}

/** Whether a question offers the free-text option beside its other answers. */
export function offersSomethingElse(question: Question): boolean {
  return question.kind === 'select' || question.kind === 'confirm'
}

/** The whole of a form: what a person has picked or typed so far. */
export interface Form {
  /** The listed choice picked, `'yes'` or `'no'` for a confirmation, or null. */
  readonly pick: string | null
  /** What was typed for an input question, or for the free-text option. */
  readonly text: string
  /** Whether the free-text option is the one picked. */
  readonly other: boolean
  /** The revision of the question when the person began, or null before they have. */
  readonly at: string | null
}

/** A form with nothing in it. */
export const EMPTY_FORM: Form = { pick: null, text: '', other: false, at: null }

/** The bytes in some text. */
function bytes(text: string): number {
  return new TextEncoder().encode(text).length
}

/**
 * The answer a form makes, or why it makes none.
 *
 * The free-text option is its own answer, never a listed choice or a yes, so what a person typed
 * instead of choosing is read as what they typed.
 */
export function answerOf(
  question: Question,
  form: Form
): { readonly answer: QuestionAnswer } | { readonly problem: string | null } {
  const typed = form.text.trim().length > 0
  if (question.kind === 'input') {
    if (!typed) return { problem: null }
    if (bytes(form.text) > MAX_ANSWER_BYTES) return { problem: tooLong() }
    return { answer: { kind: 'input', text: form.text } }
  }
  if (form.other) {
    if (!typed) return { problem: null }
    if (bytes(form.text) > MAX_ANSWER_BYTES) return { problem: tooLong() }
    return { answer: { kind: 'other', text: form.text } }
  }
  if (form.pick === null) return { problem: null }
  if (question.kind === 'confirm') {
    return { answer: { kind: 'decision', decided: form.pick === 'yes' } }
  }
  return { answer: { kind: 'choice', choice_id: form.pick } }
}

function tooLong(): string {
  return `An answer is at most ${MAX_ANSWER_BYTES / 1024} KiB of text.`
}

/** An answer in words, for a line that says what was or will be sent. */
export function answerWords(answer: QuestionAnswer, question?: Question): string {
  switch (answer.kind) {
    case 'input':
    case 'other':
      return `“${answer.text}”`
    case 'decision':
      return answer.decided ? 'Yes' : 'No'
    case 'choice': {
      const label = question?.choices.find((choice) => choice.choice_id === answer.choice_id)?.label
      return `“${label ?? answer.choice_id}”`
    }
  }
}

/**
 * What the host said of the sends already made, one sentence each, with the leading space that joins
 * them to the sentence before; none when there is nothing to say.
 */
export function earlierWords(earlier: readonly EarlierSend[]): string {
  return earlier
    .map((each) => {
      switch (each.state) {
        case 'unknown':
          return ' An earlier send of this answer ended with an outcome the host could not establish; sending it now is a new send that names it.'
        case 'refused':
          return each.code === null
            ? ' The host refused an earlier send of this answer.'
            : ` The host refused an earlier send of this answer (${each.code}).`
        case 'no_record':
          return ' The host has no record of an earlier send of this answer.'
        case 'unreadable':
          return ' The host could not be asked what became of an earlier send of this answer.'
      }
    })
    .join('')
}

/**
 * What the page says when the host took a send of an answer to a question: the action it took, and
 * that nothing was sent now or which action this press's own send was, which the host refused
 * because the question was answered. It claims no order of the sends and does not say that a reply
 * was lost, since the send taken may be another window's or another command's. The notice is the
 * one place that action is named once the kept answer is retired. It names no text of the answer,
 * since the answer kept may differ from the one the host took.
 */
export function landedWords(taken: string, refused: string | null): string {
  const host = `The host took a send of an answer to this question (action ${taken}).`
  return refused === null
    ? `${host} Nothing was sent again.`
    : `${host} This press sent an answer too (action ${refused}), and the host refused it because the question was answered.`
}

/** What the page says when an answer is held back because an earlier send's outcome is not yet shown. */
export const HELD_WORDS =
  'An earlier send of your answer ended with an outcome the host could not establish. Nothing was sent now. Press Send again to send this answer as a new send that names it.'

/**
 * What stands on a kept answer whose last send ended with nothing known of it. The copy can be
 * discarded; to send it again the list is opened anew, so that the earlier send is read and named.
 */
export const KEPT_UNSURE_WORDS =
  'Not known if it was sent. Discard it, or open this list again to send it checked.'

/** Where a kept answer's question stands, in words that claim only what the worker said. */
export function standingWords(standing: Standing): string {
  switch (standing.standing) {
    case 'offered':
      return `This question is still waiting, as it was when you answered. This device has sent nothing since.${earlierWords(standing.earlier)}`
    case 'waiting':
      return 'The host has an earlier send of this answer and has not finished with it. This device will not send it again until the host has.'
    case 'taken':
      return `The host took an earlier send of an answer to this question while its reply was lost (action ${standing.action_id}). This device sent nothing again, and will not.`
    case 'unsettled':
      return 'This question ended or changed, and the host could not be asked what became of an earlier send of this answer. This device will not send it now.'
    case 'unlisted':
      return 'The session does not list this question, and nothing says the session ended. This device has sent nothing since.'
    case 'ended':
      return `This question was ${standing.state} while your answer was kept. This device will not send your answer.`
    case 'moved':
      return 'This question changed after you answered it. This device will not send your answer.'
    case 'gone':
      return 'The session ended, and this question with it. This device will not send your answer.'
  }
}

/** What a refusal of an answer means for the person, in the words they act on. */
export function refusalWords(failure: unknown, fallback: string): string {
  switch (failureCode(failure)) {
    case 'QUESTION_RESOLVED':
      return 'This question was already answered or withdrawn, so this attempt changed nothing.'
    case 'QUESTION_EXPIRED':
      return 'This question expired, so this attempt changed nothing.'
    case 'DRAFT_CONFLICT':
      return 'This question changed since you saw it. Read it again before you answer.'
    case 'PERMISSION_DENIED':
      return 'This device was not given the right to answer questions in this session.'
    default:
      return fallback
  }
}

/**
 * What a refusal of the send of a kept answer means for the person. A conflict there is the native
 * code's own explanation, which says what to do, and not the question having changed.
 */
export function keptRefusalWords(failure: unknown, fallback: string): string {
  return failureCode(failure) === 'DRAFT_CONFLICT' ? fallback : refusalWords(failure, fallback)
}

/** How long until a question expires, in words, or that it has. */
export function expiryWords(question: Question, nowMs: number): string {
  const left = Number(question.expires_at_ms) - nowMs
  if (left <= 0) return 'It has expired.'
  const minutes = Math.floor(left / 60_000)
  if (minutes < 60) return `It expires in ${Math.max(1, minutes)} minute${minutes === 1 ? '' : 's'}.`
  const hours = Math.floor(minutes / 60)
  return `It expires in ${hours} hour${hours === 1 ? '' : 's'}.`
}

/**
 * What a form held, in words, for a person whose question ended before they answered it: the answer
 * it makes when it makes one, else what was typed or picked so far.
 */
export function typedWords(question: Question, form: Form): string {
  const made = answerOf(question, form)
  if ('answer' in made) return answerWords(made.answer, question)
  if (form.text.trim().length > 0) return `“${form.text}”`
  if (form.pick !== null) {
    const label = question.choices.find((choice) => choice.choice_id === form.pick)?.label
    return form.pick === 'yes' ? 'Yes' : form.pick === 'no' ? 'No' : `“${label ?? form.pick}”`
  }
  return 'nothing yet'
}

/** Whether a form holds anything a person would be sorry to lose. */
export function holdsSomething(form: Form): boolean {
  return form.text.trim().length > 0 || form.pick !== null
}

/** How a question that is no longer waiting ended, in words that claim only what the worker said. */
export function endedWords(question: Question): string {
  switch (question.state) {
    case 'answered':
      return 'This question was answered by someone else.'
    case 'expired':
      return 'This question expired.'
    case 'cancelled':
      return 'This question was withdrawn.'
    default:
      return 'This question is no longer waiting.'
  }
}
