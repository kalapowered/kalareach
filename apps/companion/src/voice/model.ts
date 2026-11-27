/**
 * What a voice call is, as the screen needs to see it.
 *
 * Three things in section 15 are easy to build wrongly, and this model exists to make each of them
 * structural rather than a matter of which button a person presses.
 *
 * **An append acknowledgement is not execution** (¶10). The broker says the model received some
 * context; that is all it says. Host action receipts are the authority for what ran. So an
 * acknowledgement is carried as `admitted` and there is no code path that promotes it to done.
 *
 * **Stopping playback is not cancelling a task** (¶13). They are different operations with
 * different reach: one silences this device's speaker, the other sends a typed cancellation to a
 * host with a turn identifier. They are separate fields, separate calls and separate controls, and
 * the interface must not let a person confuse them.
 *
 * **Local mute and closure survive the broker** (¶10). Muting the microphone, muting the speaker
 * and hanging up act on the native call, never on the control socket. They are correct answers even
 * when nothing can reach the service.
 */

import { UNTIL_THEN } from '../pairing/words'
import type {
  VoiceAction,
  VoiceManagedTerms,
  VoicePrepareResult,
  VoiceRate,
  VoiceSessionDescriptor,
  VoiceStopResult
} from '@kalareach/protocol'

import { failureWords } from '../host/port'
import type {
  VoiceCallState,
  VoiceClosure,
  VoiceDelegationRow,
  VoiceEnded,
  VoiceFence,
  VoiceOwed,
  VoiceProblem
} from '../host/port'

/** What the screen says when the host's answer gave no status for its workers that could be read. */
export const FENCE_UNREADABLE_WORDS =
  "The host's answer did not give a status for its workers that this app could read, so this app cannot confirm that nothing the call sent can still run."

/** The sessions a host's answer names as not yet confirmed, and whether the list is cut. */
export interface ToConfirm {
  /** The sessions whose workers have not confirmed the fence, as the answer names them. */
  readonly sessions: readonly string[]
  /**
   * Whether the answer left workers out. The host keeps the workers that have not confirmed before
   * any that have, so a list that is cut may still be missing some that have not.
   */
  readonly more: boolean
}

/**
 * The sessions a host's answer to ending a call, or to replacing what voice may do, names as not
 * yet confirmed.
 *
 * The answer carries the barrier of the fence the withdrawal owed, and a worker whose barrier has
 * not held may still take up something the call sent. The grant is withdrawn either way, so this
 * is not a failure: it is what the person is told the host has still to confirm.
 */
export function toConfirm(barrier: VoiceStopResult['barrier'] | undefined): ToConfirm {
  const workers = barrier?.workers ?? []
  return {
    sessions: workers.filter((worker) => worker.state === 'pending').map((worker) => worker.session_id),
    more: Number(barrier?.workers_total ?? 0) > workers.length
  }
}

/**
 * The words that say which sessions the host has still to confirm, for the one call that ended or
 * for the calls an allowance replaced. A session is called by the name the screen gives it, and by
 * the start of its identifier where the screen has none.
 */
export function toConfirmWords(
  pending: ToConfirm,
  names: Readonly<Record<string, string>>,
  ended: 'call' | 'calls'
): string {
  const named = pending.sessions.map((session) => names[session] ?? `session ${session.slice(0, 8)}`)
  const where = named.join(', ') + (pending.more ? ', and possibly others' : '')
  return `The host has not yet confirmed that nothing the ${ended} sent can still run in ${where}.`
}

/**
 * The sessions a fence status names as not yet confirmed. A status this build could not read names
 * none, which is not the same as none being owed: the caller says so ([`FENCE_UNREADABLE_WORDS`]).
 */
export function toConfirmOfFence(fence: VoiceFence): ToConfirm {
  return fence.kind === 'barrier' ? toConfirm(fence.barrier) : { sessions: [], more: false }
}

/**
 * What the screen says of the fence a call's end owed, or null when there is nothing to say: the
 * host owed none, or every worker holds. A fence status this build does not know is read as one it
 * could not read, never as one the host did not owe.
 */
export function fenceWords(fence: VoiceFence, names: Readonly<Record<string, string>>): string | null {
  switch (fence.kind) {
    case 'not_owed':
      return null
    case 'barrier': {
      const pending = toConfirm(fence.barrier)
      return pending.sessions.length > 0 ? toConfirmWords(pending, names, 'call') : null
    }
    default:
      return FENCE_UNREADABLE_WORDS
  }
}

