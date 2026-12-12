/**
 * The line that says what became of the newest send, in the conversation. It stands in the flow, in the group above the
 * composer's line (the field with Send and Stop), so that nothing a person can press moves when it comes: the field's
 * row keeps its bottom and the control in Send's place keeps its box (top, bottom and height), the row's top and height
 * staying within half a pixel, and the conversation above gets shorter by the line. In the short form at most one line
 * stands above the row: where a reason stands there, or where
 * the window has little room, the line is not drawn, and its words stay in the page for a screen reader.
 */

import type { Locator } from '@playwright/test'

import { expect, test, type Page } from './page-errors'

import { keyboard, settled } from './keyboard'
import { SCREENS, TEXTS, readNow, withSystemTextScale } from './phone-sizes'
import { SETTLE_MS } from '../src/mobile/session/settle'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** How long a case waits for the page to read the host's log again. */
const READ = 20_000

/** What the screen says of a press that landed on a control that had just taken the place. */
const DROPPED = 'That press did nothing: the button had just changed.'

/** What a software keyboard covers, in points: a common one. */
const KEYBOARD = 260

/** The field's row (the field with its controls) and the box that holds Send and Stop. */
const ROW = '.m-session .ms-composer-line'
const CONTROL = '.m-session .ms-send'

const PLACES = SCREENS.flatMap((screen) =>
  TEXTS.map((text) => ({ screen, text, label: `${screen.name} with ${text.name}` }))
)

type Place = (typeof PLACES)[number]

/** A box on the screen. */
interface Box {
  readonly x: number
  readonly y: number
  readonly width: number
  readonly height: number
}

test.use({ hasTouch: true })

/** Opens the session on its conversation, where a turn is running, and waits for the composer. */
async function openSession(page: Page, place: Place): Promise<void> {
  await withSystemTextScale(page, place.text.scale)
  await page.setViewportSize({ width: place.screen.width, height: place.screen.height })
  await page.goto(`/harness.html?surface=ios&session=${SESSION}`)
  await page.getByRole('tab', { name: 'Chat' }).click()
  await expect(page.getByText('Looking into why the reconnect test is flaky.')).toBeVisible()
  await expect(page.getByLabel('Message this session')).toBeVisible()
}

/** Whether the page says that the session has little room: the composer then has its short form. */
function lowRoomOf(page: Page): Promise<boolean> {
  return page.locator('.m-session').evaluate((session) => session.hasAttribute('data-low-room'))
}

/** The top, the bottom and the height of a box, on the grid of sixty-fourths of a pixel that the layout works in. */
interface Edges {
  readonly top: number
  readonly bottom: number
  readonly height: number
}

/** The field's row and the control in Send's place, as they stand. */
interface Stand {
  readonly row: Edges
  readonly control: Edges
}

function standOf(page: Page): Promise<Stand> {
  return page.evaluate(
    ({ row, control }) => {
      const grid = (value: number): number => Math.round(value * 64) / 64
      const read = (selector: string): Edges => {
        const box = document.querySelector(selector)?.getBoundingClientRect()
        if (box === undefined) throw new Error(`${selector} is not drawn`)
        return { top: grid(box.top), bottom: grid(box.bottom), height: grid(box.height) }
      }
      return { row: read(row), control: read(control) }
    },
    { row: ROW, control: CONTROL }
  )
}

/**
 * What moved between two readings of the row and the control, as words. The control's top, bottom and height and the row's
 * bottom must be the same; the row's top and height may differ by half a pixel.
 */
function movedBetween(before: Stand, after: Stand): string[] {
  const moved: string[] = []
  const compare = (what: string, was: number, now: number, within: number): void => {
    if (Math.abs(now - was) > within) moved.push(`${what} was ${was.toFixed(2)} and is ${now.toFixed(2)}`)
  }
  compare('the control top', before.control.top, after.control.top, 0)
  compare('the control bottom', before.control.bottom, after.control.bottom, 0)
  compare('the control height', before.control.height, after.control.height, 0)
  compare('the row bottom', before.row.bottom, after.row.bottom, 0)
  // The field's own height is a fraction where it is empty (a line and its padding) and a whole number where it holds text, and a send clears the draft.
  compare('the row top', before.row.top, after.row.top, 0.5)
  compare('the row height', before.row.height, after.row.height, 0.5)
  return moved
}

/** The box of a locator, which the case needs drawn. */
async function boxOf(locator: Locator, what: string): Promise<Box> {
  const box = await locator.boundingBox()
  if (box === null) throw new Error(`${what} has no box`)
  return box
}

