/**
 * The measures of what runs out of its box or past the screen's edge: `overrunning` for text, and
 * `pastTheEdge` for controls.
 *
 * A box does not say where its text is drawn when the text runs out of it, so a check that reads
 * element boxes passes a long word that spills over a card's edge. This reads the page the way the
 * eye does: the box of every element under a root, and every line of every piece of text, each held
 * to the screen and to the root's own box, and a line of text to the box that lays it out. What lies
 * inside a box that scrolls sideways is meant to lie outside the screen and the root, so it is held
 * to the box that lays it out only.
 */

import { expect, type CDPSession, type ElementHandle, type Locator, type Page } from '@playwright/test'

import { expectKeyboardDown, keyboard } from './keyboard'

/**
 * What is drawn past the sides of the screen or of its own root, for each element that `roots`
 * selects: the boxes of everything under it, and every line of its text. Empty when everything
 * lies inside. A line scrolled out of sight vertically is not a side overrun and is not reported.
 */
export function overrunning(page: Page, roots: string): Promise<string[]> {
  return page.evaluate((selector) => {
    const screen = window.innerWidth
    const label = (text: string | null, fallback: string): string =>
      (text ?? '').replace(/\s+/g, ' ').trim().slice(0, 40) || fallback
    // Text kept for a screen reader is shrunk to a point and clipped: what it would draw is not
    // drawn, so it lies outside nothing.
    const clippedAway = (from: Element | null, root: Element): boolean => {
      for (let each = from; each !== null; each = each === root ? null : each.parentElement) {
        const box = each.getBoundingClientRect()
        if (box.width <= 2 && box.height <= 2 && getComputedStyle(each).overflow !== 'visible') return true
      }
      return false
    }
    // The nearest box that is not part of a line of text, or none when it scrolls sideways: what a
    // scroller holds is meant to lie outside it.
    const laidOutBy = (from: Element | null, root: Element): { left: number; right: number } | undefined => {
      for (let each = from; each !== null; each = each === root ? null : each.parentElement) {
        const style = getComputedStyle(each)
        if (style.display === 'inline' || style.display === 'contents') continue
        if (scrollsSideways(each)) return undefined
        const box = each.getBoundingClientRect()
        return { left: box.left, right: box.right }
      }
      return undefined
    }
    // Whether something lies inside a box that really scrolls sideways, where it is meant to lie
    // outside. A box whose content fits across is not one, whatever it says of its overflow: setting
    // only the vertical overflow makes the horizontal one auto as well.
    const scrollsSideways = (box: Element): boolean => {
      const { overflowX } = getComputedStyle(box)
      return (overflowX === 'auto' || overflowX === 'scroll') && box.scrollWidth > box.clientWidth + 1
    }
    const scrolledInside = (from: Element | null, root: Element): boolean => {
      for (let each = from; each !== null; each = each === root ? null : each.parentElement) {
        if (scrollsSideways(each)) return true
      }
      return false
    }
    const found: string[] = []
    for (const root of document.querySelectorAll(selector)) {
      const card = root.getBoundingClientRect()
      const drawn: {
        left: number
        right: number
        what: string
        within?: { left: number; right: number }
        // True for text inside a box that scrolls sideways: it is meant to lie outside the screen
        // and the root, but not outside the box that holds it.
        scrolled?: boolean
      }[] = []
      for (const element of [root, ...root.querySelectorAll('*')]) {
        const box = element.getBoundingClientRect()
        // An element with no box is not drawn: it has no place to be outside of.
        if (box.width === 0 && box.height === 0) continue
        if (clippedAway(element, root)) continue
        if (element !== root && scrolledInside(element.parentElement, root)) continue
        drawn.push({ left: box.left, right: box.right, what: label(element.textContent, element.tagName) })
      }
      const walk = document.createTreeWalker(root, NodeFilter.SHOW_TEXT)
      for (let node = walk.nextNode(); node !== null; node = walk.nextNode()) {
        if (clippedAway(node.parentElement, root)) continue
        const scrolled = scrolledInside(node.parentElement, root)
        const range = document.createRange()
        range.selectNodeContents(node)
        // The box that lays the text out: a label that runs out of its own button or chip has run
        // out of a box that may still lie inside the root.
        const laid = laidOutBy(node.parentElement, root)
        for (const line of Array.from(range.getClientRects())) {
          if (line.width > 0) {
            drawn.push({
              left: line.left,
              right: line.right,
              what: label(node.textContent, 'text'),
              within: laid,
              scrolled
            })
          }
        }
      }
      for (const one of drawn) {
        if (!one.scrolled && (one.left < -0.5 || one.right > screen + 0.5)) found.push(`${one.what}: past the screen`)
        else if (!one.scrolled && (one.left < card.left - 0.5 || one.right > card.right + 0.5)) {
          found.push(`${one.what}: past its box`)
        } else if (one.within !== undefined && (one.left < one.within.left - 0.5 || one.right > one.within.right + 0.5)) {
          found.push(`${one.what}: past the box that holds it`)
        }
      }
    }
    return found
  }, roots)
}

/** The rows that scroll sideways on purpose: the row of agent starts, and the row of keys. */
const SIDEWAYS_ROWS = '.launch-chips-row, .ms-keys'

/**
 * The elements that `selector` selects whose boxes reach past the screen's right edge, or past the
 * right edge of the one box that `within` selects, each named by its label, its words or its class.
 * Empty when all of them lie inside.
 *
 * A control inside a row that scrolls sideways is not past the edge: the row's own scroll reaches it.
 * Only the named rows count (`SIDEWAYS_ROWS`: the row of agent starts and the row of keys): a page or
 * any other box whose overflow is `auto` scrolls sideways as soon as a control runs past the edge, and
 * would spare the very control the measure is there to find. A row holds a control only while the row's
 * own box lies inside the edge and the control lies inside the row's scroll width, so the row itself is
 * held to the edge like anything else, and so is a control that reaches past the edge outside every
 * such row.
 */
export function pastTheEdge(page: Page, selector: string, within?: string): Promise<string[]> {
  return page.evaluate(
    ({ query, boundary, rows }) => {
      const frame = boundary === null ? null : document.querySelector(boundary)
      if (boundary !== null && frame === null) return [`${boundary}: not in the page`]
      const edge = frame === null ? window.innerWidth : frame.getBoundingClientRect().right
      // A named row that really scrolls sideways: its content is wider than it is, and it lets the person across.
      const scrollsSideways = (box: Element): boolean => {
        const { overflowX } = getComputedStyle(box)
        return box.matches(rows) && (overflowX === 'auto' || overflowX === 'scroll') && box.scrollWidth > box.clientWidth + 1
      }
      // Whether the nearest box above `element` that scrolls sideways holds it: it lies inside the edge
      // itself, and the element lies inside its scroll width, where its scroll can reach it.
      const heldByARow = (element: Element): boolean => {
        for (let each = element.parentElement; each !== null; each = each.parentElement) {
          if (!scrollsSideways(each)) continue
          const row = each.getBoundingClientRect()
          if (row.left < -0.5 || row.right > edge + 0.5) return false
          const across = element.getBoundingClientRect().right - row.left - each.clientLeft + each.scrollLeft
          return across <= each.scrollWidth + 0.5
        }
        return false
      }
      return Array.from(document.querySelectorAll<HTMLElement>(query))
        .filter((element) => element.getBoundingClientRect().right > edge + 0.5 && !heldByARow(element))
        .map(
          (element) =>
            element.getAttribute('aria-label') ||
            element.textContent?.trim().slice(0, 24) ||
            element.className ||
            element.tagName
        )
    },
    { query: selector, boundary: within ?? null, rows: SIDEWAYS_ROWS }
  )
}

/**
 * The control for [`overrunning`]: stops the text under each of `roots` from wrapping, so that the
 * layout it measures has text running out of its boxes. A check whose control still reports
 * nothing cannot see the fault it is there to catch.
 */
export async function stopWrapping(page: Page, roots: readonly string[]): Promise<void> {
  const rule = roots.map((root) => `${root}, ${root} *`).join(', ')
  await page.addStyleTag({ content: `${rule} { white-space: nowrap !important }` })
}

/**
 * The words under each of `roots` that a line break has cut in two although the whole word would fit
 * across the root: a column narrower than its text breaks words that were never too long for the
 * card that holds them, and a word wider than the root itself is left out, since nothing can keep it
 * whole. A word is a run of letters and digits between spaces and hyphens, with the punctuation
 * after it; a name or a path with a dot or a slash in it is not one, since it has no place to end a
 * line. A word is cut when the lines it is drawn on number more than one, and its whole width is the
 * sum of its pieces.
 */
export function brokenWords(page: Page, roots: string): Promise<string[]> {
  return page.evaluate((selector) => {
    const found: string[] = []
    for (const root of document.querySelectorAll(selector)) {
      const own = getComputedStyle(root)
      const room =
        root.getBoundingClientRect().width -
        parseFloat(own.paddingLeft) -
        parseFloat(own.paddingRight) -
        parseFloat(own.borderLeftWidth) -
        parseFloat(own.borderRightWidth)
      const walk = document.createTreeWalker(root, NodeFilter.SHOW_TEXT)
      for (let node = walk.nextNode(); node !== null; node = walk.nextNode()) {
        const parent = node.parentElement
        if (parent === null) continue
        const style = getComputedStyle(parent)
        if (style.visibility === 'hidden' || style.display === 'none') continue
        const text = node.textContent ?? ''
        for (const word of text.matchAll(/[^\s\u2010-\u2015-]+/gu)) {
          // Ordinary words only: a name or a path with a dot or a slash in it has no place to end a line.
          if (!/^[\p{L}\p{N}]+[.,;:!?]*$/u.test(word[0])) continue
          const range = document.createRange()
          range.setStart(node, word.index)
          range.setEnd(node, word.index + word[0].length)
          const pieces = Array.from(range.getClientRects()).filter((piece) => piece.width > 0)
          if (pieces.length < 2) continue
          // Two rects on one line are one piece in two boxes; pieces are told apart by their line.
          const lines = new Set(pieces.map((piece) => Math.round(piece.top)))
          if (lines.size < 2) continue
          const whole = pieces.reduce((sum, piece) => sum + piece.width, 0)
          if (whole <= room) found.push(`${word[0]}: cut although ${whole.toFixed(0)} px fits in ${room.toFixed(0)}`)
        }
      }
    }
    return found
  }, roots)
}

