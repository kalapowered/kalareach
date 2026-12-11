/**
 * The account, as the page is told about it, and what any build may say about money: nothing.
 *
 * Signing in hands the passkey ceremony to the system browser on reach.kala.to. The page never
 * holds the address the browser opens, a code or a token: it asks the backend to sign the device
 * in and is told where the device stands. These are the words for each place.
 *
 * Section 17 is exact about the store builds: they sign in and show usage, and carry no embedded
 * checkout, no payment form and no call to action that sends a person somewhere to buy.
 */

import { technical, type Wording } from './wording'

/** How this build reached the device. */
export type Channel = 'app_store' | 'play' | 'independent'

/** How the last sign-in attempt, or the last sign-out, ended. */
export type AccountOutcome =
  | 'cancelled'
  | 'refused'
  | 'unreachable'
  | 'could_not_return'
  | 'not_for_this_sign_in'
  | 'port_busy'
  | 'timed_out'
  | 'not_kept'
  | 'service_refused'
  | 'browser_failed'
  | 'signed_out'
  | 'signed_out_pending'
  | 'sign_out_failed'

/** Why this device offers no sign-in. */
export type UnavailableReason = 'no_returning_browser' | 'link_handling_off'

/** Where this device stands with an account. */
export type AccountView =
  /** No account on this device: the supported way to use the product, not a degraded one. */
  | { readonly state: 'signed_out'; readonly outcome: AccountOutcome | null }
  /** No browser here can bring a sign-in back to the application. */
  | { readonly state: 'unavailable'; readonly reason: UnavailableReason }
  /** The browser is open and the application is waiting for the person. */
  | { readonly state: 'browser_open' }
  /** The answer came back and is being exchanged. */
  | { readonly state: 'finishing' }
  /** An account is signed in, with how the last sign-out ended when it left it signed in. */
  | {
      readonly state: 'signed_in'
      readonly email: string | null
      readonly name: string | null
      readonly usage_readable: boolean
      /** Whether this sign-in may read the account's list of computers: one made before it was offered may not. */
      readonly machines_readable: boolean
      /** Which grant this is: usage read for another grant is never shown for it. */
      readonly generation: string
      /**
       * The account, as a digest that says nothing of who it is. It is the same across a renewal and
       * a later sign-in of the same account; every command that acts for an account carries it.
       */
      readonly mark: string
      readonly outcome: AccountOutcome | null
    }
  /** The sign-in ended by itself. */
  | { readonly state: 'ended' }
  /** The status could not be read: nothing is said of the account, and no change is assumed. */
  | { readonly state: 'unreadable' }

/** One measured figure. */
export interface UsageLine {
  readonly label: string
  readonly used: number
  readonly included: number | null
  readonly unit: string
}

/** The account's usage. */
export type UsageView =
  | {
      readonly state: 'read'
      /** The grant the figures were read with. */
      readonly generation: string
      readonly period_label: string
      readonly lines: readonly UsageLine[]
    }
  | { readonly state: 'not_granted' }
  | { readonly state: 'could_not_read' }
  | { readonly state: 'signed_out' }

/**
 * One computer the account lists. It is information for the person and never a way to a computer: it
 * holds no key, address or identifier a request could be built from, and the reference only names the
 * row to the application that gave it.
 */
export interface ListedComputer {
  /** What a remove names the row by, from the latest read. */
  readonly reference: string
  /** The platform, in the application's own word for it. */
  readonly platform: string
  /** What tells this computer from another: a display aid, not an identity. */
  readonly mark: string
  /** True only when this device is paired with this computer. */
  readonly here: boolean
  /** When the account service made the entry, in UTC milliseconds by its clock. */
  readonly listed_at_ms: number
}

/** The computers the account lists. */
export type MachinesView =
  | {
      readonly state: 'listed'
      /** The grant the list was read with. */
      readonly generation: string
      readonly rows: readonly ListedComputer[]
    }
  | { readonly state: 'no_scope' }
  | { readonly state: 'not_offered' }
  | { readonly state: 'could_not_read' }
  | { readonly state: 'signed_out' }