/** Whether a box is more than the clipped point that the page keeps for words that stay in it and are not drawn. */
function drawn(box: Box | null): boolean {
  return box !== null && box.width > 1 && box.height > 1
}

/** How far two boxes overlap across and down, in pixels; a negative figure is the gap between them. */
function overlap(one: Box, other: Box): { readonly across: number; readonly down: number } {
  return {
    across: Math.min(one.x + one.width, other.x + other.width) - Math.max(one.x, other.x),
    down: Math.min(one.y + one.height, other.y + other.height) - Math.max(one.y, other.y)
  }
}

/** One tap of a finger at the centre of a control, which answers the point that it tapped. */
async function tapAt(page: Page, selector: string): Promise<{ readonly x: number; readonly y: number }> {
  const box = await boxOf(page.locator(selector), selector)
  const point = { x: box.x + box.width / 2, y: box.y + box.height / 2 }
  await page.touchscreen.tap(point.x, point.y)
  return point
}

/** Writes a word in the field, which is then sent, and brings Send into view before any box is read. */
async function writeWord(page: Page): Promise<void> {
  await page.getByLabel('Message this session').fill('ok')
  await expect(page.getByRole('button', { name: 'Send', exact: true })).toBeEnabled()
  await page.locator('.ms-send-button').scrollIntoViewIfNeeded()
}

/** How far the foot of the conversation's newest row lies below the foot of the pane, in pixels: at most nothing when it is whole in view. */
function newestRowBelowPane(page: Page): Promise<number> {
  return page.evaluate(() => {
    const pane = document.querySelector('.m-session .ms-body > .m-pane')
    if (pane === null) return Number.POSITIVE_INFINITY
    const rows = Array.from(pane.querySelectorAll('[data-row][data-id], .m-own'))
    const foot = Math.max(...rows.map((row) => row.getBoundingClientRect().bottom))
    return foot - pane.getBoundingClientRect().bottom
  })
}

/** The box of the newest row that a person sees: the one with the lowest foot, cut by the pane's own box. */
function newestRowSeen(page: Page): Promise<Box | null> {
  return page.evaluate(() => {
    const pane = document.querySelector('.m-session .ms-body > .m-pane')
    if (pane === null) return null
    const room = pane.getBoundingClientRect()
    const rows = Array.from(pane.querySelectorAll('[data-row][data-id], .m-own')).map((row) => row.getBoundingClientRect())
    const newest = rows.reduce<DOMRect | null>((lowest, each) => (lowest === null || each.bottom > lowest.bottom ? each : lowest), null)
    if (newest === null) return null
    const top = Math.max(newest.top, room.top)
    const bottom = Math.min(newest.bottom, room.bottom)
    return { x: newest.left, y: top, width: newest.width, height: Math.max(0, bottom - top) }
  })
}

