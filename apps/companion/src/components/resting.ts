/**
 * The place of a control at the size it has at rest, in the frame that `getBoundingClientRect` reports. A
 * control that is pressed is drawn a little smaller about its centre (its own pressed look), so its drawn
 * rectangle is not where it stands: whatever asks where a control is, or whether a finger is inside it,
 * asks here.
 */

/** A rectangle by its four edges. */
export interface Frame {
  readonly left: number
  readonly top: number
  readonly right: number
  readonly bottom: number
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
