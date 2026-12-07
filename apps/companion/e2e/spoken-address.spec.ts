/**
 * A service's address is drawn as it is written and said to a screen reader as words. The words
 * are in the page for the reader and nowhere else: a copy of the sentence that holds the address
 * gives the written address, in both engines the page runs in, and not "reach dot kala dot to"
 * beside it.
 *
 * KR-REQ-11.48: the phone's Computers screen says which service pairing codes go through when it is
 * one of the person's own, and the Sync service page of its Advanced settings says which service
 * syncs this device.
 */

import { expect, test, type Page } from '@playwright/test'

/** Opens the page of the phone's Advanced settings that a row names. */
async function openAdvancedPage(page: Page, row: string): Promise<void> {
  await page.getByRole('button', { name: 'Settings' }).click()
  await page.getByTestId('settings-advanced').click()
  await page.getByTestId(row).click()
}

/** Sets the pairing service to one of the person's own, which the Computers screen then names. */
async function usePairingServiceOfOwn(page: Page): Promise<void> {
  await page.evaluate(() => {
    window.krTestHost?.setPairing({
      origin: { origin: 'https://pair.example.org', host: 'pair.example.org', is_default: false }
    })
  })
}

for (const [screen, tab, address, holder, sentence, spoken, open] of [
  [
    'Computers',
    'hosts',
    'pairing-service',
    'p',
    'Codes go through pair.example.org',
    'pair dot example dot org',
    usePairingServiceOfOwn
  ],
  [
    'Sync service page',
    'attention',
    'sync-service-address',
    '.ms-row-value',
    'reach.kala.to',
    'reach dot kala dot to',
    (page: Page) => openAdvancedPage(page, 'settings-advanced-sync')
  ]
] as const) {
  test.describe(`the address on the phone's ${screen}`, () => {
    test('is copied as it is written, and not with the words said in its place', async ({ page }) => {
      await page.setViewportSize({ width: 390, height: 844 })
      await page.goto(`/harness.html?surface=ios&tab=${tab}`)
      await expect(page.locator('.m-shell')).toBeVisible()
      await open(page)
      const written = page.getByTestId(address)
      await expect(written).toBeVisible()
      // The selection a drag across the whole sentence makes, as the browser would copy it.
      const seen = await written.evaluate((element, container) => {
        const paragraph = element.closest(container)
        if (paragraph === null) throw new Error('the address is not in a sentence')
        const range = document.createRange()
        range.selectNodeContents(paragraph)
        const selection = window.getSelection()
        if (selection === null) throw new Error('the page has no selection')
        selection.removeAllRanges()
        selection.addRange(range)
        return { copied: selection.toString().trim(), all: paragraph.textContent ?? '' }
      }, holder)
      // The words for a screen reader are in the sentence, so that a copy without them is the rule's doing.
      expect(seen.all, 'the sentence holds the address as words').toContain(spoken)
      expect(seen.copied).toBe(sentence)
    })
  })
}
