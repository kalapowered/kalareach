/**
 * The phone's plain words where they show: the top line in contact and offline, an empty Sessions
 * place, one computer and its open card, and the first two pages of the flow that pairs another
 * computer, at 390 by 844, light and dark. Each case draws one screen. Every screenshot goes under
 * the test artefact directory, named for the screen, the scheme and the engine.
 */

import { expect, test, type Page } from './page-errors'

import { screenshotPath } from './evidence'

function shot(name: string, scheme: string): string {
  return screenshotPath(`kr-phone-words-${name}-${scheme}-${test.info().project.name}`)
}

/** Opens the harness on the phone at 390 by 844 in a colour scheme, with the shell drawn. */
async function openAt(page: Page, scheme: 'light' | 'dark', url: string): Promise<void> {
  await page.emulateMedia({ colorScheme: scheme })
  await page.setViewportSize({ width: 390, height: 844 })
  await page.goto(url)
  await page.waitForSelector('.m-shell')
}

for (const scheme of ['light', 'dark'] as const) {
  test(`says nothing in the top line in contact and Offline without it at 390 by 844, ${scheme}`, async ({ page }) => {
    await openAt(page, scheme, '/harness.html?surface=ios&tab=sessions')
    await expect(page.locator('.m-connection')).toHaveText('')
    await page.screenshot({ path: shot('shell-in-contact', scheme) })
    await page.evaluate(() => {
      window.krTestHost?.setConnected(false, '')
    })
    await expect(page.locator('.m-connection')).toContainText('Offline')
    await page.screenshot({ path: shot('shell-offline', scheme) })
  })

  test(`draws the empty Sessions place with the control that starts a session at 390 by 844, ${scheme}`, async ({
    page
  }) => {
    await openAt(page, scheme, '/harness.html?surface=ios&tab=sessions')
    await page.evaluate(() => {
      window.krTestHost?.switchHost('another-environment')
    })
    await expect(page.locator('.m-empty')).toContainText('No sessions yet.')
    await expect(page.locator('.m-empty').getByRole('button', { name: 'New session' })).toBeVisible()
    await page.screenshot({ path: shot('sessions-empty', scheme) })
  })

  test(`draws one computer and its open card with label and value rows at 390 by 844, ${scheme}`, async ({ page }) => {
    await openAt(page, scheme, '/harness.html?surface=ios&tab=attention')
    await page.evaluate(() => {
      window.krTestHost?.setHostInUse({ kind: 'paired', reference: 'studio-reference', name: 'Studio Mac' })
      window.krTestHost?.setPairing({
        hosts: [
          {
            reference: 'studio-reference',
            in_use: true,
            name: 'Studio Mac',
            mark: '3fa9-1c07-b2e4-77ab',
            owner: true,
            authority: 'view sessions',
            grant_expires_at_ms: null,
            in_contact: true
          }
        ]
      })
    })
    await page.getByRole('button', { name: 'Computers' }).click()
    const cards = page.getByTestId('computer-cards')
    await expect(cards).toContainText('Studio Mac')
    await page.screenshot({ path: shot('computers-one', scheme) })
    await page.getByTestId('computer-details-toggle').first().click()
    const facts = page.locator('.pl-facts')
    await expect(facts).toContainText('Role')
    await expect(facts).toContainText('Fingerprint')
    await page.screenshot({ path: shot('computers-open', scheme) })
  })

  test(`draws the flow that pairs another computer, first its entry and then the value, at 390 by 844, ${scheme}`, async ({
    page
  }) => {
    await openAt(page, scheme, '/harness.html?surface=ios&tab=hosts&scan=both')
    await expect(page.getByRole('heading', { name: 'Pair another computer' })).toBeVisible()
    await page.screenshot({ path: shot('pair-another-entry', scheme) })
    await page.evaluate(() => {
      window.krTestHost?.setPairing({
        state: {
          state: 'awaiting_approval',
          value: 'f3c1 46fd',
          expires_at_ms: Date.now() + 4 * 60_000,
          rights: ['session.view'],
          authority: 'view sessions',
          grant_expires_at_ms: null
        }
      })
    })
    await expect(page.getByRole('heading', { name: 'Type this value on your computer' })).toBeVisible()
    await page.screenshot({ path: shot('pair-another-value', scheme) })
  })
}
