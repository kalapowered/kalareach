/**
 * The phone's answer sheet against the property that its layout must hold, whatever the layout is: at the
 * moment an answer can be pressed, the answer (for an approval the safety sentence, and for the strong pair
 * both answers) is whole in the room that a person sees, or the press sends nothing and a line says why.
 * The cases never name a form's numbers. Each asserts its claim last: the count of answers that the host
 * was given, and the line.
 */

import { expect, test, type Page } from '@playwright/test'

import { PRESENTATION_DEADLINE } from './bounds'

const APPROVAL = 'attention.pending_approval'
const QUESTION = 'attention.pending_input'

/** The largest accessibility size's body text, 53 points, against 17 at the default setting. */
const LARGEST = 53 / 17

/** How long a press is left to stand still before it comes: the settle time, with room to spare. */
const AFTER_THE_TIME = 700

/** The ratio the system gives the page, set before it loads, as a phone that already had it opens it. */
async function withSystemTextScale(page: Page, ratio: number): Promise<void> {
  await page.addInitScript((value) => {
    const apply = (): boolean => {
      const root = document.documentElement as HTMLElement | null
      if (root === null) return false
      root.style.setProperty('--text-scale', String(value))
      return true
    }
    if (!apply()) {
      new MutationObserver((_, observer) => {
        if (apply()) observer.disconnect()
      }).observe(document, { childList: true })
    }
  }, ratio)
}

/** What the page's helpers are called on `window`. */
interface RoomHelpers {
  whole: () => { readonly allow: boolean; readonly refuse: boolean; readonly sentence: boolean; readonly send: boolean }
}

/** Opens the phone's inbox at a size and the sheet of the item that `rule` raised, once its answers stand still. */
async function openSheet(page: Page, size: { readonly width: number; readonly height: number }, rule: string): Promise<void> {
  await page.setViewportSize(size)
  await page.goto('/harness.html?surface=ios&tab=attention')
  await page.locator(`[data-attention^="${rule}"]`).first().click()
  await expect(page.getByTestId('sheet')).toHaveAttribute('data-presentation', 'here', { timeout: PRESENTATION_DEADLINE })
  await expect(page.getByTestId('needs-you-sheet')).toHaveAttribute('data-settled', 'true')
  // The page's own reading of the room that a person sees, kept apart from the product's: the visual
  // viewport at its offsets, the part of the layout viewport above the keyboard's strip, the sheet's inner
  // clip and the grip that sticks over its top. A rectangle is whole if no edge lies out by more than a pixel.
  await page.evaluate(() => {
    const room = () => {
      const viewport = window.visualViewport
      let left = viewport?.offsetLeft ?? 0
      let top = viewport?.offsetTop ?? 0
      let right = left + (viewport?.width ?? window.innerWidth)
      let bottom = top + (viewport?.height ?? window.innerHeight)
      const style = getComputedStyle(document.documentElement)
      const taken = Number.parseFloat(style.getPropertyValue('--keyboard')) || 0
      const panned = Number.parseFloat(style.getPropertyValue('--pan')) || 0
      bottom = Math.min(bottom, window.innerHeight - Math.max(0, taken - panned))
      const sheet = document.querySelector<HTMLElement>('.sheet')
      const grip = document.querySelector<HTMLElement>('.sheet-grip')
      if (sheet === null || grip === null) throw new Error('the sheet is not drawn')
      const box = sheet.getBoundingClientRect()
      left = Math.max(left, box.left + sheet.clientLeft)
      right = Math.min(right, box.left + sheet.clientLeft + sheet.clientWidth)
      top = Math.max(top, grip.getBoundingClientRect().bottom)
      bottom = Math.min(bottom, box.top + sheet.clientTop + sheet.clientHeight)
      return { left, top, right, bottom }
    }
    const whole = (element: Element | null): boolean => {
      if (element === null) return true
      const at = element.getBoundingClientRect()
      const seen = room()
      return (
        at.width > 0 &&
        at.height > 0 &&
        at.left >= seen.left - 1 &&
        at.top >= seen.top - 1 &&
        at.right <= seen.right + 1 &&
        at.bottom <= seen.bottom + 1
      )
    }
    Object.assign(window, {
      whole: () => ({
        allow: whole(document.querySelector('.approval-pair [data-option]:last-child')),
        refuse: whole(document.querySelector('.approval-pair [data-option]:first-child')),
        sentence: whole(document.querySelector('[data-testid="approval-authority"]')),
        send: whole(document.querySelector('[data-testid="question-send"]'))
      })
    } satisfies RoomHelpers)
  })
}

