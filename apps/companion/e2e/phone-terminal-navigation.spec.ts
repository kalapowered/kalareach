import { platform } from 'node:os'

import { expect, test, type Locator, type Page } from './page-errors'

import { screenshotPath } from './evidence'
import { androidWindow, keyboard } from './keyboard'
import { LARGEST, TARGET, withSystemTextScale } from './phone-sizes'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

// On macOS the measurement below is relaxed in three places: for the system font's tips beyond its
// em, and for the page's paint over and around the surface's first rows. On every other platform
// every row and every pixel must be equal, as the terminal draws them.
const mac = platform() === 'darwin'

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
async function repaint(page: Page, rows: number, row: 6 | 8, text: string): Promise<void> {
  const offset = row === 8 ? rows - 1 : 0
  await page.evaluate(({ first, rows, offset, text }) => {
    const rendition = {
      background: 'default', foreground: 'default', blink: 'none', underline: 'none',
      underline_colour: 'default', vertical_align: 'baseline', bold: false, faint: false,
      invisible: false, italic: false, overline: false, reverse: false, strikethrough: false
    } as const
    window.krTestHost?.terminalViews.at(-1)?.show({
      lines: Array.from({ length: rows }, (_, index) => ({
        row: String(100 + first + index), soft_wrapped: false, truncated: false,
        pieces: index === offset ? [{ column: 0, cells: text.length, text, rendition, hyperlink: null }] : []
      }))
    })
  }, { first: row - offset, rows, offset, text })
  const line = page.getByTestId('mobile-terminal-line').nth(offset)
  await expect(line).toHaveText(text)
  const visible = await line.locator('[data-cells]').evaluate((piece) => {
    const box = piece.getBoundingClientRect()
    const y = box.top + box.height / 2
    return y < (window.visualViewport?.height ?? 0) &&
      [box.left + 2, box.right - 2].every((x) => piece.contains(document.elementFromPoint(x, y)))
  })
  expect(visible, 'both ends of the updated line are visible above the keyboard').toBe(true)
}

test.use({ hasTouch: true, reducedMotion: 'reduce' })

async function openSession(page: Page, surface: 'ios' | 'android', height: number): Promise<void> {
  await page.setViewportSize({ width: 320, height })
  await page.goto(`/harness.html?surface=${surface}&session=${SESSION}`)
}

async function takeTerminal(page: Page, surface: 'ios' | 'android', height: number, inset: number) {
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
  const take = page.getByRole('switch', { name: 'Take control' })
  await take.tap()
  await expect(take).toBeChecked()
  if (inset > 0) {
    await field.focus()
    if (surface === 'android') await androidWindow(page, height - inset, true)
    else await keyboard(page, inset)
    await expect(page.locator('.m-session')).toHaveAttribute('data-typing', 'program')
  }
  await expect(terminal).toHaveAttribute('aria-busy', 'false')
  await expect(terminal.locator('.m-terminal-grid')).toHaveCSS('font-size', '26px')
  return { terminal, lines, live, field }
}

async function openZoomed(page: Page, surface: 'ios' | 'android', height: number, chromium: boolean) {
  await openSession(page, surface, height)
  return zoomTerminal(page, surface, height, chromium)
}

async function zoomTerminal(page: Page, surface: 'ios' | 'android', height: number, chromium: boolean) {
  const view = await takeTerminal(page, surface, height, 260)
  const { terminal } = view
  const original = await snapshot(page)
  await pinch(terminal, chromium)
  await expect(terminal.locator('.m-terminal-grid')).toHaveCSS('font-size', '52px')
  await expect.poll(async () => {
    const { reported, drawn } = await snapshot(page)
    return reported && reported.columns !== original.reported?.columns && drawn === Math.min(8, reported.rows)
  }).toBe(true)
  return view
}

