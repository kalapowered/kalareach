/**
 * Whether the row of agent starts gives way to the terminal's room: always while a keyboard stands
 * or the session is in its low-room state, and with neither only where the terminal's room is short,
 * and that its answer does not turn with its own coming and going, at the heights of real phones that
 * no binary number holds exactly.
 */

import { describe, expect, it } from 'vitest'

import { LEAST_ROWS, rowGivesWay } from '../../src/mobile/session/launch-room'

describe('whether the row of agent starts gives way to the terminal', () => {
  /**
   * Three phones' heights in pixels: one terminal row and what the row of agent starts takes (its own
   * height and the gap that follows). None of them is exactly a binary fraction, and the last takes
   * 2.7 rows, where a count of rows added to and taken from 7 comes out under 7.
   */
  const PHONES = [
    { name: 'one with rows of 17.1 px', rowHeight: 17.1, taken: 46.1 },
    { name: 'one with rows of 15.4 px', rowHeight: 15.4, taken: 52.7 },
    { name: 'one whose row takes 2.7 terminal rows', rowHeight: 17, taken: 2.7 * 17 }
  ] as const
  type Phone = (typeof PHONES)[number]
  const DRAWINGS = 10

  /** The pane's height at the least: four rows and the grid's padding and border. */
  const floorOf = (phone: Phone): number => 4 * phone.rowHeight + 19

  /** The height beside everything else at which the terminal with the row keeps exactly `LEAST_ROWS` rows. */
  const limitOf = (phone: Phone): number => LEAST_ROWS * phone.rowHeight + phone.taken

  /**
   * The pane as the layout draws it where the room beside everything else is `without` pixels with the
   * row gone: with the row standing it gives up the row's take, and never goes under its floor.
   */
  const drawn = (without: number, phone: Phone, standing: boolean): number =>
    standing ? Math.max(floorOf(phone), without - phone.taken) : without

  const weigh = (without: number, phone: Phone, standing: boolean): boolean =>
    rowGivesWay({
      keyboardUp: false,
      lowRoom: false,
      standing,
      room: { pane: drawn(without, phone, standing), taken: phone.taken, rowHeight: phone.rowHeight }
    })

  /** Ten drawings in a row with no keyboard up: each weighs the room the last one left, then draws as the answer says. */
  const answers = (without: number, phone: Phone, firstStanding: boolean): boolean[] => {
    let standing = firstStanding
    return Array.from({ length: DRAWINGS }, () => {
      const gives = weigh(without, phone, standing)
      standing = !gives
      return gives
    })
  }

  it('is absent while a keyboard stands, standing or gone, at any room, even one that fits the terminal with the row', () => {
    for (const phone of PHONES) {
      for (const pane of [floorOf(phone), LEAST_ROWS * phone.rowHeight, limitOf(phone), 30 * phone.rowHeight]) {
        for (const standing of [true, false]) {
          expect(
            rowGivesWay({
              keyboardUp: true,
              lowRoom: false,
              standing,
              room: { pane, taken: phone.taken, rowHeight: phone.rowHeight }
            }),
            `${phone.name}, ${String(pane)} px`
          ).toBe(true)
        }
      }
    }
  })

  it('is absent while a keyboard stands where the room is not measured', () => {
    expect(rowGivesWay({ keyboardUp: true, lowRoom: false, standing: true, room: null })).toBe(true)
    expect(rowGivesWay({ keyboardUp: true, lowRoom: false, standing: false, room: null })).toBe(true)
  })

  it('is absent in the session’s low-room state, standing or gone, at any room and where the room is not measured', () => {
    for (const phone of PHONES) {
      for (const pane of [floorOf(phone), limitOf(phone), 30 * phone.rowHeight]) {
        for (const standing of [true, false]) {
          expect(
            rowGivesWay({
              keyboardUp: false,
              lowRoom: true,
              standing,
              room: { pane, taken: phone.taken, rowHeight: phone.rowHeight }
            }),
            `${phone.name}, ${String(pane)} px`
          ).toBe(true)
        }
      }
    }
    expect(rowGivesWay({ keyboardUp: false, lowRoom: true, standing: true, room: null })).toBe(true)
    expect(rowGivesWay({ keyboardUp: false, lowRoom: true, standing: false, room: null })).toBe(true)
  })

  it('stays with no keyboard and room enough where the room is not measured', () => {
    expect(rowGivesWay({ keyboardUp: false, lowRoom: false, standing: true, room: null })).toBe(false)
    expect(rowGivesWay({ keyboardUp: false, lowRoom: false, standing: false, room: null })).toBe(false)
  })

  it('stays at the limit itself, the row standing or gone: the terminal keeps exactly its least rows', () => {
    for (const phone of PHONES) {
      for (const standing of [true, false]) {
        expect(weigh(limitOf(phone), phone, standing), `${phone.name}, standing ${String(standing)}`).toBe(false)
      }
    }
  })

  it('stays one pixel above the limit and gives way one pixel under it, the row standing or gone', () => {
    for (const phone of PHONES) {
      for (const standing of [true, false]) {
        expect(weigh(limitOf(phone) + 1, phone, standing), `${phone.name}, one above, standing ${String(standing)}`).toBe(
          false
        )
        expect(weigh(limitOf(phone) - 1, phone, standing), `${phone.name}, one under, standing ${String(standing)}`).toBe(
          true
        )
      }
    }
  })

  it('gives way for the least step the layout measures under the limit, and stays for what a sum leaves over', () => {
    for (const phone of PHONES) {
      for (const standing of [true, false]) {
        expect(weigh(limitOf(phone) - 1 / 64, phone, standing), `${phone.name}, a 64th under`).toBe(true)
        expect(weigh(limitOf(phone) - 1e-9, phone, standing), `${phone.name}, a billionth under`).toBe(false)
        expect(weigh(limitOf(phone) + 1e-9, phone, standing), `${phone.name}, a billionth over`).toBe(false)
      }
    }
  })

  it('gives the same answer for a standing row and a gone one at every height from 20 px under the limit to 20 px over it', () => {
    for (const phone of PHONES) {
      for (let step = -80; step <= 80; step += 1) {
        const without = limitOf(phone) + step / 4
        expect(weigh(without, phone, true), `${phone.name}, ${String(step / 4)} px from the limit`).toBe(
          weigh(without, phone, false)
        )
        expect(weigh(without, phone, false), `${phone.name}, ${String(step / 4)} px from the limit`).toBe(step < 0)
      }
    }
  })

  it('gives one answer on ten drawings in a row, from a standing row or from a gone one, at every height around the limit', () => {
    for (const phone of PHONES) {
      for (let step = -80; step <= 80; step += 1) {
        const expected = Array.from({ length: DRAWINGS }, () => step < 0)
        for (const firstStanding of [true, false]) {
          expect(
            answers(limitOf(phone) + step / 4, phone, firstStanding),
            `${phone.name}, ${String(step / 4)} px from the limit, first standing ${String(firstStanding)}`
          ).toEqual(expected)
        }
      }
    }
  })

  it('gives way on ten drawings in a row where the pane sits at its floor', () => {
    for (const phone of PHONES) {
      for (const firstStanding of [true, false]) {
        expect(answers(floorOf(phone), phone, firstStanding)).toEqual(Array.from({ length: DRAWINGS }, () => true))
      }
    }
  })
})
