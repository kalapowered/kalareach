/**
 * A message in passing covers no control.
 *
 * An answer given out of contact is kept, and the app says so in a message that stands for a few
 * seconds: first inside the sheet that holds the question, then, once the sheet is closed, over the
 * place. While it stands, what lies at the centre of each control is that control, at the largest text
 * on a screen 390 and on one 320 points wide: the sheet's close control, the controls of its body and
 * of its foot, the message's own Dismiss, and, in the place, 'Review' of the kept answers. A control
 * is first brought into view by scrolling the box that holds it, as a finger or the focus does.
 */

import { Buffer } from 'node:buffer'
import { platform } from 'node:os'

import { expect, test, type Locator, type Page } from './page-errors'

import { pressAnswer } from './answer-press'
import { PRESENTATION_DEADLINE } from './bounds'
import { screenshotPath } from './evidence'
import { keyboard } from './keyboard'
import { raiseRequests } from './phone-sizes'

/** The largest accessibility size's body text, 53 points, against 17 at the default setting. */
const LARGEST = 53 / 17

const SCREENS = [
  { width: 390, height: 844 },
  { width: 320, height: 568 }
] as const

/** What a person presses or focuses under a root. */
const CONTROLS = ':is(button, input, textarea, summary, [tabindex="0"])'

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

/**
 * How many controls `selector` finds, and which of them have something else at their centre, each with
 * what lies there. Each is first brought into view, in the box that scrolls it, as a finger would: to
 * the nearest edge ('nearest') or to the top of the box ('start'); with 'none' nothing is scrolled,
 * for what is fixed.
 */
function hitTest(
  page: Page,
  selector: string,
  align: 'nearest' | 'start' | 'none'
): Promise<{ readonly count: number; readonly covered: string[] }> {
  return page.evaluate(
    ({ selector: controls, align: block }) => {
      const covered: string[] = []
      const name = (element: Element): string =>
        `${element.tagName.toLowerCase()}.${element.getAttribute('class') ?? ''}[${(element.getAttribute('aria-label') ?? element.textContent ?? '').trim().slice(0, 24)}]`
      let count = 0
      for (const element of Array.from(document.querySelectorAll<HTMLElement>(controls))) {
        const size = element.getBoundingClientRect()
        // What has no box is not drawn: it has no place to be covered in.
        if (size.width === 0 && size.height === 0) continue
        count += 1
        if (block !== 'none') element.scrollIntoView({ block, inline: 'nearest' })
        const box = element.getBoundingClientRect()
        const at = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2)
        if (at === null || !(at === element || element.contains(at))) {
          covered.push(`${name(element)} has ${at === null ? 'nothing' : name(at)} at its centre`)
        }
      }
      return { count, covered }
    },
    { selector, align }
  )
}

for (const surface of ['ios', 'android'] as const) {
  for (const screen of SCREENS) {
    test(`the message of a kept answer covers no control, on ${surface} at ${String(screen.width)} by ${String(screen.height)} with the largest text`, async ({
      page
    }) => {
      await withSystemTextScale(page, LARGEST)
      await page.setViewportSize(screen)
      await page.goto(`/harness.html?surface=${surface}&tab=attention`)
      await page.locator('[data-attention^="attention.pending_input"]').click()
      await expect(page.getByTestId('question').first()).toBeVisible()
      await expect(page.getByTestId('sheet')).toHaveAttribute('data-presentation', 'here', {
        timeout: PRESENTATION_DEADLINE
      })

      // The answer is given while the host cannot be reached: it is kept, and the message says so.
      await page.getByTestId('question').first().getByRole('radio').first().check()
      await page.evaluate(() => {
        window.krTestHost?.questions.setReachable(false)
      })
      // The sheet takes the form that the size gives it. Where it scrolls, Send answer is brought into view by a
      // wheel, as a person does, and the answers of the foot take a press only after they have stood still: the
      // sheet's mark, and the settle time that the scroll starts again for this answer. The press is held for the
      // length of a tap.
      const send = page.getByTestId('needs-you-foot').getByRole('button', { name: 'Send answer' })
      // When the press began, on the page's own clock and by the event's own stamp, for the failure's message.
      await page.evaluate(() => {
        const downs: string[] = []
        ;(window as unknown as { downs: string[] }).downs = downs
        document.addEventListener(
          'pointerdown',
          (event) => {
            downs.push(`stamp ${event.timeStamp.toFixed(0)}, now ${performance.now().toFixed(0)}`)
          },
          true
        )
      })
      const shown = await pressAnswer(page, send)
      // What the sheet says of the press, so that a press that it refused shows in the failure's own words.
      const onThePage = await page.evaluate(() => {
        const sheet = document.querySelector<HTMLElement>('.sheet')
        const answer = document.querySelector<HTMLElement>('[data-testid="question-send"]')
        const line = document.querySelector('[data-testid="needs-you-refused"]')
        const at = answer?.getBoundingClientRect()
        const clip = sheet?.getBoundingClientRect()
        return {
          refused: line?.textContent?.trim() ?? null,
          settled: document.querySelector('[data-testid="needs-you-sheet"]')?.getAttribute('data-settled') ?? null,
          scrollTop: sheet?.scrollTop ?? null,
          send: at === undefined ? null : [at.top, at.bottom],
          sheet: clip === undefined ? null : [clip.top, clip.bottom],
          screen: [window.innerHeight, window.visualViewport?.height ?? null],
          downs: (window as unknown as { downs: string[] }).downs
        }
      })
      const facts = JSON.stringify({ ...onThePage, form: shown.form, wheelSteps: shown.steps, movedAt: shown.moves })
      const message = page.locator('.sheet .toast')
      await expect(message, `the message stands in the sheet ${facts}`).toContainText('The host did not confirm that')
      await expect(message.getByRole('button', { name: 'Dismiss' })).toBeVisible()
      // The pointer on the message keeps it standing while the hit tests run.
      await message.locator('.toast-text').hover()

      // The close control, the radios, Send, 'Open the session' and the message's Dismiss at least.
      const inSheet = await hitTest(page, `.sheet ${CONTROLS}`, 'nearest')
      expect(inSheet.count, 'controls found in the sheet').toBeGreaterThanOrEqual(5)
      expect(inSheet.covered, 'controls of the sheet with something else at their centre').toEqual([])

      // The sheet is closed, and the message goes on to stand over the place.
      await page.getByRole('button', { name: 'Close item' }).click()
      await expect
        .poll(() => page.evaluate(() => document.querySelector('[data-testid="sheet"]') === null), {
          message: 'the question sheet is taken away after Close item',
          timeout: PRESENTATION_DEADLINE
        })
        .toBe(true)
      const over = page.locator('.m-shell > .toast')
      await expect(over, 'the message stands over the place').toContainText('The host did not confirm that')
      await over.locator('.toast-text').hover()

      // What is fixed is clear of the message with no scroll: the top bar, the tab bar and the
      // message's own controls.
      const fixed = await hitTest(
        page,
        '.m-topbar button, .m-tabbar button, .m-shell > .toast :is(button, [tabindex="0"])',
        'none'
      )
      expect(fixed.count, 'fixed controls found').toBeGreaterThanOrEqual(4)
      expect(fixed.covered, 'fixed controls with something else at their centre').toEqual([])

      // 'Review' of the kept answers, with its centre at the top of the scroller, is clear of the
      // message. What else the place holds lies under a message that stands over it, as under any
      // message over a page, and is reached when the message has gone.
      const top = await hitTest(page, '[data-testid="kept-answers-summary"] button', 'start')
      expect(top.count, "'Review' of the kept answers is found").toBeGreaterThanOrEqual(1)
      expect(top.covered, "'Review' of the kept answers with something else at its centre").toEqual([])
    })
  }
}

/*
 * The message stands at the foot of the place.
 *
 * Over the place, the message rests directly above the tab bar, inside the side gutters, below the
 * header and the chips; it takes two fifths of the place at most; the list ends above it, so that the
 * last card comes whole into view; a press that lands on it reaches nothing under it, while it stands
 * and while it leaves; and it moves by `transform` and `opacity` only, in 200 ms at most, with the
 * look's ease-out curve, and by `opacity` alone with reduced motion.
 */

/** The words of the message that a kept answer raises. */
const KEPT = 'The host did not confirm that'

