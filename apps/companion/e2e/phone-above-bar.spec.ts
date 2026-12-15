/**
 * What a person must reach lives above the tab bar. A sheet that a place opens covers the bar and
 * its last control is whole above the inset under the page; the last row of every place can be
 * brought whole above the bar; and the bar is a row of targets with the inset less a sink under it.
 *
 * Each case runs at both phone sizes, at the default text and at the largest, with the inset under
 * the page set to 34 px (a phone with a home indicator) and to none (the engines of these specs).
 * A case sets the inset on the root as its first act, through the one variable the page reads
 * (`--safe-bottom`), and it draws the place's scroller as a layer of its own, as the phone's engine
 * does: `isolation: isolate` makes a layer and no containing block, so a sheet is still placed
 * against the screen.
 */

import { platform } from 'node:os'
import type { CDPSession, Locator } from '@playwright/test'

import { expect, test, type Page } from './page-errors'

import { androidWindow } from './keyboard'
import { screenshotPath } from './evidence'
import { SCREENS, TARGET, TEXTS, withSystemTextScale } from './phone-sizes'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** The longest a sheet takes to come to rest, with room for a slow machine. */
const SHEET_DEADLINE = 10_000

/** The platform's inset under the page: a phone with a home indicator, and the engines of these specs. */
const INSETS = [34, 0] as const

/** The bar's two numbers (`--tab-pad` is inside the row; the sink is how far the row sits into the inset). */
const ROW_AT_DEFAULT_TEXT = 49
const SINK = 12
/** The label's line at the default text, which is all that a larger text adds to the row. */
const LABEL_LINE_AT_DEFAULT_TEXT = 16.5

const COMBOS = SCREENS.flatMap((screen) =>
  TEXTS.flatMap((text) => INSETS.map((inset) => ({ screen, text, inset })))
)

type Combo = (typeof COMBOS)[number]
type Surface = keyof typeof TARGET

const SURFACES: readonly Surface[] = ['ios', 'android']

const labelOf = (surface: Surface, combo: Combo): string =>
  `${surface}, ${combo.screen.name}, ${combo.text.name}, inset ${String(combo.inset)} px`

const pictureOf = (kind: string, surface: Surface, combo: Combo): string =>
  `phone-above-bar-${kind}-${surface}-${String(combo.screen.width)}-${combo.text.scale === 1 ? 'default' : 'largest'}-inset-${String(combo.inset)}-${test.info().project.name}`

/** Sets the inset under the page on the root before the page loads, as the case's first act. */
async function withInset(page: Page, inset: number): Promise<void> {
  await page.addInitScript((value) => {
    const apply = (): boolean => {
      const root = document.documentElement as HTMLElement | null
      if (root === null) return false
      root.style.setProperty('--safe-bottom', `${String(value)}px`)
      return true
    }
    if (!apply()) {
      new MutationObserver((_, observer) => {
        if (apply()) observer.disconnect()
      }).observe(document, { childList: true })
    }
  }, inset)
}

/** Opens the phone at `query` with the combination's inset, size and text. */
async function begin(page: Page, surface: Surface, combo: Combo, query: string): Promise<void> {
  await withInset(page, combo.inset)
  await withSystemTextScale(page, combo.text.scale)
  await page.setViewportSize({ width: combo.screen.width, height: combo.screen.height })
  await page.goto(`/harness.html?surface=${surface}&${query}`)
  await page.waitForSelector('.m-shell')
  await page.addStyleTag({ content: '.m-main { isolation: isolate; }' })
  const held = await page.evaluate(() =>
    getComputedStyle(document.documentElement).getPropertyValue('--safe-bottom').trim()
  )
  expect(held, 'the case holds its inset').toBe(`${String(combo.inset)}px`)
}

/** Opens the session on its terminal with the person in control, where the session's actions stand. */
async function openInControl(page: Page): Promise<void> {
  await page.waitForFunction(() => window.krTestHost !== undefined)
  await page.getByRole('tab', { name: 'Terminal' }).click()
  await page.getByRole('switch', { name: 'Take control' }).click()
  await expect(page.getByRole('switch', { name: 'Take control', checked: true })).toBeVisible()
}

/** Opens the session on its conversation, where the composer stands. */
async function openConversation(page: Page): Promise<void> {
  await page.waitForFunction(() => window.krTestHost !== undefined)
  await page.getByRole('tab', { name: 'Chat' }).click()
}

/** The sheet that is open. */
const OPEN = '[data-testid="sheet"][data-open="true"]'

/** The controls a person presses in a sheet. */
const CONTROLS = 'button, [role="radio"], [role="switch"], [role="checkbox"], a[href]'

/** Waits until the open sheet has come to rest: its spring has ended and nothing of its travel is left. */
async function atRest(page: Page): Promise<void> {
  const sheet = page.locator(OPEN)
  await expect(sheet).toBeVisible({ timeout: SHEET_DEADLINE })
  await expect(sheet).toHaveAttribute('data-presentation', 'here', { timeout: SHEET_DEADLINE })
}

interface Scene {
  readonly name: string
  /** The page the scene starts on. */
  readonly query: string
  /** Opens the sheet from the place. */
  readonly open: (page: Page) => Promise<void>
  /** What a tap on the last control does, where the scene knows it; otherwise the tap is only shown to reach it. */
  readonly acts?: (page: Page, control: Locator) => Promise<void>
}

