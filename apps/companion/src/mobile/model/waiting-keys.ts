/**
 * What is new among the things that wait for the person.
 *
 * The shell holds the identity of each waiting thing (an inbox item under its host, an invitation, an
 * owed confirmation), so that one thing replaced by another at the same count is a change that the
 * count alone cannot show.
 */

/**
 * The keys in `next` that `before` did not hold, in the order `next` holds them. Where either is
 * null there is no state to tell a change from (a first read, a read that failed, a connection that
 * changed), and nothing is new.
 */
export function newKeys(
  before: readonly string[] | null,
  next: readonly string[] | null
): readonly string[] {
  if (before === null || next === null) return []
  const known = new Set(before)
  return next.filter((key) => !known.has(key))
}
