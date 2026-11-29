/**
 * What a capability record says, in the words a person reads.
 *
 * The host writes its answers in the protocol's own vocabulary, which is deliberately finer than
 * the four words the product uses for a person: it separates a tool that is not installed from a
 * permission that is not granted, and it separates "nobody has established this" from "this does
 * not work". Those distinctions matter to the host. Here they become the four states the product
 * names, plus the two the four do not cover, which are shown as themselves rather than pressed
 * into a word that would be untrue.
 *
 * One of the four is not in the record at all. `restart_required` is not a state a host can
 * report, because a host cannot see a grant it does not hold; it is a thing that becomes true
 * between two readings. The person opened the settings pane for a permission, granted it, and the
 * capability still reports that the permission is required. On this platform that is what a grant
 * arriving after a process started looks like, and the answer is to open the application again.
 * That is why [`displayState`] takes what happened as well as what was read.
 */

import type { CapabilityRecord } from '@kalareach/protocol'

import type { SetupPlatform } from '../host/port'
import { guidesPermissions } from './platform'

/** The capability whose refusal is the file's own access settings, on a platform with no panes. */
const FILE_READ = 'desktop.authorised_file_read'

/**
 * What one capability is shown as.
 *
 * `passed` is the result of a check that performed the operation and it worked, which is dated.
 * `ready` is only what the operating system says when asked, which nothing performed and so has no
 * date. `incompatible` is a check that ran and found the installed tool cannot do it.
 */
export type DisplayState =
  | 'ready'
  | 'passed'
  | 'permission_required'
  | 'restart_required'
  | 'desktop_unavailable'
  | 'incompatible'
  | 'not_established'
  | 'not_installed'
  | 'not_checked'

/** What happened in this run that a reading alone does not say. */
export interface SinceRead {
  /**
   * Whether every grant that governs this capability has been opened in System Settings and the
   * record has been read again since.
   *
   * Every one of them, not any one. Two grants stand behind sending a keystroke, and a person who
   * has just granted one of them is still waiting on the other: telling them to restart would send
   * them the wrong way.
   */
  readonly grantWasOffered: boolean
}

/**
 * The state one record is shown as.
 *
 * Nothing here upgrades an answer. A record that says the operation has not been performed is
 * shown as one that has not been performed, and never as ready: a capability the host has not
 * established is exactly what the person needs to see.
 */
export function displayState(record: CapabilityRecord, since: SinceRead): DisplayState {
  switch (record.state) {
    case 'qualified_available':
      // A check that performed the operation passed at a time. A question put to the platform
      // is no pass: nothing performed anything.
      return record.evidence_source === 'disclosed_probe' ? 'passed' : 'ready'
    case 'permission_required':
      return since.grantWasOffered ? 'restart_required' : 'permission_required'
    case 'temporarily_unavailable':
      // A check that performed the operation and did not get far enough says so. Calling that a
      // desktop that is not there would send somebody looking for a desktop they are sitting at.
      return record.evidence_source === 'disclosed_probe'
        ? 'not_established'
        : 'desktop_unavailable'
    case 'incompatible':
      // A tool that ran and proved it cannot do this is its own result, with its own time. Saying
      // there is no desktop would send somebody looking for one they are sitting at.
      return record.evidence_source === 'disclosed_probe' ? 'incompatible' : 'desktop_unavailable'
    case 'missing_installation':
      return 'not_installed'
    case 'not_tested':
      return 'not_checked'
  }
}

/** What each state is called on screen. */
export const STATE_LABEL: Readonly<Record<DisplayState, string>> = {
  ready: 'Ready',
  passed: 'Passed',
  permission_required: 'Permission required',
  restart_required: 'Restart required',
  desktop_unavailable: 'Desktop unavailable',
  incompatible: 'Tool cannot do it',
  not_established: 'Not established',
  not_installed: 'Tool not installed',
  not_checked: 'Not checked'
}

/** The tone each state is drawn in. */
export const STATE_TONE: Readonly<
  Record<DisplayState, 'success' | 'warning' | 'danger' | 'neutral' | 'accent'>
> = {
  ready: 'success',
  passed: 'success',
  permission_required: 'warning',
  restart_required: 'accent',
  desktop_unavailable: 'neutral',
  incompatible: 'neutral',
  not_established: 'neutral',
  not_installed: 'neutral',
  not_checked: 'neutral'
}

