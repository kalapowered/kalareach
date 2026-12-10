/**
 * Whether the row of agent starts gives way to the terminal's room, and that its answer does not turn
 * with its own coming and going.
 */

import { describe, expect, it } from 'vitest'

import { LEAST_ROWS, rowGivesWay } from '../../src/mobile/session/launch-room'

describe('whether the row of agent starts gives way to the terminal', () => {
  /** The rows of the terminal that the row takes where it stands. */
  const TAKEN = 2.5
  /** The rows the terminal never has less than, however little room there is. */
  const FLOOR = 4
  const DRAWINGS = 10

  /** The rows the terminal shows when the room beside everything else is `room` rows, with the row or without it. */
  const shown = (room: number, standing: boolean): number => Math.max(FLOOR, standing ? room - TAKEN : room)

  /** Ten drawings in a row: each weighs the room the last one left, then draws as the answer says. */
  const answers = (room: number): boolean[] => {
    let standing = true
    return Array.from({ length: DRAWINGS }, () => {
      const gives = rowGivesWay({ rows: shown(room, standing), standing, taken: TAKEN })
      standing = !gives
      return gives
    })
  }

  it('is absent on ten drawings in a row where the room fits the terminal alone but not the terminal with the row', () => {
    expect(answers(LEAST_ROWS + 1)).toEqual(Array.from({ length: DRAWINGS }, () => true))
  })

  it('stands on ten drawings in a row where the room fits the terminal with the row', () => {
    expect(answers(LEAST_ROWS + 3)).toEqual(Array.from({ length: DRAWINGS }, () => false))
  })

  it('is absent on ten drawings in a row where the terminal sits at its floor', () => {
    expect(answers(FLOOR)).toEqual(Array.from({ length: DRAWINGS }, () => true))
  })

  it('gives the same answer for a standing row and a gone one at the room where the terminal keeps its least rows', () => {
    const room = LEAST_ROWS + TAKEN
    expect(rowGivesWay({ rows: room - TAKEN, standing: true, taken: TAKEN })).toBe(false)
    expect(rowGivesWay({ rows: room, standing: false, taken: TAKEN })).toBe(false)
    expect(rowGivesWay({ rows: room - 0.1 - TAKEN, standing: true, taken: TAKEN })).toBe(true)
    expect(rowGivesWay({ rows: room - 0.1, standing: false, taken: TAKEN })).toBe(true)
  })
})
