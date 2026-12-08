/**
 * The place "Needs you" has one filled control and its other actions are tonal; the compact form is a
 * first card and lines; a settings row with a switch keeps the switch at the row's right edge, whole,
 * at every size. Each case keeps a picture.
 */

import { expect, test, type Page } from '@playwright/test'

import { PRESENTATION_DEADLINE } from './bounds'
import { screenshotPath } from './evidence'
import { brokenWords } from './layout'

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** The largest accessibility size's body text, 53 points, against 17 at the default setting. */
const LARGEST = 53 / 17

/** The ratio the system gives the page, set before it loads. */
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

/** Reads the host's list again now. */
async function readNow(page: Page): Promise<void> {
  await page.evaluate(() => {
    document.dispatchEvent(new Event('visibilitychange'))
  })
}

/** Makes the host hold `extra` more requests that wait, as the scripted host's notices raised as approvals. */
async function raiseRequests(page: Page, count: number): Promise<void> {
  await page.evaluate((wanted) => {
    for (let index = 0; index < wanted; index += 1) {
      const item = window.krTestHost?.records.attentionItem('attention.application_notice') as unknown as
        | { rule: string; summary: string | null; trusted: boolean }
        | undefined
      if (item === undefined) throw new Error('the host holds no notice')
      item.rule = 'attention.pending_approval'
      item.trusted = true
      item.summary = `Request ${String(index + 1)}`
    }
  }, count)
  await readNow(page)
}

/** What the place draws: how many filled controls, tonal controls, cards and lines. */
const shapes = (page: Page) =>
  page.evaluate(() => ({
    filled: document.querySelectorAll('[data-testid="needs-you-list"] .btn-primary').length,
    tonal: document.querySelectorAll('[data-testid="needs-you-list"] .btn.nu-tonal').length,
    cards: document.querySelectorAll('[data-testid="needs-you-list"] .nu-card').length,
    lines: document.querySelectorAll('[data-testid="needs-you-list"] .nu-line').length,
    firstFilled: document.querySelector('[data-testid="needs-you-list"] > li:first-child .btn-primary') !== null
  }))

/** Makes the host's question a notice, so that one decision waits, and reads again. */
async function leaveOneDecision(page: Page): Promise<void> {
  await page.evaluate(() => {
    const question = window.krTestHost?.records.attentionItem('attention.pending_input') as unknown as
      | { rule: string }
      | undefined
    if (question === undefined) throw new Error('the host holds no question')
    question.rule = 'attention.application_notice'
    // The host's finished turn is set aside too: the one decision is all that waits.
    const finished = window.krTestHost?.records.attentionItem('attention.review_ready') as unknown as
      | { rule: string }
      | undefined
    if (finished === undefined) throw new Error('the host holds no finished turn')
    finished.rule = 'attention.application_notice'
  })
  await readNow(page)
}

