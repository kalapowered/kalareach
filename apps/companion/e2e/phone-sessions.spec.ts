/**
 * The phone's sessions place and computers place at the size of an ordinary phone, light and dark:
 * a session row says its title, one status and its number and folder; a computer card says its
 * state in plain words and keeps Forget behind its details, where nothing is removed by one press.
 * Every screenshot goes under the test artefact directory, named for the screen, the scheme and the
 * engine.
 */

import { expect, test, type Page } from '@playwright/test'

import { screenshotPath } from './evidence'
import { overrunning } from './layout'

const TARGET = 44

function shot(name: string, scheme: string): string {
  return screenshotPath(`kr-phone-sessions-${name}-${scheme}-${test.info().project.name}`)
}

async function openPlace(page: Page, tab: string): Promise<void> {
  await page.goto(`/harness.html?surface=ios&tab=${tab}`)
  await page.waitForSelector('.m-shell')
}

for (const scheme of ['light', 'dark'] as const) {
  test(`draws the sessions place as rows with one status and a second line at 390 by 844, ${scheme}`, async ({
    page
  }) => {
    await page.emulateMedia({ colorScheme: scheme })
    await page.setViewportSize({ width: 390, height: 844 })
    await openPlace(page, 'sessions')
    await expect(page.getByRole('heading', { level: 1 })).toHaveText('Sessions')

    const rows = page.locator('.pl-row[data-session]')
    await expect(rows.first()).toBeVisible()
    const count = await rows.count()
    expect(count).toBeGreaterThan(0)
    for (let index = 0; index < count; index += 1) {
      const row = rows.nth(index)
      await expect(row.getByTestId('status-pill')).toHaveCount(1)
      await expect(row.getByTestId('session-second-line')).toContainText(/^Session \d+ · /)
      const box = await row.boundingBox()
      expect(box?.height ?? 0, 'a row is a finger tall').toBeGreaterThanOrEqual(TARGET)
    }
    expect(await overrunning(page, '.pl-place')).toEqual([])
    await page.screenshot({ path: shot('sessions', scheme) })
  })

  test(`draws a computer card in plain words, with Forget behind its details, at 390 by 844, ${scheme}`, async ({
    page
  }) => {
    await page.emulateMedia({ colorScheme: scheme })
    await page.setViewportSize({ width: 390, height: 844 })
    await openPlace(page, 'attention')
    await page.evaluate(() => {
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
          },
          {
            reference: 'build-reference',
            in_use: false,
            name: 'Office PC',
            mark: '41b2-9c0d-77e1-02aa',
            owner: true,
            authority: 'view sessions',
            grant_expires_at_ms: null,
            in_contact: false
          }
        ]
      })
    })
    await page.getByRole('button', { name: 'Computers' }).click()
    const cards = page.getByTestId('computer-cards')
    await expect(cards).toContainText('Studio Mac')
    await expect(cards).toContainText('Connected')
    await expect(cards).toContainText('Offline')
    await expect(page.getByTestId('pair-another')).toBeVisible()
    expect(await overrunning(page, '.pl-place')).toEqual([])
    await page.screenshot({ path: shot('computers', scheme) })

    // Forget is behind the details of a card, and one press on it only asks.
    await expect(page.getByTestId('forget-host')).toHaveCount(0)
    await page.getByTestId('computer-details-toggle').first().click()
    await page.getByTestId('forget-host').click()
    await expect(page.getByTestId('forget-host-ask')).toBeVisible()
    expect(await page.evaluate(() => window.krTestHost?.forgottenHosts.length)).toBe(0)
    await page.screenshot({ path: shot('computers-forget', scheme) })
    await page.getByTestId('keep-host').click()
    await expect(page.getByTestId('forget-host-ask')).toHaveCount(0)
    expect(await page.evaluate(() => window.krTestHost?.forgottenHosts.length)).toBe(0)
  })
}
