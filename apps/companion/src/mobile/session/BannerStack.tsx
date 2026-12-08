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
 */

import { useEffect, useRef, useState, type ReactNode } from 'react'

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
  const list = useRef<HTMLDivElement | null>(null)
  const [count, setCount] = useState(0)
  const [open, setOpen] = useState(false)
  const standing = lead !== undefined && lead !== null && lead !== false

  // The children read their own state and may draw nothing or something at any commit, so the stack
  // marks what is in the page after each commit and as the page changes under it.
  useEffect(() => {
    const element = list.current
    if (element === null) return undefined
    const mark = () => {
      let found = 0
      for (const child of Array.from(element.children)) {
        const something = hasSomething(child)
        if (something) found += 1
        child.toggleAttribute('data-rest', something && found > 1)
      }
      setCount(found)
    }
    mark()
    const watching = new MutationObserver(mark)
    watching.observe(element, { childList: true, subtree: true, characterData: true })
    return () => {
      watching.disconnect()
    }
  }, [])

  const words = open ? 'Less' : count > 1 ? `${count - 1} more` : 'Details'
  return (
    <div
      className="ms-banners"
      data-open={open ? '' : undefined}
      data-count={count + (standing ? 1 : 0)}
      data-listed={count > 0 ? '' : undefined}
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
