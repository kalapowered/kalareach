/**
 * The questions an agent is waiting on a person for, and the answers kept while the worker could
 * not be reached.
 *
 * A question is the worker's. The identity above it is the program the worker verified, and the
 * name the program gave itself is shown beside it as the program's own, unverified. An answer is
 * sent only on a completed press, and it names the revision the person was shown: a question that
 * changed underneath is not answered for them.
 *
 * An answer the worker could not take is kept on this device and said to be kept. Nothing sends it
 * again but the person, after the question has been read again, and one whose question ended or
 * moved is kept, with what became of the question, until the person dismisses it.
 */

import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore, type ReactNode } from 'react'
import { createPortal } from 'react-dom'

import type { Question } from '@kalareach/protocol'

import { TechnicalWord } from '../components/TechnicalWord'
import { Banner, Button, CommitButton } from '../components/ui'
import { AnswersStood } from './AnswersStood'
import { AGENT_READ_CADENCE_MS } from '../app/agent'
import { readOnCadence } from '../app/cadence'
import { useLastKnownRights } from '../app/rights'
import { useApp } from '../app/state'
import type { PinnedRequest } from './Approvals'
import {
  failureCode,
  failureMessage,
  watch,
  type KeptAnswer,
  type SettledAnswer,
  type Watch
} from '../host/port'
import { ask } from '../mobile/model/call'
import { outcomeOf, UNKNOWN_OUTCOME_WORDS } from '../model/receipts'
import {
  EMPTY_FORM,
  answerOf,
  answerWords,
  askerOf,
  endedWords,
  expiryWords,
  holdsSomething,
  keptRefusalWords,
  landedWords,
  listedChoices,
  offersSomethingElse,
  refusalWords,
  HELD_WORDS,
  KEPT_UNSURE_WORDS,
  standingWords,
  typedWords,
  type Form
} from '../model/questions'

/** How long after one read of the kept answers the next one starts while they are shown. */
const KEPT_READ_CADENCE_MS = 3_000

/** Why this device may not answer, or null when it may. */
function unavailable(rights: readonly string[] | null): string | null {
  if (rights === null) return 'This device does not know yet what it may do here.'
  return rights.includes('question.respond')
    ? null
    : 'This device was not given the right to answer questions in this session.'
}

/** The record without `key`. */
function without<T>(record: Readonly<Record<string, T>>, key: string): Readonly<Record<string, T>> {
  return Object.fromEntries(Object.entries(record).filter(([each]) => each !== key))
}

/** A question that ended before the person's answer reached it, and what they had chosen. */
interface Closed {
  readonly question: Question
  readonly words: string
  readonly chosen: string
}

/**
 * Who asked: the program the worker verified, with its process and its path, and the name the
 * program gave itself, which nothing verified. The person reads it before they answer, or send an
 * answer that was kept.
 */
function Asker({
  asker,
  id,
  compact = false
}: {
  readonly asker: ReturnType<typeof askerOf>
  /** What the test names of this block begin with. */
  readonly id: 'question' | 'kept-answer'
  /** One line that says who asked and what was not verified; the process and the path go elsewhere. */
  readonly compact?: boolean
}): ReactNode {
  if (compact) {
    return (
      <p className="small muted" data-testid={`${id}-asker`}>
        Asked by{' '}
        <strong>
          {asker.executable === null ? 'a program the host could not name' : <TechnicalWord text={asker.executable} />}
        </strong>
        {asker.label !== null ? <> · calls itself “{asker.label}” (not verified)</> : null}
      </p>
    )
  }
  return (
    <>
      <p className="small muted" data-testid={`${id}-asker`}>
        Asked by{' '}
        <strong>
          {asker.executable === null ? 'a program the host could not name' : <TechnicalWord text={asker.executable} />}
        </strong>{' '}
        ({asker.process})
        {asker.label !== null ? (
          <>
            {' '}
            · calls itself “{asker.label}” (not verified)
          </>
        ) : null}
      </p>
      {asker.path !== null ? (
        <p className="small faint question-path" data-testid={`${id}-asker-path`}>
          <TechnicalWord text={asker.path} />
        </p>
      ) : null}
    </>
  )
}

