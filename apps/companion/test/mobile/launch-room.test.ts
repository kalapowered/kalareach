/**
 * Whether the row of agent starts gives way to the terminal's room: always while a keyboard stands,
 * and with none only where the terminal's room is short, and that its answer does not turn with its
 * own coming and going.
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

  /** Ten drawings in a row with no keyboard up: each weighs the room the last one left, then draws as the answer says. */
  const answers = (room: number): boolean[] => {
    let standing = true
    return Array.from({ length: DRAWINGS }, () => {
      const gives = rowGivesWay({
        keyboardUp: false,
        standing,
        room: { rows: shown(room, standing), taken: TAKEN }
      })
      standing = !gives
      return gives
    })
  }

  it('is absent while a keyboard stands, standing or gone, at any room, even one that fits the terminal with the row', () => {
    for (const rows of [FLOOR, LEAST_ROWS, LEAST_ROWS + 3, 30]) {
      for (const standing of [true, false]) {
        expect(rowGivesWay({ keyboardUp: true, standing, room: { rows, taken: TAKEN } }), `${String(rows)} rows`).toBe(true)
      }
    }
  })

  it('is absent while a keyboard stands where the room is not measured', () => {
    expect(rowGivesWay({ keyboardUp: true, standing: true, room: null })).toBe(true)
    expect(rowGivesWay({ keyboardUp: true, standing: false, room: null })).toBe(true)
  })

  it('stays with no keyboard where the room is not measured', () => {
    expect(rowGivesWay({ keyboardUp: false, standing: true, room: null })).toBe(false)
    expect(rowGivesWay({ keyboardUp: false, standing: false, room: null })).toBe(false)
  })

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
    const weigh = (rows: number, standing: boolean): boolean =>
      rowGivesWay({ keyboardUp: false, standing, room: { rows, taken: TAKEN } })
    expect(weigh(room - TAKEN, true)).toBe(false)
    expect(weigh(room, false)).toBe(false)
    expect(weigh(room - 0.1 - TAKEN, true)).toBe(true)
    expect(weigh(room - 0.1, false)).toBe(true)
  })
})
