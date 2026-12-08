/**
 * A compact line keeps its wait time at the right of its first row. With a request of three lines at
 * 390 points the time shares the first row's top with the session's words and lies over the request,
 * never under it. At the largest text on the narrowest screen the time takes a row of its own above
 * the words, at the right edge of the line. Each case keeps a picture.
 */

import { expect, test, type Page } from '@playwright/test'

import { screenshotPath } from './evidence'
import { LARGEST, raiseRequests, withSystemTextScale } from './phone-sizes'

const REQUEST =
  'Run the full release build for every target on the build machine, then publish the packages and tell me when it is done'

/** Where the parts of the line that holds the long request stand, and how many lines the request takes. */
async function readLine(page: Page) {
  return page.evaluate((request) => {
    const edges = (box: DOMRect) => ({ left: box.left, right: box.right, top: box.top, bottom: box.bottom })
    const line = Array.from(document.querySelectorAll<HTMLElement>('.nu-line')).find((each) =>
      (each.textContent ?? '').includes(request)
    )
    if (line === undefined) throw new Error('no compact line holds the request')
    const title = line.querySelector('.nu-line-title') as HTMLElement
    const ask = line.querySelector('.nu-line-ask') as HTMLElement
    const wait = line.querySelector('.nu-wait') as HTMLElement
    const range = document.createRange()
    range.selectNodeContents(ask)
    const askLines = new Set(Array.from(range.getClientRects()).map((rect) => Math.round(rect.top)))
    return {
      line: edges(line.getBoundingClientRect()),
      title: edges(title.getBoundingClientRect()),
      ask: edges(ask.getBoundingClientRect()),
      wait: edges(wait.getBoundingClientRect()),
      askLines: askLines.size
    }
  }, REQUEST)
}

for (const scheme of ['light', 'dark'] as const) {
  test(`a compact line at 390 by 844 holds the wait time at the right of its first row, ${scheme}`, async ({ page }, info) => {
    await page.emulateMedia({ colorScheme: scheme })
    await page.setViewportSize({ width: 390, height: 844 })
    await page.goto('/harness.html?surface=ios&tab=attention')
    await page.locator('.nu-card').first().waitFor()
    await raiseRequests(page, 1, () => REQUEST)
    const seen = await readLine(page)
    expect(seen.askLines, 'the request takes three lines or more').toBeGreaterThanOrEqual(3)
    expect(seen.wait.top, "the time starts on the first row, level with the session's words").toBeLessThan(seen.title.bottom)
    expect(Math.abs(seen.wait.top - seen.title.top), "the time's top is the title's top, to a baseline's rounding").toBeLessThanOrEqual(8)
    expect(seen.wait.bottom, 'the time is over the request, not under it').toBeLessThanOrEqual(seen.ask.top + 1)
    expect(seen.wait.right, 'the time stands at the right of the line').toBeGreaterThan(seen.line.right - 24)
    expect(seen.wait.left, 'the time is right of the session words').toBeGreaterThanOrEqual(seen.title.left)
    await page.screenshot({ path: screenshotPath(`needs-you-compact-three-lines-${scheme}-${info.project.name}`) })
  })
}

test('a compact line at 320 by 568 with the default text keeps the time on the first row, at the right', async ({ page }, info) => {
  await page.setViewportSize({ width: 320, height: 568 })
  await page.goto('/harness.html?surface=ios&tab=attention')
  await page.locator('.nu-card').first().waitFor()
  await raiseRequests(page, 1, () => REQUEST)
  const seen = await readLine(page)
  expect(seen.wait.top, "the time starts on the first row, level with the session's words").toBeLessThan(seen.title.bottom)
  expect(seen.wait.left, 'the time stands beside the session words, at their right').toBeGreaterThanOrEqual(seen.title.right - 1)
  expect(seen.wait.right, 'the time stands at the right of the line').toBeGreaterThan(seen.line.right - 24)
  expect(seen.wait.bottom, 'the time is over the request, not under it').toBeLessThanOrEqual(seen.ask.top + 1)
  await page.locator('.nu-line', { hasText: REQUEST }).evaluate((line) => line.scrollIntoView({ block: 'start' }))
  await page.screenshot({ path: screenshotPath(`needs-you-compact-320-default-${info.project.name}`) })
})

test('a compact line at 320 by 568 with the largest text puts the time on a row above the words, at the right', async ({ page }, info) => {
  await withSystemTextScale(page, LARGEST)
  await page.setViewportSize({ width: 320, height: 568 })
  await page.goto('/harness.html?surface=ios&tab=attention')
  await page.locator('.nu-card').first().waitFor()
  await raiseRequests(page, 1, () => REQUEST)
  const seen = await readLine(page)
  expect(seen.wait.bottom, 'the time is above the title').toBeLessThanOrEqual(seen.title.top + 1)
  expect(seen.wait.right, 'the time is right-aligned in the line').toBeGreaterThan(seen.line.right - 40)
  expect(seen.title.bottom, 'the title is above the request').toBeLessThanOrEqual(seen.ask.top + 1)
  // The picture starts at the line's top, where its time and its title are.
  await page.locator('.nu-line', { hasText: REQUEST }).evaluate((line) => line.scrollIntoView({ block: 'start' }))
  await page.screenshot({ path: screenshotPath(`needs-you-compact-largest-${info.project.name}`) })
})