/** The screens and text sizes whose geometry is read, and the narrowest one on the other surface. */
const PLACES = [
  { surface: 'ios', screen: SCREENS[0], scale: 1, text: 'the default text' },
  { surface: 'ios', screen: SCREENS[0], scale: LARGEST, text: 'the largest text' },
  { surface: 'ios', screen: SCREENS[1], scale: 1, text: 'the default text' },
  { surface: 'ios', screen: SCREENS[1], scale: LARGEST, text: 'the largest text' },
  { surface: 'android', screen: SCREENS[1], scale: LARGEST, text: 'the largest text' }
] as const

/** Opens the place with three decisions waiting, which it draws as compact lines. */
async function openThreeWaiting(
  page: Page,
  surface: 'ios' | 'android',
  screen: { readonly width: number; readonly height: number },
  scale: number
): Promise<void> {
  await withSystemTextScale(page, scale)
  await page.setViewportSize(screen)
  await page.goto(`/harness.html?surface=${surface}&tab=attention`)
  await page.locator('.nu-card').first().waitFor()
  await raiseRequests(page, 1)
  await expect(page.locator('.nu-line').first()).toBeVisible()
}

/**
 * Gives an answer while the host cannot be reached, closes the sheet, and returns the message that
 * then stands over the place, held where it is by the pointer resting on its words.
 */
async function keepAnAnswer(page: Page): Promise<Locator> {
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
  await expect(page.locator('.sheet .toast')).toContainText(KEPT)
  await page.getByRole('button', { name: 'Close item' }).click()
  await expect
    .poll(() => page.evaluate(() => document.querySelector('[data-testid="sheet"]') === null), {
      message: 'the question sheet is taken away after Close item',
      timeout: PRESENTATION_DEADLINE
    })
    .toBe(true)
  const over = page.locator('.m-shell > .toast')
  await expect(over, 'the message stands over the place').toContainText(KEPT)
  // The pointer is moved to the words once the message has come to rest, with no check of what
  // receives it, so that the case that tests what a press reaches meets the page as it is.
  await atRest(page)
  const words = await over.locator('.toast-text').boundingBox()
  if (words === null) throw new Error('the message has no words drawn')
  await page.mouse.move(words.x + words.width / 2, words.y + words.height / 2)
  return over
}

/** Lets the page draw for a short, fixed time, so that what a press set going has had its turn. */
function settle(page: Page): Promise<void> {
  return page.evaluate(
    () =>
      new Promise<void>((done) => {
        requestAnimationFrame(() => {
          requestAnimationFrame(() => {
            setTimeout(done, 400)
          })
        })
      })
  )
}

/** Waits, two seconds at most, until the message's entrance has run, so that a picture shows it at rest. */
function atRest(page: Page): Promise<void> {
  return page.evaluate(async () => {
    const cut = new Promise<void>((done) => {
      setTimeout(done, 2000)
    })
    // A transition starts on the frame after the card is drawn: look for it from the second frame on.
    await new Promise<void>((done) => {
      requestAnimationFrame(() => {
        requestAnimationFrame(() => {
          done()
        })
      })
    })
    const runs = (document.querySelector('.m-shell > .toast')?.getAnimations() ?? []).map((each) =>
      each.finished.then(
        () => undefined,
        () => undefined
      )
    )
    await Promise.race([Promise.all(runs), cut])
  })
}

/**
 * Starts to read, on every frame, how far the message's foot reaches below the top of `under` (the
 * tab bar, or the composer), and the rectangle of each element of `same`, for as long as the page is
 * read. `watchedWay` stops the reading and returns the worst reach and every element of `same` whose
 * rectangle took more than one value, so that the message's whole way, from the first frame of its
 * coming to the last frame of its going, is held to one bound and not only the moment it rests.
 *
 * A box that holds rows of its own which change by their own cause (the composer holds the draft's upload
 * row, whose line the host's finish changes) is read with the height of the elements that match `rows`
 * inside it taken out: what the message pushes still shows, and what the row does with its own words does not.
 */
function watchWay(page: Page, under: string, same: readonly string[] = [], rows: string | null = null): Promise<void> {
  return page.evaluate(
    ({ selector, fixed, own }) => {
      const seen = { worst: Number.NEGATIVE_INFINITY, frames: 0, stop: false, boxes: {} as Record<string, string[]> }
      ;(window as unknown as { krWay?: typeof seen }).krWay = seen
      const frame = () => {
        const toast = document.querySelector('.m-shell > .toast')
        const below = document.querySelector(selector)
        if (toast !== null && below !== null) {
          seen.worst = Math.max(seen.worst, toast.getBoundingClientRect().bottom - below.getBoundingClientRect().top)
          seen.frames += 1
        }
        for (const each of fixed) {
          const element = document.querySelector(each)
          const drawn = element?.getBoundingClientRect()
          let left = drawn?.left ?? 0
          let top = drawn?.top ?? 0
          let width = drawn?.width ?? 0
          let height = drawn?.height ?? 0
          if (element !== null && drawn !== undefined) {
            // The box that the layout gives the element, not the one it is drawn in: a control that is pressed is
            // drawn smaller (a scale about its centre, which the press gives Send), and that is no move of it.
            const transform = getComputedStyle(element).transform
            const matrix = transform === 'none' ? new DOMMatrixReadOnly() : new DOMMatrixReadOnly(transform)
            width = drawn.width / (matrix.a === 0 ? 1 : matrix.a)
            height = drawn.height / (matrix.d === 0 ? 1 : matrix.d)
            left = drawn.x + drawn.width / 2 - matrix.e - width / 2
            top = drawn.y + drawn.height / 2 - matrix.f - height / 2
            if (own !== null) {
              for (const row of Array.from(element.querySelectorAll(own))) height -= row.getBoundingClientRect().height
            }
          }
          // The layout works in sixty-fourths of a pixel: the values are put on that grid, so that the division
          // that takes a scale off cannot tip a value over a rounding edge.
          const text =
            drawn === undefined
              ? 'none'
              : [left, top, width, height].map((value) => (Math.round(value * 64) / 64).toFixed(2)).join(',')
          const values = (seen.boxes[each] ??= [])
          if (!values.includes(text)) values.push(text)
        }
        if (!seen.stop) requestAnimationFrame(frame)
      }
      requestAnimationFrame(frame)
    },
    { selector: under, fixed: same, own: rows }
  )
}

/** The reading that `watchWay` started, stopped: the worst reach of the message's foot, the frames read, and what moved. */
function watchedWay(page: Page): Promise<{ readonly worst: number; readonly frames: number; readonly moved: string[] }> {
  return page.evaluate(() => {
    const seen = (
      window as unknown as { krWay?: { worst: number; frames: number; stop: boolean; boxes: Record<string, string[]> } }
    ).krWay
    if (seen === undefined) throw new Error('no reading of the message was started')
    seen.stop = true
    const moved = Object.entries(seen.boxes)
      .filter(([, values]) => values.length !== 1)
      .map(([each, values]) => `${each}: ${values.join(' | ')}`)
    return { worst: seen.worst, frames: seen.frames, moved }
  })
}

/**
 * Where the message stands against the bars, the chips and the list: first with the chips brought to
 * the top of the place (as far as the place scrolls), then with the place scrolled to its end.
 */
function readPlace(page: Page) {
  return page.evaluate(() => {
    const edges = (box: DOMRect) => ({ left: box.left, right: box.right, top: box.top, bottom: box.bottom })
    const find = (selector: string): HTMLElement => {
      const found = document.querySelector<HTMLElement>(selector)
      if (found === null) throw new Error(`nothing matches ${selector}`)
      return found
    }
    const toast = find('.m-shell > .toast')
    const words = find('.m-shell > .toast .toast-text')
    const main = find('.m-main')
    const head = find('.m-topbar')
    const bar = find('.m-tabbar')
    const first = find('[data-testid="needs-you-list"] > li')
    const chips = Array.from(document.querySelectorAll<HTMLElement>('.m-filter'))
    const firstChip = chips[0]
    if (firstChip === undefined) throw new Error('the place holds no chips')
    const contentBottom = (): number =>
      Math.max(
        ...Array.from(main.children)
          .filter((each) => each.getBoundingClientRect().height > 0 && !each.classList.contains('visually-hidden'))
          .map((each) => each.getBoundingClientRect().bottom)
      )
    main.scrollTo({ top: main.scrollTop + firstChip.getBoundingClientRect().top - main.getBoundingClientRect().top, behavior: 'instant' })
    const title = first.querySelector<HTMLElement>('.nu-title, .nu-line-title')
    const inset = getComputedStyle(main)
    const seen = {
      head: edges(head.getBoundingClientRect()),
      bar: edges(bar.getBoundingClientRect()),
      place: edges(main.getBoundingClientRect()),
      insetLeft: Number.parseFloat(inset.paddingLeft),
      insetRight: Number.parseFloat(inset.paddingRight),
      scrollbar: main.offsetWidth - main.clientWidth,
      toast: edges(toast.getBoundingClientRect()),
      sideways: words.scrollWidth - words.clientWidth,
      chipsBottom: Math.max(...chips.map((each) => each.getBoundingClientRect().bottom)),
      titleBottom: null as number | null,
      rem: Number.parseFloat(getComputedStyle(document.documentElement).fontSize),
      endBottom: 0
    }
    // The first card is then brought to the top of the place, and the first line of its title read.
    main.scrollTo({ top: main.scrollTop + first.getBoundingClientRect().top - main.getBoundingClientRect().top, behavior: 'instant' })
    if (title !== null) {
      const lines = document.createRange()
      lines.selectNodeContents(title)
      seen.titleBottom = lines.getClientRects()[0]?.bottom ?? null
    }
    main.scrollTo({ top: main.scrollHeight, behavior: 'instant' })
    seen.endBottom = contentBottom()
    return seen
  })
}