const SCENES: readonly Scene[] = [
  {
    name: 'settings',
    query: 'tab=sessions',
    open: async (page) => {
      await page.getByRole('button', { name: 'Settings' }).click()
    }
  },
  {
    name: 'new-session',
    query: 'tab=sessions',
    open: async (page) => {
      await page.getByTestId('new-session-control').click()
    },
    acts: async (page, control) => {
      await control.click()
      await expect(page.locator('.m-session')).toBeVisible()
      await expect(page.getByTestId('sheet')).toHaveCount(0)
    }
  },
  {
    name: 'needs-you-answer',
    query: 'tab=attention',
    open: async (page) => {
      await page.locator('[data-attention^="attention.pending_approval"]').first().click()
    }
  },
  {
    name: 'session-actions',
    query: `session=${SESSION}`,
    open: async (page) => {
      await openInControl(page)
      await page.getByRole('button', { name: 'Session actions' }).click()
    },
    acts: async (page, control) => {
      await control.click()
      await expect(page.getByRole('dialog', { name: 'Close this session?' })).toBeVisible()
    }
  },
  {
    name: 'close-question',
    query: `session=${SESSION}`,
    open: async (page) => {
      await openInControl(page)
      await page.getByRole('button', { name: 'Session actions' }).click()
      await atRest(page)
      await page
        .getByRole('dialog', { name: 'Session actions' })
        .getByRole('button', { name: 'Close session', exact: true })
        .click()
      await expect(page.getByRole('dialog', { name: 'Close this session?' })).toBeVisible()
    }
  },
  {
    name: 'attach',
    query: `session=${SESSION}`,
    open: async (page) => {
      await openConversation(page)
      await page.getByRole('button', { name: 'Attach a photo or file' }).click()
    }
  },
  {
    name: 'send-options',
    query: `session=${SESSION}`,
    open: async (page) => {
      await openConversation(page)
      // The small control stands beside Send while the field holds a draft; with the field empty Stop takes
      // its place and the small control is gone.
      await page.getByLabel('Message this session').fill('then run the linter')
      await page.getByRole('button', { name: 'More ways to send' }).click()
    }
  }
]

for (const surface of ['ios'] as const) {
  for (const scene of SCENES) {
    for (const combo of COMBOS) {
      test(`the ${scene.name} sheet covers the bar and ends above the inset, ${labelOf(surface, combo)}`, async ({
        page
      }) => {
        await begin(page, surface, combo, scene.query)
        const session = scene.query.startsWith('session=')
        await expect(page.locator('.m-tabbar')).toHaveCount(session ? 0 : 1)
        if (session) {
          const back = page.locator('.m-sessionbar .m-back')
          await expect(back).toBeInViewport({ ratio: 1 })
          await back.click({ trial: true })
        }
        await scene.open(page)
        await atRest(page)

        // The sheet's box is the screen: its foot is at the screen's bottom edge, and its scrim covers the
        // whole screen, the top bar and the tab bar included.
        const frame = await page.evaluate(() => {
          const sheet = document.querySelector('[data-testid="sheet"][data-open="true"]') as HTMLElement
          const scrim = sheet.parentElement?.querySelector('[data-testid="sheet-scrim"]') as HTMLElement
          const top = (document.querySelector('.m-topbar') as HTMLElement).getBoundingClientRect()
          const bar = document.querySelector('.m-tabbar')?.getBoundingClientRect()
          const back = document.querySelector('.m-sessionbar .m-back')?.getBoundingClientRect()
          const covered = (box: DOMRect, x: number): boolean => {
            const hit = document.elementFromPoint(x, box.top + box.height / 2)
            return hit !== null && (hit === scrim || sheet.contains(hit))
          }
          const box = sheet.getBoundingClientRect()
          const cover = scrim.getBoundingClientRect()
          return {
            sheetBottom: box.bottom,
            sheetLeft: box.left,
            sheetRight: box.right,
            screen: { width: window.innerWidth, height: window.innerHeight },
            scrim: { left: cover.left, top: cover.top, right: cover.right, bottom: cover.bottom },
            scrimShown: Number.parseFloat(getComputedStyle(scrim).opacity),
            topBar: [3, window.innerWidth / 2, window.innerWidth - 3].map((x) => covered(top, x)),
            back: back && covered(back, back.left + back.width / 2),
            tabBar: bar && [3, window.innerWidth / 2, window.innerWidth - 3].map((x) => covered(bar, x)),
            foot: [3, window.innerWidth / 2, window.innerWidth - 3].map((x) => {
              const hit = document.elementFromPoint(x, window.innerHeight - 2)
              return hit === scrim || sheet.contains(hit)
            })
          }
        })
        expect(frame.sheetBottom, "the sheet's foot is at the screen's bottom edge").toBeCloseTo(frame.screen.height, 0)
        expect(frame.sheetLeft, 'the sheet starts on the screen').toBeGreaterThanOrEqual(-0.5)
        expect(frame.sheetRight, 'the sheet ends on the screen').toBeLessThanOrEqual(frame.screen.width + 0.5)
        expect(frame.scrim.left, 'the scrim starts at the screen’s left edge').toBeLessThanOrEqual(0.5)
        expect(frame.scrim.top, 'the scrim starts at the screen’s top edge').toBeLessThanOrEqual(0.5)
        expect(frame.scrim.right, 'the scrim ends at the screen’s right edge').toBeGreaterThanOrEqual(frame.screen.width - 0.5)
        expect(frame.scrim.bottom, 'the scrim ends at the screen’s bottom edge').toBeGreaterThanOrEqual(frame.screen.height - 0.5)
        expect(frame.scrimShown, 'the scrim is drawn').toBeGreaterThan(0)
        expect(frame.topBar, 'the scrim or the sheet is over the top bar').toEqual([true, true, true])
        expect(frame.foot, 'the sheet or scrim covers the bottom edge').toEqual([true, true, true])
        if (session) {
          expect(frame.tabBar).toBeUndefined()
          expect(frame.back, 'the sheet or scrim covers Back').toBe(true)
        } else {
          expect(frame.tabBar, 'the scrim or the sheet is over the tab bar').toEqual([true, true, true])
        }

        // The last control is whole inside the screen and clear of the inset, nothing lies over it, and a
        // tap at its centre reaches it.
        const last = page.locator(OPEN).locator(CONTROLS).filter({ visible: true }).last()
        await last.scrollIntoViewIfNeeded()
        const read = (): Promise<string> =>
          last.evaluate((node, inset) => {
            const box = node.getBoundingClientRect()
            const width = window.innerWidth
            const height = window.innerHeight
            const where = `left ${String(box.left)}, right ${String(box.right)}, top ${String(box.top)}, bottom ${String(box.bottom)} of ${String(width)} by ${String(height)}`
            if (box.left < -0.5 || box.right > width + 0.5 || box.top < -0.5 || box.bottom > height + 0.5) {
              return `outside the screen (${where})`
            }
            if (box.bottom > height - inset + 0.5) return `inside the inset under the page (${where}, inset ${String(inset)})`
            const hit = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2)
            if (hit === null || !node.contains(hit)) {
              return `covered by ${hit === null ? 'nothing' : `${hit.tagName.toLowerCase()}.${hit.className.toString()}`} (${where})`
            }
            return 'whole'
          }, combo.inset)
        await expect
          .poll(read, { message: `the last control of the ${scene.name} sheet is whole above the inset`, timeout: 5_000 })
          .toBe('whole')

        await page.screenshot({ path: screenshotPath(pictureOf(scene.name, surface, combo)) })

        if (scene.acts === undefined) await last.click({ trial: true })
        else await scene.acts(page, last)
      })
    }
  }
}

