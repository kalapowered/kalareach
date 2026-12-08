/**
 * A phone screen that throws shows a plain word inside the bars, and a way on.
 *
 * The harness makes the sessions list answer with an entry that the screen cannot draw
 * (`?break=sessions`), so the screen throws while it renders, in the page as a person has it. The
 * fallback stands between the bars with the settings control alive, it fits at the narrowest width
 * and the largest text, Try again draws the screen anew once the host answers as it should, and a
 * move to another place works while this one is stopped.
 */

import { expect, test, type Page } from '@playwright/test'

import { screenshotPath } from './evidence'
import { LARGEST, SCREENS, TARGET, withSystemTextScale } from './phone-sizes'

const BROKEN = '/harness.html?surface=ios&tab=sessions&break=sessions'
const TITLE = 'This screen stopped working'

/** Opens the broken sessions place at a size and waits until the fallback is drawn. */
async function openBroken(
  page: Page,
  scheme: 'light' | 'dark',
  screen: (typeof SCREENS)[number] = SCREENS[0],
  scale = 1
): Promise<void> {
  await page.emulateMedia({ colorScheme: scheme })
  await withSystemTextScale(page, scale)
  await page.setViewportSize({ width: screen.width, height: screen.height })
  await page.goto(BROKEN)
  await page.waitForSelector('.m-shell')
  await expect(page.getByRole('heading', { level: 2, name: TITLE })).toBeVisible()
}

/** A box that the page measured: the case fails where the element is not drawn. */
async function boxOf(page: Page, selector: string): Promise<{ x: number; y: number; width: number; height: number }> {
  const box = await page.locator(selector).first().boundingBox()
  if (box === null) throw new Error(`${selector} is not drawn`)
  return box
}

for (const scheme of ['light', 'dark'] as const) {
  test(`draws the stopped screen between the bars at 390 by 844, ${scheme}`, async ({ page }) => {
    await openBroken(page, scheme)
    const top = await boxOf(page, '.m-topbar')
    const bar = await boxOf(page, '.m-tabbar')
    const fault = await boxOf(page, '[data-testid="screen-fault"]')
    const main = await boxOf(page, '.m-main')
    expect(fault.y, 'below the top bar').toBeGreaterThanOrEqual(top.y + top.height - 1)
    expect(fault.y + fault.height, 'above the tab bar').toBeLessThanOrEqual(bar.y + 1)
    expect(fault.y + fault.height, 'inside the main region').toBeLessThanOrEqual(main.y + main.height + 1)
    expect(fault.x).toBeGreaterThanOrEqual(0)
    expect(fault.x + fault.width).toBeLessThanOrEqual(390)
    await expect(page.getByRole('heading', { level: 1, name: 'Sessions' })).toBeVisible()
    await expect(page.getByRole('button', { name: 'Settings' })).toBeVisible()
    await expect(page.getByRole('navigation', { name: 'Sections' }).getByRole('button')).toHaveCount(3)
    await expect(page.getByTestId('screen-fault').getByText('Your sessions keep running on the computer.')).toBeVisible()
    // The words are said to a screen reader once, through the page's live region.
    await expect(page.locator('[data-announcements] p', { hasText: TITLE })).toHaveCount(1)
    await page.screenshot({ path: screenshotPath(`kr-boundary-place-${scheme}-${test.info().project.name}`) })
  })
}

test('holds its words and its button at 320 by 568 in the largest text', async ({ page }) => {
  await openBroken(page, 'light', SCREENS[1], LARGEST)
  const fault = page.getByTestId('screen-fault')
  expect(await fault.evaluate((element) => element.scrollWidth <= element.clientWidth), 'nothing runs sideways').toBe(
    true
  )
  for (const part of [page.getByRole('heading', { name: TITLE }), page.getByRole('button', { name: 'Try again' })]) {
    const box = await part.boundingBox()
    expect(box).not.toBeNull()
    expect(box?.x).toBeGreaterThanOrEqual(0)
    expect((box?.x ?? 0) + (box?.width ?? 0)).toBeLessThanOrEqual(320)
  }
  const button = await page.getByRole('button', { name: 'Try again' }).boundingBox()
  expect(button?.height).toBeGreaterThanOrEqual(TARGET.ios)
  expect(button?.width).toBeGreaterThanOrEqual(TARGET.ios)
})

test('brings the place back with Try again once the host answers as it should', async ({ page }) => {
  await openBroken(page, 'light')
  await page.evaluate(() => {
    window.krTestBreak?.mend()
  })
  await page.getByRole('button', { name: 'Try again' }).click()
  await expect(page.getByTestId('screen-fault')).toHaveCount(0)
  await expect(page.getByTestId('session-number').first()).toBeVisible()
  await expect(page.getByRole('heading', { level: 1, name: 'Sessions' })).toBeVisible()
})

test('moves to another place while this one is stopped', async ({ page }) => {
  await openBroken(page, 'light')
  const bar = page.getByRole('navigation', { name: 'Sections' })
  await bar.getByRole('button', { name: /^Computers/ }).click()
  await expect(page.getByRole('heading', { level: 1, name: 'Computers' })).toBeVisible()
  await expect(page.getByTestId('screen-fault')).toHaveCount(0)
  await bar.getByRole('button', { name: /^Needs you/ }).click()
  await expect(page.getByRole('heading', { level: 1, name: 'Needs you' })).toBeVisible()
  await expect(page.getByTestId('screen-fault')).toHaveCount(0)
})