for (const place of PLACES) {
  const { width, height } = place.screen
  test(`the message over the place rests above the tab bar, inside the gutters and clear of the list on ${place.surface} at ${String(width)} by ${String(height)} with ${place.text}`, async ({
    page
  }) => {
    await openThreeWaiting(page, place.surface, place.screen, place.scale)
    await keepAnAnswer(page)
    const seen = await readPlace(page)
    const room = seen.bar.top - seen.head.bottom

    // Between the bars: never over the header or the last row of chips, never over the tab bar, and
    // directly above it.
    expect(seen.toast.top, 'the message lies below the header').toBeGreaterThanOrEqual(seen.head.bottom - 0.5)
    expect(seen.toast.top, 'the message lies below the last row of chips').toBeGreaterThanOrEqual(seen.chipsBottom - 0.5)
    expect(seen.toast.bottom, 'the message lies above the tab bar').toBeLessThanOrEqual(seen.bar.top + 0.5)
    expect(seen.bar.top - seen.toast.bottom, 'the message rests directly above the tab bar').toBeLessThanOrEqual(1.5 * seen.rem)

    // The first card, brought to the top of the place, has the first line of its title above the message.
    expect(seen.titleBottom, "the first card's title is found").not.toBeNull()
    if (seen.titleBottom !== null) {
      expect(seen.titleBottom, "the first line of the first card's title lies above the message").toBeLessThanOrEqual(seen.toast.top + 0.5)
    }

    // Its size: inside the side gutters, wrapping its words, two fifths of the place at most.
    const slack = seen.scrollbar + 1
    expect(Math.abs(seen.toast.left - (seen.place.left + seen.insetLeft)), 'the message starts at the left gutter').toBeLessThanOrEqual(slack)
    expect(Math.abs(seen.toast.right - (seen.place.right - seen.insetRight)), 'the message ends at the right gutter').toBeLessThanOrEqual(slack)
    expect(seen.sideways, 'the words wrap and are not cut at the side').toBeLessThanOrEqual(1)
    expect(seen.toast.bottom - seen.toast.top, 'the message takes two fifths of the place at most').toBeLessThanOrEqual(0.4 * room + 0.5)

    // The list ends above it: with the place scrolled to its end the last card lies whole above it.
    expect(seen.endBottom, 'the last card lies above the message at the end of the place').toBeLessThanOrEqual(seen.toast.top + 0.5)
  })
}

test('the message in passing lets no press through to the place', async ({ page }) => {
  await openThreeWaiting(page, 'ios', SCREENS[1], LARGEST)
  // The place ends above the message, so that no card lies under it while it stands. The case takes
  // that room away to put a card under the message: the claim is what a press on the message reaches
  // when a card does lie there.
  await page.addStyleTag({ content: '.m-main { padding-block-end: 0 !important; }' })
  const over = await keepAnAnswer(page)

  // The centre of the message's words, with a card's Review control brought to lie under it.
  const point = await page.evaluate(() => {
    const words = document.querySelector('.m-shell > .toast .toast-text')
    const main = document.querySelector<HTMLElement>('.m-main')
    if (words === null || main === null) throw new Error('the message or the place is not drawn')
    const at = words.getBoundingClientRect()
    const x = at.left + at.width / 2
    const y = at.top + at.height / 2
    const reach = main.scrollHeight - main.clientHeight
    for (const control of Array.from(main.querySelectorAll<HTMLElement>('[data-review]'))) {
      const box = control.getBoundingClientRect()
      const want = main.scrollTop + (box.top + box.height / 2 - y)
      if (want < 0 || want > reach) continue
      main.scrollTo({ top: want, behavior: 'instant' })
      const now = control.getBoundingClientRect()
      if (now.left <= x && x <= now.right && now.top <= y && y <= now.bottom) return { x, y }
    }
    return null
  })
  if (point === null) throw new Error('no Review control can be brought under the message')

  const sheets = page.locator('[role="dialog"]')
  expect(await sheets.count(), 'no sheet is open before the press').toBe(0)

  // While the message stands.
  await page.mouse.click(point.x, point.y)
  await settle(page)
  expect(await sheets.count(), 'a press on the message while it stands opens no card and no sheet').toBe(0)
  await expect(over, 'the message goes on standing after the press').toContainText(KEPT)

  // While it leaves: Dismiss starts the leaving, and its motion is made slow, so that it is drawn for
  // as long as the presses take.
  await page.addStyleTag({ content: '.m-shell > .toast { transition-duration: 4s !important; }' })
  await over.getByRole('button', { name: 'Dismiss' }).click()
  await expect(over, 'the message is leaving').toHaveAttribute('data-leaving', 'true')
  await page.mouse.click(point.x, point.y)
  await settle(page)
  expect(await sheets.count(), 'a press on the message while it leaves opens no card and no sheet').toBe(0)

  // The control: once the message is gone, the same press opens the card that lies under it.
  await expect(over, 'the message is gone').toHaveCount(0, { timeout: 10_000 })
  await page.mouse.click(point.x, point.y)
  await expect
    .poll(() => sheets.count(), { message: 'the same press opens a card once the message is gone', timeout: PRESENTATION_DEADLINE })
    .toBeGreaterThan(0)
})

test('a press on a tab and on a card outside the message still works while the message stands', async ({ page }) => {
  await openThreeWaiting(page, 'ios', SCREENS[0], 1)
  const over = await keepAnAnswer(page)

  for (const name of ['Sessions', 'Needs you']) {
    const tab = page.locator('.m-tabbar .m-tab', { hasText: name })
    await expect(over, `the message stands before the press on ${name}`).toContainText(KEPT)
    await tab.click()
    await expect(tab, `the press on ${name} is taken`).toHaveAttribute('aria-current', 'page')
  }

  // A card's Review control that lies whole between the header and the message.
  await expect(over, 'the message stands before the press on a card').toContainText(KEPT)
  const clear = await page.evaluate(() => {
    const toast = document.querySelector('.m-shell > .toast')
    const head = document.querySelector('.m-topbar')
    if (toast === null || head === null) throw new Error('the message or the header is not drawn')
    const above = toast.getBoundingClientRect().top
    const below = head.getBoundingClientRect().bottom
    return Array.from(document.querySelectorAll<HTMLElement>('.m-main [data-review]')).findIndex((control) => {
      const box = control.getBoundingClientRect()
      return box.top >= below && box.bottom <= above
    })
  })
  expect(clear, 'a Review control lies whole between the header and the message').toBeGreaterThanOrEqual(0)
  await page.locator('.m-main [data-review]').nth(clear).click()
  await expect(page.getByTestId('sheet'), 'the press on the card opens it').toBeVisible({ timeout: PRESENTATION_DEADLINE })
})

for (const place of [
  { surface: 'ios', screen: SCREENS[0], scale: 1, text: 'the default text' },
  { surface: 'android', screen: SCREENS[1], scale: LARGEST, text: 'the largest text' }
] as const) {
  test(`the message never lies over the tab bar while it comes and while it goes, on ${place.surface} at ${String(place.screen.width)} by ${String(place.screen.height)} with ${place.text}`, async ({
    page
  }) => {
    await openThreeWaiting(page, place.surface, place.screen, place.scale)
    // The motion is made slow, so that the page is read on many frames of the way in and of the way out.
    await page.addStyleTag({ content: '.m-shell > .toast { transition-duration: 4s !important; }' })
    await watchWay(page, '.m-tabbar')
    const over = await keepAnAnswer(page)
    await over.getByRole('button', { name: 'Dismiss' }).click()
    await expect(over, 'the message is gone').toHaveCount(0, { timeout: 10_000 })
    const way = await watchedWay(page)
    expect(way.frames, 'frames read over the way in, the rest and the way out').toBeGreaterThan(60)
    expect(way.worst, "the message's foot against the top of the tab bar, at its worst, in pixels").toBeLessThanOrEqual(0.5)
  })
}