for (const place of PLACES) {
  test(`the field's row keeps its bottom and the control keeps its box, the row's top and height within half a pixel, while the state line stands, and the line is drawn above the row where there is room, on ${place.label}`, async ({
    page
  }) => {
    await openSession(page, place)
    const low = await lowRoomOf(page)
    // The largest text leaves every phone short of room: 17 lines of its field's text are taller than the screen. A tall
    // window at the ordinary size has the room.
    if (place.text.scale > 1) expect(low, 'the session is in its low-room state at the largest text').toBe(true)
    if (place.text.scale === 1 && place.screen.height === 844) expect(low, 'the session is not in its low-room state').toBe(false)
    await writeWord(page)
    const before = await standOf(page)
    const first = await tapAt(page, '.ms-send-button')
    const line = page.getByTestId('send-state')
    await expect(line, 'the state line of the send').toBeAttached()
    const stop = page.getByTestId('composer-interrupt')
    await expect(stop, 'Stop took the place of Send').toBeVisible()
    await page.waitForTimeout(SETTLE_MS)

    // The first point of the touch lies on Stop: the control that took Send's place stands where Send stood.
    const held = await boxOf(stop, 'Stop')
    expect(first.x >= held.x && first.x <= held.x + held.width, 'the first point lies across Stop').toBe(true)
    expect(first.y >= held.y && first.y <= held.y + held.height, 'the first point lies down Stop').toBe(true)
    const after = await standOf(page)
    expect(movedBetween(before, after), `what moved in the field's row and the control in Send's place (before ${JSON.stringify(before)}, after ${JSON.stringify(after)})`).toEqual([])

    // The line is drawn where the session has room, in the group above the row, and is not where it has little.
    const where = await line.boundingBox()
    expect(drawn(where), `the state line is drawn where the session has room (low room: ${String(low)})`).toBe(!low)
    expect((await line.textContent()) ?? '', 'the words of the state line stand in the page').not.toBe('')
    if (low) {
      await expect(line, 'the line is put away in the low-room state').toHaveAttribute('data-away', '')
    } else {
      await expect(line, 'the line is not put away where there is room').not.toHaveAttribute('data-away')
    }
    if (where !== null && drawn(where)) {
      const row = await boxOf(page.locator(ROW), 'the field row')
      expect(where.y + where.height, "the state line's foot against the top of the field's row, in pixels").toBeLessThanOrEqual(row.y + 0.5)
      const overlaps: string[] = []
      const parts: readonly [string, Box | null][] = [
        ['the field', await page.locator('.m-session textarea[id^="composer-"]').boundingBox()],
        ['the control in the place of Send', await page.locator(CONTROL).boundingBox()],
        ['the newest row of the conversation', await newestRowSeen(page)]
      ]
      for (const [name, other] of parts) {
        if (other === null) continue
        const over = overlap(where, other)
        if (over.across > 0.5 && over.down > 0.5) overlaps.push(`${name} (${String(over.across)} across, ${String(over.down)} down)`)
      }
      expect(overlaps, 'what the state line lies over').toEqual([])
    }
    // The conversation got shorter by the line, and the reader stays at its end: the newest row is whole in view.
    // WebKit keeps the pane's scroll in whole pixels: the end it scrolls to is the content's height less the pane's, each rounded, and each rounding is at most half a pixel.
    // At the largest text its heights are fractions, so the newest row's foot can stand below the pane's foot by less than one pixel, with any number of rows.
    // That is the one limit of a pixel: every other engine and text size keeps half a pixel.
    const wholePixelScroll = test.info().project.name === 'webkit' && place.text.scale > 1
    await expect
      .poll(() => newestRowBelowPane(page), { message: "the newest row's foot below the foot of the pane, in pixels" })
      .toBeLessThanOrEqual(wholePixelScroll ? 1 : 0.5)
  })
}

/** Gives the host's log `count` messages from `from` on, as an agent that went on talking does. */
function say(page: Page, count: number, from: number): Promise<void> {
  return page.evaluate(
    ({ session, many, start }) => {
      for (let index = 0; index < many; index += 1) {
        window.krTestHost?.records.appendEntry(session, 'message', `Entry ${String(start + index)} said.`, 0)
      }
    },
    { session: SESSION, many: count, start: from }
  )
}

/**
 * Scrolls the conversation to the middle of its way and returns once the reader holds that place: the pane still lies there,
 * far from its end, three frames later. The page takes a reader who follows the end for one who does not only once it has
 * heard the scroll, and puts the pane back at the end until then, so a scroll that is undone is made again.
 */
async function leaveTheEnd(page: Page): Promise<void> {
  await expect
    .poll(
      () =>
        page.locator('.m-session .ms-body > .m-pane').evaluate(
          (pane) =>
            new Promise<boolean>((resolve) => {
              const target = Math.max(0, (pane.scrollHeight - pane.clientHeight) / 2)
              pane.scrollTop = target
              let frames = 0
              const frame = (): void => {
                frames += 1
                const held = Math.abs(pane.scrollTop - target) < 1
                const away = pane.scrollHeight - pane.clientHeight - pane.scrollTop > 40
                if (!held || !away) resolve(false)
                else if (frames >= 3) resolve(true)
                else requestAnimationFrame(frame)
              }
              requestAnimationFrame(frame)
            })
        ),
      { message: 'the reader holds a place away from the end of the conversation', timeout: READ }
    )
    .toBe(true)
}

