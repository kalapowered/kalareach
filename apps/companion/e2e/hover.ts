/**
 * What a pointer does to a control: the colours that the hover rules set, read with the pointer away
 * from the control and again with it on the control.
 *
 * The hover rules set the background, the border or the text colour, depending on the control's
 * tone, so all three are read. They are read once the control's transitions have ended, so that a
 * hover that has begun and not finished is not read as no hover.
 */

import type { Locator, Page } from '@playwright/test'

function colours(control: Locator): Promise<string> {
  return control.evaluate(async (element) => {
    await new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)))
    await Promise.all(element.getAnimations().map((animation) => animation.finished))
    const style = getComputedStyle(element)
    return [style.backgroundColor, style.borderTopColor, style.color].join(' / ')
  })
}

/** The control's colours with the pointer away from it, and with the pointer on it. */
export async function underPointer(
  page: Page,
  control: Locator
): Promise<{ resting: string; hovered: string }> {
  await page.mouse.move(0, 0)
  const resting = await colours(control)
  await control.hover()
  return { resting, hovered: await colours(control) }
}