/*
 * The session keeps its layout.
 *
 * The session fills its place, with the conversation or the terminal above the composer. A message
 * that comes, stands and goes changes none of their rectangles (a change of the terminal's size would
 * go to the host), and rests above the composer, over the last lines of what the person reads, so
 * that the field, Send, Interrupt and Attach stay where a finger finds them. A prompt too long to send
 * raises it: it is kept in the field, and the message says so.
 */

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** More than the 65,536 bytes that one prompt carries. */
const TOO_LONG_PROMPT = 'x'.repeat(70_000)

/** The words of the message that a prompt too long to send raises. */
const TOO_LONG = 'That is longer than one prompt carries'

const SESSION_SCREENS = [
  { surface: 'ios', screen: SCREENS[0], scale: 1, text: 'the default text' },
  { surface: 'ios', screen: SCREENS[1], scale: LARGEST, text: 'the largest text' }
] as const

/**
 * Opens the session on the phone with its conversation showing and the field under it, and waits until
 * the page holds still. While the field is empty and the host says that a turn runs, Stop stands in
 * Send's place, so Send is named for the reading only once the field holds a prompt. The terminal view
 * draws its dock in the composer's place: it has no field and no Send, so a prompt too long to send
 * cannot be written there.
 */
async function openSessionConversation(
  page: Page,
  surface: 'ios' | 'android',
  screen: { readonly width: number; readonly height: number },
  scale: number
): Promise<void> {
  await withSystemTextScale(page, scale)
  await page.setViewportSize(screen)
  await page.goto(`/harness.html?surface=${surface}&session=${SESSION}`)
  await page.getByRole('tab', { name: 'Chat' }).click()
  await expect(page.getByLabel('Message this session')).toBeVisible()
  await settle(page)
}

/**
 * Puts a prompt too long to send into the field, which changes the composer by nothing the message does,
 * and names Send, which takes Stop's place with the prompt, for the reading of its rectangle.
 */
async function fillTooLong(page: Page): Promise<void> {
  await page.getByLabel('Message this session').fill(TOO_LONG_PROMPT)
  await page.getByRole('button', { name: 'Send', exact: true }).evaluate((send) => {
    send.setAttribute('data-watch', 'send')
  })
  await settle(page)
}

/** Presses Send with the prompt too long to send: the message stands, with the pointer on its words. */
async function raiseOnSession(page: Page): Promise<Locator> {
  await page.getByRole('button', { name: 'Send', exact: true }).click()
  const over = page.locator('.m-shell > .toast')
  await expect(over, 'the message stands over the session').toContainText(TOO_LONG)
  await atRest(page)
  const words = await over.locator('.toast-text').boundingBox()
  if (words === null) throw new Error('the message has no words drawn')
  await page.mouse.move(words.x + words.width / 2, words.y + words.height / 2)
  return over
}

/** What the foot holds, printed beside the checks: the class of each part of its body and the part's height. */
async function printFootParts(page: Page, moment: string): Promise<void> {
  const parts = await page.evaluate(() => {
    const named = (part: Element): string =>
      `${String(part.className).split(' ').slice(0, 2).join('.') || part.tagName}:${String(Math.round(part.getBoundingClientRect().height * 10) / 10)}`
    const session = document.querySelector('.m-session')
    const attributes = ['data-pane', 'data-composer', 'data-typing', 'data-keyboard']
      .map((name) => `${name}=${session?.getAttribute(name) ?? '-'}`)
      .join(' ')
    const body = Array.from(document.querySelectorAll('.m-session > .m-composer .m-composer-body > *')).map(named).join(' ')
    const inside = Array.from(document.querySelectorAll('.m-session > .m-composer .ms-compose > *')).map(named).join(' ')
    const attachments = Array.from(document.querySelectorAll('.m-session > .m-composer .m-attachments > *')).map(named).join(' ')
    const footElement = document.querySelector<HTMLElement>('.m-session > .m-composer')
    const foot = footElement?.getBoundingClientRect()
    const round = (value: number | undefined): string => String(Math.round((value ?? 0) * 10) / 10)
    const toast = document.querySelector('.m-shell > .toast')?.getBoundingClientRect()
    const dock = document.querySelector('.m-session > .m-composer .ms-dock')?.getBoundingClientRect()
    const scrolls = `foot scroll ${round(footElement?.scrollTop)} of ${round(footElement?.scrollHeight)} in ${round(footElement?.clientHeight)}`
    const room = getComputedStyle(document.documentElement).getPropertyValue('--toast-composer-room')
    return `${body} | in ms-compose: ${inside} | in m-attachments: ${attachments} | foot top ${round(foot?.top)} height ${round(foot?.height)} | dock top ${round(dock?.top)} | toast bottom ${round(toast?.bottom)} | room ${room} | ${scrolls} | ${attributes}`
  })
  console.log(`FOOT-PARTS ${test.info().project.name} ${moment}: ${parts}`)
}

/** The sizes that the terminal has told the host, in order. */
function gridsTold(page: Page): Promise<string[]> {
  return page.evaluate(() =>
    (window.krTestHost?.terminalViews.at(-1)?.grids ?? []).map((each) => `${String(each.columns)}x${String(each.rows)}`)
  )
}

// The session's foot is the same node in both views, so a message that is held while the view changes
// still rests above it and covers none of its controls.
test('a message held across a change of view covers no control of the foot, on ios at the first screen', async ({
  page
}) => {
  await openSessionConversation(page, 'ios', SESSION_SCREENS[0].screen, 1)
  await fillTooLong(page)
  await raiseOnSession(page)
  const reading = (): Promise<{ gap: number; covered: string[] }> =>
    page.evaluate(() => {
      const toast = document.querySelector('.m-shell > .toast')
      const foot = document.querySelector('.m-session > .m-composer')
      if (toast === null || foot === null) throw new Error('the message or the foot is not drawn')
      const covered: string[] = []
      const inside = foot.getBoundingClientRect()
      for (const control of Array.from(foot.querySelectorAll<HTMLElement>('button, textarea, input'))) {
        const box = control.getBoundingClientRect()
        if (box.width === 0 && box.height === 0) continue
        const x = box.left + box.width / 2
        const y = box.top + box.height / 2
        if (y < inside.top || y > inside.bottom) continue
        const at = document.elementFromPoint(x, y)
        if (at !== null && toast.contains(at)) covered.push(control.getAttribute('aria-label') ?? control.textContent ?? control.tagName)
      }
      return { gap: foot.getBoundingClientRect().top - toast.getBoundingClientRect().bottom, covered }
    })
  const before = await reading()
  expect(before.gap, 'the message rests above the foot of the chat, in pixels').toBeGreaterThanOrEqual(-0.5)
  expect(before.covered, 'controls of the chat’s foot with the message at their centre').toEqual([])

  // The view changes by the keyboard, so the pointer stays on the message and the message stays held.
  await page.getByRole('tab', { name: 'Chat' }).focus()
  await page.keyboard.press('ArrowRight')
  await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
  await expect(page.locator('.m-shell > .toast'), 'the message is held across the change').toContainText(TOO_LONG)
  await settle(page)
  const after = await reading()
  expect(after.gap, 'the message rests above the foot of the terminal, in pixels').toBeGreaterThanOrEqual(-0.5)
  expect(after.covered, 'controls of the terminal’s foot with the message at their centre').toEqual([])
})

