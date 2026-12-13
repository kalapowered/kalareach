/**
 * A finger's tap on Send and on Stop in a session's composer, and on a button that starts an agent, as a real touch
 * makes it (`page.touchscreen.tap`: a pointer of the touch kind goes down and lifts on the control, and the browser
 * sends the click). A pointer's click that no recorded press led to does nothing; a tap is a recorded press, so one
 * tap on Send sends once, one tap on Stop stops once and one tap on a start button starts one agent. A second tap
 * that lands on Stop where Send stood, inside the settle time, does nothing and says so. Chromium and WebKit, which
 * name different pointers in the click of one tap (Chromium the finger's, WebKit the mouse's): the click is the click
 * of its press by the order of events, whatever it names.
 */

import type { Locator } from '@playwright/test'

import { expect, test, type Page } from './page-errors'

import { SETTLE_MS } from '../src/mobile/session/settle'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** What the screen says of a press that landed on a control that had just taken the place. */
const DROPPED = 'That press did nothing: the button had just changed.'

/** The most that the case waits for the click of a touch that lifts: the engine sends it at the lift or not at all. */
const CLICK_WAIT_BOUND_MS = 3000

/** A common phone of each platform. */
const PHONES = [
  { surface: 'ios', label: 'iOS 390 by 844', width: 390, height: 844 },
  { surface: 'android', label: 'Android 360 by 800', width: 360, height: 800 }
] as const

type Phone = (typeof PHONES)[number]

test.use({ hasTouch: true })

/** Opens the session on its conversation, where a turn is running, and waits for the composer. */
async function openSession(page: Page, phone: Phone): Promise<void> {
  await page.setViewportSize({ width: phone.width, height: phone.height })
  await page.goto(`/harness.html?surface=${phone.surface}&session=${SESSION}`)
  await page.getByRole('tab', { name: 'Chat' }).click()
  await expect(page.getByText('Looking into why the reconnect test is flaky.')).toBeVisible()
  await expect(page.getByLabel('Message this session')).toBeVisible()
}

/** Opens the session on its terminal with the person in control, and the host offering two agents: the row stands. */
async function openInControl(page: Page, phone: Phone): Promise<void> {
  await page.setViewportSize({ width: phone.width, height: phone.height })
  await page.goto(`/harness.html?surface=${phone.surface}&session=${SESSION}`)
  await page.waitForFunction(() => window.krTestHost !== undefined)
  await page.evaluate(() => {
    window.krTestHost?.offerAgents(2)
  })
  await page.getByRole('tab', { name: 'Terminal' }).click()
  await page.getByRole('switch', { name: 'Take control' }).click()
  await expect(page.getByRole('switch', { name: 'Take control', checked: true })).toBeVisible()
}

/** One tap of a finger at the centre of a control, which answers the point that it tapped. */
async function tap(page: Page, control: Locator): Promise<{ readonly x: number; readonly y: number }> {
  await control.scrollIntoViewIfNeeded()
  const box = await control.boundingBox()
  expect(box, 'the control has a box').not.toBeNull()
  if (box === null) throw new Error('the control has no box')
  const point = { x: box.x + box.width / 2, y: box.y + box.height / 2 }
  await page.touchscreen.tap(point.x, point.y)
  return point
}