/**
 * What is wrong with how an address with slashes is broken across lines, for the one element that
 * `selector` selects: a line ends first after a slash, and inside a part (the characters up to and
 * with a slash) only where that part alone is wider than the box that lays the address out; and no
 * character is drawn past the screen. Empty when all of this holds. A part is read character by
 * character, so that a break inside a word shows even when no box of an element tells of it.
 */
export function brokenAddress(page: Page, selector: string): Promise<string[]> {
  return page.evaluate((query) => {
    const roots = Array.from(document.querySelectorAll(query))
    const [root] = roots
    if (roots.length !== 1 || root === undefined) return [`${roots.length} elements match ${query}, not one`]
    // The box that lays the address out: the nearest one that is not part of a line of text.
    let container: Element | null = root.parentElement
    while (container !== null && getComputedStyle(container).display === 'inline') container = container.parentElement
    if (container === null) return ['the address has no box that lays it out']
    const own = getComputedStyle(container)
    const room =
      container.getBoundingClientRect().width - parseFloat(own.paddingLeft) - parseFloat(own.paddingRight)
    const drawn: { text: string; line: number; left: number; right: number }[] = []
    let line = 0
    let before: DOMRect | null = null
    const walk = document.createTreeWalker(root, NodeFilter.SHOW_TEXT)
    for (let node = walk.nextNode(); node !== null; node = walk.nextNode()) {
      const text = node.textContent ?? ''
      for (let at = 0; at < text.length; at += 1) {
        const range = document.createRange()
        range.setStart(node, at)
        range.setEnd(node, at + 1)
        const box = range.getClientRects().item(0)
        if (box === null || box.width === 0) continue
        // A character drawn lower than the one before it, by more than half its height, starts a line.
        if (before !== null && box.top - before.top > box.height / 2) line += 1
        before = box
        drawn.push({ text: text.charAt(at), line, left: box.left, right: box.right })
      }
    }
    if (drawn.length === 0) return ['the address draws no text']
    const found: string[] = []
    const parts: (typeof drawn)[] = [[]]
    for (const one of drawn) {
      parts[parts.length - 1]?.push(one)
      if (one.text === '/') parts.push([])
    }
    for (const part of parts) {
      if (new Set(part.map((one) => one.line)).size < 2) continue
      const whole = part.reduce((sum, one) => sum + (one.right - one.left), 0)
      if (whole <= room) {
        found.push(
          `${part.map((one) => one.text).join('')}: cut although ${whole.toFixed(0)} px fits in ${room.toFixed(0)}`
        )
      }
    }
    for (const one of drawn) {
      if (one.left < -0.5 || one.right > window.innerWidth + 0.5) found.push(`${one.text}: past the screen`)
    }
    return found
  }, selector)
}

/**
 * The room a session has and what its parts need of it at their least, read from the page as it stands.
 *
 * The room is the session's height from its top edge, under the top bar, to the keyboard's top edge (to the
 * window's foot where no keyboard stands). The parts' floors are the switch row (or, where none is drawn, the room
 * kept for it), one row of the terminal (the conversation's body keeps the switch row alone), and in the foot the
 * status line at one line, the composer as drawn (the reasons above the field at their bound, which the box scrolls
 * inside, then the field's line, the state of the last send and the files on the draft), the row of agent starts where
 * it shows (one row of one control), the key row, the place of the program's field, and the air between and around
 * them as the page has trimmed it. The notices' stack has no floor in the terminal (it gives way to nothing before the
 * body's floor does); in the conversation its drawn height is one of the floors.
 */
export interface RoomSums {
  /** Whether the floors lie within the room. */
  readonly fits: boolean
  /** The room, in px. */
  readonly room: number
  /** The floors and the air, in px. */
  readonly floors: number
  /** The body's own floor: the switch row and one terminal row, or the switch row alone in the conversation. */
  readonly bodyFloor: number
  /** What the body is given, in px. */
  readonly bodyHeight: number
  /** The group above the field's line: the least it is given (one target where it gives way), 0 where it has no box. */
  readonly groupFloor: number
  /** What the group is given, in px. */
  readonly groupHeight: number
  /**
   * What the group holds, in px: what its own rows need, 0 where it has no box. The touch area of a control that reaches
   * past its row is no row, so it is not counted here (the group's scroll height counts it).
   */
  readonly groupHolds: number
  /** One target, in px, as the page sets it. */
  readonly target: number
  /** One row of the terminal, in px: what the body keeps beyond its switch row and its notices. */
  readonly terminalRow: number
  /**
   * The room that is left above the field's line, in px, as `above` says it in words: null where no field's line is
   * drawn under the terminal.
   */
  readonly aboveRoom: number | null
  /** Where the keyboard's top edge lies, in px from the top of the window. */
  readonly keyboardTop: number
  /** What the keyboard covers, in px: 0 where none stands. */
  readonly covered: number
  /** Whether a switch is drawn in the switch row. */
  readonly switchDrawn: boolean
  /** The figures in words, for a message: the branch that a case takes and what it is measured from. */
  readonly said: string
  /**
   * The room that is left above the field's line, in words: the room less the session's gap, the foot's padding, the
   * field's line and every row of the foot after it. Read from the heights, so that a foot taller than the room does not
   * move it. Empty where no field's line is drawn.
   */
  readonly above: string
  /**
   * The body's figures in words, under the terminal: its height, the row that holds the view's control, the terminal's
   * one row and the part of that row that shows under the control's row. Empty in the conversation.
   */
  readonly bodyRow: string
  /**
   * Every box of the foot by itself, one line each, indented by its depth: its height, the space above it, the padding
   * of a box that holds others and what a box that scrolls holds beyond what it shows.
   */
  readonly parts: readonly string[]
}

/**
 * Measures [`RoomSums`] once the layout has not moved for a few frames in a row (a page answers a keyboard in
 * steps). The parts that give way inside the foot are read at their floor: a probe element of the page's own
 * variables stands in for the terminal's one row and for one line of the status line, and is taken away at once.
 */