for (const place of PLACES.filter((each) => each.text.scale === 1)) {
  test(`the state line lies over neither the control for new messages nor the last row while the reader is above the end, on ${place.label}`, async ({
    page
  }) => {
    await openSession(page, place)
    await writeWord(page)
    await tapAt(page, '.ms-send-button')
    const line = page.getByTestId('send-state')
    await expect(line).toBeAttached()
    await expect(page.getByTestId('composer-interrupt')).toBeVisible()
    // Enough rows for the conversation to scroll; the reader follows the end, then goes above it, and a message comes.
    await say(page, 40, 1)
    await readNow(page)
    await expect(page.getByText('Entry 40 said.')).toBeVisible({ timeout: READ })
    await leaveTheEnd(page)
    await say(page, 1, 41)
    await readNow(page)
    const fresh = page.getByRole('button', { name: 'New messages' })
    await expect(fresh, 'the control for new messages').toBeVisible({ timeout: READ })
    const pane = await boxOf(page.locator('.m-session .ms-body > .m-pane'), 'the pane')
    const control = await boxOf(fresh, 'the control for new messages')
    expect(control.y + control.height, 'the foot of the control for new messages against the foot of the pane, in pixels').toBeLessThanOrEqual(
      pane.y + pane.height + 0.5
    )
    const where = await line.boundingBox()
    if (where !== null && drawn(where)) {
      const over = overlap(where, control)
      expect(over.across > 0.5 && over.down > 0.5, `the state line lies over the control for new messages (${String(over.across)} across, ${String(over.down)} down)`).toBe(false)
      const seen = await newestRowSeen(page)
      if (seen !== null) {
        const row = overlap(where, seen)
        expect(row.across > 0.5 && row.down > 0.5, `the state line lies over the last row (${String(row.across)} across, ${String(row.down)} down)`).toBe(false)
      }
    }
  })
}

for (const place of PLACES) {
  test(`a second tap on Stop inside its settle time is dropped and says so, and the state line stays where it was, on ${place.label}`, async ({
    page
  }) => {
    await openSession(page, place)
    const low = await lowRoomOf(page)
    await writeWord(page)
    const first = await tapAt(page, '.ms-send-button')
    const line = page.getByTestId('send-state')
    const stop = page.getByTestId('composer-interrupt')
    await expect(stop, 'Stop took the place of Send').toBeVisible()
    // The second tap of the double tap lands on the point of the first, which Stop now holds and has held for less than the
    // settle time: it is the next call.
    await page.touchscreen.tap(first.x, first.y)
    const held = await boxOf(stop, 'Stop')
    expect(first.x >= held.x && first.x <= held.x + held.width, 'the first point lies across Stop').toBe(true)
    expect(first.y >= held.y && first.y <= held.y + held.height, 'the first point lies down Stop').toBe(true)
    const dropped = page.getByTestId('press-dropped')
    await expect(dropped).toHaveText(DROPPED)
    await expect.poll(() => page.evaluate(() => window.krTestHost?.interrupts ?? -1), { message: 'the stops the host received' }).toBe(0)
    // Nothing is held back for the dropped line: the state line is drawn where the session has room, and its words stand.
    expect(drawn(await line.boundingBox()), `the state line is drawn where the session has room (low room: ${String(low)})`).toBe(!low)
    expect((await line.textContent()) ?? '', 'the words of the state line stand in the page').not.toBe('')
    // The words of the dropped press stand on the composer's top edge: they lie over neither the field nor the control.
    const words = await dropped.boundingBox()
    if (words !== null && drawn(words)) {
      for (const [name, selector] of [
        ['the field', '.m-session textarea[id^="composer-"]'],
        ['the control in the place of Send', CONTROL]
      ] as const) {
        const other = await page.locator(selector).boundingBox()
        if (other === null) continue
        const over = overlap(words, other)
        expect(over.across > 0.5 && over.down > 0.5, `the words of the dropped press lie over ${name} (${String(over.across)} across, ${String(over.down)} down)`).toBe(false)
      }
    }
    // A tap after the settle time is a tap on Stop: the turn is stopped once, and the dropped words go.
    await page.waitForTimeout(SETTLE_MS + 150)
    await tapAt(page, '[data-testid="composer-interrupt"]')
    await expect(dropped, 'the dropped words have gone').toHaveText('')
    await expect.poll(() => page.evaluate(() => window.krTestHost?.interrupts ?? -1), { message: 'the stops the host received' }).toBe(1)
  })
}

