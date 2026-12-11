/**
 * The requests a session's agent is waiting on a person for, each answered with one of the decisions
 * its decoder offered.
 *
 * Section 11 makes an installed decoder part of the trust boundary: what it read is shown beside the
 * request the agent actually sent, with whose decoder it was, so a person can check the one against
 * the other before answering. The decisions are the upstream's own, in its order, and each commits
 * only on a completed action. What is allowed, the agent then does with its own permissions on the
 * host, and nothing here says otherwise.
 */

import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { createPortal } from 'react-dom'

import type {
  AgentApprovalInspectResult,
  AgentCapabilitiesResult,
  AgentInstanceSummary,
  OfferedDecision,
  PendingResource
} from '@kalareach/protocol'
import { base64UrlToBytes } from '@kalareach/protocol'

import { TechnicalWord } from '../components/TechnicalWord'
import { Banner, Button, CommitButton, type PressGuard } from '../components/ui'
import { AnswersStood } from './AnswersStood'
import { AGENT_READ_CADENCE_MS } from '../app/agent'
import { readOnCadence } from '../app/cadence'
import { useConnectionRights } from '../app/rights'
import { useApp } from '../app/state'
import { failureMessage, failureRetry, watch, type Watch } from '../host/port'
import type { Choice, Emphasis } from '../mobile/approval-emphasis/choose'
import { ask } from '../mobile/model/call'
import {
  actionableApprovals,
  type ApprovalNotice,
  approvalNoticeFor,
  capabilityRecords,
  composerOffers,
  isChannelPackage,
  requestLabel,
  subjectOf,
  targetOf
} from '../model/agent'
import { describeElapsed } from '../model/attention'
import {
  ANSWER_UNKNOWN_WORDS,
  answeredState,
  CHANNEL_ANSWER_LINE,
  CHANNEL_ANSWER_WORDS,
  channelAnswersRest,
  endsAsChannelEnd,
  outcomeMessage,
  outcomeOf,
  outcomeTone
} from '../model/receipts'

/** How much of a request's original bytes is shown before the rest is counted instead. */
const SHOWN_SOURCE_CHARS = 4096

/** How many answers a channel took are kept as a line each beside the requests; the rest are counted. */
const SHOWN_UNCONFIRMED = 5

/** The states of an answer that the host did not take: the request still waits. */
const NOT_TAKEN: ReadonlySet<string> = new Set(['refused', 'rejected', 'not_taken'])

/** One request, with what its decoder read and what the instance can do now. */
interface Waiting {
  readonly resource: PendingResource
  /** What the host read of the request, or null when that read failed ([`failure`]). */
  readonly inspection: AgentApprovalInspectResult | null
  /**
   * Why the host could not be asked what the request holds, shown apart from the facts it did give.
   * On the phone a request that was read before keeps that reading, and then both are given: what
   * stands is what was read earlier.
   */
  readonly failure: string | null
  readonly facts: AgentCapabilitiesResult
  /** Whether the request's instance takes answers over a channel that confirms nothing. */
  readonly channel: boolean
  /** The instance the request came from, as the host lists it. */
  readonly instance: AgentInstanceSummary | null
}

/**
 * The phone's sheet answers one request. The sheet chooses it and keeps it while the list is read
 * again, so a request that arrives never changes what the buttons answer.
 */