for (const place of SESSION_SCREENS) {
  test(`the conversation keeps its layout while a message comes, stands and goes, and the message rests above the composer, on ${place.surface} at ${String(place.screen.width)} by ${String(place.screen.height)} with ${place.text}`, async ({
    page
  }) => {
    await openSessionConversation(page, place.surface, place.screen, place.scale)
    await fillTooLong(page)
    // The composer scrolls under the conversation where it holds more than its room (a long prompt, a large
    // text), and a press on a control that it clips scrolls it to the control. Send is brought into view
    // before the reading starts, so that what is read is the message's way and not the press's scroll.
    await page.getByRole('button', { name: 'Send', exact: true }).scrollIntoViewIfNeeded()
    await settle(page)
    // The motion is made slow, so that the page is read on many frames of the way in and of the way out.
    await page.addStyleTag({ content: '.m-shell > .toast { transition-duration: 4s !important; }' })
    // A selector that matches nothing is read as one value, 'none', all through the watch: each element is
    // found before the watch starts.
    const watched = ['.m-session > .m-composer', '[data-watch="send"]', '.m-session .ms-body > .m-pane']
    for (const selector of watched) {
      await expect(page.locator(selector), `the watched element ${selector} is drawn once`).toHaveCount(1)
    }
    await watchWay(page, '.m-session > .m-composer', watched)
    const over = await raiseOnSession(page)

    // At rest it lies above the composer, and no control of the composer has the message at its centre.
    const rest = await page.evaluate(() => {
      const toast = document.querySelector('.m-shell > .toast')
      const composer = document.querySelector('.m-session > .m-composer')
      if (toast === null || composer === null) throw new Error('the message or the composer is not drawn')
      const covered: string[] = []
      const inside = composer.getBoundingClientRect()
      for (const control of Array.from(composer.querySelectorAll<HTMLElement>('button, textarea, input'))) {
        const box = control.getBoundingClientRect()
        if (box.width === 0 && box.height === 0) continue
        // A composer that scrolls (under the conversation, at a large text) clips what lies outside its own
        // box, and a person reaches that by scrolling it: only a control whose centre is drawn is read.
        const x = box.left + box.width / 2
        const y = box.top + box.height / 2
        if (y < inside.top || y > inside.bottom) continue
        const at = document.elementFromPoint(x, y)
        if (at !== null && toast.contains(at)) covered.push(control.getAttribute('aria-label') ?? control.textContent ?? control.tagName)
      }
      return { gap: composer.getBoundingClientRect().top - toast.getBoundingClientRect().bottom, covered }
    })
    expect(rest.gap, 'the message rests above the composer, in pixels').toBeGreaterThanOrEqual(-0.5)
    expect(rest.covered, 'controls of the composer with the message at their centre').toEqual([])

    await over.getByRole('button', { name: 'Dismiss' }).click()
    await expect(over, 'the message is gone').toHaveCount(0, { timeout: 10_000 })
    const way = await watchedWay(page)
    expect(way.frames, 'frames read over the way in, the rest and the way out').toBeGreaterThan(60)
    expect(way.moved, 'the composer, Send and the conversation keep their rectangles').toEqual([])
    expect(way.worst, "the message's foot against the top of the composer, at its worst, in pixels").toBeLessThanOrEqual(0.5)
  })
}

/** What a phone paired with a host may do: see the session, send files and prompts, and type into the terminal. */
const PAIRED_RIGHTS = ['session.view', 'files.upload', 'agent.prompt', 'terminal.input'] as const

// The terminal view has no field and no Send, so a prompt too long to send raises no message there. A
// message arises on it from the host: a file that the phone sent while the conversation showed ends its
// way to the draft once the person has turned to the terminal. The terminal tells the host its size, and
// a new size would reflow the program's screen: the message that stands over the terminal tells it none.
for (const place of SESSION_SCREENS) {
  test(`the terminal view keeps its layout while a message from the host comes, stands and goes, and the message rests above the dock, on ${place.surface} at ${String(place.screen.width)} by ${String(place.screen.height)} with ${place.text}`, async ({
    page
  }) => {
    await withSystemTextScale(page, place.scale)
    await page.setViewportSize(place.screen)
    await page.goto(`/harness.html?surface=${place.surface}`)
    await expect(page.locator('.m-shell')).toBeVisible()
    await page.evaluate((rights) => {
      window.krTestHost?.reachAsPhone({ rights: [...rights] })
    }, PAIRED_RIGHTS)
    await page.getByRole('button', { name: /^Sessions/ }).click()
    await page.getByRole('button', { name: /Session 1/ }).click()
    await page.getByRole('tab', { name: 'Chat' }).click()
    // A file is picked on the conversation and waits on the host.
    await page.getByRole('button', { name: 'Attach a photo or file' }).click()
    await expect(page.getByRole('group', { name: 'Add an attachment' })).toBeVisible()
    await page.locator('input[type="file"][accept="*/*"]').setInputFiles({
      name: 'notes.png',
      mimeType: 'image/png',
      buffer: Buffer.from('a picked file')
    })
    await expect(page.getByTestId('upload-line')).toBeVisible()
    const key = await page.evaluate(async () => {
      for (let waited = 0; waited < 5000; waited += 20) {
        const started = window.krTestHost?.pairedUploads.started[0]?.key
        if (started !== undefined) return started
        await new Promise((resolve) => setTimeout(resolve, 20))
      }
      throw new Error('the upload was not started')
    })
    await expect(page.getByRole('dialog'), 'the sheet that the pick came from has left').toHaveCount(0)
    await page.getByRole('tab', { name: 'Terminal' }).click()
    await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
    await settle(page)
    const before = await gridsTold(page)
    expect(before.length, 'the terminal told the host its size once it was shown').toBeGreaterThan(0)
    await printFootParts(page, 'before the message')
    // The motion is made slow, so that the page is read on many frames of the way in and of the way out.
    await page.addStyleTag({ content: '.m-shell > .toast { transition-duration: 4s !important; }' })
    // The terminal's own place, the composer's place under it and the dock in that place: each is found
    // before the watch starts, since a selector that matches nothing reads as one value all through it.
    // The composer also holds the draft's upload row under the dock, and the host's finish changes that
    // row's own line: the composer is read with the row's height taken out (the last argument).
    const watched = ['.m-session > .m-composer', '.m-session .ms-body > .m-pane', '.m-session > .m-composer .ms-dock']
    for (const selector of watched) {
      await expect(page.locator(selector), `the watched element ${selector} is drawn once`).toHaveCount(1)
    }
    await watchWay(page, '.m-session > .m-composer', watched, '[data-testid="m-upload"]')
    // The host ends the file's way to the draft: the message comes over the terminal view.
    await page.evaluate((id) => {
      window.krTestHost?.pairedUploads.finish(id)
    }, key)
    const over = page.locator('.m-shell > .toast')
    await expect(over, 'the message stands over the session').toContainText('notes.png')
    await atRest(page)
    await printFootParts(page, 'the message at rest')
    // The pointer is on its words, so that it stands until the case sends it away.
    const words = await over.locator('.toast-text').boundingBox()
    if (words === null) throw new Error('the message has no words drawn')
    await page.mouse.move(words.x + words.width / 2, words.y + words.height / 2)

    // At rest it lies above the dock, and no control of the dock has the message at its centre.
    const rest = await page.evaluate(() => {
      const toast = document.querySelector('.m-shell > .toast')
      const dock = document.querySelector('.m-session > .m-composer')
      if (toast === null || dock === null) throw new Error('the message or the dock is not drawn')
      const covered: string[] = []
      const inside = dock.getBoundingClientRect()
      for (const control of Array.from(dock.querySelectorAll<HTMLElement>('button, textarea, input'))) {
        const box = control.getBoundingClientRect()
        if (box.width === 0 && box.height === 0) continue
        const x = box.left + box.width / 2
        const y = box.top + box.height / 2
        if (y < inside.top || y > inside.bottom) continue
        const at = document.elementFromPoint(x, y)
        if (at !== null && toast.contains(at)) covered.push(control.getAttribute('aria-label') ?? control.textContent ?? control.tagName)
      }
      return { gap: dock.getBoundingClientRect().top - toast.getBoundingClientRect().bottom, covered }
    })
    expect(rest.gap, 'the message rests above the dock, in pixels').toBeGreaterThanOrEqual(-0.5)
    expect(rest.covered, 'controls of the dock with the message at their centre').toEqual([])

    await over.getByRole('button', { name: 'Dismiss' }).click()
    await expect(over, 'the message is gone').toHaveCount(0, { timeout: 10_000 })
    const way = await watchedWay(page)
    expect(way.frames, 'frames read over the way in, the rest and the way out').toBeGreaterThan(60)
    expect(way.moved, 'the terminal and the dock keep their rectangles').toEqual([])
    expect(way.worst, "the message's foot against the top of the dock, at its worst, in pixels").toBeLessThanOrEqual(0.5)
    expect(await gridsTold(page), 'the terminal tells the host no new size for the message').toEqual(before)
  })
}