/** What removing a listed computer came to. */
export type RemovalView =
  | { readonly state: 'removed' }
  | { readonly state: 'not_listed' }
  | { readonly state: 'account_changed' }
  | { readonly state: 'failed' }
  | { readonly state: 'signed_out' }

/** What a row that is listed and not paired here says of the computer, for the device that reads it. */
export function listedRowWords(platform: string, device: AccountDevice): string {
  return `${platform} · Not paired on ${device === 'phone' ? 'this phone' : 'this computer'}`
}

/**
 * The day a computer was listed, in the device's own calendar, or null when the time makes no day.
 * The year is said only when it is not this one, so that a day is never read as a day of another
 * year. A time that no date can hold (a date holds at most 8,640,000,000,000,000 milliseconds) gives
 * no day and this never throws: the line is left out, and the screen stays.
 */
export function listedOn(listedAtMs: number, nowMs: number): string | null {
  const day = listedDay(listedAtMs, nowMs)
  return day === null ? null : `Listed on ${day}`
}

/** The day alone, where a line of its own would say more than its place does: the same rule as `listedOn`. */
export function listedDay(listedAtMs: number, nowMs: number): string | null {
  const listed = new Date(listedAtMs)
  if (Number.isNaN(listed.getTime())) return null
  const thisYear = listed.getFullYear() === new Date(nowMs).getFullYear()
  try {
    return new Intl.DateTimeFormat(undefined, {
      day: 'numeric',
      month: 'long',
      ...(thisYear ? {} : { year: 'numeric' })
    }).format(listed)
  } catch {
    return null
  }
}

/** The quiet row of a paired computer that the account also lists, and the section's own name. */
export const LISTED_IN_ACCOUNT = 'Listed in your account'

/** The one line for a read of the account's computers that could not be done. */
export const LISTED_READ_FAILED = "Could not read your account's computers."

/** What Remove asks before it removes a listed computer from the account's list. */
export const LISTED_REMOVE_QUESTION =
  "Remove from your account's list? It stays off the list until that computer signs in again. Pairings and sessions go on."

/** The one line for a remove that did not go through. */
export const LISTED_REMOVE_FAILED = 'Could not remove it.'

/**
 * One managed service this application can hold a client of, and what a person can do instead of
 * it when it holds none. It explains availability and nothing else: no control waits on it.
 */
export interface ServiceLine {
  /** The service's name, as the library reports it. */
  readonly service: string
  /** Whether this application holds a client of the service. */
  readonly configured: boolean
  /** The sentence a person reads. */
  readonly explanation: string
}

/** The origin the ceremony runs on, named as text and never as a link. */
export const ACCOUNT_HOST = 'reach.kala.to'

/**
 * Which screen reads the sentence. The phone says 'phone' and 'computer' and names no web address; the
 * desktop's account panel keeps the words it has always had.
 */
export type AccountDevice = 'phone' | 'computer'

/** What the Sign in button leads to, said beside it. */
export function signInHelp(device: AccountDevice): string {
  return device === 'phone'
    ? 'Opens your browser, where you sign in with a passkey or an email code.'
    : `Opens ${ACCOUNT_HOST}, where you use a passkey or an email code.`
}

/** The sentence a person reads first, for where the device stands; the account's address is a technical word. */
export function describeAccount(view: AccountView, device: AccountDevice): Wording {
  const phone = device === 'phone'
  switch (view.state) {
    case 'signed_out':
    case 'unavailable':
    case 'unreadable':
      return [
        phone
          ? 'No account on this phone. Your computers, sessions and agents work the same without one.'
          : 'No account on this device. Your hosts, sessions and agents work exactly as they do with one.'
      ]
    case 'browser_open':
      return [
        phone
          ? 'Finish signing in in your browser. This screen updates when you are done.'
          : `Continue on ${ACCOUNT_HOST}. This screen updates when you finish there.`
      ]
    case 'finishing':
      return ['Signing in…']
    case 'signed_in':
      if (view.email !== null) return ['Signed in as ', technical(view.email), '.']
      return [phone ? 'Signed in.' : "Signed in. The account's address has not been read yet."]
    case 'ended':
      return [
        phone
          ? 'Your sign-in has ended. Your computers, sessions and agents keep working.'
          : 'Your sign-in on this device has ended. Your hosts, sessions and agents keep working.'
      ]
  }
}

