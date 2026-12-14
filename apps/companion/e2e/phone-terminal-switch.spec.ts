import { platform } from 'node:os'

import { expect, test } from './page-errors'
import { LARGEST, SCREENS, TARGET, TEXTS, withSystemTextScale } from './phone-sizes'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

test.use({ hasTouch: true })

for (const surface of ['android', 'ios'] as const) {
  for (const screen of SCREENS) {
    for (const text of TEXTS) {
      test(`the terminal switch keeps its caption clear and takes a bottom-edge tap on ${surface}, ${screen.name}, ${text.name}`, async ({
        page,
        browserName
      }) => {
        await withSystemTextScale(page, text.scale)
        await page.setViewportSize({ width: screen.width, height: screen.height })
        await page.goto(`/harness.html?surface=${surface}&session=${SESSION}`)
        await page.getByRole('tab', { name: 'Terminal' }).click()
        await expect(page.getByTestId('mobile-terminal-line').first()).toBeVisible()
        const take = page.getByRole('switch', { name: 'Take control', exact: true })
        const caption = take.locator('.ms-take-label')
        const track = take.locator('.ms-take-switch')
        await page.getByRole('button', { name: 'More keys and options' }).focus()
        await page.keyboard.press(browserName === 'webkit' && platform() === 'darwin' ? 'Alt+Tab' : 'Tab')
        await expect(take).toBeFocused()
        await expect(take).toHaveCSS('outline-style', 'none')
        await expect(track).toHaveCSS('outline-style', 'solid')
        await expect(track).toHaveCSS('outline-width', '2px')
        await expect(caption).toHaveCSS('font-size', text.scale === LARGEST ? '0px' : '12px')
        await expect(caption).toHaveText('Take control')

        await page.keyboard.press('Space')
        await expect(take).toBeChecked()
        // Chromium can send the touch to the document even when elementFromPoint finds the switch.
        const tapEdge = async () => {
          const box = await take.evaluate((button) => {
            const r = button.getBoundingClientRect()
            return { x: r.left + r.width / 2, y: r.bottom - 3, size: Math.min(r.width, r.height) }
          })
          expect(box.size).toBeGreaterThanOrEqual(TARGET[surface])
          await page.touchscreen.tap(box.x, box.y)
        }
        await tapEdge()
        await expect(take).not.toBeChecked()
        await tapEdge()
        await expect(take).toBeChecked()
        await page.getByTestId('mobile-terminal').tap()
        await expect(page.getByLabel('Type to the program')).toBeFocused()
        await take.press('Space')
        await expect(take).not.toBeChecked()
        await expect(take).toBeFocused()
        const inputs = () => page.evaluate(() => window.krTestHost?.terminalViews.at(-1)?.inputs.map((input) => input.kind))
        await expect.poll(inputs).toEqual(['take', 'release', 'take', 'release'])
      })
    }
  }
}
