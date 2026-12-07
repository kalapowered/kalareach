/**
 * The short words of the first launch.
 *
 * A refusal gets one short sentence and the way to try again; the long sentence that says exactly
 * what happened stays behind "Details" (`pairing/words.ts`), so a person who needs it has it. A short
 * sentence never says less than the fact its long sentence carries, and never the opposite: where no
 * short sentence keeps the fact, the long sentence is the one that shows.
 */

import type { FailureKind, PairingFailure } from '../../host/port'
import {
  failureSentence,
  failureWords,
  waitInWords,
  type AttemptMode,
  type NextAction,
  type Reading
} from '../../pairing/words'

/** What a short sentence may depend on besides the kind. */
interface Context {
  readonly reading: Reading
  /** The code can no longer be used: the attempt failed after the host had locked it. */
  readonly spent: boolean
  /** This device's own wait before the managed relay service is asked again, said in words. */
  readonly wait: string
}

const NO_LONGER_USED = ' This code can no longer be used.'

/**
 * The short sentence for each kind of failure, or null where the long sentence is the one that
 * shows: it is already one sentence, or it carries a fact that no shorter one keeps.
 */
const SHORT: Record<FailureKind, string | ((context: Context) => string) | null> = {
  malformed: null,
  device_tries_used: 'This code has been tried five times on this phone. Ask your computer for a new one.',
  service_unreachable: "KalaReach could not connect. Check this phone's internet connection, then try again.",
  service_not_pairing: 'That address cannot pair a computer. Use Change service to enter another one.',
  no_host_answered:
    'No computer answered for this code. Check the code, and that your computer is online. A code lasts five minutes.',
  not_authenticated: 'That code did not work. Check it on your computer.',
  host_tries_used: null,
  expired: 'The code has expired. Ask your computer for a new one.',
  timed_out: 'Your computer did not finish in time. You can try again.',
  did_not_finish: 'Pairing did not finish.',
  declined: 'The owner declined this phone.',
  withdrawn: null,
  host_restarted: null,
  another_device_waiting: null,
  host_unreachable: ({ spent }) =>
    spent
      ? `Could not reach your computer.${NO_LONGER_USED} Ask it for a new one.`
      : 'Could not reach your computer. Check that it is on and online, then try again.',
  relay_capacity: ({ spent, wait }) =>
    spent
      ? `KalaReach is busy.${NO_LONGER_USED} Ask your computer for a new one in about ${wait}.`
      : `KalaReach is busy. Try again in about ${wait}.`,
  relay_fault: ({ spent, wait }) =>
    spent
      ? `Pairing is not working right now.${NO_LONGER_USED} Ask your computer for a new one in about ${wait}.`
      : `Pairing is not working right now. Try again in about ${wait}.`,
  release_skew: ({ spent }) =>
    spent
      ? `This version of KalaReach cannot pair right now.${NO_LONGER_USED} Update the app, then ask your computer for a new one.`
      : 'This version of KalaReach cannot pair right now. Update the app, or try again later.',
  host_mismatch: null,
  already_paired: null,
  not_an_invitation: null,
  newer_invitation: null,
  nothing_to_paste: null,
  camera_denied: 'The camera is off for KalaReach. Turn it on in Settings, or type the code.',
  no_code_found: 'No KalaReach code was found in that picture.',
  reader_failed: ({ reading }) =>
    reading === 'photo' ? 'That picture could not be opened.' : 'The camera could not be started.',
  store_failed: null,
  approval_unknown: null,
  pairing_removed:
    'The pairing was removed from this phone before it finished, so this phone is not paired. Pair again to use it.',
  newer_pairing_started:
    'Another pairing started on this phone first, so this one was not saved. Finish that one, or pair again.',
  paired_again:
    'This phone was paired again before this one finished, so this one was not saved. The newer pairing is in use.'
}

/** What the first launch shows of one failure. */
export interface ShownFailure {
  /** The sentence that shows: the short one, or the long one where no short one keeps the fact. */
  readonly sentence: string
  /** The long sentence for behind Details, or null where `sentence` is already the long one. */
  readonly long: string | null
  /** What the person can do next. */
  readonly action: NextAction
}

/**
 * The words of a failure of an attempt made in `mode`, through `service`, with the way to go on.
 * Only an update helps after a version the managed relay does not support, so it offers no new
 * try.
 */
export function shownFailure(
  failure: PairingFailure,
  service: string,
  mode: AttemptMode,
  reading: Reading
): ShownFailure {
  const { sentence: base, action } = failureWords(failure, service, mode, reading)
  const long = failureSentence(failure, service, mode, reading)
  // The tries line that the long sentence ends with, when the attempt was charged.
  const tries = long.startsWith(base) ? long.slice(base.length) : ''
  // A direct invitation has its own words for these two kinds, which stay as they are.
  const own = mode === 'direct' && (failure.kind === 'not_authenticated' || failure.kind === 'did_not_finish')
  const entry = own ? null : SHORT[failure.kind]
  const short =
    typeof entry === 'function'
      ? entry({
          reading,
          spent: mode === 'code' && failure.invitation_spent === true,
          wait: waitInWords(failure.retry_after_seconds ?? 0)
        })
      : entry
  return {
    sentence: short === null ? long : `${short}${tries}`,
    long: short === null ? null : long,
    action: failure.kind === 'release_skew' ? 'done' : action
  }
}

/** The line that says what a connection lost while the value shows means. */
export const LOST_CONNECTION = 'Connection lost. Reconnecting.'

/**
 * What the person is asked to do with the value: type it at the computer that asks for it, or
 * approve this phone only if another phone that is already paired shows the same one.
 */
export const COMPARE_VALUE =
  'Your computer is asking for the verification value now. If another phone is already paired, approve this phone there only if it shows the same value.'

/** The words of the notifications screen. */
export const NOTIFY_TITLE = 'Tell me when an agent needs me'
export const NOTIFY_BLOCKED = 'Notifications are off for KalaReach. Turn them on in Settings.'
export const NOTIFY_FAILED = 'Could not turn on notifications. Try again.'
