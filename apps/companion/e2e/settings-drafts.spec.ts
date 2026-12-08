/**
 * Keeping drafts in step, in a real browser engine.
 *
 * The switch sits in settings sync's card once settings sync is on, with the words that say what it
 * does and, while it is on, which drafts stay on this computer and why. What a component test cannot
 * hold is layout and the keyboard: that the words and the switch stay inside the card at every text
 * size and in a face as wide as the Linux runner's, and that the switch is reached and pressed
 * from the keyboard alone.
 *
 * Every screenshot goes under the test artefact directory, named for the engine and the case.
 */

import { expect, test, type Page } from '@playwright/test'

import { screenshotPath } from './evidence'
import { brokenWords, overrunning } from './layout'

/** The largest accessibility size's body text, 53 points, against 17 at the default setting. */
const LARGEST = 53 / 17

/** A host name with no short place to break a line, as a company's own might be. */
const LONG_HOST = 'studio.synchronisation.example-company.com'

/**
 * Everything the drafts row can say at once: three reasons, one of them a long host and one of them
 * said with each of the two details a host that cannot be read has, and a problem.
 */
const KEPT = {
  enabled: true,
  problem: 'The sync service could not be reached, so no draft was sent or brought down.',
  arrivals: 0,
  kept_here: [
    { host: LONG_HOST, why: 'private', detail: null, drafts: 12 },
    {
      host: 'laptop',
      why: 'unreadable',
      detail: 'the host is of an earlier build that answers only a device that manages it; update the host',
      drafts: 2
    },
    {
      host: 'desk',
      why: 'unreadable',
      detail: 'the host is changing its privacy mode',
      drafts: 3
    },
    { host: null, why: 'unknown_host', detail: null, drafts: 1 }
  ]
} as const

function shot(name: string): string {
  return screenshotPath(`kr-companion-drafts-${name}-${test.info().project.name}`)
}