/** Records every answer that the page gives the host. */
async function recordAnswers(page: Page): Promise<void> {
  await page.evaluate(() => {
    const records = window.krTestHost?.records as unknown as
      | { respond: (params: { resource_id: string; option_id: string }, unconfirmed: boolean) => unknown }
      | undefined
    if (records === undefined) throw new Error('the host is not held')
    const given: string[] = []
    Object.assign(window, { answersGiven: given })
    const respond = records.respond.bind(records)
    records.respond = (params, unconfirmed) => {
      given.push(`${params.resource_id}:${params.option_id}`)
      return respond(params, unconfirmed)
    }
  })
}

const sent = (page: Page) =>
  page.evaluate(() => (window as unknown as { answersGiven?: string[] }).answersGiven?.length ?? 0)

const whole = (page: Page) => page.evaluate(() => (window as unknown as RoomHelpers).whole())

/**
 * Presses the allowing answer: with a pointer at its centre where the element at that point is the answer,
 * else as an activation with no pointer (what an assistive technology does for an answer out of view).
 */
async function pressAllow(page: Page): Promise<void> {
  const allow = page.locator('.approval-pair [data-option]').last()
  const point = await allow.evaluate((element) => {
    const at = element.getBoundingClientRect()
    const x = at.left + at.width / 2
    const y = at.top + at.height / 2
    const found = document.elementFromPoint(x, y)
    return { x, y, lands: found !== null && element.contains(found) }
  })
  if (point.lands) await page.mouse.click(point.x, point.y)
  else await allow.evaluate((element) => (element as HTMLElement).click())
}

const refusedLine = (page: Page) => page.getByTestId('needs-you-refused')

/** Scrolls the sheet, the one scroll, to its start, its middle or its end. */
async function scrollSheet(page: Page, where: 'start' | 'middle' | 'end'): Promise<void> {
  await page.evaluate((to) => {
    const sheet = document.querySelector<HTMLElement>('.sheet')
    if (sheet === null) throw new Error('the sheet is not drawn')
    const most = sheet.scrollHeight - sheet.clientHeight
    sheet.scrollTop = to === 'start' ? 0 : to === 'middle' ? Math.round(most / 2) : most
  }, where)
}

for (const scale of [1, 2]) {
  test(`a paired approval at 390 by 844 and text ${String(scale * 100)}%: the first press after the settle time sends exactly one`, async ({
    page
  }) => {
    await withSystemTextScale(page, scale)
    await openSheet(page, { width: 390, height: 844 }, APPROVAL)
    await recordAnswers(page)
    await page.waitForTimeout(AFTER_THE_TIME)
    expect(await whole(page), 'the allowing answer, the refusal and the sentence are whole at rest').toEqual({
      allow: true,
      refuse: true,
      sentence: true,
      send: true
    })
    await pressAllow(page)
    await expect.poll(() => sent(page), { message: 'the press after the time sends the pressed answer once' }).toBe(1)
  })
}

for (const size of [
  { width: 320, height: 568 },
  { width: 844, height: 390 }
]) {
  for (const where of ['start', 'middle', 'end'] as const) {
    test(`a paired approval at ${String(size.width)} by ${String(size.height)} at the largest text, the sheet scrolled to its ${where}: nothing is sent while the set is cut, and a press after it is brought into view sends one`, async ({
      page
    }) => {
      await withSystemTextScale(page, LARGEST)
      await openSheet(page, size, APPROVAL)
      await recordAnswers(page)
      await scrollSheet(page, where)
      await page.waitForTimeout(AFTER_THE_TIME)
      const before = await whole(page)
      const complete = before.allow && before.refuse && before.sentence
      await pressAllow(page)
      if (complete) {
        await expect.poll(() => sent(page), { message: 'a press with the whole set in view sends one' }).toBe(1)
        return
      }
      expect(await sent(page), 'nothing is sent while the sentence or the pair is cut').toBe(0)
      await expect(refusedLine(page), 'the refused press says so').toBeVisible()
      const words = await refusedLine(page).innerText()
      // Where no scroll can show the set, the line says to turn the phone, and nothing more is claimed.
      if (/Turn the phone upright/.test(words)) return
      const after = await whole(page)
      expect(after, 'the set was brought into view').toMatchObject({ allow: true, refuse: true, sentence: true })
      await page.waitForTimeout(AFTER_THE_TIME)
      await pressAllow(page)
      await expect.poll(() => sent(page), { message: 'a press 600 ms after the set was brought into view sends one' }).toBe(1)
    })
  }
}