for (const phone of PHONES) {
  test(`one tap of a finger on Send sends once, on ${phone.label}`, async ({ page }) => {
    await openSession(page, phone)
    const field = page.getByLabel('Message this session')
    await field.fill('then run the linter')
    const send = page.getByRole('button', { name: 'Send', exact: true })
    await expect(send).toBeEnabled()
    await tap(page, send)
    // The words left the field and the host received one send: a turn is running, so Stop takes Send's place. The
    // composer shows only the newest send's state, so the count is the host's own, read again after a moment.
    await expect(field).toHaveValue('')
    await expect(page.getByTestId('composer-interrupt')).toBeVisible()
    await expect.poll(() => page.evaluate(() => window.krTestHost?.submissions ?? -1)).toBe(1)
    await page.waitForTimeout(SETTLE_MS)
    expect(await page.evaluate(() => window.krTestHost?.submissions ?? -1), 'the sends the host received').toBe(1)
    // The tap was on Send: the control that took its place under the finger was not pressed.
    expect(await page.evaluate(() => window.krTestHost?.interrupts ?? -1), 'the stops the host received').toBe(0)
  })

  test(`one tap of a finger on Stop stops once, on ${phone.label}`, async ({ page }) => {
    await openSession(page, phone)
    // With the field empty and a turn running, Stop holds Send's place.
    const stop = page.getByTestId('composer-interrupt')
    await expect(stop).toBeVisible()
    // The control has stood where it is for longer than the settle time: a press that begins now is taken.
    await page.waitForTimeout(SETTLE_MS + 150)
    await tap(page, stop)
    await expect(stop).toBeHidden()
    await expect(page.getByRole('button', { name: 'Send', exact: true })).toBeVisible()
    // The host received one stop, and no more come after it.
    await expect.poll(() => page.evaluate(() => window.krTestHost?.interrupts ?? -1)).toBe(1)
    await page.waitForTimeout(SETTLE_MS)
    expect(await page.evaluate(() => window.krTestHost?.interrupts ?? -1), 'the stops the host received').toBe(1)
    // Send, which took Stop's place after it, was not pressed.
    expect(await page.evaluate(() => window.krTestHost?.submissions ?? -1), 'the sends the host received').toBe(0)
  })

  test(`a double tap across the change of Send to Stop sends once and stops nothing, on ${phone.label}`, async ({ page }) => {
    await openSession(page, phone)
    const field = page.getByLabel('Message this session')
    await field.fill('then run the linter')
    const send = page.getByRole('button', { name: 'Send', exact: true })
    await expect(send).toBeEnabled()
    const first = await tap(page, send)
    // The host takes the text while the turn runs, the field empties, and Stop takes Send's place under the finger.
    const stop = page.getByTestId('composer-interrupt')
    await expect(stop).toBeVisible()
    // The second tap of the double tap lands on the point of the first, which Stop now holds and has held for less
    // than the settle time.
    const held = await stop.boundingBox()
    expect(held, 'Stop has a box').not.toBeNull()
    if (held === null) return
    expect(first.x >= held.x && first.x <= held.x + held.width, 'the first point lies across Stop').toBe(true)
    expect(first.y >= held.y && first.y <= held.y + held.height, 'the first point lies down Stop').toBe(true)
    await page.touchscreen.tap(first.x, first.y)
    await expect(page.getByTestId('press-dropped')).toHaveText(DROPPED)
    await expect.poll(() => page.evaluate(() => window.krTestHost?.submissions ?? -1)).toBe(1)
    expect(await page.evaluate(() => window.krTestHost?.interrupts ?? -1), 'the stops the host received').toBe(0)
    // A tap after the settle time is a tap on Stop: the turn is stopped once, and no more stops come after it.
    await page.waitForTimeout(SETTLE_MS + 150)
    await tap(page, stop)
    await expect.poll(() => page.evaluate(() => window.krTestHost?.interrupts ?? -1)).toBe(1)
    await page.waitForTimeout(SETTLE_MS)
    expect(await page.evaluate(() => window.krTestHost?.interrupts ?? -1), 'the stops the host received').toBe(1)
    expect(await page.evaluate(() => window.krTestHost?.submissions ?? -1), 'the sends the host received').toBe(1)
  })

  test(`one tap of a finger on a start button starts one agent, on ${phone.label}`, async ({ page }) => {
    await openInControl(page, phone)
    const row = page.getByRole('group', { name: 'Terminal shortcuts' })
    await expect(row).toBeVisible()
    const chip = row.getByRole('button', { name: 'Try Claude Code' })
    // The control is live and its place has stood for longer than the settle time: a press that begins now is taken.
    await expect(chip).toBeEnabled()
    await page.waitForTimeout(SETTLE_MS + 100)
    await tap(page, chip)
    await expect(page.getByRole('group', { name: 'Terminal shortcuts' })).toHaveCount(0)
    // The host received one launch of the agent that was tapped, and no more come after it.
    const launches = () => page.evaluate(() => window.krTestHost?.launches.map((launch) => launch.command) ?? [])
    await expect.poll(launches).toEqual([{ arguments: ['claude'] }])
    await page.waitForTimeout(SETTLE_MS)
    expect(await launches(), 'the agents the host started').toEqual([{ arguments: ['claude'] }])
  })
}

// A finger that stays down while the control under it changes. Chromium's protocol holds a touch down while the page
// draws; WebKit's `tap` has no held touch, so this case is Chromium's alone.
test('a finger that stays down on Stop while Send takes its place commits nothing, and the page says so', async ({
  page,
  browserName
}) => {
  test.skip(browserName !== 'chromium', 'a held touch needs the protocol of Chromium')
  await openSession(page, PHONES[0])
  const field = page.getByLabel('Message this session')
  const stop = page.getByTestId('composer-interrupt')
  await expect(stop).toBeVisible()
  // The control has stood where it is for longer than the settle time: a press that begins now is taken.
  await page.waitForTimeout(SETTLE_MS + 150)
  const box = await stop.boundingBox()
  expect(box, 'Stop has a box').not.toBeNull()
  if (box === null) return
  // The clicks that the page sees, each with the button it landed on, its detail and whether the engine made it, so that
  // the case cannot pass where the click that it means did not come: the words below are also said at the release, and
  // only that click reaches the commit.
  const clicks: { readonly button: string; readonly detail: number; readonly trusted: boolean }[] = []
  await page.exposeFunction('krRecordClick', (button: string, detail: number, trusted: boolean) => {
    clicks.push({ button, detail, trusted })
  })
  await page.evaluate(() => {
    document.addEventListener(
      'click',
      (event) => {
        const control = event.target instanceof Element ? event.target.closest('button') : null
        const record = (window as unknown as { krRecordClick: (button: string, detail: number, trusted: boolean) => Promise<void> })
          .krRecordClick
        void record(control?.textContent ?? '', event.detail, event.isTrusted)
      },
      true
    )
  })
  const client = await page.context().newCDPSession(page)
  await client.send('Input.dispatchTouchEvent', {
    type: 'touchStart',
    touchPoints: [{ x: box.x + box.width / 2, y: box.y + box.height / 2, id: 1 }]
  })
  // The finger stays down while the field fills and Send takes Stop's place under it, and it lifts after the settle time.
  await field.fill('then run the linter')
  await expect(page.getByRole('button', { name: 'Send', exact: true })).toBeVisible()
  await page.waitForTimeout(SETTLE_MS + 150)
  await client.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] })
  await expect
    .poll(() => clicks.some((click) => click.button === 'Send' && click.detail > 0 && click.trusted), {
      message: 'a click that the engine made, with a detail above zero, on the Send that took Stop’s place',
      timeout: CLICK_WAIT_BOUND_MS
    })
    .toBe(true)
  await expect(page.getByTestId('press-dropped')).toHaveText(DROPPED)
  await page.waitForTimeout(SETTLE_MS)
  expect(await page.evaluate(() => window.krTestHost?.interrupts ?? -1), 'the stops the host received').toBe(0)
  expect(await page.evaluate(() => window.krTestHost?.submissions ?? -1), 'the sends the host received').toBe(0)
})