/** The places that the tab bar stands under. */
const PLACES = ['attention', 'sessions', 'hosts', 'account'] as const

for (const surface of ['ios'] as const) {
  for (const place of PLACES) {
    for (const combo of COMBOS) {
      test(`the last row of the ${place} place comes whole above the bar, ${labelOf(surface, combo)}`, async ({
        page
      }) => {
        await begin(page, surface, combo, `tab=${place}`)
        await expect(page.locator('.m-main')).toBeVisible()
        await page.evaluate(() => {
          const main = document.querySelector('.m-main') as HTMLElement
          main.scrollTop = main.scrollHeight
        })
        // Two frames: the scroll has been drawn, and nothing of the place is still moving.
        await page.evaluate(
          () =>
            new Promise<void>((resolve) => {
              requestAnimationFrame(() => {
                requestAnimationFrame(() => {
                  resolve()
                })
              })
            })
        )
        const seen = await page.evaluate(() => {
          const main = document.querySelector('.m-main') as HTMLElement
          const bar = (document.querySelector('.m-tabbar') as HTMLElement).getBoundingClientRect()
          const place = main.getBoundingClientRect()
          // The last thing the place draws: the last child that is drawn, at each level down.
          const drawn = (element: Element): boolean => {
            const style = getComputedStyle(element)
            if (style.display === 'none' || style.visibility === 'hidden' || style.position === 'fixed') return false
            const box = element.getBoundingClientRect()
            return box.width >= 2 && box.height >= 2
          }
          let node: Element = main
          for (;;) {
            const next = Array.from(node.children)
              .filter((child) => drawn(child))
              .at(-1)
            if (next === undefined) break
            node = next
          }
          const row = node.getBoundingClientRect()
          return {
            found: node !== main,
            row: { top: row.top, bottom: row.bottom },
            place: { top: place.top, bottom: place.bottom },
            barTop: bar.top,
            atEnd: main.scrollTop + main.clientHeight >= main.scrollHeight - 1
          }
        })
        expect(seen.place.bottom, 'the place ends at the bar').toBeLessThanOrEqual(seen.barTop + 0.5)
        expect(seen.atEnd, 'the place is scrolled to its end').toBe(true)
        expect(seen.found, 'the place draws something').toBe(true)
        expect(seen.row.bottom, 'the last row ends above the bar').toBeLessThanOrEqual(seen.barTop + 0.5)
        expect(seen.row.bottom, 'the last row is in the place').toBeGreaterThan(seen.place.top)
        await page.screenshot({ path: screenshotPath(pictureOf(`place-${place}`, surface, combo)) })
      })
    }
  }
}

for (const surface of SURFACES) {
  for (const combo of COMBOS) {
    test(`the bar is a low row of targets with the inset less its sink under it, ${labelOf(surface, combo)}`, async ({
      page
    }) => {
      await begin(page, surface, combo, 'tab=sessions')
      await expect(page.locator('.m-tabbar')).toBeVisible()
      const bar = await page.evaluate(() => {
        const element = document.querySelector('.m-tabbar') as HTMLElement
        const box = element.getBoundingClientRect()
        const style = getComputedStyle(element)
        return {
          top: box.top,
          bottom: box.bottom,
          height: box.height,
          line: Number.parseFloat(style.borderTopWidth),
          under: Number.parseFloat(style.paddingBottom),
          room: Number.parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--tabbar-room')),
          screen: window.innerHeight,
          tabs: Array.from(element.querySelectorAll<HTMLElement>('.m-tab')).map((tab) => {
            const edges = tab.getBoundingClientRect()
            const label = (tab.querySelector('.m-tab-label') as HTMLElement).getBoundingClientRect()
            return { top: edges.top, bottom: edges.bottom, height: edges.height, label: label.height }
          })
        }
      })
      expect(bar.tabs, 'the bar holds its three tabs').toHaveLength(3)
      expect(bar.bottom, 'the bar rests on the screen’s foot').toBeCloseTo(bar.screen, 0)

      // Under the row: the inset less the sink, never below nothing.
      const under = Math.max(combo.inset - SINK, 0)
      expect(bar.under, 'the bar pads under its row by the inset less its sink').toBeCloseTo(under, 1)
      const row = Math.max(...bar.tabs.map((tab) => tab.height))
      const label = Math.max(...bar.tabs.map((tab) => tab.label))
      for (const tab of bar.tabs) {
        expect(bar.bottom - tab.bottom, 'the row has only that under it').toBeCloseTo(under, 0)
        expect(tab.top - bar.top, 'the line above the row stays and nothing pads above it').toBeCloseTo(bar.line, 0)
        expect(tab.height, 'each tab is a finger high').toBeGreaterThanOrEqual(TARGET[surface] - 0.5)
      }
      expect(bar.line, 'the line above the row stays').toBe(1)

      // The row is at most 49 px at the default text, and a larger text adds the label's line only.
      if (combo.text.scale === 1) {
        expect(row, 'the row is at most 49 px at the default text').toBeLessThanOrEqual(ROW_AT_DEFAULT_TEXT)
        expect(bar.height, 'the bar takes its line, its row and the room under it').toBeLessThanOrEqual(
          bar.line + ROW_AT_DEFAULT_TEXT + under + 0.5
        )
      } else {
        expect(row - label, 'a larger text adds the label’s line only').toBeLessThanOrEqual(
          ROW_AT_DEFAULT_TEXT - LABEL_LINE_AT_DEFAULT_TEXT + 0.5
        )
      }

      // The room the bar takes is one variable, which the page reads. It is the bar's height rounded to the
      // nearest whole pixel, so it differs from the height by less than a pixel, in either direction.
      expect(
        Math.abs(bar.room - bar.height),
        `the published room (${String(bar.room)} px) and the bar’s height (${String(bar.height)} px) differ by less than a pixel`
      ).toBeLessThan(1)
      await page.screenshot({ path: screenshotPath(pictureOf('bar', surface, combo)) })
    })
  }
}

