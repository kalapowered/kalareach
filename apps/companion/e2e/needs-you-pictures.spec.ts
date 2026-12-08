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
    const within = (box: DOMRect, outer: DOMRect): boolean =>
      box.top >= outer.top - 0.5 && box.bottom <= outer.bottom + 0.5 && box.left >= outer.left - 0.5 && box.right <= outer.right + 0.5
    const controls = Array.from(document.querySelectorAll<HTMLElement>('[data-testid="needs-you-foot"] button'))
    return {
      footBottom: foot.bottom,
      footHeight: foot.height,
      sheetHeight: sheet.height,
      screen: window.innerHeight,
      // How many answers the foot draws: one that is absent leaves nothing to measure.
      count: controls.length,
      // A control counts as in view only inside the screen, the foot and the sheet that clip it, and
      // where a finger at its centre finds it.
      controlsOutside: controls
        .filter((each) => {
          const box = each.getBoundingClientRect()
          const found = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2)
          return !(inView(box) && within(box, foot) && within(box, sheet) && (found === each || each.contains(found)))
        })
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
      () =>
        document.querySelectorAll('.nu-card .btn-primary.nu-review').length === 1 &&
        document.querySelectorAll('.nu-card .btn.nu-tonal.nu-review').length === document.querySelectorAll('.nu-card').length - 1 &&
        document.querySelector('.nu-stack > li:first-child .btn-primary.nu-review') !== null
    )
    expect(strong, 'the first card has the one filled action and every other card a tonal one').toBe(true)
    await page.screenshot({ path: screenshotPath(`needs-you-place-${scheme}-${info.project.name}`) })
  })

  test(`the sheet of an approval keeps every answer in view at 390 by 844, ${scheme}`, async ({ page }, info) => {
    await page.emulateMedia({ colorScheme: scheme })
    await page.setViewportSize({ width: 390, height: 844 })
    await openSheet(page, 'attention.pending_approval')
    const box = await measured(page)
    expect(box.count, 'the foot draws the three decisions and the way to the session').toBe(4)
    expect(box.controlsOutside, 'controls of the foot that lie outside it, the sheet or the screen, or that a finger misses').toEqual([])
    expect(box.messageInView, 'the summary of the request is in view').toBe(true)
    await page.screenshot({ path: screenshotPath(`needs-you-approval-${scheme}-${info.project.name}`) })
  })

  test(`the sheet of a question shows Send answer without and with a choice, ${scheme}`, async ({ page }, info) => {
    await page.emulateMedia({ colorScheme: scheme })
    await page.setViewportSize({ width: 390, height: 844 })
    await openSheet(page, 'attention.pending_input')
    const box = await measured(page)
    expect(box.count, 'the foot draws Send answer and the way to the session').toBe(2)
    expect(box.controlsOutside, 'controls of the foot that lie outside it, the sheet or the screen, or that a finger misses').toEqual([])
    await page.screenshot({ path: screenshotPath(`needs-you-question-none-${scheme}-${info.project.name}`) })
    await page.getByTestId('question').first().getByRole('radio').first().check()
    await page.screenshot({ path: screenshotPath(`needs-you-question-chosen-${scheme}-${info.project.name}`) })
  })

  test(`the sheet of an approval at 320 by 720 with the largest text, ${scheme}`, async ({ page }, info) => {
    await page.emulateMedia({ colorScheme: scheme })
    await withSystemTextScale(page, LARGEST)
    await page.setViewportSize({ width: 320, height: 720 })
    await openSheet(page, 'attention.pending_approval')
    const box = await measured(page)
    expect(box.footBottom, 'the foot ends inside the screen').toBeLessThanOrEqual(box.screen + 0.5)

    // The sheet stays on the screen, and the foot takes up to half of it.
    const frame = await page.evaluate(() => {
      const sheet = document.querySelector<HTMLElement>('.sheet')?.getBoundingClientRect()
      const foot = document.querySelector<HTMLElement>('[data-testid="needs-you-foot"]')?.getBoundingClientRect()
      if (sheet === undefined || foot === undefined) throw new Error('the sheet is not drawn')
      return { sheetTop: sheet.top, sheetBottom: sheet.bottom, sheetHeight: sheet.height, footHeight: foot.height }
    })
    expect(frame.sheetTop, 'the sheet starts inside the screen').toBeGreaterThanOrEqual(0)
    expect(frame.sheetBottom, 'the sheet ends inside the screen').toBeLessThanOrEqual(box.screen + 0.5)
    expect(frame.footHeight, 'the foot takes no more than half of the sheet').toBeLessThanOrEqual(frame.sheetHeight / 2 + 1)

    // With no keyboard the body keeps its floor, two fingers of room above its own padding, and the
    // heading of the summary starts in the body's visible box, which lies inside the screen.
    const floor = await page.evaluate(() => {
      const body = document.querySelector<HTMLElement>('.sheet > .dialog-body')?.getBoundingClientRect()
      const heading = document.querySelector<HTMLElement>('[data-testid="approval"] h3')?.getBoundingClientRect()
      const target = parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--target'))
      return body === undefined || heading === undefined
        ? null
        : {
            height: body.height,
            least: 2 * target + 48,
            headingTop: heading.top,
            bodyTop: body.top,
            bodyBottom: body.bottom,
            screen: window.innerHeight
          }
    })
    expect(floor, 'the sheet has its body and the summary its heading').not.toBeNull()
    expect(floor?.height, 'the body keeps its floor').toBeGreaterThanOrEqual((floor?.least ?? 0) - 0.5)
    expect(floor?.headingTop, "the summary's heading starts inside the body's visible box").toBeGreaterThanOrEqual(
      (floor?.bodyTop ?? 0) - 0.5
    )
    expect(floor?.headingTop, "the summary's heading starts above the body's end").toBeLessThan(floor?.bodyBottom ?? 0)
    expect(floor?.bodyBottom, 'the body ends inside the screen').toBeLessThanOrEqual((floor?.screen ?? 0) + 0.5)

    // At rest the whole of the safety sentence and the first answer begin inside the foot.
    const rows = () =>
      page.evaluate(() => {
        const foot = document.querySelector<HTMLElement>('[data-testid="needs-you-foot"]')
        if (foot === null) throw new Error('the foot is not drawn')
        const edge = foot.getBoundingClientRect()
        const at = (selector: string, last = false): DOMRect => {
          const found = Array.from(foot.querySelectorAll<HTMLElement>(selector))
          const one = last ? found[found.length - 1] : found[0]
          if (one === undefined) throw new Error(`the foot holds no ${selector}`)
          return one.getBoundingClientRect()
        }
        return {
          footTop: edge.top,
          footBottom: edge.bottom,
          sentence: at('[data-testid="approval-authority"]'),
          first: at('.approval-decisions [data-option]'),
          last: at('.approval-decisions [data-option]', true),
          open: at('.nu-open')
        }
      })
    const rest = await rows()
    expect(rest.sentence.top, 'the sentence starts in the foot').toBeGreaterThanOrEqual(rest.footTop)
    expect(rest.sentence.bottom, 'the whole sentence is in view at rest').toBeLessThanOrEqual(rest.footBottom)
    expect(rest.first.top, 'the first answer is in view at rest, a finger of it at least').toBeLessThanOrEqual(
      rest.footBottom - 44
    )
    await page.screenshot({ path: screenshotPath(`needs-you-approval-largest-${scheme}-${info.project.name}`) })

    // The rows of the foot scroll on to the last answer and the way to the session.
    await page.getByTestId('needs-you-foot-rows').evaluate((element) => {
      element.scrollTop = element.scrollHeight
    })
    const end = await rows()
    expect(end.last.bottom, 'the last answer is in view at the end of the foot').toBeLessThanOrEqual(end.footBottom)
    expect(end.last.top, 'the last answer is in view at the end of the foot').toBeGreaterThanOrEqual(end.footTop)
    expect(end.open.bottom, 'the way to the session is in view at the end of the foot').toBeLessThanOrEqual(end.footBottom)
    await page.screenshot({ path: screenshotPath(`needs-you-approval-largest-end-${scheme}-${info.project.name}`) })
  })
}
