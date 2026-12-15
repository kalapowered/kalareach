import { expect, test, type Locator, type Page } from './page-errors'

import { screenshotPath } from './evidence'
import { androidWindow, keyboard } from './keyboard'
import { LARGEST, withSystemTextScale } from './phone-sizes'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

async function pinch(terminal: Locator, chromium: boolean): Promise<void> {
  const box = await terminal.boundingBox()
  if (!box) throw new Error('No terminal to zoom')
  const x = box.x + box.width / 2
  const y = box.y + box.height / 2
  if (chromium) {
    const page = terminal.page()
    const client = await page.context().newCDPSession(page)
    const pair = (radius: number) => [-1, 1].map((side, id) => ({ id, x: x + side * radius, y }))
    await client.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: pair(40) })
    await client.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: pair(80) })
    await expect.poll(() => terminal.evaluate((node) => (node.firstElementChild as HTMLElement).style.transform))
      .toBe('scale(2)')
    await client.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] })
    await client.detach()
    return
  }

  // WebKit's driver has no two-finger gesture. Only the synthetic pointers lack native capture.
  await terminal.evaluate((node, centre) => {
    const finger = (type: string, pointerId: number, offset: number) => {
      node.dispatchEvent(new PointerEvent(type, {
        pointerType: 'touch', pointerId, clientX: centre.x + offset, clientY: centre.y, bubbles: true
      }))
    }
    Object.defineProperty(node, 'setPointerCapture', { configurable: true, value: () => undefined })
    try {
      finger('pointerdown', 1, -40)
      finger('pointerdown', 2, 40)
      finger('pointermove', 1, -80)
      finger('pointermove', 2, 80)
      finger('pointerup', 2, 80)
      finger('pointerup', 1, -80)
    } finally {
      Reflect.deleteProperty(node, 'setPointerCapture')
    }
  }, { x, y })
}

// Start inside the visible terminal. Pointer capture lets the drag finish outside a one-row window.
async function move(terminal: Locator, down: 1 | -1): Promise<void> {
  const point = await terminal.evaluate((node) => {
    const grid = node.querySelector('.m-terminal-grid')
    if (!grid) throw new Error('No grid')
    const box = node.getBoundingClientRect()
    const x = box.left + box.width / 2
    const y = box.top + box.height / 2
    if (!node.contains(document.elementFromPoint(x, y))) throw new Error('The terminal is covered')
    return { x, y, pitch: parseFloat(getComputedStyle(grid).lineHeight) }
  })
  const mouse = terminal.page().mouse
  await mouse.move(point.x, point.y)
  await mouse.down()
  await mouse.move(point.x, point.y - down * point.pitch, { steps: 4 })
  await mouse.up()
  await expect(terminal).toHaveAttribute('aria-busy', 'false')
}

function snapshot(page: Page) {
  return page.evaluate(() => {
    const view = window.krTestHost?.terminalViews.at(-1)
    const grid = document.querySelector('.m-terminal-grid')
    if (!view || !grid) throw new Error('No open terminal')
    const style = getComputedStyle(grid)
    const available = (grid.closest('.m-terminal')?.clientHeight ?? 0)
      - parseFloat(style.paddingTop) - parseFloat(style.paddingBottom)
    return {
      available, pitch: parseFloat(style.lineHeight), reported: view.grids.at(-1),
      drawn: grid.querySelectorAll('[data-testid="mobile-terminal-line"]').length,
      moves: view.moves, inputs: view.inputs.map((input) => input.kind)
    }
  })
}

// Only the text changes. The host still supplies the window, the cursor and the settled moves.
async function repaint(page: Page, rows: number, row: 6 | 8): Promise<void> {
  const clock = row === 8 ? rows - 1 : 0
  await page.evaluate(({ first, rows, clock }) => {
    const rendition = {
      background: 'default', foreground: 'default', blink: 'none', underline: 'none',
      underline_colour: 'default', vertical_align: 'baseline', bold: false, faint: false,
      invisible: false, italic: false, overline: false, reverse: false, strikethrough: false
    } as const
    window.krTestHost?.terminalViews.at(-1)?.show({
      lines: Array.from({ length: rows }, (_, index) => ({
        row: String(100 + first + index), soft_wrapped: false, truncated: false,
        pieces: index === clock ? [{ column: 0, cells: 7, text: '$ 12:30', rendition, hyperlink: null }] : []
      }))
    })
  }, { first: row - clock, rows, clock })
  const line = page.getByTestId('mobile-terminal-line').nth(clock)
  await expect(line).toHaveText('$ 12:30')
  const visible = await line.locator('[data-cells]').evaluate((piece) => {
    const box = piece.getBoundingClientRect()
    const y = box.top + box.height / 2
    return y < (window.visualViewport?.height ?? 0) &&
      [box.left + 2, box.right - 2].every((x) => piece.contains(document.elementFromPoint(x, y)))
  })
  expect(visible, 'both ends of the updated line are visible above the keyboard').toBe(true)
}