/** What the microphone is doing, as the native layer reports it. */
export type CaptureState =
  | 'capturing'
  | 'muted_by_person'
  | 'interrupted'
  | 'route_changing'
  | 'suspended_by_system'
  | 'unavailable'
  | 'idle'

/** What a person is told about the microphone, in their own terms. */
export const CAPTURE_DISPLAY: Readonly<Record<CaptureState, string>> = {
  capturing: 'Microphone on',
  muted_by_person: 'Microphone muted',
  interrupted: 'Microphone taken by another call',
  route_changing: 'Switching audio device',
  suspended_by_system: 'Microphone paused by the system',
  unavailable: 'No microphone available',
  idle: 'Not in a call'
}

/**
 * Whether speech could have reached the call in this state.
 *
 * The person's own mute counts as not heard, deliberately: a muted microphone heard nothing,
 * whoever muted it.
 */
export function speechCouldHaveBeenHeard(state: CaptureState): boolean {
  return state === 'capturing'
}

/** One class of content a call would carry, as the scope screen lists it. */
export interface ContextItem {
  /** What class of content it is, in the host's own vocabulary. */
  readonly kind: string
  /** One line a person can read. */
  readonly summary: string
}

/** What the host will not send, and why. Shown beside what it will. */
export interface WithheldItem {
  readonly kind: string
  /** One line a person can read. */
  readonly summary: string
  readonly reason: string
}

/**
 * Everything shown before a call starts.
 *
 * KR-REQ-15.19 asks for the provider and the selected context scope before voice starts, and
 * KR-REQ-15.09 asks for the managed content access to be disclosed in the provider choice. Both are
 * fields here rather than prose in a component, so a test can assert they were shown rather than
 * assert that a paragraph exists.
 *
 * Every field is something a host answered. The scope is the host's own, and the model, the
 * disclosure, the rate and the limits are the managed service's, carried through the host in the
 * service's own words. The screen decides none of them, and a copy of any of them written here
 * would be a second version of a fact that has an authoritative one.
 */
export interface ProviderChoice {
  /** The service that brokers the call, by origin. */
  readonly brokerOrigin: string
  /**
   * The preparation this choice describes, as the host answered it. A start names it, and the host
   * refuses a start whose preparation no longer describes the call it would make.
   */
  readonly prepared: string
  /**
   * What the managed service publishes about a call started now, or null when the host could not
   * show it. A managed call is never offered without it: a start names the rate it shows.
   */
  readonly managed: VoiceManagedTerms | null
  /**
   * What a call on the host owner's own account would be, in the host's words, when the host's
   * provider is that account. Null for the managed service.
   */
  readonly ownKey: { readonly model: string; readonly disclosure: readonly string[]; readonly held: boolean } | null
  /** Why no call can start from here, in the host's words, when neither `managed` nor `ownKey` is set. */
  readonly unavailable: string | null
  /**
   * The rate the person was shown before the one `managed` now carries, when a start was refused
   * because the rate changed. Shown beside the new one, so the change is visible before they
   * accept it.
   */
  readonly previousRate: VoiceRate | null
  /** What a call would carry, class by class. */
  readonly context: readonly ContextItem[]
  /** What it would leave out, and why. */
  readonly withheld: readonly WithheldItem[]
  /** The host's own cap on selected context, in tokens. The host is what enforces it. */
  readonly tokenCap: number
  /** How many recent messages the default context carries. */
  readonly messageCount: number
  /** The sessions this call would be able to reach, as the host answered them. */
  readonly sessions: readonly string[]
  /** How the host names each of those sessions, where it said; an unnamed one shows its identifier. */
  readonly sessionNames: Readonly<Record<string, string>>
  /** What the voice grant would permit, in the host's own sentences. */
  readonly permits: readonly string[]
  /** The actions the grant permits now, by name. */
  readonly actions: readonly VoiceAction[]
  /** Whether any of those actions asks for a confirmation on this device's unlocked screen. */
  readonly needsUnlockedScreen: boolean
}

/** How a content class reads to a person. */
function classSummary(kind: string): string {
  switch (kind) {
    case 'environment_variables':
      return 'environment variables'
    case 'terminal_scrollback':
      return 'raw terminal scrollback'
    default:
      return kind.replace(/_/g, ' ')
  }
}