// Compare the paint from this browser at each height. A DOM box can extend below the
// terminal, and a text run can clip its own descenders even when the entire box fits.
// On macOS the clip is cut to whole CSS pixels, so where the surface sits on a fraction it takes
// in a row of the surface's border, and the sticky switch can draw the page's colour over the
// first css pixel of the row's empty top. Neither is the row's ink: the device rows outside
// the surface's padding box, which the page snaps to whole device pixels, are dropped, and
// a pixel counts as ink only if it is the text colour over the surface colour (one brighter
// than the text colour is the page). Elsewhere every row of the clip stays, and a pixel is ink
// when it is nearer to the text colour than to the surface colour.
async function ink(item: Locator, name: string) {
  const { clip, inside, font, content, foreground, background, pitch } = await item.evaluate(async (node) => {
    await document.fonts.ready
    const surface = node.closest('.m-terminal')
    const grid = node.closest('.m-terminal-grid')
    if (!surface || !grid) throw new Error('Missing terminal grid')
    const rect = node.getBoundingClientRect()
    const frame = surface.getBoundingClientRect()
    const style = getComputedStyle(node)
    const rgb = (colour: string) => (colour.match(/\d+/g) ?? []).slice(0, 3).map(Number)
    const x = Math.floor(rect.left)
    const y = Math.floor(Math.max(rect.top, frame.top + surface.clientTop))
    const bottom = Math.min(rect.bottom, frame.top + surface.clientTop + surface.clientHeight)
    const density = window.devicePixelRatio
    const edges = getComputedStyle(surface)
    const first = Math.round((frame.top + parseFloat(edges.borderTopWidth)) * density) - y * density
    const last = Math.round((frame.bottom - parseFloat(edges.borderBottomWidth)) * density) - y * density
    return {
      clip: { x, y, width: Math.ceil(rect.right) - x, height: Math.ceil(bottom) - y },
      inside: { first: Math.max(0, first), last: Math.max(0, last) },
      font: [style.fontFamily, style.fontSize, style.fontWeight, style.fontStyle, style.letterSpacing],
      content: node.textContent,
      foreground: rgb(node.hasAttribute('data-cells') ? style.color : style.borderTopColor),
      background: rgb(getComputedStyle(surface).backgroundColor),
      pitch: parseFloat(getComputedStyle(grid).lineHeight)
    }
  })
  expect(foreground).toHaveLength(3)
  expect(background).toHaveLength(3)
  expect(foreground).not.toEqual(background)
  const page = item.page()
  const png = (await page.screenshot({ clip, path: screenshotPath(name) })) as unknown as Uint8Array
  const { rows, scale } = await page.evaluate(async ({ bytes, foreground, background, inside, relaxed }) => {
    const image = await createImageBitmap(new Blob([new Uint8Array(bytes)], { type: 'image/png' }))
    const canvas = document.createElement('canvas')
    canvas.width = image.width
    canvas.height = image.height
    const context = canvas.getContext('2d')
    if (!context) throw new Error('Cannot read terminal pixels')
    context.drawImage(image, 0, 0)
    image.close()
    const rgba = context.getImageData(0, 0, canvas.width, canvas.height).data
    const distance = (at: number, rgb: number[]) => rgb.reduce((sum, c, i) => sum + (rgba[at + i] - c) ** 2, 0)
    // How far along the way from the surface colour to the text colour a pixel lies: 1 is the text colour.
    const span = foreground.reduce((sum, c, i) => sum + (c - background[i]) ** 2, 0)
    const along = (at: number) =>
      foreground.reduce((sum, c, i) => sum + (rgba[at + i] - background[i]) * (c - background[i]), 0) / span
    const rows: string[] = []
    for (let y = 0; y < canvas.height; y++) {
      let row = ''
      for (let x = 0; x < canvas.width; x++) {
        const at = 4 * (y * canvas.width + x)
        row += distance(at, foreground) < distance(at, background) && (!relaxed || along(at) <= 1.1) ? '#' : ' '
      }
      rows.push(row)
    }
    // Remove only the empty margins. Keep every pixel between the first and last ink.
    const inner = relaxed ? rows.slice(inside.first, inside.last) : rows
    const first = inner.findIndex(row => row.includes('#'))
    const last = inner.findLastIndex(row => row.includes('#'))
    return { rows: inner.slice(first, last + 1), scale: window.devicePixelRatio }
  }, { bytes: Array.from(png), foreground, background, inside, relaxed: mac })
  expect(rows.length).toBeGreaterThan(0)
  return { rows, scale, pitch, font, content }
}