/** Sets the phone's text size as the web view would, before the page loads. */
async function withTextScale(page: Page, ratio: number): Promise<void> {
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

/** Sets the page's face to one as wide as the Linux runner draws with, from the page's first frame. */
async function withWideFace(page: Page): Promise<void> {
  await page.addInitScript(() => {
    const css = ':root { --font-ui: Verdana, "DejaVu Sans", sans-serif !important; }'
    const apply = (): boolean => {
      const root = document.documentElement as HTMLElement | null
      if (root === null) return false
      const style = document.createElement('style')
      style.textContent = css
      root.append(style)
      return true
    }
    if (!apply()) {
      new MutationObserver((_, observer) => {
        if (apply()) observer.disconnect()
      }).observe(document, { childList: true })
    }
  })
}

/** Opens the account, with settings sync on, and returns the card. */
async function openTheCard(page: Page) {
  await page.goto('/harness.html')
  await page.waitForSelector('.app-shell')
  await page.getByRole('button', { name: /^Account/ }).click()
  await page.evaluate(() => {
    window.krTestHost?.settings.change({ sync: { state: 'on', kept_at: 'reach.kala.to' } })
  })
  return page.getByTestId('settings-sync')
}

// KR-REQ-20.13: a draft is a draft, kept in step only when the person asks for it, and kept here
// when its host says privacy mode is on. The switch and its words stay whole at the default size
// and at the largest.
for (const [surface, size] of [
  ['desktop', 1],
  ['desktop', 2]
] as const) {
  test(`keeps the drafts switch and what it says whole, ${surface}, text ${size.toFixed(1)}x`, async ({
    page
  }) => {
    if (size !== 1) {
      await page.addInitScript((factor) => {
        document.addEventListener('DOMContentLoaded', () => {
          document.documentElement.style.fontSize = `${16 * factor}px`
        })
      }, size)
    }
    const card = await openTheCard(page)
    const row = card.getByTestId('drafts-sync')
    await expect(row).toBeVisible()
    await page.evaluate((kept) => {
      window.krTestHost?.settings.change({ sync: { drafts: kept } })
    }, KEPT)
    await expect(card.getByTestId('drafts-kept-here')).toHaveCount(4)
    await expect(card.getByTestId('drafts-problem')).toBeVisible()

    expect(await overrunning(page, '[data-testid="drafts-sync"]')).toEqual([])
    // The switch is inside the card, and no smaller than a finger needs.
    const inside = await card
      .getByRole('switch', { name: 'Keep drafts in step' })
      .evaluate((each) => {
        const box = each.getBoundingClientRect()
        const edge = each.closest('[data-card]')?.getBoundingClientRect()
        return edge !== undefined && box.left >= edge.left && box.right <= edge.right
      })
    expect(inside, 'the switch lies inside the card').toBe(true)

    const view = page.viewportSize()
    const height = await card.evaluate((each) => each.getBoundingClientRect().height)
    if (view !== null) {
      await page.setViewportSize({ width: view.width, height: Math.ceil(height) + view.height })
    }
    await card.screenshot({ path: shot(`${surface}-${size.toFixed(1)}x`) })

    // What a device reads once the host says privacy mode is off: nothing is kept here, and the
    // row has only its switch and its words.
    await page.evaluate(() => {
      window.krTestHost?.settings.change({
        sync: { drafts: { enabled: true, kept_here: [], problem: null, arrivals: 0 } }
      })
    })
    await expect(row).toBeVisible()
    await expect(card.getByRole('switch', { name: 'Keep drafts in step' })).toHaveAttribute(
      'aria-checked',
      'true'
    )
    await expect(card.getByTestId('drafts-kept-here')).toHaveCount(0)
    await expect(card.getByTestId('drafts-problem')).toHaveCount(0)
    expect(await overrunning(page, '[data-testid="drafts-sync"]')).toEqual([])
    await card.screenshot({ path: shot(`${surface}-${size.toFixed(1)}x-nothing-kept`) })
  })
}

test('is reached and pressed from the keyboard alone, and says what it did', async ({
  page,
  browserName
}) => {
  const card = await openTheCard(page)
  const keep = card.getByRole('switch', { name: 'Keep drafts in step' })
  await expect(keep).toHaveAttribute('aria-checked', 'false')
  // WebKit on macOS passes over buttons unless the system's keyboard setting asks for them, so
  // there the switch is focused directly and the key that presses it is what the case holds to.
  if (browserName === 'chromium') {
    await card.getByTestId('settings-sync-now').focus()
    await page.keyboard.press('Tab')
  } else {
    await keep.focus()
  }
  await expect(keep).toBeFocused()
  await page.keyboard.press('Space')
  await expect(keep).toHaveAttribute('aria-checked', 'true')
  expect(await page.evaluate(() => window.krTestHost?.settings.draftsSetTo)).toEqual([true])
})

// KR-REQ-13.19: on the phone a switch keeps the shape it is drawn in everywhere, a switch, and is
// pressed from a target of the platform's size around it.
const PHONE_WINDOWS = [
  [1280, 720],
  [390, 844],
  [320, 720]
] as const

const PHONE_SIZES = [
  ['default', 1],
  ['largest', LARGEST]
] as const

/**
 * Opens the phone's Settings sync page, from the settings and Advanced, at a size and a window, with
 * settings sync on (the drafts switch is offered only then) or off (the colour mode switch is).
 */
async function openPhoneCard(page: Page, width: number, height: number, ratio: number, sync: 'on' | 'off' = 'on') {
  await withTextScale(page, ratio)
  await withWideFace(page)
  await page.setViewportSize({ width, height })
  await page.goto('/harness.html?surface=ios')
  await page.waitForSelector('.m-shell')
  if (sync === 'on') {
    await page.evaluate(() => {
      window.krTestHost?.settings.change({ sync: { state: 'on', kept_at: 'reach.kala.to' } })
    })
  }
  await page.getByRole('button', { name: 'Settings' }).click()
  await page.getByTestId('settings-advanced').click()
  await page.getByTestId('settings-advanced-settings-sync').click()
  const card = page.getByTestId('settings-sync-page')
  const row = card.getByTestId(sync === 'on' ? 'drafts-sync' : 'settings-sync-colour')
  await expect(row).toBeVisible()
  await row.scrollIntoViewIfNeeded()
  return card
}

for (const [width, height] of PHONE_WINDOWS) {
  for (const [size, ratio] of PHONE_SIZES) {
    test(`draws the phone's switch as a switch, pressed across the platform's target, at the ${size} text size, ${width} px wide`, async ({
      page
    }) => {
      const card = await openPhoneCard(page, width, height, ratio)
      const keep = card.getByRole('switch', { name: 'Drafts' })
      // Drawn as the desktop draws it, wider than it is tall, and not as a square the size of the
      // finger's target: the target is the press area around it.
      const drawn = await keep.evaluate((each) => {
        const box = each.getBoundingClientRect()
        return { width: box.width, height: box.height }
      })
      expect(drawn.width, 'the switch is wider than it is tall').toBeGreaterThan(drawn.height * 1.4)
      // A press anywhere across a target of the platform's size around the switch lands on it.
      const target = await page.evaluate(() =>
        parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--target'))
      )
      const missed = await keep.evaluate((control, size) => {
        control.scrollIntoView({ block: 'center', inline: 'center' })
        const box = control.getBoundingClientRect()
        const x = box.left + box.width / 2
        const y = box.top + box.height / 2
        const edge = size / 2 - 0.5
        const missed: string[] = []
        for (const [px, py, side] of [
          [x, y - edge, 'top'],
          [x, y + edge, 'bottom'],
          [x - edge, y, 'left'],
          [x + edge, y, 'right']
        ] as const) {
          const hit = document.elementFromPoint(px, py)
          if (!hit || !control.contains(hit)) missed.push(side)
        }
        return missed
      }, target)
      expect(missed, `the sides of the ${String(target)} px target that miss the switch`).toEqual([])
    })
  }
}

// KR-REQ-13.19, KR-REQ-20.13: the page the drafts switch sits on keeps its words whole at the largest
// text size on the narrowest screen: no word that would fit a line is cut in two, and nothing runs
// past the page.
for (const [width, height] of PHONE_WINDOWS) {
  for (const [size, ratio] of PHONE_SIZES) {
    test(`keeps the settings sync page whole at the ${size} text size, ${width} px wide`, async ({
      page
    }) => {
      const card = await openPhoneCard(page, width, height, ratio)
      expect.soft(await brokenWords(page, '[data-testid="settings-sync-page"]'), 'words cut in two').toEqual([])
      expect.soft(await overrunning(page, '[data-testid="settings-sync-page"]')).toEqual([])
      const held = Math.ceil((await card.boundingBox())?.height ?? 0)
      await page.setViewportSize({ width, height: height + held })
      await card.screenshot({ path: shot(`phone-${size}-${String(width)}`) })
    })
  }
}

// KR-REQ-13.19, KR-REQ-20.13: the colour mode row, drawn while settings sync is off, keeps its words
// whole beside its switch or above it, and nothing runs past the page.
for (const [width, height] of PHONE_WINDOWS) {
  for (const [size, ratio] of PHONE_SIZES) {
    test(`keeps the colour mode row whole at the ${size} text size, ${width} px wide`, async ({ page }) => {
      const card = await openPhoneCard(page, width, height, ratio, 'off')
      expect.soft(await brokenWords(page, '[data-testid="settings-sync-colour"]'), 'words cut in two').toEqual([])
      expect.soft(await overrunning(page, '[data-testid="settings-sync-colour"]')).toEqual([])
      // The row is drawn at the narrowest screen with the largest text and at the usual one with the
      // default text, to be looked at.
      if ((width === 320 && size === 'largest') || (width === 390 && size === 'default')) {
        const held = Math.ceil((await card.boundingBox())?.height ?? 0)
        await page.setViewportSize({ width, height: height + held })
        await card.screenshot({ path: shot(`phone-colour-${size}-${String(width)}`) })
      }
    })
  }
}