/** Cuts one part of the block out of the room that a person sees, by a visual viewport that excludes it. */
async function cutOut(page: Page, part: 'sentence' | 'allow' | 'refuse'): Promise<void> {
  await page.evaluate((which) => {
    const target =
      which === 'sentence'
        ? document.querySelector('[data-testid="approval-authority"]')
        : document.querySelector(`.approval-pair [data-option]:${which === 'allow' ? 'last' : 'first'}-child`)
    if (target === null) throw new Error('the part is not drawn')
    const at = target.getBoundingClientRect()
    const side = which === 'refuse'
    const viewport = {
      offsetLeft: side ? at.left + 3 : 0,
      offsetTop: which === 'sentence' ? at.top + 3 : 0,
      width: window.innerWidth,
      height: which === 'allow' ? at.bottom - 3 : window.innerHeight,
      scale: 1,
      addEventListener: () => undefined,
      removeEventListener: () => undefined
    }
    Object.defineProperty(window, 'visualViewport', { configurable: true, value: viewport })
  }, part)
}

for (const part of ['sentence', 'allow', 'refuse'] as const) {
  test(`a paired approval at 390 by 844 with its ${part} cut alone: a press on the allowing answer sends nothing and the line says so`, async ({
    page
  }) => {
    await openSheet(page, { width: 390, height: 844 }, APPROVAL)
    await recordAnswers(page)
    await page.waitForTimeout(AFTER_THE_TIME)
    await cutOut(page, part)
    await page.locator('.approval-pair [data-option]').last().evaluate((element) => (element as HTMLElement).click())
    await expect(refusedLine(page), 'the refused press says so').toBeVisible()
    expect(await sent(page), 'nothing was sent').toBe(0)
  })
}

for (const size of [
  { width: 667, height: 375 },
  { width: 844, height: 390 }
]) {
  for (const scale of [1, 3.12]) {
    test(`a question on its side at ${String(size.width)} by ${String(size.height)} and text ${String(Math.round(scale * 100))}% with a keyboard of 200: Send answer is whole in the room that a person sees, or the press says why not`, async ({
      page
    }) => {
      await withSystemTextScale(page, scale)
      await openSheet(page, size, QUESTION)
      await page.getByRole('radio', { name: 'Something else' }).last().check()
      // The keyboard, as the phone measures it, and the visual viewport that it leaves.
      await page.evaluate((height) => {
        document.documentElement.style.setProperty('--keyboard', `${String(height)}px`)
        const viewport = {
          offsetLeft: 0,
          offsetTop: 0,
          width: window.innerWidth,
          height: window.innerHeight - height,
          scale: 1,
          addEventListener: () => undefined,
          removeEventListener: () => undefined
        }
        Object.defineProperty(window, 'visualViewport', { configurable: true, value: viewport })
        window.dispatchEvent(new Event('resize'))
      }, 200)
      await page.waitForTimeout(AFTER_THE_TIME)
      const before = await whole(page)
      await page.getByTestId('question-send').evaluate((element) => (element as HTMLElement).click())
      if (before.send) {
        await expect(refusedLine(page), 'a press with the answer whole is not refused').toHaveCount(0)
        return
      }
      await expect(refusedLine(page), 'the refused press says so').toBeVisible()
      await expect(page.getByTestId('needs-you-locked'), 'nothing was sent').toHaveCount(0)
    })
  }
}

