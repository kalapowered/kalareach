/**
 * The phone's place "Needs you" and the sheets of its two requests, measured in a page: at 390 by 844
 * with the default text every answer stands in view in the sheet's foot with no scroll, and at 320 by
 * 720 with the largest text the sheet, one scroll, keeps its head's words and a line of the request in
 * view at its start and the safety sentence with every answer in view at its end. Each case keeps a
 * picture, in light and dark.
 */

import { expect, test, type Page } from '@playwright/test'

import { PRESENTATION_DEADLINE } from './bounds'
import { screenshotPath } from './evidence'
import { defineSeenRoom, type SeenRoom } from './seen-room'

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
  await defineSeenRoom(page)
}

/** Scrolls the sheet's one scroll to its start or its end, as a finger does. */
const scrollSheet = (page: Page, where: 'start' | 'end') =>
  page.evaluate((to) => {
    const sheet = document.querySelector<HTMLElement>('.sheet')
    if (sheet === null) throw new Error('the sheet is not drawn')
    sheet.scrollTop = to === 'start' ? 0 : sheet.scrollHeight - sheet.clientHeight
  }, where)

/**
 * Where the sheet stands, and whether every control in the foot lies whole in the room that a person
 * sees where a finger at its centre finds it, and whether the request's first line does.
 */
const measured = (page: Page) =>
  page.evaluate(() => {
    const { seen } = window as unknown as { seen: SeenRoom }
    const sheet = document.querySelector<HTMLElement>('.sheet')?.getBoundingClientRect()
    if (sheet === undefined) throw new Error('the sheet is not drawn')
    const controls = Array.from(document.querySelectorAll<HTMLElement>('[data-testid="needs-you-foot"] button'))
    const heading = document.querySelector<HTMLElement>('[data-testid="approval"] h3, [data-testid="question-text"]')
    const firstOf = (): DOMRect | null => {
      if (heading === null) return null
      const range = document.createRange()
      range.selectNodeContents(heading)
      return range.getClientRects()[0] ?? null
    }
    // The summary's first line is brought into view by the sheet's one scroll, as a finger does.
    const before = firstOf()
    if (heading !== null && before !== null) {
      const view = seen.room(heading)
      if (before.top < view.top - 1 || before.bottom > view.bottom + 1) {
        const scroller = document.querySelector<HTMLElement>('.sheet')
        if (scroller !== null) scroller.scrollTop += (before.top + before.bottom) / 2 - (view.top + view.bottom) / 2
      }
    }
    const line = firstOf()
    return {
      sheetTop: sheet.top,
      sheetBottom: sheet.bottom,
      screen: window.innerHeight,
      // How many answers the foot draws: one that is absent leaves nothing to measure.
      count: controls.length,
      controlsOutside: controls
        .filter((each) => !(seen.whole(each) && seen.found(each)))
        .map((each) => each.textContent ?? ''),
      messageInView: heading !== null && line !== null && seen.inside(line, heading)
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
    expect(box.count, 'the foot draws the three decisions; the way to the session goes by with the request').toBe(3)
    expect(box.controlsOutside, 'controls of the foot that lie outside the room that a person sees, or that a finger misses').toEqual([])
    expect(box.messageInView, 'the summary of the request is in view').toBe(true)
    await page.screenshot({ path: screenshotPath(`needs-you-approval-${scheme}-${info.project.name}`) })
  })

  test(`the sheet of a question shows Send answer without and with a choice, ${scheme}`, async ({ page }, info) => {
    await page.emulateMedia({ colorScheme: scheme })
    await page.setViewportSize({ width: 390, height: 844 })
    await openSheet(page, 'attention.pending_input')
    const box = await measured(page)
    expect(box.count, 'the foot draws Send answer; the way to the session goes by with the request').toBe(1)
    expect(box.controlsOutside, 'controls of the foot that lie outside the room that a person sees, or that a finger misses').toEqual([])
    await page.screenshot({ path: screenshotPath(`needs-you-question-none-${scheme}-${info.project.name}`) })
    await page.getByTestId('question').first().getByRole('radio').first().check()
    await page.screenshot({ path: screenshotPath(`needs-you-question-chosen-${scheme}-${info.project.name}`) })
  })

  test(`the sheet of an approval at 320 by 720 with the largest text, ${scheme}`, async ({ page }, info) => {
    await page.emulateMedia({ colorScheme: scheme })
    await withSystemTextScale(page, LARGEST)
    await page.setViewportSize({ width: 320, height: 720 })
    await openSheet(page, 'attention.pending_approval')
    // The sheet stays on the screen, and the sheet's scroll from its start reaches a line of the summary.
    const box = await measured(page)
    expect(box.sheetTop, 'the sheet starts inside the screen').toBeGreaterThanOrEqual(0)
    expect(box.sheetBottom, 'the sheet ends inside the screen').toBeLessThanOrEqual(box.screen + 0.5)
    await scrollSheet(page, 'start')
    await page.screenshot({ path: screenshotPath(`needs-you-approval-largest-${scheme}-${info.project.name}`) })
    expect((await measured(page)).messageInView, "the summary's first line is reached, whole in the room that a person sees").toBe(true)

    // The sheet's scroll reaches the end: the whole of the safety sentence and every answer are in view
    // there, and the way to the session is reached by the same scroll.
    await scrollSheet(page, 'end')
    const end = await page.evaluate(() => {
      const { seen } = window as unknown as { seen: SeenRoom }
      const sentence = document.querySelector<HTMLElement>('[data-testid="approval-authority"]')
      const answers = Array.from(document.querySelectorAll<HTMLElement>('.approval-decisions [data-option]'))
      if (sentence === null) throw new Error('the foot draws no sentence')
      return {
        sentence: { whole: seen.whole(sentence), found: seen.found(sentence) },
        answers: answers.map((each) => ({ id: each.getAttribute('data-option') ?? '', whole: seen.whole(each), found: seen.found(each) }))
      }
    })
    expect(end.sentence, 'the whole sentence is in view at the end of the sheet').toEqual({ whole: true, found: true })
    expect(end.answers.length, 'the sheet draws the answers').toBeGreaterThan(0)
    for (const each of end.answers) {
      expect(each, `${each.id} is in view at the end of the sheet`).toEqual({ id: each.id, whole: true, found: true })
    }
    await page.screenshot({ path: screenshotPath(`needs-you-approval-largest-end-${scheme}-${info.project.name}`) })
    const way = await page.evaluate(() => {
      const { seen } = window as unknown as { seen: SeenRoom }
      const open = document.querySelector<HTMLElement>('.nu-open')
      if (open === null) throw new Error('the sheet draws no way to the session')
      seen.reach(open)
      return { whole: seen.whole(open), found: seen.found(open) }
    })
    expect(way, 'the way to the session is reached by the sheet scroll, whole and found').toEqual({ whole: true, found: true })
  })
}