export function roomSums(page: Page): Promise<RoomSums> {
  return page.evaluate(
    () =>
      new Promise<RoomSums>((resolve, reject) => {
        const px = (value: string): number => Number.parseFloat(value) || 0
        const tenth = (value: number): number => Math.round(value * 10) / 10
        const drawn = (node: Element | null): node is HTMLElement =>
          node instanceof HTMLElement && getComputedStyle(node).display !== 'none'
        /** The height of an element of the given style and text, put under `parent` and taken away again. */
        const probe = (parent: HTMLElement, style: string, text = ''): number => {
          const node = document.createElement('div')
          node.style.cssText = `position:absolute;visibility:hidden;pointer-events:none;${style}`
          node.textContent = text
          parent.appendChild(node)
          const height = node.getBoundingClientRect().height
          node.remove()
          return height
        }
        /** The boxes that stand in `parent`'s place: a group that takes no box of its own (`display: contents`) gives its children. */
        const boxesIn = (parent: Element): HTMLElement[] =>
          Array.from(parent.children).flatMap((child) => {
            if (!(child instanceof HTMLElement)) return []
            return getComputedStyle(child).display === 'contents' ? boxesIn(child) : [child]
          })
        const read = (): RoomSums => {
          const session = document.querySelector<HTMLElement>('.m-session')
          const main = document.querySelector<HTMLElement>('.m-main')
          const shell = document.querySelector<HTMLElement>('.m-shell')
          const body = document.querySelector<HTMLElement>('.ms-body')
          const foot = document.querySelector<HTMLElement>('.m-session > .m-composer')
          const footBody = foot?.querySelector<HTMLElement>(':scope > .m-composer-body') ?? null
          if (session === null || main === null || shell === null || body === null || foot === null || footBody === null) {
            throw new Error('the session, its scrolling area, its body or its foot is not in the page')
          }
          const covered = px(getComputedStyle(document.documentElement).getPropertyValue('--keyboard'))
          const keyboardTop = shell.getBoundingClientRect().bottom - covered
          const top = session.getBoundingClientRect().top + main.scrollTop
          const bottom = Math.min(keyboardTop, main.getBoundingClientRect().bottom - px(getComputedStyle(main).paddingBottom))
          const room = bottom - top

          // The body: the switch row, and under the terminal one row of it.
          const slot = body.querySelector<HTMLElement>(':scope > .ms-switch')
          const reserve = body.querySelector<HTMLElement>(':scope > .ms-switch-room')
          const switchDrawn = drawn(slot) && slot.childElementCount > 0
          const switchRow = drawn(slot)
            ? slot.getBoundingClientRect().height + px(getComputedStyle(slot).marginBottom)
            : drawn(reserve)
              ? reserve.getBoundingClientRect().height
              : 0
          const terminalRow = probe(session, 'inline-size:1px;block-size:var(--terminal-floor, 0px)')
          const target = probe(session, 'inline-size:1px;block-size:var(--target, 0px)')
          // The notices stand first, above the body that scrolls, as a row of their own in the session's flow: the stack
          // takes its own height out of what the body, the group and the foot share, so its sum is one of the floors and
          // not a part of the body's. The gap under it is the end of its own content, so it is in the box's height and
          // is not counted again; where the stack has no height, it has no gap.
          const noticeStack = session.querySelector<HTMLElement>(':scope > .ms-notices > .ms-banners:not([data-count="0"])')
          const notices = drawn(noticeStack) ? noticeStack.getBoundingClientRect().height : 0
          const viewSlot = body.querySelector<HTMLElement>(':scope > .ms-view')
          const bodyFloor =
            session.dataset.pane === 'terminal'
              ? switchRow + terminalRow
              : session.dataset.pane === 'semantic'
                ? probe(session, 'inline-size:1px;block-size:var(--switch-room, 0px)')
                : switchRow

          // The foot: its rows at their floor, the gaps between them and its own padding beyond the keyboard's lift.
          const footStyle = getComputedStyle(foot)
          const footPadding = px(footStyle.paddingTop) + Math.max(0, px(footStyle.paddingBottom) - covered)
          const rows: Array<{ name: string; floor: number }> = []
          // A part that draws nothing takes back the foot's gap with a negative margin: the margins of the rows are air too.
          let margins = 0
          for (const child of boxesIn(footBody)) {
            const style = getComputedStyle(child)
            if (style.display === 'none' || style.position === 'absolute') continue
            margins += px(style.marginTop) + px(style.marginBottom)
            const height = child.getBoundingClientRect().height
            if (child.matches('.ms-thin-row')) {
              // One line of the status line's own size (a link that is a control keeps its touch target).
              const link = child.querySelector<HTMLElement>('.ms-thin-link')
              const line = probe(child, 'font-size:var(--text-caption, 0.8125rem);white-space:nowrap', 'x')
              rows.push({
                name: 'the status line',
                floor: Math.max(line, link === null ? 0 : px(getComputedStyle(link).minBlockSize))
              })
            } else if (child.matches('.ms-compose')) {
              // The composer as drawn: the reasons box above the field's line stands at its bound (it scrolls inside
              // itself, and the foot's row is as tall as its parts), then the field's line, the state and the files.
              rows.push({ name: "the composer (reasons, field's line, state, files)", floor: height })
            } else {
              rows.push({
                name: child.matches('.ms-keyrow')
                  ? 'the key row'
                  : child.matches('.ms-program')
                    ? "the program's field"
                    : child.matches('.launch-chips')
                      ? 'the agent starts row (one row of one control, where it shows)'
                      : child.className,
                floor: height
              })
            }
          }
          const footGap = px(getComputedStyle(footBody).rowGap)
          // In the conversation the row gap is off while a stack stands and the foot carries the gap above it.
          const sessionGap = px(getComputedStyle(session).rowGap) || px(getComputedStyle(foot).marginTop)
          // The group above the field's line stands in the session between the body and the foot: where it has a box
          // there are two gaps of the session's where there was one, and its floor is one target (or its own height
          // where it does not give way, as while the program's field has the keyboard).
          const group = session.querySelector<HTMLElement>(':scope > .ms-above')
          const groupStyle = group === null ? null : getComputedStyle(group)
          const groupDrawn = group !== null && groupStyle !== null && groupStyle.position !== 'absolute' && group.getClientRects().length > 0
          const groupHeight = groupDrawn ? group.getBoundingClientRect().height : 0
          // What the group holds is what its own rows need: the lowest edge of its rows and its end padding, from its
          // padding edge. The touch area of a control that reaches past its row adds to the box's scroll height but is
          // no row, and a group that holds nothing more than that has not given way.
          const holdsOf = (box: HTMLElement): number => {
            const at = box.getBoundingClientRect()
            const own = getComputedStyle(box)
            const rows = boxesIn(box).filter((row) => {
              const rowStyle = getComputedStyle(row)
              return rowStyle.display !== 'none' && rowStyle.position !== 'absolute' && row.getClientRects().length > 0
            })
            if (rows.length === 0) return 0
            const end = Math.max(...rows.map((row) => row.getBoundingClientRect().bottom + px(getComputedStyle(row).marginBottom)))
            return end - (at.top + box.clientTop) + box.scrollTop + px(own.paddingBottom)
          }
          const groupHolds = groupDrawn && group !== null ? holdsOf(group) : 0
          const groupFloor = !groupDrawn || groupStyle === null ? 0 : groupStyle.flexShrink === '0' ? groupHeight : px(groupStyle.minHeight)
          const air = sessionGap * (groupDrawn ? 2 : 1) + footPadding + footGap * Math.max(0, rows.length - 1) + margins
          // The order of giving way in the terminal: the group to one target, then the stack to nothing, then the body's
          // floor. So the stack's floor there is nothing: what it draws is what the room leaves it, and the sum of the
          // floors does not count it. In the conversation the grid gives the stack its own row, and its height is counted.
          const stackFloor = session.dataset.pane === 'terminal' ? 0 : notices
          const floors = bodyFloor + stackFloor + air + groupFloor + rows.reduce((sum, row) => sum + row.floor, 0)
          const fits = floors <= room + 0.5
          const bodyHeight = body.getBoundingClientRect().height
          // The group: what it shows of what it holds, and its floor, where it has a box.
          const reasonsSaid = groupDrawn && group !== null
            ? `the group shows ${tenth(group.clientHeight)} of the ${tenth(groupHolds)} px that its rows need (its scroll height is ${tenth(group.scrollHeight)}), floor ${tenth(groupFloor)}`
            : 'no group'
          // Every box of the foot by itself, from the session's own markup: the status line, the files, the reasons box,
          // the field's line with its controls, the state of the last send, the key row and the program's field, each
          // by its height, the space measured above it (to the box before it, or to the top of its parent's content),
          // the padding of a box that holds others, and what a box that scrolls holds beyond what it shows.
          const fig = (value: number): string => tenth(value).toFixed(1)
          const parts: string[] = []
          const nameOf = (node: HTMLElement): string =>
            `${node.tagName.toLowerCase()}${Array.from(node.classList)
              .slice(0, 2)
              .map((each) => `.${each}`)
              .join('')}`
          const drawnBoxes = (parent: Element): HTMLElement[] =>
            boxesIn(parent).filter((child) => {
              const own = getComputedStyle(child)
              return own.display !== 'none' && own.position !== 'absolute' && own.position !== 'fixed' && child.getClientRects().length > 0
            })
          const walk = (parent: HTMLElement, depth: number): void => {
            const parentStyle = getComputedStyle(parent)
            let edge = parent.getBoundingClientRect().top + px(parentStyle.borderTopWidth) + px(parentStyle.paddingTop)
            // In the order a person sees them (a part can stand above the one before it in the markup, and boxes
            // can stand side by side): the space is measured from the lowest edge so far, and a box that starts
            // above that edge stands beside the box before it.
            const seen = (node: Element): { top: number; left: number } => {
              const at = node.getBoundingClientRect()
              return { top: at.top, left: at.left }
            }
            const boxes = drawnBoxes(parent).sort((one, other) => seen(one).top - seen(other).top || seen(one).left - seen(other).left)
            for (const child of boxes.slice(0, 10)) {
              const box = child.getBoundingClientRect()
              const own = getComputedStyle(child)
              const kids = ['DIV', 'UL', 'OL', 'SECTION', 'NAV', 'FORM'].includes(child.tagName) ? drawnBoxes(child) : []
              const lowest = kids.length === 0 ? null : Math.max(...kids.map((kid) => kid.getBoundingClientRect().bottom))
              const padding = px(own.paddingTop) + px(own.paddingBottom)
              const below = lowest === null ? 0 : box.bottom - px(own.borderBottomWidth) - px(own.paddingBottom) - lowest
              const space = box.top >= edge - 0.5 ? `above ${fig(box.top - edge)}` : `beside the box before (${fig(box.top - edge)} from the lowest edge)`
              parts.push(
                `${'  '.repeat(depth)}${nameOf(child)} ${fig(box.height)}, ${space}` +
                  `${padding > 0.05 ? `, padding ${fig(px(own.paddingTop))} + ${fig(px(own.paddingBottom))}` : ''}` +
                  `${Math.abs(below) >= 0.5 ? `, after its lowest box ${fig(below)}` : ''}` +
                  `${child.scrollHeight > child.clientHeight + 1 ? `, holds ${fig(child.scrollHeight)}` : ''}`
              )
              edge = Math.max(edge, box.bottom)
              if (kids.length > 0 && depth < 6) walk(child, depth + 1)
            }
            if (boxes.length > 10) parts.push(`${'  '.repeat(depth)}and ${String(boxes.length - 10)} more boxes`)
          }
          const footBox = foot.getBoundingClientRect()
          parts.push(
            `the foot ${fig(footBox.height)} px from ${fig(footBox.top)} to ${fig(footBox.bottom)}, padding ${fig(px(footStyle.paddingTop))} above and ` +
              `${fig(px(footStyle.paddingBottom))} below (${fig(covered)} of the keyboard's lift), the room from ${fig(top)} to ${fig(bottom)}, ` +
              `the session's gap ${fig(sessionGap)}, the foot's gap ${fig(footGap)}`
          )
          walk(foot, 1)
          // The group above the field's line stands in the session, between the body and the foot: its box, what it
          // holds beyond what it shows, where it rests and which edges cut it, then each box in it.
          if (group !== null && groupDrawn) {
            const box = group.getBoundingClientRect()
            parts.push(
              `the group ${fig(box.height)} px from ${fig(box.top)} to ${fig(box.bottom)}, holds ${fig(group.scrollHeight)}, ` +
                `at ${fig(group.scrollTop)}, cut ${group.dataset.cut ?? 'nowhere'}, floor ${getComputedStyle(group).minHeight}`
            )
            walk(group, 1)
          }
          // The room above the field's line: what the room holds beyond the line and what lies under it.
          const line = footBody.querySelector<HTMLElement>('.ms-composer-line')
          const compose = footBody.querySelector<HTMLElement>(':scope > .ms-compose')
          let above = ''
          let aboveRoom: number | null = null
          if (session.dataset.pane === 'terminal' && line !== null && line.getClientRects().length > 0 && compose !== null) {
            const after = boxesIn(footBody)
              .slice(boxesIn(footBody).indexOf(compose) + 1)
              .filter((node) => {
                const own = getComputedStyle(node)
                return own.display !== 'none' && own.position !== 'absolute'
              })
            const under = after.reduce(
              (sum, node) =>
                sum +
                node.getBoundingClientRect().height +
                px(getComputedStyle(node).marginTop) +
                px(getComputedStyle(node).marginBottom) +
                footGap,
              0
            )
            const lineHeight = line.getBoundingClientRect().height
            const left = room - sessionGap - footPadding - lineHeight - under
            aboveRoom = left
            above =
              `${tenth(left).toFixed(1)} px over one target of ${tenth(target).toFixed(1)} px: the room ${tenth(room).toFixed(1)}, ` +
              `the session's gap ${tenth(sessionGap).toFixed(1)}, the foot's padding ${tenth(footPadding).toFixed(1)}, ` +
              `the field's line ${tenth(lineHeight).toFixed(1)}, what lies under it ${tenth(under).toFixed(1)}, ` +
              `the keyboard ${tenth(covered).toFixed(1)}, typing ${session.dataset.typing ?? 'nothing'}`
          }
          // The body's row of the view's control stands over the end of the body, where the terminal's one row rests.
          const bodyRow =
            session.dataset.pane === 'terminal'
              ? `the body ${tenth(bodyHeight).toFixed(1)} px, the row that holds the view's control ${tenth(switchRow).toFixed(1)} px, ` +
                `the terminal's row ${tenth(terminalRow).toFixed(1)} px of which ${tenth(Math.max(0, Math.min(terminalRow, bodyHeight - switchRow))).toFixed(1)} px show ` +
                `(the keyboard ${tenth(covered).toFixed(1)}, typing ${session.dataset.typing ?? 'nothing'})`
              : ''
          const said =
            `${fits ? 'the sum fits' : 'the sum cannot fit'}: floors ${tenth(floors).toFixed(1)} px over a room of ${tenth(room).toFixed(1)} px ` +
            `(switch row ${tenth(switchRow).toFixed(1)}, notices ${tenth(notices).toFixed(1)}, terminal row ${tenth(terminalRow).toFixed(1)}, ` +
            `${rows.map((row) => `${row.name} ${tenth(row.floor).toFixed(1)}`).join(', ')}, air ${tenth(air).toFixed(1)}; ` +
            `the body is given ${tenth(bodyHeight).toFixed(1)} px of a floor of ${tenth(bodyFloor).toFixed(1)} and its view ${viewSlot === null ? 'none' : tenth(viewSlot.getBoundingClientRect().height).toFixed(1)} px, the keyboard's top edge at ${tenth(keyboardTop).toFixed(1)}; ${reasonsSaid})`
          return {
            fits,
            room: tenth(room),
            floors: tenth(floors),
            bodyFloor: tenth(bodyFloor),
            bodyHeight: tenth(bodyHeight),
            groupFloor: tenth(groupFloor),
            groupHeight: tenth(groupHeight),
            groupHolds: tenth(groupHolds),
            target: tenth(target),
            terminalRow: tenth(terminalRow),
            aboveRoom: aboveRoom === null ? null : tenth(aboveRoom),
            keyboardTop: tenth(keyboardTop),
            covered: tenth(covered),
            switchDrawn,
            said,
            above,
            bodyRow,
            parts
          }
        }
        let last = ''
        let steady = 0
        let frames = 0
        const step = (): void => {
          try {
            const now = read()
            const key = JSON.stringify(now)
            steady = key === last ? steady + 1 : 1
            last = key
            frames += 1
            // The wait is bounded: a page that is still moving after this many frames is measured as it is.
            if (steady >= 6 || frames >= 240) resolve(now)
            else requestAnimationFrame(step)
          } catch (error) {
            reject(error instanceof Error ? error : new Error(String(error)))
          }
        }
        requestAnimationFrame(step)
      })
  )
}

