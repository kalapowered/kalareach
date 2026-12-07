/**
 * The notices above a session, at most one at a time and one line each.
 *
 * Each child is a banner of its own. The first shows, in one line; a tap on the control beside it
 * shows the rest, each in full. The banners that are not shown are not removed: a screen reader
 * still hears each of them as it arrives, and each one's actions are there as soon as the stack is
 * opened.
 */

import { useEffect, useRef, useState, type ReactNode } from 'react'

export function BannerStack({ children }: { readonly children: ReactNode }): ReactNode {
  const stack = useRef<HTMLDivElement | null>(null)
  const [count, setCount] = useState(0)
  const [open, setOpen] = useState(false)

  // The children are banners that may draw nothing or something of their own as they read their
  // state, so the stack counts what is in the page, as it changes.
  useEffect(() => {
    const element = stack.current
    if (element === null) return undefined
    const recount = () => {
      setCount(element.children.length)
    }
    recount()
    const watching = new MutationObserver(recount)
    watching.observe(element, { childList: true })
    return () => {
      watching.disconnect()
    }
  }, [])

  const words = open ? 'Less' : count > 1 ? `${count - 1} more` : 'Details'
  return (
    <div className="ms-banners" data-open={open && count > 0 ? '' : undefined} data-count={count}>
      <div className="ms-banners-list" ref={stack}>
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
  )
}
