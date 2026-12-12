/**
 * What a person reads about pairing, in one place so it can be localised.
 *
 * Native code decides which outcome an attempt ended with; this file holds the words for each, and
 * the one thing the person can do next. An authentication failure stays ambiguous on purpose: the
 * code, the service or the host may be wrong, and saying which would be a guess.
 */

import type { PairingFailure, PairingSources, WaitlessKind } from '../host/port'

/** What the words of a failure are made from: its kind, and for the two relay kinds the wait. */
export type FailureSubject =
  | { readonly kind: WaitlessKind; readonly invitation_spent?: true }
  | {
      readonly kind: 'relay_capacity' | 'relay_fault'
      readonly retry_after_seconds: number
      readonly invitation_spent?: true
    }

/** What the person can do next, after an attempt ends. */
export type NextAction =
  | 'fix_code'
  | 'new_code'
  | 'try_again'
  | 'change_service'
  | 'start_again'
  | 'new_invitation'
  | 'open_settings'
  | 'done'

/** How an attempt was made. */
export type AttemptMode = 'code' | 'direct'

/** Where a person brings an invitation in from on this device, best first. */
export type Reading = 'camera' | 'photo' | 'pasteboard'

/** Where this device brings an invitation in from: the scanner when it has one, else the picker. */
export function readingFrom(sources: PairingSources | undefined): Reading {
  if (sources?.camera === true) return 'camera'
  return sources?.photo === true ? 'photo' : 'pasteboard'
}

/** What a person does to bring the same invitation in again, as a clause that starts a sentence. */
function bringItInAgain(reading: Reading): string {
  switch (reading) {
    case 'camera':
      return 'Scan the code again'
    case 'photo':
      return 'Choose the picture again'
    case 'pasteboard':
      return 'Copy the code from your computer again'
  }
}
/**
 * The words and the next action for one failure of an attempt made in `mode`. `service` is the
 * host name of the service a code attempt went through.
 */
export function failureWords(
  failure: FailureSubject,
  service: string,
  mode: AttemptMode = 'code',
  reading: Reading = 'pasteboard'
): { readonly sentence: string; readonly action: NextAction } {
  // An invitation that a failed attempt has spent is said to be one only for a code, and only when
  // native code marked the failure: without the mark the words and the action stay as they were.
  const spent = mode === 'code' && failure.invitation_spent === true
  const words = codeWords(failure, service, reading, spent)
  if (mode === 'code') return words
  // A direct invitation reaches no service and holds no code, and native code lets it go once the
  // attempt ends: it is tried again only by bringing it in again.
  switch (failure.kind) {
    case 'not_authenticated':
      return {
        sentence: 'The code did not work. Ask your computer for a new one.',
        action: 'new_invitation'
      }
    case 'did_not_finish':
      return {
        sentence: `Pairing did not finish. ${bringItInAgain(reading)}, or ask your computer for a new one.`,
        action: 'new_invitation'
      }
    default:
      return words.action === 'done' ? words : { sentence: words.sentence, action: 'new_invitation' }
  }
}