/**
 * Asserts how the session's parts gave way at the size [`roomSums`] measured, and says which branch it took.
 *
 * The foot never gives way: the field's line, the key row and the rest of the foot lie whole inside the foot and
 * inside the window above the keyboard's top edge, with a hit test at the centre of each finding it. Where the sum
 * of the floors fits, the body keeps its floor (the switch row and one terminal row). Where it cannot fit, the body
 * is given less than its floor, and the switch row, where a switch is drawn, stands in reach, or is reached by one
 * scroll of the session view (its body and the scrolling area that holds it, taken to their start), or, where that
 * leaves it covered, by closing the keyboard. Returns whether the keyboard was closed
 * to reach it, so that a case that goes on reads the keyboard's edge anew.
 */
export async function expectGivingWay(page: Page, sums: RoomSums, what: string): Promise<{ readonly keyboardClosed: boolean }> {
  printRoom(page, sums, what)
  const placed = await page.evaluate(() => {
    const px = (value: string): number => Number.parseFloat(value) || 0
    const shell = document.querySelector<HTMLElement>('.m-shell')
    const main = document.querySelector<HTMLElement>('.m-main')
    const session = document.querySelector<HTMLElement>('.m-session')
    const foot = document.querySelector<HTMLElement>('.m-session > .m-composer')
    if (shell === null || main === null || session === null || foot === null) throw new Error('the session or its foot is not in the page')
    const covered = px(getComputedStyle(document.documentElement).getPropertyValue('--keyboard'))
    const keyboardTop = shell.getBoundingClientRect().bottom - covered
    const footBox = foot.getBoundingClientRect()
    const problems: string[] = []
    // After the focus and the keyboard the session stands where it began: its scrolling area has not been carried up,
    // so the session's top does not lie under the top bar.
    if (covered > 0) {
      if (main.scrollTop > 1) problems.push(`the session's scrolling area is scrolled ${main.scrollTop.toFixed(1)} px`)
      if (session.getBoundingClientRect().top < main.getBoundingClientRect().top - 1) {
        problems.push(`the session's top lies ${(main.getBoundingClientRect().top - session.getBoundingClientRect().top).toFixed(1)} px under the top bar`)
      }
    }
    const named = [
      ['the composer', '.ms-compose'],
      ["the field's line", '.ms-composer-line'],
      ['the key row', '.ms-keyrow'],
      ["the program's field", '.ms-program']
    ] as const
    for (const [name, selector] of named) {
      const node = foot.querySelector<HTMLElement>(selector)
      if (node === null) continue
      const style = getComputedStyle(node)
      // A group that takes no box of its own (the composer's rows in the conversation) has nothing to place.
      if (style.display === 'none' || style.display === 'contents' || style.position === 'absolute') continue
      // A part inside a group that is not drawn (the composer while a keyboard stands for the program's field) keeps
      // its own `display` but has no box: there is nothing of it to place.
      if (node.getClientRects().length === 0) continue
      const box = node.getBoundingClientRect()
      if (box.bottom > keyboardTop + 1) problems.push(`${name} lies ${(box.bottom - keyboardTop).toFixed(1)} px under the keyboard's top edge`)
      if (box.top < -1 || box.bottom > window.innerHeight + 1) problems.push(`${name} lies outside the window`)
      if (box.top < footBox.top - 1 || box.bottom > footBox.bottom + 1) problems.push(`${name} lies outside the foot`)
      // The field's line and the key row take a finger: the centre of each is theirs.
      if (name === "the field's line" || name === 'the key row') {
        const hit = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2)
        if (hit === null || !node.contains(hit)) problems.push(`a hit test at the centre of ${name} finds ${hit === null ? 'nothing' : `${hit.tagName.toLowerCase()}.${String(hit.className)}`}`)
      }
    }
    // The group above the field's line stands whole in the window above the keyboard and over the foot: it gives
    // way in height, it never lies under the foot or the keyboard.
    const group = document.querySelector<HTMLElement>('.m-session > .ms-above')
    if (group !== null && getComputedStyle(group).position !== 'absolute' && group.getClientRects().length > 0) {
      const box = group.getBoundingClientRect()
      if (box.bottom > keyboardTop + 1) problems.push(`the group lies ${(box.bottom - keyboardTop).toFixed(1)} px under the keyboard's top edge`)
      if (box.top < -1) problems.push('the group lies outside the window')
      if (box.bottom > footBox.top + 1) problems.push(`the group lies ${(box.bottom - footBox.top).toFixed(1)} px over the foot`)
    }
    return problems
  })
  expect(placed, `${what}: nothing of the foot lies under the keyboard or outside the foot; ${sums.said}`).toEqual([])
  // With the keyboard up and the composer typing, the room above the field's line is at least one target: a word of
  // Send's that takes the person's text size makes the line taller and the room under one target.
  if (sums.aboveRoom !== null && sums.covered > 0) {
    expect(
      sums.aboveRoom,
      `${what}: the room above the field's line is at least one target of ${sums.target.toFixed(1)} px; ${sums.above}`
    ).toBeGreaterThanOrEqual(sums.target - 0.5)
  }
  if (sums.fits) {
    expect(
      sums.bodyHeight,
      `${what}: the sum fits, so the body keeps its floor of ${sums.bodyFloor.toFixed(1)} px; ${sums.said}`
    ).toBeGreaterThanOrEqual(sums.bodyFloor - 0.5)
    expect(
      sums.groupHeight,
      `${what}: the sum fits, so the group keeps its floor of ${sums.groupFloor.toFixed(1)} px; ${sums.said}`
    ).toBeGreaterThanOrEqual(sums.groupFloor - 0.5)
    // The order: the terminal's rows give way down to one before the group gives way, so where the group shows less than
    // its rows need the body keeps no more than its one row beyond its floor. A group that shows all its rows has not given
    // way (the touch area of its status line reaches past the row and is no row), and then the body may keep more.
    if (sums.groupHolds > sums.groupHeight + 1) {
      expect(
        sums.bodyHeight - sums.bodyFloor,
        `${what}: the group shows ${sums.groupHeight.toFixed(1)} of the ${sums.groupHolds.toFixed(1)} px that its rows need, so the terminal is down to its one row of ${sums.terminalRow.toFixed(1)} px before it; ${sums.said}`
      ).toBeLessThan(sums.terminalRow + 0.5)
    }
    return { keyboardClosed: false }
  }
  // The order of giving way: the group goes to its floor BEFORE the body goes under its floor, so where the body is
  // under its floor the group stands at its floor (never under it, never above it).
  expect(
    sums.groupHeight,
    `${what}: the sum cannot fit, so the group stands at its floor of ${sums.groupFloor.toFixed(1)} px before the body gives way; ${sums.said}`
  ).toBeLessThanOrEqual(sums.groupFloor + 0.5)
  expect(
    sums.groupHeight,
    `${what}: the group is never given less than its floor of ${sums.groupFloor.toFixed(1)} px; ${sums.said}`
  ).toBeGreaterThanOrEqual(sums.groupFloor - 0.5)
  expect(
    sums.bodyHeight,
    `${what}: the sum cannot fit, so the body is given less than its floor of ${sums.bodyFloor.toFixed(1)} px; ${sums.said}`
  ).toBeLessThan(sums.bodyFloor)
  if (!sums.switchDrawn) return { keyboardClosed: false }
  /** The tabs of the switch row that a finger does not find at their centre inside what the body shows above the keyboard. */
  const unreached = (): Promise<string[]> =>
    page.evaluate(() => {
      const px = (value: string): number => Number.parseFloat(value) || 0
      const shell = document.querySelector<HTMLElement>('.m-shell')
      const body = document.querySelector<HTMLElement>('.ms-body')
      if (shell === null || body === null) throw new Error('the session or its body is not in the page')
      const covered = px(getComputedStyle(document.documentElement).getPropertyValue('--keyboard'))
      const shown = body.getBoundingClientRect()
      const bottom = Math.min(shown.bottom, shell.getBoundingClientRect().bottom - covered)
      const missed: string[] = []
      for (const tab of Array.from(body.querySelectorAll<HTMLElement>(':scope > .ms-switch [role="tab"]'))) {
        const box = tab.getBoundingClientRect()
        const x = box.left + box.width / 2
        const y = box.top + box.height / 2
        const hit = document.elementFromPoint(x, y)
        if (y < shown.top - 0.5 || y > bottom + 0.5 || hit === null || hit.closest('[role="tab"]') !== tab) {
          const found = hit === null ? 'nothing' : `${hit.tagName.toLowerCase()}.${String(hit.className)}`
          missed.push(
            `${(tab.textContent ?? '').trim()} (centre at ${y.toFixed(1)}, the body shows ${shown.top.toFixed(1)} to ${bottom.toFixed(1)}, a hit test finds ${found})`
          )
        }
      }
      return missed
    })
  // Where the row stands in reach as the page left it, nothing scrolls. Where it does not (the foot is taller than the
  // room and the session has been carried up under the top bar), one scroll of the session view, the body and the
  // scrolling area that holds it, to their start.
  // A passing message that is held under the top bar where the room leaves it none lies over the switch row for the
  // time that it stands, and it leaves by itself: the row is asked once it has gone.
  await expect(page.locator('.m-shell > .toast'), `${what}: no passing message stands over the switch row`).toHaveCount(0, { timeout: 20_000 })
  const standing = await unreached()
  if (standing.length === 0) return { keyboardClosed: false }
  await page.evaluate(() => {
    for (const area of [document.querySelector<HTMLElement>('.ms-body'), document.querySelector<HTMLElement>('.m-main')]) {
      if (area !== null) area.scrollTop = 0
    }
  })
  const first = await unreached()
  if (first.length === 0) return { keyboardClosed: false }
  expect(
    sums.covered,
    `${what}: the switch row is covered as the page left it (${standing.join('; ')}) and after one scroll of the session view (${first.join('; ')}), and no keyboard stands to close; ${sums.said}`
  ).toBeGreaterThan(0)
  await keyboard(page, 0)
  await expectKeyboardDown(page, `${what}: the keyboard goes down so that the switch row is reached`)
  const after = await roomSums(page)
  expect(
    await unreached(),
    `${what}: the switch row is reached by closing the keyboard; the sum then reads: ${after.said}`
  ).toEqual([])
  return { keyboardClosed: true }
}

