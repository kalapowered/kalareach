/**
 * When two readings of an answer's rectangles are one place: no edge differs by more than the declared
 * tolerance. Reading noise stays inside it; a move of a pixel, or of as little as the pressed scale takes
 * off an edge of the shortest answer, goes outside it.
 */

import { describe, expect, it } from 'vitest'

import type { Frame } from '../../src/components/resting'
import { SAME_PLACE, samePlace } from '../../src/mobile/needs-you/room'

const answer: Frame = { left: 41, top: 705, right: 349, bottom: 758.7 }

/** The answer, with one edge moved. */
function moved(edge: keyof Frame, by: number): Frame {
  return { ...answer, [edge]: answer[edge] + by }
}

describe('the places that two readings of the rectangles name', () => {
  it('declares a quarter of a pixel', () => {
    expect(SAME_PLACE).toBe(0.25)
  })

  it('takes the same rectangles read twice as one place', () => {
    expect(samePlace([answer], [{ ...answer }])).toBe(true)
  })

  for (const edge of ['left', 'top', 'right', 'bottom'] as const) {
    it(`takes noise of a hundredth of a pixel on the ${edge} edge as no movement`, () => {
      expect(samePlace([answer], [moved(edge, 0.01)])).toBe(true)
      expect(samePlace([answer], [moved(edge, -0.01)])).toBe(true)
    })

    it(`takes a move of a pixel on the ${edge} edge as a movement`, () => {
      expect(samePlace([answer], [moved(edge, 1)])).toBe(false)
      expect(samePlace([answer], [moved(edge, -1)])).toBe(false)
    })

    it(`takes the 0.8 pixel that the pressed scale takes off the ${edge} edge of the shortest answer as a movement`, () => {
      expect(samePlace([answer], [moved(edge, 0.8)])).toBe(false)
      expect(samePlace([answer], [moved(edge, -0.8)])).toBe(false)
    })
  }

  it('takes a move of exactly the tolerance as still one place and a hair more as a movement', () => {
    expect(samePlace([answer], [moved('top', SAME_PLACE)])).toBe(true)
    expect(samePlace([answer], [moved('top', SAME_PLACE + 0.01)])).toBe(false)
  })

  it('takes a move of any one of several rectangles as a movement', () => {
    const sentence: Frame = { left: 41, top: 640, right: 349, bottom: 690 }
    expect(samePlace([answer, sentence], [answer, { ...sentence, top: sentence.top + 1 }])).toBe(false)
    expect(samePlace([answer, sentence], [answer, { ...sentence }])).toBe(true)
  })

  it('takes a change in how many rectangles stand as a movement', () => {
    expect(samePlace([answer], [answer, answer])).toBe(false)
    expect(samePlace([answer, answer], [answer])).toBe(false)
  })
})
