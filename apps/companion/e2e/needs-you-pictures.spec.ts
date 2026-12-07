/**
 * The phone's place "Needs you" and the sheets of its two requests, measured in a page: at 390 by 844
 * with the default text every answer stands in view in the sheet's foot with no scroll, and at 320 by
 * 720 with the largest text the foot stays inside the screen, above the body that scrolls. Each case
 * keeps a picture, in light and dark.
 */

import { expect, test, type Page } from '@playwright/test'

import { PRESENTATION_DEADLINE } from './bounds'
import { screenshotPath } from './evidence'

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** The largest accessibility size's body text, 53 points, against 17 at the default setting. */
const LARGEST = 53 / 17

/** The ratio the system gives the page, set before it loads, as a phone that already had it opens it. */
async function withSystemTextScale(page: Page, ratio: number): Promise<void> {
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

/** Opens the inbox and the sheet of the item that `rule` raised. */
async function openSheet(page: Page, rule: 'attention.pending_approval' | 'attention.pending_input'): Promise<void> {
  await page.goto('/harness.html?surface=ios&tab=attention')
  await page.locator(`[data-attention^="${rule}"]`).first().click()
  // The sheet arrives on a spring, and nothing is measured until it is at rest.
  await expect(page.getByTestId('sheet')).toHaveAttribute('data-presentation', 'here', {
    timeout: PRESENTATION_DEADLINE
  })
}

/** Where the foot and the sheet stand, and whether every control in the foot is inside the screen. */
const measured = (page: Page) =>
  page.evaluate(() => {
    const foot = document.querySelector<HTMLElement>('[data-testid="needs-you-foot"]')?.getBoundingClientRect()
    const sheet = document.querySelector<HTMLElement>('.sheet')?.getBoundingClientRect()
    if (foot === undefined || sheet === undefined) throw new Error('the sheet is not drawn')
    const inView = (box: DOMRect): boolean =>
      box.top >= 0 && box.left >= 0 && box.bottom <= window.innerHeight + 0.5 && box.right <= window.innerWidth + 0.5
    return {
      footBottom: foot.bottom,
      footHeight: foot.height,
      sheetHeight: sheet.height,
      screen: window.innerHeight,
      controlsOutside: Array.from(document.querySelectorAll<HTMLElement>('[data-testid="needs-you-foot"] button'))
        .filter((each) => !inView(each.getBoundingClientRect()))
        .map((each) => each.textContent ?? ''),
      messageInView: (() => {
        const heading = document.querySelector<HTMLElement>('[data-testid="approval"] h3, [data-testid="question-text"]')
        return heading === null ? false : inView(heading.getBoundingClientRect())
      })()
    }
  })

for (const scheme of ['light', 'dark'] as const) {
  test(`the place draws two cards and an agent's card, ${scheme}`, async ({ page }, info) => {
    await page.emulateMedia({ colorScheme: scheme })
    await page.setViewportSize({ width: 390, height: 844 })
    await page.goto('/harness.html?surface=ios&tab=attention')
    await page.evaluate((session) => {
      window.krTestHost?.records.raiseAgentWaiting(session, 'picture', 'Claude Code is waiting for you')
    }, SESSION_MAIN)
    await page.evaluate(() => {
      document.dispatchEvent(new Event('visibilitychange'))
    })
    await expect(page.getByTestId('needs-you-agent-card')).toBeVisible()
    const strong = await page.evaluate(
      () => document.querySelectorAll('.nu-card .btn-primary.nu-review').length === document.querySelectorAll('.nu-card').length
    )
    expect(strong, 'every card has one strong action').toBe(true)
    await page.screenshot({ path: screenshotPath(`kr-tpx1-place-${scheme}-${info.project.name}`) })
  })

  test(`the sheet of an approval keeps every answer in view at 390 by 844, ${scheme}`, async ({ page }, info) => {
    await page.emulateMedia({ colorScheme: scheme })
    await page.setViewportSize({ width: 390, height: 844 })
    await openSheet(page, 'attention.pending_approval')
    const box = await measured(page)
    expect(box.controlsOutside, 'controls of the foot that lie outside the screen').toEqual([])
    expect(box.messageInView, 'the summary of the request is in view').toBe(true)
    await page.screenshot({ path: screenshotPath(`kr-tpx1-approval-${scheme}-${info.project.name}`) })
  })

  test(`the sheet of a question shows Send answer without and with a choice, ${scheme}`, async ({ page }, info) => {
    await page.emulateMedia({ colorScheme: scheme })
    await page.setViewportSize({ width: 390, height: 844 })
    await openSheet(page, 'attention.pending_input')
    const box = await measured(page)
    expect(box.controlsOutside, 'controls of the foot that lie outside the screen').toEqual([])
    await page.screenshot({ path: screenshotPath(`kr-tpx1-question-none-${scheme}-${info.project.name}`) })
    await page.getByTestId('question').first().getByRole('radio').first().check()
    await page.screenshot({ path: screenshotPath(`kr-tpx1-question-chosen-${scheme}-${info.project.name}`) })
  })

  test(`the sheet of an approval at 320 by 720 with the largest text, ${scheme}`, async ({ page }, info) => {
    await page.emulateMedia({ colorScheme: scheme })
    await withSystemTextScale(page, LARGEST)
    await page.setViewportSize({ width: 320, height: 720 })
    await openSheet(page, 'attention.pending_approval')
    const box = await measured(page)
    expect(box.footBottom, 'the foot ends inside the screen').toBeLessThanOrEqual(box.screen + 0.5)
    await page.screenshot({ path: screenshotPath(`kr-tpx1-approval-largest-${scheme}-${info.project.name}`) })
  })
}