test('on the session a press on the message opens and sends nothing, and a press on Send sends while it stands', async ({
  page
}) => {
  await openSessionConversation(page, 'ios', SCREENS[0], 1)
  await fillTooLong(page)
  const over = await raiseOnSession(page)
  const sent = await page.evaluate(() => window.krTestHost?.submissions ?? -1)
  expect(sent, 'the host has received no send yet').toBe(0)

  const words = await over.locator('.toast-text').boundingBox()
  if (words === null) throw new Error('the message has no words drawn')
  await page.mouse.click(words.x + words.width / 2, words.y + words.height / 2)
  await settle(page)
  expect(await page.locator('[role="dialog"]').count(), 'a press on the message opens nothing').toBe(0)
  expect(await page.evaluate(() => window.krTestHost?.submissions ?? -1), 'a press on the message sends nothing').toBe(0)
  await expect(over, 'the message goes on standing after the press').toContainText(TOO_LONG)

  // A prompt that can be sent, and Send pressed while the message stands.
  await page.getByLabel('Message this session').fill('Run the tests again.')
  await page.getByRole('button', { name: 'Send', exact: true }).click()
  await expect
    .poll(() => page.evaluate(() => window.krTestHost?.submissions ?? -1), {
      message: 'a press on Send while the message stands sends the prompt',
      timeout: PRESENTATION_DEADLINE
    })
    .toBe(1)
})

/** What a software keyboard covers on a screen 320 by 568: the session is then taller than the room above it. */
const TALL_KEYBOARD = 368

/** The least that the place must scroll for the case to say anything about a scroll. */
const LEAST_SCROLL = 24

/** Puts the pointer on the message's words, which holds the message while the case reads. */
async function holdMessage(page: Page): Promise<void> {
  const words = await page.locator('.m-shell > .toast .toast-text').boundingBox()
  if (words === null) throw new Error('the message has no words drawn')
  await page.mouse.move(words.x + words.width / 2, words.y + words.height / 2)
}

/** Where the message, the composer, Send and the top bar lie, and how far the place has scrolled and can scroll. */
function readScrolled(page: Page) {
  return page.evaluate(() => {
    const find = (selector: string): HTMLElement => {
      const found = document.querySelector<HTMLElement>(selector)
      if (found === null) throw new Error(`nothing matches ${selector}`)
      return found
    }
    const edges = (box: DOMRect) => ({ top: box.top, bottom: box.bottom, height: box.height })
    const probe = document.createElement('span')
    probe.style.cssText = 'position:absolute;visibility:hidden;inline-size:0;block-size:var(--gap-2)'
    find('.m-shell').append(probe)
    const gap = probe.getBoundingClientRect().height
    probe.remove()
    const place = find('.m-main')
    const toast = find('.m-shell > .toast')
    return {
      gap,
      held: toast.hasAttribute('data-held'),
      toast: edges(toast.getBoundingClientRect()),
      composer: edges(find('.m-session > .m-composer').getBoundingClientRect()),
      send: edges(find('[data-watch="send"]').getBoundingClientRect()),
      bar: edges(find('.m-topbar').getBoundingClientRect()),
      scrolled: place.scrollTop,
      room: place.scrollHeight - place.clientHeight
    }
  })
}

/**
 * With a keyboard up the session is taller than the room above it, and the place scrolls with the
 * composer in it: the composer's top moves and nothing changes its size. A message that stands while the
 * place scrolls is carried with it, so it never lies over the composer or Send, and Send still sends.
 */
test('the message stays clear of the composer and of Send when the place scrolls under a keyboard, and Send sends', async ({
  page
}) => {
  await openSessionConversation(page, 'ios', SCREENS[1], 1)
  await fillTooLong(page)
  await raiseOnSession(page)
  // The keyboard's measure is written on the document with no text field in focus. The stand-in keyboard of the
  // phone cases stands only while a field has the focus, and a field in focus under a keyboard is put on its
  // edge by the page, which scrolls the place to its end: no scroll would be left for the case to make.
  await page.evaluate((covered) => {
    if (document.activeElement instanceof HTMLElement) document.activeElement.blur()
    document.documentElement.style.setProperty('--keyboard', `${String(covered)}px`)
  }, TALL_KEYBOARD)
  await expect(page.locator('.m-session'), 'the session knows the keyboard is up').toHaveAttribute('data-keyboard', '')
  await expect
    .poll(async () => (await readScrolled(page)).room, {
      message: 'with the keyboard up the session is taller than the place, which scrolls',
      timeout: PRESENTATION_DEADLINE
    })
    .toBeGreaterThanOrEqual(LEAST_SCROLL)
  await page.evaluate(() => {
    const place = document.querySelector<HTMLElement>('.m-main')
    if (place === null) throw new Error('the place is not drawn')
    place.scrollTop = 0
  })
  await settle(page)
  await holdMessage(page)
  // The reach that the message rests above is the composer's: the difference of the two is read until it is none.
  await expect
    .poll(
      () =>
        page.evaluate(() => {
          const toast = document.querySelector<HTMLElement>('.m-shell > .toast')
          const composer = document.querySelector('.m-session > .m-composer')
          if (toast === null || composer === null) throw new Error('the message or the composer is not drawn')
          const frame = toast.offsetParent
          if (frame === null) throw new Error('the message has no frame')
          const reach = Math.max(0, Math.ceil(frame.getBoundingClientRect().bottom - composer.getBoundingClientRect().top))
          return Number.parseFloat(document.documentElement.style.getPropertyValue('--toast-composer-room')) - reach
        }),
      { message: "the composer's reach is published for the message", timeout: PRESENTATION_DEADLINE }
    )
    .toBe(0)
  await holdMessage(page)
  const before = await readScrolled(page)
  expect(before.held, 'the message is not held under the top bar before the scroll').toBe(false)
  // The place is scrolled as far as keeps the message, with the gaps it keeps, under the top bar.
  const want = before.composer.top - (before.bar.bottom + before.toast.height + 3 * before.gap + 4)
  const by = Math.floor(Math.min(want, before.room - before.scrolled))
  expect(
    by,
    `the place scrolls by enough to move the composer with the message clear of the top bar: the composer's top ${before.composer.top}, the bar's foot ${before.bar.bottom}, the message ${before.toast.height} high, a gap ${before.gap}, the room ${before.room}, scrolled ${before.scrolled}`
  ).toBeGreaterThanOrEqual(LEAST_SCROLL)
  await page.evaluate((distance) => {
    const place = document.querySelector<HTMLElement>('.m-main')
    if (place === null) throw new Error('the place is not drawn')
    place.scrollTop += distance
  }, by)
  await settle(page)
  await holdMessage(page)
  const after = await readScrolled(page)

  expect(after.scrolled - before.scrolled, 'the place scrolled, in pixels').toBeGreaterThanOrEqual(LEAST_SCROLL - 1)
  expect(before.composer.top - after.composer.top, 'the composer moved up with the place, in pixels').toBeGreaterThanOrEqual(
    LEAST_SCROLL - 1
  )
  expect(
    before.toast.bottom,
    "the scroll took the composer's top above where the message's foot was, so a message that stayed would lie over it"
  ).toBeGreaterThan(after.composer.top + 0.5)
  expect(after.held, 'the message is not held under the top bar after the scroll').toBe(false)
  expect(after.toast.bottom, "the message's foot against the top of the composer, in pixels").toBeLessThanOrEqual(
    after.composer.top + 0.5
  )
  expect(after.toast.bottom, "the message's foot against the top of Send, in pixels").toBeLessThanOrEqual(after.send.top + 0.5)

  // A prompt that can be sent, typed and pressed as a person does, with the keyboard still up: the field takes the
  // focus and the stand-in keyboard stands while it has it, at the height that is written on the document.
  expect(await page.evaluate(() => window.krTestHost?.submissions ?? -1), 'the host has received no send yet').toBe(0)
  await page.getByLabel('Message this session').focus()
  await keyboard(page, TALL_KEYBOARD)
  await page.getByLabel('Message this session').fill('Run the tests again.')
  await page.getByRole('button', { name: 'Send', exact: true }).click()
  await expect
    .poll(() => page.evaluate(() => window.krTestHost?.submissions ?? -1), {
      message: 'a press on Send after the place has scrolled sends the prompt',
      timeout: PRESENTATION_DEADLINE
    })
    .toBe(1)
})

/** What a software keyboard covers on a screen 390 by 844: the session still fits the room above it. */
const SHORT_KEYBOARD = 336

