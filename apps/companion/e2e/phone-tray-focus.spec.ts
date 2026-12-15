import { platform } from 'node:os'

import { expect, test, type Locator, type Page } from './page-errors'
import { screenshotPath } from './evidence'
import { TEXTS, withSystemTextScale } from './phone-sizes'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const DRAFT = 'Keep this draft.'

test.use({ hasTouch: true, reducedMotion: 'reduce' })

async function openTray(page: Page, browser: string) {
  const ios = browser === 'webkit'
  await page.setViewportSize(ios ? { width: 390, height: 844 } : { width: 360, height: 800 })
  await page.goto(`/harness.html?surface=${ios ? 'ios' : 'android'}&session=${SESSION}`)
  const draft = page.getByLabel('Message this session')
  await draft.fill(DRAFT)
  await page.getByRole('tab', { name: 'Chat' }).press('ArrowRight')
  await expect(page.getByTestId('mobile-terminal-line').first()).toBeVisible()
  const more = page.getByRole('button', { name: 'More keys and options' })
  const take = page.getByRole('switch', { name: 'Take control' })
  const stop = page.getByRole('button', { name: 'Stop', exact: true })
  await expect(take).toBeEnabled()
  await more.press('Enter')
  await expect(stop).toBeEnabled()
  const tab = ios && platform() === 'darwin' ? 'Alt+Tab' : 'Tab'
  await page.keyboard.press(tab)
  await expect(take).toBeFocused()
  await page.keyboard.press(tab)
  await expect(stop).toBeFocused()
  return { more, take, stop, draft, tab }
}

function scrollPosition(page: Page) {
  return page.locator('.ms-tray').evaluate((tray) => ({
    window: [window.scrollX, window.scrollY],
    viewport: [visualViewport?.pageLeft, visualViewport?.pageTop],
    tray: [tray.scrollLeft, tray.scrollTop]
  }))
}

function host(page: Page) {
  return page.evaluate(() => {
    const { terminalViews, submissions, interrupts } = window.krTestHost!
    return { state: terminalViews.at(-1)?.control.state, inputs: terminalViews.flatMap((v) => v.inputs), submissions, interrupts }
  })
}

// A button can fit while the fade over the scrolling keys covers one side of its ring.
// Sample the middle of each painted edge, clear of rounded corners.
async function checkFocusRing(button: Locator, name: string) {
  const png = (await button.page().screenshot({ path: screenshotPath(name) })) as Uint8Array
  const painted = await button.evaluate(async (node, bytes) => {
    const image = await createImageBitmap(new Blob([new Uint8Array(bytes)], { type: 'image/png' }))
    const canvas = document.createElement('canvas')
    canvas.width = image.width
    canvas.height = image.height
    const context = canvas.getContext('2d')
    if (!context) throw new Error('Cannot read the focus ring')
    context.drawImage(image, 0, 0)
    image.close()
    const { left, right, top, bottom } = node.getBoundingClientRect()
    const style = getComputedStyle(node)
    const mid = parseFloat(style.outlineOffset) + parseFloat(style.outlineWidth) / 2
    const colour = (style.outlineColor.match(/\d+/g) ?? []).slice(0, 3).map(Number)
    const ink = (x: number, y: number) => {
      const pixel = context.getImageData(Math.floor(x * canvas.width / innerWidth), Math.floor(y * canvas.height / innerHeight), 1, 1).data
      return pixel[3] === 255 && colour.length === 3 && colour.every((c, i) => Math.abs(c - pixel[i]) <= 3)
    }
    const x = (left + right) / 2
    const y = (top + bottom) / 2
    return { left: ink(left - mid, y), right: ink(right + mid, y), top: ink(x, top - mid), bottom: ink(x, bottom + mid) }
  }, Array.from(png))
  expect(painted, 'all four sides of the More focus ring are visible').toEqual({ left: true, right: true, top: true, bottom: true })
}

for (const text of TEXTS) {
  test(`returns keyboard focus to More when Stop leaves the tray at ${text.name}`, async ({ page, browserName }) => {
    await withSystemTextScale(page, text.scale)
    const { more, stop, take, draft, tab } = await openTray(page, browserName)
    const before = await scrollPosition(page)
    await page.keyboard.press('Enter')
    await expect(stop).toHaveCount(0, { timeout: 10000 })
    expect(await host(page)).toEqual({ state: 'watching', inputs: [], submissions: 0, interrupts: 1 })
    await expect(more, 'focus after Stop leaves the open tray').toBeFocused()
    await expect(more).toHaveAttribute('aria-expanded', 'true')
    await expect(more).toBeInViewport()
    expect(await scrollPosition(page)).toEqual(before)
    const size = text.scale === 1 ? 'default' : 'large'
    await checkFocusRing(more, `tray-focus-${browserName}-${size}`)
    await page.keyboard.press('Escape')
    await expect(more).toHaveAttribute('aria-expanded', 'false')
    await expect(more).toBeFocused()
    await page.keyboard.press(tab)
    await expect(take).toBeFocused()
    await expect(take).toHaveAttribute('aria-checked', 'false')
    await expect(draft).toHaveValue(DRAFT)
  })
}

test('keeps a later focus choice when the host ends the turn', async ({ page, browserName }) => {
  const { take, stop, draft, tab } = await openTray(page, browserName)
  await page.keyboard.press(`Shift+${tab}`)
  await expect(take).toBeFocused()
  await page.evaluate((session) => window.krTestHost!.records.endTurn(session), SESSION)
  await expect(stop).toHaveCount(0, { timeout: 10000 })
  await expect(take).toBeFocused()
  await expect(draft).toHaveValue(DRAFT)
  expect(await host(page)).toEqual({ state: 'watching', inputs: [], submissions: 0, interrupts: 0 })
})
