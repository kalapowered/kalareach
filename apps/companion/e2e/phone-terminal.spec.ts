/**
 * The terminal view of the session screen on a phone: what the program's screen shows and where.
 * Chromium and WebKit, with the stand-in host's terminal; waits are by condition, the focus is set
 * by script where a case needs it (a press does not give a button the focus in WebKit), and a place is
 * read after the layout and the frame the host returned have settled.
 */

import { expect, test, type Page } from './page-errors'

import { keyboard, expectKeyboardDown } from './keyboard'
import { SCREENS } from './phone-sizes'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** Opens the session on its terminal and waits for the program's first line. */
async function openTerminal(page: Page, width: number, height: number): Promise<void> {
  await page.setViewportSize({ width, height })
  await page.goto(`/harness.html?surface=ios&session=${SESSION}`)
  await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
  await expect(page.getByTestId('mobile-terminal-line').first()).toBeVisible()
}

/** Has the stand-in host's view publish its frame again with `cursor` in it. */
async function placeCursor(
  page: Page,
  cursor: { column: number; line: number; visible: boolean; style: number }
): Promise<void> {
  await page.evaluate((placed) => {
    window.krTestHost?.terminalViews.at(-1)?.show({ cursor: placed })
  }, cursor)
}

/** What a person sees of the cursor: its cell in the grid and whether it lies inside the surface and above the keyboard. */
function seeCursor(page: Page) {
  return page.evaluate(() => {
    const cursor = document.querySelector('[data-testid="terminal-cursor"]')
    const surface = document.querySelector('[data-testid="mobile-terminal"]')
    const grid = document.querySelector('.m-terminal-grid')
    if (cursor === null || surface === null || grid === null) return null
    const box = cursor.getBoundingClientRect()
    const frame = surface.getBoundingClientRect()
    const style = getComputedStyle(grid)
    const viewport = window.visualViewport
    const bottom = viewport === null ? window.innerHeight : viewport.offsetTop + viewport.height
    return {
      line: cursor.getAttribute('data-line'),
      column: cursor.getAttribute('data-column'),
      shape: cursor.getAttribute('data-shape'),
      width: box.width,
      height: box.height,
      // From the grid's first cell, in pixels.
      across: box.left - grid.getBoundingClientRect().left - parseFloat(style.paddingLeft),
      down: box.top - grid.getBoundingClientRect().top - parseFloat(style.paddingTop),
      inSurface: box.top >= frame.top - 0.5 && box.bottom <= frame.bottom + 0.5 && box.left >= frame.left - 0.5 && box.right <= frame.right + 0.5,
      aboveKeyboard: box.bottom <= bottom + 0.5
    }
  })
}

test.describe('the cursor', () => {
  test('is drawn on the cell the frame names, in the frame’s own shape', async ({ page }) => {
    await openTerminal(page, 390, 844)
    await placeCursor(page, { column: 3, line: 1, visible: true, style: 3 })
    const cursor = page.getByTestId('terminal-cursor')
    await expect(cursor).toHaveCount(1)
    await expect(cursor).toHaveAttribute('data-shape', 'underline')
    const seen = await seeCursor(page)
    expect(seen?.line).toBe('1')
    expect(seen?.column).toBe('3')
    // Three columns across and one line down, of the cell the grid is measured in.
    const cell = await page.evaluate(() => {
      const grid = document.querySelector('.m-terminal-grid')
      const probe = grid?.firstElementChild
      const pitch = grid === null ? 0 : parseFloat(getComputedStyle(grid).lineHeight)
      return { width: (probe?.getBoundingClientRect().width ?? 0) / 10, pitch }
    })
    expect(Math.abs((seen?.across ?? 0) - 3 * cell.width)).toBeLessThan(1)
    expect(Math.abs((seen?.down ?? 0) - cell.pitch)).toBeLessThan(1)
    expect(Math.abs((seen?.height ?? 0) - cell.pitch)).toBeLessThan(1)
    await placeCursor(page, { column: 3, line: 1, visible: true, style: 5 })
    await expect(cursor).toHaveAttribute('data-shape', 'bar')
    await placeCursor(page, { column: 3, line: 1, visible: true, style: 1 })
    await expect(cursor).toHaveAttribute('data-shape', 'block')
  })

  test('is not drawn where the frame hides it or places it outside its window', async ({ page }) => {
    await openTerminal(page, 390, 844)
    await placeCursor(page, { column: 3, line: 1, visible: true, style: 1 })
    await expect(page.getByTestId('terminal-cursor')).toHaveCount(1)
    await placeCursor(page, { column: 3, line: 1, visible: false, style: 1 })
    await expect(page.getByTestId('terminal-cursor')).toHaveCount(0)
    await placeCursor(page, { column: 3, line: 500, visible: true, style: 1 })
    await expect(page.getByTestId('terminal-cursor')).toHaveCount(0)
    await placeCursor(page, { column: 500, line: 1, visible: true, style: 1 })
    await expect(page.getByTestId('terminal-cursor')).toHaveCount(0)
  })

  for (const screen of SCREENS) {
    test(`stays in view above a keyboard and when the phone is turned, ${screen.name}`, async ({ page }) => {
      await openTerminal(page, screen.width, screen.height)
      await placeCursor(page, { column: 2, line: 1, visible: true, style: 1 })
      await expect.poll(() => seeCursor(page).then((seen) => seen?.inSurface), { message: 'the cursor lies in the surface' }).toBe(true)

      // A keyboard stands only for a text field: the program's field has the focus once the person has taken control.
      await page.getByRole('switch', { name: 'Take control' }).click()
      await expect(page.getByRole('switch', { name: 'Take control', checked: true })).toBeVisible()
      await page.getByLabel('Type to the program').focus()
      await expect(page.getByLabel('Type to the program')).toBeFocused()
      await keyboard(page, 260)
      await expect
        .poll(() => seeCursor(page).then((seen) => (seen === null ? null : seen.inSurface && seen.aboveKeyboard)), {
          message: 'the cursor lies in the surface above the keyboard'
        })
        .toBe(true)
      await keyboard(page, 0)
      await expectKeyboardDown(page, 'the keyboard goes')

      // The phone on its side.
      await page.setViewportSize({ width: screen.height, height: screen.width })
      await expect.poll(() => seeCursor(page).then((seen) => seen?.inSurface), { message: 'the cursor lies in the surface on its side' }).toBe(true)
    })
  }
})
