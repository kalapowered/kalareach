/**
 * What of the screen a person sees, measured in CSS pixels in the frame that `getBoundingClientRect`
 * reports. The sheet reads it for two things: whether the block that commits fits the room (`fitRoom`),
 * and, when a press begins, whether what the press needs is whole in the room (`seenRoom`).
 */

/** A rectangle by its four edges. */
export interface Frame {
  readonly left: number
  readonly top: number
  readonly right: number
  readonly bottom: number
}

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
 * Whether a keyboard takes the lower part of the screen: the shell measures one, or the visual viewport
 * ends above the layout viewport's lower edge. A page that is zoomed in has a smaller visual viewport,
 * which is no keyboard.
 */
export function keyboardTakesRoom(): boolean {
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

/** The scale that an element's own transform gives it: a pressed control shrinks about its centre. */
function ownScaleOf(element: Element): { readonly x: number; readonly y: number } {
  if (typeof DOMMatrixReadOnly === 'undefined') return { x: 1, y: 1 }
  const { a, d } = new DOMMatrixReadOnly(getComputedStyle(element).transform)
  return { x: a > 0 ? a : 1, y: d > 0 ? d : 1 }
}

/**
 * The rectangle of an element, as a frame. A control that is pressed shrinks about its centre (its own
 * pressed look), so the frame is the one it has at rest: the press itself is never a movement of what
 * the press needs, and a finger that holds a press for a tap's length is not refused for it.
 */
export function frameOfElement(element: Element): Frame {
  const rect = element.getBoundingClientRect()
  const scale = ownScaleOf(element)
  if (scale.x === 1 && scale.y === 1) return { left: rect.left, top: rect.top, right: rect.right, bottom: rect.bottom }
  const centreX = (rect.left + rect.right) / 2
  const centreY = (rect.top + rect.bottom) / 2
  const halfWidth = rect.width / scale.x / 2
  const halfHeight = rect.height / scale.y / 2
  return { left: centreX - halfWidth, top: centreY - halfHeight, right: centreX + halfWidth, bottom: centreY + halfHeight }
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
