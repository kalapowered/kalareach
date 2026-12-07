/**
 * The short words of the first launch.
 *
 * A refusal gets one short sentence and the way to try again; the long sentence that says exactly
 * what happened stays behind "Details" (`pairing/words.ts`), so a person who needs it has it.
 */

import type { PairingFailure } from '../../host/port'
import type { NextAction } from '../../pairing/words'

/** One short sentence for a failure that ended an attempt. `action` is what the person can do next. */
export function shortFailure(kind: PairingFailure['kind'], action: NextAction): string {
  switch (kind) {
    case 'expired':
    case 'timed_out':
      return 'That code has expired.'
    case 'camera_denied':
      return 'The camera is off for KalaReach.'
    case 'no_code_found':
      return 'No code in that picture.'
    case 'service_unreachable':
    case 'host_unreachable':
    case 'no_host_answered':
      return 'Could not reach your computer.'
    case 'relay_capacity':
    case 'relay_fault':
      return 'The pairing service is busy.'
    case 'declined':
      return 'Your computer declined this phone.'
    default:
      return action === 'fix_code' ? 'That code did not work.' : 'Pairing did not finish.'
  }
}

/** The line that says what a connection lost while the value shows means. */
export const LOST_CONNECTION = 'Connection lost. Reconnecting.'

/** What the person is asked to do with the value, once the computer shows one. */
export const COMPARE_VALUE = 'Approve this phone on your computer only if it shows the same value.'

/** The words of the notifications screen. */
export const NOTIFY_TITLE = 'Tell me when an agent needs me'
export const NOTIFY_BLOCKED = 'Notifications are off for KalaReach.'
export const NOTIFY_FAILED = 'Could not turn on notifications.'