/**
 * The choice screen's view of what a host answered.
 *
 * The one place a preparation becomes something a person reads, so the screen has no second route
 * to a provider name, a disclosure or a scope.
 */
export function choiceFromPreparation(preparation: VoicePrepareResult): ProviderChoice {
  const provider = preparation.provider
  return {
    brokerOrigin: 'managed' in provider ? provider.managed.broker_origin : '',
    prepared: preparation.prepared,
    managed: 'managed' in provider ? provider.managed.terms : null,
    ownKey: 'own_key' in provider ? provider.own_key : null,
    unavailable: 'unavailable' in provider ? provider.unavailable.message : null,
    previousRate: null,
    context: [
      {
        kind: 'the session',
        summary: `its description, working directory, active application, decisions waiting on you and the last ${preparation.message_count} messages`
      },
      ...preparation.selected.map((kind) => ({ kind, summary: classSummary(kind) }))
    ],
    withheld: preparation.excluded
      .filter((kind) => !preparation.selected.includes(kind))
      .map((kind) => ({ kind, summary: classSummary(kind), reason: 'not selected' })),
    tokenCap: preparation.token_cap,
    messageCount: preparation.message_count,
    sessions: preparation.session_ids,
    sessionNames: {},
    permits: preparation.statement.statements,
    actions: preparation.statement.actions ?? [],
    needsUnlockedScreen: preparation.statement.unlocked_screen_actions.length > 0
  }
}

/**
 * The same choice under the rate a refused start was answered with.
 *
 * Only the rate moves. Everything else the person read is still what the host answered, and the
 * rate they read before is kept beside the new one so the change is visible before they accept it.
 */
export function choiceWithRate(choice: ProviderChoice, rate: VoiceRate): ProviderChoice {
  if (!choice.managed) return choice
  return {
    ...choice,
    managed: { ...choice.managed, rate },
    previousRate: choice.managed.rate
  }
}

/**
 * How long a call is asked to be authorised for, in seconds.
 *
 * Half an hour, or the longest call the service authorises when that is shorter: a request past
 * the published maximum is refused. Null when even the shortest call the service sells is longer
 * than it allows, which is a service no call can be asked of.
 */
export function requestedSeconds(terms: VoiceManagedTerms): number | null {
  const seconds = Math.min(CALL_SECONDS, terms.maximum_session_seconds)
  return seconds >= terms.minimum_request_seconds ? seconds : null
}

/** The call length the screen asks for when the service allows it: half an hour. */
const CALL_SECONDS = 1800

/**
 * How long a call on the host owner's own key is asked for: half an hour, which is as long as the
 * host lets such a call run. There is no service to publish a maximum and no rate to hold a budget
 * against, so the length is the screen's own.
 */
export const OWN_KEY_CALL_SECONDS = CALL_SECONDS

/**
 * Whether a call can start from this choice: the managed service publishes terms that allow a call
 * length this screen can ask for, or the host holds the owner's own key. A call is never offered
 * on a provider that has not been shown.
 */
export function startable(choice: ProviderChoice): boolean {
  if (choice.managed) return choice.managed.enabled && requestedSeconds(choice.managed) !== null
  // A host that sent no disclosure has said nothing the person could read before the call.
  return choice.ownKey?.held === true && choice.ownKey.disclosure.length > 0
}

/** A rate as a person reads it, in their own locale's spelling of the service's currency. */
export interface RateWords {
  /** The price of one second, for example "US$0.02". */
  readonly perSecond: string
  /** The price of one minute, or null when the amount is not one this screen can multiply. */
  readonly perMinute: string | null
  /** The most a call of `seconds` can be charged, or null for the same reason. */
  readonly ceiling: (seconds: number) => string | null
}

/**
 * The words for one rate.
 *
 * The service quotes whole minor units a second in an ISO 4217 currency, so the amount is shifted
 * by that currency's own number of decimal places and written the way the person's locale writes
 * money. A currency the platform does not know is written as minor units with its code, rather
 * than guessed at.
 */
