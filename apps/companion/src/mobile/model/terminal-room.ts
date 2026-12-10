/**
 * The room the program's screen has, and the rules that go with it: where the body rests so that
 * the program's last row stays in view, and how many keys of the key row stand whole.
 */

/** The fewest rows the program's screen keeps; below them the session's body scrolls. */
export const FLOOR_ROWS = 4

/**
 * Where a body that scrolls rests so that its end, where the program's cursor row is, stays in view:
 * the scroll position to set, or null where it already is there or where nothing scrolls.
 */
export function endRest(client: number, scrollHeight: number, scrollTop: number): number | null {
  const end = Math.max(0, scrollHeight - client)
  return end === 0 || Math.abs(end - scrollTop) < 0.5 ? null : end
}

/**
 * How many keys stand whole in a row `width` wide when the row's fixed controls take `fixed`, each key
 * is `key` wide and `gap` apart.
 */
export function keysInView(width: number, fixed: number, key: number, gap = 0): number {
  if (key <= 0) return 0
  return Math.max(0, Math.floor((width - fixed + gap) / (key + gap)))
}
