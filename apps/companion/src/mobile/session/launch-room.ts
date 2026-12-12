/**
 * Whether the row of agent starts has room beside the terminal. The terminal's room comes first: the
 * row is an offer, and the first part of the foot to go. While a software keyboard stands it is not
 * drawn, on every phone: a person who types has the keyboard, and the terminal keeps the room. Where
 * the session is in its low-room state, with no keyboard over it, it is not drawn either, before any
 * control of the composer gives way. With neither it gives way only where the window is a phone's
 * made short and the terminal with the row would keep fewer rows than it must.
 *
 * The low-room state is the composer's (too low for the whole composer, counted in lines of its field's
 * text). A shell at its prompt that the host serves no conversation has no composer field, so it has no
 * low-room state at any size; the row of agent starts is what a person came to that screen for. With no
 * keyboard it stays there while the terminal keeps its floor, and the cases hold that both agents are
 * reached at the largest text at 320 by 568; with a keyboard up it gives way; in a short window this
 * file's own measure weighs it.
 */

/**
 * The rows the terminal keeps at the least where the row of agent starts is weighed against it with
 * no keyboard up: the rows it has with a keyboard up on the narrowest phone, the statement line
 * included.
 */
export const LEAST_ROWS = 7

/**
 * Two heights that differ by less than this are one height. The layout measures in 64ths of a pixel,
 * so a real shortfall is at least twice this, and what a sum of fractions leaves over is far below it.
 */
const SAME_HEIGHT = 1 / 128

/** The terminal's room as it stands, in pixels, as the layout measures it. */
export interface RowRoom {
  /** The height of the terminal's pane as it is drawn now: with the row where it stands, without it where it is gone. */
  readonly pane: number
  /** What the row takes of the pane's height where it stands: its own height and the gap that follows it. */
  readonly taken: number
  /** The height of one terminal row. */
  readonly rowHeight: number
}

/** What the weighing reads. */
export interface RowWeight {
  /** Whether a software keyboard stands over the page. */
  readonly keyboardUp: boolean
  /** Whether the session is in its low-room state: the window is too low, with no keyboard over it, for the whole composer. */
  readonly lowRoom: boolean
  /** Whether the row of agent starts stands now. */
  readonly standing: boolean
  /** The terminal's room, or nothing where it is not measured: the row then stays. */
  readonly room: RowRoom | null
}

/**
 * Whether the row gives way. While a keyboard stands, or the session is in its low-room state, it
 * does, whatever the room. With neither, the terminal keeps `LEAST_ROWS` rows with the row, or the
 * row gives way.
 *
 * The room the terminal keeps with the row is one height for one layout, whether the row is drawn or
 * not. Where the row stands, the pane has that height already. Where it is gone, the pane has the
 * row's room as well, and the row's take comes off once. No rows are counted and given back, and no
 * height is added to the pane to be taken off again: each answer is one comparison of heights in
 * pixels, so a standing row and a gone one are weighed alike and the answer does not turn with the
 * row's coming and going.
 */
export function rowGivesWay({ keyboardUp, lowRoom, standing, room }: RowWeight): boolean {
  if (keyboardUp || lowRoom) return true
  if (room === null) return false
  const kept = standing ? room.pane : room.pane - room.taken
  return kept < LEAST_ROWS * room.rowHeight - SAME_HEIGHT
}