/** Swipe inside a 320 by 300 window. The finger stops before release to avoid a fling. */
async function scrollSession(page: Page, touch: CDPSession | null, distance: number): Promise<void> {
  const x = 44
  const y = distance > 0 ? 270 : 82
  if (touch) {
    await touch.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x, y }] })
    for (let step = 1; step <= 5; step++) {
      await touch.send('Input.dispatchTouchEvent', {
        type: 'touchMove', touchPoints: [{ x, y: y - distance * step / 5 }]
      })
    }
    await page.waitForTimeout(140)
    await touch.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] })
  } else {
    await page.mouse.move(x, y)
    await page.mouse.wheel(0, distance)
  }
  await page.waitForTimeout(70)
}

/** Read the unassisted hit point. A locator click can scroll even a clipped sheet. */
async function reachSessionAction(page: Page, touch: CDPSession | null, action: Locator) {
  for (let attempt = 0; attempt < 30; attempt++) {
    const point = await action.evaluate((button) => {
      const box = button.getBoundingClientRect()
      const grip = button.closest('.sheet')?.querySelector('.sheet-grip')
      if (!grip) throw new Error('missing grip')
      const top = grip.getBoundingClientRect().bottom
      const x = box.left + box.width / 2
      const y = box.top + box.height / 2
      const clear = box.top >= top - 0.5 && box.bottom <= innerHeight + 0.5 &&
        box.left >= 0 && box.right <= innerWidth && button.contains(document.elementFromPoint(x, y))
      return { x, y, clear, by: y - (top + innerHeight) / 2 }
    })
    if (point.clear) return point
    const distance = Math.sign(point.by) * Math.min(174, Math.abs(point.by) + 10)
    await scrollSession(page, touch, distance)
  }
  throw new Error(`Cannot scroll to ${action.toString()} in a short session sheet`)
}

test.describe('short session sheets', () => {
  test.use({ hasTouch: true })

  for (const scene of SCENES.filter(({ name }) => name === 'new-session' || name === 'close-question')) {
    test(`Android keyboard resize keeps ${scene.name} controls accessible at the largest text size`, async ({ page, browserName }) => {
      await begin(page, 'android', { screen: SCREENS[1], text: TEXTS[1], inset: 0 }, scene.query)
      await scene.open(page)
      await atRest(page)
      await androidWindow(page, 300, true)
      const sheet = page.locator(OPEN)
      const touch = browserName === 'chromium' ? await page.context().newCDPSession(page) : null
      const action = scene.name === 'new-session' ? 'Start' : 'Close session'
      const control = sheet.getByRole('button', { name: action, exact: true })
      try {
        const before = await sheet.evaluate((node) => node.scrollTop)
        await scrollSession(page, touch, before > 60 ? -160 : 160)
        await expect.poll(() => sheet.evaluate((node) => node.scrollTop), {
          message: 'A gesture scrolls the short session sheet'
        }).not.toBe(before)
        await reachSessionAction(page, touch, control)
        if (scene.name === 'close-question') {
          await reachSessionAction(page, touch, sheet.getByRole('button', { name: 'Cancel', exact: true }))
        }
      } finally {
        await touch?.detach()
      }
      if (scene.name === 'new-session') {
        await expect(page.locator('.m-tabbar')).toHaveCSS('clip-path', 'inset(50%)')
      } else {
        await expect(page.locator('.m-tabbar')).toHaveCount(0)
        await expect(page.locator('.m-sessionbar .m-back')).toBeInViewport({ ratio: 1 })
      }
      await control.click({ trial: true })
      await expect(control).toBeInViewport({ ratio: 0.99 })
      await androidWindow(page, 568, false)
      if (scene.name === 'new-session') {
        await expect(page.locator('.m-tabbar')).toHaveCSS('clip-path', 'none')
      } else {
        await expect(page.locator('.m-tabbar')).toHaveCount(0)
        await expect(page.locator('.m-sessionbar .m-back')).toBeInViewport({ ratio: 1 })
      }
      await control.click({ trial: true })
    })
  }
})

/** A whole line must fit between the fixed header and footer, with no other layer over it. */
async function visibleLines(words: Locator) {
  return words.evaluate((node) => {
    const body = node.closest('.dialog-body')
    if (!body) throw new Error('missing sheet body')
    const clip = body.getBoundingClientRect()
    const range = document.createRange()
    range.selectNodeContents(node)
    const lines = Array.from(range.getClientRects()).filter((box) => box.width > 0)
    const visible = lines.map((box) =>
      box.top >= clip.top - 0.5 && box.bottom <= clip.bottom + 0.5 &&
      box.left >= clip.left && box.right <= clip.right &&
      node.contains(document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2))
    )
    return { visible, font: parseFloat(getComputedStyle(node).fontSize), height: clip.height }
  })
}