// Use the fractional inner edges of every clipping box. A whole-pixel clientHeight
// can discard part of the last row even when the element ends exactly at that edge.
function fullyExposed(element: Element): boolean {
  const box = element.getBoundingClientRect()
  const viewport = window.visualViewport
  if (!viewport || box.width <= 0 || box.height <= 0) return false
  let left = viewport.offsetLeft
  let top = viewport.offsetTop
  let right = left + viewport.width
  let bottom = top + viewport.height
  for (let node = element.parentElement; node; node = node.parentElement) {
    const style = getComputedStyle(node)
    const bounds = node.getBoundingClientRect()
    if (style.overflowX !== 'visible') {
      left = Math.max(left, bounds.left + parseFloat(style.borderLeftWidth))
      right = Math.min(right, bounds.right - parseFloat(style.borderRightWidth))
    }
    if (style.overflowY !== 'visible') {
      top = Math.max(top, bounds.top + parseFloat(style.borderTopWidth))
      bottom = Math.min(bottom, bounds.bottom - parseFloat(style.borderBottomWidth))
    }
  }
  if (!(box.left >= left && box.right <= right && box.top >= top && box.bottom <= bottom)) return false
  const x = Math.round(box.left + box.width / 2)
  const y = Math.round(box.top + box.height / 2)
  for (let row = Math.ceil(box.top); row < box.bottom; row++) {
    if (!element.contains(document.elementFromPoint(x, row))) return false
  }
  for (let col = Math.ceil(box.left); col < box.right; col++) {
    if (!element.contains(document.elementFromPoint(col, y))) return false
  }
  return true
}

// With little room the row's cell is one em tall and cuts what it holds at its edges. A font
// can draw a few rows beyond its em: at 52 px SF Mono's j dot starts above the cell, the foot
// of its pipe ends below it (under the surface's focus ring as well), and in Chromium the
// pipe's top starts above it. Those tips may go, from the two ends only, by two rules. The
// bottom end, where the descenders are, loses at most what the font draws beyond the em. The
// top end may lose one row more, because the cell's edge snaps to the device grid. In all, no
// more than that beyond plus one. Every other row stays exact, the descenders of g, j, p, q, y
// and _ with them, and a font whose ink fits the em keeps all of its rows. Only macOS asks for
// this: elsewhere the rows must equal `whole`. Returns the rows of `whole` that `rows` must equal.
function withoutTips(whole: string[], rows: string[], em: number): string[] {
  const beyond = whole.length - em
  const lost = whole.length - rows.length
  if (beyond <= 0 || lost <= 0 || lost > beyond + 1) return whole
  for (let top = Math.max(0, lost - beyond); top <= lost; top++) {
    const kept = whole.slice(top, whole.length - (lost - top))
    if (kept.every((row, index) => row === rows[index])) return kept
  }
  return whole
}