/**
 * Prints the figures of [`roomSums`]: the sums, every box of the foot by itself, the room that is left above the field's
 * line and the body's rows, one line each, for the choice of which part gives way first.
 */
export function printRoom(page: Page, sums: RoomSums, what: string): void {
  const sized = page.viewportSize()
  const size = `${String(sized?.width)}x${String(sized?.height)}`
  console.log(`ROOM-SUMS ${size}, ${what}: ${sums.said}`)
  console.log(`FOOT-ROWS ${size}, ${what}:\n${sums.parts.map((part) => `FOOT-ROW ${part}`).join('\n')}`)
  if (sums.above !== '') console.log(`ABOVE-FIELD ${size}, ${what}: ${sums.above}`)
  if (sums.bodyRow !== '') console.log(`BODY-ROW ${size}, ${what}: ${sums.bodyRow}`)
}

/**
 * A part of the group above the field's line that a case asks for by name: a control that a person acts on, or a fact
 * that a person reads. The locator must find the part inside the group; a part with no box fails the case.
 */
export type GroupPart = readonly [name: string, node: Locator, kind: 'control' | 'fact']

interface GroupAsk {
  /** `rest`: the group as the page left it, before any scroll; `reach`: each part by one setting of the group's scroll; `look`: figures only. */
  readonly phase: 'rest' | 'reach' | 'look'
  readonly asked: ReadonlyArray<{ readonly name: string; readonly kind: 'control' | 'fact'; readonly node: Element }>
}

interface GroupRead {
  /** Whether the group has a box (it has none while it holds nothing that shows). */
  readonly boxed: boolean
  readonly problems: string[]
  readonly lines: string[]
  /** Where the group's scroll stands, in px. */
  readonly scrollTop: number
  /** What the group holds beyond what it shows, in px. */
  readonly overflow: number
  /** The window of the group: what a person sees of its box, above the keyboard. */
  readonly windowTop: number
  readonly windowHeight: number
  /** Where every other box scrolls, and the window and the visual viewport, in words. */
  readonly others: string
  /** A point inside the group's window where a touch lands on the group or on a part of it. */
  readonly point: { readonly x: number; readonly y: number } | null
}

/**
 * Reads the group above the field's line from the page, and asks it the room check's questions. It runs inside the
 * page and uses nothing outside itself.
 */