for (const scheme of ['light', 'dark'] as const) {
  test(`the place has one filled action and no tonal one with one waiting decision, ${scheme}`, async ({ page }, info) => {
    await page.emulateMedia({ colorScheme: scheme })
    await page.setViewportSize({ width: 390, height: 844 })
    await page.goto('/harness.html?surface=ios&tab=attention')
    await page.locator('.nu-card').first().waitFor()
    await leaveOneDecision(page)
    await expect(page.locator('[data-testid="needs-you-list"] .nu-card')).toHaveCount(1)
    const seen = await shapes(page)
    expect(seen.filled, 'one filled action').toBe(1)
    expect(seen.firstFilled, 'it is the first card’s').toBe(true)
    expect(seen.tonal, 'no other card holds a tonal action').toBe(0)
    await page.screenshot({ path: screenshotPath(`needs-you-one-${scheme}-${info.project.name}`) })
  })

  test(`the place has one filled action with the scripted host's two decisions, ${scheme}`, async ({ page }, info) => {
    await page.emulateMedia({ colorScheme: scheme })
    await page.setViewportSize({ width: 390, height: 844 })
    await page.goto('/harness.html?surface=ios&tab=attention')
    await page.locator('.nu-card').first().waitFor()
    const seen = await shapes(page)
    expect(seen.cards, 'the scripted host holds two decisions and a finished turn').toBe(3)
    expect(seen.filled, 'one filled action').toBe(1)
    expect(seen.firstFilled, 'it is the first card’s').toBe(true)
    expect(seen.tonal, 'every other card’s action is tonal').toBe(seen.cards - 1)
    await page.screenshot({ path: screenshotPath(`needs-you-two-${scheme}-${info.project.name}`) })
  })

  test(`the place has one filled action with three waiting items, ${scheme}`, async ({ page }, info) => {
    await page.emulateMedia({ colorScheme: scheme })
    await page.setViewportSize({ width: 390, height: 844 })
    await page.goto('/harness.html?surface=ios&tab=attention')
    await page.evaluate((session) => {
      window.krTestHost?.records.raiseAgentWaiting(session, 'strong', 'Claude Code is waiting for you')
    }, SESSION_MAIN)
    await readNow(page)
    await expect(page.getByTestId('needs-you-agent-card')).toBeVisible()
    const seen = await shapes(page)
    expect(seen.filled, 'one filled action').toBe(1)
    expect(seen.firstFilled, 'it is the first card’s').toBe(true)
    expect(seen.tonal).toBe(seen.cards - 1)
    await page.screenshot({ path: screenshotPath(`needs-you-three-${scheme}-${info.project.name}`) })
  })

  test(`the compact form is a first card and lines with no filled shape, ${scheme}`, async ({ page }, info) => {
    await page.emulateMedia({ colorScheme: scheme })
    await page.setViewportSize({ width: 390, height: 844 })
    await page.goto('/harness.html?surface=ios&tab=attention')
    await page.locator('.nu-card').first().waitFor()
    await raiseRequests(page, 1)
    await expect(page.locator('.nu-line').first()).toBeVisible()
    const seen = await shapes(page)
    expect(seen.cards, 'the first decision is always a card, and the finished turn is the other').toBe(2)
    expect(seen.lines).toBeGreaterThanOrEqual(2)
    expect(seen.filled, 'one filled action, and no line carries one').toBe(1)
    expect(seen.firstFilled).toBe(true)
    await page.screenshot({ path: screenshotPath(`needs-you-compact-${scheme}-${info.project.name}`) })
  })
}

test('the place at 320 by 568 with the largest text keeps one filled action', async ({ page }, info) => {
  await withSystemTextScale(page, LARGEST)
  await page.setViewportSize({ width: 320, height: 568 })
  await page.goto('/harness.html?surface=ios&tab=attention')
  await page.evaluate((session) => {
    window.krTestHost?.records.raiseAgentWaiting(session, 'largest', 'Claude Code is waiting for you')
  }, SESSION_MAIN)
  await readNow(page)
  await expect(page.getByTestId('needs-you-agent-card')).toBeVisible()
  const seen = await shapes(page)
  expect(seen.filled).toBe(1)
  expect(seen.firstFilled).toBe(true)
  await page.screenshot({ path: screenshotPath(`needs-you-largest-${info.project.name}`) })
  // A card is taller than the screen at this size: the next pictures bring each kind of action into view.
  await page.locator('[data-testid="needs-you-list"] .btn-primary').scrollIntoViewIfNeeded()
  await page.screenshot({ path: screenshotPath(`needs-you-largest-filled-${info.project.name}`) })
  await page.locator('[data-testid="needs-you-list"] .btn.nu-tonal').first().scrollIntoViewIfNeeded()
  await page.screenshot({ path: screenshotPath(`needs-you-largest-tonal-${info.project.name}`) })
})

