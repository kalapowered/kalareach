/**
 * The phone's three places, the settings that open from each of them, Advanced, and the account page,
 * at the size of an ordinary phone, light and dark. Every screenshot goes under the test artefact
 * directory, named for the screen, the scheme and the engine.
 */

import { expect, test, type Page } from '@playwright/test'

import { screenshotPath } from './evidence'

const PLACES = [
  { tab: 'attention', name: 'Needs you' },
  { tab: 'sessions', name: 'Sessions' },
  { tab: 'hosts', name: 'Computers' }
] as const

function shot(name: string, scheme: string): string {
  return screenshotPath(`kr-phone-places-${name}-${scheme}-${test.info().project.name}`)
}

/** Waits until a sheet that was asked to close is gone. */
async function closed(page: Page): Promise<void> {
  await expect(page.getByRole('dialog')).toHaveCount(0)
}

for (const scheme of ['light', 'dark'] as const) {
  test(`draws the three places, the settings and the account page at 390 by 844, ${scheme}`, async ({ page }) => {
    await page.emulateMedia({ colorScheme: scheme })
    await page.setViewportSize({ width: 390, height: 844 })

    for (const place of PLACES) {
      await page.goto(`/harness.html?surface=ios&tab=${place.tab}`)
      await page.waitForSelector('.m-shell')
      await expect(page.getByRole('heading', { level: 1 })).toHaveText(place.name)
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
      await expect(sheet).toHaveAttribute('data-presentation', 'here')
      await sheet.getByRole('button', { name: 'Close settings' }).click()
      await closed(page)
      await expect(page.getByRole('heading', { level: 1 })).toHaveText(place.name)
    }

    await page.getByRole('button', { name: 'Settings' }).click()
    const sheet = page.getByRole('dialog', { name: 'Settings' })
    await expect(sheet).toHaveAttribute('data-presentation', 'here')
    const advanced = sheet.getByRole('button', { name: 'Advanced' })
    await expect(advanced).toHaveAttribute('aria-expanded', 'false')
    await page.screenshot({ path: shot('settings', scheme) })
    await advanced.click()
    await expect(sheet.getByRole('button', { name: 'Sync service' })).toBeVisible()
    await sheet.getByRole('button', { name: 'Sync service' }).scrollIntoViewIfNeeded()
    await page.screenshot({ path: shot('settings-advanced', scheme) })

    await sheet.getByTestId('settings-account').click()
    await closed(page)
    await expect(page.getByRole('heading', { level: 1 })).toHaveText('Account')
    await expect(page.getByTestId('mobile-account')).toBeVisible()
    await page.screenshot({ path: shot('account', scheme) })
  })
}
