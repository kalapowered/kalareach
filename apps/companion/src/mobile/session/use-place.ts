/**
 * Where the reader is in the conversation, and keeping them there.
 *
 * The stream opens at its end or at the last reply above a long command list. A touch or a scroll
 * away from the end stops it following. The window of rows then keeps its start, so no
 * row above the reader leaves and none that arrives moves them. Before anything changes the place is
 * held as the first row that reaches into the pane and how far its top lies from the pane's top, and
 * after layout it is put back, wherever the change came from: rows above that grew, rows added above,
 * the pane resized by a keyboard. WebKit has no scroll anchoring and Chromium's is switched off for
 * the pane, so the place is held by hand in both and proved in both.
 */

import { useLayoutEffect, useRef, type RefObject } from 'react'

import { anchorOf, atLogEnd, freshOf, pin, scrollFor, unpin, type Placed, type View } from '../model/stream'
import type { Keeper } from './stream-keeper'

/** The pane that scrolls the stream. */
function paneOf(root: HTMLElement | null): HTMLElement | null {
  return root?.closest<HTMLElement>('.m-pane') ?? null
}

/** A command can hold the reader's place below the last message without becoming a message. */
function placed(root: HTMLElement, commandScope: string | null): Placed[] {
  const rows = '[data-row][data-id]'
  const selector = commandScope === null ? rows : `${rows}, .m-palette-commands button[data-command]`
  return Array.from(root.querySelectorAll<HTMLElement>(selector), (row) => {
    const box = row.getBoundingClientRect()
    const id = row.getAttribute('data-id') ?? JSON.stringify([commandScope, row.getAttribute('data-command')])
    return { id, top: box.top, bottom: box.bottom }
  })
}

/** The top of the pane's scrolling box. */
function topOf(pane: HTMLElement): number {
  return pane.getBoundingClientRect().top + pane.clientTop
}

/** Whether the pane shows the end of the log: the bottom of what is drawn, with no row behind the window. */
function atTheEnd(pane: HTMLElement, ids: readonly string[], view: View): boolean {
  return atLogEnd(ids, view, pane.scrollTop, pane.clientHeight, pane.scrollHeight)
}

/** Whether a change of the rows or of the size takes the reader to the end: not while they have left an empty log. */
function takesToEnd(now: { readonly ids: readonly string[]; readonly following: boolean; readonly keepTop: boolean }, away: boolean): boolean {
  return now.following && !now.keepTop && !(now.ids.length === 0 && away)
}

interface Placement {
  readonly top: number
  readonly commands?: { readonly scope: string; readonly height: number }
}

