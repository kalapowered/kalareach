/**
 * Keeping the field a person types into on the keyboard's top edge.
 *
 * The composer is lifted over a keyboard by padding that puts its field at the keyboard's top when
 * the session is laid out whole above it. Where the room above the keyboard cannot hold the
 * session's rows and its chrome (larger text, a phone on its side), the session is taller than the
 * room it has and the page scrolls; the platform's own scroll to the field is undone when the shell
 * goes with the visual viewport, so nothing else brings the field into view. The shell's scrolling
 * area is scrolled here by what the field is off its place by, by setting its position and never
 * by asking the field to scroll into view, which would pan the visual viewport again and have the
 * shell follow it. The composer's own scrolling is left alone: scrolling it would only move the
 * field up inside a box that clips it. Where the area has no scroll left, the room under the field
 * is added to, so that the field rests on the edge whatever heights, to a fraction of a pixel,
 * stand above it.
 */

/** How far, in pixels, a field may lie from its place before it is moved. */
const TOLERANCE = 0.5

/** Where an area was before it was first moved, so it can be put back when the keyboard goes. */
export interface Position {
  area: HTMLElement | null
  top: number
}

/**
 * Scrolls `area` until `field`'s bottom edge is at `visibleBottom`, as far as it scrolls either
 * way, and says how far the field still is from there: above zero while it lies under the keyboard,
 * below zero while there is a gap between it and the keyboard that no scrolling closes.
 *
 * The field's place depends on the fractions of every height above it, and an engine that keeps a
 * scroll position in whole pixels drops the fraction of the step it is given, so the field may be
 * left up to a pixel from the edge. Where more than the tolerance is left, one whole pixel the
 * nearer way puts the field within half a pixel of the edge, whatever stands above it.
 */
export function restOn(field: HTMLElement, visibleBottom: number, area: HTMLElement, moved: Position): number {
  let off = field.getBoundingClientRect().bottom - visibleBottom
  if (Math.abs(off) <= TOLERANCE) return off
  if (moved.area !== area) {
    moved.area = area
    moved.top = area.scrollTop
  }
  area.scrollTop += off
  off = field.getBoundingClientRect().bottom - visibleBottom
  if (Math.abs(off) > TOLERANCE && Math.abs(off) < 1) {
    area.scrollTop += Math.sign(off)
    off = field.getBoundingClientRect().bottom - visibleBottom
  }
  return off
}

/** How many times the field's rest is worked out in one go: a lift added in one pass may need a second to show. */
const PASSES = 4

/**
 * The lift to hold under the composer once `restOn` has left the field `off` from the keyboard's edge
 * while `more` is added already, or `null` where the field rests and the lift stays as it is.
 *
 * The scroll step of `restOn` closes what a whole-pixel engine drops from it, so what it leaves over
 * the tolerance is what the area has no scroll left for: the area's range is a whole number of pixels
 * and may end a fraction short of the field's place, whatever heights stand above the field. Room
 * added under the field is what lengthens that range, so the lift is the one thing that closes it.
 * The lift is taken back, never below nothing, where the field lies above the edge by more than the
 * tolerance.
 */
export function liftFor(off: number, more: number): number | null {
  if (Math.abs(off) <= TOLERANCE) return null
  const next = Math.max(0, more + off)
  return next === more ? null : next
}

/**
 * Rests `field` on the keyboard's top edge: scrolls `area`, and adds to the lift (`setLift` is given
 * the whole lift beyond the keyboard's own) where scrolling alone does not bring the field within the
 * tolerance of the edge.
 */
export function holdOnEdge(
  field: HTMLElement,
  visibleBottom: number,
  area: HTMLElement,
  moved: Position,
  more: number,
  setLift: (more: number) => void
): void {
  let lift = more
  for (let pass = 0; pass < PASSES; pass += 1) {
    const next = liftFor(restOn(field, visibleBottom, area, moved), lift)
    if (next === null) break
    lift = next
    setLift(lift)
  }
}

/** Puts the area moved by `restOn` back where it was. */
export function putBack(moved: Position): void {
  if (moved.area !== null) moved.area.scrollTop = moved.top
  moved.area = null
}