export interface PinnedRequest {
  /** The request that is drawn. Null: none is chosen yet, and nothing is drawn. */
  readonly id: string | null
  /** The open requests after each read, in the order the host listed them. */
  readonly onListed: (ids: readonly string[], fresh: boolean) => void
  /**
   * The requests whose answer is on its way, or was taken and has not yet been dropped by a read.
   * The sheet keeps them, so closing it and opening it again does not free a request to be answered
   * twice.
   */
  readonly locked: { readonly has: (id: string) => boolean }
  /**
   * An answer to this request is sent now. The mark that it returns names this press, and what a
   * later call says of an older press never changes the lock of a newer one.
   */
  readonly lock: (id: string) => number
  /** The request needs no lock: the host ended it, or the answer was never sent. */
  readonly unlock: (id: string, attempt: number | undefined) => void
  /** The host did not take the answer to this request, so it can be answered again. */
  readonly refused: (id: string, attempt: number | undefined) => void
  /**
   * What became of the answer, when the host's word is not that it took nothing: it was taken, the
   * host cannot say, or a copy is kept on this device. The request stays locked in each case. The
   * action is the host's identifier of the answer, where it gave one.
   */
  readonly settled: (
    id: string,
    how: 'taken' | 'unsure' | 'kept',
    attempt: number | undefined,
    action?: string
  ) => void
  /**
   * The host holds the answer to this request and has not finished with it: the request stays locked
   * while the record of this action is followed, and is released if the record says nothing was taken.
   */
  readonly followed: (id: string, action: string, attempt: number | undefined) => void
  /** Who asked the request that is drawn, as the request itself says it; null while none is drawn. */
  readonly onAsker: (asker: string | null) => void
  /**
   * The foot of the sheet, where the answers stand so that they are always in view while the body
   * above them scrolls. Null where there is none (not yet made, or a parent that gives none): the
   * answers are then drawn in place, at the end of the request, so that no request is ever drawn
   * without them.
   */
  readonly foot: HTMLElement | null
  /**
   * Where the sentence about what an answer allows stands when no pair stands under the answers: above
   * them, and out of any scroll they have. Absent or null, the sentence stands with the answers.
   */
  readonly lead?: HTMLElement | null
  /**
   * The test that every answer's press passes at its start and at its release: the answers have stood
   * still since before it began, and what the answer needs is whole in the room that a person sees. A
   * press that fails sends nothing and changes nothing.
   */
  readonly guard: PressGuard
  /**
   * What the answers say of themselves as they are drawn: their shape, or `null` as they go. The sheet
   * starts the clock that `takes` reads again when answers come back after they were away and when
   * their shape changes.
   */
  readonly shown: (shape: string | null) => void
  /**
   * Whether the block that commits fits the room ('fits': the strong look may be drawn) or goes by
   * with the request ('scrolls': the refusal and the allowing answer take one default look, and the
   * quiet answers stay quiet).
   */
  readonly fit: 'fits' | 'scrolls'
  /**
   * Where the pair of answers that takes the strong look stands, after the answers that are quiet.
   * Absent or null, the pair follows the other answers wherever they are drawn.
   */
  readonly pair?: HTMLElement | null
  /**
   * Which answer, if any, takes the strong look, given what the sheet knows of the request. Absent,
   * every answer is drawn alike, in the data's order, with no mark of its own.
   */
  readonly emphasis?: (choice: Choice) => Emphasis
}

/** The look of one drawn answer. */
type Mark = 'strong' | 'refuse' | 'quiet' | 'neutral'

/** One answer as it is drawn: the decision, and the look it takes (none where none is asked for). */
interface Drawn {
  readonly decision: OfferedDecision
  readonly mark: Mark | null
}

/**
 * The answers as they are drawn: the rows of full width, then the pair that stands as the last row.
 * With no emphasis asked for they are all rows, in the data's order, with no mark. The shape is the
 * function's answer as if the request could be answered and no lock held: a pair puts the other
 * answers in the rows, in the data's order, and the refusal then the answer that allows this one
 * request in the pair. The look is its answer with both as they are: while a lock holds a pair, or
 * where the request cannot be answered here, every answer keeps its place and carries the neutral
 * mark, so that neither a press nor a read moves anything. Where the block that commits goes by with
 * the request (`plain`), the refusal and the allowing answer take the one default look, the refusal
 * first, and the quiet answers stay quiet.
 */
function drawnAnswers(
  decisions: readonly OfferedDecision[],
  shape: Emphasis | undefined,
  look: Emphasis | undefined,
  plain: boolean
): { readonly rows: readonly Drawn[]; readonly pair: readonly Drawn[] } {
  if (shape === undefined || look === undefined) {
    return { rows: decisions.map((decision) => ({ decision, mark: null })), pair: [] }
  }
  if (shape.kind === 'neutral') {
    return { rows: decisions.map((decision) => ({ decision, mark: 'neutral' })), pair: [] }
  }
  const { allowOnce, refuse } = shape
  const looks = look.kind === 'pair'
  const among = (mark: Exclude<Mark, 'neutral'>) =>
    decisions
      .filter((decision) =>
        mark === 'strong'
          ? decision.option_id === allowOnce
          : mark === 'refuse'
            ? decision.option_id === refuse
            : decision.option_id !== allowOnce && decision.option_id !== refuse
      )
      .map((decision) => ({
        decision,
        mark: !looks ? ('neutral' as const) : plain && mark !== 'quiet' ? ('neutral' as const) : mark
      }))
  return { rows: among('quiet'), pair: [...among('refuse'), ...among('strong')] }
}

