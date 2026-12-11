/**
 * The notices above a session.
 *
 * The form follows the count of the notices that have something to show. With exactly one notice the stack is
 * whole: it shows that notice in the open form, with its title, its words and its own controls, and no control of
 * its own, so that a person reaches the one act that helps (a retry, a way back) at once. Only where that notice
 * is taller than the stack's box does it end with `Less`, which closes it to the row with `Details`; `Details`
 * opens it again. With two or more notices the stack is closed until the person opens it: one row, the title of the
 * first notice on one line, cut with an ellipsis where it does not fit, and beside it the control that opens the
 * stack. The first notice is the notice of lost contact where one stands, else the first of the list; it is never
 * behind the control. Nothing else is drawn in the row: no detail, no action of the notice, no second notice. Open,
 * every notice is whole (title, detail, its own action), then the control that closes it; the open form scrolls
 * inside its share.
 *
 * A second notice that arrives over a whole one closes the stack to its row, and the stack is whole again when one
 * notice remains. A person's opening of several notices lasts until the count falls to one or to none. One
 * exception, for the focus: while the focus is inside the stack, an arriving notice opens it and never closes it.
 * Where a change removes the control that has the focus (the stack's control at a fall to one notice, a notice's own
 * control when its notice goes), the first notice takes it by script and is no tab stop; where the stack has no room,
 * or no notice stands, the session's own target outside the stack takes it. Every change of form is at once; nothing
 * here moves.
 *
 * Each child is a notice of its own, or a region that is empty until it has something to say. A
 * notice that is not shown is out of sight and not removed. The stack keeps one live region, in the
 * page whatever it shows, that says each notice once as it arrives, the ones the closed row hides too, and
 * its actions are there as soon as the stack is opened. A standing notice (the end of an opening) says its
 * words from a status region of its own that the stack keeps beside that region, outside the box that the
 * closed row hides and that is inert where the stack has no room.
 *
 * The stack stands in the session's flow above the body, and the layout gives it its share (mobile.css):
 * its content's height, and no more than half of the session or what the foot, the group above it and
 * the body's least height leave. No code here measures that share. What does not fit scrolls inside the
 * stack, with a soft edge where more stands beyond; it rests at its top, so the title of the notice that
 * stands first is in view, and it goes back to its top when a notice comes or changes. Where the layout
 * leaves it no room it shows nothing and has no tab stop, and its notices and controls are inert and not
 * drawn, while its live region, which stands outside them, still speaks. The stack has room where its
 * box is as tall as the line that it compares (the closed row where the stack is closed, and where it is
 * open the height of its control where one stands, else zero) and tall at least by the tolerance: a box
 * of no height has no room, also where the line has none.
 *
 * What the stack's own box says is written where the box changes, not through a state that commits a
 * frame late: its role, its name and its tab stop (only where it has room and a range to scroll),
 * the soft edges and their size, and the inert part.
 */

import { useLayoutEffect, useRef, useState, type ReactNode, type RefObject } from 'react'

import { AnnouncementScope } from '../../components/announcements'
import { StandingStatusPlace } from '../../components/StandingBanner'

/** How far the content may run past the box before there is a range to scroll, and how little height is none where no row stands: a rounding is neither. */
const TOLERANCE = 1

/** Whether a notice has anything to show: words, or a control. A region that is only read out shows nothing. */
function hasSomething(element: Element): boolean {
  if (element.classList.contains('visually-hidden')) return false
  return (element.textContent ?? '').trim().length > 0 || element.querySelector('button') !== null
}

/** The box that a notice draws (the notice of lost contact stands in a slot of its own around it). */
function bannerOf(notice: Element | null): HTMLElement | null {
  const banner = notice?.closest('.banner') ?? notice?.querySelector('.banner') ?? null
  return banner instanceof HTMLElement ? banner : null
}

/** What the stack's control says for `found` notices, or null where the stack has none. */
function controlWords(found: number, whole: boolean, overflows: boolean): string | null {
  if (found > 1) return whole ? 'Less' : `${found - 1} more`
  if (found === 0) return null
  // Whole, the one notice ends with `Less` only where it is taller than the stack's box; closed, it has `Details`.
  if (whole) return overflows ? 'Less' : null
  return 'Details'
}

