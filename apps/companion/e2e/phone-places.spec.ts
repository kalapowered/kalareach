/**
 * The phone's three places, the settings that open from each of them, Advanced, and the account page,
 * at the size of an ordinary phone, light and dark. Every screenshot goes under the test artefact
 * directory, named for the screen, the scheme and the engine.
 */

import { expect, test, type Page } from '@playwright/test'

import { PRESENTATION_DEADLINE } from './bounds'
import { screenshotPath } from './evidence'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

const SIGNED_IN = {
  state: 'signed_in',
  email: 'sam@example.com',
  name: null,
  usage_readable: false,
  generation: 'aaaa',
  mark: 'ab'.repeat(32),
  outcome: null
} as const

/** The five pages that the rows of Advanced open: the row's id, the page's title and what the page draws. */
const ADVANCED_PAGES = [
  { page: 'sync', title: 'Sync service', body: 'sync-service' },
  { page: 'pairing', title: 'Pairing service', body: 'pairing-service' },
  { page: 'settings-sync', title: 'Settings sync', body: 'settings-sync-page' },
  { page: 'commands', title: 'Saved commands', body: 'saved-commands' },
  { page: 'licences', title: 'Licences', body: 'licences' }
] as const

const PLACES = [
  { tab: 'attention', name: 'Needs you' },
  { tab: 'sessions', name: 'Sessions' },
  { tab: 'hosts', name: 'Computers' }
] as const

function shot(name: string, scheme: string): string {
  return screenshotPath(`kr-phone-places-${name}-${scheme}-${test.info().project.name}`)
}

/** Presses the way back from an Advanced page; where the press cannot land it says what stands in the way. */
async function pressBack(page: Page, title: string): Promise<void> {
  try {
    await page.getByTestId('settings-back').click({ timeout: 8_000 })
  } catch {
    const facts = await page.evaluate(async () => {
      const button = document.querySelector<HTMLElement>('[data-testid="settings-back"]')
      const sheet = document.querySelector<HTMLElement>('[data-testid="sheet"]')
      const boxes: string[] = []
      for (let frame = 0; frame < 6; frame += 1) {
        await new Promise((done) => requestAnimationFrame(() => done(null)))
        const box = button?.getBoundingClientRect()
        boxes.push(
          box === undefined
            ? 'none'
            : `${box.left.toFixed(1)},${box.top.toFixed(1)} ${box.width.toFixed(1)}x${box.height.toFixed(1)}`
        )
      }
      const box = button?.getBoundingClientRect()
      const covering = box === undefined ? null : document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2)
      return {
        boxes,
        covering: covering === null ? null : `${covering.tagName} ${covering.getAttribute('data-testid') ?? ''} ${covering.className}`,
        presentation: sheet?.getAttribute('data-presentation') ?? null,
        open: sheet?.getAttribute('data-open') ?? null,
        animations: document.getAnimations().map((each) => each.playState).slice(0, 8)
      }
    })
    throw new Error(`the way back from ${title} took no press: ${JSON.stringify(facts)}`)
  }
}

/** Waits until a sheet that was asked to close is gone. */
async function closed(page: Page): Promise<void> {
  await expect(page.getByRole('dialog')).toHaveCount(0, { timeout: PRESENTATION_DEADLINE })
}

