import { screenshotPath } from './evidence'
import { expect, test } from './page-errors'
import { LARGEST, readNow, withSystemTextScale } from './phone-sizes'

for (const large of [false, true]) {
  const size = large ? 'largest' : 'default'
  test('Working expires independently of the question at ' + size + ' text', async ({ page, browserName }) => {
    await page.setViewportSize(large ? { width: 320, height: 568 } : { width: 390, height: 844 })
    await page.emulateMedia({ colorScheme: large ? 'dark' : 'light', reducedMotion: 'reduce' })
    await withSystemTextScale(page, large ? LARGEST : 1)
    await page.clock.install()
    await page.goto('/harness.html?surface=' + (large ? 'ios' : 'android') + '&tab=attention')
    const question = page.locator('[data-attention^="attention.pending_input"]').first()
    const review = question.getByRole('button', { name: /^Review/ })
    await expect(question).toContainText('Session 2')
    const original = await review.elementHandle()
    const job = await page.evaluate(() => {
      if (!window.krTestHost || '__TAURI_INTERNALS__' in window) throw new Error('Expected the scripted host')
      return window.krTestHost.addWorkingSession()
    })
    await readNow(page)
    const working = page.getByTestId('needs-you-working')
    const row = working.getByRole('button', { name: /Session 4.*Working/ })
    const shot = async (part: string) => {
      await page.screenshot({ path: screenshotPath('working-' + browserName + '-' + size + '-' + part) })
    }
    const measure = () => row.evaluate((button) => {
      const bounds = button.getBoundingClientRect()
      const main = button.closest('.m-main')!
      const visible = main.getBoundingClientRect()
      const width = Math.max(0, Math.min(visible.right, bounds.right) - Math.max(visible.left, bounds.left))
      const height = Math.max(0, Math.min(visible.bottom, bounds.bottom) - Math.max(visible.top, bounds.top))
      const overflow = [document.documentElement, main, button].some((node) => node.scrollWidth > node.clientWidth + 1)
      const clipped: string[] = []
      const split: string[] = []
      const fields = Array.from(button.querySelectorAll('span'))
      for (const field of fields) {
        const box = field.getBoundingClientRect()
        const inside = (part: DOMRect) =>
          part.left >= bounds.left - 0.5 && part.right <= bounds.right + 0.5 &&
          part.top >= bounds.top - 0.5 && part.bottom <= bounds.bottom + 0.5
        if (!inside(box)) clipped.push(field.className)
        const line = document.createRange()
        line.selectNodeContents(field)
        if (Array.from(line.getClientRects()).some((part) => !inside(part))) clipped.push(field.className + ' text')
        const walk = document.createTreeWalker(field, NodeFilter.SHOW_TEXT)
        for (let node = walk.nextNode(); node; node = walk.nextNode()) {
          for (const word of (node.textContent ?? '').matchAll(/\S+/gu)) {
            line.setStart(node, word.index)
            line.setEnd(node, word.index + word[0].length)
            const rects = Array.from(line.getClientRects()).filter((r) => r.width > 0)
            if (new Set(rects.map((r) => Math.round(r.top))).size > 1) split.push(word[0])
          }
        }
      }
      return {
        overflow, clipped, split, fields: fields.map((field) => field.textContent),
        ratio: width * height / (bounds.width * bounds.height),
        centres: fields.map((field) => {
          const box = field.getBoundingClientRect()
          return Math.round(box.top + box.height / 2)
        }),
        height: bounds.height, room: main.clientHeight, width: bounds.width
      }
    })
    await expect(row).toHaveAttribute('data-session', job)
    await row.scrollIntoViewIfNeeded()
    const before = await measure()
    await shot('before')
    await review.focus()
    await expect(review).toBeFocused()
    const held = await page.evaluateHandle(() => window.krTestHost!.hold('sessionNumbers'))
    await page.clock.fastForward(5100)
    await expect.poll(() => held.evaluate((gate) => gate.count)).toBe(1)
    await page.clock.fastForward(16_000)
    await expect(working).toHaveCount(0)
    await expect(question).toContainText('Session 2')
    await expect(review).toBeEnabled()
    await expect(review).toBeFocused()
    await expect(review).toHaveAccessibleName(/A question is waiting for an answer/)
    expect(await review.evaluate((node, prior) => node === prior, original)).toBe(true)
    await review.scrollIntoViewIfNeeded()
    await shot('expired')
    expect(await held.evaluate((gate) => gate.count)).toBe(1)
    await held.evaluate((gate) => gate.release())
    await page.clock.runFor(100)
    await expect(working).toHaveCount(0)
    await expect(review).toBeFocused()
    await page.clock.fastForward(5000)
    await expect(row).toHaveAttribute('data-session', job)
    await expect(question).toContainText('Session 2')
    expect(await review.evaluate((node, prior) => node === prior, original)).toBe(true)
    await expect(review).toBeFocused()
    await row.scrollIntoViewIfNeeded()
    const fresh = await measure()
    await shot('fresh')
    expect(await page.evaluate(() => window.krTestHost!.standings.opens)).toEqual([])
    console.log('Working row measurements ' + JSON.stringify({ browserName, size, before, fresh }))
    await expect(row).toBeInViewport({ ratio: 0.95 })
    for (const seen of [before, fresh]) {
      expect(seen.fields).toEqual(['Session 4', 'Claude Code', 'Working'])
      expect(seen.ratio).toBeGreaterThanOrEqual(0.95)
      expect(seen.clipped).toEqual([])
      expect(seen.split).toEqual([])
      expect(seen.overflow).toBe(false)
      expect(seen.height).toBeLessThanOrEqual(seen.room)
      if (!large) expect(Math.max(...seen.centres) - Math.min(...seen.centres)).toBeLessThanOrEqual(1)
    }
    await expect(row.locator('.nu-pill')).toBeInViewport({ ratio: 0.99 })
  })
}