/** The questions waiting in one session. */
export function QuestionRequests({
  sessionId,
  onAnswered,
  pin
}: {
  readonly sessionId: string
  /** Called once an answer has been taken, so what listed the question can read again. */
  readonly onAnswered?: () => void
  /** Given, the phone's layout: one question, set out for a sheet. Without it every question is drawn. */
  readonly pin?: PinnedRequest
}): ReactNode {
  const { port, say, keptChanged } = useApp()
  const rights = useLastKnownRights()
  // This view of this session: nothing read in an earlier visit to it is shown on a return.
  const visit = useMemo(() => ({ sessionId }), [sessionId])
  const [waiting, setWaiting] = useState<{
    readonly visit: object
    readonly questions: readonly Question[]
    readonly atMs: number
  } | null>(null)
  const [failure, setFailure] = useState<{ readonly visit: object; readonly words: string } | null>(
    null
  )
  // The forms are the window's, not this panel's: the row that holds the panel can go, and the
  // person can leave the screen, with an answer half made.
  const { questionForms } = useApp()
  const forms = useSyncExternalStore(questionForms.subscribe, questionForms.snapshot)
  const setForms = questionForms.update
  const [refusals, setRefusals] = useState<Readonly<Record<string, string>>>({})
  const [answering, setAnswering] = useState<string | null>(null)
  // The questions whose answer may have reached the host and that no read has dropped since (the
  // phone's sheet keeps its own lock, `pin.locked`): their controls stay still, so that no second
  // answer goes where the first may have been taken.
  const [unsure, setUnsure] = useState<ReadonlySet<string>>(() => new Set())
  // The earlier send of an answer, by question, whose outcome the host could not establish and which
  // the person has been shown: the next press names it.
  const [shownSends, setShownSends] = useState<Readonly<Record<string, string>>>({})
  // Questions that ended under a person's answer. Once the worker stops listing them, what they
  // chose and why it was not recorded would go with them, so they stay until dismissed.
  const [closed, setClosed] = useState<Readonly<Record<string, Closed>>>({})
  const reads = useRef<Watch | null>(null)
  const again = useRef<() => void>(() => undefined)
  // What the last read listed, and what the person had typed, as the read that follows sees them: a
  // question that stops being listed with an answer half made in it is not lost with its form.
  const listed = useRef<readonly Question[]>([])
  const typed = useRef<Readonly<Record<string, Form>>>({})
  useEffect(() => {
    typed.current = forms
  }, [forms])
  // The questions this person has answered here: they stop being listed because they were answered,
  // and the form that made the answer is not one to keep.
  const answeredHere = useRef(new Set<string>())

  // A question that is no longer waiting, with an answer half made in it, is not lost with its form:
  // the page says how it ended, with what the person had chosen, and keeps that until they dismiss
  // it. Another device may have answered it, or it expired or was withdrawn.
  const closeEnded = useCallback(
    (gone: Question) => {
      const form = typed.current[gone.question_id]
      if (form === undefined || !holdsSomething(form)) return
      void ask(() =>
        port.questionRead({
          session_id: sessionId,
          question_id: gone.question_id,
          include_resolved: true
        })
      )
        .catch(() => undefined)
        .then((final) => {
          const ended = final?.questions.find((each) => each.question_id === gone.question_id)
          setClosed((held) => ({
            ...held,
            [gone.question_id]: {
              question: ended ?? gone,
              words: ended === undefined ? 'This question is no longer waiting.' : endedWords(ended),
              chosen: typedWords(gone, form)
            }
          }))
          setForms((held) => without(held, gone.question_id))
        })
    },
    [port, sessionId, setForms]
  )

  // A send that did not end in an answer taken here: the question is no longer the person's own
  // answer, and a read that found it gone meanwhile had left it unsaid, so how it ended is said now.
  const notAnsweredHere = (question: Question, mayHaveArrived = false, attempt?: number) => {
    // The host took no answer, so the question can be answered again. On the phone's sheet a failure
    // the host could not account for may have carried it: the question stays locked, and a read that
    // finds it gone is not taken to be another's answer. The page of every question keeps its own
    // lock until a read no longer lists the question, and closes it as it always did.
    if (mayHaveArrived && pin !== undefined) {
      pin.settled(question.question_id, 'unsure', attempt)
      return
    }
    if (mayHaveArrived) setUnsure((held) => new Set(held).add(question.question_id))
    pin?.unlock(question.question_id, attempt)
    answeredHere.current.delete(question.question_id)
    if (!listed.current.some((each) => each.question_id === question.question_id)) {
      closeEnded(question)
    }
  }

  const load = useCallback((): Promise<void> => {
    const current = reads.current?.read() ?? null
    if (current === null) return Promise.resolve()
    return ask(() => port.questionRead({ session_id: sessionId, question_id: null, include_resolved: false }))
      .then((result) => {
        if (!current()) return
        const before = listed.current
        listed.current = result.questions
        setWaiting({ visit, questions: result.questions, atMs: Date.now() })
        setFailure(null)
        for (const gone of before) {
          if (result.questions.some((each) => each.question_id === gone.question_id)) continue
          if (answeredHere.current.has(gone.question_id)) continue
          closeEnded(gone)
        }
      })
      .catch((error: unknown) => {
        if (!current()) return
        setFailure({ visit, words: failureMessage(error) })
      })
  }, [port, sessionId, visit, closeEnded])

  useEffect(() => {
    const cadence = readOnCadence(load, AGENT_READ_CADENCE_MS)
    const reading = watch([], cadence.now)
    reads.current = reading
    again.current = cadence.now
    return () => {
      cadence.stop()
      reading.stop()
      if (reads.current === reading) reads.current = null
      again.current = () => undefined
    }
  }, [load])

  const readAgain = useCallback(() => {
    again.current()
  }, [])

  const formOf = (question: Question): Form => forms[question.question_id] ?? EMPTY_FORM

  const change = (question: Question, next: Partial<Form>) => {
    setForms((current) => {
      const before = current[question.question_id] ?? EMPTY_FORM
      return {
        ...current,
        [question.question_id]: { ...before, ...next, at: before.at ?? question.revision }
      }
    })
    setRefusals((current) =>
      question.question_id in current ? without(current, question.question_id) : current
    )
  }

  const send = (question: Question) => {
    const form = formOf(question)
    // A question that changed since the person began is read again by them first: what they are
    // answering is what they see now.
    if (form.at !== null && form.at !== question.revision) {
      setForms((current) => ({
        ...current,
        [question.question_id]: { ...form, at: question.revision }
      }))
      setRefusals((current) => ({
        ...current,
        [question.question_id]:
          'This question changed while you were answering it. Read it again, then press Send.'
      }))
      return
    }
    const made = answerOf(question, form)
    if (!('answer' in made)) return
    setAnswering(question.question_id)
    const attempt = pin?.lock(question.question_id)
    // The answer is the person's own from the moment it is sent: a read on the cadence can come back
    // before the send's outcome does, and find the question gone because this answer ended it.
    answeredHere.current.add(question.question_id)
    ask(() =>
      port.questionAnswer(
        {
          session_id: sessionId,
          question_id: question.question_id,
          expected_revision: question.revision,
          answer: made.answer
        },
        undefined,
        shownSends[question.question_id]
      )
    )
      .then((outcome) => {
        // An uncertain earlier send is shown first, and the form keeps what was typed: nothing was
        // sent or kept, and the next press names the send that was shown.
        if (outcome.outcome === 'held') {
          setShownSends((current) => ({ ...current, [question.question_id]: outcome.action_id }))
          setRefusals((current) => ({ ...current, [question.question_id]: HELD_WORDS }))
          notAnsweredHere(question, false, attempt)
          keptChanged()
          return
        }
        // The host has an earlier send and has not finished with it: nothing was sent, and the form
        // keeps what was typed.
        if (outcome.outcome === 'waiting') {
          setRefusals((current) => ({
            ...current,
            [question.question_id]:
              'The host has an earlier send of your answer and has not finished with it. Nothing was sent now.'
          }))
          notAnsweredHere(question, false, attempt)
          keptChanged()
          return
        }
        setForms((current) => without(current, question.question_id))
        setShownSends((current) => without(current, question.question_id))
        // The host took it, or a copy is kept here: the question stays locked either way.
        pin?.settled(question.question_id, outcome.outcome === 'kept' ? 'kept' : 'taken', attempt)
        if (outcome.outcome === 'taken') {
          say(
            outcome.leftover
              ? 'Your answer was recorded. An older copy of it could not be removed from this device, and it will not be sent again.'
              : 'Your answer was recorded.'
          )
        } else if (outcome.outcome === 'landed') {
          say(landedWords(outcome.action_id, outcome.refused))
        } else {
          say(
            'The host did not confirm that. A copy of your answer is kept on this device, and it is sent again only if you send it.',
            'pending'
          )
        }
        keptChanged()
        onAnswered?.()
      })
      .catch((error: unknown) => {
        // The answer left with the call above. Only the computer's refusal is its word that the
        // question is over; a failure of which nothing is known may have carried the answer.
        const known = outcomeOf(error, true)
        const words = known === 'unknown' ? UNKNOWN_OUTCOME_WORDS : refusalWords(error, failureMessage(error))
        const code = failureCode(error)
        if (known === 'refused' && (code === 'QUESTION_RESOLVED' || code === 'QUESTION_EXPIRED')) {
          pin?.unlock(question.question_id, attempt)
          answeredHere.current.delete(question.question_id)
          setClosed((current) => ({
            ...current,
            [question.question_id]: { question, words, chosen: answerWords(made.answer, question) }
          }))
          setForms((current) => without(current, question.question_id))
          // The refusal of a new answer removed the answer kept before it: the kept answers are
          // read again, as for any other refusal.
          keptChanged()
          return
        }
        setRefusals((current) => ({ ...current, [question.question_id]: words }))
        notAnsweredHere(question, known === 'unknown', attempt)
        // A new answer replaces the one kept before it when it is recorded, and a refusal of it
        // removes the new one: the kept answers are read again to show what is left.
        keptChanged()
      })
      .finally(() => {
        setAnswering(null)
        readAgain()
      })
  }

  const shown = waiting?.visit === visit ? waiting : null
  const questions = shown?.questions ?? []
  const refusal = failure?.visit === visit ? failure.words : null
  const now = shown?.atMs ?? 0
  const blocked = unavailable(rights)

  // A question the worker refused an answer to has ended, whatever the last read still lists: it
  // is shown as ended, with what the person chose, and not as a question still waiting.
  const ended = Object.values(closed)
  const open = questions.filter((each) => !(each.question_id in closed))
  // The sheet is told which questions the last read listed, and draws only the one it chose.
  const onListed = pin?.onListed
  const reported = useRef<unknown>(null)
  // A read that no longer lists a question is the evidence that frees it: it was taken, or ended.
  const [readBefore, setReadBefore] = useState(shown)
  if (shown !== readBefore) {
    setReadBefore(shown)
    if (shown !== null) {
      const listed = shown.questions.map((each) => each.question_id)
      if (![...unsure].every((id) => listed.includes(id))) {
        setUnsure(new Set([...unsure].filter((id) => listed.includes(id))))
      }
    }
  }
  useEffect(() => {
    if (onListed !== undefined && shown !== null) {
      // What the sheet learns of the locks comes from a read, once; a question that ended here since
      // is told again, but that is not a read.
      const fresh = reported.current !== shown
      reported.current = shown
      onListed(
        shown.questions.filter((each) => !(each.question_id in closed)).map((each) => each.question_id),
        fresh
      )
    }
  }, [shown, closed, onListed])
  const waitingNow = pin === undefined ? open : open.filter((each) => each.question_id === pin.id)
  // The sheet names the asker the worker verified for the question it draws.
  const onAsker = pin?.onAsker
  const asker = waitingNow[0] === undefined ? null : askerOf(waitingNow[0]).executable
  useEffect(() => {
    onAsker?.(asker)
  }, [asker, onAsker])

  if (refusal !== null && waitingNow.length === 0 && ended.length === 0) {
    return (
      <Banner
        tone="warning"
        title="The questions waiting here could not be read"
        detail={refusal}
        action={<Button onClick={readAgain}>Try again</Button>}
      />
    )
  }
  if (waitingNow.length === 0 && ended.length === 0) return null

  return (
    <section className="questions" aria-label="Waiting for your answer" data-testid="questions">
      {refusal !== null ? (
        <Banner
          tone="warning"
          title="These questions were last read some time ago"
          detail={`${refusal} If the host does not confirm an answer you give now, this device keeps a copy, and sends it again only if you send it.`}
          action={<Button onClick={readAgain}>Try again</Button>}
        />
      ) : null}
      {waitingNow.map((question) => {
        const asker = askerOf(question)
        const form = formOf(question)
        const made = answerOf(question, form)
        const busy =
          answering === question.question_id ||
          unsure.has(question.question_id) ||
          (pin?.locked.has(question.question_id) ?? false)
        const problem = 'problem' in made ? made.problem : null
        const note = refusals[question.question_id] ?? null
        const idBase = `question-${question.question_id}`
        // On the phone the answer is sent from the sheet's foot, always in view, as the one strong
        // control; the lines that come and go stay in the body.
        // Away from the question's article the control is a group of its own, named by the question's
        // own heading, so that a screen reader says which question it answers.
        const headingId = pin === undefined ? undefined : `question-title-${question.question_id}`
        const sendAnswer = (
          <div
            className="row wrap question-send"
            role={pin === undefined ? undefined : 'group'}
            aria-labelledby={headingId}
          >
            {pin === undefined ? null : <AnswersStood shape="send" onShown={pin.shown} />}
            <CommitButton
              data-testid="question-send"
              tone={pin === undefined ? 'default' : 'primary'}
              disabled={!('answer' in made) || busy || blocked !== null}
              guard={pin?.guard}
              onCommit={() => {
                send(question)
              }}
            >
              Send answer
            </CommitButton>
          </div>
        )
        return (
          <article
            className={pin === undefined ? 'question' : 'question question-sheet'}
            key={question.question_id}
            data-question={question.question_id}
            data-kind={question.kind}
            data-testid="question"
          >
            {pin === undefined ? <p className="eyebrow">Waiting for your answer</p> : null}
            {pin === undefined ? null : (
              <h3 id={headingId} data-testid="question-text">
                {question.question}
              </h3>
            )}
            <Asker asker={asker} id="question" compact={pin !== undefined} />
            {pin === undefined ? <h3 data-testid="question-text">{question.question}</h3> : null}
            {question.context.length > 0 ? (
              <p className="small muted question-context" data-testid="question-context">
                {question.context}
              </p>
            ) : null}
            {/* On the phone nothing above the decisions changes its length as time passes: the time
                left is read under Details. */}
            {pin === undefined ? <p className="small faint">{expiryWords(question, now)}</p> : null}
            {question.kind === 'input' ? (
              <label className="form-field" htmlFor={`${idBase}-text`}>
                <span>Your answer</span>
                <textarea
                  id={`${idBase}-text`}
                  rows={3}
                  value={form.text}
                  disabled={busy || blocked !== null}
                  onChange={(event) => {
                    change(question, { text: event.target.value })
                  }}
                />
              </label>
            ) : (
              <fieldset className="question-choices" disabled={busy || blocked !== null}>
                <legend className="small muted">
                  {question.kind === 'confirm' ? 'Yes or no' : 'Choose one'}
                </legend>
                {(question.kind === 'confirm'
                  ? [
                      { choice_id: 'yes', label: 'Yes' },
                      { choice_id: 'no', label: 'No' }
                    ]
                  : listedChoices(question)
                ).map((choice) => (
                  <label className="question-choice" key={choice.choice_id}>
                    <input
                      type="radio"
                      name={`${idBase}-pick`}
                      checked={!form.other && form.pick === choice.choice_id}
                      onChange={() => {
                        change(question, { pick: choice.choice_id, other: false })
                      }}
                    />
                    <span>{choice.label}</span>
                  </label>
                ))}
                {offersSomethingElse(question) ? (
                  <>
                    <label className="question-choice">
                      <input
                        type="radio"
                        name={`${idBase}-pick`}
                        checked={form.other}
                        onChange={() => {
                          change(question, { other: true })
                        }}
                      />
                      <span>Something else</span>
                    </label>
                    {form.other ? (
                      <label className="form-field" htmlFor={`${idBase}-other`}>
                        <span>What you would say instead</span>
                        <textarea
                          id={`${idBase}-other`}
                          rows={3}
                          value={form.text}
                          onChange={(event) => {
                            change(question, { text: event.target.value })
                          }}
                        />
                      </label>
                    ) : null}
                  </>
                ) : null}
              </fieldset>
            )}
            {problem !== null ? (
              <p className="small warning-text" data-testid="question-problem">
                {problem}
              </p>
            ) : null}
            {note !== null ? (
              <p className="small warning-text" role="status" data-testid="question-refusal">
                {note}
              </p>
            ) : null}
            {blocked !== null ? (
              <p className="small warning-text" data-testid="question-unavailable">
                {blocked}
              </p>
            ) : null}
            {pin === undefined || pin.foot === null
              ? sendAnswer
              : createPortal(sendAnswer, pin.pair ?? pin.foot)}
            {pin === undefined ? null : (
              <details className="question-details">
                <summary>Details</summary>
                <p className="small faint" data-testid="question-expiry">
                  {expiryWords(question, now)}
                </p>
                <p className="small muted" data-testid="question-asker-process">
                  {asker.process}
                </p>
                {asker.path !== null ? (
                  <p className="small faint question-path" data-testid="question-asker-path">
                    <TechnicalWord text={asker.path} />
                  </p>
                ) : null}
              </details>
            )}
          </article>
        )
      })}
      {ended.map(({ question, words, chosen }) => (
        <article
          className="question kept"
          key={question.question_id}
          data-question={question.question_id}
          data-testid="question-ended"
        >
          <p className="eyebrow">No longer waiting</p>
          <h3>{question.question}</h3>
          <p className="small warning-text" role="status" data-testid="question-refusal">
            {words}
          </p>
          <p className="small muted">You had chosen {chosen}.</p>
          <div className="row wrap">
            <Button
              tone="quiet"
              onClick={() => {
                setClosed((current) => without(current, question.question_id))
              }}
            >
              Dismiss
            </Button>
          </div>
        </article>
      ))}
    </section>
  )
}