/**
 * The one sentence a state adds beyond the host's own reason.
 *
 * The host says what it found. This says what it means for the person in front of the machine,
 * which is a different sentence and belongs to the interface.
 *
 * A result a check produced says when it was found, as `at`: a person who reads it an hour later
 * reads that it was true then, and is never told that it holds now. An answer nothing performed has
 * no time and says so. Saying "this machine did the thing" about an answer nothing performed would
 * be the kind of small untruth this whole screen exists to avoid.
 */
export function stateMeaning(
  state: DisplayState,
  evidence: CapabilityRecord['evidence_source'],
  platform: SetupPlatform | null,
  capability: string,
  at: string
): string | null {
  const probed = evidence === 'disclosed_probe'
  switch (state) {
    case 'ready':
      // Not "nothing has done it": after a withdrawal a check may well have run, and the platform's
      // answer stands in for a result the host no longer holds.
      return 'The operating system says nothing stands in the way. This host holds no result of a check for it.'
    case 'passed':
      return `This machine did the thing and it worked at ${at}.`
    case 'permission_required':
      // Off macOS no grant is filed under an application, so the macOS sentence would send
      // somebody to a switch that is not there. The one refusal a person can undo there is the
      // file's own, and only the file read can be refused by it. Another capability's refusal keeps
      // the host's reason, which says what refused it, and gains no sentence of ours.
      if (!guidesPermissions(platform)) {
        return capability === FILE_READ
          ? `The file's own access settings refused it${probed ? ` at ${at}` : ''}. Changing them is yours to do.`
          : null
      }
      return probed
        ? `macOS refused it at ${at}. The grant is yours to give.`
        : 'This needs a grant macOS has not given. The grant is yours to give.'
    case 'restart_required':
      // The record is the refusal the host still holds, and a visit to the pane did not run the
      // check again, so the advice says when that refusal was found.
      return (
        (probed ? `macOS refused it at ${at}. ` : '') +
        'You have been to every settings pane behind this and the answer has not moved. macOS ' +
        'may give a new grant to a process only when it starts, and the checks run in a ' +
        "session's own worker, so start a new session and run the checks again."
      )
    case 'desktop_unavailable':
      return 'There is no desktop to do it on right now.'
    case 'incompatible':
      // What was tried and what could not do it, by name: the host's own reason is shown below.
      return `This machine tried to ${asAction(capability)} at ${at} and the installed tool cannot do it. The reason is below.`
    case 'not_established':
      return `This did not get far enough at ${at} to establish anything. The reason is below.`
    case 'not_installed':
      return 'The tool this uses is not on this machine, so there is nothing to grant.'
    case 'not_checked':
      return 'This host holds no result of a check for it, so nothing is known about it either way.'
  }
}

/** What one capability is, said as something to do: its label with a lower-case first letter. */
function asAction(capability: string): string {
  const label = capabilityLabel(capability)
  return label.charAt(0).toLowerCase() + label.slice(1)
}

/**
 * What a moment is called where the host gave none that can be read: the command line's own words
 * for it. Never "a moment ago", which reads as a result from just now.
 */
const UNSHOWN_MOMENT = 'a time that cannot be shown'

/**
 * A moment the host gave in milliseconds, as the person's own clock writes it: `14:02`, and
 * `26 Nov 14:02` when the day is not today's.
 *
 * `now` and `zone` are the reader's own and are given only by a case, which needs a clock that does
 * not move. A host that gave no time, or one that is not a number, is "a time that cannot be shown".
 */
export function momentOf(
  milliseconds: string | null,
  now: number = Date.now(),
  zone?: string
): string {
  if (milliseconds === null) return UNSHOWN_MOMENT
  const found = new Date(Number(milliseconds))
  if (Number.isNaN(found.getTime())) return UNSHOWN_MOMENT
  const time = new Intl.DateTimeFormat('en-GB', {
    hour: '2-digit',
    minute: '2-digit',
    hourCycle: 'h23',
    timeZone: zone
  }).format(found)
  const dayOf = (moment: Date): string =>
    new Intl.DateTimeFormat('en-CA', {
      year: 'numeric',
      month: '2-digit',
      day: '2-digit',
      timeZone: zone
    }).format(moment)
  if (dayOf(found) === dayOf(new Date(now))) return time
  const parts = new Intl.DateTimeFormat('en-US', {
    day: 'numeric',
    month: 'short',
    timeZone: zone
  }).formatToParts(found)
  const part = (type: string): string => parts.find((each) => each.type === type)?.value ?? ''
  return `${part('day')} ${part('month')} ${time}`
}

