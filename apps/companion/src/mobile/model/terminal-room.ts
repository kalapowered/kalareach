/**
 * The room the program's screen has, and the rules that go with it: how many rows fit, the floor
 * below which the session's body scrolls instead of the screen shrinking, where the body rests so
 * that the program's last row stays in view, and how many keys of the key row stand whole.
 */

/** The fewest rows the program's screen keeps; below them the session's body scrolls. */
export const FLOOR_ROWS = 4

/** How many whole rows of `pitch` fit in `room`, once the grid's own padding is taken: zero where nothing is known. */
export function rowsThatFit(room: number, pitch: number, padding: number): number {
  if (!Number.isFinite(room) || !Number.isFinite(pitch) || pitch <= 0) return 0
  return Math.max(0, Math.floor((room - padding) / pitch))
}

/**
 * Whether `told` is the size that fits `room`: that many rows take no more than the room (a pixel of
 * rounding allowed) and one more row would not fit.
 */
export function toldFits(told: number, room: number, pitch: number, padding: number): boolean {
  const takes = (rows: number): number => rows * pitch + padding
  return takes(told) <= room + 1 && takes(told + 1) > room
}

/** What a view has of the body's height, and how far the body must scroll for the rest. */
export interface BodyRoom {
  /** The height the view takes: what is left, and never less than its floor. */
  readonly view: number
  /** How far the body scrolls: what the floor takes beyond what is left. */
  readonly scroll: number
}

/** The view's height from what is left of the body once the rows above it are taken, and its floor. */
export function bodyRoom(left: number, floor: number): BodyRoom {
  const room = Math.max(0, left)
  return { view: Math.max(room, floor), scroll: Math.max(0, floor - room) }
}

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
