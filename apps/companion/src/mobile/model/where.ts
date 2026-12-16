/**
 * Where a session is, as the place that opened it knew.
 *
 * The sessions list knows each session's title, the application in front, the folder and the
 * computer, and hands them to the screen it opens, so the bar can name the session before the screen
 * has read anything. A route that comes from elsewhere (a notice, a link, the inbox) carries none, and
 * the bar then says what every session is.
 */

import type { ReadKey } from '../../host/port'

/** What the list knew of one session when the person opened it. */
export interface Where {
  /** The list title, with any later pin read on this visit. */
  readonly title: string
  /** Clearing a pin ends its refreshes. The replacement title still belongs to this computer. */
  readonly titleOrigin?: { readonly key: ReadKey; readonly environmentId: string; readonly pinned: boolean }
  /** The application in front in the session, or null for a shell. */
  readonly application: string | null
  /** When the phone requested the original list. */
  readonly listedAt: number | null
  /** The folder the session is in, by its own name, or null where it is not known. */
  readonly folder: string | null
  /** The computer the session runs on, or null where the phone has one computer only. */
  readonly computer: string | null
}

/**
 * What the list knew, with the application that the host says is in front now: a program started in the session after
 * the list was read has its rows under its own name. Where the host has said nothing yet the list's name stands.
 */
export function whereNow(where: Where | undefined, application: string | null | undefined): Where | undefined {
  if (where === undefined || application === undefined) return where
  return { ...where, application }
}

/** The words of a session that no place named. */
const UNNAMED = 'Session'

/** The title of the bar: the list's own words, or the plain word where no list named the session. */
export function titleOf(where: Where | undefined): string {
  const title = where?.title.trim() ?? ''
  return title === '' ? UNNAMED : title
}

/**
 * The one line that says where the session is: the application, the computer and the folder, each
 * left out where it is not known. A route with no `where` has none.
 */
export function captionOf(where: Where | undefined): string | null {
  if (where === undefined) return null
  const parts = [where.application, where.computer, where.folder].filter(
    (part): part is string => part !== null && part.trim() !== ''
  )
  return parts.length === 0 ? null : parts.join(' · ')
}
