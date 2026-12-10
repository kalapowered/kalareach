/**
 * The field a person types into rests on the keyboard's top edge, to within half a pixel, whatever
 * fractions of a pixel the heights above it add up to. An engine that keeps a scroll position in
 * whole pixels drops the fraction of the step it is given, so the area is stood in for here by one
 * that does, and by one that keeps fractions: the page has no layout of its own.
 */

import { afterEach, describe, expect, it, vi } from 'vitest'

import { holdOnEdge, liftFor, restOn, type Position } from '../../src/mobile/model/keyboard'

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

/**
 * A field that is `need` pixels of scroll from resting on the edge, in an area whose range is the
 * `extent` that the layout gives plus what is added under the field. A whole-pixel engine ends the range
 * at a whole pixel, so an extent that falls a fraction short of `need` leaves the field that fraction
 * under the edge at the most the area scrolls. `lifts` records every lift that is set.
 */
function stood(need: number, extent: number, whole: boolean): {
  field: HTMLElement
  area: HTMLElement
  lift: () => number
  setLift: (more: number) => void
  lifts: number[]
} {
  const area = document.createElement('div')
  const field = document.createElement('textarea')
  area.append(field)
  let added = 0
  let top = 0
  const most = (): number => (whole ? Math.floor(extent + added) : extent + added)
  Object.defineProperty(area, 'scrollTop', {
    configurable: true,
    get: () => top,
    set: (value: number) => {
      top = Math.min(most(), Math.max(0, whole ? Math.trunc(value) : value))
    }
  })
  vi.spyOn(field, 'getBoundingClientRect').mockImplementation(() => rectEndingAt(EDGE + need - top))
  const lifts: number[] = []
  return {
    field,
    area,
    lift: () => added,
    setLift: (more: number) => {
      added = more
      lifts.push(more)
    },
    lifts
  }
}

describe('the lift closes what the area has no scroll left for', () => {
  for (const fraction of [0.5625, 0.6, 0.75, 0.94, 0.99]) {
    it(`rests within half a pixel where the area ends a whole pixel short and the field lies ${String(fraction)} px under`, () => {
      const need = 150 + fraction
      const held = stood(need, 150, true)
      holdOnEdge(held.field, EDGE, held.area, { area: null, top: 0 }, 0, held.setLift)
      expect(Math.abs(held.field.getBoundingClientRect().bottom - EDGE)).toBeLessThanOrEqual(0.5)
      expect(held.lifts.length, 'the passes that added to the lift').toBeGreaterThan(0)
      expect(held.lift(), 'the lift that was added').toBeLessThan(2.5)
    })
  }

  it('rests on the edge where the area keeps fractions and its range ends short of the field', () => {
    const held = stood(150.5625, 150, false)
    holdOnEdge(held.field, EDGE, held.area, { area: null, top: 0 }, 0, held.setLift)
    expect(Math.abs(held.field.getBoundingClientRect().bottom - EDGE)).toBeLessThan(0.001)
  })

  it('adds nothing where a scroll brings the field to the edge', () => {
    const held = stood(150.5625, 400, true)
    holdOnEdge(held.field, EDGE, held.area, { area: null, top: 0 }, 0, held.setLift)
    expect(Math.abs(held.field.getBoundingClientRect().bottom - EDGE)).toBeLessThanOrEqual(0.5)
    expect(held.lifts).toEqual([])
  })

  it('adds nothing more when the field is worked out again where it rests', () => {
    const held = stood(150.75, 150, true)
    const moved: Position = { area: null, top: 0 }
    holdOnEdge(held.field, EDGE, held.area, moved, 0, held.setLift)
    const first = held.lift()
    const count = held.lifts.length
    holdOnEdge(held.field, EDGE, held.area, moved, first, held.setLift)
    expect(held.lifts.length, 'lifts set by the second run').toBe(count)
    expect(held.lift()).toBe(first)
  })

  it('stops after four passes where the field never comes to the edge', () => {
    // An area that never scrolls, under a field that no lift moves: the run ends, it does not go on for ever.
    const area = document.createElement('div')
    const field = document.createElement('textarea')
    area.append(field)
    Object.defineProperty(area, 'scrollTop', { configurable: true, get: () => 0, set: () => undefined })
    vi.spyOn(field, 'getBoundingClientRect').mockImplementation(() => rectEndingAt(EDGE + 20))
    const lifts: number[] = []
    holdOnEdge(field, EDGE, area, { area: null, top: 0 }, 0, (more) => {
      lifts.push(more)
    })
    expect(lifts).toEqual([20, 40, 60, 80])
  })
})

describe('the lift that is held under the field', () => {
  it('stays where the field lies within half a pixel of the edge', () => {
    expect(liftFor(0.5, 0)).toBeNull()
    expect(liftFor(-0.5, 3)).toBeNull()
    expect(liftFor(0, 2)).toBeNull()
  })

  it('grows by what lies over half a pixel under the edge', () => {
    expect(liftFor(0.5625, 0)).toBeCloseTo(0.5625, 6)
    expect(liftFor(0.9, 1)).toBeCloseTo(1.9, 6)
    expect(liftFor(12, 0)).toBe(12)
  })

  it('is taken back by what lies over half a pixel above the edge, and never goes below nothing', () => {
    expect(liftFor(-0.75, 2)).toBeCloseTo(1.25, 6)
    expect(liftFor(-4, 1)).toBe(0)
    expect(liftFor(-0.75, 0)).toBeNull()
  })
})