export function rateWords(rate: VoiceRate, locale?: string): RateWords {
  const currency = rate.currency.toUpperCase()
  // The host carries the amount as a decimal string of whole minor units. Anything else is not an
  // amount this screen can do arithmetic on, so it is shown as the host wrote it.
  if (!/^[0-9]+$/.test(rate.minor_units_per_second)) {
    return {
      perSecond: `${rate.minor_units_per_second} minor units of ${currency}`,
      perMinute: null,
      ceiling: () => null
    }
  }
  const minor = BigInt(rate.minor_units_per_second)
  let format: Intl.NumberFormat | null = null
  try {
    format = new Intl.NumberFormat(locale, { style: 'currency', currency })
  } catch {
    format = null
  }
  const written = (units: bigint): string => {
    if (!format) return `${units.toString()} minor units of ${currency}`
    const digits = format.resolvedOptions().maximumFractionDigits ?? 2
    return format.format(Number(units) / 10 ** digits)
  }
  return {
    perSecond: written(minor),
    perMinute: written(minor * 60n),
    ceiling: (seconds: number) => written(minor * BigInt(Math.max(seconds, rate.minimum_seconds)))
  }
}

/** A whole number of seconds as a person reads a call length. */
export function callLength(seconds: number): string {
  if (seconds % 60 === 0) {
    const minutes = seconds / 60
    return minutes === 1 ? '1 minute' : `${minutes} minutes`
  }
  return seconds === 1 ? '1 second' : `${seconds} seconds`
}

/**
 * Everything that can become of one context request, and the type is this list.
 *
 * The type is read off the list rather than written beside it, so anything that has to handle each
 * outcome can walk this list and cannot miss one added later.
 */
export const CONTEXT_OUTCOMES = [
  /** The host answered with what it selected for the call. Nothing has been sent anywhere. */
  'selected',
  /** Sent, and the service has not answered yet. */
  'sent',
  /** The service accepted it and passed it on. */
  'accepted',
  /**
   * The provider acknowledged it.
   *
   * Admission, and nothing more. It is not evidence that a host action ran or that audio played.
   */
  'admitted',
  /** Refused, by whichever of the two answered. */
  'refused'
] as const

/** What happened to one context request this client made. */
export type ContextOutcome = (typeof CONTEXT_OUTCOMES)[number]

/** One context request this client sent, and where it got to. */
export interface ContextRequest {
  readonly id: string
  readonly command: string
  readonly outcome: ContextOutcome
  /** The refusal's reason, when it was refused. */
  readonly reason?: string
}

/**
 * What this version says of what a person asks for by voice: it acts on none of it.
 *
 * Shown before a call, beside the actions a grant permits, and against every request the voice
 * announces, so a person never reads a permitted action as one this version carries out.
 */
export const NOT_ACTED_ON_WORDS = 'Not done: this version does not act on spoken requests.'

/** One delegation the provider announced during the call, and what this version did with it. */
export interface Delegation {
  /** The provider's opaque identifier. Correlation data, never authority. */
  readonly delegationId: string
  /** Where in the call it happened, in milliseconds from the start, or null when it is not known. */
  readonly offsetMs: number | null
  /** What became of it: `not_done` while this version acts on no spoken request. */
  readonly state: string
  /** Why, when the state names a cause. */
  readonly cause: string | null
  /** Whether the model was told what became of it. */
  readonly told: boolean
}

/** The rows the call's owner keeps of the delegations announced, as the screen shows them. */
export function delegationsFrom(rows: readonly VoiceDelegationRow[]): readonly Delegation[] {
  return rows.map((row) => ({
    delegationId: row.delegation_id,
    offsetMs: row.offset_ms,
    state: row.state,
    cause: row.cause ?? null,
    told: row.told
  }))
}