export function useReaderPlace({
  root,
  keeper,
  ids,
  messages,
  sendCount,
  keepTop = false,
  commandScope = null,
  rowsKey,
  scope
}: {
  readonly root: RefObject<HTMLElement | null>
  readonly keeper: Keeper
  /** Every host row of the log, oldest first. */
  readonly ids: readonly string[]
  /** Which of those rows are messages of the agent, the only rows that 'New messages' counts. */
  readonly messages: ReadonlySet<string>
  /** How many sends this device has made: a send brings its maker to the end. */
  readonly sendCount: number
  /** A ready launcher opens at its first action and keeps any subsequent manual scroll. */
  readonly keepTop?: boolean
  /** The opening and agent binding that own this list of commands. */
  readonly commandScope?: string | null
  /** Changes when the rows that are drawn change. */
  readonly rowsKey: string
  /** The log that is read: the opening's token, or the session's identifier where there is no opening. */
  readonly scope: string
}): {
  /** How many messages arrived while the reader was away from the end. */
  readonly fresh: number
  /** Shows the newest reply, following the end when it leaves that reply in view. */
  readonly toEnd: () => void
  /** Holds the reader's place before a change that the reader asked for, as a row's opening is. */
  readonly hold: () => void
} {
  const { view, setView, setKnown, setAnchor, known } = keeper
  const following = view.pinned === null
  const latest = useRef({ ids, view, following, keepTop, keeper, commandScope })
  // Whether the reader has left the end of a log that holds no row. A window with no row to pin stays following, since
  // `pin` has no first row to keep, and with no row there is none for the place to be held by either: the reader is kept
  // where they scrolled to until a row arrives, and no change of size takes them back to the end.
  const awayFromEmpty = useRef(false)
  useLayoutEffect(() => {
    latest.current = { ids, view, following, keepTop, keeper, commandScope }
    if (ids.length > 0) awayFromEmpty.current = false
  })
  // The mark belongs to one log: it goes with a change of scope (the first row and a scroll clear it too).
  useLayoutEffect(() => {
    awayFromEmpty.current = false
  }, [scope])
  // Where the page itself last put the pane. The scroll event that follows is the page's own: it tells nothing of the
  // reader, and the place that was held must not be taken again from it, since a row above may still grow (a long row
  // that is found cut only after the first layout) and the place would then be taken from a layout that has moved it.
  const put = useRef<Placement | null>(null)
  const settledHeight = useRef(0)
  // The last position the page wrote to the pane and where the pane stood before it. WebKit can take back a write that is made
  // while it delivers a resize: the pane then stands where it did before the write, and the scroll event that follows is not
  // the reader's. The page writes again (twice at most for one write) and does not take the reader to have left the end.
  const written = useRef<Written | null>(null)
  const check = useRef(0)

  // Offers can arrive after the loading view has already scrolled to its end. Place the
  // choices once on arrival. Leave later scrolls and keyboard focus to the reader.
  useLayoutEffect(() => {
    if (!keepTop || awayFromEmpty.current) return
    const pane = paneOf(root.current)
    if (pane === null || root.current?.contains(document.activeElement)) return
    pane.scrollTop = 0
    put.current = { top: pane.scrollTop }
    written.current = null
  }, [keepTop, root, scope])

  /** Takes the place down, and has the window stop at the row that is first now. */
  const hold = () => {
    const element = root.current
    const pane = paneOf(element)
    if (element === null || pane === null) return
    setAnchor(anchorOf(placed(element, commandScope), topOf(pane)))
    if (!latest.current.following) return
    setKnown(latest.current.ids.length)
    setView((current) => pin(latest.current.ids, current))
  }

  const toEnd = () => {
    const element = root.current
    const pane = paneOf(element)
    if (element && pane && element.querySelector('.m-palette-commands')) {
      // Commands follow the messages. If scrolling to the bottom would hide the
      // reply, hold that message by its own ID and leave the commands below it.
      const index = ids.findLastIndex((id) => messages.has(id))
      const id = ids[index]
      if (id !== undefined) {
        const row = placed(element, null).find((item) => item.id === id)
        const endTop = topOf(pane) + pane.scrollHeight - pane.clientHeight - pane.scrollTop
        if (row === undefined || row.top < endTop - 1) {
          setAnchor({ id, offset: 0 })
          setKnown(ids.length)
          // A burst of replies can put the newest one past the pinned window.
          if (row === undefined) setView((current) => pin(ids.slice(0, index + 1), unpin(current)))
          else if (following) setView((current) => pin(ids, current))
          return
        }
      }
    }
    setView((current) => unpin(current))
    if (pane !== null) pane.scrollTop = pane.scrollHeight
    written.current = null
  }

  useLayoutEffect(
    () => () => {
      if (check.current !== 0) cancelAnimationFrame(check.current)
      check.current = 0
    },
    []
  )

  // Commands can arrive after the history. Check their height once, before the
  // reader has held a place. A later resize or a new list must not move them.
  const firstList = useRef(true)
  useLayoutEffect(() => {
    if (!firstList.current || commandScope === null) return
    const element = root.current
    const pane = paneOf(element)
    const list = element?.querySelector('.m-palette-commands')
    if (!element || !pane || !list) return
    firstList.current = false
    if (!following || known !== 0 || awayFromEmpty.current || element.contains(document.activeElement)) return
    if (messages.size === 0) return
    if (list.getBoundingClientRect().height > pane.clientHeight) toEnd()
  })

  // After a change of the rows or of the window: the end for a reader who follows it, the held row where it was for one
  // who does not. This is also the first placing, as the stream opens.
  useLayoutEffect(() => {
    const element = root.current
    const pane = paneOf(element)
    if (element === null || pane === null) return
    settledHeight.current = pane.clientHeight
    const follows = () => takesToEnd(latest.current, awayFromEmpty.current)
    settle(element, pane, follows(), keeper, put, written, latest.current.commandScope)
    retakeLater(check, () => retake(element, pane, follows(), keeper, put, written, latest.current.commandScope))
  }, [root, rowsKey, following, keeper])

  // A change of size anywhere in the stream (a row above that grew, the pane that a keyboard shrank) puts the place back.
  useLayoutEffect(() => {
    const element = root.current
    const pane = paneOf(element)
    if (element === null || pane === null) return
    if (typeof ResizeObserver === 'undefined') return
    const watch = new ResizeObserver(() => {
      settledHeight.current = pane.clientHeight
      const follows = takesToEnd(latest.current, awayFromEmpty.current)
      settle(element, pane, follows, keeper, put, written, latest.current.commandScope)
      retakeLater(check, () =>
        retake(element, pane, takesToEnd(latest.current, awayFromEmpty.current), keeper, put, written, latest.current.commandScope)
      )
    })
    watch.observe(pane)
    watch.observe(element)
    for (const row of element.querySelectorAll('[data-row]')) watch.observe(row)
    return () => {
      watch.disconnect()
    }
  }, [root, rowsKey, keeper])

  // A row toggle holds the reader through layout. If the end still fits, there may be
  // no scroll event to resume following. Use the same check as a finger lifting.
  const releaseAfterToggle = useRef<(() => void) | null>(null)
  useLayoutEffect(() => {
    releaseAfterToggle.current?.()
  }, [keeper.opened])

  // The reader's own movements: a scroll away from the end stops the following, a return to it starts it again, and a
  // finger on the pane stops it for as long as the finger is down.
  useLayoutEffect(() => {
    const element = root.current
    const pane = paneOf(element)
    if (element === null || pane === null) return
    let frame = 0
    // The fingers that are down on the pane. A touch that the browser takes up as a pan ends its pointer with a cancel
    // while the finger stays down, so the touches themselves are counted too.
    const down = new Set<number>()
    const touches = new Map<number, AbortController>()
    const fingerDown = () => down.size > 0 || touches.size > 0
    const forgetCommandEnd = () => {
      if (put.current?.commands) put.current = { top: put.current.top }
    }
    const onScroll = () => {
      const previous = put.current
      if (previous && Math.abs(pane.scrollTop - previous.top) < 1) {
        written.current = null
        return
      }
      put.current = null
      // The engine took the page's last write back: the pane stands where it did before it, and the reader has not moved it.
      const now = latest.current
      const follows = takesToEnd(now, awayFromEmpty.current)
      if (!fingerDown() && retake(element, pane, follows, now.keeper, put, written, now.commandScope)) return
      written.current = null
      const end = atTheEnd(pane, latest.current.ids, latest.current.view)
      // On opening, the commands can shrink before their heading wraps. WebKit
      // clamps to that shorter end, then reports the scroll in the taller layout.
      // Leave that exact clamp to the resize observer. A reader can still scroll.
      if (
        !end && previous?.commands && latest.current.following && !fingerDown() &&
        previous.commands.scope === latest.current.commandScope && !pane.contains(document.activeElement)
      ) {
        const list = element.querySelector('.m-palette-commands')
        if (list) {
          const shrink = previous.commands.height - list.getBoundingClientRect().height
          if (shrink > 0 && Math.abs(previous.top - pane.scrollTop - shrink) <= 1) return
        }
      }
      // A multiline paste can replace Stop with Send and then grow the field in one turn.
      // The browser reports the scroll before the resize. If the reader was still at the
      // previous end, let the resize place them at the new one.
      if (
        !end && latest.current.following && latest.current.ids.length > 0 && !fingerDown() &&
        pane.clientHeight < settledHeight.current &&
        atLogEnd(latest.current.ids, latest.current.view, pane.scrollTop, settledHeight.current, pane.scrollHeight)
      ) return
      awayFromEmpty.current = latest.current.ids.length === 0 && !end
      if (end && !latest.current.following && !fingerDown()) {
        setView((current) => unpin(current))
      } else if (!end && latest.current.following) {
        // Where the reader is, before the window stops: the row they hold stays where it is.
        setAnchor(anchorOf(placed(element, latest.current.commandScope), topOf(pane)))
        setKnown(latest.current.ids.length)
        setView((current) => pin(latest.current.ids, current))
      }
      if (frame === 0) {
        frame = requestAnimationFrame(() => {
          frame = 0
          if (!latest.current.following) setAnchor(anchorOf(placed(element, latest.current.commandScope), topOf(pane)))
        })
      }
    }
    const onDown = (event: PointerEvent) => {
      forgetCommandEnd()
      if (event.pointerType === 'mouse') return
      // The first finger of a touch has no other finger down: a pointer whose end was never heard is forgotten here.
      if (event.isPrimary) down.clear()
      down.add(event.pointerId)
      if (!latest.current.following) return
      setAnchor(anchorOf(placed(element, latest.current.commandScope), topOf(pane)))
      setKnown(latest.current.ids.length)
      setView((current) => pin(latest.current.ids, current))
    }
    // At the release of the last finger the rule for the end decides: at the end, the stream follows again.
    const release = () => {
      if (fingerDown() || latest.current.following) return
      if (atTheEnd(pane, latest.current.ids, latest.current.view)) setView((current) => unpin(current))
    }
    releaseAfterToggle.current = release
    const onUp = (event: PointerEvent) => {
      down.delete(event.pointerId)
      release()
    }
    // Pointerup can remove a control before touchend. The release still goes to the original
    // target, even when it can no longer bubble to the pane. Track only touches begun here.
    const onTouchStart = (event: TouchEvent) => {
      const target = event.target
      if (!target) return
      // A new start also retires any contact whose end the browser never delivered.
      const live = new Set(Array.from(event.touches, (touch) => touch.identifier))
      for (const [id, contact] of touches) {
        if (live.has(id)) continue
        contact.abort()
        touches.delete(id)
      }
      for (const finger of Array.from(event.changedTouches)) {
        if (finger.target !== target) continue
        const { identifier } = finger
        touches.get(identifier)?.abort()
        const contact = new AbortController()
        touches.set(identifier, contact)
        const lift = (end: Event) => {
          if (end.target !== target) return
          const changed = (end as TouchEvent).changedTouches
          if (!Array.from(changed).some((touch) => touch.identifier === identifier && touch.target === target)) return
          contact.abort()
          touches.delete(identifier)
          release()
        }
        const options = { passive: true, signal: contact.signal }
        target.addEventListener('touchend', lift, options)
        target.addEventListener('touchcancel', lift, options)
      }
    }
    pane.addEventListener('scroll', onScroll, { passive: true })
    pane.addEventListener('wheel', forgetCommandEnd, { passive: true })
    pane.addEventListener('pointerdown', onDown, { passive: true })
    pane.addEventListener('pointerup', onUp, { passive: true })
    pane.addEventListener('pointercancel', onUp, { passive: true })
    pane.addEventListener('touchstart', onTouchStart, { passive: true })
    return () => {
      // A view switch can remove Chat before the finger lifts. End that touch
      // while the pane still shows the rows the reader left.
      if (fingerDown()) {
        down.clear()
        for (const contact of touches.values()) contact.abort()
        touches.clear()
        release()
      }
      releaseAfterToggle.current = null
      pane.removeEventListener('scroll', onScroll)
      pane.removeEventListener('wheel', forgetCommandEnd)
      pane.removeEventListener('pointerdown', onDown)
      pane.removeEventListener('pointerup', onUp)
      pane.removeEventListener('pointercancel', onUp)
      pane.removeEventListener('touchstart', onTouchStart)
      for (const contact of touches.values()) contact.abort()
      touches.clear()
      if (frame !== 0) cancelAnimationFrame(frame)
    }
  }, [root, setAnchor, setKnown, setView])

  // What the person sends brings them to the end, where it now stands.
  const sent = useRef(sendCount)
  useLayoutEffect(() => {
    if (sendCount > sent.current) {
      setView((current) => unpin(current))
      const pane = paneOf(root.current)
      if (pane !== null) pane.scrollTop = pane.scrollHeight
      written.current = null
    }
    sent.current = sendCount
  }, [sendCount, root, setView])

  return { fresh: following ? 0 : freshOf(ids, messages, known), toEnd, hold }
}

