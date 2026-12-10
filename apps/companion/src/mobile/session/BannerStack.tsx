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
 * The stack never takes more than about a third of the pane: what does not fit scrolls inside it. It
 * rests at its top, so the title of the notice that stands first is in view, and it goes back to its
 * top when a notice comes or changes. While it scrolls it takes the focus and has a name.
 */

import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from 'react'

import { AnnouncementScope } from '../../components/announcements'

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
  const list = useRef<HTMLDivElement | null>(null)
  const [count, setCount] = useState(0)
  const [open, setOpen] = useState(false)
  const [scrolls, setScrolls] = useState(false)
  const standing = lead !== undefined && lead !== null && lead !== false

  // The stack takes at most a third of the pane. The pane's height is the session's own, set by the screen
  // and not by what the stack holds, so the stack reads it from the session and writes the third for the
  // style sheet (`--ms-banners-room`); with no height to read (no layout) the style sheet sets no bound.
  useLayoutEffect(() => {
    const outer = box.current
    const pane = outer?.closest('.m-session') ?? null
    if (outer === null || pane === null) return undefined
    const measure = () => {
      const room = pane.getBoundingClientRect().height
      if (room > 0) outer.style.setProperty('--ms-banners-room', `${String(Math.floor(room / 3))}px`)
      else outer.style.removeProperty('--ms-banners-room')
    }
    measure()
    const watching = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(measure)
    watching?.observe(pane)
    return () => {
      watching?.disconnect()
      outer.style.removeProperty('--ms-banners-room')
    }
  }, [])

  // The children read their own state and may draw nothing or something at any commit, so the stack
  // marks what is in the page after each commit and as the page changes under it. It also reads whether
  // its notices are more than it shows, and puts itself back at its top when a notice comes or changes.
  useEffect(() => {
    const outer = box.current
    const element = list.current
    if (outer === null || element === null) return undefined
    let shown = ''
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
      setScrolls(outer.scrollHeight - outer.clientHeight > 1)
    }
    mark()
    const watching = new MutationObserver(mark)
    watching.observe(outer, { childList: true, subtree: true, characterData: true })
    const sizing = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(mark)
    sizing?.observe(outer)
    sizing?.observe(element)
    return () => {
      watching.disconnect()
      sizing?.disconnect()
    }
  }, [])

  const words = open ? 'Less' : count > 1 ? `${count - 1} more` : 'Details'
  return (
    <div
      className="ms-banners"
      ref={box}
      data-open={open ? '' : undefined}
      data-count={count + (standing ? 1 : 0)}
      data-listed={count > 0 ? '' : undefined}
      // A box that scrolls is reached by the keyboard and has a name; a box that holds all its notices is neither.
      {...(scrolls ? { role: 'region', 'aria-label': 'Notices', tabIndex: 0 } : {})}
    >
      <AnnouncementScope>
        {standing ? <div className="ms-banners-lead">{lead}</div> : null}
        <div className="ms-banners-list" ref={list}>
          {children}
        </div>
      </AnnouncementScope>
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
  )
}
