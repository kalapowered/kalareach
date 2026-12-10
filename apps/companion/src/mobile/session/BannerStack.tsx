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
 * The stack leaves the pane to the person: it takes the larger of a third of the session's height and
 * the height of its closed form (the first notice and the first one of the list, with the control that
 * opens the rest, as they are drawn), and never more than half of it. What does not fit scrolls inside
 * it, with a soft edge where more stands beyond. It rests at its top, so the title of the notice that
 * stands first is in view, and it goes back to its top when a notice comes or changes. While it scrolls
 * it takes the focus and has a name.
 */

import { useLayoutEffect, useRef, useState, type ReactNode } from 'react'

import { AnnouncementScope } from '../../components/announcements'

/** Whether a notice has anything to show: words, or a control. A region that is only read out shows nothing. */
function hasSomething(element: Element): boolean {
  if (element.classList.contains('visually-hidden')) return false
  return (element.textContent ?? '').trim().length > 0 || element.querySelector('button') !== null
}

/**
 * The height of the closed form, read from where it is drawn: the first notice, the first notice of the
 * list that shows, and the control that opens the rest, which stands beside the list or under it.
 * Only the closed form can be read: in the open form the first notice of the list is drawn in full.
 */
function closedHeight(outer: HTMLElement, list: HTMLElement): number {
  const origin = outer.getBoundingClientRect().top - outer.scrollTop
  const bottomOf = (element: Element | null): number =>
    element === null ? 0 : element.getBoundingClientRect().bottom - origin
  const first = Array.from(list.children).find((child) => !child.hasAttribute('data-rest') && hasSomething(child)) ?? null
  let height = Math.max(bottomOf(outer.querySelector('.ms-banners-lead')), bottomOf(first))
  const toggle = outer.querySelector('.ms-banners-toggle')
  if (toggle !== null) {
    const box = toggle.getBoundingClientRect()
    const under = box.top >= list.getBoundingClientRect().bottom - 1
    height = Math.max(height, under ? bottomOf(first) + box.height : bottomOf(toggle))
  }
  return height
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

  // The children read their own state and may draw nothing or something at any commit, so the stack
  // marks what is in the page after each commit and as the page changes under it. It then:
  // - writes its bound for the style sheet (`--ms-banners-room`): the larger of a third of the session's
  //   height (the session's own, set by the screen and not by what the stack holds) and the closed form's
  //   height with the room of the soft edge under it, and never more than half of the session; with no
  //   height to read (no layout) the style sheet sets no bound;
  // - reads whether its notices are more than it shows, and where more stands beyond (`data-above`,
  //   `data-below`, which draw the soft edge) as it scrolls;
  // - puts itself back at its top when a notice comes or changes.
  useLayoutEffect(() => {
    const outer = box.current
    const element = list.current
    if (outer === null || element === null) return undefined
    const pane = outer.closest('.m-session')
    let shown = ''
    // The closed form's height is read while the stack is closed and kept while it is open.
    let closed = 0
    const edges = () => {
      const more = outer.scrollHeight - outer.clientHeight
      outer.toggleAttribute('data-above', more > 1 && outer.scrollTop > 1)
      outer.toggleAttribute('data-below', more > 1 && more - outer.scrollTop > 1)
    }
    const bound = () => {
      const room = pane?.getBoundingClientRect().height ?? 0
      if (room <= 0) {
        outer.style.removeProperty('--ms-banners-room')
        outer.style.removeProperty('--ms-fade')
        return
      }
      // The soft edge is one line of the caption (1.3 rem) and never more than a twelfth of the session.
      const fade = Math.min(1.3 * parseFloat(getComputedStyle(document.documentElement).fontSize), room / 12)
      if (!outer.hasAttribute('data-open')) closed = closedHeight(outer, element)
      const limit = Math.min(Math.max(room / 3, closed + fade), room / 2)
      outer.style.setProperty('--ms-banners-room', `${String(Math.floor(limit))}px`)
      outer.style.setProperty('--ms-fade', `${String(Math.floor(fade))}px`)
    }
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
      bound()
      edges()
      setScrolls(outer.scrollHeight - outer.clientHeight > 1)
    }
    mark()
    const watching = new MutationObserver(mark)
    watching.observe(outer, { childList: true, subtree: true, characterData: true })
    // The session and the list are watched, not the stack: its own size follows the bound that this writes.
    const sizing = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(mark)
    sizing?.observe(element)
    if (pane !== null) sizing?.observe(pane)
    outer.addEventListener('scroll', edges, { passive: true })
    return () => {
      watching.disconnect()
      sizing?.disconnect()
      outer.removeEventListener('scroll', edges)
      outer.style.removeProperty('--ms-banners-room')
      outer.style.removeProperty('--ms-fade')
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
