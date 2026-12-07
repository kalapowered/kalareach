/**
 * The phone's card for an agent that waits for the person, measured in a page: it stays inside the
 * screen at 390 by 844 and at 320 by 568, in light and dark, at the default and the largest text
 * size, and its one button keeps the touch size of the platform.
 */

import { expect, test, type Page } from '@playwright/test'

import { screenshotPath } from './evidence'
import { overrunning } from './layout'

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** The smallest touch target on iOS, in points. */
const IOS_TARGET = 44

/** The largest accessibility size's body text, 53 points, against 17 at the default setting. */
const LARGEST = 53 / 17

const SIZES = [
  { width: 390, height: 844 },
  { width: 320, height: 568 }
] as const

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

for (const size of SIZES) {
  for (const scheme of ['light', 'dark'] as const) {
    for (const [label, ratio] of [
      ['default', 1],
      ['largest', LARGEST]
    ] as const) {
      test(`an agent that waits is one card inside the screen at ${size.width} by ${size.height}, ${scheme}, ${label} text`, async ({
        page
      }) => {
        await page.emulateMedia({ colorScheme: scheme })
        await withSystemTextScale(page, ratio)
        await page.setViewportSize(size)
        await page.goto('/harness.html?surface=ios&tab=attention')
        await page.evaluate((sessionId) => {
          window.krTestHost?.records.raiseAgentWaiting(
            sessionId,
            'picture',
            'Claude Code is waiting for you'
          )
        }, SESSION_MAIN)
        await page.evaluate(() => {
          document.dispatchEvent(new Event('visibilitychange'))
        })

        const card = page.getByTestId('needs-you-agent-card')
        await expect(card).toBeVisible()
        await expect(card.locator('.nu-title')).toHaveText('Claude Code is waiting for you')
        // Under the chip 'Needs you' every card needs the person: the card says nothing of it.
        await expect(card.locator('.nu-pill')).toHaveCount(0)

        // One control, and it is the way to the terminal.
        const buttons = card.getByRole('button')
        await expect(buttons).toHaveCount(1)
        await expect(buttons.first()).toHaveText('Open terminal')
        await expect(card.locator('input, textarea, select')).toHaveCount(0)

        // The card and everything in it stays inside the screen, whatever the text size.
        expect(await overrunning(page, '[data-testid="needs-you-agent-card"]')).toEqual([])
        const box = await card.boundingBox()
        expect(box).not.toBeNull()
        expect(box?.x ?? -1).toBeGreaterThanOrEqual(0)
        expect((box?.x ?? 0) + (box?.width ?? 0)).toBeLessThanOrEqual(size.width)

        // The button keeps its touch size.
        const button = await buttons.first().boundingBox()
        expect(button?.height ?? 0).toBeGreaterThanOrEqual(IOS_TARGET - 0.5)
        expect(button?.width ?? 0).toBeGreaterThanOrEqual(IOS_TARGET - 0.5)
        expect((button?.x ?? 0) + (button?.width ?? 0)).toBeLessThanOrEqual(size.width)

        // The picture shows the card where the person finds it, and the card alone.
        await card.scrollIntoViewIfNeeded()
        const name = `kr-agent-waiting-${size.width}x${size.height}-${scheme}-${label}-${test.info().project.name}`
        await page.screenshot({ path: screenshotPath(name) })
        await card.screenshot({ path: screenshotPath(`${name}-card`) })
      })
    }
  }
}