const analyse = (ask: GroupAsk): GroupRead => {
  const px = (value: string): number => Number.parseFloat(value) || 0
  const tenth = (value: number): number => Math.round(value * 10) / 10
  const fig = (value: number): string => tenth(value).toFixed(1)
  const describe = (node: Element): string =>
    `${node.tagName.toLowerCase()}${Array.from(node.classList)
      .slice(0, 2)
      .map((each) => `.${each}`)
      .join('')}`
  const session = document.querySelector<HTMLElement>('.m-session')
  const shell = document.querySelector<HTMLElement>('.m-shell')
  const group = document.querySelector<HTMLElement>('.m-session > .ms-above')
  if (session === null || shell === null) throw new Error('the session is not in the page')
  const problems: string[] = []
  const lines: string[] = []
  if (group === null || getComputedStyle(group).position === 'absolute' || group.getClientRects().length === 0) {
    for (const part of ask.asked) problems.push(`${part.name} has no box: the group holds nothing that shows`)
    return { boxed: false, problems, lines, scrollTop: 0, overflow: 0, windowTop: 0, windowHeight: 0, others: '', point: null }
  }
  const groupStyle = getComputedStyle(group)
  const covered = px(getComputedStyle(document.documentElement).getPropertyValue('--keyboard'))
  const keyboardTop = shell.getBoundingClientRect().bottom - covered
  const probe = document.createElement('div')
  probe.style.cssText = 'position:absolute;visibility:hidden;pointer-events:none;inline-size:1px;block-size:var(--target, 0px)'
  session.appendChild(probe)
  const target = probe.getBoundingClientRect().height
  probe.remove()
  const box = group.getBoundingClientRect()
  // What a person sees of the group: its own box where it clips (it scrolls), the room above the keyboard where it does not
  // (while the program's field has the keyboard it holds the status row alone, whose touch area reaches past its line).
  const clips = groupStyle.overflowY !== 'visible'
  const shown = clips
    ? { top: Math.max(0, box.top), bottom: Math.min(window.innerHeight, keyboardTop, box.top + group.clientHeight) }
    : { top: 0, bottom: Math.min(window.innerHeight, keyboardTop) }
  const windowHeight = shown.bottom - shown.top
  const scrolls = groupStyle.overflowY === 'auto' || groupStyle.overflowY === 'scroll'
  const overflow = Math.max(0, group.scrollHeight - group.clientHeight)
  // Where the group's scroll sets a place, that place may differ from the edge it is asked against by up to one pixel: an
  // engine can rest a scroll on a whole pixel while the boxes lie in parts of a pixel. Only the `reach` phase's comparisons
  // of such a place use it, and each failure still prints both figures. The rest of the group's checks keep their bounds.
  const scrollPixel = 1

  /** Where every box other than the group scrolls, and the window and the visual viewport. */
  const others = (): string => {
    const scrolled: string[] = []
    for (const element of Array.from(document.querySelectorAll<HTMLElement>('*'))) {
      if (element === group) continue
      if (element.scrollTop !== 0 || element.scrollLeft !== 0) {
        scrolled.push(`${describe(element)}@${String(element.scrollLeft)},${String(element.scrollTop)}`)
      }
    }
    const view = window.visualViewport
    const seen = view === null ? 'none' : [view.offsetLeft, view.offsetTop, view.pageLeft, view.pageTop].map(String).join(',')
    return `${scrolled.join(' ')} | window ${String(window.scrollX)},${String(window.scrollY)} | viewport ${seen}`
  }

  // The group's controls and facts, in the order of the markup: a control is what a finger takes (a part of a control is
  // that control); a fact is a box with text of its own. A box too small to see, and a live region kept for assistive
  // tools, are not drawn parts.
  const controlSelector = 'button, a[href], input, select, textarea, summary, [role="button"], [role="switch"], [role="tab"], [role="link"]'
  const wording = (node: Element): string => `"${(node.getAttribute('aria-label') ?? node.textContent ?? '').trim().slice(0, 32)}"`
  type Part = { name: string; kind: 'control' | 'fact'; node: Element }
  const found: Part[] = []
  for (const node of Array.from(group.querySelectorAll('*'))) {
    const at = node.getBoundingClientRect()
    if (node.getClientRects().length === 0 || at.width < 2 || at.height < 2) continue
    if (getComputedStyle(node).visibility === 'hidden' || node.closest('.visually-hidden') !== null) continue
    if (node.matches(controlSelector)) {
      found.push({ name: `${describe(node)} ${wording(node)}`, kind: 'control', node })
    } else if (
      node.closest(controlSelector) === null &&
      Array.from(node.childNodes).some((child) => child.nodeType === Node.TEXT_NODE && (child.textContent ?? '').trim() !== '')
    ) {
      found.push({ name: `${describe(node)} ${wording(node)}`, kind: 'fact', node })
    }
  }

  /** Between a part and the group no box scrolls or holds a bound of its own: exactly one box scrolls, the group. */
  const oneScroll = (part: Part): void => {
    for (let up = part.node.parentElement; up !== null && up !== group; up = up.parentElement) {
      const own = getComputedStyle(up)
      if (own.display === 'contents') continue
      const cuts = own.overflowY !== 'visible' && up.scrollHeight > up.clientHeight + 1
      const bounded = own.overflowY !== 'visible' && own.maxBlockSize !== 'none'
      if (cuts || bounded) {
        problems.push(
          `${part.name}: ${describe(up)} stands between it and the group with a scroll or a bound of its own (overflow-y ${own.overflowY}, max block size ${own.maxBlockSize}, shows ${fig(up.clientHeight)} of ${fig(up.scrollHeight)} px); between a part of the group and the foot exactly one box scrolls, and it is the group`
        )
      }
    }
  }
  const lineOf = (part: Part): { top: number; bottom: number } => {
    const at = part.node.getBoundingClientRect()
    const own = getComputedStyle(part.node)
    const height = px(own.lineHeight) || px(own.fontSize) * 1.25
    const top = at.top + px(own.borderTopWidth) + px(own.paddingTop)
    return { top, bottom: top + Math.min(at.height, height) }
  }

  if (ask.phase === 'rest') {
    // A finger can take the group: where it holds anything it is at least one target tall (or as tall as what it holds),
    // it scrolls on the block axis where it holds more than it shows, and no box from it up to the session refuses a pan
    // on that axis.
    if (group.clientHeight < Math.min(target, group.scrollHeight) - 0.5) {
      problems.push(`the group shows ${fig(group.clientHeight)} px of ${fig(group.scrollHeight)} px, under one target of ${fig(target)} px`)
    }
    if (overflow > 1) {
      if (!scrolls) problems.push(`the group holds ${fig(group.scrollHeight)} px and shows ${fig(group.clientHeight)} px, and its overflow-y is ${groupStyle.overflowY}: it does not scroll on the block axis`)
      for (let up: Element | null = group; up !== null; up = up === session ? null : up.parentElement) {
        const action = getComputedStyle(up).touchAction
        const allows = action === 'auto' || action === 'manipulation' || /pan-(y|up|down)/.test(action)
        if (!allows) problems.push(`${describe(up)} has touch-action ${action}: a finger cannot pan the group on the block axis`)
      }
    }
    // The rest: the group's scroll is at its start, and one whole line of its first part shows.
    if (group.scrollTop > 0.5) problems.push(`the group rests at ${fig(group.scrollTop)} px, not at its start`)
    const first = found[0]
    if (first === undefined) {
      problems.push('the group has a box and shows no part')
    } else {
      const line = lineOf(first)
      if (line.top < shown.top - 0.5 || line.bottom > shown.bottom + 0.5) {
        problems.push(
          `at rest the first line of ${first.name} (${fig(line.top)} to ${fig(line.bottom)}) is not whole in the window of the group (${fig(shown.top)} to ${fig(shown.bottom)})`
        )
      }
    }
    for (const part of found) oneScroll(part)
    for (const part of ask.asked) {
      if (!group.contains(part.node)) problems.push(`${part.name} stands outside the group`)
      else if (part.node.getClientRects().length === 0) problems.push(`${part.name} has no box`)
    }
  }

  if (ask.phase === 'reach') {
    // Each asked part, then each other part that the group draws, by ONE setting of the group's scroll from the part's
    // offset (never a scroll into view, which moves other boxes): no other box and no viewport moves, and the part is
    // in the window.
    const asked: Part[] = ask.asked.map((part) => ({ name: part.name, kind: part.kind, node: part.node }))
    const parts = [...asked, ...found.filter((part) => !asked.some((each) => each.node === part.node))].slice(0, 24)
    for (const part of parts) {
      if (!group.contains(part.node)) {
        problems.push(`${part.name} stands outside the group`)
        continue
      }
      if (part.node.getClientRects().length === 0) {
        problems.push(`${part.name} has no box`)
        continue
      }
      oneScroll(part)
      const before = others()
      const offset = part.node.getBoundingClientRect().top - box.top + group.scrollTop
      if (scrolls) group.scrollTo({ top: Math.min(Math.max(0, offset), overflow), behavior: 'instant' })
      const after = others()
      if (after !== before) problems.push(`${part.name}: one setting of the group's scroll moved another box or the viewport (${before} became ${after})`)
      const now = part.node.getBoundingClientRect()
      const state = `${part.kind} ${part.name}: height ${fig(now.height)}, window ${fig(windowHeight)}, the group at ${fig(group.scrollTop)} of ${fig(overflow)}`
      if (part.kind === 'control') {
        const cut = { top: Math.max(now.top, shown.top), bottom: Math.min(now.bottom, shown.bottom) }
        const visible = Math.max(0, cut.bottom - cut.top)
        const need = Math.min(now.height, target)
        lines.push(`GROUP-REACH ${state}, visible ${fig(visible)}, one target ${fig(target)}`)
        if (visible < need - scrollPixel) {
          problems.push(`${part.name}: ${fig(visible)} px of its ${fig(now.height)} px show in the window of ${fig(windowHeight)} px, under the smaller of its height and one target (${fig(need)} px)`)
        }
        if (now.height <= windowHeight + 0.5 && visible < now.height - scrollPixel) {
          problems.push(`${part.name} is not taller than the window of the group and is not whole in it (${fig(visible)} of ${fig(now.height)} px)`)
        }
        if (visible > 0) {
          const x = Math.min(Math.max(now.left + now.width / 2, box.left + 0.5), box.right - 0.5)
          const y = (cut.top + cut.bottom) / 2
          const hit = document.elementFromPoint(x, y)
          if (hit === null || !part.node.contains(hit)) {
            problems.push(`a hit test at the centre of the visible part of ${part.name} (${fig(x)}, ${fig(y)}) finds ${hit === null ? 'nothing' : describe(hit)}`)
          }
        }
      } else {
        const line = lineOf(part)
        const tall = line.bottom - line.top
        lines.push(
          `GROUP-REACH ${state}, first line ${fig(line.top)} to ${fig(line.bottom)} (height ${fig(tall)}) in the window ${fig(shown.top)} to ${fig(shown.bottom)} (height ${fig(windowHeight)})`
        )
        if (tall <= windowHeight + 0.5) {
          if (line.top < shown.top - scrollPixel || line.bottom > shown.bottom + scrollPixel) {
            problems.push(`the first line of ${part.name} (${fig(line.top)} to ${fig(line.bottom)}, height ${fig(tall)}) is not whole in the window of the group (${fig(shown.top)} to ${fig(shown.bottom)}, height ${fig(windowHeight)})`)
          }
        } else {
          // A line taller than the window cannot lie whole in it. The one scroll brings its top to the window's top, so the
          // window shows the line from its top over the window's whole height; a further scroll of the same box brings its
          // foot to the window's foot. Every part of the line is read by the group's scroll and by no other box.
          const from = `the first line of ${part.name} (height ${fig(tall)}) is taller than the window of the group (height ${fig(windowHeight)})`
          if (Math.abs(line.top - shown.top) > scrollPixel) {
            problems.push(`${from}, and one scroll of the group does not bring its top to the top of the window (the line starts at ${fig(line.top)}, the window at ${fig(shown.top)})`)
          } else {
            const held = others()
            if (scrolls) group.scrollTo({ top: Math.min(group.scrollTop + (line.bottom - shown.bottom), overflow), behavior: 'instant' })
            if (others() !== held) problems.push(`${from}: a further scroll of the group moved another box or the viewport (${held} became ${others()})`)
            const foot = lineOf(part)
            lines.push(`GROUP-REACH ${state}, the same line after a further scroll of the group to ${fig(group.scrollTop)} of ${fig(overflow)}: ${fig(foot.top)} to ${fig(foot.bottom)} in the window ${fig(shown.top)} to ${fig(shown.bottom)}`)
            if (Math.abs(foot.bottom - shown.bottom) > scrollPixel) {
              problems.push(`${from}, and a further scroll of the group does not bring its foot to the foot of the window (the line ends at ${fig(foot.bottom)}, the window at ${fig(shown.bottom)})`)
            }
          }
        }
      }
    }
    if (scrolls) group.scrollTo({ top: 0, behavior: 'instant' })
  }

  /** A place inside the group's window where a touch lands on the group or on a part of it. */
  const pick = (): { x: number; y: number } | null => {
    for (const along of [0.85, 0.5, 0.2]) {
      for (const across of [0.5, 0.2, 0.8]) {
        const x = box.left + box.width * across
        const y = shown.top + windowHeight * along
        const met = document.elementFromPoint(x, y)
        if (met !== null && group.contains(met)) return { x, y }
      }
    }
    return null
  }
  return { boxed: true, problems, lines, scrollTop: group.scrollTop, overflow, windowTop: shown.top, windowHeight, others: others(), point: pick() }
}

