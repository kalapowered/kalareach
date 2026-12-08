/**
 * The mark of a control that closes a sheet or dismisses a message, in a real browser engine.
 *
 * Both controls are icon buttons that hold one drawn glyph: a picture and no character, hidden from
 * assistive technology, that keeps its size at every text size while the button around it is a
 * finger's target. What a component test cannot hold is layout: that the glyph lies whole inside its
 * button and in its middle, and that the button is as large as a finger needs at the largest text.
 * The settings sheet's own glyph size and stroke are held in `settings-rows.spec.ts`; here a
 * message's card holds them too, and one case holds that both controls draw the same glyph.
 *
 * Every screenshot goes under the test artefact directory, named for the engine and the case.
 */

import { expect, test, type Locator, type Page } from '@playwright/test'

import { pressAnswer } from './answer-press'
import { PRESENTATION_DEADLINE } from './bounds'
import { screenshotPath } from './evidence'
import { LARGEST, TARGET, withSystemTextScale } from './phone-sizes'

/** Four readings of the controls: the default text and the largest text, each in both colour schemes. */
const READINGS = [
  {
    name: 'the default text at 390 by 844, light',
    slug: 'default-390-light',
    ratio: 1,
    width: 390,
    height: 844,
    scheme: 'light'
  },
  {
    name: 'the default text at 390 by 844, dark',
    slug: 'default-390-dark',
    ratio: 1,
    width: 390,
    height: 844,
    scheme: 'dark'
  },
  {
    name: 'the largest text at 320 by 568, light',
    slug: 'largest-320-light',
    ratio: LARGEST,
    width: 320,
    height: 568,
    scheme: 'light'
  },
  {
    name: 'the largest text at 320 by 568, dark',
    slug: 'largest-320-dark',
    ratio: LARGEST,
    width: 320,
    height: 568,
    scheme: 'dark'
  }
] as const

// The control is small and the mark is smaller: draw the pictures at three times the size.
test.use({ deviceScaleFactor: 3 })

function shot(name: string): string {
  return screenshotPath(`kr-sheet-close-mark-${name}-${test.info().project.name}`)
}

/**
 * Reads the drawn glyph of an icon button and the button around it, and holds them to what the
 * control promises: it is named by its label alone, the picture is no character and cannot take
 * focus, the button is a finger's target in both directions, and the glyph lies whole in the middle
 * of it.
 */
async function proveMark(button: Locator): Promise<void> {
  await expect(button).toHaveText('')
  const mark = button.locator('svg')
  await expect(mark).toHaveCount(1)
  await expect(mark).toHaveAttribute('aria-hidden', 'true')
  await expect(mark).toHaveAttribute('focusable', 'false')

  const seen = await button.evaluate((control) => {
    const rectangle = (element: Element) => {
      const box = element.getBoundingClientRect()
      return { left: box.left, top: box.top, right: box.right, bottom: box.bottom, width: box.width, height: box.height }
    }
    const picture = control.querySelector('svg')
    if (picture === null) throw new Error('the control has no drawn mark')
    return { button: rectangle(control), drawn: rectangle(picture) }
  })

  const slack = 0.5
  expect(seen.button.width, "the button's width against the finger's target").toBeGreaterThanOrEqual(TARGET.ios - slack)
  expect(seen.button.height, "the button's height against the finger's target").toBeGreaterThanOrEqual(TARGET.ios - slack)
  const room = Math.min(
    seen.drawn.left - seen.button.left,
    seen.button.right - seen.drawn.right,
    seen.drawn.top - seen.button.top,
    seen.button.bottom - seen.drawn.bottom
  )
  expect(room, "the room between the glyph and the button's edge").toBeGreaterThanOrEqual(-0.01)
  expect(
    Math.abs((seen.drawn.left + seen.drawn.right) / 2 - (seen.button.left + seen.button.right) / 2),
    'the glyph is in the middle of the button, across'
  ).toBeLessThanOrEqual(1)
  expect(
    Math.abs((seen.drawn.top + seen.drawn.bottom) / 2 - (seen.button.top + seen.button.bottom) / 2),
    'the glyph is in the middle of the button, down'
  ).toBeLessThanOrEqual(1)
}

