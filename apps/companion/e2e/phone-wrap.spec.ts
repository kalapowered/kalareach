import { platform } from 'node:os'

import { expect, test, type Locator } from './page-errors'
import { screenshotPath } from './evidence'
import { androidWindow, keyboard, settled } from './keyboard'
import { LARGEST, withSystemTextScale } from './phone-sizes'

test.use({ hasTouch: true, deviceScaleFactor: 2 })

// The same offset can be at either edge of a soft wrap. The DOM selection
// cannot distinguish the two. Read the browser's caret in the field itself.
async function caretX(field: Locator, name: string): Promise<number> {
  const page = field.page()
  const clip = await field.boundingBox()
  if (!clip) throw new Error('Missing draft field')
  const path = screenshotPath(`wrap-${test.info().project.name}-${name}`)
  // Allow the cursor to blink. Reject a short, clipped fragment.
  for (let attempt = 0; attempt < 8; attempt++) {
    const png = await page.screenshot({ clip, path, caret: 'initial' }) as unknown as Uint8Array
    const x = await page.evaluate(async (bytes) => {
      const image = new Image()
      image.src = URL.createObjectURL(new Blob([new Uint8Array(bytes)], { type: 'image/png' }))
      try {
        await image.decode()
        const canvas = document.createElement('canvas')
        canvas.width = image.width
        canvas.height = image.height
        const context = canvas.getContext('2d')!
        context.drawImage(image, 0, 0)
        const pixels = context.getImageData(0, 0, image.width, image.height).data
        for (let x = 0; x < image.width; x++) {
          let length = 0
          for (let y = 0; y < image.height; y++) {
            const p = (y * image.width + x) * 4
            length = pixels[p] > 180 && pixels[p + 1] < 105 && pixels[p + 2] > 180 ? length + 1 : 0
            if (length > 100) return x / devicePixelRatio
          }
        }
        return null
      } finally {
        URL.revokeObjectURL(image.src)
      }
    }, Array.from(png))
    if (x !== null) return x
    await page.waitForTimeout(120)
  }
  throw new Error('No visible caret in the draft')
}

for (const surface of ['ios', 'android'] as const) {
  for (const mode of ['tap', 'end', 'start'] as const) {
    test(`cursor ${surface} ${mode} at a soft wrap when the keyboard opens`, async ({ page, browserName }) => {
      // Home and End scroll the page in WebKit on a Mac. Its keys for a line's edges are Command with an arrow.
      const mac = browserName === 'webkit' && platform() === 'darwin'
      const lineStart = mac ? 'Meta+ArrowLeft' : 'Home'
      const lineEnd = mac ? 'Meta+ArrowRight' : 'End'
      await page.setViewportSize({ width: 320, height: 568 })
      await withSystemTextScale(page, LARGEST)
      await page.goto(`/harness.html?surface=${surface}&session=8a7b6c50-22bb-4c3d-8e4f-000000000101`)
      const field = page.getByLabel('Message this session')
      const note = 'Check the timeout.'
      await field.fill(note)
      await field.press('Control+Home')
      await field.blur()
      await settled(page)
      await field.evaluate((area) => { area.style.caretColor = '#ff00ff' })
      await field.tap({ position: { x: mode === 'tap' ? 181 : 22, y: mode === 'start' ? 112 : 36 } })
      if (mode === 'end') await field.press(lineEnd)
      if (mode === 'start') await field.press(lineStart)
      const selection = () => field.evaluate((a: HTMLTextAreaElement) => [a.selectionStart, a.selectionEnd])
      expect(await selection()).toEqual([6, 6])
      const key = `${surface}-${mode}`
      const x = await caretX(field, key + '-before')
      if (mode === 'start') expect(x).toBeLessThan(40)
      else expect(x).toBeGreaterThan(150)
      if (surface === 'ios') await keyboard(page, 188)
      else await androidWindow(page, 380, true)
      await expect(page.locator('.m-session')).toHaveAttribute('data-keyboard', '')
      await settled(page)
      await expect(field).toBeFocused()
      await expect(field).toHaveValue(note)
      expect(await selection()).toEqual([6, 6])
      const box = (await field.boundingBox())!
      expect(box.y + box.height).toBeLessThanOrEqual(380.5)
      expect(box.y).toBeGreaterThanOrEqual(await page.locator('.m-main').evaluate(n => n.getBoundingClientRect().top - 1))
      expect(Math.abs(await caretX(field, key + '-after') - x)).toBeLessThanOrEqual(1)
    })
  }
}