/** One kept answer, as the person reads it. */
function KeptRow({
  kept,
  settled,
  where,
  sendHeld,
  discardHeld,
  unsure,
  onSend,
  onDismiss
}: {
  readonly kept: KeptAnswer
  readonly settled: SettledAnswer | null
  /** The session it was given in, as a person names it, or null when it cannot be named now. */
  readonly where: ReactNode
  /** Whether a send is held: on its way, or of unknown outcome and not yet freed. */
  readonly sendHeld: boolean
  /** Whether the copy is held still: a send of it is on its way. A copy can be discarded otherwise. */
  readonly discardHeld: boolean
  /** Whether nothing is known of what became of the last send. */
  readonly unsure: boolean
  readonly onSend: () => void
  readonly onDismiss: () => void
}): ReactNode {
  const question = settled?.question ?? null
  return (
    <article
      className="question kept"
      data-question={kept.question_id}
      data-standing={settled?.standing ?? 'unchecked'}
      data-testid="kept-answer"
    >
      <p className="eyebrow">Answers kept on this device</p>
      <p className="small muted" data-testid="kept-answer-where">
        {where ?? 'A session this device cannot name now'}
      </p>
      {question !== null ? (
        <>
          <Asker asker={askerOf(question)} id="kept-answer" />
          <p data-testid="kept-answer-question">
            The question: <strong>{question.question}</strong>
          </p>
        </>
      ) : (
        <p className="small muted" data-testid="kept-answer-asker">
          {settled === null
            ? 'Who asked is shown once this session has been checked.'
            : 'Who asked cannot be shown: the session no longer lists this question.'}
        </p>
      )}
      <p data-testid="kept-answer-text">
        You answered {answerWords(kept.answer, question ?? undefined)}
        {question === null ? ' to a question in this session' : ''}, and the host did not confirm it
        took the answer. A copy is kept here.
      </p>
      <p className="small muted" data-testid="kept-answer-standing">
        {unsure
          ? KEPT_UNSURE_WORDS
          : settled === null
            ? 'This session has not been checked since. This device has sent nothing since.'
            : standingWords(settled)}
      </p>
      <div className="row wrap">
        {settled?.standing === 'offered' ? (
          <CommitButton data-testid="kept-answer-send" disabled={sendHeld} onCommit={onSend}>
            Send it now
          </CommitButton>
        ) : null}
        <CommitButton
          tone="quiet"
          data-testid="kept-answer-dismiss"
          disabled={discardHeld}
          onCommit={onDismiss}
        >
          Discard
        </CommitButton>
      </div>
    </article>
  )
}

