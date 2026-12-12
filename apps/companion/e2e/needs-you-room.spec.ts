/**
 * The phone's answer sheet against the property that its layout must hold, whatever the layout is: at the
 * moment an answer can be pressed, the answer (for an approval the safety sentence, and for the strong pair
 * both answers) is whole in the room that a person sees, or the press sends nothing and a line says why.
 * The cases never name a form's numbers. Each asserts its claim last: the count of answers that the host
 * was given, and the line.
 */

import { expect, test, type Locator, type Page } from './page-errors'

import { pressAnswer, pressIn, showAnswer, type Form } from './answer-press'
import { PRESENTATION_DEADLINE } from './bounds'
import { androidWindow } from './keyboard'
import { nameTheRequest } from './named-request'
import { defineSeenRoom, type SeenRoom } from './seen-room'

const APPROVAL = 'attention.pending_approval'
const QUESTION = 'attention.pending_input'

/** The largest accessibility size's body text, 53 points, against 17 at the default setting. */
const LARGEST = 53 / 17

/** How long a press is left to stand still before it comes: the settle time, with room to spare. */
const AFTER_THE_TIME = 700

/** How long a press is held where the case is about the hold itself: a quarter of a second. */
const HELD = 250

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
async function openSheet(
  page: Page,
  size: { readonly width: number; readonly height: number },
  rule: string,
  prepare?: () => Promise<void>,
  surface: 'ios' | 'android' = 'ios'
): Promise<void> {
  await page.setViewportSize(size)
  await page.goto(`/harness.html?surface=${surface}&tab=attention`)
  // What a case sets in the host before the item is opened (the computer's name).
  if (prepare !== undefined) await prepare()
  // An approval is drawn with its pair only where the table names the request.
  if (rule === APPROVAL) await nameTheRequest(page)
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

/** The allowing answer of the pair. */
const allowingAnswer = (page: Page) => page.locator('.approval-pair [data-option]').last()

/** What a press on the allowing answer needs besides the answer: the pair's other answer and the safety sentence. */
const theSetOf = (page: Page) => ({
  'the refusal': page.locator('.approval-pair [data-option]').first(),
  'the sentence': page.getByTestId('approval-authority')
})

/**
 * Presses the allowing answer of the pair, in the form that the sheet has at the size of the case, and asserts what
 * made the press: a pointer, unless the case names that the answer lies out of view, where the press is an
 * activation with no pointer, as an assistive technology makes it.
 */
const pressAllow = (page: Page, form: Form, by: 'a pointer' | 'no pointer' = 'a pointer') =>
  pressIn(page, allowingAnswer(page), form, by)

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
    // Whatever form the sheet takes at this size, the allowing answer, the refusal and the sentence are whole at rest
    // before the press, as a person's scroll leaves them.
    await pressAnswer(page, allowingAnswer(page), theSetOf(page))
    await expect.poll(() => sent(page), { message: 'the press after the time sends the pressed answer once' }).toBe(1)
  })
}

for (const size of [
  { width: 320, height: 568 },
  { width: 844, height: 390 }
]) {
  // At these sizes and this text the block is the last part of the scroll ('scrolls'), and it is taller than the room
  // (the first line lies hundreds of pixels beyond it): at the sheet's start the allowing answer lies out of view, so
  // no finger finds it and the press is an activation with no pointer; at its end it lies in view and a pointer
  // presses it. At the middle the way is the case's own reading of the room (`whole`, not the press's): a whole
  // answer is found by a finger, and an answer that the scroll cuts has its centre out of view.
  for (const { where, by } of [
    { where: 'start', by: 'no pointer' },
    { where: 'middle', by: null },
    { where: 'end', by: 'a pointer' }
  ] as const) {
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
      await pressAllow(page, 'scrolls', by ?? (before.allow ? 'a pointer' : 'no pointer'))
      if (complete) {
        await expect.poll(() => sent(page), { message: 'a press with the whole set in view sends one' }).toBe(1)
        return
      }
      expect(await sent(page), 'nothing is sent while the sentence or the pair is cut').toBe(0)
      await expect(refusedLine(page), 'the refused press says so').toBeVisible()
      const words = await refusedLine(page).innerText()
      // Where no scroll can show the set, the line says why (to turn the phone where the screen is wider
      // than it is high, else that there is no room), and nothing more is claimed.
      if (/Turn the phone upright|There is no room to answer here/.test(words)) return
      const after = await whole(page)
      expect(after, 'the set was brought into view').toMatchObject({ allow: true, refuse: true, sentence: true })
      await page.waitForTimeout(AFTER_THE_TIME)
      // The set is whole in the room now: a finger finds the allowing answer, and a pointer makes the press.
      await pressAllow(page, 'scrolls')
      await expect.poll(() => sent(page), { message: 'a press 600 ms after the set was brought into view sends one' }).toBe(1)
    })
  }
}

