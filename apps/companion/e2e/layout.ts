/**
 * The one measure of text that runs out of its box.
 *
 * A box does not say where its text is drawn when the text runs out of it, so a check that reads
 * element boxes passes a long word that spills over a card's edge. This reads the page the way the
 * eye does: the box of every element under a root, and every line of every piece of text, each held
 * to the screen and to the root's own box, and a line of text to the box that lays it out. What lies
 * inside a box that scrolls sideways is meant to lie outside the screen and the root, so it is held
 * to the box that lays it out only.
 */

import { expect, type Page } from '@playwright/test'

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
 * The room a session has and what its parts need of it at their least, read from the page as it stands.
 *
 * The room is the session's height from its top edge, under the top bar, to the keyboard's top edge (to the
 * window's foot where no keyboard stands). The parts' floors are the switch row (or, where none is drawn, the room
 * kept for it), one row of the terminal (the conversation's body keeps the switch row alone), and in the foot the
 * status line at one line, the composer as drawn (the reasons above the field at their bound, which the box scrolls
 * inside, then the field's line, the state of the last send and the files on the draft), the key row, the place of
 * the program's field, and the air between and around them as the page has trimmed it.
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
  /** Where the keyboard's top edge lies, in px from the top of the window. */
  readonly keyboardTop: number
  /** What the keyboard covers, in px: 0 where none stands. */
  readonly covered: number
  /** Whether a switch is drawn in the switch row. */
  readonly switchDrawn: boolean
  /** The figures in words, for a message: the branch that a case takes and what it is measured from. */
  readonly said: string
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
          for (const child of boxesIn(footBody)) {
            const style = getComputedStyle(child)
            if (style.display === 'none' || style.position === 'absolute') continue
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
                    : child.className,
                floor: height
              })
            }
          }
          const footGap = px(getComputedStyle(footBody).rowGap)
          const sessionGap = px(getComputedStyle(session).rowGap)
          const air = sessionGap + footPadding + footGap * Math.max(0, rows.length - 1)
          const floors = bodyFloor + air + rows.reduce((sum, row) => sum + row.floor, 0)
          const fits = floors <= room + 0.5
          const bodyHeight = body.getBoundingClientRect().height
          const said =
            `${fits ? 'the sum fits' : 'the sum cannot fit'}: floors ${tenth(floors).toFixed(1)} px over a room of ${tenth(room).toFixed(1)} px ` +
            `(switch row ${tenth(switchRow).toFixed(1)}, terminal row ${tenth(terminalRow).toFixed(1)}, ` +
            `${rows.map((row) => `${row.name} ${tenth(row.floor).toFixed(1)}`).join(', ')}, air ${tenth(air).toFixed(1)}; ` +
            `the body is given ${tenth(bodyHeight).toFixed(1)} px of a floor of ${tenth(bodyFloor).toFixed(1)}, the keyboard's top edge at ${tenth(keyboardTop).toFixed(1)})`
          return {
            fits,
            room: tenth(room),
            floors: tenth(floors),
            bodyFloor: tenth(bodyFloor),
            bodyHeight: tenth(bodyHeight),
            keyboardTop: tenth(keyboardTop),
            covered: tenth(covered),
            switchDrawn,
            said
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
  const sized = page.viewportSize()
  console.log(`ROOM-SUMS ${String(sized?.width)}x${String(sized?.height)}, ${what}: ${sums.said}`)
  const placed = await page.evaluate(() => {
    const px = (value: string): number => Number.parseFloat(value) || 0
    const shell = document.querySelector<HTMLElement>('.m-shell')
    const foot = document.querySelector<HTMLElement>('.m-session > .m-composer')
    if (shell === null || foot === null) throw new Error('the session or its foot is not in the page')
    const covered = px(getComputedStyle(document.documentElement).getPropertyValue('--keyboard'))
    const keyboardTop = shell.getBoundingClientRect().bottom - covered
    const footBox = foot.getBoundingClientRect()
    const named = [
      ['the status line', '.ms-thin-row'],
      ['the composer', '.ms-compose'],
      ["the field's line", '.ms-composer-line'],
      ['the key row', '.ms-keyrow'],
      ["the program's field", '.ms-program']
    ] as const
    const problems: string[] = []
    for (const [name, selector] of named) {
      const node = foot.querySelector<HTMLElement>(selector)
      if (node === null) continue
      const style = getComputedStyle(node)
      // A group that takes no box of its own (the composer's rows in the conversation) has nothing to place.
      if (style.display === 'none' || style.display === 'contents' || style.position === 'absolute') continue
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
    return problems
  })
  expect(placed, `${what}: nothing of the foot lies under the keyboard or outside the foot; ${sums.said}`).toEqual([])
  if (sums.fits) {
    expect(
      sums.bodyHeight,
      `${what}: the sum fits, so the body keeps its floor of ${sums.bodyFloor.toFixed(1)} px; ${sums.said}`
    ).toBeGreaterThanOrEqual(sums.bodyFloor - 0.5)
    return { keyboardClosed: false }
  }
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
          missed.push(`${(tab.textContent ?? '').trim()} (centre at ${y.toFixed(1)}, the body shows ${shown.top.toFixed(1)} to ${bottom.toFixed(1)})`)
        }
      }
      return missed
    })
  // Where the row stands in reach as the page left it, nothing scrolls. Where it does not (the foot is taller than the
  // room and the session has been carried up under the top bar), one scroll of the session view, the body and the
  // scrolling area that holds it, to their start.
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