/** The button look of each mark: the strong answer is the look's primary button, the others stay quiet. */
const MARK_TONE: Record<Mark, 'default' | 'primary' | 'quiet'> = {
  strong: 'primary',
  refuse: 'default',
  quiet: 'quiet',
  neutral: 'default'
}

/**
 * What a person reading the text cannot be shown as it stands: the replacement character that stands
 * for bytes that could not be read; the format characters (the direction controls and marks, the
 * zero-width characters and the rest of the class), which are not drawn or change the order of the
 * characters about them; the characters that the Unicode standard marks as not drawn by default
 * (`Default_Ignorable_Code_Point`: the variation selectors, the Hangul fillers, the combining grapheme
 * joiner and the rest); the line and paragraph separators, which break the drawn text where nothing
 * in the text shows it; the braille pattern blank (U+2800), which is drawn as a blank cell; and the
 * controls: U+0000 to U+0008, U+000B, U+000C, U+000E to U+001F, the delete control and the C1
 * controls (U+007F to U+009F), which two of the three engines draw as nothing.
 * The tab, the line feed and the carriage return are not in the class: both elements that draw the text
 * show them as white space (the source keeps the tab and the line feed as they stand; the heading
 * collapses each of the three into the space about it). Named limits: a combining mark that
 * strikes through a letter (U+0338 and its kind) and letters of one script that look like letters of
 * another are not in the class; nor are the private use area, the object replacement character,
 * unpaired surrogates and the space look-alikes (U+00A0, U+1680, U+2000 to U+200A, U+202F, U+205F and
 * U+3000): a text with one of them keeps its look. A text with an emoji that carries a variation
 * selector or a joiner takes the neutral look, which is the safe side.
 */
const NOT_SHOWN_AS_SENT =
  // eslint-disable-next-line no-control-regex -- the class names the control characters on purpose
  /[\u{0}-\u{8}\u{B}\u{C}\u{E}-\u{1F}\u{7F}-\u{9F}\u{2028}\u{2029}\u{2800}\u{FFFD}\p{Cf}\p{Default_Ignorable_Code_Point}]/u

/**
 * The request the agent sent, as text a person can read, how much of it is not shown, and whether
 * what is shown is all of it, as it was sent: bytes that cannot be read, characters that are not drawn
 * or that change what is drawn beside them, and a cut each leave something of what the agent sent
 * unseen or read otherwise.
 */
function sourceText(encoded: string): {
  readonly text: string
  readonly more: number
  readonly whole: boolean
} {
  let text: string
  try {
    text = new TextDecoder('utf-8', { fatal: false }).decode(base64UrlToBytes(encoded))
  } catch {
    return { text: 'These bytes could not be read as text.', more: 0, whole: false }
  }
  return text.length > SHOWN_SOURCE_CHARS
    ? { text: text.slice(0, SHOWN_SOURCE_CHARS), more: text.length - SHOWN_SOURCE_CHARS, whole: false }
    : { text, more: 0, whole: !NOT_SHOWN_AS_SENT.test(text) }
}

/**
 * The notice for an agent that asks for approvals in its terminal: it says so, says why they are not
 * answered here, and offers the way to the terminal where it can.
 */
export function ApprovalOffer({
  notice,
  onOpenTerminal
}: {
  readonly notice: ApprovalNotice
  /** Takes the person to the session's terminal, in whichever shell draws the notice. */
  readonly onOpenTerminal: () => void
}): ReactNode {
  return (
    <section className="approval-offer" aria-label="Approvals" data-testid="approval-offer">
      <p>Claude Code asks for approvals in its terminal. Answer them there.</p>
      <p className="small muted" data-testid="approval-offer-reason">
        {notice.sentence}
      </p>
      {notice.terminal === 'offer' ? (
        <Button onClick={onOpenTerminal}>Open the terminal</Button>
      ) : (
        <p className="small muted" data-testid="approval-offer-terminal">
          {notice.terminal === 'no_input'
            ? 'This device cannot type in the terminal, so it cannot answer Claude Code’s approvals.'
            : 'This device is not connected, so it cannot answer Claude Code’s approvals.'}
        </p>
      )}
    </section>
  )
}