/** Where the sends of kept answers that are on their way are held, outside the rows that draw them. */
export interface SendLocks {
  /** Whether the send is held: on its way, or of unknown outcome and not yet freed. */
  readonly has: (sessionId: string, questionId: string) => boolean
  /** Whether the send is on its way. The copy cannot be discarded then, and can be after `unsure`. */
  readonly onItsWay: (sessionId: string, questionId: string) => boolean
  readonly lock: (sessionId: string, questionId: string) => void
  readonly unlock: (sessionId: string, questionId: string) => void
  /** The host took the kept answer: its question stays locked as taken until a read drops it. */
  readonly taken: (sessionId: string, questionId: string) => void
  /**
   * Nothing is known of what became of the send. Its question stays locked as unsure, and never as
   * taken, and the send stays held until a view that opens later has read the session.
   */
  readonly unsure: (sessionId: string, questionId: string) => void
  /** The sends of unknown outcome that are held now. */
  readonly unsureSends: () => readonly { readonly sessionId: string; readonly questionId: string }[]
}

/**
 * The answers kept on this device, for one session or for all of them.
 *
 * The list needs no host and is shown first. Where a session can be reached, it is asked where each
 * answer's question stands, and each session's answer is applied when it arrives; where it cannot,
 * the answers are shown as they are kept, unchecked.
 */