for (const scheme of ['light', 'dark'] as const) {
  test(`draws the three places, the settings and the account page at 390 by 844, ${scheme}`, async ({ page }) => {
    await page.emulateMedia({ colorScheme: scheme })
    await page.setViewportSize({ width: 390, height: 844 })

    for (const place of PLACES) {
      await page.goto(`/harness.html?surface=ios&tab=${place.tab}`)
      await page.waitForSelector('.m-shell')
      await expect(page.getByRole('heading', { level: 1, name: place.name })).toBeVisible()
      const bar = page.getByRole('navigation', { name: 'Sections' })
      await expect(bar.getByRole('button')).toHaveCount(3)
      await expect(bar.getByRole('button', { name: new RegExp(`^${place.name}`) })).toHaveAttribute(
        'aria-current',
        'page'
      )
      await page.screenshot({ path: shot(place.tab, scheme) })

      // The settings open from this place and leave it where it was.
      await page.getByRole('button', { name: 'Settings' }).click()
      const sheet = page.getByRole('dialog', { name: 'Settings' })
      await expect(sheet).toHaveAttribute('data-presentation', 'here', { timeout: PRESENTATION_DEADLINE })
      await sheet.getByRole('button', { name: 'Close settings' }).click()
      await closed(page)
      await expect(page.getByRole('heading', { level: 1, name: place.name })).toBeVisible()
    }

    await page.getByRole('button', { name: 'Settings' }).click()
    const sheet = page.getByRole('dialog', { name: 'Settings' })
    await expect(sheet).toHaveAttribute('data-presentation', 'here', { timeout: PRESENTATION_DEADLINE })
    const advanced =sheet.getByRole('button', { name: 'Advanced' })
    await expect(advanced).toHaveAttribute('aria-expanded', 'false')
    await page.screenshot({ path: shot('settings', scheme) })
    await advanced.click()
    await expect(sheet.getByRole('button', { name: 'Sync service' })).toBeVisible()
    await sheet.getByRole('button', { name: 'Sync service' }).scrollIntoViewIfNeeded()
    await page.screenshot({ path: shot('settings-advanced', scheme) })

    // Each of the five pages, and the way back from it to the settings.
    for (const row of ADVANCED_PAGES) {
      await sheet.getByTestId(`settings-advanced-${row.page}`).click()
      const opened = page.getByRole('dialog', { name: row.title })
      await expect(opened).toHaveAttribute('data-presentation', 'here', { timeout: PRESENTATION_DEADLINE })
      await expect(opened.getByTestId(row.body)).toBeVisible()
      await page.screenshot({ path: shot(`page-${row.page}`, scheme) })
      await pressBack(page, row.title)
      await expect(page.getByRole('dialog', { name: 'Settings' })).toBeVisible()
    }

    await sheet.getByTestId('settings-account').click()
    await closed(page)
    await expect(page.getByRole('heading', { level: 1, name: 'Account' })).toBeVisible()
    await expect(page.getByTestId('mobile-account')).toBeVisible()
    await page.screenshot({ path: shot('account', scheme) })
  })

  test(`draws the account page signed in, with Delete account on it, at 390 by 844, ${scheme}`, async ({ page }) => {
    await page.emulateMedia({ colorScheme: scheme })
    await page.setViewportSize({ width: 390, height: 844 })
    await page.goto('/harness.html?surface=ios')
    await page.waitForSelector('.m-shell')
    await page.evaluate((view) => {
      window.krTestHost?.account.set(view)
    }, SIGNED_IN)
    await page.getByRole('button', { name: 'Settings' }).click()
    await page.getByTestId('settings-account').click()
    await closed(page)
    const account = page.getByTestId('mobile-account')
    await expect(account.getByRole('button', { name: 'Sign out' })).toBeVisible()
    // Delete account stands on the account page, and its own confirmation is what the press opens.
    await expect(account.getByTestId('delete-account-open')).toBeVisible()
    await page.screenshot({ path: shot('account-signed-in', scheme) })
    await account.getByTestId('delete-account-open').click()
    await expect(page.getByTestId('delete-account')).toBeVisible()
    await page.screenshot({ path: shot('account-delete', scheme) })
  })
}

// The settings control is on every phone screen: the three places, a session, its terminal, and the
// account page.
test('opens the settings from every phone screen, and leaves the screen where it was', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 })
  const screens: ReadonlyArray<{ readonly url: string; readonly prepare?: (page: Page) => Promise<void> }> = [
    { url: '/harness.html?surface=ios&tab=attention' },
    { url: '/harness.html?surface=ios&tab=sessions' },
    { url: '/harness.html?surface=ios&tab=hosts' },
    { url: '/harness.html?surface=ios&tab=account' },
    { url: `/harness.html?surface=ios&session=${SESSION}` },
    {
      url: `/harness.html?surface=ios&session=${SESSION}`,
      prepare: async (target) => {
        await target.getByRole('tab', { name: 'Terminal' }).click()
        await expect(target.getByTestId('mobile-terminal-line').first()).toBeVisible()
      }
    }
  ]
  for (const screen of screens) {
    await page.goto(screen.url)
    await page.waitForSelector('.m-shell')
    await screen.prepare?.(page)
    const before = await page.getByRole('heading', { level: 1 }).first().textContent()
    await page.getByRole('button', { name: 'Settings' }).click()
    const sheet = page.getByRole('dialog', { name: 'Settings' })
    await expect(sheet).toHaveAttribute('data-presentation', 'here', { timeout: PRESENTATION_DEADLINE })
    // Advanced is closed each time the settings open.
    await expect(sheet.getByRole('button', { name: 'Advanced' })).toHaveAttribute('aria-expanded', 'false')
    await sheet.getByRole('button', { name: 'Close settings' }).click()
    await closed(page)
    expect(await page.getByRole('heading', { level: 1 }).first().textContent(), screen.url).toBe(before)
  }
})