/** The parts that a case asks for, each with the page's own element for it. */
type AskedParts = Array<{ name: string; kind: 'control' | 'fact'; node: ElementHandle<SVGElement | HTMLElement> }>

/** Runs [`analyse`] in the page. */
function readGroup(page: Page, phase: GroupAsk['phase'], asked: AskedParts): Promise<GroupRead> {
  return page.evaluate(analyse, { phase, asked })
}

/**
 * The group's one scroll as a finger makes it, where the engine allows it: a touch gesture over the group's window (made
 * with touch emulation on, as a phone has it), which must move the group's scroll and no other box. A script's scroll reaches a box that no finger can scroll (one with
 * `touch-action: none`), so it proves nothing about a finger; where the engine has no touch gesture the group's overflow
 * and touch action, which `analyse` asks, stand beside the script's scroll. That the engine has one is measured, not
 * assumed: a scroll box that the check puts in the page must move under the same finger first. A finger that then moves
 * the group by nothing fails with the figures of the group, of the place where the finger starts and what a hit test
 * finds there, and of what the page saw of the finger.
 */
async function expectTouchScroll(page: Page, what: string, rest: GroupRead): Promise<void> {
  const sized = page.viewportSize()
  const size = `${String(sized?.width)}x${String(sized?.height)}`
  if (rest.overflow <= 1) {
    console.log(`GROUP-TOUCH ${size}, ${what}: the group holds no more than it shows, so there is nothing for a finger to scroll`)
    return
  }
  expect(rest.point, `${what}: a touch lands on the group inside its window`).not.toBeNull()
  const engine = page.context().browser()?.browserType().name() ?? 'unknown'
  if (engine !== 'chromium' || rest.point === null) {
    console.log(`GROUP-TOUCH ${size}, ${what}: ${engine} makes no touch gesture here; the group's overflow and touch action are asked beside a scripted scroll`)
    return
  }
  const client = await page.context().newCDPSession(page)
  try {
    // The page is a touch screen's for the gesture, as it is for a person who holds a phone: the engine turns a touch
    // into a scroll of a box only where it has a touch screen. The setting is taken back after the gesture.
    await client.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 1 })
    // Before the group is asked, a scroll box of the check's own is asked the same way: where no finger of the engine
    // moves that box, the engine makes no touch gesture here and the group is asked as in an engine that has none.
    const control = await moveControlBox(page, client)
    if (control.way === null) {
      console.log(`GROUP-TOUCH ${size}, ${what}: no touch gesture moves a scroll box of the check's own here (${control.said}); the group's overflow and touch action are asked beside a scripted scroll`)
      return
    }
    // The page is read again with the touch screen on: its layout may answer to it.
    const ready = await readGroup(page, 'look', [])
    expect(ready.point, `${what}: with the touch screen on, a touch lands on the group inside its window`).not.toBeNull()
    if (ready.point === null) return
    if (ready.overflow <= 1) {
      console.log(`GROUP-TOUCH ${size}, ${what}: with the touch screen on the group holds no more than it shows, so there is nothing for a finger to scroll`)
      return
    }
    // The finger moves up, so the group's content moves up and its scroll grows.
    const distance = Math.max(8, Math.min(ready.overflow, ready.windowHeight * 0.6, ready.point.y - ready.windowTop - 4))
    await page.evaluate(watchFinger)
    try {
      await sendFinger(client, control.way, ready.point, distance)
    } catch (error) {
      console.log(`GROUP-TOUCH ${size}, ${what}: the engine refused a touch gesture (${error instanceof Error ? error.message : String(error)}); the group's overflow and touch action are asked beside a scripted scroll`)
      return
    }
    const reached = await page
      .waitForFunction((least) => (document.querySelector<HTMLElement>('.m-session > .ms-above')?.scrollTop ?? 0) > least, ready.scrollTop + 1, { timeout: 5_000 })
      .then(
        () => true,
        () => false
      )
    const moved = await readGroup(page, 'look', [])
    // A finger that moved nothing says why: the figures of the group, of the place and of what the page saw come with it.
    const figures = reached
      ? ''
      : ` (${await page.evaluate(touchFigures, { x: ready.point.x, y: ready.point.y, distance, way: control.way })}; a scroll box of the check's own: ${control.said})`
    expect(moved.scrollTop, `${what}: a touch gesture over the group moves the group's scroll${figures}`).toBeGreaterThan(ready.scrollTop + 1)
    expect(moved.others, `${what}: a touch gesture over the group moves no other box and no viewport`).toBe(ready.others)
    console.log(`GROUP-TOUCH ${size}, ${what}: a ${control.way} of ${distance.toFixed(1)} px moved the group from ${ready.scrollTop.toFixed(1)} to ${moved.scrollTop.toFixed(1)} of ${ready.overflow.toFixed(1)}`)
  } finally {
    await page.evaluate(stopWatching).catch(() => undefined)
    await client.send('Emulation.setTouchEmulationEnabled', { enabled: false })
    await client.detach()
  }
}

/** How a finger reaches the page: the engine's own scroll gesture, or the touch events that a finger makes. */
type FingerWay = 'scroll gesture' | 'touch events'

declare global {
  interface Window {
    /** What the page saw while a finger moved over it; set by [`watchFinger`] and taken away by [`stopWatching`]. */
    touchSeenByCheck?: { counts: Map<string, number>; scrolled: string[]; stop: () => void }
  }
}

/** Moves a finger up from a point of the page by `distance` px, the way that the engine takes. */
async function sendFinger(client: CDPSession, way: FingerWay, from: { x: number; y: number }, distance: number): Promise<void> {
  if (way === 'scroll gesture') {
    // A positive distance scrolls up (the finger moves down), so the finger's upward move is negative.
    await client.send('Input.synthesizeScrollGesture', {
      x: from.x,
      y: from.y,
      yDistance: -distance,
      gestureSourceType: 'touch',
      speed: 1200,
      preventFling: true
    })
    return
  }
  const steps = 10
  await client.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: from.x, y: from.y, id: 1 }] })
  for (let step = 1; step <= steps; step += 1) {
    await client.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: from.x, y: from.y - (distance * step) / steps, id: 1 }] })
  }
  await client.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] })
}

/** Puts a small scroll box that holds more than it shows over the top-left corner of the page, and gives the point inside it. */
const placeControlBox = (): { x: number; y: number } | null => {
  const box = document.createElement('div')
  box.dataset.touchControl = ''
  box.style.cssText = 'position:fixed;top:0;left:0;width:96px;height:96px;overflow-y:auto;overscroll-behavior:contain;z-index:2147483647;background:#fff'
  const filler = document.createElement('div')
  filler.style.height = '600px'
  box.appendChild(filler)
  document.documentElement.appendChild(box)
  const at = { x: 48, y: 48 }
  const met = document.elementFromPoint(at.x, at.y)
  return met !== null && box.contains(met) ? at : null
}

/**
 * Asks the engine's two ways of a finger, in this order, to move a scroll box that the check puts in the page and takes
 * away again. The way that moves it is the one used on the group; none moving it says that the engine makes no touch
 * gesture that scrolls here. `said` tells what each did.
 */
async function moveControlBox(page: Page, client: CDPSession): Promise<{ way: FingerWay | null; said: string }> {
  const at = await page.evaluate(placeControlBox)
  if (at === null) return { way: null, said: 'the check could not place it under a finger' }
  const said: string[] = []
  try {
    for (const way of ['scroll gesture', 'touch events'] as const) {
      try {
        await sendFinger(client, way, at, 40)
      } catch (error) {
        said.push(`the ${way} was refused (${error instanceof Error ? error.message : String(error)})`)
        continue
      }
      const moved = await page
        .waitForFunction(() => (document.querySelector<HTMLElement>('[data-touch-control]')?.scrollTop ?? 0) > 1, undefined, { timeout: 2_000 })
        .then(
          () => true,
          () => false
        )
      said.push(`the ${way} ${moved ? 'moves' : 'does not move'} it`)
      if (moved) return { way, said: said.join(', ') }
      await page.evaluate(() => {
        const box = document.querySelector<HTMLElement>('[data-touch-control]')
        if (box !== null) box.scrollTop = 0
      })
    }
    return { way: null, said: said.join(', ') }
  } finally {
    await page.evaluate(() => {
      document.querySelector('[data-touch-control]')?.remove()
    })
  }
}

/** Counts what the page receives of a finger and which boxes scroll, until [`stopWatching`]. Runs inside the page. */
const watchFinger = (): void => {
  const counts = new Map<string, number>()
  const scrolled: string[] = []
  const types = ['touchstart', 'touchmove', 'touchend', 'touchcancel', 'pointerdown', 'pointercancel', 'pointerup']
  const count = (event: Event): void => {
    counts.set(event.type, (counts.get(event.type) ?? 0) + 1)
  }
  const scroll = (event: Event): void => {
    const target = event.target
    const label = target instanceof Element ? `${target.tagName.toLowerCase()}${Array.from(target.classList).slice(0, 2).map((each) => `.${each}`).join('')}` : 'the document'
    if (!scrolled.includes(label)) scrolled.push(label)
  }
  for (const type of types) document.addEventListener(type, count, { capture: true, passive: true })
  document.addEventListener('scroll', scroll, { capture: true, passive: true })
  window.touchSeenByCheck = {
    counts,
    scrolled,
    stop: () => {
      for (const type of types) document.removeEventListener(type, count, { capture: true })
      document.removeEventListener('scroll', scroll, { capture: true })
    }
  }
}