/** The glyph is the other head icons' size and has their stroke, at any text size. */
async function proveGlyph(button: Locator): Promise<void> {
  const seen = await button.evaluate((control) => {
    const picture = control.querySelector('svg')
    const path = control.querySelector('svg path')
    if (picture === null || path === null) throw new Error('the control has no drawn glyph')
    const box = picture.getBoundingClientRect()
    return { width: box.width, height: box.height, stroke: getComputedStyle(path).strokeWidth }
  })
  expect(seen.width, "the glyph is the other head icons' width").toBeCloseTo(20, 0)
  expect(seen.height, "the glyph is the other head icons' height").toBeCloseTo(20, 0)
  expect(Number.parseFloat(seen.stroke), "the glyph has the icons' stroke").toBeCloseTo(1.8, 1)
}

/**
 * Opens the first question over the attention list and answers it while the host cannot be reached,
 * so that the answer is kept and the sheet shows a message that says so. Gives that message's card.
 */
async function openMessageOverQuestion(page: Page): Promise<Locator> {
  await page.goto('/harness.html?surface=ios&tab=attention')
  await page.locator('[data-attention^="attention.pending_input"]').click()
  await expect(page.getByTestId('question').first()).toBeVisible()
  await expect(page.getByTestId('sheet')).toHaveAttribute('data-presentation', 'here', {
    timeout: PRESENTATION_DEADLINE
  })
  await page.getByTestId('question').first().getByRole('radio').first().check()
  await page.evaluate(() => {
    window.krTestHost?.questions.setReachable(false)
  })
  // The answer takes a press only after it has stood still, and the press is held for the length of a tap.
  await pressAnswer(page, page.getByTestId('needs-you-foot').getByRole('button', { name: 'Send answer' }))
  const message = page.locator('.sheet .toast')
  await expect(message).toContainText('The host did not confirm that')
  return message
}

for (const reading of READINGS) {
  test(`draws the close mark of a sheet as a control with the finger's target, whole in its middle, at ${reading.name}`, async ({
    page
  }) => {
    await withSystemTextScale(page, reading.ratio)
    await page.emulateMedia({ colorScheme: reading.scheme })
    await page.setViewportSize({ width: reading.width, height: reading.height })
    await page.goto('/harness.html?surface=ios')
    await page.waitForSelector('.m-shell')
    await page.getByRole('button', { name: 'Settings' }).click()
    const sheet = page.getByRole('dialog', { name: 'Settings' })
    await expect(sheet).toHaveAttribute('data-presentation', 'here', { timeout: PRESENTATION_DEADLINE })
    const button = sheet.getByRole('button', { name: 'Close settings' })
    await expect(button).toBeVisible()
    await sheet.locator('.dialog-header').screenshot({ path: shot(`header-${reading.slug}`) })
    await proveMark(button)
  })
}

for (const reading of READINGS.filter((each) => each.ratio === 1)) {
  test(`draws the dismiss mark of a message's card as a control with the glyph's size and the finger's target, at ${reading.name}`, async ({
    page
  }) => {
    await page.emulateMedia({ colorScheme: reading.scheme })
    await page.setViewportSize({ width: reading.width, height: reading.height })
    const message = await openMessageOverQuestion(page)
    const dismiss = message.getByRole('button', { name: 'Dismiss' })
    await expect(dismiss).toBeVisible()
    // The pointer on the message keeps it standing while it is read and drawn.
    await message.locator('.toast-text').hover()
    await expect(message).toHaveCSS('opacity', '1')
    await message.screenshot({ path: shot(`message-${reading.slug}`) })
    await proveMark(dismiss)
    await proveGlyph(dismiss)
  })
}

test("a sheet's close control and a message's dismiss control draw the same glyph", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 })
  const message = await openMessageOverQuestion(page)
  // What makes the glyph the glyph: the grid it is drawn on, its box, its strokes and where they go.
  const glyphOf = (button: Locator) =>
    button.locator('svg').evaluate((picture) => {
      const path = picture.querySelector('path')
      return {
        viewBox: picture.getAttribute('viewBox'),
        width: picture.getAttribute('width'),
        height: picture.getAttribute('height'),
        route: path?.getAttribute('d') ?? null,
        strokeWidth: path === null ? null : getComputedStyle(path).strokeWidth,
        strokeLinecap: path === null ? null : getComputedStyle(path).strokeLinecap
      }
    })
  const closeGlyph = await glyphOf(page.getByRole('button', { name: 'Close item' }))
  const dismissGlyph = await glyphOf(message.getByRole('button', { name: 'Dismiss' }))
  expect(closeGlyph.route, 'the close control holds a drawn glyph').not.toBeNull()
  expect(dismissGlyph, 'the dismiss control holds the glyph that the close control holds').toEqual(closeGlyph)
})
