/**
 * The notices above a session.
 *
 * The notice that the phone is out of contact stands first and whole, outside the fold: it is never
 * behind the control that shows the rest. Under it, at most one notice shows at a time and in one
 * line; a tap on the control beside it shows the rest, each in full.
 *
 * Each child is a notice of its own, or a region that is empty until it has something to say. A
 * notice that is not shown is out of sight and not removed. The stack keeps one live region, in the
 * page whatever it shows, that says each notice once as it arrives, the ones the fold hides too, and
 * its actions are there as soon as the stack is opened.
 *
 * The stack stands in the session's flow above the body, and the layout gives it its share (mobile.css):
 * its content's height, and no more than half of the session or what the foot, the group above it and
 * the body's least height leave. No code here measures that share. What does not fit scrolls inside the
 * stack, with a soft edge where more stands beyond; it rests at its top, so the title of the notice that
 * stands first is in view, and it goes back to its top when a notice comes or changes. Where the layout
 * leaves it no height it shows nothing and has no tab stop, and its notices and controls are inert, while
 * its live region, which stands outside them, still speaks.
 *
 * What the stack's own box says is written where the box changes, not through a state that commits a
 * frame late: its role, its name and its tab stop (only where it has a height and a range to scroll),
 * the soft edges and their size, and the inert part.
 */

import { useLayoutEffect, useRef, useState, type ReactNode } from 'react'

import { AnnouncementScope } from '../../components/announcements'

/** How far the content may run past the box before there is a range to scroll, and how little height is none: a rounding is neither. */
const TOLERANCE = 1

/** Whether a notice has anything to show: words, or a control. A region that is only read out shows nothing. */
function hasSomething(element: Element): boolean {
  if (element.classList.contains('visually-hidden')) return false
  return (element.textContent ?? '').trim().length > 0 || element.querySelector('button') !== null
}

export function BannerStack({
  lead,
  children
}: {
  /** The notice of lost contact, when there is one: it stands first, whole. */
  readonly lead?: ReactNode
  readonly children: ReactNode
}): ReactNode {
  const box = useRef<HTMLDivElement | null>(null)
  const notices = useRef<HTMLDivElement | null>(null)
  const list = useRef<HTMLDivElement | null>(null)
  const settle = useRef<(() => void) | null>(null)
  const [count, setCount] = useState(0)
  const [open, setOpen] = useState(false)
  const standing = lead !== undefined && lead !== null && lead !== false

  // The children read their own state and may draw nothing or something at any commit, so the stack
  // marks what is in the page after each commit and as the page changes under it. It then:
  // - reads what its own box says (`settleBox`): whether it has a height, whether its notices are more than it
  //   shows, and where more stands beyond (`data-above`, `data-below`, which draw the soft edge) as it scrolls;
  // - puts itself back at its top when a notice comes or changes.
  useLayoutEffect(() => {
    const outer = box.current
    const inner = notices.current
    const element = list.current
    if (outer === null || inner === null || element === null) return undefined
    let shown = ''
    const settleBox = () => {
      // A page with no layout (a test's) has no box to read: nothing is then said to be without height.
      const drawn = outer.getClientRects().length > 0
      const height = drawn ? outer.getBoundingClientRect().height : 0
      const room = drawn && height >= TOLERANCE
      inner.toggleAttribute('inert', drawn && !room)
      const range = room ? outer.scrollHeight - outer.clientHeight : 0
      const region = range > TOLERANCE
      // A box that scrolls is reached by the keyboard and has a name; a box that holds all its notices is neither,
      // and a box that has no height is not a place for the focus.
      if (region) {
        outer.setAttribute('role', 'region')
        outer.setAttribute('aria-label', 'Notices')
        outer.setAttribute('tabindex', '0')
      } else {
        outer.removeAttribute('role')
        outer.removeAttribute('aria-label')
        outer.removeAttribute('tabindex')
      }
      outer.toggleAttribute('data-above', region && outer.scrollTop > TOLERANCE)
      outer.toggleAttribute('data-below', region && range - outer.scrollTop > TOLERANCE)
      // The soft edge is one line of the caption (1.3 rem) and never more than a sixth of the box.
      const fade = Math.min(1.3 * (parseFloat(getComputedStyle(document.documentElement).fontSize) || 16), height / 6)
      outer.style.setProperty('--ms-fade', `${String(Math.floor(fade))}px`)
    }
    settle.current = settleBox
    const mark = () => {
      let found = 0
      for (const child of Array.from(element.children)) {
        const something = hasSomething(child)
        if (something) found += 1
        child.toggleAttribute('data-rest', something && found > 1)
      }
      setCount(found)
      const now = [
        outer.querySelector('.ms-banners-lead')?.textContent ?? '',
        ...Array.from(element.children).map((child) => child.textContent ?? '')
      ].join('\n')
      if (now !== shown) {
        shown = now
        outer.scrollTop = 0
      }
      settleBox()
    }
    mark()
    const watching = new MutationObserver(mark)
    watching.observe(outer, { childList: true, subtree: true, characterData: true })
    // The stack's own box and its content are watched: the layout changes the box (a keyboard, the group, the
    // foot) while the session and the list stay as they are.
    const sizing = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(mark)
    sizing?.observe(outer)
    sizing?.observe(inner)
    outer.addEventListener('scroll', settleBox, { passive: true })
    return () => {
      watching.disconnect()
      sizing?.disconnect()
      outer.removeEventListener('scroll', settleBox)
      settle.current = null
      outer.style.removeProperty('--ms-fade')
    }
  }, [])

  // A change of form is a change of what the box holds, which no observer of the box has seen yet.
  useLayoutEffect(() => {
    settle.current?.()
  }, [open])

  const words = open ? 'Less' : count > 1 ? `${count - 1} more` : 'Details'
  return (
    <div
      className="ms-banners"
      ref={box}
      data-open={open ? '' : undefined}
      data-count={count + (standing ? 1 : 0)}
      data-listed={count > 0 ? '' : undefined}
    >
      <AnnouncementScope>
        {/* The live region is drawn after this box, outside what is inert. */}
        <div className="ms-banners-notices" ref={notices}>
          {standing ? <div className="ms-banners-lead">{lead}</div> : null}
          <div className="ms-banners-list" ref={list}>
            {children}
          </div>
          {count > 0 ? (
            <button
              type="button"
              className="ms-banners-toggle"
              aria-expanded={open}
              aria-label={`${words}, notices`}
              onClick={() => {
                setOpen((now) => !now)
              }}
            >
              {words}
            </button>
          ) : null}
        </div>
      </AnnouncementScope>
    </div>
  )
}
