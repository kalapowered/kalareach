import { expect, test, type Locator } from './page-errors'
import { screenshotPath } from './evidence'

async function offset(sheet: Locator): Promise<number> {
  return sheet.evaluate((node) => {
    const transform = getComputedStyle(node).transform
    return transform === 'none' ? 0 : new DOMMatrix(transform).m42
  })
}

async function checkStart(sheet: Locator, surface: string): Promise<void> {
  await expect(sheet).toHaveAttribute('data-presentation', 'here')
  await expect(sheet).toHaveAttribute('aria-modal', 'true')
  expect(await offset(sheet)).toBe(0)
  if (surface === 'android') {
    await expect(sheet, 'Android releases the entrance transform').toHaveCSS('transform', 'none')
    await expect(sheet, 'Android releases the compositor hint').toHaveCSS('will-change', 'auto')
  }

  const start = sheet.getByRole('button', { name: 'Start', exact: true })
  await expect(start).toBeEnabled()
  await expect(start).toBeInViewport({ ratio: 1 })
  const target = await start.evaluate((node) => {
    const box = node.getBoundingClientRect()
    const hits = [0.2, 0.5, 0.8].flatMap((x) => [0.25, 0.5, 0.75].map((y) =>
      node.contains(document.elementFromPoint(box.left + box.width * x, box.top + box.height * y))))
    return { hits, height: box.height, width: box.width }
  })
  expect(target.hits).toEqual(Array<boolean>(9).fill(true))
  expect(Math.min(target.height, target.width)).toBeGreaterThanOrEqual(surface === 'android' ? 48 : 44)
}

for (const surface of ['android', 'ios']) {
  for (const [name, parent] of [['Settings', '.m-shell'], ['Session actions', 'body > .sheet-layer']] as const) {
    test(`${name} keeps landscape margins inside the safe area on ${surface}`, async ({ page }) => {
      await page.emulateMedia({ reducedMotion: 'reduce' })
      await page.setViewportSize({ width: 844, height: 390 })
      await page.goto(`/harness.html?surface=${surface}&session=8a7b6c50-22bb-4c3d-8e4f-000000000101`)
      await page.getByRole('button', { name, exact: true }).click()
      const sheet = page.locator(parent).getByRole('dialog', { name, exact: true })
      await expect(sheet).toHaveAttribute('data-presentation', 'here')
      const bounds = await sheet.evaluate((node) => {
        const root = document.documentElement
        root.style.setProperty('--safe-left', '52px')
        root.style.setProperty('--safe-right', '4px')
        root.style.setProperty('--safe-bottom', '21px')
        return ['ltr', 'rtl'].map((dir) => {
          root.dir = dir
          const { left, right } = node.getBoundingClientRect()
          const { bottom } = node.querySelector('.dialog-body')!.getBoundingClientRect()
          return { dir: getComputedStyle(node).direction, left, right: innerWidth - right, clear: innerHeight - bottom }
        })
      })
      await page.keyboard.press('Escape')
      await expect(page.getByTestId('sheet')).toHaveCount(0)
      for (const { clear } of bounds) expect(clear).toBeGreaterThanOrEqual(21 - 0.5)
      const margins = bounds.map(({ dir, left, right }) => [dir, Math.round(left - 52), Math.round(right - 4)])
      expect(margins, 'physical margins inside the safe area').toEqual([['ltr', 16, 16], ['rtl', 16, 16]])
    })
  }

  for (const reducedMotion of ['reduce', 'no-preference'] as const) {
    test(`Start stays reachable after a drag and a quick reopen on ${surface} with motion ${reducedMotion}`, async ({ page }) => {
      const now = Date.now()
      await page.clock.install({ time: new Date(now - 60_000) })
      await page.clock.pauseAt(new Date(now))
      await page.emulateMedia({ reducedMotion })
      await page.setViewportSize({ width: 412, height: 842 })
      await page.goto(`/harness.html?surface=${surface}&tab=sessions`)
      const opener = page.getByTestId('new-session-control')
      const sheet = page.getByRole('dialog', { name: 'New session' })
      const dismiss = sheet.getByRole('button', { name: 'Close new session' })
      await opener.click()
      await expect(sheet).toHaveAttribute('data-presentation', 'arriving')
      await page.clock.runFor(96)
      if (reducedMotion === 'reduce') expect(await offset(sheet)).toBe(0)
      else expect(await offset(sheet)).toBeGreaterThan(1)
      await page.clock.runFor(1100)
      await expect(dismiss).toBeFocused()
      await checkStart(sheet, surface)

      const grip = await page.getByTestId('sheet-grip').boundingBox()
      if (!grip) throw new Error('missing grip')
      const x = grip.x + grip.width / 2
      const y = grip.y + grip.height / 2
      await page.mouse.move(x, y)
      await page.mouse.down()
      await page.mouse.move(x, y + 24)
      expect(await offset(sheet)).toBeCloseTo(24, 0)
      await page.mouse.move(x, y)
      await page.mouse.up()
      await page.clock.runFor(1100)
      await checkStart(sheet, surface)

      await page.keyboard.press('Escape')
      await expect(page.getByTestId('sheet')).toHaveAttribute('data-presentation', 'leaving')
      await page.clock.runFor(1100)
      await expect(page.getByTestId('sheet')).toHaveCount(0)
      await expect(opener).toBeFocused()
      await page.keyboard.press('Enter')
      await expect(sheet).toHaveAttribute('data-presentation', 'arriving')
      await page.clock.runFor(1100)
      await expect(dismiss).toBeFocused()
      await checkStart(sheet, surface)
      await page.keyboard.press('Shift+Tab')
      await expect(sheet.getByRole('button', { name: 'Start', exact: true })).toBeFocused()
      await page.screenshot({ path: screenshotPath(`sheet-start-${surface}-${reducedMotion}-${test.info().project.name}`) })
      expect(await page.evaluate(() => window.krTestHost?.sessionCreates)).toEqual([])
    })
  }
}
