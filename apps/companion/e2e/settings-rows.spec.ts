/**
 * The settings sheet at the edges of the text range. A label breaks between words, and a word breaks
 * only where it is wider than a whole line of its row. A row with a switch keeps the switch beside the
 * label where the card is wide enough for the text size, and stacks it under the label, at the same
 * right edge, where it is not. The sheet's close mark is drawn in the look's own icon weight, and
 * answers a press at once. Each case keeps a picture.
 */

import { expect, test, type Page } from './page-errors'

import { PRESENTATION_DEADLINE } from './bounds'
import { screenshotPath } from './evidence'
import { LARGEST, TARGET, withSystemTextScale } from './phone-sizes'

async function openSettings(page: Page, width: number, height: number, ratio: number) {
  await page.emulateMedia({ colorScheme: 'light' })
  await withSystemTextScale(page, ratio)
  await page.setViewportSize({ width, height })
  await page.goto('/harness.html?surface=ios&tab=attention')
  await page.waitForSelector('.m-shell')
  await page.getByRole('button', { name: 'Settings' }).click()
  const sheet = page.getByRole('dialog', { name: 'Settings' })
  await expect(sheet).toHaveAttribute('data-presentation', 'here', { timeout: PRESENTATION_DEADLINE })
  return sheet
}

/** Where each switch stands against its row and its label. */
async function readRows(page: Page) {
  return page.evaluate(() =>
    ['settings-notifications', 'settings-previews'].map((id) => {
      const row = document.querySelector<HTMLElement>(`[data-testid="${id}"]`)
      const control = row?.querySelector<HTMLElement>('[role="switch"]')
      const label = row?.querySelector<HTMLElement>('.ms-row-text')
      if (!row || !control || !label) throw new Error(`the row ${id} holds no switch`)
      const box = row.getBoundingClientRect()
      const mark = control.getBoundingClientRect()
      const words = label.getBoundingClientRect()
      return {
        id,
        right: mark.right,
        rowRight: box.right,
        inside: mark.left >= box.left && mark.right <= box.right && mark.top >= box.top && mark.bottom <= box.bottom,
        beside: words.right <= mark.left + 0.5 && mark.top < words.bottom,
        under: mark.top >= words.bottom - 0.5
      }
    })
  )
}

test('at 320 by 568 with the largest text no label of the settings sheet breaks inside a word that fits its line, and each switch stands under its label at the right edge', async ({ page }, info) => {
  await openSettings(page, 320, 568, LARGEST)
  const breaks = await page.evaluate(() => {
    const bad: string[] = []
    const labels = document.querySelectorAll<HTMLElement>(
      '[data-testid="settings-content"] :is(.ms-row-title, .ms-row-detail, .ms-heading)'
    )
    for (const label of Array.from(labels)) {
      const walker = document.createTreeWalker(label, NodeFilter.SHOW_TEXT)
      for (let node = walker.nextNode(); node !== null; node = walker.nextNode()) {
        const text = (node as Text).data
        const marks = Array.from(text).map((_, index) => {
          const range = document.createRange()
          range.setStart(node, index)
          range.setEnd(node, index + 1)
          const rect = range.getClientRects()[0]
          return rect === undefined ? null : { top: Math.round(rect.top), width: rect.width }
        })
        const line = label.getBoundingClientRect().width
        for (let index = 0; index + 1 < text.length; index += 1) {
          const here = marks[index]
          const next = marks[index + 1]
          if (here === null || next === null || next.top <= here.top + 2) continue
          // The line ends here. It ends inside a word where neither side of the break is a space.
          if (text[index] === ' ' || text[index + 1] === ' ') continue
          let start = index
          while (start > 0 && text[start - 1] !== ' ') start -= 1
          let end = index + 1
          while (end < text.length && text[end] !== ' ') end += 1
          const wordWidth = marks.slice(start, end).reduce((sum, each) => sum + (each?.width ?? 0), 0)
          if (wordWidth <= line + 0.5) bad.push(`${text.slice(start, end)} (${wordWidth.toFixed(0)} px in a line of ${line.toFixed(0)})`)
        }
      }
    }
    return bad
  })
  expect(breaks, 'words that broke although a whole line held them').toEqual([])
  const rows = await readRows(page)
  expect(rows[0]?.right, 'the two switches share their right edge').toBeCloseTo(rows[1]?.right ?? Number.NaN, 0)
  for (const row of rows) {
    expect(row.inside, `the switch of ${row.id} lies whole inside its row`).toBe(true)
    expect(row.under, `the switch of ${row.id} stands under its label`).toBe(true)
  }
  await page.locator('[data-testid="settings-notifications"] [role="switch"]').scrollIntoViewIfNeeded()
  await page.screenshot({ path: screenshotPath(`settings-rows-320-largest-${info.project.name}`) })
})

test('at 390 by 844 with the default text every settings row keeps the switch beside its label', async ({ page }, info) => {
  await openSettings(page, 390, 844, 1)
  const rows = await readRows(page)
  expect(rows[0]?.right, 'the two switches share their right edge').toBeCloseTo(rows[1]?.right ?? Number.NaN, 0)
  for (const row of rows) {
    expect(row.inside, `the switch of ${row.id} lies whole inside its row`).toBe(true)
    expect(row.beside, `the switch of ${row.id} stands beside its label`).toBe(true)
  }
  await page.screenshot({ path: screenshotPath(`settings-rows-390-${info.project.name}`) })
})

