/**
 * What the phone's size specs share: the two screens, the two text sizes, and the ways to bring the
 * page to a state that a case reads.
 */

import type { Page } from '@playwright/test'

/** The largest accessibility size's body text, 53 points, against 17 at the default setting. */
export const LARGEST = 53 / 17

/** The narrowest phone and a common one. */
export const SCREENS = [
  { name: '390 by 844', width: 390, height: 844 },
  { name: '320 by 568', width: 320, height: 568 }
] as const

/** The system's text size, as the ratio that the page is given. */
export const TEXTS = [
  { name: 'the default text', scale: 1 },
  { name: 'the largest text', scale: LARGEST }
] as const

/** A finger's target on each platform. */
export const TARGET = { ios: 44, android: 48 } as const

/** The ratio the system gives the page, set before it loads, as a phone that already had it opens it. */
export async function withSystemTextScale(page: Page, ratio: number): Promise<void> {
  if (ratio === 1) return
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
export async function readNow(page: Page): Promise<void> {
  await page.evaluate(() => {
    document.dispatchEvent(new Event('visibilitychange'))
  })
}

/**
 * Makes the host hold `count` requests that wait, as the scripted host's notices raised as
 * approvals, each with the words `summary(index)`.
 */
export async function raiseRequests(page: Page, count: number, summary?: (index: number) => string): Promise<void> {
  const words = summary === undefined ? null : Array.from({ length: count }, (_, index) => summary(index + 1))
  await page.evaluate(
    ({ wanted, said }) => {
      for (let index = 0; index < wanted; index += 1) {
        const item = window.krTestHost?.records.attentionItem('attention.application_notice') as unknown as
          | { rule: string; summary: string | null; trusted: boolean }
          | undefined
        if (item === undefined) throw new Error('the host holds no notice')
        item.rule = 'attention.pending_approval'
        item.trusted = true
        item.summary = said?.[index] ?? `Request ${String(index + 1)}`
      }
    },
    { wanted: count, said: words }
  )
  await readNow(page)
}