/**
 * Cuts one part of the block out of the room that a person sees, by a visual viewport that excludes `by`
 * pixels of it (3 where the part is to be plainly cut, a fraction either side of the 1 pixel tolerance at
 * the exact stops).
 */
async function cutOut(page: Page, part: 'sentence' | 'allow' | 'refuse', by = 3): Promise<void> {
  await page.evaluate(
    ({ which, cut }) => {
      const target =
        which === 'sentence'
          ? document.querySelector('[data-testid="approval-authority"]')
          : document.querySelector(`.approval-pair [data-option]:${which === 'allow' ? 'last' : 'first'}-child`)
      if (target === null) throw new Error('the part is not drawn')
      const at = target.getBoundingClientRect()
      const side = which === 'refuse'
      const viewport = {
        offsetLeft: side ? at.left + cut : 0,
        offsetTop: which === 'sentence' ? at.top + cut : 0,
        width: window.innerWidth,
        height: which === 'allow' ? at.bottom - cut : window.innerHeight,
        scale: 1,
        addEventListener: () => undefined,
        removeEventListener: () => undefined
      }
      Object.defineProperty(window, 'visualViewport', { configurable: true, value: viewport })
    },
    { which: part, cut: by }
  )
}

/**
 * Moves the safety sentence right by `by` pixels with a transform, which leaves every other place where it was.
 * The refusal stands at the sentence's left edge, so a cut from the left takes the sentence with it; moved
 * right of the cut, the sentence is whole and the refusal is the only part that the cut takes. The move
 * starts the answers' time again (the sentence is one of the places that an answer needs), so the press
 * that follows comes after `AFTER_THE_TIME`.
 */
async function moveSentenceRight(page: Page, by: number): Promise<void> {
  await page.evaluate((shift) => {
    const sentence = document.querySelector<HTMLElement>('[data-testid="approval-authority"]')
    if (sentence === null) throw new Error('the sentence is not drawn')
    sentence.style.transform = `translateX(${String(shift)}px)`
  }, by)
}