test('a question whose keyboard the shell measures as none, under a visual viewport that the keyboard shortens: a press on Send answer sends nothing', async ({
  page
}) => {
  await openSheet(page, { width: 390, height: 844 }, QUESTION)
  await page.getByRole('radio', { name: 'Something else' }).last().check()
  await page.waitForTimeout(AFTER_THE_TIME)
  await page.evaluate(() => {
    const at = document.querySelector('[data-testid="question-send"]')?.getBoundingClientRect()
    if (at === undefined) throw new Error('Send answer is not drawn')
    const viewport = {
      offsetLeft: 0,
      offsetTop: 0,
      width: window.innerWidth,
      height: at.top + 3,
      scale: 1,
      addEventListener: () => undefined,
      removeEventListener: () => undefined
    }
    Object.defineProperty(window, 'visualViewport', { configurable: true, value: viewport })
  })
  await page.getByTestId('question-send').evaluate((element) => (element as HTMLElement).click())
  await expect(refusedLine(page), 'the refused press says so').toBeVisible()
  await expect(page.getByTestId('needs-you-locked'), 'nothing was sent').toHaveCount(0)
})

test('a question whose sheet a keyboard covers with no change of the visual viewport: a press on Send answer sends nothing', async ({
  page
}) => {
  await openSheet(page, { width: 390, height: 844 }, QUESTION)
  await page.getByRole('radio', { name: 'Something else' }).last().check()
  await page.waitForTimeout(AFTER_THE_TIME)
  // The shell measures a keyboard of 300, and the sheet stays at the screen's foot (it is not lifted by
  // it), so the keyboard's strip lies over the sheet's block while the visual viewport is whole.
  await page.evaluate(() => {
    document.documentElement.style.setProperty('--keyboard', '300px')
    const sheet = document.querySelector<HTMLElement>('.sheet')
    if (sheet === null) throw new Error('the sheet is not drawn')
    sheet.style.setProperty('inset-block-end', '0px', 'important')
  })
  await page.getByTestId('question-send').evaluate((element) => (element as HTMLElement).click())
  await expect(refusedLine(page), 'the refused press says so').toBeVisible()
  await expect(page.getByTestId('needs-you-locked'), 'nothing was sent').toHaveCount(0)
})

test('a press that begins on a whole set and ends after the set was cut sends nothing', async ({ page }) => {
  await openSheet(page, { width: 390, height: 844 }, APPROVAL)
  await recordAnswers(page)
  await page.waitForTimeout(AFTER_THE_TIME)
  const at = await page.locator('.approval-pair [data-option]').last().boundingBox()
  if (at === null) throw new Error('the allowing answer has no box')
  await page.mouse.move(at.x + at.width / 2, at.y + at.height / 2)
  await page.mouse.down()
  // Between the press and its release the allowing answer's lower edge is taken out of the room.
  await cutOut(page, 'allow')
  await page.mouse.up()
  await expect(refusedLine(page), 'the refused press says so').toBeVisible()
  expect(await sent(page), 'nothing was sent').toBe(0)
})

for (const size of [
  { width: 320, height: 568, scale: LARGEST },
  { width: 390, height: 844, scale: 1 }
]) {
  test(`a paired approval at ${String(size.width)} by ${String(size.height)}: the allowing answer has the strong look only where the block fits`, async ({
    page
  }) => {
    await withSystemTextScale(page, size.scale)
    await openSheet(page, size, APPROVAL)
    const state = await page.evaluate(() => ({
      fit: document.querySelector('[data-testid="needs-you-sheet"]')?.getAttribute('data-fit') ?? null,
      allow: document.querySelector('.approval-pair [data-option]:last-child')?.getAttribute('data-emphasis') ?? null,
      refuse: document.querySelector('.approval-pair [data-option]:first-child')?.getAttribute('data-emphasis') ?? null,
      quiet: Array.from(document.querySelectorAll('.approval-decisions [data-option]')).map((each) =>
        each.getAttribute('data-emphasis')
      )
    }))
    expect(state.quiet.every((each) => each === 'quiet'), 'the quiet answers stay quiet in both states').toBe(true)
    expect(state.refuse, 'the refusal is drawn as the pair draws it').toBe(state.fit === 'fits' ? 'refuse' : 'neutral')
    expect(state.allow, 'the allowing answer is strong only where the block fits').toBe(state.fit === 'fits' ? 'strong' : 'neutral')
  })
}