/**
 * Where the keyboard leaves the session its room, the place has nothing to scroll, and the message that stands
 * lies clear of the composer all the same.
 */
test('the message stays clear of the composer when the place has no scroll room under a keyboard', async ({ page }) => {
  await openSessionConversation(page, 'ios', SCREENS[0], 1)
  await fillTooLong(page)
  await raiseOnSession(page)
  await page.getByLabel('Message this session').focus()
  await keyboard(page, SHORT_KEYBOARD)
  await expect
    .poll(() => page.evaluate(() => getComputedStyle(document.documentElement).getPropertyValue('--keyboard').trim()), {
      message: 'the page measures the keyboard',
      timeout: PRESENTATION_DEADLINE
    })
    .toBe(`${String(SHORT_KEYBOARD)}px`)
  await settle(page)
  await holdMessage(page)
  const reading = await readScrolled(page)
  expect(reading.room, 'the place has no room to scroll').toBe(0)
  expect(reading.toast.bottom, "the message's foot against the top of the composer, in pixels").toBeLessThanOrEqual(
    reading.composer.top + 0.5
  )
})

test('with no composer drawn the message on the session rests above the platform inset', async ({ page }) => {
  await openSessionConversation(page, 'ios', SCREENS[0], 1)
  await fillTooLong(page)
  await raiseOnSession(page)
  // A session has no tab bar: with a home indicator under the screen, what stands at its foot is the inset.
  await page.evaluate(() => {
    document.documentElement.style.setProperty('--safe-bottom', '34px')
  })
  const readings = () =>
    page.evaluate(() => {
      const toast = document.querySelector('.m-shell > .toast')
      const composer = document.querySelector('.m-session > .m-composer')
      if (toast === null || composer === null) throw new Error('the message or the composer is not drawn')
      const inset = Number.parseFloat(document.documentElement.style.getPropertyValue('--safe-bottom')) || 0
      return {
        aboveBar: window.innerHeight - inset - toast.getBoundingClientRect().bottom,
        aboveComposer: composer.getBoundingClientRect().top - toast.getBoundingClientRect().bottom,
        published: document.documentElement.style.getPropertyValue('--toast-composer-room'),
        rem: Number.parseFloat(getComputedStyle(document.documentElement).fontSize)
      }
    })
  expect(
    (await readings()).published,
    'the room above the composer is published while a composer is drawn'
  ).not.toBe('')
  // The composer's foot grows by the inset when the page next lays out, and the message then measures its new reach.
  await expect
    .poll(async () => (await readings()).aboveComposer, { message: 'the message rests above the composer' })
    .toBeGreaterThanOrEqual(-0.5)

  // The composer stops being drawn: the message goes on resting above what stands at the screen's foot.
  await page.addStyleTag({ content: '.m-session > .m-composer { display: none !important; }' })
  await expect
    .poll(async () => (await readings()).published, { message: 'the room above the composer is no longer published' })
    .toBe('')
  const none = await readings()
  expect(none.aboveBar, 'the message lies above the inset').toBeGreaterThanOrEqual(-0.5)
  expect(none.aboveBar, 'the message rests directly above the inset').toBeLessThanOrEqual(1.5 * none.rem)
})

for (const scheme of ['light', 'dark'] as const) {
  test(`the session at 390 by 844 with a message standing, ${scheme}`, async ({ page }, info) => {
    await page.emulateMedia({ colorScheme: scheme })
    await openSessionConversation(page, 'ios', SCREENS[0], 1)
    await fillTooLong(page)
    await raiseOnSession(page)
    // The test harness's control strip stands in the corner of the page; it is no part of the screen and is
    // left out of the picture, while the screenshot is made.
    await page.screenshot({
      path: screenshotPath(`session-message-${scheme}-${info.project.name}`),
      style: '#kr-strip { visibility: hidden !important; }'
    })
  })
}

test('a message on its way out is no stop for the keyboard and is taken away when its fade has ended', async ({ page }) => {
  await openThreeWaiting(page, 'ios', SCREENS[1], LARGEST)
  const over = await keepAnAnswer(page)
  // Words that scroll in their box are a stop for the keyboard while the message stands: the box is
  // made one line high, so that they do, whatever the screen and the text size.
  await page.addStyleTag({ content: '.m-shell > .toast .toast-text { max-height: 1.05rem !important; }' })
  const words = over.locator('.toast-text')
  await expect(words, 'the words that scroll are a stop for the keyboard while the message stands').toHaveAttribute('tabindex', '0')

  // The fade is made long enough to look at, and the times of its end and of the card's going are kept.
  await page.addStyleTag({ content: '.m-shell > .toast { transition-duration: 800ms !important; }' })
  await page.evaluate(() => {
    const seen = window as unknown as { krEnded?: number; krGone?: number }
    const card = document.querySelector('.m-shell > .toast')
    const shell = document.querySelector('.m-shell')
    if (card === null || shell === null) throw new Error('the message or the shell is not drawn')
    card.addEventListener('transitionend', (event) => {
      if ((event as TransitionEvent).propertyName === 'opacity') seen.krEnded ??= performance.now()
    })
    new MutationObserver(() => {
      if (document.querySelector('.m-shell > .toast') === null) seen.krGone ??= performance.now()
    }).observe(shell, { childList: true })
  })
  await over.getByRole('button', { name: 'Dismiss' }).click()
  await expect(over, 'the message is leaving').toHaveAttribute('data-leaving', 'true')
  expect(
    await page.evaluate(() => document.querySelectorAll('.m-shell > .toast [tabindex]').length),
    'stops for the keyboard inside the message while it leaves'
  ).toBe(0)
  // It still takes a press while it is drawn: a press on its words reaches nothing under it.
  const box = await words.boundingBox()
  if (box === null) throw new Error('the words are not drawn while the message leaves')
  await page.mouse.click(box.x + box.width / 2, box.y + box.height / 2)
  expect(await page.locator('[role="dialog"]').count(), 'a press on the message while it leaves opens nothing').toBe(0)

  await expect(over, 'the message is taken away').toHaveCount(0, { timeout: 10_000 })
  const times = await page.evaluate(() => {
    const seen = window as unknown as { krEnded?: number; krGone?: number }
    return { ended: seen.krEnded ?? null, gone: seen.krGone ?? null }
  })
  expect(times.ended, 'the fade ended').not.toBeNull()
  expect(times.gone, 'the card went').not.toBeNull()
  // The card has no 50 ms to stay after its fade: it goes within a frame or two of the end.
  expect((times.gone ?? 0) - (times.ended ?? 0), 'milliseconds from the end of the fade to the card going').toBeLessThan(40)
})

test('the end room of a list takes a motion, none with reduced motion, and the session screen takes none', async ({ page }) => {
  const seconds = () =>
    page.evaluate(() => {
      const main = document.querySelector('.m-main')
      if (main === null) throw new Error('the place is not drawn')
      return getComputedStyle(main)
        .transitionDuration.split(',')
        .map((each) => {
          const value = Number.parseFloat(each)
          return each.trim().endsWith('ms') ? value / 1000 : value
        })
    })
  await page.emulateMedia({ reducedMotion: 'no-preference' })
  await openThreeWaiting(page, 'ios', SCREENS[0], 1)
  expect(Math.max(...(await seconds())), 'the end room of a list moves in 200 ms at most').toBeLessThanOrEqual(0.2 + 1e-6)
  expect(Math.max(...(await seconds())), 'the end room of a list moves').toBeGreaterThan(0)
  await page.emulateMedia({ reducedMotion: 'reduce' })
  expect(Math.max(...(await seconds())), 'with reduced motion the end room moves not at all').toBe(0)
  await page.emulateMedia({ reducedMotion: 'no-preference' })
  await openSessionConversation(page, 'ios', SCREENS[0], 1)
  expect(Math.max(...(await seconds())), 'the session screen has no end room that moves').toBe(0)
})

