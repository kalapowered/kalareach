/**
 * Whether the row of agent starts has room beside the terminal. The terminal's room comes first: the
 * row is an offer, and where a keyboard stands over the page or the window is a phone's made short,
 * it gives way when the terminal with the row would keep fewer rows than it must.
 */

/**
 * The rows the terminal keeps at the least where the row of agent starts is weighed against it: the
 * rows it has with a keyboard up on the narrowest phone, the statement line included.
 */
export const LEAST_ROWS = 7

/** What the weighing reads. */
export interface RowWeight {
  /** The terminal's rows now. */
  readonly rows: number
  /** Whether the row of agent starts stands now. */
  readonly standing: boolean
  /** The rows of the terminal that the row of agent starts takes where it stands. */
  readonly taken: number
}

/**
 * Whether the row gives way. The answer comes from the room the terminal has without the row, and
 * the row's own height, never from the room with it: with the row standing its rows are given back
 * first, so a standing row and a gone one are weighed alike and the answer does not turn with the
 * row's coming and going.
 */
export function rowGivesWay({ rows, standing, taken }: RowWeight): boolean {
  const without = standing ? rows + taken : rows
  return without - taken < LEAST_ROWS
}