/**
 * Puts the place again where the engine has taken the page's last write back (the pane stands where it did before the write),
 * at most twice for one write. Says whether it did.
 */
function retake(
  root: HTMLElement,
  pane: HTMLElement,
  following: boolean,
  keeper: Keeper,
  put: { current: Placement | null },
  written: { current: Written | null },
  commandScope: string | null
): boolean {
  const last = written.current
  if (last === null || last.tries >= 2) return false
  if (Math.abs(pane.scrollTop - last.before) >= 1 || Math.abs(last.after - last.before) < 1) return false
  settle(root, pane, following, keeper, put, written, commandScope)
  if (written.current !== null) written.current.tries = last.tries + 1
  return true
}

/**
 * Looks at the pane once, in the next frame after a write: a write that the engine took back is made again before the scroll
 * event that follows it, which can come several frames later.
 */
function retakeLater(frame: { current: number }, again: () => void): void {
  if (frame.current !== 0) return
  frame.current = requestAnimationFrame(() => {
    frame.current = 0
    again()
  })
}

/** A position the page wrote to the pane, where the pane stood before it, and how many times it was written again. */
interface Written {
  readonly before: number
  readonly after: number
  tries: number
}

/**
 * Puts the reader where they were: at the end, or with the row they held at the offset they held it. Where it moves the
 * pane it notes in `put` where the pane stands, for the scroll event that follows, and in `written` what it wrote.
 */
function settle(
  root: HTMLElement,
  pane: HTMLElement,
  following: boolean,
  keeper: Keeper,
  put: { current: Placement | null },
  written: { current: Written | null },
  commandScope: string | null
): void {
  const before = pane.scrollTop
  if (following) {
    pane.scrollTop = pane.scrollHeight
  } else {
    const anchor = keeper.getAnchor()
    if (anchor === null) return
    const delta = scrollFor(anchor, placed(root, commandScope), topOf(pane))
    if (delta === null || Math.abs(delta) < 0.5) return
    pane.scrollTop += delta
  }
  const top = pane.scrollTop
  put.current = { top }
  written.current = top === before ? null : { before, after: top, tries: 0 }
  if (following && keeper.known === 0 && commandScope !== null) {
    const height = root.querySelector('.m-palette-commands')?.getBoundingClientRect().height
    if (height && height <= pane.clientHeight) put.current = { top, commands: { scope: commandScope, height } }
  }
  // A resize can restore the reader after the shell has measured its controls.
  // The browser may deliver the scroll event only after the next paint.
  if (top !== before) pane.dispatchEvent(new Event('readerplacechange', { bubbles: true }))
}