/** The words and the next action for one failure of a code attempt through `service`. */
function codeWords(
  failure: FailureSubject,
  service: string,
  reading: Reading,
  spent: boolean
): { readonly sentence: string; readonly action: NextAction } {
  switch (failure.kind) {
    case 'malformed':
      return {
        sentence: 'A code has ten characters, and never contains 0, O, I or l.',
        action: 'fix_code'
      }
    case 'device_tries_used':
      return {
        sentence:
          'This code has been tried five times on this phone. Ask your computer for a new one.',
        action: 'new_code'
      }
    case 'service_unreachable':
      return {
        sentence: `${service} could not be reached. Check this phone's internet connection and try again.`,
        action: 'try_again'
      }
    case 'service_not_pairing':
      return {
        sentence: `${service} cannot pair a computer. Use Change service to enter another one.`,
        action: 'change_service'
      }
    case 'no_host_answered':
      return {
        sentence:
          'No computer answered for this code. Check the code, and that your computer is online. A code lasts five minutes.',
        action: 'try_again'
      }
    case 'not_authenticated':
      return {
        sentence: 'That code did not work. Check it on your computer. Try again.',
        action: 'fix_code'
      }
    case 'host_tries_used':
      return {
        sentence:
          'Too many wrong codes were tried, so your computer ended this code. Ask it for a new one.',
        action: 'new_code'
      }
    case 'expired':
      return {
        sentence: 'The code has expired. Ask your computer for a new one.',
        action: 'start_again'
      }
    case 'timed_out':
      // The exchange may have reached the host or not, so the words allow for both.
      return {
        sentence: 'Your computer did not finish in time. Try again, or ask it for a new code.',
        action: 'try_again'
      }
    case 'declined':
      return { sentence: 'The owner declined this phone on the computer.', action: 'done' }
    case 'withdrawn':
      return { sentence: 'The code was withdrawn on your computer.', action: 'done' }
    case 'host_restarted':
      return {
        sentence: 'Your computer restarted before pairing finished. Ask it for a new code.',
        action: 'start_again'
      }
    case 'another_device_waiting':
      return {
        sentence: 'Another device is already waiting for approval on this code.',
        action: 'done'
      }
    case 'host_unreachable':
      return spent
        ? {
            sentence:
              'Could not reach your computer, and this code can no longer be used. Check that this phone is on its network, or that the computer is online, then ask it for a new code.',
            action: 'start_again'
          }
        : {
            sentence:
              'Could not reach your computer. Check that this phone is on its network, or that the computer is online.',
            action: 'try_again'
          }
    case 'relay_capacity':
      // The managed relay is the product's own, so the failure is not the host's, and it is said
      // to be neither. The way round it that fits both ways of pairing is the host's own network.
      return spent
        ? {
            sentence: `Pairing is busy right now. This code can no longer be used. Ask your computer for a new one in about ${waitInWords(failure.retry_after_seconds)}, or put this phone on your computer's network and ask for one now.`,
            action: 'start_again'
          }
        : {
            sentence: `Pairing is busy right now. Try again in about ${waitInWords(failure.retry_after_seconds)}, or put this phone on your computer's network.`,
            action: 'try_again'
          }
    case 'relay_fault':
      return spent
        ? {
            sentence: `Pairing is not working right now. This code can no longer be used. Ask your computer for a new one in about ${waitInWords(failure.retry_after_seconds)}, or put this phone on your computer's network and ask for one now.`,
            action: 'start_again'
          }
        : {
            sentence: `Pairing is not working right now. Try again in about ${waitInWords(failure.retry_after_seconds)}, or put this phone on your computer's network.`,
            action: 'try_again'
          }
    case 'release_skew':
      // The step is to update this application, which is no wait, so the sentence names no time.
      // The paths that work meanwhile are listed beneath it.
      return spent
        ? {
            sentence:
              'This version of KalaReach cannot pair right now. This code can no longer be used. Update KalaReach on this phone, then ask your computer for a new code.',
            action: 'start_again'
          }
        : {
            sentence:
              'This version of KalaReach cannot pair right now. Update KalaReach on this phone, or try again later.',
            action: 'try_again'
          }
    case 'host_mismatch':
      return {
        sentence: 'This code did not match your computer, so pairing stopped. Ask it for a new code.',
        action: 'done'
      }
    case 'already_paired':
      return { sentence: 'This phone is already paired with this computer.', action: 'done' }
    case 'not_an_invitation':
      return { sentence: 'That is not a KalaReach code.', action: 'new_invitation' }
    case 'newer_invitation':
      return {
        sentence: 'This code needs a newer version of KalaReach. Update it on this phone.',
        action: 'done'
      }
    case 'nothing_to_paste':
      return {
        sentence: 'The clipboard has no code. Copy the code from your computer, then paste again.',
        action: 'new_invitation'
      }
    case 'camera_denied':
      return {
        sentence: 'KalaReach cannot use the camera. Turn it on in Settings, or type the code.',
        action: 'open_settings'
      }
    case 'no_code_found':
      return {
        sentence: `No KalaReach code was found in that picture. ${
          reading === 'photo' ? 'Choose another picture' : 'Choose another picture, or scan the code'
        }.`,
        action: 'new_invitation'
      }
    case 'reader_failed':
      return {
        sentence:
          reading === 'photo'
            ? 'That picture could not be opened. Choose another picture, or scan the code.'
            : 'The camera could not be started. Close anything else that is using it and try again, or type the code.',
        action: 'new_invitation'
      }
    case 'store_failed':
      return {
        sentence:
          'KalaReach could not save the pairing on this phone, so it stopped. Nothing was sent. Try again.',
        action: 'done'
      }
    case 'approval_unknown':
      return {
        sentence:
          'Your computer may have approved this phone, but KalaReach cannot tell. Ask the owner to check on the computer.',
        action: 'done'
      }
    case 'pairing_removed':
      return {
        sentence:
          'The pairing was removed from this phone before it finished, so this phone is not paired. Pair again to use it.',
        action: 'done'
      }
    case 'newer_pairing_started':
      return {
        sentence:
          'Another pairing started on this phone first, so this one was not saved. Finish that one, or pair again.',
        action: 'done'
      }
    case 'paired_again':
      return {
        sentence:
          'This phone was paired again before this one finished, so this one was not saved. The newer pairing is in use.',
        action: 'done'
      }
    case 'did_not_finish':
      return {
        sentence: 'Pairing did not finish. Try again, or ask your computer for a new code.',
        action: 'try_again'
      }
  }
}

