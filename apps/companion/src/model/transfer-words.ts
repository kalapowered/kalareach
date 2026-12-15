/**
 * What a person is told about a file sent to a host this device is paired with.
 *
 * The first group is the application's own words, written in `open_transfers.rs`,
 * `paired_drafts.rs` and, for the sign-in refusal, `kr-client`'s `organisation.rs`: the page shows
 * them as written and recognises a refusal by them, so a case reads those files and holds the
 * constants here to them. The second group is the page's own
 * words for what the host refused and for each state of an upload.
 */

import { failureCode, failureWords, isHostError } from '../host/port'

/** A cancel names no upload this device holds. */
export const NO_OPEN_UPLOAD = 'no open upload has that key'

/** A third open upload is refused. */
export const TOO_MANY_OPEN =
  'two files are open on this host already: wait for one to finish, or cancel one'

/** An upload kept from before whose content is gone or changed. */
export const CANNOT_RESUME =
  'this file cannot be resumed from where it stopped, because the copy this device kept is gone or has changed: cancel it and send the file again'

/** An upload whose reservation was asked for and whose answer never came. */
export const UNRECOVERABLE =
  'this device asked the host to take this file and did not get its answer: if the host agreed, it keeps the place for up to 24 hours and then releases it'

/** A transfer key that an open upload, an entry or a copy holds already. */
export const KEY_IN_USE = 'an upload with that transfer key is open already'

/** What the command that waited for an upload is told when the person cancelled it. */
export const CANCELLED_BEFORE_SENT = 'this file was cancelled before it was sent in full'

/**
 * What the command that waited for an upload is told when another account is signed in and the file
 * stays kept for the account it was picked under: it is not cancelled, and the application sends it
 * on only if that account reaches the host again. Written in `open_transfers.rs`.
 */
export const KEPT_FOR_ITS_ACCOUNT =
  'this file is kept for the account it was picked under, and is not sent while another account is signed in'

/** A cancel of an upload that is already published. */
export const PUBLISHED_AND_KEPT =
  'this file was already sent in full and the host keeps it: it was not cancelled'

/** The session or the draft a file was for is gone on the host. */
export const DRAFT_GONE =
  'the session or the draft this file was for is gone on the host: the file was not added to it'

/** The session or the draft a message was for is gone on the host. */
export const DRAFT_GONE_FOR_TEXT =
  'the session or the draft this message was for is gone on the host: the message was not sent'

/** This device keeps no draft for the session a text was for. */
export const NO_DRAFT = 'this device keeps no draft for this session: add a file to it first'

/**
 * The draft this device kept for the session cannot be read: another release wrote it, or it is
 * damaged. The application refuses with the code of a missing right, so it is shown in its own words
 * and not as a right the device lacks.
 */
export const NEWER_DRAFT =
  'this device keeps a draft for this session that this release cannot read: another release wrote it, or it is damaged'

/** The draft changed twice while a file was being added to it. */
export const CHANGED_AGAIN = 'the draft changed again while the file was being added: the file was not added'

export const REMOVE_FIRST = 'We couldn’t confirm the last change. To start over, choose Remove to clear all files from this draft. Then choose Add again.'
export const CHANGED_BEFORE_REMOVE = 'The files changed. Check the draft and try again.'

/** The host was asked to make the draft and its answer has not been received. */
export const CREATE_PENDING =
  'the host was asked to make a draft for this session and its answer has not been received: try again later'

/**
 * No account is signed in on this device that can ask the organisation for the lease the host needs,
 * or the command was made under another account than the one signed in. The application refuses with
 * the code of a missing right, written in `kr-client`'s `LeaseStop::SignIn`.
 */
export const SIGN_IN_AGAIN =
  'sign in to your account again: this device cannot ask your organisation for the lease that lets it use this host'

/** The host was asked to end the draft and its answer has not been received. */
export const DISCARD_PENDING =
  'the host was asked to end the draft for this session and its answer has not been received: try again later'

/** A host of an earlier build cannot end a draft. */
export const UPDATE_THE_HOST_TO_END_A_DRAFT =
  'update the host: it cannot end a draft this device no longer needs'

/** A host that is an earlier build refused a method a file needs. */
export const EARLIER_HOST =
  'This host is an earlier version and cannot take files from this device: update the host.'

/** The host's own refusal of an upload for want of a right. */
export const NO_RIGHT_TO_SEND =
  "This device may not send files to this host: ask the host's owner to allow it."

/** The host has no room for the file now. No totals are said. */
export const NO_ROOM =
  'The host has no room for this file now: wait for other files to finish, or try again later.'

/** The file changed while it was being sent. */
export const FILE_CHANGED = 'This file changed while it was being sent: choose it again to send it.'

/**
 * A file the page handed over is larger than native code takes, written in `transfers.rs`: a phone
 * says the bound, and the desktop adds that a larger file can be dropped on the window.
 */