/** A call that is running, as the screen sees it. */
export interface RunningCall {
  readonly voiceSessionId: string
  readonly callId: string
  /** The terminal sessions this call may reach, as the host bound them. */
  readonly sessions: readonly string[]
  readonly model: string
  readonly closesAtMs: number
  readonly capture: CaptureState
  /** Whether the model's voice is coming out of this device. */
  readonly playing: boolean
  /**
   * Whether the call's own control channel to the voice service is answering, as the call reports
   * it. A call with no control channel reports nothing about the service, which is not a failure.
   */
  readonly brokerReachable: boolean
  /**
   * Whether this device's connection to the host is carrying requests.
   *
   * A different connection from the control socket, and the difference matters: cancelling a turn
   * is a typed request to a host, so it survives a voice service that has stopped answering and
   * fails when the host is the thing that is gone.
   */
  readonly hostReachable: boolean
  /**
   * Whether the host this call belongs to is being reached, as the call itself reports it: a
   * different fact from `hostReachable`, which is this application's connection to the host the
   * person is browsing.
   */
  readonly callHost: 'reachable' | 'lost'
  readonly delegations: readonly Delegation[]
  readonly requests: readonly ContextRequest[]
  /**
   * What an append acknowledgement does not establish, in the host's own words.
   *
   * Shown with every admitted request, because a person reading "acknowledged" next to a
   * delegation would otherwise reasonably conclude the work was done. Empty until the host's
   * terms have been read, which a call adopted by a screen that was loaded again waits for.
   */
  readonly admissionMeans: string
  /**
   * What the call has met, in words, in the order it met it: the opening context the host or the
   * voice service did not give in full, the host answering and refusing to vouch for the call. The
   * device keeps each one, and the screen shows each while the call runs.
   */
  readonly problems: readonly string[]
  /**
   * How the host's sender is getting on with the call's opening context, in the device's words, or
   * null before the call has asked for it.
   */
  readonly context?: string | null
}

/**
 * What a person is told of the problems a call met, one line for each. A problem whose cause has
 * passed says so, and stays: the call met it.
 */
export function problemWords(problems: readonly VoiceProblem[]): readonly string[] {
  return problems.map((each) => (each.over ? `${each.words} This has passed.` : each.words))
}

/**
 * The call the screen holds, built from what the host answered and what this device reports.
 *
 * The two halves are deliberately different sources. The session, the model and the closing time
 * are the host's; the microphone and the speaker are this device's, read from the call it is
 * holding. Nothing here is a guess about either.
 */
export function runningCallFrom(
  session: VoiceSessionDescriptor,
  state: VoiceCallState,
  admissionMeans: string
): RunningCall {
  return {
    voiceSessionId: session.voice_session_id,
    callId: session.call_id,
    sessions: session.session_ids,
    model: session.model,
    closesAtMs: Number(session.closes_at_ms),
    capture: asCaptureState(state.capture),
    playing: state.playing,
    brokerReachable: state.control !== 'unreachable',
    hostReachable: true,
    callHost: state.host === 'lost' ? 'lost' : 'reachable',
    delegations: delegationsFrom(state.delegations),
    requests: [],
    admissionMeans,
    problems: problemWords(state.problems),
    context: state.context?.words ?? null
  }
}

/**
 * The same call, as the device reports it now: the microphone, the speaker, the voice service,
 * the host the call belongs to and the delegations the voice has announced.
 */
export function callAsReported(call: RunningCall, state: VoiceCallState): RunningCall {
  return {
    ...call,
    capture: asCaptureState(state.capture),
    playing: state.playing,
    brokerReachable: state.control !== 'unreachable',
    callHost: state.host === 'lost' ? 'lost' : 'reachable',
    delegations: delegationsFrom(state.delegations),
    problems: problemWords(state.problems),
    context: state.context?.words ?? null
  }
}

/** What the screen says of what a call's end left undone, one line for each thing. */
export function endedWords(
  ended: VoiceEnded,
  names: Readonly<Record<string, string>> = {}
): string {
  const parts = [ended.words]
  if (!ended.closed_locally) {
    parts.push("This device could not confirm that the call's microphone stopped.")
  }
  switch (ended.host.kind) {
    case 'revoked': {
      const unconfirmed = fenceWords(ended.host.fence, names)
      parts.push(
        unconfirmed === null
          ? "The host withdrew the call's grant."
          : `The host withdrew the call's grant. ${unconfirmed}`
      )
      break
    }
    case 'not_held':
      // The host holds no call of this device by that name. That is all it knows: it says nothing
      // of a grant, or of the workers' fence, which the host keeps to itself.
      parts.push('The host holds no such call for this device.')
      break
    case 'refused':
      parts.push(
        `The host did not confirm that it withdrew the call's grant: it refused the stop. ${ended.host.words}`
      )
      break
    case 'not_told':
      // Not told, or told and silent: either way the host has not said it withdrew the grant. That
      // is what happened. Whether the grant may still be open now is said by what is owed, which
      // lasts as long as the grant can.
      parts.push(`The host did not confirm that it withdrew the call's grant: ${ended.host.words}`)
      break
    case 'not_needed':
      break
    default: {
      // A kind this build does not know adds nothing, and a kind it should know is a type error.
      const unknown: never = ended.host
      void unknown
      break
    }
  }
  return parts.join(' ')
}