test('switch thumbs stay inside the track at the correct end in LTR and RTL', async ({ page }) => {
  const sheet = await openSettings(page, 390, 844, 1)
  await page.emulateMedia({ reducedMotion: 'reduce' })
  await page.evaluate(() => {
    window.krTestHost?.setPush({
      available: true,
      hosts: [{ reference: 'studio-reference', state: 'on', words: '', settings: false, previews: false }]
    })
  })
  for (const dir of ['ltr', 'rtl']) {
    await sheet.evaluate((node, direction) => node.setAttribute('dir', direction), dir)
    for (const checked of [true, false]) {
      const row = sheet.getByTestId(checked ? 'settings-notifications' : 'settings-previews')
      const gaps = await row.getByRole('switch', { checked }).evaluate((track) => {
        const box = track.getBoundingClientRect()
        const thumb = track.querySelector('.switch-thumb')?.getBoundingClientRect()
        if (!thumb) throw new Error('Missing switch thumb')
        return [thumb.left - box.left, box.right - thumb.right]
      })
      const onRight = checked === (dir === 'ltr')
      expect.soft(gaps, `${dir} ${checked ? 'on' : 'off'}`).toEqual(onRight ? [24, 4] : [4, 24])
    }
    await page.screenshot({ path: screenshotPath(`settings-switch-thumbs-${dir}-${test.info().project.name}`) })
  }
})

for (const ratio of [1, LARGEST]) {
  test(`the settings sheet's close mark is the look's icon and answers a press at once, at text ${ratio === 1 ? 'default' : 'largest'}`, async ({ page }, info) => {
    await openSettings(page, 320, 568, ratio)
    const close = page.getByRole('button', { name: 'Close settings' })
    const mark = await close.evaluate((button) => {
      const svg = button.querySelector('svg')
      const path = svg?.querySelector('path')
      const head = button.closest('header')
      const box = button.getBoundingClientRect()
      return {
        text: (button.textContent ?? '').trim(),
        size: svg === null || svg === undefined ? 0 : svg.getBoundingClientRect().width,
        stroke: path === null || path === undefined ? '' : getComputedStyle(path).strokeWidth,
        width: box.width,
        height: box.height,
        right: head === null ? 0 : head.getBoundingClientRect().right - box.right
      }
    })
    expect(mark.text, 'the mark is drawn, not typed').toBe('')
    expect(mark.size, "the mark is the other head icons' size").toBeCloseTo(20, 0)
    expect(Number.parseFloat(mark.stroke), "the mark has the icons' stroke").toBeCloseTo(1.8, 1)
    expect(mark.width, 'the target is a finger wide').toBeGreaterThanOrEqual(TARGET.ios - 0.5)
    expect(mark.height, 'the target is a finger high').toBeGreaterThanOrEqual(TARGET.ios - 0.5)
    expect(mark.right, 'the control stays at the head’s right').toBeLessThan(40)
    // A press shows at once: the control is pressed in while the pointer is down on it.
    const box = await close.boundingBox()
    if (box === null) throw new Error('the close control has no box')
    await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2)
    await page.mouse.down()
    await expect
      .poll(() => close.evaluate((button) => new DOMMatrix(getComputedStyle(button).transform).a), 'the control is pressed in')
      .toBeLessThan(1)
    // Let go away from the control: nothing is closed by this press.
    await page.mouse.move(2, 2)
    await page.mouse.up()
    if (ratio === 1) await page.screenshot({ path: screenshotPath(`settings-close-mark-${info.project.name}`) })
  })
}

test('another sheet draws the same close mark', async ({ page }, info) => {
  await page.setViewportSize({ width: 390, height: 844 })
  await page.goto('/harness.html?surface=ios&tab=attention')
  await page.locator('[data-attention^="attention.pending_input"]').click()
  const close = page.getByRole('button', { name: 'Close item' })
  await expect(close).toBeVisible()
  const stroke = await close.evaluate((button) => {
    const path = button.querySelector('svg path')
    return path === null ? '' : getComputedStyle(path).strokeWidth
  })
  expect(Number.parseFloat(stroke), "the question sheet's mark has the icons' stroke").toBeCloseTo(1.8, 1)
  await expect(page.getByTestId('sheet')).toHaveAttribute('data-presentation', 'here', { timeout: PRESENTATION_DEADLINE })
  await page.screenshot({ path: screenshotPath(`sheet-close-mark-question-${info.project.name}`) })
})

test("the stacked switch's press target is drawn against the row under it, at 320 by 568 with the largest text", async ({
  page
}, info) => {
  const sheet = await openSettings(page, 320, 568, LARGEST)
  // The press target of each switch is outlined, so that the picture shows how far it reaches.
  await page.addStyleTag({ content: '.switch-control::after { outline: 2px solid #d0021b; outline-offset: 0; }' })
  const first = sheet.locator('[data-testid="settings-notifications"] [role="switch"]').first()
  // Centre the switch in the body. Scrolling the outer sheet would move its header too.
  const offset = await first.evaluate((control) => {
    const body = control.closest<HTMLElement>('.dialog-body')
    if (!body) throw new Error('the switch has no scrolling body')
    const frame = body.getBoundingClientRect()
    const centre = (frame.top + frame.bottom) / 2
    const distance = () => {
      const box = control.getBoundingClientRect()
      return (box.top + box.bottom) / 2 - centre
    }
    body.scrollTop += distance()
    return distance()
  })
  await page.screenshot({ path: screenshotPath(`settings-switch-target-320-largest-${info.project.name}`) })
  const heading = sheet.getByRole('heading', { name: 'Settings', exact: true })
  const close = sheet.getByRole('button', { name: 'Close settings' })
  expect(Math.abs(offset), 'the switch is centred in the body').toBeLessThanOrEqual(1)
  await expect(first).toBeInViewport({ ratio: 1 })
  await expect.soft(heading, 'the whole Settings heading').toBeInViewport({ ratio: 1 })
  await expect.soft(close, 'the whole Close target').toBeInViewport({ ratio: 1 })
})
