/**
 * Whether the row of agent starts has room beside the terminal. The terminal's room comes first: the
 * row is an offer. While a software keyboard stands it is not drawn, on every phone: a person who
 * types has the keyboard, and the terminal keeps the room. With no keyboard it gives way only where
 * the window is a phone's made short and the terminal with the row would keep fewer rows than it must.
 */

/**
 * The rows the terminal keeps at the least where the row of agent starts is weighed against it with
 * no keyboard up: the rows it has with a keyboard up on the narrowest phone, the statement line
 * included.
 */
export const LEAST_ROWS = 7

/** The terminal's room as it stands, in rows. */
export interface RowRoom {
  /** The terminal's rows now. */
  readonly rows: number
  /** The rows of the terminal that the row of agent starts takes where it stands. */
  readonly taken: number
}

/** What the weighing reads. */
export interface RowWeight {
  /** Whether a software keyboard stands over the page. */
  readonly keyboardUp: boolean
  /** Whether the row of agent starts stands now. */
  readonly standing: boolean
  /** The terminal's room, or nothing where it is not measured: the row then stays. */
  readonly room: RowRoom | null
}

/**
 * Whether the row gives way. While a keyboard stands it does, whatever the room. With none, the answer
 * comes from the room the terminal has without the row and from the row's own height, never from the
 * room with it: with the row standing its rows are given back first, so a standing row and a gone one
 * are weighed alike and the answer does not turn with the row's coming and going.
 */
export function rowGivesWay({ keyboardUp, standing, room }: RowWeight): boolean {
  if (keyboardUp) return true
  if (room === null) return false
  const without = standing ? room.rows + room.taken : room.rows
  return without - room.taken < LEAST_ROWS
}