test.use({ hasTouch: true, reducedMotion: 'reduce' })

for (const surface of ['ios', 'android'] as const) {
  for (const height of [568, 720]) {
    const size = `${surface} at 320x${height}`
    test(`manual scroll reaches the last zoomed row and survives a repaint on ${size}`, async ({ page, browserName }) => {
      await withSystemTextScale(page, LARGEST)
      await page.setViewportSize({ width: 320, height })
      await page.goto(`/harness.html?surface=${surface}&session=${SESSION}`)
      const tab = page.getByRole('tab', { name: 'Terminal' })
      await expect(tab).toBeVisible()
      // In this program a drag moves the window even with the program keyboard up.
      await page.evaluate(() => window.krTestHost?.terminalWheel('unreported'))
      await tab.tap()
      const terminal = page.getByTestId('mobile-terminal')
      const lines = terminal.getByTestId('mobile-terminal-line')
      const live = page.getByRole('button', { name: 'Back to the live screen' })
      const field = page.getByLabel('Type to the program')
      await expect(lines.first()).toContainText('$ cargo')
      await page.getByRole('switch', { name: 'Take control' }).tap()
      await field.focus()
      if (surface === 'android') await androidWindow(page, height - 260, true)
      else await keyboard(page, 260)
      await expect(page.locator('.m-session')).toHaveAttribute('data-typing', 'program')
      await expect(terminal).toHaveAttribute('aria-busy', 'false')
      await expect(terminal.locator('.m-terminal-grid')).toHaveCSS('font-size', '26px')
      const original = await snapshot(page)
      await pinch(terminal, browserName === 'chromium')
      await expect(terminal.locator('.m-terminal-grid')).toHaveCSS('font-size', '52px')
      await expect.poll(async () => {
        const { reported, drawn } = await snapshot(page)
        return reported && reported.columns !== original.reported?.columns && drawn === Math.min(8, reported.rows)
      }).toBe(true)

      // Live returns from history to the first live line. Only the user's drags move farther down.
      await move(terminal, -1)
      await expect(lines.first()).toContainText('$ echo')
      const history = await snapshot(page)
      await live.click()
      await expect(live).toHaveCount(0)
      await expect(lines.first()).toContainText('$ cargo')
      const start = await snapshot(page)
      expect(start.moves.slice(history.moves.length)).toEqual([{ number: history.moves.length + 1, live: true }])
      await expect(field).toBeFocused()
      await move(terminal, 1)
      const moved = await snapshot(page)
      console.log('MANUAL ' + JSON.stringify({ surface, height, browserName, ...moved }))
      expect(moved.inputs).toEqual(['take'])
      await expect(field).toBeFocused()
      expect(moved.moves.slice(start.moves.length), 'first drag down after Live').toEqual([
        { number: start.moves.length + 1, across: 0, down: 1 }
      ])
      await expect(lines.first()).toContainText('Com')
      expect(moved.drawn).toBe(moved.reported?.rows)
      expect(moved.drawn).toBeGreaterThan(0)
      expect(moved.drawn).toBeLessThan(3)

      // The main session has eight rows. The prompt on row six has two blank rows below it.
      for (let step = 1; step < 8 - moved.drawn; step++) await move(terminal, 1)
      const more = page.getByRole('button', { name: 'More keys and options' })
      await more.click()
      await expect(page.getByTestId('terminal-position')).toContainText(`lines ${9 - moved.drawn}–8 of`)
      await more.click()
      await expect(more).toHaveAttribute('aria-expanded', 'false')
      await repaint(page, moved.drawn, 8)
      await page.screenshot({ path: screenshotPath(`last-${surface}-${height}-${browserName}`) })

      // Scroll back to the prompt. A clock update and the next ordinary frame keep that place.
      for (let step = 0; step < 3 - moved.drawn; step++) await move(terminal, -1)
      await expect(lines.first()).toHaveText('$')
      const before = await snapshot(page)
      await repaint(page, moved.drawn, 6)
      await page.evaluate(() => window.krTestHost?.terminalViews.at(-1)?.show())
      await expect(lines.first()).toHaveText('$')
      await expect(terminal).toHaveAttribute('aria-busy', 'false')
      await expect(field).toBeFocused()
      await expect(page.locator('.m-session')).toHaveAttribute('data-typing', 'program')
      const after = await snapshot(page)
      expect(after.moves).toEqual(before.moves)
      expect(after.inputs).toEqual(['take'])
      await page.screenshot({ path: screenshotPath(`manual-${surface}-${height}-${browserName}`) })
    })
  }
}
