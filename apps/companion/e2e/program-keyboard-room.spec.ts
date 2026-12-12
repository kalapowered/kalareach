/**
 * The terminal's line under the program's keyboard, on the phone.
 *
 * A person who takes control of a terminal types to the program, and the line that the program draws (the
 * echo, the prompt) is what they read. At 320 points wide with the largest text and the keyboard up, the row of
 * the view's control stands over the terminal's one row. These cases measure that line by its own box: the
 * cursor's cell, and the parts around it (the switch row over it, the keyboard under it).
 *
 * The program's screen is the fake host's; the cursor is put on the last line that the frame holds, as a program
 * that has just drawn its prompt puts it.
 */

import { expect, test, type Page } from './page-errors'

import { RECORD_VERSION, SUBMISSIONS_KEY } from '../src/mobile/model/store'
import type { Submission } from '../src/model/receipts'

import { keyboard } from './keyboard'

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** The keyboard's height over the window's foot, as the cases of the foot's room take it. */
const COVERED = 260

/**
 * The phone screens and text sizes at which the line is measured, and whether the layout leaves the notices stack room
 * for its one notice (where sending is held back): at 320 by 568 with the largest text it leaves a strip, less than one
 * row, which draws nothing; on the other two the stack holds its notice with a control.
 */
const SCREENS = [
  { width: 320, height: 568, scale: '312%', room: false },
  { width: 320, height: 720, scale: '312%', room: true },
  { width: 320, height: 720, scale: '200%', room: true }
] as const

type Screen = (typeof SCREENS)[number]

type Surface = 'ios' | 'android'

/** The two ends of a box on the block axis, in the window's pixels. */
interface Edges {
  readonly top: number
  readonly bottom: number
}

/** The cursor's cell: its box, and the line and column that the frame gave it. */
interface Cell extends Edges {
  readonly left: number
  readonly right: number
  readonly line: number
  readonly column: number
}

/** What the page shows of the terminal's line and the parts around it, each read from its own box. */
interface Room {
  /** The window's foot and the keyboard's top edge. */
  readonly windowFoot: number
  readonly keyboardTop: number
  /** How far the main area is scrolled, and how far the body rests from its end. */
  readonly mainScroll: number
  readonly bodyFromEnd: number
  /** The body (its box, and its height without borders), and what it holds. */
  readonly body: Edges & { readonly height: number; readonly holds: number }
  /** The switch row: its slot with the space under it, the segmented frame in it, and the Chat tab. */
  readonly switchRow: Edges & { readonly height: number }
  readonly frame: Edges
  readonly chat: Edges & { readonly left: number; readonly right: number }
  /** The notices stack's height, which holds the space under it (0 where the layout leaves it none), the height of its control, whether its notices are drawn, and the view's floor. */
  readonly notices: number
  readonly control: number
  readonly drawn: boolean
  readonly floor: number
  /** The terminal's surface inside its border. */
  readonly surface: Edges
  /** The grid: its top, its padding over and under the lines, and the pitch of a line. */
  readonly grid: { readonly top: number; readonly paddingTop: number; readonly paddingBottom: number; readonly pitch: number }
  readonly cell: Cell | null
  /** The status row and the key row (null where one has no box), and the height of one line of the status row. */
  readonly status: Edges | null
  readonly keys: (Edges & { readonly left: number; readonly right: number }) | null
  readonly statusLine: number
  readonly typing: string
}

/** Sets a person's own text size on the page before it loads. */
async function withTextSize(page: Page, size: string): Promise<void> {
  await page.addInitScript((scale) => {
    const apply = (): boolean => {
      const root = document.documentElement as HTMLElement | null
      if (root === null) return false
      root.style.fontSize = scale
      return true
    }
    if (!apply()) {
      new MutationObserver((_, observer) => {
        if (apply()) observer.disconnect()
      }).observe(document, { childList: true })
    }
  }, size)
}

/** Opens the phone with an action on `sessionId` whose outcome nobody has confirmed: sending is held back. */
async function withUnconfirmedAction(page: Page, sessionId: string): Promise<void> {
  const unconfirmed: Submission = {
    localId: `local:${sessionId}:1`,
    actionId: null,
    label: 'cargo test',
    text: 'cargo test',
    state: 'unknown',
    createdAtMs: 1,
    error: null
  }
  await page.addInitScript(
    ({ key, record }) => {
      localStorage.setItem(key, JSON.stringify(record))
    },
    { key: SUBMISSIONS_KEY, record: { version: RECORD_VERSION, value: [unconfirmed] } }
  )
}

