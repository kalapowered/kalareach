/**
 * Where a session is, as the place that opened it knew.
 *
 * The sessions list knows each session's title, the application in front, the folder and the
 * computer, and hands them to the screen it opens, so the bar can name the session before the screen
 * has read anything. A route that comes from elsewhere (a notice, a link, the inbox) carries none, and
 * the bar then says what every session is.
 */

/** What the list knew of one session when the person opened it. */
export interface Where {
  /** The session's title as the list showed it. */
  readonly title: string
  /** The application in front in the session, or null for a shell. */
  readonly application: string | null
  /** The folder the session is in, by its own name, or null where it is not known. */
  readonly folder: string | null
  /** The computer the session runs on, or null where the phone has one computer only. */
  readonly computer: string | null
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