export function KeptAnswers({
  sessionId,
  review,
  sends
}: {
  readonly sessionId?: string
  /**
   * Given, the phone's sheet: the answers whose send is on its way are held here and not in the rows,
   * so closing the sheet and opening it again does not free a second send. Without it the rows hold
   * their own.
   */
  readonly sends?: SendLocks
  /**
   * Given, the phone's place: the answers are counted and one control opens them, and nothing here
   * sends or discards one. The sheet that `review` opens draws the answers without it.
   */
  readonly review?: () => void
}): ReactNode {
  const { port, say, keptVersion, keptChanged } = useApp()
  const [kept, setKept] = useState<readonly KeptAnswer[]>([])
  const [unreadable, setUnreadable] = useState(0)
  const [failure, setFailure] = useState<string | null>(null)
  const [settled, setSettled] = useState<ReadonlyMap<string, SettledAnswer>>(new Map())
  const [named, setNamed] = useState<ReadonlyMap<string, ReactNode>>(new Map())
  const [busy, setBusy] = useState<string | null>(null)
  // The kept answers whose send is of unknown outcome and that no read has dropped since.
  const [unsure, setUnsure] = useState<ReadonlySet<string>>(() => new Set())
  // The sends of unknown outcome that the window held before this view opened (the phone's sheet
  // closes and opens again; the window keeps them). A read of this view that has checked their
  // session frees them: it names the earlier send, and the next send names it too.
  const earlier = useRef<readonly { readonly sessionId: string; readonly questionId: string }[] | null>(
    null
  )
  earlier.current ??= sends?.unsureSends() ?? []
  const reads = useRef<Watch | null>(null)
  const again = useRef<() => void>(() => undefined)

  const load = useCallback((): Promise<void> => {
    const current = reads.current?.read() ?? null
    if (current === null) return Promise.resolve()
    return ask(() => port.questionKept())
      .then(async (list) => {
        if (!current()) return
        const all = list.answers.filter(
          (each) => sessionId === undefined || each.session_id === sessionId
        )
        setKept(all)
        setUnreadable(list.unreadable)
        setFailure(null)
        const here = new Set(all.map((each) => each.question_id))
        setSettled((held) => new Map([...held].filter(([id]) => here.has(id))))
        // A send of unknown outcome is freed by a read that no longer lists the answer.
        setUnsure((held) =>
          [...held].every((id) => here.has(id)) ? held : new Set([...held].filter((id) => here.has(id)))
        )
        const sessions = [...new Set(all.map((each) => each.session_id))]
        // Each session's answer is applied as it arrives, so one that does not answer holds nothing.
        await Promise.all(
          sessions.map(async (session) => {
            try {
              const standing = await port.questionSettle(session)
              if (!current()) return
              setSettled((held) => {
                const next = new Map(held)
                for (const each of standing) next.set(each.draft.question_id, each)
                return next
              })
              const read = new Set(standing.map((each) => each.draft.question_id))
              const freed = (earlier.current ?? []).filter(
                (each) => each.sessionId === session && read.has(each.questionId)
              )
              for (const each of freed) sends?.unlock(each.sessionId, each.questionId)
              if (freed.length > 0) {
                earlier.current = (earlier.current ?? []).filter((each) => !freed.includes(each))
              }
            } catch {
              // Not checked: a session that cannot be reached says nothing, and nothing is retired.
            }
          })
        )
      })
      .catch((error: unknown) => {
        if (!current()) return
        setFailure(failureMessage(error))
      })
  }, [port, sessionId, sends])

  useEffect(() => {
    const cadence = readOnCadence(load, KEPT_READ_CADENCE_MS)
    const reading = watch([], cadence.now)
    reads.current = reading
    again.current = cadence.now
    return () => {
      cadence.stop()
      reading.stop()
      if (reads.current === reading) reads.current = null
      again.current = () => undefined
    }
  }, [load])

  // Another screen kept, sent or dismissed an answer: read again at once rather than on the cadence.
  useEffect(() => {
    again.current()
  }, [keptVersion])

  // The sessions the answers were given in are named when the host can name them. A host out of
  // reach leaves the names out, and the answers are shown without them.
  useEffect(() => {
    if (kept.length === 0) return undefined
    let current = true
    ask(() => port.sessionList({ environment_id: null, include_closed: true }))
      .then((result) => {
        if (!current) return
        setNamed(
          new Map(
            result.sessions.map((each) => [
              each.session_id,
              <>
                Session {each.display_number} · <TechnicalWord text={each.cwd} />
              </>
            ])
          )
        )
      })
      .catch(() => undefined)
    return () => {
      current = false
    }
  }, [port, kept.length])

  if (kept.length === 0 && unreadable === 0 && failure === null) return null

  return (
    <section
      className="questions"
      aria-label="Answers kept on this device"
      data-testid="kept-answers"
    >
      {failure !== null ? (
        <Banner
          tone="warning"
          title="The answers kept on this device could not be read"
          detail={failure}
          action={<Button onClick={() => again.current()}>Try again</Button>}
        />
      ) : null}
      {unreadable > 0 ? (
        <Banner
          tone="warning"
          title="Some answers kept on this device could not be read"
          detail="They are left where they are, and nothing has been done with them."
        />
      ) : null}
      {review !== undefined && kept.length > 0 ? (
        <article className="question kept" data-testid="kept-answers-summary">
          <p className="eyebrow">Answers kept on this device</p>
          <p>
            {kept.length === 1
              ? 'One answer is kept on this device.'
              : `${String(kept.length)} answers are kept on this device.`}{' '}
            The host did not confirm that it took them.
          </p>
          <Button onClick={review}>Review</Button>
        </article>
      ) : null}
      {(review === undefined ? kept : []).map((each) => (
        <KeptRow
          key={each.question_id}
          kept={each}
          settled={settled.get(each.question_id) ?? null}
          where={named.get(each.session_id) ?? null}
          sendHeld={
            busy === each.question_id ||
            unsure.has(each.question_id) ||
            (sends?.has(each.session_id, each.question_id) ?? false)
          }
          // The copy is a local way out: it can be discarded while the send is of unknown outcome,
          // and not while a send of it is on its way.
          discardHeld={
            busy === each.question_id || (sends?.onItsWay(each.session_id, each.question_id) ?? false)
          }
          unsure={
            unsure.has(each.question_id) ||
            ((sends?.has(each.session_id, each.question_id) ?? false) &&
              !(sends?.onItsWay(each.session_id, each.question_id) ?? false))
          }
          onSend={() => {
            setBusy(each.question_id)
            sends?.lock(each.session_id, each.question_id)
            let unclear = false
            // An uncertain earlier send the page has shown in the kept answer's standing is the one
            // this press names.
            const standing = settled.get(each.question_id)
            const shown = standing?.standing === 'offered' ? standing.quote : null
            ask(() =>
              port.questionSendKept({
                questionId: each.question_id,
                draftedAtMs: each.drafted_at_ms,
                ...(shown === null ? {} : { acknowledged: shown })
              })
            )
              .then((outcome) => {
                // The host took the answer: its question reads as taken, though the kept copy goes.
                if (outcome.outcome === 'landed' || outcome.outcome === 'taken') {
                  sends?.taken(each.session_id, each.question_id)
                }
                if (outcome.outcome === 'landed') {
                  say(landedWords(outcome.action_id, outcome.refused))
                } else if (outcome.outcome === 'waiting') {
                  say(
                    'The host has an earlier send of your answer and has not finished with it. Nothing was sent now.',
                    'pending'
                  )
                } else {
                  say(
                    outcome.outcome === 'taken' && outcome.leftover
                      ? 'Your answer was recorded. A copy of it could not be removed from this device, and it will not be sent again.'
                      : 'Your answer was recorded.'
                  )
                }
              })
              .catch((error: unknown) => {
                // The send left with the call above. A failure of which nothing is known may have
                // carried the answer: its row stays locked until a read no longer lists it.
                if (outcomeOf(error, true) === 'unknown') {
                  unclear = true
                  setUnsure((held) => new Set(held).add(each.question_id))
                  // The window's lock says that nothing is known, and never that the host took it.
                  sends?.unsure(each.session_id, each.question_id)
                  say(UNKNOWN_OUTCOME_WORDS, 'danger')
                  return
                }
                say(keptRefusalWords(error, failureMessage(error)), 'danger')
              })
              .finally(() => {
                setBusy(null)
                // The phone's sheet keeps the hold of a send of unknown outcome; every other send
                // is released here.
                if (!unclear) sends?.unlock(each.session_id, each.question_id)
                keptChanged()
              })
          }}
          onDismiss={() => {
            setBusy(each.question_id)
            ask(() =>
              port.questionDismissKept({
                questionId: each.question_id,
                draftedAtMs: each.drafted_at_ms
              })
            )
              .catch((error: unknown) => {
                say(failureMessage(error), 'danger')
              })
              .finally(() => {
                setBusy(null)
                keptChanged()
              })
          }}
        />
      ))}
    </section>
  )
}