/** Takes control of the open terminal, as the person does, and waits until the session has given it. */
async function takeControl(page: Page): Promise<void> {
  await page.getByRole('switch', { name: 'Take control' }).click()
  await expect(page.getByRole('switch', { name: 'Take control', checked: true })).toBeVisible()
  await expect
    .poll(async () => page.evaluate(() => window.krTestHost?.terminalViews.at(-1)?.control.state))
    .toBe('controlling')
}

/**
 * Reads the room until it has not changed for six frames (at most 240 of them): the keyboard comes up in steps, and
 * the body is kept at its end by the page's own watch of its sizes.
 */
function readRoom(page: Page): Promise<Room> {
  return page.evaluate(
    () =>
      new Promise<Room>((resolve, reject) => {
        const px = (value: string): number => Number.parseFloat(value) || 0
        const find = (selector: string, root: ParentNode = document): HTMLElement => {
          const node = root.querySelector<HTMLElement>(selector)
          if (node === null) throw new Error(`${selector} is not in the page`)
          return node
        }
        const edges = (node: Element | null): Edges | null => {
          if (node === null || node.getClientRects().length === 0) return null
          const box = node.getBoundingClientRect()
          return { top: box.top, bottom: box.bottom }
        }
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
        const read = (): Room => {
          const session = find('.m-session')
          const main = find('.m-main')
          const shell = find('.m-shell')
          const body = find('.ms-body')
          const slot = find(':scope > .ms-switch', body)
          const frame = find('.segmented', slot)
          const surface = find('.m-terminal')
          const grid = find('.m-terminal-grid')
          const tab = Array.from(slot.querySelectorAll<HTMLElement>('[role="tab"]')).find(
            (node) => (node.textContent ?? '').trim() === 'Chat'
          )
          if (tab === undefined) throw new Error('the Chat tab is not in the switch row')
          const covered = px(getComputedStyle(document.documentElement).getPropertyValue('--keyboard'))
          const bodyBox = body.getBoundingClientRect()
          const slotBox = slot.getBoundingClientRect()
          const frameBox = frame.getBoundingClientRect()
          const tabBox = tab.getBoundingClientRect()
          const surfaceBox = surface.getBoundingClientRect()
          const surfaceStyle = getComputedStyle(surface)
          const gridStyle = getComputedStyle(grid)
          const size = px(gridStyle.fontSize)
          const lineHeight = gridStyle.lineHeight
          const pitch = lineHeight.endsWith('px') ? px(lineHeight) : px(lineHeight) * size
          // The notices stack stands above the body, outside what scrolls, as a row of its own; it has a height only where
          // the layout leaves it one, and none where a keyboard leaves the session little room.
          const noticeSlot = session.querySelector<HTMLElement>(':scope > .ms-notices > .ms-banners:not([data-count="0"])')
          const cursor = document.querySelector<HTMLElement>('[data-testid="terminal-cursor"]')
          const cursorBox = cursor === null ? null : cursor.getBoundingClientRect()
          const statusRow = document.querySelector<HTMLElement>('.ms-thin-row')
          const keyRow = document.querySelector<HTMLElement>('.ms-keyrow')
          const keyBox = keyRow === null || keyRow.getClientRects().length === 0 ? null : keyRow.getBoundingClientRect()
          return {
            windowFoot: window.innerHeight,
            keyboardTop: shell.getBoundingClientRect().bottom - covered,
            mainScroll: main.scrollTop,
            bodyFromEnd: body.scrollHeight - body.clientHeight - body.scrollTop,
            body: { top: bodyBox.top, bottom: bodyBox.bottom, height: body.clientHeight, holds: body.scrollHeight },
            switchRow: {
              top: slotBox.top,
              bottom: slotBox.bottom,
              height: slotBox.height + px(getComputedStyle(slot).marginBottom)
            },
            frame: { top: frameBox.top, bottom: frameBox.bottom },
            chat: { top: tabBox.top, bottom: tabBox.bottom, left: tabBox.left, right: tabBox.right },
            // The stack's box: the gap under it is the end of its own content, so it is in this height.
            notices: noticeSlot === null ? 0 : noticeSlot.getBoundingClientRect().height,
            control: noticeSlot?.querySelector('.ms-banners-toggle')?.getBoundingClientRect().height ?? 0,
            drawn: noticeSlot !== null && getComputedStyle(noticeSlot.querySelector('.ms-banners-notices') ?? noticeSlot).visibility !== 'hidden',
            floor: probe(session, 'inline-size:1px;block-size:var(--terminal-floor, 0px)'),
            surface: {
              top: surfaceBox.top + px(surfaceStyle.borderTopWidth),
              bottom: surfaceBox.bottom - px(surfaceStyle.borderBottomWidth)
            },
            grid: {
              top: grid.getBoundingClientRect().top,
              paddingTop: px(gridStyle.paddingTop),
              paddingBottom: px(gridStyle.paddingBottom),
              pitch
            },
            cell:
              cursor === null || cursorBox === null
                ? null
                : {
                    top: cursorBox.top,
                    bottom: cursorBox.bottom,
                    left: cursorBox.left,
                    right: cursorBox.right,
                    line: Number(cursor.dataset.line),
                    column: Number(cursor.dataset.column)
                  },
            status: edges(statusRow),
            keys: keyBox === null ? null : { top: keyBox.top, bottom: keyBox.bottom, left: keyBox.left, right: keyBox.right },
            statusLine:
              statusRow === null ? 0 : probe(statusRow, 'font-size:var(--text-caption, 0.8125rem);white-space:nowrap', 'x'),
            typing: session.dataset.typing ?? 'nothing'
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
 * Opens the terminal of the main session on `surface` at `screen`, takes control, brings the program's keyboard up
 * and puts the cursor on the last line of the frame. Where `held` is set, an action with no confirmed outcome holds
 * sending back.
 */
async function typeToProgram(page: Page, surface: Surface, screen: Screen, held: boolean): Promise<void> {
  if (held) await withUnconfirmedAction(page, SESSION_MAIN)
  await withTextSize(page, screen.scale)
  await page.setViewportSize({ width: screen.width, height: screen.height })
  await page.goto(`/harness.html?surface=${surface}&session=${SESSION_MAIN}`)
  await page.getByRole('tab', { name: 'Terminal' }).click()
  await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
  await takeControl(page)
  await page.getByLabel('Type to the program').focus()
  await keyboard(page, COVERED)
  await expect(page.locator('.m-session')).toHaveAttribute('data-typing', 'program')
  // The frame is the fake host's, whose cursor is not on a line that a window of one row holds: the program's cursor
  // is put on the last line of the frame, where a program that has drawn its prompt has it.
  const last = (await page.getByTestId('mobile-terminal-line').count()) - 1
  await page.evaluate((line) => {
    window.krTestHost?.terminalViews.at(-1)?.show({ cursor: { column: 2, line, visible: true, style: 1 } })
  }, last)
  await expect(page.getByTestId('terminal-cursor')).toHaveCount(1)
}

/** A figure to a tenth of a pixel. */
function fig(value: number): string {
  return (Math.round(value * 10) / 10).toFixed(1)
}

/** The part of the cursor's cell that shows: its box between the switch row's lower edge and the lowest line that shows. */
function shownOf(room: Room, cell: Cell): { readonly top: number; readonly bottom: number; readonly height: number } {
  const top = Math.max(cell.top, room.switchRow.bottom, room.surface.top, room.body.top)
  const bottom = Math.min(cell.bottom, room.surface.bottom, room.body.bottom, room.keyboardTop, room.windowFoot)
  return { top, bottom, height: Math.max(0, bottom - top) }
}

/** The figures of one state, on one line for the log. */
function said(room: Room, surface: Surface, screen: Screen, held: boolean): string {
  const left = room.body.height - room.switchRow.height - room.floor
  const start = `${surface} ${String(screen.width)}x${String(screen.height)} at ${screen.scale}${held ? ', sending held back' : ''}`
  const cell = room.cell
  const shown = cell === null ? null : shownOf(room, cell)
  return (
    `PROGRAM-ROOM ${start}: the body ${fig(room.body.height)} px (it holds ${fig(room.body.holds)}), ` +
    `the switch row ${fig(room.switchRow.height)} px (its frame ${fig(room.frame.bottom - room.frame.top)}, ` +
    `from ${fig(room.switchRow.top)} to ${fig(room.switchRow.bottom)}), the notices ${fig(room.notices)} px ` +
    `(its control's row ${fig(room.control)} px, its notices ${room.drawn ? 'drawn' : 'not drawn'}), ` +
    `the view's floor ${fig(room.floor)} px, the room that is left ${fig(left)} px (the body less the switch row and the floor; the notices stand above it),` +
    `the grid's padding ${fig(room.grid.paddingTop)} over and ${fig(room.grid.paddingBottom)} under its lines (a line ${fig(room.grid.pitch)} px), ` +
    (cell === null || shown === null
      ? `the cursor's cell is not drawn, `
      : `the cursor's cell ${fig(cell.bottom - cell.top)} px from ${fig(cell.top)} to ${fig(cell.bottom)} on line ${String(cell.line)}, ` +
        `of which ${fig(shown.height)} px show by its own box (by the sum of the floor and the room under the switch row: ` +
        `${fig(Math.max(0, Math.min(room.floor, room.body.height - room.switchRow.height)))} px) between ${fig(shown.top)} and ${fig(shown.bottom)} ` +
        `(the switch row's lower edge ${fig(room.switchRow.bottom)}, the body's foot ${fig(room.body.bottom)}, ` +
        `the keyboard's top ${fig(room.keyboardTop)}, the window's foot ${fig(room.windowFoot)}), `) +
    `the status row ${room.status === null ? 'has no box' : `${fig(room.status.bottom - room.status.top)} px from ${fig(room.status.top)}`}, ` +
    `the key row ${room.keys === null ? 'has no box' : `${fig(room.keys.bottom - room.keys.top)} px from ${fig(room.keys.top)}`}, ` +
    `the main area scrolled ${fig(room.mainScroll)}, the body ${fig(room.bodyFromEnd)} px from its end, typing ${room.typing}`
  )
}

// The figures of the terminal's line under the program's keyboard, on both platforms, at 320 by 568 and 320 by 720 with
// the largest text and at 320 by 720 with the text at 200 per cent, with and without sending held back.
for (const surface of ['ios', 'android'] as const) {
  for (const screen of SCREENS) {
    for (const held of [false, true]) {
      test(`prints the terminal's line under the program's keyboard on ${surface} at ${String(screen.width)}×${String(screen.height)} with text at ${screen.scale}${held ? ', sending held back' : ''}`, async ({
        page
      }) => {
        await typeToProgram(page, surface, screen, held)
        const room = await readRoom(page)
        console.log(said(room, surface, screen, held))
      })
    }
  }
}

/** What a hit test finds at a point of the window: where it lies, and the part that it is a part of. */
interface Found {
  readonly name: string
  readonly terminal: boolean
  readonly chat: boolean
  readonly keys: boolean
}

/** The hit test at each of `points` (the window's x and y), as a finger would find it. */
function foundAt(page: Page, points: ReadonlyArray<readonly [number, number]>): Promise<Found[]> {
  return page.evaluate(
    (at) =>
      at.map(([x, y]): Found => {
        const hit = document.elementFromPoint(x, y)
        if (hit === null) return { name: 'nothing: the point is outside the window', terminal: false, chat: false, keys: false }
        const tab = hit.closest('[role="tab"]')
        return {
          name: `${hit.tagName.toLowerCase()}.${hit.className}`,
          terminal: hit.closest('.m-terminal') !== null,
          chat: tab !== null && (tab.textContent ?? '').trim() === 'Chat',
          keys: hit.closest('.ms-keyrow') !== null
        }
      }),
    points
  )
}

/** How far two boxes lie over each other on one axis. */
function overlap(first: { readonly a: number; readonly b: number }, second: { readonly a: number; readonly b: number }): number {
  return Math.min(first.b, second.b) - Math.max(first.a, second.a)
}

/** The tolerance of every comparison of two edges: half a pixel. */
const HALF = 0.5

// With the program's keyboard up the person reads the line that the program draws, so the cursor's cell lies whole between
// the switch row and the keyboard, and the parts that stay (the Chat tab, the status row, the keys) are whole and found.
// Each part that the check needs is required: one that has no box fails it. The keyboard stays up through the whole check.
for (const surface of ['ios', 'android'] as const) {
  for (const screen of SCREENS) {
    for (const held of [false, true]) {
      test(`keeps the cursor's cell whole between the switch row and the keyboard on ${surface} at ${String(screen.width)}×${String(screen.height)} with text at ${screen.scale}${held ? ', sending held back' : ''}`, async ({
        page
      }) => {
        await typeToProgram(page, surface, screen, held)
        const room = await readRoom(page)
        console.log(said(room, surface, screen, held))
        const cell = room.cell
        expect(cell, "the cursor's cell is drawn").not.toBeNull()
        if (cell === null) return
        const tall = cell.bottom - cell.top
        const lowest = Math.min(room.body.bottom, room.keyboardTop, room.windowFoot)
        const shown = shownOf(room, cell)

        // 1. The cell lies whole between the switch row's lower edge and the highest of the body's foot, the keyboard's top
        // edge and the window's foot (and inside the terminal's surface, which clips it).
        expect.soft(tall, "the cursor's cell has a box").toBeGreaterThan(HALF)
        expect
          .soft(
            cell.top,
            `the cell starts at ${fig(cell.top)}, over the switch row's lower edge at ${fig(room.switchRow.bottom)}`
          )
          .toBeGreaterThanOrEqual(room.switchRow.bottom - HALF)
        expect
          .soft(
            cell.bottom,
            `the cell ends at ${fig(cell.bottom)}, under ${fig(lowest)}, the highest of the body's foot ${fig(room.body.bottom)}, ` +
              `the keyboard's top ${fig(room.keyboardTop)} and the window's foot ${fig(room.windowFoot)}`
          )
          .toBeLessThanOrEqual(lowest + HALF)
        expect
          .soft(shown.height, `${fig(shown.height)} px of the cell's ${fig(tall)} px show inside the terminal's surface`)
          .toBeGreaterThanOrEqual(tall - HALF)
        // The notices stack has the form that its screen expects, asserted before anything is read from it: with no notice it
        // takes no height; with sending held back it is a strip that draws nothing where the layout leaves it no room, and
        // otherwise it is drawn, with a control in a row of its own that its height holds whole.
        if (!held) {
          expect.soft(room.notices, 'no notice stands, and the notices stack takes no height').toBe(0)
        } else if (!screen.room) {
          expect
            .soft(room.drawn, `the notices stack is a strip of ${fig(room.notices)} px, and draws nothing`)
            .toBe(false)
        } else {
          expect.soft(room.notices, 'the notices stack has a height').toBeGreaterThan(HALF)
          expect.soft(room.drawn, 'the notices stack draws its notice').toBe(true)
          expect.soft(room.control, 'the notices stack draws a control with a row of its own').toBeGreaterThan(HALF)
          expect
            .soft(room.notices, `the notices stack is ${fig(room.notices)} px tall, under its control's ${fig(room.control)} px`)
            .toBeGreaterThanOrEqual(room.control - HALF)
        }
        // The cell is whole all the same, where the notices stack has a height and where it has none: the stack is a row
        // above the body and takes nothing of the cell's room.
        expect
          .soft(
            Math.min(cell.bottom, lowest) - Math.max(cell.top, room.switchRow.bottom),
            `with the notices stack at ${fig(room.notices)} px, ${fig(tall)} px of the cell lie between the switch row and ${fig(lowest)}`
          )
          .toBeGreaterThanOrEqual(tall - HALF)

        // 2. A hit test at three points of the cell finds the terminal: not the switch row, the foot or the bar.
        const x = (cell.left + cell.right) / 2
        const points = [
          { what: 'a pixel inside its top edge', y: cell.top + 1 },
          { what: 'its centre', y: (cell.top + cell.bottom) / 2 },
          { what: 'a pixel inside its lower edge', y: cell.bottom - 1 }
        ]
        const hits = await foundAt(
          page,
          points.map((point): readonly [number, number] => [x, point.y])
        )
        points.forEach((point, index) => {
          const hit = hits[index]
          expect
            .soft(hit?.terminal ?? false, `a hit test at ${point.what} (${fig(point.y)}) finds ${hit?.name ?? 'nothing'}, not the terminal`)
            .toBe(true)
        })

        // 3. The cursor's box sits on its line: the grid's top, its padding over the lines and the lines before it.
        const onLine = room.grid.top + room.grid.paddingTop + cell.line * room.grid.pitch
        expect
          .soft(
            Math.abs(cell.top - onLine),
            `the cell starts at ${fig(cell.top)}; line ${String(cell.line)} starts at ${fig(onLine)} (the grid at ${fig(room.grid.top)}, ` +
              `its padding ${fig(room.grid.paddingTop)}, a line ${fig(room.grid.pitch)})`
          )
          .toBeLessThanOrEqual(HALF)
        expect
          .soft(Math.abs(tall - room.grid.pitch), `the cell is ${fig(tall)} px high, a line ${fig(room.grid.pitch)}`)
          .toBeLessThanOrEqual(HALF)

        // 4. The Chat tab is found by a hit test above the keyboard with no scroll, and does not lie over the cell.
        const chat = room.chat
        const [onChat] = await foundAt(page, [[(chat.left + chat.right) / 2, (chat.top + chat.bottom) / 2]])
        expect.soft(onChat?.chat ?? false, `a hit test at the Chat tab's centre finds ${onChat?.name ?? 'nothing'}`).toBe(true)
        expect.soft(chat.top, 'the Chat tab starts inside the window').toBeGreaterThanOrEqual(-HALF)
        expect
          .soft(chat.bottom, `the Chat tab ends at ${fig(chat.bottom)}, above the keyboard at ${fig(room.keyboardTop)}`)
          .toBeLessThanOrEqual(room.keyboardTop + HALF)
        const under = Math.min(overlap({ a: chat.top, b: chat.bottom }, { a: cell.top, b: cell.bottom }), overlap({ a: chat.left, b: chat.right }, { a: cell.left, b: cell.right }))
        expect.soft(under, `the Chat tab (${fig(chat.top)} to ${fig(chat.bottom)}) lies over the cell (${fig(cell.top)} to ${fig(cell.bottom)})`).toBeLessThanOrEqual(HALF)

        // 5. The status row is one line high or more, whole and above the keys; the key row is whole and found.
        const status = room.status
        const keys = room.keys
        expect.soft(status, 'the status row has a box').not.toBeNull()
        expect.soft(keys, 'the key row has a box').not.toBeNull()
        if (status !== null) {
          expect
            .soft(status.bottom - status.top, `the status row is ${fig(status.bottom - status.top)} px high, a line is ${fig(room.statusLine)}`)
            .toBeGreaterThanOrEqual(room.statusLine - HALF)
          expect.soft(status.top, 'the status row starts inside the window').toBeGreaterThanOrEqual(-HALF)
          expect
            .soft(status.bottom, `the status row ends at ${fig(status.bottom)}, above the keyboard at ${fig(room.keyboardTop)}`)
            .toBeLessThanOrEqual(room.keyboardTop + HALF)
          if (keys !== null) {
            expect
              .soft(status.bottom, `the status row ends at ${fig(status.bottom)}, over the keys at ${fig(keys.top)}`)
              .toBeLessThanOrEqual(keys.top + HALF)
          }
        }
        if (keys !== null) {
          expect.soft(keys.bottom - keys.top, 'the key row has a height').toBeGreaterThan(HALF)
          expect.soft(keys.top, 'the key row starts inside the window').toBeGreaterThanOrEqual(-HALF)
          expect
            .soft(keys.bottom, `the key row ends at ${fig(keys.bottom)}, above the keyboard at ${fig(room.keyboardTop)}`)
            .toBeLessThanOrEqual(room.keyboardTop + HALF)
          const [onKeys] = await foundAt(page, [[(keys.left + keys.right) / 2, (keys.top + keys.bottom) / 2]])
          expect.soft(onKeys?.keys ?? false, `a hit test at the key row's centre finds ${onKeys?.name ?? 'nothing'}`).toBe(true)
        }

        // 6. The main area does not scroll, and the body rests at its end.
        expect.soft(room.mainScroll, 'the main area is not scrolled').toBe(0)
        expect.soft(room.bodyFromEnd, 'the body rests at its end').toBeLessThanOrEqual(1)

        // The keyboard stood through the whole check.
        await expect(page.locator('.m-session')).toHaveAttribute('data-keyboard', '')
        await expect(page.locator('.m-session')).toHaveAttribute('data-typing', 'program')
      })
    }
  }
}
