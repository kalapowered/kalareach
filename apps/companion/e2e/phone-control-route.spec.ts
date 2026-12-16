import { expect, test } from './page-errors'
import { LARGEST, withSystemTextScale } from './phone-sizes'

test.use({ hasTouch: true, reducedMotion: 'reduce', viewport: { width: 402, height: 874 } })

for (const surface of ['ios', 'android'] as const) {
  for (const key of ['Space', 'Enter'] as const) {
    test(`Control-Shift-Tab returns to the switch for ${key} with the tray closed on ${surface}`, async ({ page }) => {
      await withSystemTextScale(page, LARGEST)
      await page.goto(`/harness.html?surface=${surface}&session=8a7b6c50-22bb-4c3d-8e4f-000000000101`)
      await page.evaluate(() => window.krTestHost!.holdTerminalControl())
      await page.getByRole('tab', { name: 'Terminal' }).tap()
      const take = page.getByRole('switch', { name: 'Take control', exact: true })
      const more = page.getByRole('button', { name: 'More keys and options' })
      const field = page.getByLabel('Type to the program')
      const inputs = () => page.evaluate(() => window.krTestHost!.terminalViews.map((view) => view.inputs))
      const grant = async () => {
        await expect(take).toHaveAttribute('aria-busy', 'true')
        await expect(field).toHaveCount(0)
        await page.evaluate(() => window.krTestHost!.terminalViews.at(-1)!.grantControl())
        await expect(take).toBeChecked()
        await expect(field).toHaveCount(1)
      }
      await expect(page.getByTestId('mobile-terminal-line').first()).toBeVisible()
      await expect(more).toHaveAttribute('aria-expanded', 'false')
      await take.tap()
      await grant()
      await page.getByTestId('mobile-terminal').tap()
      await expect(field).toBeFocused()
      const events = await more.evaluateHandle((button) => {
        const seen: string[] = []
        for (const type of ['keydown', 'keyup']) {
          window.addEventListener(type, (event) => {
            if (!(event instanceof KeyboardEvent) || !['Tab', 'Space', 'Enter'].includes(event.code)) return
            const target = event.target instanceof Element ? event.target : null
            const at = target?.matches('[data-program-keyboard]') ? 'field' : target?.getAttribute('role')
            seen.push([type, at, event.code, event.ctrlKey, event.shiftKey, event.repeat, event.isTrusted].join('/'))
          }, true)
        }
        for (const type of ['beforeinput', 'input', 'compositionstart']) {
          window.addEventListener(type, () => seen.push(type), true)
        }
        new MutationObserver((records) => {
          if (records.some((record) => record.oldValue === 'true') || button.getAttribute('aria-expanded') === 'true') {
            seen.push('tray opened')
          }
        }).observe(button, { attributes: true, attributeFilter: ['aria-expanded'], attributeOldValue: true })
        return seen
      })
      await page.keyboard.press('Control+Shift+Tab')
      await expect(take).toBeFocused()
      await page.keyboard.press(key)
      await expect(take).not.toBeChecked()
      await expect(field).toHaveCount(0)
      await expect(take).toBeFocused()
      const released = [{ kind: 'take', number: 1 }, { kind: 'release', number: 2 }]
      expect(await inputs()).toEqual([released])

      // Enter activates on keydown. Keep it held across the grant and repeat it on the switch itself.
      const down = `keydown/switch/${key}/false/false/false/true`
      const up = `keyup/switch/${key}/false/false/false/true`
      const expected = ['keydown/field/Tab/true/true/false/true', 'keyup/switch/Tab/true/true/false/true', down, up, down]
      if (key === 'Enter') {
        await page.keyboard.down(key)
        await grant()
        await expect(take).toBeFocused()
        await page.keyboard.down(key)
        await page.keyboard.up(key)
        expected.push('keydown/switch/Enter/false/false/true/true')
      } else {
        await page.keyboard.press(key)
        await grant()
      }
      await expect(take).toBeChecked()
      await expect(more).toHaveAttribute('aria-expanded', 'false')
      expect(await events.jsonValue()).toEqual([...expected, up])
      expect(await inputs()).toEqual([[...released, { kind: 'take', number: 3 }]])
      await events.dispose()
    })
  }
}