async function aboveInset(control: Locator, inset: number) {
  await expect(control).toBeInViewport({ ratio: 1 })
  expect(await control.evaluate((node, bottom) => {
    const box = node.getBoundingClientRect()
    return box.bottom <= innerHeight - bottom + 0.5 &&
      node.contains(document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2))
  }, inset), 'the control takes a press above the inset').toBe(true)
}

// The whole sheet scrolls in a short window. Only the warning scrolls at full height.
// Check each button separately, before Tab can scroll it into view.
async function readCloseConfirmation(scroller: Locator, inset: number, target: number): Promise<void> {
  const page = scroller.page()
  const measure = () => scroller.evaluate((node, { inset, target }) => {
    const sheet = node.closest('[role="dialog"]')
    const grip = sheet?.querySelector('.sheet-grip')
    const words = sheet?.querySelector('[data-testid="close-session-words"]')
    const close = sheet?.querySelector('[data-testid="close-session-confirm"]')
    const cancel = sheet?.querySelector('[data-close-cancel]')
    if (!grip || !words || !close || !cancel) throw new Error('Missing close confirmation')
    const clip = node.getBoundingClientRect()
    const top = grip.getBoundingClientRect().bottom
    const bottom = (window.visualViewport?.height ?? innerHeight) - inset
    const whole = (element: Element, box: DOMRect) =>
      box.top >= top - 0.5 && box.bottom <= bottom + 0.5 && box.left >= 0 && box.right <= innerWidth &&
      element.contains(document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2))
    const reachable = (button: Element) => {
      const box = button.getBoundingClientRect()
      return Math.min(box.width, box.height) >= target && whole(button, box)
    }
    const range = document.createRange()
    range.selectNodeContents(words)
    const lines = Array.from(range.getClientRects()).filter((box) => box.width > 0)
    return {
      offset: node.scrollTop,
      remaining: node.scrollHeight - node.clientHeight - node.scrollTop,
      lines: lines.map((box) =>
        whole(words, box) && box.top >= clip.top - 0.5 && box.bottom <= clip.bottom + 0.5 &&
        box.left >= clip.left && box.right <= clip.right
      ),
      close: reachable(close),
      cancel: reachable(cancel)
    }
  }, { inset, target })

  const box = await scroller.boundingBox()
  if (!box) throw new Error('Missing scroll area')
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2)
  await expect.poll(() => scroller.evaluate((node) => node.scrollTop)).toBeLessThanOrEqual(1)
  let view = await measure()
  expect(view.remaining).toBeGreaterThan(0)
  expect(view.lines.length).toBeGreaterThan(1)
  const seen = [...view.lines]
  let close = view.close
  let cancel = view.cancel
  for (let step = 0; step < 40 && view.remaining > 1; step++) {
    await page.mouse.wheel(0, 64)
    // WebKit can keep scrolling after the wheel event. Wait for movement and then rest.
    let last = view.offset
    await expect.poll(async () => {
      const offset = await scroller.evaluate((node) => node.scrollTop)
      const stopped = offset > view.offset && offset === last
      last = offset
      return stopped
    }, { intervals: [50], message: 'the sheet scrolls and comes to rest' }).toBe(true)
    view = await measure()
    expect(view.lines).toHaveLength(seen.length)
    view.lines.forEach((visible, index) => {
      if (visible) seen[index] = true
    })
    close ||= view.close
    cancel ||= view.cancel
  }
  expect(view.remaining, 'the sheet scrolled to its end').toBeLessThanOrEqual(1)
  expect(seen, 'every line of the computer name and warning was readable').toEqual(seen.map(() => true))
  expect(close, 'Close session was reachable above the inset').toBe(true)
  expect(cancel, 'Cancel was reachable above the inset').toBe(true)
}