test('a press on a row of a list while the end room is on its way out lands on the row under the finger at its start', async ({
  page,
  browserName
}) => {
  // The case finds its row by the focus's return after the press, which brings that row into view. WebKit on a Mac
  // gives a pressed button no focus, so nothing returns and the list stays at its end, where at this text size no
  // row with a Review control lies.
  test.skip(browserName === 'webkit' && platform() === 'darwin', 'a press gives no focus in WebKit on a Mac, so no focus returns and the list stays at its end')
  await openThreeWaiting(page, 'ios', SCREENS[1], LARGEST)
  // The room is made slow to leave, so that the list glides for long enough to press it.
  await page.addStyleTag({
    content: '.m-main { transition-duration: 6s !important; transition-timing-function: linear !important; }'
  })
  const over = await keepAnAnswer(page)
  // The room has come with the message: the list's end has finished its way.
  await page.waitForFunction(() => (document.querySelector('.m-main')?.getAnimations().length ?? 1) === 0, undefined, {
    timeout: 15_000
  })
  await page.evaluate(() => {
    const main = document.querySelector<HTMLElement>('.m-main')
    main?.scrollTo({ top: main.scrollHeight, behavior: 'instant' })
    // What the press starts on: the card under the finger at the pointer's going down.
    const w = window as unknown as { krDown?: { key: string | null; kind: string | null; session: string } }
    document.addEventListener(
      'pointerdown',
      (event) => {
        const card = (document.elementFromPoint(event.clientX, event.clientY) ?? document.body).closest<HTMLElement>('[data-attention]')
        // The session's name leads the card's line of who and where, and the compact line's title.
        const who = card?.querySelector('.nu-who, .nu-line-title')?.textContent ?? ''
        w.krDown = { key: card?.dataset.attention ?? null, kind: card?.dataset.rule ?? null, session: who.split(' · ')[0]?.trim() ?? '' }
      },
      { capture: true }
    )
  })
  const before = await page.evaluate(() => document.querySelector<HTMLElement>('.m-main')?.scrollTop ?? 0)
  await over.getByRole('button', { name: 'Dismiss' }).click()
  // The list glides: its scroll position moves while the message leaves, and has not finished.
  await expect
    .poll(
      () =>
        page.evaluate(
          (start) => {
            const main = document.querySelector<HTMLElement>('.m-main')
            return main !== null && start - main.scrollTop > 6 && main.getAnimations().length > 0
          },
          before
        ),
      { message: 'the list glides down while the message leaves', timeout: 10_000 }
    )
    .toBe(true)
  // A Review control that lies in the list above the message, under the finger.
  const found = await page.evaluate(() => {
    const toast = document.querySelector('.m-shell > .toast')
    const main = document.querySelector('.m-main')
    if (main === null) throw new Error('the place is not drawn')
    const top = toast?.getBoundingClientRect().top ?? main.getBoundingClientRect().bottom
    const head = main.getBoundingClientRect().top
    // What the search read, for a failure to print: each control's box, the list's head, the message's top and
    // the list's scroll position.
    const seen: string[] = []
    // The part of a control that the list shows above the message: its middle is where the finger goes.
    for (const control of Array.from(main.querySelectorAll<HTMLElement>('[data-review]'))) {
      const box = control.getBoundingClientRect()
      const from = Math.max(box.top, head)
      const to = Math.min(box.bottom, top)
      const x = box.left + box.width / 2
      const y = (from + to) / 2
      const hit = to - from < 16 ? null : document.elementFromPoint(x, y)
      seen.push(`${box.top.toFixed(1)} to ${box.bottom.toFixed(1)}${to - from < 16 ? ' (under 16 px shows)' : hit === null || !control.contains(hit) ? ' (a hit test misses it)' : ''}`)
      if (to - from >= 16 && hit !== null && control.contains(hit)) return { point: { x, y }, seen }
    }
    return {
      point: null,
      seen: [
        `list head ${head.toFixed(1)}`,
        `message top ${top.toFixed(1)}${toast === null ? ' (no message drawn)' : ''}`,
        `scrolled ${main.scrollTop.toFixed(1)} of ${(main.scrollHeight - main.clientHeight).toFixed(1)}`,
        `animations ${String(main.getAnimations().length)}`,
        `controls: ${seen.join('; ')}`
      ]
    }
  })
  const point = found.point
  if (point === null) throw new Error(`no Review control shows in the list above the message: ${found.seen.join(', ')}`)
  await page.mouse.click(point.x, point.y)
  await settle(page)
  const started = await page.evaluate(
    () => (window as unknown as { krDown?: { key: string | null; kind: string | null; session: string } }).krDown ?? null
  )
  expect(started?.key, 'the press started on a card').not.toBeNull()
  const opened = await page.evaluate(() => {
    const dialog = document.querySelector('[role="dialog"]')
    const words = dialog?.textContent ?? ''
    return {
      // A card of a kind is its own content, or its own words where the host cannot be reached to read
      // it: the answer that this case kept leaves the questions unreachable.
      approval:
        document.querySelector('[data-testid="approval"]') !== null || words.includes('The requests waiting here could not be read'),
      question:
        document.querySelector('[data-testid="question"]') !== null || words.includes('The questions waiting here could not be read'),
      dialogs: document.querySelectorAll('[role="dialog"]').length,
      session: dialog?.querySelector('h2')?.textContent?.trim() ?? ''
    }
  })
  // A card opens for the kind of item that lay under the finger at the start, and for its session;
  // nothing is answered. The words that are compared are read first: two empty texts are equal, and a
  // press that opened nothing has no heading.
  expect(started?.session ?? '', "the pressed row's session is named").not.toBe('')
  expect(opened.dialogs, 'the press opened a sheet').toBeGreaterThan(0)
  expect(opened.session, "the sheet's heading is not empty").not.toBe('')
  expect(opened.session, "the card that the press opened is the session's of the row under the finger").toBe(started?.session)
  expect(opened.approval ? 'approval' : opened.question ? 'question' : 'other', 'the card that the press opened').toBe(
    started?.kind === 'attention.pending_input'
      ? 'question'
      : started?.kind === 'attention.pending_approval'
        ? 'approval'
        : 'other'
  )
  expect(await page.evaluate(() => window.krTestHost?.submissions ?? -1), 'the press committed nothing').toBe(0)
})

for (const motion of ['no-preference', 'reduce'] as const) {
  const moves = motion === 'reduce' ? 'opacity alone, with reduced motion' : 'transform and opacity'
  test(`the message over the place moves by ${moves} in 200 ms at most`, async ({ page }) => {
    await page.emulateMedia({ reducedMotion: motion })
    await openThreeWaiting(page, 'ios', SCREENS[0], 1)
    const over = await keepAnAnswer(page)
    const seen = await over.evaluate((element) => {
      const style = getComputedStyle(element)
      return {
        properties: style.transitionProperty.split(',').map((each) => each.trim()),
        seconds: style.transitionDuration.split(',').map((each) => {
          const value = Number.parseFloat(each)
          return each.trim().endsWith('ms') ? value / 1000 : value
        }),
        curves: style.transitionTimingFunction.replaceAll(' ', '')
      }
    })
    expect([...seen.properties].sort(), 'the properties that move').toEqual(motion === 'reduce' ? ['opacity'] : ['opacity', 'transform'])
    expect(Math.max(...seen.seconds), 'the longest motion, in seconds').toBeLessThanOrEqual(0.2 + 1e-6)
    expect(Math.min(...seen.seconds), 'every motion has a time').toBeGreaterThan(0)
    if (motion === 'no-preference') {
      expect(seen.curves.split('cubic-bezier(0.23,1,0.32,1)').length - 1, "each motion keeps the look's ease-out curve").toBe(seen.properties.length)
    }
  })
}

test('the place on a phone on its side with the largest text, with the message standing', async ({ page }, info) => {
  await openThreeWaiting(page, 'ios', { width: 568, height: 320 }, LARGEST)
  await keepAnAnswer(page)
  await page.screenshot({ path: screenshotPath(`needs-you-place-landscape-largest-with-message-${info.project.name}`) })
})

for (const scheme of ['light', 'dark'] as const) {
  test(`the place with three waiting items at 320 by 568 with the largest text, ${scheme}, without and with the message`, async ({
    page
  }, info) => {
    await page.emulateMedia({ colorScheme: scheme })
    await openThreeWaiting(page, 'ios', SCREENS[1], LARGEST)
    await page.screenshot({ path: screenshotPath(`needs-you-place-largest-${scheme}-without-message-${info.project.name}`) })
    await keepAnAnswer(page)
    await page.screenshot({ path: screenshotPath(`needs-you-place-largest-${scheme}-with-message-${info.project.name}`) })
    if (scheme === 'light') {
      await page.evaluate(() => {
        const main = document.querySelector<HTMLElement>('.m-main')
        main?.scrollTo({ top: main.scrollHeight, behavior: 'instant' })
      })
      await page.screenshot({ path: screenshotPath(`needs-you-place-largest-light-with-message-at-end-${info.project.name}`) })
    }
  })
}
