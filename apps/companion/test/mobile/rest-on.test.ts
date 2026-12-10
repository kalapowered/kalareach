/**
 * The field a person types into rests on the keyboard's top edge, to within half a pixel, whatever
 * fractions of a pixel the heights above it add up to. An engine that keeps a scroll position in
 * whole pixels drops the fraction of the step it is given, so the area is stood in for here by one
 * that does, and by one that keeps fractions: the page has no layout of its own.
 */

import { afterEach, describe, expect, it, vi } from 'vitest'

import { restOn, type Position } from '../../src/mobile/model/keyboard'

afterEach(() => {
  vi.restoreAllMocks()
})

/** Where the keyboard's top edge is. */
const EDGE = 308
/** Where the area is scrolled to before the field is brought to the edge. */
const START = 100
/** The most the area scrolls. */
const MOST = 200

/** A rectangle whose bottom is `bottom`, as a field's box on a phone. */
function rectEndingAt(bottom: number): DOMRect {
  return {
    left: 12,
    top: bottom - 98,
    right: 308,
    bottom,
    width: 296,
    height: 98,
    x: 12,
    y: bottom - 98,
    toJSON: () => ({})
  }
}

/**
 * A field whose foot lies `fraction` of a pixel under the edge while the area is at `at`, in an area
 * that scrolls to `MOST` at the most, in whole pixels where `whole` says so (a step of 0.5625 is then
 * no step at all).
 */
function stand(fraction: number, whole: boolean, at = START): { field: HTMLElement; area: HTMLElement } {
  const area = document.createElement('div')
  const field = document.createElement('textarea')
  area.append(field)
  let top = at
  Object.defineProperty(area, 'scrollTop', {
    configurable: true,
    get: () => top,
    set: (value: number) => {
      top = Math.min(MOST, Math.max(0, whole ? Math.trunc(value) : value))
    }
  })
  vi.spyOn(field, 'getBoundingClientRect').mockImplementation(() => rectEndingAt(EDGE + fraction + at - top))
  return { field, area }
}

describe('the field rests on the keyboard edge whatever fractions stand above it', () => {
  for (const fraction of [0.3, 0.5, 0.5625, 0.75, 0.94, 0.99]) {
    it(`rests within half a pixel where the engine scrolls in whole pixels and the field lies ${String(fraction)} px under`, () => {
      const { field, area } = stand(fraction, true)
      const off = restOn(field, EDGE, area, { area: null, top: 0 })
      expect(Math.abs(off)).toBeLessThanOrEqual(0.5)
      expect(field.getBoundingClientRect().bottom - EDGE).toBeCloseTo(off, 6)
    })
  }

  for (const fraction of [0.5625, 0.75, 0.94, 0.99]) {
    it(`rests on the edge where the engine keeps fractions and the field lies ${String(fraction)} px under`, () => {
      const { field, area } = stand(fraction, false)
      const off = restOn(field, EDGE, area, { area: null, top: 0 })
      expect(Math.abs(off)).toBeLessThan(0.001)
    })
  }

  it('rests within half a pixel where the field lies above the edge by part of a pixel in a whole-pixel engine', () => {
    const { field, area } = stand(-0.75, true)
    const off = restOn(field, EDGE, area, { area: null, top: 0 })
    expect(Math.abs(off)).toBeLessThanOrEqual(0.5)
  })

  it('leaves the field where it is where the area has no scroll left, and keeps where the area was first moved from', () => {
    const { field, area } = stand(0.9, true, MOST)
    const moved: Position = { area: null, top: 0 }
    const off = restOn(field, EDGE, area, moved)
    expect(off).toBeCloseTo(0.9, 6)
    expect(area.scrollTop).toBe(MOST)
    expect(moved).toEqual({ area, top: MOST })
  })
})