/** Ends [`watchFinger`]. Runs inside the page. */
const stopWatching = (): void => {
  window.touchSeenByCheck?.stop()
  delete window.touchSeenByCheck
}

/**
 * What a finger that moved the group by nothing met, in words: what the group holds and shows, where the finger started
 * and what a hit test finds there and up to the group (each with its touch action, its overflow and its heights), what
 * stands at the finger's end, the boxes above the group that have a touch action of their own, whether a script moves the
 * group, and what the page saw (touch events, pointer events, the boxes that scrolled). Runs inside the page; it leaves
 * the group where it was.
 */
const touchFigures = ({ x, y, distance, way }: { x: number; y: number; distance: number; way: string }): string => {
  const group = document.querySelector<HTMLElement>('.m-session > .ms-above')
  if (group === null) return 'the group is not in the page'
  const fig = (value: number): string => (Math.round(value * 10) / 10).toFixed(1)
  const name = (node: Element): string =>
    `${node.tagName.toLowerCase()}${Array.from(node.classList)
      .slice(0, 2)
      .map((each) => `.${each}`)
      .join('')}`
  const own = (node: Element): string => {
    const style = getComputedStyle(node)
    return `${name(node)} [touch-action ${style.getPropertyValue('touch-action')}, overflow-y ${style.getPropertyValue('overflow-y')}, ${String(node.scrollHeight)} of ${String(node.clientHeight)} px]`
  }
  const met: string[] = []
  for (let node: Element | null = document.elementFromPoint(x, y); node !== null; node = node.parentElement) {
    met.push(own(node))
    if (node === group) break
  }
  const end = document.elementFromPoint(x, y - distance)
  const above: string[] = []
  for (let node = group.parentElement; node !== null; node = node.parentElement) {
    const action = getComputedStyle(node).getPropertyValue('touch-action')
    if (action !== 'auto') above.push(`${name(node)} touch-action ${action}`)
  }
  const before = group.scrollTop
  group.scrollTo({ top: group.scrollHeight, behavior: 'instant' })
  const scripted = group.scrollTop
  group.scrollTo({ top: before, behavior: 'instant' })
  const seen = window.touchSeenByCheck
  const counted = seen === undefined ? 'nothing' : Array.from(seen.counts, ([type, times]) => `${type} ${String(times)}`).join(', ') || 'no touch or pointer event'
  const scrolled = seen === undefined || seen.scrolled.length === 0 ? 'no box' : seen.scrolled.join(', ')
  const style = getComputedStyle(group)
  return [
    `the group holds ${String(group.scrollHeight)} px and shows ${String(group.clientHeight)} px (overflow-y ${style.getPropertyValue('overflow-y')}, touch-action ${style.getPropertyValue('touch-action')}, overscroll-behavior-y ${style.getPropertyValue('overscroll-behavior-y')})`,
    `the ${way} starts at ${fig(x)}, ${fig(y)} and moves ${fig(distance)} px up`,
    `a hit test at the start finds ${met.join(' in ') || 'nothing'}`,
    `at the end it finds ${end === null ? 'nothing' : name(end)}`,
    `boxes above the group with a touch action of their own: ${above.join(', ') || 'none'}`,
    `a script moves the group from ${fig(before)} to ${fig(scripted)}`,
    `the page saw ${counted}; scrolled: ${scrolled}; touch points ${String(navigator.maxTouchPoints)}`
  ].join('; ')
}

/**
 * Asks the group above the field's line whether a person can reach all of it, by the group's one scroll.
 *
 * Before any scroll the group's scroll is at its start and one whole line of its first part shows; it is at least one
 * target tall where it holds anything, scrolls on the block axis, and no box up to the session refuses a pan on that
 * axis. Between each of its parts and the foot exactly one box scrolls, and it is the group (a reasons box with a scroll
 * or a bound of its own fails). A finger can take it: where the engine makes a touch gesture the gesture moves the
 * group's scroll and no other box. Then each part is reached by ONE setting of the group's scroll, from the part's offset:
 * no other box and no viewport moves, a control's visible part is at least the smaller of its height and one target
 * (the whole control where it is not taller than the window) and a hit test at the centre of that part finds it, and a
 * fact's first line lies whole in the window (where the line is taller than the window, the one scroll brings its top to
 * the window's top and a further scroll of the group brings its foot to the window's foot; both heights are printed).
 * The parts in `required` come from the state of the page: one that has no box fails. Every other control and fact that
 * the group draws is asked too. Ends with the group at its start.
 */
export async function expectGroupAccess(page: Page, what: string, required: readonly GroupPart[] = []): Promise<void> {
  const sized = page.viewportSize()
  const size = `${String(sized?.width)}x${String(sized?.height)}`
  const missing: string[] = []
  const asked: AskedParts = []
  for (const [name, locator, kind] of required) {
    if ((await locator.count()) === 0) missing.push(`${name} is not in the page`)
    else asked.push({ name, kind, node: await locator.first().elementHandle() })
  }
  expect(missing, `${what}: every part of the group that the state requires is in the page`).toEqual([])
  const rest = await readGroup(page, 'rest', asked)
  if (!rest.boxed) {
    console.log(`GROUP-REACH ${size}, ${what}: the group holds nothing that shows`)
    expect(rest.problems, `${what}: the group has no box, so each required part fails`).toEqual([])
    return
  }
  expect(rest.problems, `${what}: the group at rest, one scroll that a finger can take`).toEqual([])
  await expectTouchScroll(page, what, rest)
  const reach = await readGroup(page, 'reach', asked)
  for (const line of reach.lines) console.log(line.replace('GROUP-REACH ', `GROUP-REACH ${size}, ${what}: `))
  expect(reach.problems, `${what}: each control and each fact of the group is reached by one scroll of the group`).toEqual([])
}

/**
 * Without a keyboard the body's parts stand where a finger finds them: a hit test at the centre of each tab of the switch
 * row finds the tab, and, where the floors of the parts fit the room, a hit test at the centre of the terminal's one row
 * finds that row or the terminal's grid that holds it (not the switch row that stands over the end of the body). A
 * passing message that stands over the body is waited out first. Where the floors cannot fit, the body is
 * given less than its floor and its one row is not asked; its figures are printed.
 */
export async function expectBodyFound(page: Page, sums: RoomSums, what: string): Promise<void> {
  if (sums.covered > 0) {
    console.log(`BODY-FOUND ${what}: a keyboard stands, so the body without a keyboard is not asked`)
    return
  }
  // A passing message lies over the top of the body for the time that it stands, and it leaves by itself: the body is
  // asked once it has gone.
  await expect(page.locator('.m-shell > .toast'), `${what}: no passing message stands over the body`).toHaveCount(0, { timeout: 20_000 })
  const read = await page.evaluate(() => {
    const body = document.querySelector<HTMLElement>('.ms-body')
    if (body === null) throw new Error('the session body is not in the page')
    const shown = body.getBoundingClientRect()
    const slot = body.querySelector<HTMLElement>(':scope > .ms-switch')
    const cover = slot !== null && getComputedStyle(slot).display !== 'none' ? slot.getBoundingClientRect().bottom : shown.top
    const describe = (node: Element | null): string => (node === null ? 'nothing' : `${node.tagName.toLowerCase()}.${String(node.className)}`)
    const missed: string[] = []
    for (const tab of Array.from(body.querySelectorAll<HTMLElement>(':scope > .ms-switch [role="tab"]'))) {
      const box = tab.getBoundingClientRect()
      const hit = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2)
      if (hit === null || hit.closest('[role="tab"]') !== tab) {
        missed.push(`${(tab.textContent ?? '').trim()} (a hit test at its centre finds ${describe(hit)})`)
      }
    }
    // The terminal's one row: the last row whose box lies whole inside what the body shows under its switch row.
    const rows = Array.from(document.querySelectorAll<HTMLElement>('[data-testid="mobile-terminal-line"]'))
    const whole = rows.filter((row) => {
      const box = row.getBoundingClientRect()
      return box.top >= cover - 0.5 && box.bottom <= shown.bottom + 0.5
    })
    const row = whole.at(-1) ?? null
    let rowFinds = 'no row of the terminal lies whole under the switch row inside the body'
    if (row !== null) {
      const box = row.getBoundingClientRect()
      const hit = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2)
      // A row is an inline box that covers only its glyphs, so a hit test at the centre of a row that is blank there finds
      // the grid that holds the row: the terminal itself. What the point asks is that nothing else lies over the row (the
      // switch row, a notice), so the answer is the row or the terminal's own grid.
      const surface = document.querySelector<HTMLElement>('[data-testid="mobile-terminal"]')
      rowFinds = hit !== null && (row.contains(hit) || surface?.contains(hit) === true) ? 'found' : `a hit test at its centre finds ${describe(hit)}`
    }
    return {
      missed,
      rowFinds,
      said: `the body ${shown.height.toFixed(1)} px from ${shown.top.toFixed(1)} to ${shown.bottom.toFixed(1)}, its switch row ends at ${cover.toFixed(1)}, ${String(whole.length)} of ${String(rows.length)} rows of the terminal lie whole under it`
    }
  })
  const sized = page.viewportSize()
  console.log(`BODY-FOUND ${String(sized?.width)}x${String(sized?.height)}, ${what}: tabs missed ${String(read.missed.length)}, the terminal's one row ${read.rowFinds}; ${read.said}`)
  expect(read.missed, `${what}: a hit test at the centre of each tab of the switch row finds the tab; ${read.said}`).toEqual([])
  if (sums.fits) {
    expect(read.rowFinds, `${what}: the floors fit, so a hit test at the centre of the terminal's one row finds it; ${read.said}; ${sums.said}`).toBe('found')
  }
}