const HANDED_TOO_LARGE = /^a pasted or picked file is at most (\d+) MiB(; drop a larger one on the window)?$/

/**
 * A file that arrived in a form native code does not read as a file: its text is not base64, or the
 * body is not text or bytes. Written in `commands.rs`.
 */
export const HANDED_NOT_READ = 'the picked file did not arrive whole: choose it again'

/** The sentence a person reads: the application's words with their first letter capital, and no other change. */
export function sentence(words: string): string {
  const first = words.charAt(0)
  return first.toUpperCase() + words.slice(1)
}

/** What kind of refusal an upload or a bind met. */
export type RefusalKind =
  | 'cancelled'
  | 'held-for-account'
  | 'too-many'
  | 'gone'
  | 'earlier-host'
  | 'no-right'
  | 'no-room'
  | 'file-changed'
  | 'too-large'
  | 'other'

/** A refusal, with the words a person reads for it. */
export interface Refusal {
  readonly kind: RefusalKind
  readonly words: string
}

const APPLICATION_WORDS: readonly (readonly [string, RefusalKind])[] = [
  [CANCELLED_BEFORE_SENT, 'cancelled'],
  [KEPT_FOR_ITS_ACCOUNT, 'held-for-account'],
  [TOO_MANY_OPEN, 'too-many'],
  [DRAFT_GONE, 'gone'],
  [DRAFT_GONE_FOR_TEXT, 'gone'],
  [NO_DRAFT, 'gone'],
  // A file that did not arrive whole is refused as an invalid argument, and is shown in its own words.
  [HANDED_NOT_READ, 'other'],
  // The application refuses these as it refuses a missing right, so its code cannot tell them apart:
  // each is shown in its own words and not as a right the device lacks.
  [CANNOT_RESUME, 'other'],
  [KEY_IN_USE, 'other'],
  [NEWER_DRAFT, 'other'],
  [SIGN_IN_AGAIN, 'other'],
  [CHANGED_AGAIN, 'other'],
  [CREATE_PENDING, 'other'],
  [DISCARD_PENDING, 'other'],
  [UPDATE_THE_HOST_TO_END_A_DRAFT, 'other']
]

/** A file whose bind the application refused because it holds no record of the file: the row ends here until the person removes it. */
export const NO_LONGER_HELD = 'The application no longer holds this file. Remove it and attach the file again.'

/** Whether `failure` says the application holds no upload under the key: nothing was cancelled. */
export function isNoOpenUpload(failure: unknown): boolean {
  return failureWords(failure) === NO_OPEN_UPLOAD
}

/**
 * What a refusal of an upload, a bind or a text means to the person, and the words to show.
 *
 * The application's own sentences are recognised by their words and shown as written. A host's
 * refusal is recognised by its protocol code: an earlier build says it does not know the method, a
 * full staging area says its quota, a changed file says its source changed, and a right the device
 * lacks is a permission refusal. Anything else is shown in the host's own words.
 */
export function refusalOf(failure: unknown): Refusal {
  const words = failureWords(failure)
  for (const [known, kind] of APPLICATION_WORDS) {
    if (words === known) return { kind, words: sentence(known) }
  }
  // Native code's bound on a handed file is a size, not a full host: waiting cannot make the file smaller.
  const bound = HANDED_TOO_LARGE.exec(words)
  if (bound !== null) {
    const megabytes = `${bound[1] ?? ''} MB`
    return {
      kind: 'too-large',
      words:
        bound[2] === undefined
          ? `This phone sends a picked file of at most ${megabytes}. Choose a smaller file.`
          : `A pasted file is at most ${megabytes}. Drop a larger file on the window.`
    }
  }
  const code = isHostError(failure) ? failureCode(failure) : null
  switch (code) {
    case 'UNSUPPORTED_CAPABILITY':
    case 'UNSUPPORTED_SCHEMA':
      return { kind: 'earlier-host', words: EARLIER_HOST }
    case 'QUOTA_EXCEEDED':
    case 'STORAGE_UNAVAILABLE':
      return { kind: 'no-room', words: NO_ROOM }
    case 'ATTACHMENT_INTEGRITY':
    case 'SOURCE_CHANGED':
      return { kind: 'file-changed', words: FILE_CHANGED }
    case 'PERMISSION_DENIED':
      return { kind: 'no-right', words: NO_RIGHT_TO_SEND }
    default:
      return { kind: 'other', words: sentence(words) }
  }
}

/** The words a failure carries, or none where it carries only the generic ones every failure gets. */
export function wordsOf(failure: unknown): string {
  const refusal = refusalOf(failure)
  return refusal.kind === 'other' && refusal.words === sentence(failureWords(undefined)) ? '' : refusal.words
}

/** Said once when the sign-in changed and the files this window held for the earlier one were taken off the screen. */
export const FILES_OF_EARLIER_SIGN_IN_REMOVED = 'Files added under the earlier sign-in were removed from this screen.'
