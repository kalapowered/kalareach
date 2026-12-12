/** Visible controls split the space below the session bar into horizontal bands. */
export const sessionTargets =
  'button, input, textarea, select, summary, label[for], a[href], [tabindex="0"], [role="button"], [role="switch"], [role="tab"], [contenteditable="true"], .ms-tray-grab, .m-terminal'

type Band = { top: number; bottom: number }

export function noticeRoom(session: Element, card: DOMRect, start: number, end: number): Band[] {
  const occupied: Band[] = []
  const clips = new Map<Element, { x: boolean; y: boolean; box: DOMRect }>()
  for (const control of session.querySelectorAll(sessionTargets)) {
    if (control.closest('[inert], [hidden], .visually-hidden, .ms-switch-room') !== null) continue
    const style = getComputedStyle(control)
    if (style.visibility !== 'visible' || style.pointerEvents === 'none') continue
    const box = control.getBoundingClientRect()
    let top = Math.max(start, box.top)
    let bottom = Math.min(end, box.bottom)
    let left = Math.max(card.left, box.left)
    let right = Math.min(card.right, box.right)
    // A sticky tab can have just a strip left in the scroller. That strip still takes input.
    for (let parent = control.parentElement; parent !== null && top < bottom && left < right; parent = parent.parentElement) {
      let clip = clips.get(parent)
      if (clip === undefined) {
        const css = getComputedStyle(parent)
        clip = { x: css.overflowX !== 'visible', y: css.overflowY !== 'visible', box: parent.getBoundingClientRect() }
        clips.set(parent, clip)
      }
      if (clip.x) {
        left = Math.max(left, clip.box.left)
        right = Math.min(right, clip.box.right)
      }
      if (clip.y) {
        top = Math.max(top, clip.box.top)
        bottom = Math.min(bottom, clip.box.bottom)
      }
      if (parent.classList.contains('m-main')) break
    }
    if (top < bottom && left < right) occupied.push({ top, bottom })
  }

  const free: Band[] = []
  let top = start
  for (const box of occupied.sort((a, b) => a.top - b.top)) {
    if (box.top > top) free.push({ top, bottom: box.top })
    top = Math.max(top, box.bottom)
  }
  if (end > top) free.push({ top, bottom: end })
  return free
}

/** A receipt stays next to its file. Other notices can move above a tool. */
export function fullNoticeRoom(free: readonly Band[], foot: number, gap: number, anchored: boolean): Band | null {
  let best: Band | null = null
  for (const band of free) {
    const bottom = Math.min(foot, band.bottom - gap)
    if (bottom <= band.top || (anchored && bottom < foot)) continue
    if (best === null || bottom - band.top > best.bottom - best.top) best = { top: band.top, bottom }
  }
  return best
}
