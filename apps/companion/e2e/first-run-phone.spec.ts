/**
 * A phone's first launch in both engines the page runs in, at the default text size and the
 * largest: with no host paired only pairing shows, the value to compare is whole, the two steps
 * after it follow, and every control is a finger tall. The scripted host stands in for native code.
 */

import { expect, test, type Page } from '@playwright/test'

import { screenshotPath } from './evidence'
import { overrunning } from './layout'

/** The largest accessibility size's body text, 53 points, against 17 at the default setting. */
const LARGEST = 53 / 17

/** What a finger needs to hit, in points on iOS and density-independent pixels on Android. */
const TARGET = { ios: 44, android: 48 } as const

const STUDIO = {
  reference: 'studio-reference',
  in_use: true,
  name: 'studio',
  mark: '3fa9-1c07-b2e4-77ab',
  owner: false,
  authority: 'answer questions',
  grant_expires_at_ms: null,
  in_contact: true
}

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

function shot(name: string): string {
  return screenshotPath(`kr-first-run-${name}-${test.info().project.name}`)
}

/** A picture of the screen once its own arrival has finished, not of its first frame. */
async function picture(page: Page, name: string): Promise<void> {
  await page.evaluate(() =>
    Promise.all(document.getAnimations().map((animation) => animation.finished)).then(() => undefined)
  )
  await page.screenshot({ path: shot(name) })
}

for (const surface of ['ios', 'android'] as const) {
  for (const [size, ratio] of [
    ['the default text size', 1],
    ['the largest text size', LARGEST]
  ] as const) {
    const label = `${surface}-${ratio === 1 ? 'default' : 'largest'}`

    test.describe(`the first launch on ${surface} at ${size}`, () => {
      test.beforeEach(async ({ page }) => {
        await withSystemTextScale(page, ratio)
        await page.setViewportSize({ width: 390, height: 844 })
        await page.goto(`/harness.html?surface=${surface}&first_run=1&scan=both`)
        await expect(page.getByRole('heading', { name: 'Pair your computer' })).toBeVisible()
      })

      test('shows only pairing, with no tab and two controls a finger tall', async ({ page }) => {
        await expect(page.locator('.m-shell')).toHaveCount(0)
        for (const name of ['Scan code', 'Enter code']) {
          const box = await page.getByRole('button', { name, exact: true }).boundingBox()
          expect(box?.height ?? 0, `${name} is a finger tall`).toBeGreaterThanOrEqual(TARGET[surface] - 1)
        }
        await picture(page, `pair-${label}`)
        expect(await overrunning(page, '.first-run-page')).toEqual([])
      })

      test('shows the value whole, then who is paired, then the question about notifications', async ({
        page
      }) => {
        await page.evaluate(() => {
          window.krTestHost?.setPairing({
            state: {
              state: 'awaiting_approval',
              value: 'f3c1 46fd',
              expires_at_ms: Date.now() + 5 * 60_000,
              rights: ['view'],
              authority: 'answer questions',
              grant_expires_at_ms: null
            }
          })
        })
        await expect(page.getByRole('heading', { name: 'Check the value' })).toBeVisible()
        await expect(page.getByTestId('verification-value')).toBeVisible()
        await picture(page, `value-${label}`)
        expect(await overrunning(page, '.first-run-page'), 'the value runs past no edge').toEqual([])

        await page.evaluate((host) => {
          window.krTestHost?.setPairing({
            state: {
              state: 'paired',
              host: { name: 'studio', owner: false, authority: 'answer questions', grant_expires_at_ms: null }
            },
            hosts: [host]
          })
        }, STUDIO)
        await expect(page.getByRole('heading', { name: 'Paired with studio' })).toBeVisible()
        await expect(page.locator('.m-shell')).toHaveCount(0)
        await picture(page, `paired-${label}`)
        await page.getByRole('button', { name: 'Continue', exact: true }).click()

        await expect(page.getByRole('heading', { name: 'Tell me when an agent needs me' })).toBeVisible()
        for (const name of ['Turn on notifications', 'Not now']) {
          const box = await page.getByRole('button', { name, exact: true }).boundingBox()
          expect(box?.height ?? 0, `${name} is a finger tall`).toBeGreaterThanOrEqual(TARGET[surface] - 1)
        }
        await picture(page, `notify-${label}`)
        expect(await overrunning(page, '.first-run-page')).toEqual([])

        await page.getByRole('button', { name: 'Not now', exact: true }).click()
        await expect(page.locator('.m-shell')).toBeVisible()
      })
    })
  }
}

test('in the dark, the first launch keeps its words and its controls', async ({ page }) => {
  await page.emulateMedia({ colorScheme: 'dark' })
  await page.setViewportSize({ width: 390, height: 844 })
  await page.goto('/harness.html?surface=ios&first_run=1&scan=both')
  await expect(page.getByRole('heading', { name: 'Pair your computer' })).toBeVisible()
  await expect(page.getByRole('button', { name: 'Scan code', exact: true })).toBeVisible()
  await picture(page, 'pair-dark')
})