test.describe('resizing an open close confirmation', () => {
  test.use({ hasTouch: true })
  const combo: Combo = { screen: SCREENS[1], text: TEXTS[1], inset: 34 }
  const computer = 'studio-with-a-long-name-that-has-to-wrap'
  for (const [surface, change] of [['android', 'keyboard'], ['android', 'rotation'], ['ios', 'rotation']] as const) {
    test(`Cancel keeps the draft after ${change} resize on ${surface} at the largest text size`, async ({ page, browserName }) => {
      const option = browserName === 'webkit' && platform() === 'darwin'
      const next = option ? 'Alt+Tab' : 'Tab'
      const previous = option ? 'Alt+Shift+Tab' : 'Shift+Tab'
      await begin(page, surface, combo, 'tab=attention')
      await page.evaluate((name) => {
        const host = window.krTestHost!
        host.reachAsPhone({ host: name, rights: ['session.view', 'agent.prompt', 'terminal.input', 'session.close'] })
        host.setHostInUse({ kind: 'paired', reference: 'studio-reference', name })
      }, computer)
      await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: /^Sessions/ }).click()
      await page.locator(`.pl-row[data-session="${SESSION}"]`).press('Enter')
      const title = page.getByRole('heading', { level: 1 })
      const caption = page.getByTestId('mobile-conversation').locator(':scope > .m-caption').first()
      await expect(title).toHaveText('kalareach')
      await expect(caption).toHaveText('Claude Code · kalareach')
      const draft = page.getByLabel('Message this session')
      await draft.focus()
      await page.keyboard.type('Keep this draft')
      await expect(draft).toHaveValue('Keep this draft')

      const actions = page.getByRole('button', { name: 'Session actions' })
      await actions.press('Enter')
      await atRest(page)
      await page.keyboard.press(next)
      await expect(page.getByTestId('close-session-action')).toBeFocused()
      await page.keyboard.press('Enter')
      const sheet = page.getByRole('dialog', { name: 'Close this session?' })
      const cancel = sheet.getByRole('button', { name: 'Cancel', exact: true })
      const close = sheet.getByRole('button', { name: 'Close session', exact: true })
      const words = sheet.getByTestId('close-session-words')
      const warning = `Its terminal on ${computer} ends. Claude Code stops, and its work ends.`
      await expect(words).toHaveText(warning)
      await expect(cancel).toBeFocused()
      await expect(sheet).toHaveAttribute('data-presentation', 'here')
      await page.evaluate(async () => { await document.fonts.ready })
      const opening = await visibleLines(words)
      expect(opening.font).toBeGreaterThanOrEqual(43)
      expect(opening.visible.slice(0, 3)).toEqual([true, true, true])
      await aboveInset(close, combo.inset)
      await aboveInset(cancel, combo.inset)

      if (change === 'keyboard') {
        await androidWindow(page, 300, true)
        await expect(page.locator('.m-session')).toHaveAttribute('data-keyboard', '')
      } else {
        await page.setViewportSize({ width: 568, height: 320 })
        await expect.poll(() => page.evaluate(() => [innerWidth, innerHeight])).toEqual([568, 320])
      }
      await expect(page.locator('.m-tabbar')).toHaveCount(0)
      await expect(cancel).toBeFocused()
      await expect(words).toHaveText(warning)
      expect((await visibleLines(words)).font).toBeGreaterThanOrEqual(43)
      await page.keyboard.press('End')
      await expect.poll(() => sheet.evaluate((node) => node.scrollHeight - node.clientHeight - node.scrollTop))
        .toBeLessThanOrEqual(1)
      await aboveInset(cancel, combo.inset)
      await page.keyboard.press('Home')
      await readCloseConfirmation(sheet, combo.inset, TARGET[surface])
      await expect(cancel).toBeFocused()
      await page.screenshot({ path: screenshotPath(pictureOf(`close-${change}-short`, surface, combo)) })
      await page.keyboard.press(previous)
      await expect(close).toBeFocused()
      await page.keyboard.press(next)
      await expect(cancel).toBeFocused()

      if (change === 'keyboard') {
        await androidWindow(page, 568, false)
        await expect(page.locator('.m-session')).not.toHaveAttribute('data-keyboard')
      } else {
        await page.setViewportSize({ width: 320, height: 568 })
        await expect.poll(() => page.evaluate(() => [innerWidth, innerHeight])).toEqual([320, 568])
      }
      await expect(page.locator('.m-tabbar')).toHaveCount(0)
      await expect(words).toHaveText(warning)
      expect((await visibleLines(words)).font).toBeGreaterThanOrEqual(43)
      await expect(cancel).toBeFocused()
      await aboveInset(close, combo.inset)
      await aboveInset(cancel, combo.inset)
      await page.screenshot({ path: screenshotPath(pictureOf(`close-${change}-restored`, surface, combo)) })
      await readCloseConfirmation(sheet.locator('.dialog-body'), combo.inset, TARGET[surface])
      await expect(cancel).toBeFocused()
      await page.keyboard.press('Enter')
      await expect(page.getByTestId('sheet')).toHaveCount(0)
      await expect(actions).toBeFocused()
      await expect(actions).toBeInViewport({ ratio: 1 })
      await expect(actions).toHaveCSS('outline-style', 'solid')
      await expect(title).toHaveText('kalareach')
      await expect(caption).toHaveText('Claude Code · kalareach')
      await expect(draft).toHaveValue('Keep this draft')
      expect(await page.evaluate(() => window.krTestHost!.submissions)).toBe(0)
      const closes = await page.evaluate(() => window.krTestHost!.standings.carried.filter((c) => c.command === 'sessionClose'))
      expect(closes).toEqual([])
    })
  }
})