for (const part of ['sentence', 'allow', 'refuse'] as const) {
  test(`a paired approval at 390 by 844 with its ${part} cut alone: a press on the allowing answer sends nothing and the line says so`, async ({
    page
  }) => {
    await openSheet(page, { width: 390, height: 844 }, APPROVAL)
    await recordAnswers(page)
    if (part === 'refuse') await moveSentenceRight(page, 5)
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
      await page.getByTestId('question').first().getByRole('radio').first().check()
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
      // The keyboard leaves a room of 175 or 190 px at these sizes: the block is the last part of the scroll
      // ('scrolls'). The way of the press is the case's own reading of the room (`whole`, not the press's): a
      // pointer presses Send answer where it lies whole in the room, else the press is an activation with no pointer.
      await pressIn(page, page.getByTestId('question-send'), 'scrolls', before.send ? 'a pointer' : 'no pointer')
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
  await page.getByTestId('question').first().getByRole('radio').first().check()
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
  await page.getByTestId('question').first().getByRole('radio').first().check()
  await page.waitForTimeout(AFTER_THE_TIME)
  // The shell measures a keyboard of 300, and the sheet stays at the screen's foot (it is not lifted by
  // it), so the keyboard's strip lies over the sheet's block while the visual viewport is whole.
  await page.evaluate(() => {
    document.documentElement.style.setProperty('--keyboard', '300px')
    const sheet = document.querySelector<HTMLElement>('.sheet')
    if (sheet === null) throw new Error('the sheet is not drawn')
    sheet.style.setProperty('inset-block-end', '0px', 'important')
  })
  // The keyboard's measure and the sheet's new place start the time again: the press comes after it, so the
  // room alone can refuse it.
  await page.waitForTimeout(AFTER_THE_TIME)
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

/** Holds the pointer down on an answer's centre for `HELD`, and runs `between` while it is down. */
async function holdOn(page: Page, answer: Locator, between?: () => Promise<void>): Promise<void> {
  const at = await answer.boundingBox()
  if (at === null) throw new Error('the answer has no box')
  await page.mouse.move(at.x + at.width / 2, at.y + at.height / 2)
  await page.mouse.down()
  // The control takes its pressed look while the finger rests on it: that look is no movement of the answer.
  await page.waitForTimeout(HELD / 2)
  if (between !== undefined) await between()
  await page.waitForTimeout(HELD / 2)
  await page.mouse.up()
}

/** An approval at 390 by 844 and a text scale, its allowing answer held for a quarter of a second. */
async function holdTheAllowingAnswer(page: Page, scale: number): Promise<void> {
  await withSystemTextScale(page, scale)
  await openSheet(page, { width: 390, height: 844 }, APPROVAL)
  await recordAnswers(page)
  await showAnswer(page, allowingAnswer(page), theSetOf(page))
  await holdOn(page, allowingAnswer(page))
}

test('a press that is held for a quarter of a second at text 100% sends the pressed answer once', async ({ page }) => {
  await holdTheAllowingAnswer(page, 1)
  await expect.poll(() => sent(page), { message: 'a press held for a tap sends the pressed answer once' }).toBe(1)
})

test('a press that is held for a quarter of a second at text 200% sends the pressed answer once', async ({ page }) => {
  await holdTheAllowingAnswer(page, 2)
  await expect.poll(() => sent(page), { message: 'a press held for a tap sends the pressed answer once' }).toBe(1)
})

test('a press on Send answer that is held for a quarter of a second sends the answer once', async ({ page }) => {
  await openSheet(page, { width: 390, height: 844 }, QUESTION)
  await page.getByTestId('question').first().getByRole('radio').first().check()
  await showAnswer(page, page.getByTestId('question-send'))
  await holdOn(page, page.getByTestId('question-send'))
  await expect
    .poll(() => page.evaluate(() => window.krTestHost?.questions.sent.length ?? 0), {
      message: 'a press on Send answer held for a tap sends the answer once'
    })
    .toBe(1)
})

// Only the control's own pressed scale is taken out of its rectangle. An answer that the layout moves or
// resizes while it is pressed, by as little as the pressed scale itself changes it, is still seen, and the
// press that was under way is refused. The answer is about 54 pixels high, so the scale takes about 1.6 off
// its height: the layout changes it by that much.
/**
 * Holds the allowing answer of a paired approval and, while it is held, runs `change` on its element in
 * the page: the function stands alone, since the page runs it without this file's names.
 */
async function holdWhile(page: Page, change: (element: Element) => void): Promise<void> {
  await openSheet(page, { width: 390, height: 844 }, APPROVAL)
  await recordAnswers(page)
  await page.waitForTimeout(AFTER_THE_TIME)
  const allow = page.locator('.approval-pair [data-option]').last()
  await holdOn(page, allow, () => allow.evaluate(change))
}

test('an answer that the layout moves by as little as its pressed scale changes it, while it is held: the press sends nothing and the line says so', async ({
  page
}) => {
  await holdWhile(page, (element) => {
    const { style } = element as HTMLElement
    style.position = 'relative'
    style.top = `${String(element.getBoundingClientRect().height * 0.03)}px`
  })
  await expect(refusedLine(page), 'the refused press says so').toBeVisible()
  expect(await sent(page), 'nothing was sent').toBe(0)
})

test('an answer that the layout grows by as little as its pressed scale changes it, while it is held: the press sends nothing and the line says so', async ({
  page
}) => {
  await holdWhile(page, (element) => {
    const { style } = element as HTMLElement
    const height = element.getBoundingClientRect().height
    style.minHeight = `${String(height / 0.97 + height * 0.03)}px`
  })
  await expect(refusedLine(page), 'the refused press says so').toBeVisible()
  expect(await sent(page), 'nothing was sent').toBe(0)
})

// The comparison of two readings of an answer's rectangles has a tolerance of a quarter of a pixel
// (`SAME_PLACE`): a shift of a tenth of a pixel under a held press is reading noise, and the press sends
// one; a shift of a pixel is a movement, and the press sends nothing.
test('an answer that is shifted by a tenth of a pixel while it is held: the press sends one', async ({ page }) => {
  await holdWhile(page, (element) => {
    const { style } = element as HTMLElement
    style.position = 'relative'
    style.top = '0.1px'
  })
  await expect.poll(() => sent(page), { message: 'a shift under the tolerance is no movement, and the press sends one' }).toBe(1)
})

test('an answer that is shifted by a pixel while it is held: the press sends nothing and the line says so', async ({ page }) => {
  await holdWhile(page, (element) => {
    const { style } = element as HTMLElement
    style.position = 'relative'
    style.top = '1px'
  })
  await expect(refusedLine(page), 'the refused press says so').toBeVisible()
  expect(await sent(page), 'nothing was sent').toBe(0)
})

test('a press that begins on a cut set and ends after the set is whole again sends nothing', async ({ page }) => {
  await openSheet(page, { width: 390, height: 844 }, APPROVAL)
  await recordAnswers(page)
  await page.waitForTimeout(AFTER_THE_TIME)
  const at = await page.locator('.approval-pair [data-option]').last().boundingBox()
  if (at === null) throw new Error('the allowing answer has no box')
  // The allowing answer's lower edge lies out of the room that a person sees when the press begins.
  await cutOut(page, 'allow')
  await page.mouse.move(at.x + at.width / 2, at.y + at.height / 2)
  await page.mouse.down()
  // Between the press and its release the room is whole again: what the release alone sees is complete.
  await page.evaluate(() => {
    delete (window as unknown as { visualViewport?: unknown }).visualViewport
  })
  await page.mouse.up()
  expect(await sent(page), 'a press that began on a cut set sends nothing, whatever its release sees').toBe(0)
  await expect(refusedLine(page), 'the refused press says so').toBeVisible()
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
    // Both states are seen: this screen at the largest text does not fit the block, the other does.
    expect(state.fit, 'the block fits the room only on the larger screen').toBe(size.scale === 1 ? 'fits' : 'scrolls')
    expect(state.refuse, 'the refusal is drawn as the pair draws it').toBe(state.fit === 'fits' ? 'refuse' : 'neutral')
    expect(state.allow, 'the allowing answer is strong only where the block fits').toBe(state.fit === 'fits' ? 'strong' : 'neutral')
  })
}

// The exact stops at the edge of the room: a part cut by a pixel and a half is out of it (the tolerance is
// one pixel), so a press sends nothing and the line says so; a part cut by half a pixel is whole, so the
// press sends one. A part cannot be placed to a hundredth of a pixel in a page, so each side keeps half a
// pixel of margin from the tolerance.
for (const part of ['sentence', 'allow', 'refuse'] as const) {
  test(`a paired approval with its ${part} cut by a pixel and a half: a press on the allowing answer sends nothing and the line says so`, async ({
    page
  }) => {
    await openSheet(page, { width: 390, height: 844 }, APPROVAL)
    await recordAnswers(page)
    await page.waitForTimeout(AFTER_THE_TIME)
    await cutOut(page, part, 1.5)
    await page.locator('.approval-pair [data-option]').last().evaluate((element) => (element as HTMLElement).click())
    await expect(refusedLine(page), 'the refused press says so').toBeVisible()
    expect(await sent(page), 'nothing was sent').toBe(0)
  })

  test(`a paired approval with its ${part} cut by half a pixel: the press on the allowing answer sends one`, async ({ page }) => {
    await openSheet(page, { width: 390, height: 844 }, APPROVAL)
    await recordAnswers(page)
    await page.waitForTimeout(AFTER_THE_TIME)
    await cutOut(page, part, 0.5)
    await pressAllow(page, 'fits')
    await expect.poll(() => sent(page), { message: 'a part within the tolerance is whole, and the press sends one' }).toBe(1)
  })
}

// The safety sentence sticks at the top edge of what is seen and covers what goes by under it. At the end of
// the sheet's scroll the first answer of the block lies under it: a finger on it meets the sentence, so a
// pointer's press sends nothing. A press with no pointer reaches the answer: the sheet scrolls it out from
// under the sentence and says that the answers show in full. Only where no scroll can make it whole (a room
// shorter than the answer) does the sheet say why none helps.
test('an answer that the stuck sentence covers: a press with no pointer brings it out from under the sentence, and only a room too small for it says that there is no room', async ({
  page
}) => {
  await withSystemTextScale(page, LARGEST)
  await openSheet(page, { width: 320, height: 568 }, APPROVAL)
  await recordAnswers(page)
  await scrollSheet(page, 'end')
  await page.waitForTimeout(AFTER_THE_TIME)
  const first = page.locator('[data-testid="needs-you-foot"] [data-option]').first()
  const standsAt = () =>
    first.evaluate((element) => {
      const at = element.getBoundingClientRect()
      const hit = document.elementFromPoint((at.left + at.right) / 2, (at.top + at.bottom) / 2)
      const sentence = document.querySelector('[data-testid="approval-authority"]')
      if (sentence === null) throw new Error('the sentence is not drawn')
      return {
        found: hit !== null && element.contains(hit),
        underTheSentence: at.top < sentence.getBoundingClientRect().bottom - 1
      }
    })
  expect(await standsAt(), 'at the sheet end the first answer lies under the sentence, and a finger meets the sentence').toEqual({
    found: false,
    underTheSentence: true
  })
  await first.evaluate((element) => (element as HTMLElement).click())
  await expect(refusedLine(page), 'the refused press says so').toBeVisible()
  expect(await refusedLine(page).innerText(), 'a scroll frees the answer, so the sheet does not say to turn the phone').not.toMatch(
    /Turn the phone upright/
  )
  expect(await refusedLine(page).innerText(), 'the line says that the answers show in full').toMatch(/now show in full/)
  expect(await standsAt(), 'the answer is then whole under the sentence, and a finger finds it').toEqual({
    found: true,
    underTheSentence: false
  })
  // A room shorter than the answer on an upright screen, with no keyboard: no scroll makes it whole, and the
  // sheet says that there is no room. The visual viewport begins 20 pixels above the screen's lower edge.
  await page.waitForTimeout(AFTER_THE_TIME)
  await page.evaluate(() => {
    const viewport = {
      offsetLeft: 0,
      offsetTop: window.innerHeight - 20,
      width: window.innerWidth,
      height: window.innerHeight,
      scale: 1,
      addEventListener: () => undefined,
      removeEventListener: () => undefined
    }
    Object.defineProperty(window, 'visualViewport', { configurable: true, value: viewport })
  })
  await first.evaluate((element) => (element as HTMLElement).click())
  await expect(refusedLine(page), 'a room too small for the answer says that there is no room').toContainText(
    'There is no room to answer here.'
  )
  expect(await sent(page), 'nothing was sent').toBe(0)
})

// Where no scroll can make the set whole, the line says why. On a screen that is wider than it is high it says
// to turn the phone; on an upright screen where a keyboard takes the room it says to close the keyboard; on an
// upright screen with neither it says that there is no room. The two that stand where the way to the terminal
// is, draw that control beside the words; the keyboard's line has none. Nothing is sent in any of them.
test('a press where no scroll helps says why: to turn the phone on its side, to close the keyboard upright with one, that there is no room upright with neither', async ({
  page
}) => {
  test.setTimeout(90_000)
  const lines = [
    { when: 'on its side', size: { width: 844, height: 390 }, cut: 'side', words: 'Turn the phone upright to answer.', terminal: true },
    {
      when: 'upright with a keyboard',
      size: { width: 390, height: 844 },
      cut: 'keyboard',
      words: 'Close the keyboard to send your answer.',
      terminal: false
    },
    {
      when: 'upright with a small room and no keyboard',
      size: { width: 390, height: 844 },
      cut: 'side',
      words: 'There is no room to answer here.',
      terminal: true
    }
  ] as const
  for (const line of lines) {
    await openSheet(page, line.size, APPROVAL)
    await recordAnswers(page)
    await page.waitForTimeout(AFTER_THE_TIME)
    if (line.cut === 'side') {
      // Both answers of the pair are cut at the side: no scroll mends it, and no keyboard is there.
      await cutOut(page, 'refuse')
    } else {
      // A visual viewport that a keyboard shortens to less than the height of an answer.
      await page.evaluate(() => {
        const viewport = {
          offsetLeft: 0,
          offsetTop: 0,
          width: window.innerWidth,
          height: 20,
          scale: 1,
          addEventListener: () => undefined,
          removeEventListener: () => undefined
        }
        Object.defineProperty(window, 'visualViewport', { configurable: true, value: viewport })
      })
    }
    await page.locator('.approval-pair [data-option]').last().evaluate((element) => (element as HTMLElement).click())
    await expect(refusedLine(page), `${line.when}: the line says why`).toContainText(line.words)
    await expect(
      refusedLine(page).getByRole('button', { name: 'Open terminal' }),
      `${line.when}: the way to the terminal stands in the line only where it should`
    ).toHaveCount(line.terminal ? 1 : 0)
    expect(await sent(page), `${line.when}: nothing was sent`).toBe(0)
  }
})

// The sentence stands in its place below the room, and the allowing answer is out of view: a press with no
// pointer scrolls the set in under the sentence once, and the sheet does not say to turn the phone.
test('an answer out of view with the sheet at its start and the sentence in its place: a press with no pointer brings the set into the room below the sentence, and the sheet does not say to turn the phone', async ({
  page
}) => {
  await withSystemTextScale(page, LARGEST)
  await openSheet(page, { width: 320, height: 568 }, APPROVAL)
  await recordAnswers(page)
  await scrollSheet(page, 'start')
  await page.waitForTimeout(AFTER_THE_TIME)
  const allow = page.locator('.approval-pair [data-option]').last()
  const reading = () =>
    allow.evaluate((element) => {
      const at = element.getBoundingClientRect()
      const sentence = document.querySelector('[data-testid="approval-authority"]')
      const grip = document.querySelector('.sheet-grip')
      if (sentence === null || grip === null) throw new Error('the sheet is not drawn')
      const hit = document.elementFromPoint((at.left + at.right) / 2, (at.top + at.bottom) / 2)
      return {
        found: hit !== null && element.contains(hit),
        belowTheSentence: at.top >= sentence.getBoundingClientRect().bottom - 1,
        sentenceStuck: sentence.getBoundingClientRect().top <= grip.getBoundingClientRect().bottom + 1
      }
    })
  expect(await reading(), 'at the start the answer is out of view and the sentence is not stuck').toMatchObject({
    found: false,
    sentenceStuck: false
  })
  await allow.evaluate((element) => (element as HTMLElement).click())
  await expect(refusedLine(page), 'the refused press says so').toBeVisible()
  expect(await refusedLine(page).innerText(), 'a scroll brings the set in, so the sheet does not say to turn the phone').not.toMatch(
    /Turn the phone upright/
  )
  expect(await refusedLine(page).innerText(), 'the line says that the answers show in full').toMatch(/now show in full/)
  expect(await reading(), 'the answer is then below the sentence, and a finger finds it').toMatchObject({
    found: true,
    belowTheSentence: true
  })
  expect(await whole(page), 'the set is whole in the room').toMatchObject({ allow: true, refuse: true, sentence: true })
  expect(await sent(page), 'nothing was sent').toBe(0)
})

test("a computer named by 63 characters at 320 by 568 and the largest text: one scroll reaches the head's last word and the request's first line, and the allowing answer sends one", async ({
  page
}) => {
  const name = `${'desk '.repeat(11)}lastword`
  expect(name.length, 'the name has 63 characters').toBe(63)
  await withSystemTextScale(page, LARGEST)
  await openSheet(page, { width: 320, height: 568 }, APPROVAL, async () => {
    // The computer that the request is from is the host in use: the head names it.
    await page.evaluate((computer) => {
      window.krTestHost?.setHostInUse({ kind: 'paired', reference: 'studio-reference', name: computer })
    }, name)
  })
  await defineSeenRoom(page)
  // The head's last word, and the request's first line, each brought into the room that a person sees by the
  // sheet's scroll alone, and found at its centre.
  const reach = (scope: string, word: string | null) =>
    page.evaluate(
      ({ within, last }) => {
        const { seen } = window as unknown as { seen: SeenRoom }
        const sheet = document.querySelector<HTMLElement>('.sheet')
        const root = document.querySelector<HTMLElement>(within)
        if (sheet === null || root === null) throw new Error('the part is not drawn')
        const rangeOf = (): Range => {
          const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT)
          const range = document.createRange()
          for (let node = walker.nextNode(); node !== null; node = walker.nextNode()) {
            const text = node.textContent ?? ''
            const at = last === null ? (text.trim() === '' ? -1 : 0) : text.indexOf(last)
            if (at >= 0) {
              range.setStart(node, at)
              range.setEnd(node, last === null ? Math.min(1, text.length) : at + last.length)
              return range
            }
          }
          throw new Error('the part holds no such words')
        }
        sheet.scrollTop = 0
        const view = seen.room(root)
        const before = rangeOf().getBoundingClientRect()
        if (before.top < view.top - 1 || before.bottom > view.bottom + 1) {
          sheet.scrollTop += (before.top + before.bottom) / 2 - (view.top + view.bottom) / 2
        }
        const at = rangeOf().getBoundingClientRect()
        const hit = document.elementFromPoint(at.left + at.width / 2, at.top + at.height / 2)
        return { whole: seen.inside(at, root), found: hit !== null && root.contains(hit) }
      },
      { within: scope, last: word }
    )
  expect(await reach('.sheet > .dialog-header', 'lastword'), "the head's last word is reached, whole and found").toEqual({
    whole: true,
    found: true
  })
  expect(
    await reach('[data-testid="approval"] h3', null),
    "the request's first line is reached, whole and found"
  ).toEqual({ whole: true, found: true })
  await recordAnswers(page)
  await scrollSheet(page, 'end')
  await page.waitForTimeout(AFTER_THE_TIME)
  expect(await whole(page), 'the set is whole at the sheet end').toMatchObject({ allow: true, refuse: true, sentence: true })
  await pressAllow(page, 'scrolls')
  await expect.poll(() => sent(page), { message: 'the press on the allowing answer sends one' }).toBe(1)
})

test('Android keyboard resize gives a refused answer the keyboard instruction', async ({ page }) => {
  await withSystemTextScale(page, LARGEST)
  await openSheet(page, { width: 320, height: 568 }, QUESTION, undefined, 'android')
  await page.getByRole('radio', { name: 'Something else' }).last().check()
  const field = page.getByLabel('What you would say instead')
  const sheet = page.getByTestId('needs-you-sheet')
  const send = page.getByTestId('question-send')
  await field.fill('Other')
  await expect(sheet).not.toHaveAttribute('data-keyboard')
  await androidWindow(page, 298, true)
  await expect.soft(sheet, 'Android answer keyboard state').toHaveAttribute('data-keyboard', 'up')
  await expect(sheet).toHaveAttribute('data-settled', 'true')
  await send.scrollIntoViewIfNeeded()
  await expect(send).toBeInViewport({ ratio: 0.99 })
  await recordAnswers(page)
  await androidWindow(page, 44, true)
  // A resize can move the answer after the sheet settles. Wait for both clocks before the one press.
  await expect(sheet).toHaveAttribute('data-settled', 'true')
  await expect(page.getByTestId('sheet')).toHaveAttribute('data-presentation', 'here')
  await send.evaluate((node, interval) => new Promise<void>((resolve, reject) => {
    const start = performance.now()
    let since = start
    let previous = ''
    const frame = (now: number) => {
      const box = node.getBoundingClientRect()
      const current = [box.top, box.left, box.width, box.height].join(',')
      if (current !== previous) since = now
      previous = current
      if (now - start > 5000) reject(new Error('Send answer did not settle after keyboard resize'))
      else if (now - since >= interval) resolve()
      else requestAnimationFrame(frame)
    }
    requestAnimationFrame(frame)
  }), AFTER_THE_TIME)
  await expect(sheet).toHaveAttribute('data-settled', 'true')
  expect((await whole(page)).send).toBe(false)
  await expect(send).toBeEnabled()
  await send.evaluate((node) => (node as HTMLElement).click())
  await expect(refusedLine(page), 'Android refusal names the keyboard').toContainText('Close the keyboard to send your answer.')
  await expect(page.getByTestId('needs-you-locked')).toHaveCount(0)
  await androidWindow(page, 568, false)
  await expect(sheet).not.toHaveAttribute('data-keyboard')
  await expect(field).toHaveValue('Other')
  expect(await sent(page), 'the refused answer never reached the host').toBe(0)
})