/** Why no sign-in is offered here. */
export function describeUnavailable(reason: UnavailableReason, device: AccountDevice): string {
  switch (reason) {
    case 'no_returning_browser':
      return 'Signing in needs a browser that can return you to KalaReach, such as a current Chrome.'
    case 'link_handling_off':
      if (device === 'phone') {
        return "Turn on opening links for KalaReach in Android's app settings, or make a current Chrome your browser."
      }
      return (
        `Signing in needs KalaReach to open ${ACCOUNT_HOST} links. Turn on opening supported ` +
        "links for KalaReach in Android's app settings, or make a current Chrome your browser."
      )
  }
}

/** How the last attempt or sign-out ended, in the application's own words. */
export function describeOutcome(outcome: AccountOutcome, device: AccountDevice): string {
  const phone = device === 'phone'
  switch (outcome) {
    case 'cancelled':
      return 'Sign-in cancelled. Nothing changed.'
    case 'refused':
      return phone ? 'Sign-in did not work. Try again.' : `${ACCOUNT_HOST} did not sign this device in.`
    case 'unreachable':
      return phone
        ? 'Could not reach KalaReach. Check your connection and try again.'
        : `${ACCOUNT_HOST} could not be reached. Check the connection and try again.`
    case 'could_not_return':
      return phone
        ? 'Sign-in could not return to the app. Try again later.'
        : `${ACCOUNT_HOST} could not return the sign-in to this app. Try again later.`
    case 'not_for_this_sign_in':
      return phone
        ? 'That sign-in did not match. Start again.'
        : 'The answer that came back was not for this sign-in, so KalaReach ignored it.'
    case 'port_busy':
      return 'Another app is using port 8765, which signing in needs. Close it and try again.'
    case 'timed_out':
      return 'The browser did not come back within 15 minutes, so signing in stopped.'
    case 'not_kept':
      return phone
        ? 'KalaReach could not save the sign-in on this phone. Try again.'
        : 'KalaReach could not keep the sign-in safely on this device.'
    case 'service_refused':
      return phone ? 'Sign-in was refused. Try again.' : `${ACCOUNT_HOST} refused the sign-in.`
    case 'browser_failed':
      return phone
        ? 'The browser could not be opened, so signing in stopped. Try again.'
        : 'The browser could not be opened, so signing in stopped.'
    case 'signed_out':
      return phone ? 'Signed out on this phone.' : 'Signed out on this device.'
    case 'signed_out_pending':
      return phone
        ? 'Signed out on this phone. KalaReach will finish signing you out when it can reach its service.'
        : `Signed out on this device. ${ACCOUNT_HOST} has not heard yet; KalaReach tells it the next time it can.`
    case 'sign_out_failed':
      return phone
        ? 'KalaReach could not remove the sign-in from this phone. Try again.'
        : 'KalaReach could not remove the sign-in from this device.'
  }
}

/** One usage line, in words. */
export function describeUsage(line: UsageLine): string {
  if (line.included === null) return `${line.used} ${line.unit}`
  return `${line.used} of ${line.included} ${line.unit}`
}

/** How far through its allowance a line is, between 0 and 1, or null when there is no allowance. */
export function usageFraction(line: UsageLine): number | null {
  if (line.included === null || line.included <= 0) return null
  return Math.min(1, line.used / line.included)
}

/** Whether a view is one where the application is waiting on the browser or the exchange. */
export function isSigningIn(view: AccountView): boolean {
  return view.state === 'browser_open' || view.state === 'finishing'
}