for (const surface of ['ios', 'android'] as const) {
  for (const [height, inset] of [[480, 0], [568, 284]] as const) {
    test(`Live keeps its full tap area on ${surface} at 320x${height} with keyboard inset ${inset}`, async ({ page }) => {
      await withSystemTextScale(page, LARGEST)
      await openSession(page, surface, height)
      const { terminal, lines, live, field } = await takeTerminal(page, surface, height, inset)
      await expect(lines).toHaveCount(1)
      await move(terminal, -1)
      await expect(lines.first()).toContainText('$ echo')
      await expect(live).toHaveText('Live')

      // The sticky switch can cover the top of the terminal even when the button fits its own box.
      const tap = await live.evaluate(button => {
        const box = button.getBoundingClientRect()
        const bar = document.querySelector('.ms-switch')
        const viewport = window.visualViewport
        if (!bar || !viewport) throw new Error('Missing switch or visual viewport')
        const top = Math.max(box.top, bar.getBoundingClientRect().bottom)
        const bottom = Math.min(box.bottom, viewport.offsetTop + viewport.height)
        const x = Math.round(box.left + box.width / 2)
        const y = Math.round(box.top + box.height / 2)
        const hit = (px: number, py: number) => button.contains(document.elementFromPoint(px, py))
        const hits = hit(x, y) && hit(x, Math.ceil(top)) && hit(x, Math.floor(bottom) - 1) &&
          hit(Math.ceil(box.left), y) && hit(Math.floor(box.right) - 1, y)
        const clear = top === box.top && bottom === box.bottom
        return { x, y, width: box.width, visible: bottom - top, viewport: viewport.height, clear, hits }
      })
      expect(tap.viewport).toBe(height - inset)
      expect(tap.visible, 'Live exposes its full target below the switch').toBeGreaterThanOrEqual(TARGET[surface])
      expect(tap.width).toBeGreaterThanOrEqual(TARGET[surface])
      await expect(live).toBeVisible()
      expect(await live.evaluate(fullyExposed), 'Live is entirely inside every clip and reachable on both axes').toBe(true)
      expect(tap.clear && tap.hits).toBe(true)
      const before = await snapshot(page)
      await page.touchscreen.tap(tap.x, tap.y)
      await expect(live).toHaveCount(0)
      await expect(lines.first()).toContainText('$ cargo')
      const after = await snapshot(page)
      expect(after.moves.slice(before.moves.length)).toEqual([{ number: before.moves.length + 1, live: true }])
      expect(after.inputs).toEqual(['take'])
      if (inset > 0) await expect(field).toBeFocused()
    })
  }

  test(`View keeps the first zoomed row whole on ${surface} at 320x480`, async ({ page, browserName }) => {
    await withSystemTextScale(page, LARGEST)
    await openSession(page, surface, 720)
    await page.getByRole('tab', { name: 'Terminal' }).tap()
    const terminal = page.getByTestId('mobile-terminal')
    const lines = terminal.getByTestId('mobile-terminal-line')
    const row = lines.first().locator('[data-cells]')
    await expect(row).toContainText('$ cargo')
    await pinch(terminal, browserName === 'chromium')
    await expect(row).toHaveCSS('font-size', '52px')
    await expect(row).toHaveText('$ cargo')
    const reference = await ink(row, `view-row-${surface}-720-${browserName}`)

    await page.setViewportSize({ width: 320, height: 480 })
    await expect(lines).toHaveCount(1)
    await expect(row).toHaveText('$ cargo')
    await expect(terminal).toHaveAttribute('data-mode', 'view')
    const short = await ink(row, `view-row-${surface}-480-${browserName}`)
    expect(await snapshot(page)).toMatchObject({ moves: [], inputs: [] })
    expect(short.font).toEqual(reference.font)
    expect(short.scale).toBe(reference.scale)
    expect.soft(await row.evaluate(fullyExposed), 'View exposes the entire first row').toBe(true)
    expect(short.rows, 'View preserves every pixel of the first row').toEqual(reference.rows)
  })

  test(`Live restores the whole first zoomed row on ${surface} at 320x480`, async ({ page, browserName }) => {
    await withSystemTextScale(page, LARGEST)
    await openSession(page, surface, 720)
    const { terminal, lines, live } = await takeTerminal(page, surface, 720, 0)
    await pinch(terminal, browserName === 'chromium')
    const row = lines.first().locator('[data-cells]')
    await expect(row).toHaveCSS('font-size', '52px')
    await expect(row).toHaveText('$ cargo')
    const reference = await ink(row, `live-row-${surface}-720-${browserName}`)

    // The host returns to its first live line. Its cursor is on a later line.
    await move(terminal, -1)
    await page.setViewportSize({ width: 320, height: 480 })
    await expect(lines).toHaveCount(1)
    await expect(row).toContainText('$ echo')
    await live.focus()
    await expect(live).toBeFocused()
    await page.keyboard.press('Enter')
    await expect(live).toHaveCount(0)
    await expect(terminal).toHaveAttribute('aria-busy', 'false')
    await expect(row).toHaveText('$ cargo')
    const returned = await ink(row, `live-row-${surface}-480-${browserName}`)
    expect(returned.font).toEqual(reference.font)
    expect.soft(await row.evaluate(fullyExposed), 'Live exposes the entire first row').toBe(true)
    expect(returned.rows, 'Live restores every pixel of the first row').toEqual(reference.rows)
  })

  test(`the enlarged terminal preserves descenders and the whole cursor above the keyboard on ${surface}`, async ({
    page, browserName
  }) => {
    await withSystemTextScale(page, LARGEST)
    const capture = async (height: 556 | 568 | 720) => {
      const { terminal, lines, field } = await openZoomed(page, surface, height, browserName === 'chromium')
      const suffix = `${surface}-${height}-${browserName}`
      const rows = await lines.count()
      expect(rows).toBe(height === 720 ? 2 : 1)
      for (let step = 0; step < 5; step++) await move(terminal, 1)
      await expect(lines.first()).toHaveText('$')
      const cursor = terminal.getByTestId('terminal-cursor')
      await expect(cursor).toHaveAttribute('data-line', '0')
      await expect(cursor).toHaveAttribute('data-shape', 'block')
      const outline = await ink(cursor, 'terminal-outline-' + suffix)
      for (let step = 5; step < 8 - rows; step++) await move(terminal, 1)
      await repaint(page, rows, 8, 'gjpqy_|')
      const text = await ink(lines.last().locator('[data-cells]'), 'terminal-ink-' + suffix)
      await expect(field).toBeFocused()
      expect((await snapshot(page)).inputs).toEqual(['take'])
      return { height, outline, text }
    }

    const tall = await capture(720)
    // At 556 the keyboard leaves less than one enlarged row unless the gap below it shrinks.
    const compact = [await capture(568), await capture(556)]
    for (const { height, text } of compact) {
      expect(text.content).toBe('gjpqy_|')
      expect(text.content).toBe(tall.text.content)
      expect(text.font).toEqual(tall.text.font)
      expect(text.font[1]).toBe('52px')
      expect(text.scale).toBe(tall.text.scale)
      const em = Math.round(parseFloat(text.font[1]) * text.scale)
      const expected = mac ? withoutTips(tall.text.rows, text.rows, em) : tall.text.rows
      expect.soft(text.rows, `the last row keeps every descender pixel (320x${height})`).toEqual(expected)
    }
    for (const { height, outline } of [tall, ...compact]) {
      const { rows, pitch, scale } = outline
      const left = rows[0].indexOf('#')
      const right = rows[0].lastIndexOf('#')
      const whole = Math.abs(rows.length / scale - pitch) < 1 &&
        right > left && !rows[0].slice(left, right + 1).includes(' ') &&
        rows.at(-1) === rows[0] && rows.every(row => row[left] === '#' && row[right] === '#')
      expect.soft(whole, `the cursor shows all four edges at the full row height (320x${height})`).toBe(true)
    }
  })

  for (const height of [568, 720]) {
    const size = `${surface} at 320x${height}`
    test(`manual scroll reaches the last zoomed row and survives a repaint on ${size}`, async ({ page, browserName }) => {
      await withSystemTextScale(page, LARGEST)
      const { terminal, lines, live, field } = await openZoomed(page, surface, height, browserName === 'chromium')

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
      await repaint(page, moved.drawn, 8, '$ 12:30')
      await page.screenshot({ path: screenshotPath(`last-${surface}-${height}-${browserName}`) })

      // Scroll back to the prompt. A clock update and the next ordinary frame keep that place.
      for (let step = 0; step < 3 - moved.drawn; step++) await move(terminal, -1)
      await expect(lines.first()).toHaveText('$')
      const before = await snapshot(page)
      await repaint(page, moved.drawn, 6, '$ 12:30')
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

async function pairedTerminal(page: Page, surface: 'ios' | 'android', browserName: string) {
  await withSystemTextScale(page, LARGEST)
  await page.setViewportSize({ width: 320, height: 568 })
  await page.goto(`/harness.html?surface=${surface}&tab=attention`)
  await page.waitForSelector('.m-shell')
  await page.evaluate(() => {
    const host = window.krTestHost
    if (!host) throw new Error('Missing phone host')
    host.reachAsPhone({ host: 'Studio', rights: ['session.view', 'agent.prompt', 'terminal.input', 'session.close'] })
    host.setHostInUse({ kind: 'paired', reference: 'studio-reference', name: 'Studio' })
  })
  await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: /^Sessions/ }).click()
  await page.locator(`.pl-row[data-session="${SESSION}"]`).press('Enter')
  const draft = page.getByLabel('Message this session')
  await draft.fill('Keep this draft')
  await expect(draft).toBeFocused()
  await expect(draft).toHaveValue('Keep this draft')
  const opening = () => page.evaluate(id => window.krTestHost?.standings.tokenOf(id), SESSION)
  const token = await opening()
  expect(token).toBeTruthy()
  const { terminal, field, lines } = await zoomTerminal(page, surface, 568, browserName === 'chromium')
  const status = page.locator('.ms-thin[data-tier="unread"] [data-testid="terminal-status"]')
  const connection = () => page.evaluate(() => window.krTestHost?.connectionHistory().at(-1))
  const before = await connection()
  if (!before) throw new Error('Missing paired connection')
  expect(before).toMatchObject({ connected: true, paired: true })
  expect(before.rights).toContain('terminal.input')

  async function checkView() {
    await expect(page.getByTestId('attach-again')).toHaveCount(0)
    await expect(terminal).toHaveAttribute('data-mode', 'control')
    await expect(terminal).toHaveAttribute('data-zoomed', '')
    await expect(terminal.locator('.m-terminal-grid')).toHaveCSS('font-size', '52px')
    await expect(page.locator('.ms-keyrow button[data-key]')).toHaveCount(7)
    expect(await opening()).toBe(token)
    expect((await snapshot(page)).inputs).toEqual(['take'])
  }

  async function checkTyping() {
    await checkView()
    await expect(field).toHaveCount(1)
    await expect(field).toBeFocused()
    await expect(page.locator('.ms-keyrow button[data-key]:disabled')).toHaveCount(0)
    await expect(page.locator('.m-session')).toHaveAttribute('data-typing', 'program')
    await expect(terminal).toHaveAttribute('aria-busy', 'false')
    await expect(lines).toHaveCount(1)
    expect((await snapshot(page)).reported).toEqual({ columns: 7, rows: 1 })
  }

  async function returnToChat() {
    if (surface === 'android') await androidWindow(page, 568, false)
    else await keyboard(page, 0)
    await expect(page.locator('.m-session')).not.toHaveAttribute('data-keyboard', '')
    await expect(page.locator('.m-session > .ms-body')).toHaveCSS('margin-bottom', '0px')
    await expect(terminal).toHaveCSS('max-height', 'none')
    await page.getByRole('tab', { name: 'Chat' }).press('Enter')
    await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'semantic')
    await expect(draft).toHaveValue('Keep this draft')
    await draft.tap()
    await expect(draft).toBeFocused()
    await expect(draft).toBeInViewport()
    expect(await opening()).toBe(token)
    const result = await page.evaluate(() => {
      const host = window.krTestHost
      if (!host) throw new Error('Missing phone host')
      return {
        inputs: host.terminalViews.map(view => view.inputs.map(input => input.kind)),
        submissions: host.submissions, launches: host.launches.length
      }
    })
    expect(result.inputs).toHaveLength(1)
    expect([['take'], ['take', 'release']]).toContainEqual(result.inputs[0])
    expect(result.submissions).toBe(0)
    expect(result.launches).toBe(0)
  }

  await checkTyping()
  return { before, connection, terminal, field, status, checkView, checkTyping, returnToChat }
}

for (const surface of ['ios', 'android'] as const) {
  test(`keeps program focus and the draft when an unread reply leaves the phone connected on ${surface}`, async ({ page, browserName }) => {
    const { before, connection, status, checkTyping, returnToChat } = await pairedTerminal(page, surface, browserName)
    for (const fit of ['older', 'newer'] as const) {
      await page.evaluate(value => window.krTestHost?.setUnreadContact(value), fit)
      expect(await connection()).toMatchObject({
        connected: true, paired: true, rights: before.rights, link: before.link, contact: { state: 'unread', version_fit: fit }
      })
      await expect(status).toHaveCount(0)
      await checkTyping()
    }
    await page.screenshot({ path: screenshotPath(`terminal-unread-connected-${surface}-${browserName}`) })
    await page.evaluate(() => window.krTestHost?.setOpenUnread(null))
    expect(await connection()).toMatchObject({ connected: true, paired: true, rights: before.rights, link: before.link })
    await expect(status).toHaveCount(0)
    await checkTyping()
    await returnToChat()
  })

  test(`keeps focus on the pane after reconnecting until the user taps the terminal on ${surface}`, async ({ page, browserName }) => {
    const { before, connection, terminal, field, status, checkView, checkTyping, returnToChat } =
      await pairedTerminal(page, surface, browserName)
    const pane = page.locator('.m-session .ms-view')
    const disabled = page.locator('.ms-keyrow button[data-key]:disabled')
    for (const fit of ['older', 'newer'] as const) {
      await page.evaluate(versionFit => window.krTestHost?.setOpenUnread({ versionFit }), fit)
      expect(await connection()).toMatchObject({
        connected: false, paired: false, rights: null, link: before.link, contact: { state: 'unread', version_fit: fit }
      })
      await expect(status).toHaveText(fit === 'older' ? 'Studio needs a KalaReach update.' : 'Studio has a newer KalaReach than this app.')
      await expect(status).toBeInViewport()
      await expect(field).toHaveCount(0)
      await expect(page.locator('textarea[data-program-keyboard]')).toHaveCount(0)
      await expect(disabled).toHaveCount(7)
      await expect(pane).toBeFocused()
      if (surface === 'ios') await expect(page.locator('.m-session')).not.toHaveAttribute('data-keyboard', '')
      else await expect(page.locator('.m-session')).toHaveAttribute('data-keyboard', '')
      await checkView()
      await expect(pane).toBeFocused()
    }
    await page.screenshot({ path: screenshotPath(`terminal-unread-lost-${surface}-${browserName}`) })
    await page.evaluate(() => window.krTestHost?.setOpenUnread(null))
    await expect(status).toHaveCount(0)
    expect(await connection()).toMatchObject({ connected: true, paired: true, rights: before.rights, link: before.link + 1 })
    await expect(field).toHaveCount(1)
    await expect(disabled).toHaveCount(0)
    await checkView()
    await expect(pane).toBeFocused()
    await terminal.tap()
    await checkTyping()
    await returnToChat()
  })
}
