/**
 * The line that says what became of the newest send, in the conversation. It stands out of the flow on the composer's top
 * edge, so that nothing a person can press moves when it comes: the field, Send and Stop, and the conversation, keep their
 * rectangles. One line stands there at a time: while the line of a dropped press stands, this one is not drawn, and it is
 * drawn again when the other has gone. Its words stay in the page in both states.
 */

import { expect, test, type Page } from './page-errors'

import { SETTLE_MS } from '../src/mobile/session/settle'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** The largest accessibility size's body text, 53 points, against 17 at the default setting. */
const LARGEST = 53 / 17

const SCREENS = [
  { label: '390 by 844 at the ordinary text size', width: 390, height: 844, scale: 1 },
  { label: '320 by 568 at the largest text', width: 320, height: 568, scale: LARGEST }
] as const

type Screen = (typeof SCREENS)[number]

test.use({ hasTouch: true })

/** The ratio the system gives the page, set before it loads. */
async function withTextScale(page: Page, ratio: number): Promise<void> {
  await page.addInitScript((value) => {
    const apply = (): boolean => {
      const root = document.documentElement as HTMLElement | null
      if (root === null) return false
      root.style.setProperty('--text-scale', String(value))
      return true
    }
    if (!apply()) {
      new MutationObserver((_, observer) => {
        if (apply()) observer.disconnect()
      }).observe(document, { childList: true })
    }
  }, ratio)
}

/** Opens the session on its conversation, where a turn is running, and waits for the composer. */
async function openSession(page: Page, screen: Screen): Promise<void> {
  await withTextScale(page, screen.scale)
  await page.setViewportSize({ width: screen.width, height: screen.height })
  await page.goto(`/harness.html?surface=ios&session=${SESSION}`)
  await page.getByRole('tab', { name: 'Chat' }).click()
  await expect(page.getByText('Looking into why the reconnect test is flaky.')).toBeVisible()
  await expect(page.getByLabel('Message this session')).toBeVisible()
}

/** The rectangles of the field, of the box that holds Send and Stop, and of the conversation's pane, on a grid of sixty-fourths. */
function rectangles(page: Page): Promise<string[]> {
  return page.evaluate(() =>
    ['.m-session textarea[id^="composer-"]', '.m-session .ms-send', '.m-session .ms-body > .m-pane'].map((selector) => {
      const box = document.querySelector(selector)?.getBoundingClientRect()
      if (box === undefined) return `${selector}: none`
      return `${selector}: ${[box.left, box.top, box.width, box.height].map((value) => (Math.round(value * 64) / 64).toFixed(2)).join(',')}`
    })
  )
}

/** One tap of a finger at the centre of a control, which answers the point that it tapped. */
async function tapAt(page: Page, selector: string): Promise<{ readonly x: number; readonly y: number }> {
  const control = page.locator(selector)
  await control.scrollIntoViewIfNeeded()
  const box = await control.boundingBox()
  if (box === null) throw new Error(`${selector} has no box`)
  const point = { x: box.x + box.width / 2, y: box.y + box.height / 2 }
  await page.touchscreen.tap(point.x, point.y)
  return point
}

for (const screen of SCREENS) {
  test(`the field, Send and Stop and the conversation keep their rectangles while the state line comes and stands, on ${screen.label}`, async ({
    page
  }) => {
    await openSession(page, screen)
    await page.getByLabel('Message this session').fill('then run the linter')
    await expect(page.getByRole('button', { name: 'Send', exact: true })).toBeEnabled()
    const before = await rectangles(page)
    await tapAt(page, '.ms-send-button')
    const line = page.getByTestId('send-state')
    await expect(line, 'the state line of the send').toBeAttached()
    await expect(line, 'the state line is drawn').not.toHaveAttribute('data-unseen')
    await expect(line, 'the state line is not held back').not.toHaveAttribute('data-yields')
    await expect(page.getByTestId('composer-interrupt'), 'Stop took the place of Send').toBeVisible()
    await page.waitForTimeout(SETTLE_MS)
    expect(await rectangles(page), 'the rectangles of the field, of Send and Stop and of the conversation').toEqual(before)
  })

  test(`the state line is not drawn while the line of a dropped press stands, and is drawn when it has gone, on ${screen.label}`, async ({
    page
  }) => {
    await openSession(page, screen)
    await page.getByLabel('Message this session').fill('then run the linter')
    await expect(page.getByRole('button', { name: 'Send', exact: true })).toBeEnabled()
    const first = await tapAt(page, '.ms-send-button')
    const line = page.getByTestId('send-state')
    await expect(line).toBeAttached()
    await expect(line, 'the state line is drawn before any press is dropped').not.toHaveAttribute('data-yields')
    await expect(page.getByTestId('composer-interrupt')).toBeVisible()
    // The second tap of a double tap, on the point of the first, which Stop now holds inside its settle time.
    await page.touchscreen.tap(first.x, first.y)
    const dropped = page.getByTestId('press-dropped')
    await expect(dropped).toHaveText('That press did nothing: the button had just changed.')
    await expect(line, 'the state line is held back while the dropped line stands').toHaveAttribute('data-yields', '')
    const held = await line.boundingBox()
    expect(held === null || held.width <= 1, 'the state line has no box on the screen').toBe(true)
    expect(await line.textContent(), 'its words stay in the page').not.toBe('')
    // The dropped line stands where its own rule puts it, on the composer's top edge: the state line moved nothing of it.
    const place = await page.evaluate(() => {
      const words = document.querySelector<HTMLElement>('[data-testid="press-dropped"]')
      const composer = document.querySelector<HTMLElement>('.m-session > .m-composer')
      if (words === null || composer === null) return null
      return {
        gap: composer.getBoundingClientRect().top - words.getBoundingClientRect().bottom,
        margin: parseFloat(getComputedStyle(words).marginBottom)
      }
    })
    expect(place, 'the dropped line and the composer are drawn').not.toBeNull()
    expect(Math.abs((place?.gap ?? 99) - (place?.margin ?? 0)), 'how far the dropped line lies from where its rule puts it').toBeLessThanOrEqual(1)
    // A tap on Stop after the settle time is a press that commits, which clears the dropped line.
    await page.waitForTimeout(SETTLE_MS + 150)
    await tapAt(page, '[data-testid="composer-interrupt"]')
    await expect(dropped, 'the dropped line has gone').toHaveText('')
    await expect(line, 'the state line is drawn again').not.toHaveAttribute('data-yields')
  })
}