/** The longest wait the page says: a wait above it is said as this one. */
const LONGEST_SAID_SECONDS = 24 * 60 * 60

/**
 * How long a wait of `seconds` is said to be, in the one unit that fits it and rounded up, so that
 * a person is never told to try again before this device would. It is said as the host's own line
 * says it: a figure of 0 is "1 second", and one above a day is "24 hours".
 */
export function waitInWords(seconds: number): string {
  const said = Math.min(Math.max(Math.ceil(seconds), 1), LONGEST_SAID_SECONDS)
  const minutes = Math.ceil(said / 60)
  if (said === 1) return '1 second'
  if (said < 60) return `${said} seconds`
  if (minutes === 1) return '1 minute'
  if (minutes < 60) return `${minutes} minutes`
  const hours = Math.ceil(minutes / 60)
  return hours === 1 ? '1 hour' : `${hours} hours`
}

/** What the screen says once before the paths a failure names. */
export const UNTIL_THEN = 'Until then:'

/**
 * The paths that still work, each as text and in the order given. For a failure for want of
 * capacity they are the managed relay service's own words, exactly as it wrote them; for a version
 * that the managed relay does not support they are this application's own words. Only those two
 * kinds have any, and only when at least one is named: the kind decides, so a failure of any other
 * kind shows none, whatever else it holds.
 */
export function failureAlternatives(
  failure: Pick<PairingFailure, 'kind' | 'alternatives'>
): readonly string[] {
  return failure.kind === 'relay_capacity' || failure.kind === 'release_skew'
    ? (failure.alternatives ?? [])
    : []
}

/**
 * The endings after which the host has consumed or ended the invitation, whatever the person is
 * offered next: the owner declined this device, the owner withdrew the invitation, and the host
 * stopped it for too many wrong codes.
 */
const INVITATION_ENDED: ReadonlySet<PairingFailure['kind']> = new Set([
  'declined',
  'withdrawn',
  'host_tries_used'
])

/**
 * The whole sentence for a failure, with the tries line whenever the attempt was charged, except
 * after an ending at which the invitation can no longer be used: one that starts again, and one that
 * the host consumed or ended. The tries are those of a code that is spent, so the line would count
 * what the person cannot spend.
 */
export function failureSentence(
  failure: PairingFailure,
  service: string,
  mode: AttemptMode = 'code',
  reading: Reading = 'pasteboard'
): string {
  const { sentence, action } = failureWords(failure, service, mode, reading)
  if (
    failure.tries_left === null ||
    action === 'start_again' ||
    INVITATION_ENDED.has(failure.kind)
  ) {
    return sentence
  }
  const tries = failure.tries_left === 1 ? '1 try' : `${failure.tries_left} tries`
  return `${sentence} ${tries} left.`
}

/**
 * Whether a failure's next action tries the same code again: fixing a character, trying again, or
 * trying it through another service. Only then does the typed code stay in its field; after any
 * other ending it is spent, and the page lets it go.
 */
export function triesTheCodeAgain(action: NextAction): boolean {
  return action === 'fix_code' || action === 'try_again' || action === 'change_service'
}

/** The label of the button that does a failure's next action. */
export function actionLabel(action: NextAction, reading: Reading = 'pasteboard'): string {
  switch (action) {
    case 'fix_code':
    case 'try_again':
      return 'Try again'
    case 'new_code':
      return 'Enter a new code'
    case 'change_service':
      return 'Change service'
    case 'start_again':
      return 'Start again'
    case 'new_invitation':
      return reading === 'camera'
        ? 'Scan again'
        : reading === 'photo'
          ? 'Choose another photo'
          : 'Paste again'
    case 'open_settings':
      return 'Open Settings'
    case 'done':
      return 'Close'
  }
}