/**
 * The line that dates a retained result, wherever the page lists one: when the check that produced
 * it ran, in the reader's own clock. An answer that no check produced has no time and gets none.
 * A time that cannot be read is said so by [`momentOf`].
 *
 * `now` and `zone` are the reader's own and are given only by a case that needs a clock that does
 * not move.
 */
export function checkedAt(
  record: CapabilityRecord,
  now: number = Date.now(),
  zone?: string
): string | null {
  if (record.evidence_source !== 'disclosed_probe') return null
  return `Checked at ${momentOf(record.observed_at_ms, now, zone)}`
}

/** What produced an answer, in words. */
export const EVIDENCE_LABEL: Readonly<Record<CapabilityRecord['evidence_source'], string>> = {
  // Not "a check that performed the operation": a check that ran and did not get far enough is
  // this evidence too, and its own state and reason say which of the two it was.
  disclosed_probe: 'a check run in this execution context',
  platform_query: 'a question to the operating system',
  signed_compatibility_record: 'a signed record about this version',
  // Not "nothing has been run": after a withdrawal a check may have run, and the host no longer
  // holds its result.
  not_probed: 'nothing: this host holds no result of a check'
}

/** What makes an answer stale, in words. */
export const INVALIDATION_LABEL: Readonly<
  Record<CapabilityRecord['invalidation'][number], string>
> = {
  binary_identity: 'the tool is replaced',
  binding_identity: 'the live binding changes',
  package_schema: 'the package changes',
  os_permission: 'a permission changes',
  desktop_generation: 'you log in again',
  worker_profile: 'the execution profile changes'
}

/** What one capability is called on screen. */
export const CAPABILITY_LABEL: Readonly<Record<string, string>> = {
  'desktop.screen_capture': 'Take a screen image',
  'desktop.input_injection': 'Send a keystroke or a click',
  'desktop.accessibility': 'Read the accessibility tree',
  'desktop.application_launch': 'Open an application',
  'desktop.display_server': 'Reach the display',
  'desktop.authorised_file_read': 'Read a file you authorised'
}

/** The name to show for a capability, falling back to the host's own name. */
export function capabilityLabel(capability: string): string {
  return CAPABILITY_LABEL[capability] ?? capability
}

/**
 * How many capabilities each part of the progress line counts, and how many there are.
 *
 * The parts do not add up to the total: a capability in a state that no part names is only in the
 * total.
 */
export interface Tally {
  /** The answers that say a capability can be used: ready and passed. */
  readonly ready: number
  /** The answers that wait on the person: permission required and restart required. */
  readonly waiting: number
  /** Only the capabilities the host holds no result of a check for: not checked. */
  readonly unchecked: number
  readonly total: number
}

/**
 * Counts what the records say.
 *
 * Progress is counted from the answers that say a capability can be used, the system's own (ready)
 * and a check's result (passed), and from nothing else. A capability the host holds no result for
 * counts as unchecked, never as done, because a first-run flow that showed four of four complete
 * on a machine where nothing had been established would be lying to somebody who is about to rely
 * on it.
 *
 * Each part counts the states it names and no others. A result that says a capability cannot be
 * used is neither done nor unchecked: it is a result. A tool that ran and cannot do the thing
 * (incompatible), a check that got nowhere (not established), a tool that is not installed and a
 * desktop that is not there are counted in the total and in no part, so the line never says that
 * the host holds no result where it holds one.
 */
export function tally(records: readonly CapabilityRecord[], since: SinceRead): Tally {
  let ready = 0
  let waiting = 0
  let unchecked = 0
  for (const record of records) {
    const state = displayState(record, since)
    if (state === 'ready' || state === 'passed') ready += 1
    else if (state === 'permission_required' || state === 'restart_required') waiting += 1
    else if (state === 'not_checked') unchecked += 1
  }
  return { ready, waiting, unchecked, total: records.length }
}

/** The line the progress rail shows for the capabilities, which never implies a grant. */
export function tallyLine(counted: Tally): string {
  if (counted.total === 0) return 'Nothing to report yet'
  const parts = [`${counted.ready} of ${counted.total} ready or passed`]
  if (counted.waiting > 0) parts.push(`${counted.waiting} waiting on you`)
  if (counted.unchecked > 0) parts.push(`${counted.unchecked} not checked`)
  return parts.join(' · ')
}