/**
 * What the screen says of the voice service's part in a call's end, once it is known, or null when
 * there is nothing to add: the service confirmed the closure, there was no call to close, or the
 * service did not confirm it, which is something owed and said with what is owed.
 *
 * It is said apart from the rest of the end, because it arrives last: the service is asked after
 * the host, and the screen does not wait for it.
 */
export function serviceWords(ended: VoiceEnded): string | null {
  switch (ended.broker) {
    case 'unknown':
      return 'If the host made a call, the voice service holds it and closes it at its own deadline: this device cannot name it to close it.'
    default:
      return null
  }
}

/**
 * What the screen says of the end of a call it asked to end, or null when there is nothing to add:
 * the call's media stopped here and the host's answer showed nothing its workers still owe.
 */
export function closureWords(
  closure: VoiceClosure,
  names: Readonly<Record<string, string>> = {}
): string | null {
  // The microphone is the first thing to say, and a call is not said to be closed when this device
  // could not confirm that its media stopped.
  const here = closure.closed_locally
    ? "This device's call is closed"
    : "This device could not confirm that the call's microphone stopped"
  if (closure.host_failure) {
    return `${here}. The host did not confirm that it withdrew the grant: ${failureWords(closure.host_failure)}`
  }
  if (closure.not_held) {
    // The host's own sentence first: when this device held no call, the microphone caveat is the
    // lesser news.
    const host =
      'The host holds no call of this device by that name, so a stop from this device can end nothing more there.'
    return closure.closed_locally ? `${here}. ${host}` : `${host} ${here}.`
  }
  const unconfirmed = closure.fence === null ? null : fenceWords(closure.fence, names)
  if (!closure.closed_locally) {
    // A fence is in the answer only when the host revoked the grant, so that is said apart from
    // the microphone, which could not be confirmed.
    if (closure.fence === null) return `${here}.`
    return unconfirmed === null
      ? `${here}. The host withdrew the call's grant.`
      : `${here}. The host withdrew the call's grant. ${unconfirmed}`
  }
  return unconfirmed === null ? null : `${here} and its grant withdrawn. ${unconfirmed}`
}

/**
 * The words for something this device could not finish, which the host may still hold open. It
 * stands until the moment the host's grant is certain to have ended by itself, with room for a
 * clock that is not this device's own.
 */
export function owedWords(owed: VoiceOwed): string {
  const until = new Date(owed.until_ms).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })
  // The voice service has not said it closed the call. The notice lasts until the call's own limit
  // has passed, which is not a time by which the service has closed it.
  if (owed.kind === 'service_close') {
    return `${owed.words} This notice stays until ${until}, after the call's own limit.`
  }
  // A call on the host's own key that the host closes by its own rule: the words state that rule,
  // and the host is not being asked for anything.
  if (owed.kind === 'host_close') return owed.words
  if (owed.kind !== 'revocation') return `${owed.words} It was asked of ${owed.host_name}.`
  return `${owed.host_name} may still hold a grant for this call open. It ends by itself by ${until}. ${owed.words}`
}

/** A line of what the last call left, with the start it is about when the person can act on it. */
export interface AftermathLine {
  readonly words: string
  /** The action of a start this device could not confirm: "Start again" and "Dismiss" name it. */
  readonly startAction: string | null
}

/** The action of the start that an owed entry is a notice of, or null when it is not one. */
export function startNoticeOf(owed: VoiceOwed): string | null {
  return (owed.kind === 'start_unknown' || owed.kind === 'start_unconfirmed') &&
    owed.action_id !== null
    ? owed.action_id
    : null
}

/**
 * The `until_ms` the device writes for an entry that no clock ends (the largest 64-bit count).
 * This number type holds it only approximately, so the lapse is told by being beyond any time.
 */
const NO_LAPSE_FROM_MS = Number.MAX_SAFE_INTEGER

/**
 * The moment the screen reads the device's state again because an entry lapses by itself, or null
 * when none does: an entry that no clock ends is not waited for, and an old entry that has a
 * finite end is, whatever its kind. A call left to the host does not lapse: it stands until the
 * host says it is closed.
 */