/** The characters a code is made of: base58, which leaves out 0, O, I and l. */
const CODE_ALPHABET = /^[1-9A-HJ-NP-Za-km-z]$/

/**
 * What is wrong with a typed code, or null when it is ten characters of the alphabet. Spaces and
 * hyphens are separators and are ignored; nothing else is.
 */
export function codeProblem(typed: string): string | null {
  const characters = [...typed].filter((character) => character !== ' ' && character !== '-')
  const wrong = characters.find((character) => !CODE_ALPHABET.test(character))
  if (wrong !== undefined) {
    return `A code never contains “${wrong}”. It uses no 0, O, I or l.`
  }
  if (characters.length > 10) return 'That is more than ten characters. Check the code.'
  return null
}

/** True when a typed code is ten characters of the alphabet. */
export function codeComplete(typed: string): boolean {
  const characters = [...typed].filter((character) => character !== ' ' && character !== '-')
  return characters.length === 10 && codeProblem(typed) === null
}

/** A clock time a person reads, like 14:30. */
export function clockTime(ms: number): string {
  return new Date(ms).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })
}

/** How long is left until `ms`, in whole minutes, never less than zero. */
export function minutesLeft(ms: number, now: number): number {
  return Math.max(0, Math.ceil((ms - now) / 60_000))
}

/** "4 minutes left", "1 minute left", or "Less than a minute left". */
export function timeLeft(ms: number, now: number): string {
  const minutes = minutesLeft(ms, now)
  if (ms - now <= 60_000) return 'less than a minute left'
  return minutes === 1 ? '1 minute left' : `${minutes} minutes left`
}

/** "1:52 left", for a confirmation's own short lifetime. */
export function secondsLeft(ms: number, now: number): string {
  const seconds = Math.max(0, Math.floor((ms - now) / 1000))
  const minutes = Math.floor(seconds / 60)
  return `${minutes}:${String(seconds % 60).padStart(2, '0')} left`
}

/** How long a stop may wait for its answer before the page says that it has not been confirmed. */
export const STOP_LATE_MS = 10_000

/** What the stop line says from the press until the answer, or until ten seconds have passed. */
export const STOPPING_WORDS = 'Stopping the attempt.'

/**
 * What the stop line says when the stop has not answered after ten seconds. It says that the stop
 * is slow, never that the attempt still runs: the answer may be on its way, and the attempt may
 * have ended already. A system window comes first, because it is the one thing that can hold the
 * application up and a person can answer. The words promise no time and say nothing about the
 * attempt's end.
 */
export const STOP_LATE_WORDS =
  'Stopping is taking longer than it should. If a system window asks for a password or a permission, answer it. If nothing changes, close KalaReach and open it again.'

/**
 * Where a person finds the setup guide that puts KalaReach on a computer, as they type it and without
 * the scheme. This is the setup guide of the test builds, and the pairing screens that name the guide
 * read it from here. The public release changes this constant and the host's own: setup prints the
 * address of the same page at its phone step (the constant `PHONE_PAGE` in
 * `crates/kr-cli/src/setup/steps.rs`). The two are separate constants, and each is changed by hand.
 */
export const SETUP_GUIDE_ADDRESS = 'reach.kala.to/tester'

/** The device a view's sentence speaks for, as the application's own sentences call it. */
export type Speaker = 'phone' | 'computer'

/**
 * What is said where a read ran and could not tell which computer is in use. It is drawn only from
 * a view that says so, and goes with the first view that does not. A phone says "This phone", and a
 * computer "This device", as the take-up's own sentences do.
 */
export function choiceUnreadWords(speaker: Speaker): string {
  const subject = speaker === 'phone' ? 'This phone' : 'This device'
  return `${subject} could not read which computer is in use.`
}

/**
 * What is said where the list of paired computers could not be read. A computer says "This
 * computer", as it always has, and a phone "This phone".
 */
export function listUnreadWords(speaker: Speaker): string {
  const subject = speaker === 'phone' ? 'This phone' : 'This computer'
  return `${subject} could not read its list of computers.`
}

/** A grouped verification value spelled for a screen reader: "f 3 c 1, 4 6 f d". */
export function spelledValue(value: string): string {
  return value
    .split(' ')
    .map((group) => [...group].join(' '))
    .join(', ')
}