/** The approvals waiting in one session. */
export function ApprovalRequests({
  sessionId,
  onAnswered,
  openTerminal,
  pin
}: {
  readonly sessionId: string
  /** Called once an answer has been taken, so what listed the request can read again. */
  readonly onAnswered?: () => void
  /** Given, the phone's layout: one request, set out for a sheet. Without it every request is drawn. */
  readonly pin?: PinnedRequest
  /**
   * Given, a request that cannot be answered here gets the notice that says where to answer it,
   * which a conversation draws once above its requests and the inbox draws on the card; this takes
   * the person to the session's terminal.
   */
  readonly openTerminal?: () => void
}): ReactNode {
  const { port, say } = useApp()
  const rights = useConnectionRights()
  // This view of this session: nothing read in an earlier visit to it is shown on a return.
  const visit = useMemo(() => ({ sessionId }), [sessionId])
  // What the newest read found, in the visit it was read in, and when: how long ago each request
  // was made is measured to the read that listed it.
  const [waiting, setWaiting] = useState<{
    readonly visit: object
    readonly requests: readonly Waiting[]
    /** Approvals of a channel instance that were answered and that the host still lists as uncertain. */
    readonly held: readonly PendingResource[]
    readonly atMs: number
  } | null>(null)
  const [failure, setFailure] = useState<{ readonly visit: object; readonly words: string } | null>(
    null
  )
  // The request whose answer is on its way: its controls stand still until the host has answered.
  const [answering, setAnswering] = useState<string | null>(null)
  // The requests whose answer may have reached the host and that no read has dropped since (the
  // phone's sheet keeps its own lock, `pin.locked`): their controls stay still, so that no second
  // answer goes where the first may have been taken.
  const [unsure, setUnsure] = useState<ReadonlySet<string>>(() => new Set())
  // Every read, on opening, on the cadence, after an answer and on a retry, goes through one
  // cadence under one watch: one read at a time, only the newest read's answer shown.
  const reads = useRef<Watch | null>(null)
  const again = useRef<() => void>(() => undefined)
  // The phone keeps the last good reading of each request it draws (see `load`).
  const pinned = pin !== undefined
  const inspected = useRef(new Map<string, AgentApprovalInspectResult>())

  // Answers a channel took end for good on the host's own word, and the connection stops counting
  // them. The word is the host's only once its receipt for the action reads unknown: an answer that
  // was lost on the way has no receipt on the worker, and nothing is released for it. The receipt
  // is read on the link the answer was sent on. An action stays here, to be asked about again with
  // the next read, only while the host may still change what its receipt says (it is with the
  // host and not done) or while a failure's own retry category lets the page try again; one that
  // is still on its way is not started a second time.
  const unreleased = useRef(new Map<string, { session: string; action: string }>())
  const releasing = useRef(new Set<string>())
  const release = useCallback(
    (session: string, action: string) => {
      const key = `${session}\n${action}`
      if (releasing.current.has(key)) return
      releasing.current.add(key)
      port
        .actionRead({ session_id: session, action_id: action })
        .then(async (record): Promise<boolean> => {
          const state = record.receipt.state
          if (state === 'unknown') {
            await port.settleAction({ session_id: session, action_id: action })
            return false
          }
          return state === 'received' || state === 'accepted' || state === 'dispatching'
        })
        .then(
          (stillWithTheHost) => {
            if (stillWithTheHost) unreleased.current.set(key, { session, action })
            else unreleased.current.delete(key)
          },
          (error: unknown) => {
            if (failureRetry(error) === 'transient') unreleased.current.set(key, { session, action })
            else unreleased.current.delete(key)
          }
        )
        .finally(() => {
          releasing.current.delete(key)
        })
    },
    [port]
  )

  const load = useCallback((): Promise<void> => {
    const current = reads.current?.read() ?? null
    if (current === null) return Promise.resolve()
    // A release that failed is tried again with each read.
    for (const { session, action } of unreleased.current.values()) {
      if (session === sessionId) release(session, action)
    }
    return ask(async () => {
      const agents = await port.sessionAgents(sessionId)
      const channelInstances = new Set(
        agents.instances.instances
          .filter((instance) => isChannelPackage(instance.plugin_id))
          .map((instance) => instance.application_instance_id)
      )
      const held = agents.resources
        .filter(
          (resource) =>
            resource.kind === 'approval' &&
            resource.state === 'uncertain' &&
            channelInstances.has(resource.application_instance_id)
        )
        .sort((a, b) => Number(b.recorded_at) - Number(a.recorded_at))
      const open = actionableApprovals(agents.resources)
      const instances = [...new Set(open.map((resource) => resource.application_instance_id))]
      const facts = new Map(
        await Promise.all(
          instances.map(
            async (instance) =>
              [
                instance,
                await port.agentCapabilities({ subject: subjectOf(sessionId, instance) })
              ] as const
          )
        )
      )
      const requests = await Promise.all(
        open.map(async (resource): Promise<Waiting> => {
          const instanceFacts = facts.get(resource.application_instance_id)
          if (instanceFacts === undefined) throw new Error('an instance was not read')
          const known = {
            resource,
            facts: instanceFacts,
            channel: channelInstances.has(resource.application_instance_id),
            instance:
              agents.instances.instances.find(
                (each) => each.application_instance_id === resource.application_instance_id
              ) ?? null
          }
          // The instance, capability and binding facts are the host's own and are read already. A
          // request the host cannot read to the end (its store refuses reads, say) keeps what they
          // say, and its failure is shown beside them: it does not take the other requests, or the
          // terminal's notice, with it.
          try {
            const inspection = await port.approvalInspect({
              subject: subjectOf(sessionId, resource.application_instance_id),
              resource_id: resource.resource_id
            })
            if (pinned) inspected.current.set(resource.resource_id, inspection)
            return { ...known, inspection, failure: null }
          } catch (error: unknown) {
            // On the phone a request that was read keeps that reading while a later read fails, so
            // that its answers stay where they are, and the failure is said beside it.
            const earlier = pinned ? inspected.current.get(resource.resource_id) : undefined
            return { ...known, inspection: earlier ?? null, failure: failureMessage(error) }
          }
        })
      )
      for (const id of inspected.current.keys()) {
        if (!open.some((resource) => resource.resource_id === id)) inspected.current.delete(id)
      }
      return { requests, held }
    })
      .then(({ requests, held }) => {
        if (!current()) return
        setWaiting({ visit, requests, held, atMs: Date.now() })
        setFailure(null)
      })
      .catch((error: unknown) => {
        if (!current()) return
        setFailure({ visit, words: failureMessage(error) })
      })
  }, [port, sessionId, visit, release, pinned])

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

  const answer = (request: Waiting, decision: OfferedDecision) => {
    setAnswering(request.resource.resource_id)
    const attempt = pin?.lock(request.resource.resource_id)
    // The answer may have arrived and nothing says so: the request stays locked, on the phone's
    // sheet and on a list alike, until a read no longer lists it. It holds whether the host's
    // reply came as a failure or as an answer that carries no outcome.
    const holdUnsure = (id: string, action?: string) => {
      pin?.settled(id, 'unsure', attempt, action)
      if (pin === undefined) setUnsure((held) => new Set(held).add(id))
    }
    ask(() =>
      port.approvalRespond({
        target: targetOf(sessionId, request.resource.application_instance_id, request.facts.binding),
        resource_id: request.resource.resource_id,
        option_id: decision.option_id
      })
    )
      .then((settled) => {
        // An answer the host did not take leaves the request waiting, to be answered again. One the
        // host cannot account for may have arrived, so its request stays locked. One the host holds
        // and has not finished with is followed by its record, which says later what became of it.
        const state = answeredState(settled)
        const id = request.resource.resource_id
        if (NOT_TAKEN.has(state)) pin?.refused(id, attempt)
        else if (state === 'unknown') holdUnsure(id, settled.action_id ?? undefined)
        else if (state === 'applied') pin?.settled(id, 'taken', attempt)
        else if (settled.action_id !== null) pin?.followed(id, settled.action_id, attempt)
        // The completion feedback waits for the host: what it answered, not what the network did.
        // An answer a channel took and the host's own word left unknown says so, and the
        // connection stops counting it; a lost answer, and any other unknown outcome, say the one
        // line of an answer of which nothing is known, as a failure of that kind does.
        if (endsAsChannelEnd(settled, request.channel)) {
          say(CHANNEL_ANSWER_WORDS, 'neutral')
          if (settled.action_id !== null) release(sessionId, settled.action_id)
          return
        }
        say(
          state === 'unknown'
            ? ANSWER_UNKNOWN_WORDS
            : outcomeMessage(`You chose “${decision.label}”`, settled),
          outcomeTone(settled)
        )
      })
      .catch((error: unknown) => {
        // The answer left with the call above. A failure of which nothing is known may have carried
        // it: the lock stays, on the phone's sheet and on a list alike, until a read no longer lists
        // the request. Only the computer's refusal, or proof that nothing was sent, frees it.
        const id = request.resource.resource_id
        const unknown = outcomeOf(error, true) === 'unknown'
        if (unknown) holdUnsure(id)
        else pin?.unlock(id, attempt)
        say(unknown ? ANSWER_UNKNOWN_WORDS : failureMessage(error), 'danger')
      })
      .finally(() => {
        setAnswering(null)
        onAnswered?.()
        readAgain()
      })
  }

  const refusal = failure?.visit === visit ? failure.words : null
  const shown = waiting?.visit === visit ? waiting : null
  const now = shown?.atMs ?? 0
  // The sheet is told which requests the last read listed, and draws only the one it chose.
  const onListed = pin?.onListed
  const reported = useRef<unknown>(null)
  // A read that no longer lists a request is the evidence that frees it: it was taken, or ended.
  const [readBefore, setReadBefore] = useState(shown)
  if (shown !== readBefore) {
    setReadBefore(shown)
    if (shown !== null) {
      const listed = shown.requests.map((each) => each.resource.resource_id)
      if (![...unsure].every((id) => listed.includes(id))) {
        setUnsure(new Set([...unsure].filter((id) => listed.includes(id))))
      }
    }
  }
  useEffect(() => {
    if (onListed !== undefined && shown !== null) {
      const fresh = reported.current !== shown
      reported.current = shown
      onListed(
        shown.requests.map((each) => each.resource.resource_id),
        fresh
      )
    }
  }, [shown, onListed])
  const requests =
    pin === undefined
      ? (shown?.requests ?? null)
      : (shown?.requests.filter((each) => each.resource.resource_id === pin.id) ?? null)
  // The sheet names the asker of the request it draws: the instance the request came from.
  const onAsker = pin?.onAsker
  const asker = requests?.[0]?.instance?.plugin_id ?? null
  // In the commit that draws the request, so that the header names the asker as soon as the request
  // stands, and not a frame after it.
  useLayoutEffect(() => {
    onAsker?.(asker)
  }, [asker, onAsker])

  // On the phone a request that was read stays drawn, with its answers, while a later read fails: the
  // failure is said above it, in the body, and nothing under a finger goes away.
  const drawnNow = pin !== undefined && (requests?.length ?? 0) > 0
  if (refusal !== null && !drawnNow) {
    return (
      <Banner
        tone="warning"
        title="The requests waiting here could not be read"
        detail={refusal}
        action={<Button onClick={readAgain}>Try again</Button>}
      />
    )
  }
  // A sheet that holds one request says it for that request only: an answer a channel took and the
  // host cannot confirm.
  const held = (shown?.held ?? []).filter(
    (each) => pin === undefined || each.resource_id === pin.id
  )
  if (requests === null || (requests.length === 0 && held.length === 0)) return null

  return (
    <section
      className="approvals"
      aria-label={
        requests.length > 0 ? 'Waiting for your decision' : 'Answers Claude Code did not confirm'
      }
      data-testid="approvals"
    >
      {refusal !== null ? (
        <Banner
          tone="warning"
          title="The requests waiting here were last read some time ago"
          detail={`${refusal} The request below is what that read found.`}
          action={<Button onClick={readAgain}>Try again</Button>}
        />
      ) : null}
      {requests.map((request) => {
        const { resource, inspection, facts } = request
        const offer = composerOffers({
          known: true,
          instance: null,
          binding: facts.binding,
          capabilities: capabilityRecords(facts.capabilities.records),
          rights: rights === null ? null : new Set(rights)
        }).answer
        // Once the connection has said what it may do: before that, the card does not tell a device
        // that it may not type.
        const notice =
          openTerminal !== undefined && rights !== null
            ? approvalNoticeFor({
                instance: request.instance,
                capabilities: capabilityRecords(facts.capabilities.records),
                binding: facts.binding,
                // A card is a request that was read; one nothing read has no card.
                unread: false,
                connected: true,
                rights: new Set(rights)
              })
            : null
        if (inspection === null) {
          return (
            <article
              className="approval"
              key={resource.resource_id}
              data-resource={resource.resource_id}
              data-testid="approval"
            >
              <p className="eyebrow">Waiting for you</p>
              <h3>Request {requestLabel(resource)}</h3>
              <p className="small muted">
                Asked {describeElapsed(now - Number(resource.recorded_at))} ago
              </p>
              <p className="small warning-text" data-testid="approval-inspection-failed">
                What this request asks could not be read here. {request.failure}
              </p>
              {notice !== null && openTerminal !== undefined ? (
                <ApprovalOffer notice={notice} onOpenTerminal={openTerminal} />
              ) : null}
              <div className="row wrap">
                <Button onClick={readAgain}>Try again</Button>
              </div>
            </article>
          )
        }
        const decoding = inspection.decoding
        const source = sourceText(decoding.source_bytes)
        const busy =
          answering === resource.resource_id ||
          unsure.has(resource.resource_id) ||
          (pin?.locked.has(resource.resource_id) ?? false)
        const readBy = (
          <>
            Read by <TechnicalWord text={decoding.plugin_id} /> from{' '}
            <TechnicalWord text={decoding.publisher_id} />
          </>
        )
        const sent = (
          <>
            <pre className="code-block" data-testid="approval-source">
              {source.text}
            </pre>
            {source.more > 0 ? <p className="small faint">And {source.more} more characters.</p> : null}
            <p className="small faint">
              <TechnicalWord text={decoding.method} /> · request{' '}
              <TechnicalWord text={decoding.upstream_request_id} />. The summary above is what the
              decoder made of this; the host does not prove it read it correctly.
            </p>
          </>
        )
        // On the phone what the agent sent stands whole above the decisions, and what the person
        // needs no more to decide is behind Details.
        const pinnedSource = (
          <div className="approval-sent" data-testid="approval-sent">
            <p className="small muted">What the agent sent</p>
            <pre className="code-block" data-testid="approval-source">
              {source.text}
            </pre>
            {source.more > 0 ? (
              <p className="small warning-text" data-testid="approval-source-cut">
                This shows the first {SHOWN_SOURCE_CHARS} characters of what the agent sent. {source.more}{' '}
                more are not shown.
              </p>
            ) : null}
            <p className="small faint">
              The summary above is what the decoder made of this; the host does not prove it read it
              correctly.
            </p>
          </div>
        )
        // What the person is told of the authority, and the decisions. On the phone they stand in
        // the sheet's foot, always in view; the lines that come and go stay in the body.
        const headingId = `approval-title-${resource.resource_id}`
        const sentenceId = `approval-authority-${resource.resource_id}`
        // Which answer, if any, takes the strong look: only where the table names this package and
        // method, and the sheet shows all of what the agent sent, no lock holds the answers and the
        // request can be answered here. The order and the rows of the answers depend on neither the
        // lock nor on whether the request can be answered here, which changes on a read: a press, or a
        // read, moves nothing under a finger. So the shape is asked as if the request could be answered
        // and no lock held, and the look with both as they are.
        const asked = {
          digest: decoding.package_digest,
          method: decoding.method,
          decisions: decoding.projection.decisions.map((decision) => decision.option_id),
          // Everything that the person reads must stand as it is: what the agent sent, and the heading,
          // which is the decoder's own summary of it. Only the look's decision reads this.
          sourceWhole: source.whole && !NOT_SHOWN_AS_SENT.test(decoding.projection.summary)
        }
        const shape = pin?.emphasis?.({ ...asked, answerable: true, locked: false })
        const look = pin?.emphasis?.({ ...asked, answerable: offer.offered, locked: busy })
        const drawn = drawnAnswers(decoding.projection.decisions, shape, look, pin?.fit === 'scrolls')
        // The shape of the answers: which answers stand in the rows and which in the pair, each with its
        // label and the mark that the shape gives it. The look a lock or a read puts on an answer, and
        // whether it can be pressed, are not part of it.
        const shapeKey = (() => {
          const asShaped = drawnAnswers(decoding.projection.decisions, shape, shape, false)
          const each = ({ decision, mark }: Drawn) => [decision.option_id, decision.label, mark]
          return JSON.stringify([shape?.kind ?? 'alike', asShaped.rows.map(each), asShaped.pair.map(each)])
        })()
        const button = ({ decision, mark }: Drawn) => (
          <CommitButton
            key={decision.option_id}
            data-option={decision.option_id}
            data-emphasis={mark ?? undefined}
            aria-describedby={pin === undefined ? undefined : sentenceId}
            tone={mark === null ? 'default' : MARK_TONE[mark]}
            disabled={!offer.offered || busy}
            title={notice?.sentence ?? offer.reason ?? undefined}
            guard={pin?.guard}
            onCommit={() => {
              answer(request, decision)
            }}
          >
            {decision.label}
          </CommitButton>
        )
        // The pair stands where the sheet has made a place for it, under the answers that may scroll;
        // where it has made none, the pair follows the other answers.
        const pairTarget = pin === undefined || pin.foot === null ? null : (pin.pair ?? null)
        const pairPart =
          drawn.pair.length === 0 ? null : (
            <div
              className="approval-pair"
              role={pairTarget === null ? undefined : 'group'}
              aria-labelledby={pairTarget === null ? undefined : headingId}
            >
              {drawn.pair.map(button)}
            </div>
          )
        // The sentence about what an answer allows is the first part of the block that commits, above
        // every answer, and it describes each answer for a person who hears the sheet.
        const leadTarget = pin === undefined || pin.foot === null ? null : (pin.lead ?? null)
        const sentenceBy = leadTarget !== null ? 'lead' : 'rows'
        const sentence = (
          <p className="small faint" id={sentenceId} data-testid="approval-authority">
            What you allow, the agent does with its own permissions on this computer.
          </p>
        )
        const answerParts = (
          <>
            {pin === undefined ? null : <AnswersStood shape={shapeKey} onShown={pin.shown} />}
            {sentenceBy === 'rows' ? sentence : null}
            <div
              className="row wrap approval-decisions"
              data-look={shape === undefined ? undefined : shape.kind}
            >
              {drawn.rows.map(button)}
            </div>
            {pairTarget === null ? pairPart : null}
          </>
        )
        // Away from the request's article the answers are a group of their own, named by the
        // request's heading, so that a screen reader says which request they answer.
        const answers =
          pin === undefined ? (
            answerParts
          ) : (
            <div className="approval-answers" role="group" aria-labelledby={headingId}>
              {answerParts}
            </div>
          )
        return (
          <article
            className={pin === undefined ? 'approval' : 'approval approval-sheet'}
            key={resource.resource_id}
            data-resource={resource.resource_id}
            data-testid="approval"
          >
            {pin === undefined ? <p className="eyebrow">Waiting for you</p> : null}
            <h3 id={pin === undefined ? undefined : headingId}>{decoding.projection.summary}</h3>
            {/* On the phone nothing above the decisions changes its length as time passes: how long the
                request has waited is read under Details. */}
            <p className="small muted" data-testid={pin === undefined ? undefined : 'approval-read-by'}>
              {readBy}
              {pin === undefined ? <> · asked {describeElapsed(now - Number(resource.recorded_at))} ago</> : null}
            </p>
            {request.failure === null ? null : (
              <p className="small warning-text" data-testid="approval-reread-failed">
                This request could not be read again just now. What stands here was read before.{' '}
                {request.failure}
              </p>
            )}
            {pin === undefined ? (
              <details className="approval-source">
                <summary>What the agent sent</summary>
                {sent}
              </details>
            ) : (
              pinnedSource
            )}
            {pin === undefined || pin.foot === null ? answers : createPortal(answers, pin.foot)}
            {sentenceBy === 'lead' && leadTarget !== null ? createPortal(sentence, leadTarget) : null}
            {pairPart !== null && pairTarget !== null ? createPortal(pairPart, pairTarget) : null}
            {notice !== null && openTerminal !== undefined ? (
              <ApprovalOffer notice={notice} onOpenTerminal={openTerminal} />
            ) : offer.reason !== null ? (
              <p className="small warning-text" data-testid="approval-unavailable">
                {offer.reason}
              </p>
            ) : null}
            {pin === undefined ? null : (
              <details className="approval-source approval-details">
                <summary>Details</summary>
                <p className="small faint" data-testid="approval-asked">
                  Asked {describeElapsed(now - Number(resource.recorded_at))} ago
                </p>
                <p className="small faint">
                  <TechnicalWord text={decoding.method} /> · request{' '}
                  <TechnicalWord text={decoding.upstream_request_id} />
                </p>
              </details>
            )}
          </article>
        )
      })}
      {held.slice(0, SHOWN_UNCONFIRMED).map((resource) => (
        <p
          key={resource.resource_id}
          className="small muted"
          data-resource={resource.resource_id}
          data-testid="approval-unconfirmed"
        >
          Request {requestLabel(resource)}, asked {describeElapsed(now - Number(resource.recorded_at))}{' '}
          ago. {CHANNEL_ANSWER_LINE}
        </p>
      ))}
      {held.length > SHOWN_UNCONFIRMED ? (
        <p className="small muted" data-testid="approval-unconfirmed-more">
          {channelAnswersRest(held.length - SHOWN_UNCONFIRMED)}
        </p>
      ) : null}
    </section>
  )
}