test('the state line is not drawn in the short form while a reason stands above the row, and its words stay in the page, on 390 by 844 with the default text', async ({
  page
}) => {
  const place = PLACES[0]
  if (place === undefined) throw new Error('no place')
  await openSession(page, place)
  await page.evaluate(() => {
    window.krTestHost?.leaveNextSendUnconfirmed()
  })
  await writeWord(page)
  await tapAt(page, '.ms-send-button')
  const line = page.getByTestId('send-state')
  await expect(line).toBeAttached()
  // The outcome of the send is unknown: the reason that holds the session stands above the row.
  const reason = page.getByText(/no confirmed outcome yet/)
  await expect(reason, 'the reason that the send has no confirmed outcome').toBeVisible({ timeout: READ })
  const session = page.locator('.m-session')
  await expect(session, 'the session is not in its low-room state').not.toHaveAttribute('data-low-room')
  // The whole form shows the reason and the line together.
  await expect(session, 'the whole form').not.toHaveAttribute('data-composer')
  expect(drawn(await line.boundingBox()), 'the state line is drawn in the whole form beside the reason').toBe(true)
  // A keyboard under the field gives the short form: one line above the row, and it is the reason.
  await page.getByLabel('Message this session').focus()
  await keyboard(page, KEYBOARD)
  await expect(session, 'the short form').toHaveAttribute('data-composer', 'line')
  await expect(session, 'the session is not in its low-room state under the keyboard').not.toHaveAttribute('data-low-room')
  await expect(line, 'the state line is put away while a reason stands above the row').toHaveAttribute('data-away', '')
  expect(drawn(await line.boundingBox()), 'the state line has no box on the screen').toBe(false)
  expect((await line.textContent()) ?? '', 'the words of the state line stand in the page').not.toBe('')
  const why = await boxOf(reason, 'the reason')
  const row = await boxOf(page.locator(ROW), 'the field row')
  expect(drawn(why), 'the reason is drawn').toBe(true)
  expect(why.y + why.height, "the reason's foot against the top of the field's row, in pixels").toBeLessThanOrEqual(row.y + 0.5)
})

test('the state line is drawn above the row in the short form where no reason stands there, on 390 by 844 with the default text', async ({
  page
}) => {
  const place = PLACES[0]
  if (place === undefined) throw new Error('no place')
  await openSession(page, place)
  await writeWord(page)
  await tapAt(page, '.ms-send-button')
  const line = page.getByTestId('send-state')
  await expect(line).toBeAttached()
  await expect(page.getByTestId('composer-interrupt')).toBeVisible()
  await page.waitForTimeout(SETTLE_MS)
  const session = page.locator('.m-session')
  await page.getByLabel('Message this session').focus()
  await keyboard(page, KEYBOARD)
  await expect(session, 'the short form').toHaveAttribute('data-composer', 'line')
  await expect(session, 'the session is not in its low-room state under the keyboard').not.toHaveAttribute('data-low-room')
  await expect(line, 'the state line is not put away').not.toHaveAttribute('data-away')
  const where = await boxOf(line, 'the state line')
  const row = await boxOf(page.locator(ROW), 'the field row')
  expect(drawn(where), 'the state line is drawn').toBe(true)
  expect(where.y + where.height, "the state line's foot against the top of the field's row, in pixels").toBeLessThanOrEqual(row.y + 0.5)
})

test("the field's row keeps its bottom and the control keeps its box, the row's top and height within half a pixel, in the short form with the keyboard up while the state line stands, on 390 by 844 with the default text", async ({
  page
}) => {
  const place = PLACES[0]
  if (place === undefined) throw new Error('no place')
  await openSession(page, place)
  const field = page.getByLabel('Message this session')
  const session = page.locator('.m-session')
  // The short form with a keyboard of 260 points up and a word in the field, before the send.
  await field.focus()
  await keyboard(page, KEYBOARD)
  await expect(session, 'the short form').toHaveAttribute('data-composer', 'line')
  await expect(session, 'the session is not in its low-room state under the keyboard').not.toHaveAttribute('data-low-room')
  await writeWord(page)
  await settled(page)
  const before = await standOf(page)
  const first = await tapAt(page, '.ms-send-button')
  const line = page.getByTestId('send-state')
  await expect(line, 'the state line of the send').toBeAttached()
  const stop = page.getByTestId('composer-interrupt')
  await expect(stop, 'Stop took the place of Send').toBeVisible()
  await page.waitForTimeout(SETTLE_MS)
  // A press on Send takes the focus from the field and the keyboard goes with it: the field holds the focus again, with
  // the keyboard up, before the line is read.
  await field.focus()
  await keyboard(page, KEYBOARD)
  await expect(session, 'the short form with the state line standing').toHaveAttribute('data-composer', 'line')
  await expect(session, 'the session is not in its low-room state under the keyboard').not.toHaveAttribute('data-low-room')
  await settled(page)
  await expect(line, 'the state line is not put away').not.toHaveAttribute('data-away')
  expect(drawn(await line.boundingBox()), 'the state line is drawn above the row').toBe(true)
  const held = await boxOf(stop, 'Stop')
  expect(first.x >= held.x && first.x <= held.x + held.width, 'the first point lies across Stop').toBe(true)
  expect(first.y >= held.y && first.y <= held.y + held.height, 'the first point lies down Stop').toBe(true)
  const after = await standOf(page)
  expect(movedBetween(before, after), `what moved in the field's row and the control in Send's place (before ${JSON.stringify(before)}, after ${JSON.stringify(after)})`).toEqual([])
})
