/**
 * Where the first run's listed controls lie against the window and the element that scrolls them, on
 * the narrowest phone, after the screen has scrolled to each one. It prints the rectangles for each
 * engine, platform and text size and asserts nothing: it is the measure behind the check that each
 * control lies whole in the window.
 */

import { test } from './page-errors'
import type { AccountView, ListedComputer, MachinesView } from '../src/model/account'

/** The largest accessibility size's body text, 53 points, against 17 at the default setting. */
const LARGEST = 53 / 17

const SIGNED_IN: AccountView = {
  state: 'signed_in',
  email: 'sam@example.com',
  name: null,
  usage_readable: false,
  machines_readable: true,
  generation: 'grant-1',
  mark: 'an-account-mark',
  outcome: null
}

function listedComputer(number: number, platform: string): ListedComputer {
  return {
    reference: `listed-reference-${String(number)}`,
    platform,
    mark: `90c${String(number)}-77aa-02ee-5d13`,
    here: false,
    listed_at_ms: Date.UTC(2026, 11, 3, 12)
  }
}

const MACHINES: MachinesView = {
  state: 'listed',
  generation: 'grant-1',
  rows: [listedComputer(1, 'macOS'), listedComputer(2, 'Windows')]
}

for (const surface of ['ios', 'android'] as const) {
  for (const [size, ratio] of [
    ['default', 1],
    ['largest', LARGEST]
  ] as const) {
    test(`measures the listed controls on ${surface} at the ${size} text size`, async ({ page }, info) => {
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
      await page.setViewportSize({ width: 320, height: 568 })
      await page.goto(`/harness.html?surface=${surface}&first_run=1&scan=both`)
      await page.getByRole('heading', { name: 'Pair your computer' }).waitFor()
      await page.evaluate((arranged) => {
        window.krTestHost?.account.setMachines(arranged.machines)
        window.krTestHost?.account.set(arranged.account)
      }, { account: SIGNED_IN, machines: MACHINES })
      await page.getByRole('button', { name: "See your account's computers", exact: true }).click()
      await page.getByRole('heading', { name: 'Listed in your account' }).waitFor()
      const control = page.getByRole('button', { name: 'Details of macOS', exact: true })
      await control.scrollIntoViewIfNeeded()
      const measured = await page.evaluate(() => {
        const rect = (element: Element | null): Record<string, number> | null => {
          if (element === null) return null
          const box = element.getBoundingClientRect()
          return { left: box.left, top: box.top, right: box.right, bottom: box.bottom, width: box.width, height: box.height }
        }
        const toggle = document.querySelector('[data-testid="listed-details-toggle"]')
        const scroller = document.scrollingElement
        const ancestors: Record<string, unknown>[] = []
        for (let each = toggle?.parentElement ?? null; each !== null; each = each.parentElement) {
          const style = getComputedStyle(each)
          ancestors.push({
            tag: each.tagName.toLowerCase(),
            className: each.className,
            overflowX: style.overflowX,
            overflowY: style.overflowY,
            position: style.position,
            rect: rect(each)
          })
        }
        return {
          window: {
            innerWidth: window.innerWidth,
            innerHeight: window.innerHeight,
            clientWidth: document.documentElement.clientWidth,
            clientHeight: document.documentElement.clientHeight,
            devicePixelRatio: window.devicePixelRatio,
            visualViewport:
              window.visualViewport === null
                ? null
                : {
                    width: window.visualViewport.width,
                    height: window.visualViewport.height,
                    offsetLeft: window.visualViewport.offsetLeft,
                    offsetTop: window.visualViewport.offsetTop,
                    scale: window.visualViewport.scale
                  }
          },
          scroller: {
            tag: scroller?.tagName.toLowerCase() ?? null,
            scrollTop: scroller?.scrollTop ?? null,
            scrollHeight: scroller?.scrollHeight ?? null,
            clientHeight: scroller?.clientHeight ?? null,
            scrollWidth: scroller?.scrollWidth ?? null,
            clientWidth: scroller?.clientWidth ?? null
          },
          control: rect(toggle),
          card: rect(document.querySelector('[data-testid="listed-card"]')),
          page: rect(document.querySelector('.first-run-page')),
          actions: rect(document.querySelector('.first-run-actions')),
          ancestors
        }
      })
      const line = JSON.stringify(measured)
      console.log(`listed-fit ${info.project.name} ${surface} ${size} ${line}`)
      info.annotations.push({ type: 'listed-fit', description: line })
    })
  }
}
