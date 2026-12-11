/**
 * A session's retained output where the session repainted one line over and over.
 *
 * The reader joins a run of returns into one line end, so many pages of repaints read as a few lines
 * of text. The view reads older pages by itself while its text does not fill it, within the bounds of
 * 512 KiB fetched, eight requests and the window it holds, and the edge of a page breaks no line.
 */

import { expect, test, type Page } from './page-errors'

import { screenshotPath } from './evidence'

const MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** The bytes of one repaint: a return and an erase of the line, which print nothing. */
const REPAINT = '\r\u001b[K'

/** The main session's output is only what a case writes: what the scripted host held goes first. */
async function write(page: Page, text: string): Promise<void> {
  await page.evaluate(
    ({ session, written }) => {
      const records = window.krTestHost?.records
      if (records === undefined) throw new Error('the scripted host holds no records')
      records.forgetOutput(session, records.outputEnd(session))
      records.appendOutput(session, written)
    },
    { session: MAIN, written: text }
  )
}

/** Opens the page and the main session's Output view. */
async function openOutput(page: Page): Promise<void> {
  await page.getByRole('button', { name: 'Sessions' }).click()
  await page.getByTestId('session-row-1').click()
  await page.getByRole('tab', { name: 'Output' }).click()
}

test.describe("a session's retained output of repainted lines", () => {
  test('is read back by the view itself until the top of the output is reached', async ({ page }) => {
    await page.goto('/harness.html')
    await page.waitForSelector('.app-shell')
    // Three pages and a bit of repaints between the first line and the last.
    await write(page, `first line\r\n${REPAINT.repeat(52_000)}last line\r\n`)
    await openOutput(page)
    const scroll = page.getByTestId('output-scroll')
    await expect(scroll).toContainText('first line')
    await expect(scroll).toContainText('last line')
    await expect(page.getByTestId('output-gap')).toBeVisible()
    // The page at the end and the three before it, and the text is a few lines, not a line for each repaint.
    await expect(scroll.locator('[data-from]')).toHaveCount(4)
    const room = await scroll.evaluate((element) => element.clientHeight - element.scrollHeight)
    expect(room).toBeGreaterThanOrEqual(0)
    await expect(scroll).toHaveAttribute('data-following', 'true')
    await page.screenshot({ path: screenshotPath(`scrollback-output-fill-${test.info().project.name}`) })
  })

  test('is read back no further than the window holds, and the live end stays', async ({ page }) => {
    await page.goto('/harness.html')
    await page.waitForSelector('.app-shell')
    // More than the window holds: thirteen pages and a bit.
    await write(page, `first line\r\n${REPAINT.repeat(220_000)}last line\r\n`)
    await openOutput(page)
    const scroll = page.getByTestId('output-scroll')
    const pages = scroll.locator('[data-from]')
    await expect(scroll).toContainText('last line')
    await expect(pages).toHaveCount(8)
    // Nothing more is read, and the top of the output was not reached.
    await page.waitForTimeout(600)
    await expect(pages).toHaveCount(8)
    await expect(scroll).not.toContainText('first line')
    await expect(page.getByTestId('output-gap')).toHaveCount(0)
    await expect(scroll).toHaveAttribute('data-following', 'true')
    await page.screenshot({ path: screenshotPath(`scrollback-output-bounded-${test.info().project.name}`) })
  })

  test('breaks no line at the edge of a page where the bytes hold no line feed', async ({ page }) => {
    await page.goto('/harness.html')
    await page.waitForSelector('.app-shell')
    // One line of 100,000 characters: the window holds the last page, and the page before it is read on a scroll up.
    await write(page, 'x'.repeat(100_000))
    await openOutput(page)
    const scroll = page.getByTestId('output-scroll')
    const pages = scroll.locator('[data-from]')
    await expect(pages).toHaveCount(1)
    await scroll.evaluate((element) => {
      element.scrollTop = 0
    })
    await expect(pages).toHaveCount(2)
    // The older page ends on the line where the newer page begins.
    const edge = await scroll.evaluate((element) => {
      const [older, newer] = Array.from(element.querySelectorAll<HTMLElement>('[data-from]'))
      const ends = older?.getClientRects() ?? []
      const begins = newer?.getClientRects() ?? []
      const last = ends[ends.length - 1]
      const first = begins[0]
      return last === undefined || first === undefined ? null : Math.abs(last.top - first.top)
    })
    expect(edge).not.toBeNull()
    expect(edge ?? Number.POSITIVE_INFINITY).toBeLessThan(2)
    await page.screenshot({ path: screenshotPath(`scrollback-output-edge-${test.info().project.name}`) })
  })
})