for (const size of [
  { name: '390 by 844', width: 390, height: 844, scale: 1 },
  { name: '320 by 568 with the largest text', width: 320, height: 568, scale: LARGEST }
]) {
  test(`the two notification rows keep their switches at one right edge, whole, at ${size.name}`, async ({ page }, info) => {
    await page.emulateMedia({ colorScheme: 'light' })
    if (size.scale !== 1) await withSystemTextScale(page, size.scale)
    await page.setViewportSize({ width: size.width, height: size.height })
    await page.goto('/harness.html?surface=ios&tab=attention')
    await page.waitForSelector('.m-shell')
    await page.getByRole('button', { name: 'Settings' }).click()
    const sheet = page.getByRole('dialog', { name: 'Settings' })
    await expect(sheet).toHaveAttribute('data-presentation', 'here', { timeout: PRESENTATION_DEADLINE })
    const rows = await page.evaluate(() =>
      ['settings-notifications', 'settings-previews'].map((id) => {
        const row = document.querySelector<HTMLElement>(`[data-testid="${id}"]`)
        const control = row?.querySelector<HTMLElement>('[role="switch"]')
        if (row === null || row === undefined || control === null || control === undefined) {
          throw new Error(`the row ${id} holds no switch`)
        }
        const box = row.getBoundingClientRect()
        const mark = control.getBoundingClientRect()
        const words = row.querySelector<HTMLElement>('.ms-row-text')
        const label = words?.getBoundingClientRect()
        // The longest word of the label, and the room the row leaves beside the switch for it.
        let longest = 0
        if (words !== null && words !== undefined) {
          const walk = document.createTreeWalker(words, NodeFilter.SHOW_TEXT)
          for (let node = walk.nextNode(); node !== null; node = walk.nextNode()) {
            for (const word of (node.textContent ?? '').matchAll(/[^\s‐-―-]+/gu)) {
              const range = document.createRange()
              range.setStart(node, word.index)
              range.setEnd(node, word.index + word[0].length)
              const whole = Array.from(range.getClientRects()).reduce((sum, piece) => sum + piece.width, 0)
              longest = Math.max(longest, whole)
            }
          }
        }
        const style = getComputedStyle(row)
        const inner = box.width - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight)
        const room = inner - (parseFloat(style.columnGap) || 0) - mark.width
        return {
          id,
          right: mark.right,
          inside: mark.left >= box.left && mark.right <= box.right && mark.top >= box.top && mark.bottom <= box.bottom,
          fits: longest <= room + 0.5,
          form:
            label === undefined
              ? 'missing'
              : label.right <= mark.left + 0.5 && mark.top < label.bottom
                ? 'beside'
                : label.bottom <= mark.top + 0.5
                  ? 'under'
                  : 'over the words'
        }
      })
    )
    expect(rows[0]?.right, 'the two switches share their right edge').toBeCloseTo(rows[1]?.right ?? Number.NaN, 0)
    for (const row of rows) {
      expect(row.inside, `the switch of ${row.id} lies whole inside its row`).toBe(true)
      // Beside its label where the label's longest word fits beside it, and under it where it does not.
      if (size.scale === 1) expect(row.fits, `the longest word of ${row.id} fits beside its switch`).toBe(true)
      const where = row.fits ? 'beside' : 'under'
      expect(row.form, `the switch of ${row.id} stands ${where} its label, as the longest word allows`).toBe(where)
    }
    expect(await brokenWords(page, '[data-testid="settings-notifications"], [data-testid="settings-previews"]'), 'words cut in two').toEqual([])
    // At the largest text a row is taller than the screen: the pictures bring each switch into view.
    await page.locator('[data-testid="settings-notifications"] [role="switch"]').scrollIntoViewIfNeeded()
    await page.screenshot({ path: screenshotPath(`settings-switch-rows-${size.width}-${info.project.name}`) })
    if (size.scale !== 1) {
      await page.locator('[data-testid="settings-previews"] [role="switch"]').scrollIntoViewIfNeeded()
      await page.screenshot({ path: screenshotPath(`settings-switch-previews-${size.width}-${info.project.name}`) })
    }
  })
}