test.describe('reading session sheets', () => {
  test.use({ hasTouch: true })
  const combo: Combo = { screen: SCREENS[1], text: TEXTS[1], inset: 34 }

  for (const surface of SURFACES) {
    for (const scene of SCENES.filter(({ name }) => name === 'new-session' || name === 'close-question')) {
      test(`the pending ${scene.name} label fits at the largest text size on ${surface}`, async ({ page }) => {
        const close = scene.name === 'close-question'
        await begin(page, surface, combo, scene.query)
        await page.evaluate((closing) => {
          if (closing) window.krTestHost?.withCloseAnswer('held')
          else window.krTestHost?.withCreateAnswer('held')
        }, close)
        await scene.open(page)
        await atRest(page)
        const sheet = page.locator(OPEN)
        await sheet.getByRole('button', { name: close ? 'Close session' : 'Start', exact: true }).tap()
        const pending = sheet.getByRole('button', { name: close ? 'Closing…' : 'Starting…', exact: true })
        await expect(pending).toBeDisabled()
        await aboveInset(pending, combo.inset)
        const label = await pending.evaluate(async (node) => {
          await document.fonts.ready
          const range = document.createRange()
          range.selectNodeContents(node)
          const box = node.getBoundingClientRect()
          return {
            font: parseFloat(getComputedStyle(node).fontSize),
            lines: range.getClientRects().length,
            fits: node.scrollWidth <= node.clientWidth && node.scrollHeight <= node.clientHeight,
            target: Math.min(box.width, box.height)
          }
        })
        expect(label.font).toBeCloseTo((close ? 12 : 17) * combo.text.scale, 1)
        expect(label.lines).toBe(1)
        expect(label.fits).toBe(true)
        expect(label.target).toBeGreaterThanOrEqual(TARGET[surface])
      })

      test(`read the ${scene.name} sheet at the largest text size on ${surface}`, async ({ page, browserName }) => {
        await begin(page, surface, combo, scene.query)
        await scene.open(page)
        await atRest(page)
        const sheet = page.locator(OPEN)
        const close = scene.name === 'close-question'
        // The sheet wraps at the first and last stops. Between them WebKit on macOS needs Option for buttons.
        const option = browserName === 'webkit' && platform() === 'darwin'
        const nextButton = option ? 'Alt+Tab' : 'Tab'
        const previousButton = option ? 'Alt+Shift+Tab' : 'Shift+Tab'
        const words = page.getByTestId(close ? 'close-session-words' : 'new-session-computer')
        const action = sheet.getByRole('button', { name: close ? 'Close session' : 'Start', exact: true })
        const safe = sheet.getByRole('button', { name: close ? 'Cancel' : 'Close new session', exact: true })
        await expect(safe).toBeFocused()
        await aboveInset(safe, combo.inset)
        await aboveInset(action, combo.inset)
        const first = await visibleLines(words)
        expect(first.font, 'the body keeps the requested text size').toBeGreaterThanOrEqual(43)
        await page.screenshot({ path: screenshotPath(pictureOf(scene.name + '-opening', surface, combo)) })
        if (close) {
          await expect(words).toHaveText(/Its terminal on .+ ends\. .+ stops[,.]/)
          expect(first.visible.slice(0, 3), 'the opening shows three whole warning lines').toEqual([true, true, true])
          const read = [...first.visible]
          const touch = browserName === 'chromium' ? await page.context().newCDPSession(page) : null
          try {
            for (let step = 0; step < 24 && !read.every(Boolean); step++) {
              await scrollSession(page, touch, 90)
              const next = await visibleLines(words)
              expect(next.visible).toHaveLength(read.length)
              next.visible.forEach((seen, index) => {
                if (seen) read[index] = true
              })
            }
          } finally {
            await touch?.detach()
          }
          expect(read, 'scrolling reveals every warning line').toEqual(first.visible.map(() => true))
          await expect(safe).toBeFocused()
        } else {
          expect(first.height, 'the new session choices have four lines of room').toBeGreaterThanOrEqual(first.font * 6)
          expect(first.visible.every(Boolean)).toBe(true)
          await page.keyboard.press('Shift+Tab')
          await expect(action).toBeFocused()
          await page.keyboard.press(previousButton)
          const toggle = sheet.getByRole('switch', { name: 'Window on the computer' })
          await expect(toggle).toBeFocused()
          await aboveInset(toggle, combo.inset)
        }
        await page.screenshot({ path: screenshotPath(pictureOf(scene.name + '-end', surface, combo)) })
        await page.keyboard.press(close ? previousButton : nextButton)
        await expect(action).toBeFocused()
        await aboveInset(action, combo.inset)
        await page.keyboard.press(close ? nextButton : 'Tab')
        await expect(safe).toBeFocused()
        await aboveInset(safe, combo.inset)
        await page.keyboard.press('Enter')
        await expect(sheet).toHaveCount(0)
        await expect(page.getByTestId(close ? 'session-actions' : 'new-session-control')).toBeFocused()
        expect(await page.evaluate(() => window.krTestHost?.standings.carried.filter((call) => call.command === 'sessionClose'))).toEqual([])
        expect(await page.evaluate(() => window.krTestHost?.sessionCreates)).toEqual([])
      })
    }
  }
})

test.describe('New session focus', () => {
  test.use({ hasTouch: true })

  for (const surface of SURFACES) {
    test(`keeps the focused choice in view when the sheet changes height on ${surface}`, async ({ page, browserName }) => {
      const combo: Combo = { screen: SCREENS[1], text: TEXTS[1], inset: 34 }
      const option = browserName === 'webkit' && platform() === 'darwin'
      await begin(page, surface, combo, 'tab=sessions')
      const opener = page.getByTestId('new-session-control')
      await expect(page.locator('.pl-row[data-session]').first()).toBeVisible()
      await opener.click()
      await atRest(page)
      const sheet = page.locator(OPEN)
      await expect(sheet.getByRole('button', { name: 'Close new session' })).toBeFocused()
      await page.evaluate(async () => { await document.fonts.ready })
      const folder = sheet.getByRole('radio', { name: 'kalareach-web' })
      const toggle = sheet.getByRole('switch', { name: 'Window on the computer' })
      const choice = surface === 'ios' ? folder : toggle
      if (surface === 'ios') {
        await page.keyboard.press(option ? 'Alt+Tab' : 'Tab')
        await page.keyboard.press('ArrowDown')
        await expect(folder).toBeChecked()
        await page.setViewportSize({ width: 568, height: 320 })
      } else {
        await page.evaluate(() => {
          document.documentElement.style.setProperty('--safe-left', '44px')
          document.documentElement.style.setProperty('--safe-right', '4px')
        })
        await androidWindow(page, 300, true)
        await page.keyboard.press('Shift+Tab')
        await page.keyboard.press(option ? 'Alt+Shift+Tab' : 'Shift+Tab')
      }

      // Read both layouts before another key or a locator action can scroll the choice into view.
      const visible = () => choice.evaluate((node, { inset, target }) => {
        const row = node.closest('label') ?? node
        const box = row.getBoundingClientRect()
        const clip = row.closest('.dialog-body')!.getBoundingClientRect()
        const top = Math.max(clip.top, row.closest('.sheet')!.querySelector('.sheet-grip')!.getBoundingClientRect().bottom)
        const bottom = Math.min(clip.bottom, innerHeight - inset)
        const style = getComputedStyle(row)
        const ring = Math.max(0, parseFloat(style.outlineWidth) + parseFloat(style.outlineOffset))
        const x = box.left + box.width / 2
        const y = box.top + Math.min(box.height, bottom - top) / 2
        // The switch's press target extends beyond its track.
        const edge = target / 2 - 0.5
        const points = [[x, y], [x, y - edge], [x, y + edge], [x - edge, y], [x + edge, y]]
        return node === document.activeElement && style.outlineStyle === 'solid' &&
          y - edge >= top && y + edge <= bottom &&
          points.every(([px, py]) => node.contains(document.elementFromPoint(px, py))) &&
          box.top - ring >= top - 0.5 && (box.height > bottom - top || box.bottom + ring <= bottom + 0.5)
      }, { inset: combo.inset, target: TARGET[surface] })
      await expect(sheet.locator('.dialog-body')).toHaveCSS('overflow-y', 'visible')
      await expect.poll(visible, { message: 'the focused choice clears the grip in the short sheet' }).toBe(true)
      if (surface === 'ios') await page.setViewportSize({ width: 320, height: 568 })
      else {
        // With the keyboard up, the whole sheet still scrolls after each turn.
        for (const [width, height] of [[568, 320], [320, 300]] as const) {
          await page.setViewportSize({ width, height })
          await expect.poll(visible, {
            message: `the switch target stays clear after turning to ${width} by ${height}`
          }).toBe(true)
        }
        await androidWindow(page, 568, false)
      }
      await expect(sheet.locator('.dialog-body')).toHaveCSS('overflow-y', 'auto')
      await expect.poll(visible, { message: 'the focused choice starts inside the restored body' }).toBe(true)
      if (surface === 'ios') await expect(folder).toBeChecked()
      await page.keyboard.press('Escape')
      await expect(opener).toBeFocused()
      expect(await page.evaluate(() => window.krTestHost!.sessionCreates)).toEqual([])
    })
  }
})

