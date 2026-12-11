/**
 * The phone's three places, the settings that open from each of them, Advanced and each of its pages,
 * and the account page, at the size of an ordinary phone, light and dark. Every screenshot goes under
 * the test artefact directory, named for the screen, the scheme and the engine. Each case draws one
 * screen, so that none is as long as the time a case is given.
 */

import { expect, test, type Locator, type Page } from './page-errors'

import { PRESENTATION_DEADLINE } from './bounds'
import { screenshotPath } from './evidence'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

const SIGNED_IN = {
  state: 'signed_in',
  email: 'sam@example.com',
  name: null,
  usage_readable: false,
  machines_readable: false,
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

/** Every screen of the phone that has the settings control, and what draws its title. */
const SCREENS: ReadonlyArray<{
  readonly name: string
  readonly url: string
  readonly title: string
  readonly prepare?: (page: Page) => Promise<void>
}> = [
  { name: 'Needs you', url: '/harness.html?surface=ios&tab=attention', title: 'Needs you' },
  { name: 'Sessions', url: '/harness.html?surface=ios&tab=sessions', title: 'Sessions' },
  { name: 'Computers', url: '/harness.html?surface=ios&tab=hosts', title: 'Computers' },
  { name: 'the account page', url: '/harness.html?surface=ios&tab=account', title: 'Account' },
  {
    name: 'a session',
    url: `/harness.html?surface=ios&session=${SESSION}`,
    title: 'Session',
    prepare: async (page) => {
      await page.getByRole('tab', { name: 'Conversation' }).click()
      await expect(page.getByTestId('mobile-conversation')).toBeVisible()
    }
  },
  {
    name: "a session's terminal",
    url: `/harness.html?surface=ios&session=${SESSION}`,
    title: 'Session',
    prepare: async (page) => {
      await page.getByRole('tab', { name: 'Terminal' }).click()
      await expect(page.getByTestId('mobile-terminal-line').first()).toBeVisible()
    }
  }
]

function shot(name: string, scheme: string): string {
  return screenshotPath(`kr-phone-places-${name}-${scheme}-${test.info().project.name}`)
}

/** Waits until a sheet that was asked to close is gone. */
async function closed(page: Page): Promise<void> {
  await expect(page.getByRole('dialog')).toHaveCount(0, { timeout: PRESENTATION_DEADLINE })
}

/** Opens the harness on the phone at 390 by 844 in a colour scheme, with the shell drawn. */
async function openAt(page: Page, scheme: 'light' | 'dark', url: string): Promise<void> {
  await page.emulateMedia({ colorScheme: scheme })
  await page.setViewportSize({ width: 390, height: 844 })
  await page.goto(url)
  await page.waitForSelector('.m-shell')
}

/** Opens the settings sheet over the screen and waits until it has come to rest. */
async function openSettings(page: Page): Promise<Locator> {
  await page.getByRole('button', { name: 'Settings' }).click()
  const sheet = page.getByRole('dialog', { name: 'Settings' })
  await expect(sheet).toHaveAttribute('data-presentation', 'here', { timeout: PRESENTATION_DEADLINE })
  return sheet
}

for (const scheme of ['light', 'dark'] as const) {
  for (const place of PLACES) {
    test(`draws ${place.name} with the bar at 390 by 844, ${scheme}`, async ({ page }) => {
      await openAt(page, scheme, `/harness.html?surface=ios&tab=${place.tab}`)
      await expect(page.getByRole('heading', { level: 1, name: place.name })).toBeVisible()
      const bar = page.getByRole('navigation', { name: 'Sections' })
      await expect(bar.getByRole('button')).toHaveCount(3)
      await expect(bar.getByRole('button', { name: new RegExp(`^${place.name}`) })).toHaveAttribute(
        'aria-current',
        'page'
      )
      await page.screenshot({ path: shot(place.tab, scheme) })
    })
  }

  test(`draws the settings with Advanced closed and then open at 390 by 844, ${scheme}`, async ({ page }) => {
    await openAt(page, scheme, '/harness.html?surface=ios&tab=attention')
    const sheet = await openSettings(page)
    const advanced = sheet.getByRole('button', { name: 'Advanced' })
    await expect(advanced).toHaveAttribute('aria-expanded', 'false')
    await page.screenshot({ path: shot('settings', scheme) })
    await advanced.click()
    await expect(sheet.getByRole('button', { name: 'Sync service' })).toBeVisible()
    await sheet.getByRole('button', { name: 'Sync service' }).scrollIntoViewIfNeeded()
    await page.screenshot({ path: shot('settings-advanced', scheme) })
  })

  // Each of the five pages, and the way back from it to the settings.
  for (const row of ADVANCED_PAGES) {
    test(`draws the ${row.title} page of Advanced at 390 by 844, ${scheme}`, async ({ page }) => {
      await openAt(page, scheme, '/harness.html?surface=ios&tab=attention')
      const sheet = await openSettings(page)
      await sheet.getByTestId('settings-advanced').click()
      await sheet.getByTestId(`settings-advanced-${row.page}`).click()
      const opened = page.getByRole('dialog', { name: row.title })
      await expect(opened).toHaveAttribute('data-presentation', 'here', { timeout: PRESENTATION_DEADLINE })
      await expect(opened.getByTestId(row.body)).toBeVisible()
      await page.screenshot({ path: shot(`page-${row.page}`, scheme) })
      await page.getByTestId('settings-back').click()
      await expect(page.getByRole('dialog', { name: 'Settings' })).toBeVisible()
    })
  }

  test(`draws the account page signed out at 390 by 844, ${scheme}`, async ({ page }) => {
    await openAt(page, scheme, '/harness.html?surface=ios&tab=attention')
    const sheet = await openSettings(page)
    await sheet.getByTestId('settings-account').click()
    await closed(page)
    await expect(page.getByRole('heading', { level: 1, name: 'Account' })).toBeVisible()
    await expect(page.getByTestId('mobile-account')).toBeVisible()
    await page.screenshot({ path: shot('account', scheme) })
  })

  test(`draws the account page signed in, with Delete account on it, at 390 by 844, ${scheme}`, async ({ page }) => {
    await openAt(page, scheme, '/harness.html?surface=ios')
    await page.evaluate((view) => {
      window.krTestHost?.account.set(view)
    }, SIGNED_IN)
    const sheet = await openSettings(page)
    await sheet.getByTestId('settings-account').click()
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

// The settings control is on every phone screen: the three places, the account page, a session and
// its terminal. It opens the settings with Advanced closed, and closing them leaves the screen as it was.
for (const screen of SCREENS) {
  test(`opens the settings from ${screen.name}, and leaves the screen where it was`, async ({ page }) => {
    await openAt(page, 'light', screen.url)
    await screen.prepare?.(page)
    await expect(page.getByRole('heading', { level: 1, name: screen.title })).toBeVisible()
    const sheet = await openSettings(page)
    // Advanced is closed each time the settings open.
    await expect(sheet.getByRole('button', { name: 'Advanced' })).toHaveAttribute('aria-expanded', 'false')
    await sheet.getByRole('button', { name: 'Close settings' }).click()
    await closed(page)
    await expect(page.getByRole('heading', { level: 1, name: screen.title })).toBeVisible()
  })
}