export function BannerStack({
  lead,
  fallback,
  children
}: {
  /** The notice of lost contact, when there is one: it stands first. */
  readonly lead?: ReactNode
  /** Where the focus goes when no part of the stack can take it: a target outside the stack that the session already has. */
  readonly fallback?: RefObject<HTMLElement | null>
  readonly children: ReactNode
}): ReactNode {
  const box = useRef<HTMLDivElement | null>(null)
  const notices = useRef<HTMLDivElement | null>(null)
  const list = useRef<HTMLDivElement | null>(null)
  const settle = useRef<(() => void) | null>(null)
  const rescue = useRef<(() => void) | null>(null)
  // The notices that have something to show, those of the list among them.
  const [found, setFound] = useState(0)
  const [listed, setListed] = useState(0)
  // A person's opening of several notices, and a person's closing of the one notice that stands.
  const [open, setOpen] = useState(false)
  const [shut, setShut] = useState(false)
  // Whether the notices alone are taller than the box, read with the control's height left out: a notice that stands alone then
  // ends with `Less`. The control stands under that notice (session.css), so its width does not change what is read.
  const [overflows, setOverflows] = useState(false)
  // Where the status of a standing notice is drawn: outside the box that the closed row hides.
  const [place, setPlace] = useState<HTMLElement | null>(null)
  const standing = lead !== undefined && lead !== null && lead !== false
  // The form follows the count: one notice is whole unless the person closed it, several are open only where the person opened them.
  const whole = found === 1 ? !shut : open
  const words = controlWords(found, whole, overflows)

  // The children read their own state and may draw nothing or something at any commit, so the stack
  // marks what is in the page after each commit and as the page changes under it. It then:
  // - reads what its own box says (`settleBox`): whether it has a height, whether its notices are more than it
  //   shows, and where more stands beyond (`data-above`, `data-below`, which draw the soft edge) as it scrolls;
  // - puts itself back at its top when a notice comes or changes;
  // - keeps the focus: it notes which control of the stack has it, and gives it to the first notice where that control goes.
  useLayoutEffect(() => {
    const outer = box.current
    const inner = notices.current
    const element = list.current
    if (outer === null || inner === null || element === null) return undefined
    let shown = ''
    let counted: number | null = null
    let held: Element | null = null
    // A control inside an inert part is not drawn, whatever boxes it has. Where the stack's own box has no rectangles (a
    // page with no layout, or a part that is not displayed) no control has a box to read, and every control counts as drawn.
    const drawn = (each: Element) =>
      each.closest('[inert]') === null && (each.getClientRects().length > 0 || outer.getClientRects().length === 0)
    // Whether a control can still take the focus: it is in the page and drawn, and the stack's own box only while it is a region.
    const holds = (each: Element) => each.isConnected && drawn(each) && (each !== outer || outer.hasAttribute('tabindex'))
    // The gap under the notices is the end of the box that draws them.
    const gapUnder = () => parseFloat(getComputedStyle(inner).paddingBlockEnd) || 0
    // What the notices need, leaving out the height of the stack's control: the foot of the lowest of the notice of lost
    // contact and the list, with the gap under them. The control would add its own height to the overflow that keeps it.
    // For one whole notice the control stands under the list (session.css), so its width does not wrap the notice.
    const needs = () => {
      const origin = outer.getBoundingClientRect().top - outer.scrollTop
      const foot = [outer.querySelector('.ms-banners-lead'), element].map((each) =>
        each === null ? 0 : each.getBoundingClientRect().bottom - origin
      )
      return Math.max(...foot) + gapUnder()
    }
    const settleBox = () => {
      // A box with no rectangles (a page with no layout, as a test's; a part that is not displayed) has no height to read:
      // nothing is then said to have no room.
      const shows = outer.getClientRects().length > 0
      const height = shows ? outer.getBoundingClientRect().height : 0
      // The line that the box is compared with: the closed row, as it is drawn where the stack is closed; where it is open
      // (the row is not drawn then) the height of the control where one stands, a target tall at least, else zero. The stack
      // has room where its box is as tall as that line, and tall at least by the tolerance.
      const row = outer.hasAttribute('data-open')
        ? (outer.querySelector('.ms-banners-toggle')?.getBoundingClientRect().height ?? 0)
        : inner.getBoundingClientRect().height - gapUnder()
      const room = shows && height >= Math.max(row, TOLERANCE)
      // While the drawn count is zero the box is the empty box of one pixel (mobile.css): it says nothing of room, and
      // there is nothing in it to hide. A count above zero is read at the drawing that holds it, by the effect on `count` below.
      const empty = outer.getAttribute('data-count') === '0'
      inner.toggleAttribute('inert', shows && !empty && !room)
      setOverflows(shows && !empty && needs() - outer.clientHeight > TOLERANCE)
      const range = room && outer.hasAttribute('data-open') ? outer.scrollHeight - outer.clientHeight : 0
      const region = range > TOLERANCE
      // The open form that scrolls is reached by the keyboard and has a name; the closed row never scrolls, a box
      // that holds all its notices is neither, and a box that has no room is not a place for the focus.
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
    // The first notice is the notice of lost contact where one stands, else the first of the list that has
    // something to show.
    const findFirst = (): Element | null => {
      const standingLead = outer.querySelector('.ms-banners-lead')
      if (standingLead !== null && hasSomething(standingLead)) return standingLead
      return Array.from(element.children).find(hasSomething) ?? null
    }
    // A part that the person had the focus on and that can no longer take it (gone, not drawn, inert, or a box that is
    // no region any more) leaves the focus on nothing. Where the stack has room the first notice takes it, by script, and
    // is no tab stop; where the stack has no room, or no notice stands, the session's own target outside it does.
    // A part that still can take the focus was let go of by the person.
    const rescueFocus = () => {
      const was = held
      if (was === null || holds(was)) return
      held = null
      const active = document.activeElement
      if (active !== null && active !== document.body && active !== was) return
      const banner = inner.hasAttribute('inert') ? null : bannerOf(findFirst())
      if (banner === null) {
        fallback?.current?.focus({ preventScroll: true })
        return
      }
      banner.setAttribute('tabindex', '-1')
      banner.focus({ preventScroll: true })
    }
    rescue.current = rescueFocus
    const mark = () => {
      const standingLead = outer.querySelector('.ms-banners-lead')
      const leading = standingLead !== null && hasSomething(standingLead)
      let first: Element | null = leading ? standingLead : null
      let listedNow = 0
      for (const child of Array.from(element.children)) {
        const something = hasSomething(child)
        if (something) {
          listedNow += 1
          first ??= child
        }
        child.toggleAttribute('data-rest', something && child !== first)
      }
      const foundNow = listedNow + (leading ? 1 : 0)
      setListed(listedNow)
      setFound(foundNow)
      // The form follows the count. A person's opening of several notices lasts until the count falls to one or to
      // none, and a person's closing of the one notice lasts while it stands alone.
      if (foundNow <= 1) setOpen(false)
      if (foundNow !== 1) setShut(false)
      // While the focus is inside the stack, an arriving notice opens it: it never closes it under the person's hand.
      if (counted !== null && foundNow > counted && foundNow > 1 && outer.contains(document.activeElement)) setOpen(true)
      counted = foundNow
      const now = [
        outer.querySelector('.ms-banners-lead')?.textContent ?? '',
        ...Array.from(element.children).map((child) => child.textContent ?? '')
      ].join('\n')
      if (now !== shown) {
        shown = now
        outer.scrollTop = 0
      }
      settleBox()
      rescueFocus()
    }
    const taken = (event: FocusEvent) => {
      held = event.target instanceof Element ? event.target : null
    }
    const left = (event: FocusEvent) => {
      const was = event.target
      // Focus that the person moved, or let go of, is theirs. A control that went or was hidden under the focus keeps it
      // here until the stack has looked, and a browser may or may not say that it let go.
      queueMicrotask(() => {
        if (held === was && was instanceof Element && holds(was)) held = null
      })
    }
    outer.addEventListener('focusin', taken)
    outer.addEventListener('focusout', left)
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
      outer.removeEventListener('focusin', taken)
      outer.removeEventListener('focusout', left)
      settle.current = null
      rescue.current = null
      outer.style.removeProperty('--ms-fade')
    }
  }, [fallback])

  // A change of form, and a change of the drawn count, is a change of what the box holds, which no observer of the box has
  // seen yet: the count lags the notices that the marking found, so this is the first reading of the box that holds it.
  const count = listed + (standing ? 1 : 0)
  useLayoutEffect(() => {
    settle.current?.()
  }, [whole, count])

  // A change of form hides controls, and a change of the notices removes them: after each commit the stack looks again
  // whether the focus went with one.
  useLayoutEffect(() => {
    rescue.current?.()
  })

  return (
    <div
      className="ms-banners"
      ref={box}
      data-open={whole ? '' : undefined}
      data-count={count}
      data-listed={listed > 0 ? '' : undefined}
    >
      <AnnouncementScope>
        <StandingStatusPlace.Provider value={place}>
          {/* The live region is drawn after this box, outside what is inert. */}
          <div className="ms-banners-notices" ref={notices}>
            {standing ? <div className="ms-banners-lead">{lead}</div> : null}
            <div className="ms-banners-list" ref={list}>
              {children}
            </div>
            {words !== null ? (
              <button
                type="button"
                className="ms-banners-toggle"
                aria-expanded={whole}
                aria-label={`${words}, notices`}
                onClick={() => {
                  if (found > 1) setOpen((now) => !now)
                  else setShut(whole)
                }}
              >
                {words}
              </button>
            ) : null}
          </div>
          {/* The place of the standing notice's status: beside the live region, outside the box above. */}
          <div className="ms-banners-status" ref={setPlace} />
        </StandingStatusPlace.Provider>
      </AnnouncementScope>
    </div>
  )
}
