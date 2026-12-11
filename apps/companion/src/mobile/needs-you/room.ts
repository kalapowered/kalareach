/**
 * What of the screen a person sees, measured in CSS pixels in the frame that `getBoundingClientRect`
 * reports. The sheet reads it for two things: whether the block that commits fits the room (`fitRoom`),
 * and, when a press begins, whether what the press needs is whole in the room (`seenRoom`).
 */

import type { Frame } from '../../components/resting'

/** How far a rectangle may lie outside the room and still be whole, in pixels: what rounding leaves. */
export const TOLERANCE = 1

/**
 * How far an edge may differ between two readings of the same rectangle and still be the same place, in
 * pixels. A reading of an unmoved rectangle is not exact: edges come as single-precision numbers, and the
 * division of a control's own scale (see `frameOfElement`) works from a transform that the page prints to
 * six digits; together they stay far under a hundredth of a pixel. A quarter of a pixel is far above that
 * noise, so noise never reads as movement. It is also under a pixel, and under the 0.8 pixel that the
 * pressed scale takes off each edge of the shortest answer, so a layout that moves or resizes an answer by
 * as little as that is still seen.
 */
export const SAME_PLACE = 0.25

function intersect(a: Frame, b: Frame): Frame {
  return {
    left: Math.max(a.left, b.left),
    top: Math.max(a.top, b.top),
    right: Math.min(a.right, b.right),
    bottom: Math.min(a.bottom, b.bottom)
  }
}

/**
 * The visual viewport, at its own offsets: a platform can pan it inside the layout viewport, so its
 * edges are never taken from zero. Where a page has none, the layout viewport.
 */
function visualViewportFrame(): Frame {
  const viewport = window.visualViewport
  if (!viewport) {
    return { left: 0, top: 0, right: window.innerWidth, bottom: window.innerHeight }
  }
  return {
    left: viewport.offsetLeft,
    top: viewport.offsetTop,
    right: viewport.offsetLeft + viewport.width,
    bottom: viewport.offsetTop + viewport.height
  }
}

/**
 * The part of the layout viewport above the keyboard's strip, as the shell measures it: the shell writes
 * what the keyboard takes (`--keyboard`) and how far the platform has panned the page (`--pan`) on the
 * document, and the sheet rests on the strip's top edge by their difference. A keyboard that covers the
 * page with no change of the visual viewport is caught here, a measure that is late or wrong by the
 * visual viewport; and since the room is an intersection, a keyboard that both report is taken off once.
 */
function aboveKeyboardFrame(): Frame {
  const style = getComputedStyle(document.documentElement)
  const taken = Number.parseFloat(style.getPropertyValue('--keyboard')) || 0
  const panned = Number.parseFloat(style.getPropertyValue('--pan')) || 0
  return { left: 0, top: 0, right: window.innerWidth, bottom: window.innerHeight - Math.max(0, taken - panned) }
}

/**
 * Android reports visibility even with no overlap. Else the shell measures a keyboard or the visual viewport
 * ends above the layout viewport's lower edge. A page that is zoomed in has a smaller visual viewport,
 * which is no keyboard.
 */
export function keyboardTakesRoom(): boolean {
  if (document.documentElement.hasAttribute('data-native-ime')) return true
  const viewport = window.visualViewport
  const zoomed = viewport !== null && viewport !== undefined && viewport.scale > 1
  const seen = zoomed ? window.innerHeight : visualViewportFrame().bottom
  return Math.min(seen, aboveKeyboardFrame().bottom) < window.innerHeight - TOLERANCE
}

/** Whether an element clips what it holds: it scrolls, or it hides what lies outside it. */
function clips(element: Element): boolean {
  const style = getComputedStyle(element)
  return [style.overflowX, style.overflowY].some((each) => each !== 'visible')
}

/** The inner edge of an element that clips: its padding box, where its own border does not clip. */
function innerClip(element: Element): Frame {
  const outer = element.getBoundingClientRect()
  const left = outer.left + element.clientLeft
  const top = outer.top + element.clientTop
  return { left, top, right: left + element.clientWidth, bottom: top + element.clientHeight }
}

/**
 * The room in which a person sees `element`: the intersection of the visual viewport, the part of the
 * layout viewport above the keyboard's strip, the sheet's own inner clip, and the inner clip of every
 * box between the element and the sheet that scrolls or hides what overflows it.
 */
export function seenRoom(element: Element): Frame {
  let room = intersect(visualViewportFrame(), aboveKeyboardFrame())
  for (let up = element.parentElement; up !== null; up = up.parentElement) {
    if (clips(up)) room = intersect(room, innerClip(up))
    if (up.classList.contains('sheet')) break
  }
  return room
}

/** Whether two readings of the same rectangles are one place: no edge differs by more than `SAME_PLACE`. */
export function samePlace(a: readonly Frame[], b: readonly Frame[]): boolean {
  return (
    a.length === b.length &&
    a.every((was, at) => {
      const now = b[at]
      return (
        now !== undefined &&
        Math.abs(was.left - now.left) <= SAME_PLACE &&
        Math.abs(was.top - now.top) <= SAME_PLACE &&
        Math.abs(was.right - now.right) <= SAME_PLACE &&
        Math.abs(was.bottom - now.bottom) <= SAME_PLACE
      )
    })
  )
}

/** Whether a rectangle has room: it is not empty, and no edge lies outside the room by more than the tolerance. */
export function isWhole(rect: Frame, room: Frame): boolean {
  return (
    rect.right - rect.left > 0 &&
    rect.bottom - rect.top > 0 &&
    rect.left >= room.left - TOLERANCE &&
    rect.top >= room.top - TOLERANCE &&
    rect.right <= room.right + TOLERANCE &&
    rect.bottom <= room.bottom + TOLERANCE
  )
}

/**
 * The room in which `part` is seen, given the room of the sheet and the block that commits. The block sticks
 * over the lower part of the sheet's scroll where it fits, and what goes by under it is out of sight though
 * the sheet's own rectangle holds it. So a part of the block has the room whole, and every other part has the
 * room less what the block covers: the lines of a host, its registrable domain among them, are seen only
 * above the block. This is the one area of such a part: a press judges it at its start and at its release,
 * the scroll that brings the part into view aims at it, and the fit of the block reserves the same height.
 */
export function roomOfPart(part: Element, room: Frame, block: Element | null): Frame {
  if (block === null || block.contains(part)) return room
  return { ...room, bottom: Math.min(room.bottom, block.getBoundingClientRect().top) }
}

/** Whether the document has a layout to measure: a page with none (a test page) has no room to read. */
export function hasLayout(): boolean {
  return window.innerWidth > 0 && document.documentElement.getBoundingClientRect().width > 0
}

/**
 * The height that the sheet may take at rest, whatever it is drawn at now: the height that its style
 * allows (it follows the keyboard's measure) and the height of the visual viewport. The sheet's motion
 * moves its rectangle but never this.
 */
export function fitRoom(sheet: HTMLElement): number {
  const cap = Number.parseFloat(getComputedStyle(sheet).maxHeight)
  const viewport = window.visualViewport
  const seen = viewport ? viewport.height : window.innerHeight
  return Number.isFinite(cap) ? Math.min(cap, seen) : seen
}