export function nextLapseOf(owed: readonly VoiceOwed[]): number | null {
  const ends = owed
    .filter((each) => each.kind !== 'host_close')
    .map((each) => each.until_ms)
    .filter((until) => until <= NO_LAPSE_FROM_MS)
  return ends.length === 0 ? null : Math.min(...ends)
}

/** Every capture state the surface can draw, by its wire name. */
const CAPTURE_STATES: readonly CaptureState[] = [
  'capturing',
  'muted_by_person',
  'interrupted',
  'route_changing',
  'suspended_by_system',
  'unavailable',
  'idle'
]

/**
 * Reads the native layer's word for what the microphone is doing.
 *
 * A word this build does not draw becomes `unavailable` rather than `capturing`: an unknown state
 * is not one in which speech is known to have been heard, and the refusal of an unheard claim is
 * built on exactly that distinction.
 */
export function asCaptureState(reported: string): CaptureState {
  return CAPTURE_STATES.find((known) => known === reported) ?? 'unavailable'
}

/**
 * The two things a person can stop, kept apart.
 *
 * Section 15 ¶13: speech interruption stops playback, not a coding task; agent cancellation uses
 * its typed request and current turn identifier. They are named here as a closed pair so that no
 * caller can reach one while meaning the other, and so a test can assert the reach of each.
 */
export type StopKind =
  /** Silences this device's speaker. Reaches no host and cancels nothing. */
  | 'playback'
  /** Sends a typed cancellation for one turn to the host. Does not silence anything. */
  | 'task'

/** What a stop of each kind actually does, in one line a person reads before confirming. */
export const STOP_MEANS: Readonly<Record<StopKind, string>> = {
  playback: 'Stops the voice speaking. The task keeps running.',
  task: 'Cancels the current turn on the host. The voice keeps talking until you stop it.'
}

/** Which host session and turn a task cancellation names. */
export interface TaskCancellation {
  readonly kind: 'task'
  readonly sessionId: string
  /** The turn the host is on now. A stale one is refused by the host. */
  readonly turnId: string
}

/** Silencing the speaker. It carries no session and no turn, because it reaches no host. */
export interface PlaybackStop {
  readonly kind: 'playback'
}

/** Either stop, as the one function that performs them takes it. */
export type StopRequest = PlaybackStop | TaskCancellation

/**
 * Whether a stop request needs the host.
 *
 * The whole separation in one predicate: playback never does, cancellation always does. It is what
 * lets the interface keep the playback control alive while the broker is unreachable and correctly
 * disable the cancellation control, rather than the other way round.
 */
export function needsHost(request: StopRequest): boolean {
  return request.kind === 'task'
}

/**
 * The controls that keep working when the broker does not.
 *
 * KR-REQ-15.17: local microphone and speaker mute and transport closure remain available if the
 * broker fails. Enumerated rather than described, so the test that proves it names the same set the
 * screen enables.
 */
export const LOCAL_ONLY_CONTROLS = ['mute_microphone', 'mute_playback', 'hang_up'] as const

/** One control the call screen offers. */
export type VoiceControl = (typeof LOCAL_ONLY_CONTROLS)[number] | 'cancel_task' | 'host_selection'

/**
 * Whether a control can be used right now.
 *
 * The three local ones are available whenever a call is running, whatever else is reachable. The
 * other two are requests to the host, a cancellation and a read of what the host selected, so
 * they depend on the host connection and on nothing the voice service does. A voice service that
 * stopped answering takes neither of them away, which is what section 15 paragraph 10 asks for.
 */
export function controlAvailable(control: VoiceControl, call: RunningCall): boolean {
  if ((LOCAL_ONLY_CONTROLS as readonly string[]).includes(control)) return true
  return call.hostReachable
}

/**
 * What the start page says when the managed service refused to start a call: the service's own
 * words, then "Until then:" and each path that still works, as the other pages say them (the
 * devices page's mailbox line and the sync panel's failure). The words and each path were made
 * into shown text where the client read them, so this adds nothing and removes nothing.
 */
export function unavailableWords(refusal: {
  readonly message: string
  readonly alternatives: readonly string[]
}): string {
  return refusal.alternatives.length === 0
    ? refusal.message
    : [refusal.message, UNTIL_THEN, ...refusal.alternatives].join(' ')
}