test.describe('Start over a long session list', () => {
  test.use({ hasTouch: true, viewport: { width: 375, height: 568 }, serviceWorkers: 'block' })

  test('paints Start through the tab bar on iOS', async ({ page, browserName }) => {
    await page.goto('/harness.html?surface=ios&tab=attention&sessions=38')
    await page.waitForSelector('.m-shell')
    await page.evaluate(() => {
      const host = window.krTestHost!
      const rights = host.connectionHistory().at(-1)?.rights
      if (!rights || '__TAURI_INTERNALS__' in window) throw new Error('Expected the scripted host')
      host.reachAsPhone({ host: 'Studio', rights })
      host.withDefaultShell('managed', 'default')
    })
    await page.getByRole('button', { name: 'Sessions', exact: true }).tap()
    const opener = page.getByRole('button', { name: 'New session', exact: true })
    const bar = page.locator('.m-tabbar')
    const sheet = page.getByRole('dialog', { name: 'New session' })
    const start = sheet.getByRole('button', { name: 'Start', exact: true })
    const open = async () => {
      await opener.tap()
      await atRest(page)
      await expect(sheet.getByRole('button', { name: 'Close new session' })).toBeFocused()
      await expect(sheet.getByRole('radio', { name: 'project-38', exact: true })).toBeChecked()
      await expect(bar).toHaveAttribute('inert', '')
      await expect(start).toBeEnabled()
      await expect(main).toHaveCSS('overflow-y', 'hidden')
      expect(await main.evaluate(n => n.scrollTop)).toBe(8)
    }
    const main = page.locator('.m-main')
    await expect.poll(() => main.evaluate(n => n.scrollHeight > n.clientHeight)).toBe(true)
    await expect(main).toHaveCSS('overflow-y', 'auto')
    await main.evaluate(n => { n.scrollTop = 8 })
    await open()
    await page.keyboard.press('Escape')
    await expect(page.getByTestId('sheet')).toHaveCount(0)
    await expect(opener).toBeFocused()
    await expect(main).toHaveCSS('overflow-y', 'auto')
    expect(await main.evaluate(n => n.scrollTop)).toBe(8)
    await expect(bar).not.toHaveAttribute('inert', '')
    await open()

    // WKWebView can deliver a tap to a button that its scroller clips out of the picture.
    const box = await start.evaluate(async (node) => {
      await document.fonts.ready
      const r = node.getBoundingClientRect()
      const bar = document.querySelector('.m-tabbar')!.getBoundingClientRect()
      return { x: r.x, y: r.y, w: r.width, h: r.height, bar: bar.top, colour: getComputedStyle(node).backgroundColor }
    })
    expect(Math.min(box.w, box.h)).toBeGreaterThanOrEqual(TARGET.ios)
    expect(box.y + box.h).toBeLessThanOrEqual(568)
    expect(box.y + box.h / 2).toBeGreaterThan(box.bar)
    const png = await page.screenshot({
      path: screenshotPath('long-list-start-' + browserName),
      clip: { x: Math.ceil(box.x), y: Math.ceil(box.y), width: Math.floor(box.w) - 1, height: Math.floor(box.h) - 1 },
      scale: 'css'
    }) as unknown as Uint8Array
    const missing = await page.evaluate(async ({ bytes, colour }) => {
      const image = new Image()
      image.src = URL.createObjectURL(new Blob([new Uint8Array(bytes)], { type: 'image/png' }))
      try {
        await image.decode()
        const canvas = document.createElement('canvas')
        canvas.width = image.width
        canvas.height = image.height
        const ctx = canvas.getContext('2d')
        if (!ctx) throw new Error('No canvas for the screenshot')
        ctx.fillStyle = colour
        ctx.fillRect(0, 0, 1, 1)
        const expected = ctx.getImageData(0, 0, 1, 1).data
        ctx.drawImage(image, 0, 0)
        const pixels = ctx.getImageData(0, 0, image.width, image.height).data
        // Leave the border and the rounded corners out. Every row has solid paint beside the label.
        const absent: number[] = []
        for (let y = 3; y < image.height - 3; y++) {
          let matching = 0
          for (let x = 0; x < image.width; x++) {
            const offset = (y * image.width + x) * 4
            if (expected.every((v, i) => Math.abs(v - pixels[offset + i]) <= 3)) matching++
          }
          if (matching < image.width / 4) absent.push(y)
        }
        return absent
      } finally {
        URL.revokeObjectURL(image.src)
      }
    }, { bytes: Array.from(png), colour: box.colour })
    expect(missing, 'Start has visible paint on every interior row').toEqual([])
    await aboveInset(start, 0)
    await page.touchscreen.tap(box.x + box.w / 2, box.y + box.h / 2)
    await expect(page.getByRole('tab', { name: 'Chat', selected: true })).toBeVisible()
    await expect(page.getByRole('heading', { level: 1 })).toHaveAccessibleName('Session 42')
    expect(await page.evaluate(() => {
      const host = window.krTestHost!
      return [host.sessionCreates.length, host.standings.opens.length, host.launches.length, host.terminalViews.length]
    })).toEqual([1, 1, 0, 0])
  })
})
