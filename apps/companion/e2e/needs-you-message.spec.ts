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

import { platform } from 'node:os'

import { expect, test, type Locator, type Page } from './page-errors'

import { pressAnswer } from './answer-press'
import { PRESENTATION_DEADLINE } from './bounds'
import { screenshotPath } from './evidence'
import { keyboard } from './keyboard'
import { askForConfirmation, expectNoticeRoom, installNoticeCheck } from './notice-room'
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
 * coming to the last frame of its going, is held to one bound and not only the moment it rests. It
 * also reads, on every frame, where the page stands (how far the place, the conversation's pane and the
 * page have scrolled, the visual viewport and the element that holds the focus), and returns each
 * frame at which that changed, so that a shift that comes and goes inside the window shows.
 */
function watchWay(page: Page, under: string, same: readonly string[] = []): Promise<void> {
  return page.evaluate(
    ({ selector, fixed }) => {
      const standing = (): string => {
        const viewport = window.visualViewport
        const held = document.activeElement
        const named =
          held === null
            ? 'none'
            : `${held.tagName.toLowerCase()}${held.id === '' ? '' : `#${held.id}`} ${held.getAttribute('data-testid') ?? held.getAttribute('class') ?? ''}`.trim()
        return [
          `place ${String(document.querySelector('.m-main')?.scrollTop)}`,
          `pane ${String(document.querySelector('.m-pane')?.scrollTop)}`,
          `page ${String(window.scrollX)},${String(window.scrollY)}`,
          `viewport ${viewport === null ? 'none' : `${String(viewport.offsetTop)},${String(viewport.pageTop)},${String(viewport.height)}`}`,
          `focus ${named}`
        ].join(', ')
      }
      const seen = {
        worst: Number.NEGATIVE_INFINITY,
        frames: 0,
        ticks: 0,
        stop: false,
        boxes: {} as Record<string, string[]>,
        offsets: [] as string[],
        last: '',
        standing
      }
      ;(window as unknown as { krWay?: typeof seen }).krWay = seen
      const frame = () => {
        const now = standing()
        if (now !== seen.last) {
          seen.last = now
          if (seen.offsets.length < 40) seen.offsets.push(`frame ${String(seen.ticks)}: ${now}`)
        }
        seen.ticks += 1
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
    { selector: under, fixed: same }
  )
}

/**
 * The reading that `watchWay` started, stopped: the worst reach of the message's foot, the frames read, what moved, and
 * where the page stood at each frame at which that changed (and at the stop).
 */
function watchedWay(
  page: Page
): Promise<{ readonly worst: number; readonly frames: number; readonly moved: string[]; readonly offsets: string[] }> {
  return page.evaluate(() => {
    const seen = (
      window as unknown as {
        krWay?: {
          worst: number
          frames: number
          ticks: number
          stop: boolean
          boxes: Record<string, string[]>
          offsets: string[]
          last: string
          standing: () => string
        }
      }
    ).krWay
    if (seen === undefined) throw new Error('no reading of the message was started')
    seen.stop = true
    const moved = Object.entries(seen.boxes)
      .filter(([, values]) => values.length !== 1)
      .map(([each, values]) => `${each}: ${values.join(' | ')}`)
    const end = seen.standing()
    const offsets = end === seen.last ? seen.offsets : [...seen.offsets, `stop: ${end}`]
    return { worst: seen.worst, frames: seen.frames, moved, offsets }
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

test('the conversation keeps the scroll to Send when the keyboard stays closed', async ({ page }) => {
  await openSessionConversation(page, 'ios', SCREENS[1], LARGEST)
  await fillTooLong(page)
  const send = page.getByRole('button', { name: 'Send', exact: true })
  await send.scrollIntoViewIfNeeded()
  await send.focus()
  await settle(page)
  // Give both engines the outer scroll range that WebKit allows at this size.
  await page.addStyleTag({ content: '.m-main::after { content: ""; display: block; height: 24px; }' })
  const main = page.locator('.m-main')
  const before = await main.evaluate((area) => {
    area.scrollTop = 12
    return area.scrollTop
  })
  expect(before, 'the outer view can scroll to Send').toBe(12)
  await page.evaluate(() => window.dispatchEvent(new Event('resize')))
  await settle(page)
  await expect(send).toBeFocused()
  expect(await main.evaluate((area) => area.scrollTop), 'the keyboard measurement preserves the scroll to Send').toBe(before)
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
    const send = page.getByRole('button', { name: 'Send', exact: true })
    await send.scrollIntoViewIfNeeded()
    // The press of the case gives Send the focus, and the engine then brings it into view with the room of its focus ring (2 px of outline, 4 px of offset): both come before the watch.
    await send.focus()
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
    expect(
      way.moved,
      `the composer, Send and the conversation keep their rectangles (the place, the pane, the page, the viewport and the focus, at each frame at which one changed: ${way.offsets.join(' | ')})`
    ).toEqual([])
    expect(way.worst, "the message's foot against the top of the composer, at its worst, in pixels").toBeLessThanOrEqual(0.5)
  })
}

// The terminal view draws the composer's short form above its keys wherever the host offers a send, so a
// prompt too long to send raises the message there as it does on the conversation. The terminal tells the
// host its size, and a new size would reflow the program's screen: the message that stands over the terminal
// tells it none. The draft holds only the long prompt, so that nothing but the message changes. (A message
// that comes with the end of a file's way to the draft also takes that draft's reason line out of the foot,
// which moves the foot and the terminal by its own cause, and the host is told the new size.)
for (const place of SESSION_SCREENS) {
  test(`the terminal view keeps its layout while a message comes, stands and goes, and the message rests above the foot, on ${place.surface} at ${String(place.screen.width)} by ${String(place.screen.height)} with ${place.text}`, async ({
    page
  }) => {
    await openSessionConversation(page, place.surface, place.screen, place.scale)
    await page.getByRole('tab', { name: 'Terminal' }).click()
    await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
    await fillTooLong(page)
    // The foot scrolls the page where it holds more than its room (a large text), and a press on Send scrolls
    // Send into view: Send is brought into view before the reading starts, so that what is read is the
    // message's way and not the press's scroll.
    await page.getByRole('button', { name: 'Send', exact: true }).scrollIntoViewIfNeeded()
    await settle(page)
    const before = await gridsTold(page)
    expect(before.length, 'the terminal told the host its size once it was shown').toBeGreaterThan(0)
    // The motion is made slow, so that the page is read on many frames of the way in and of the way out.
    await page.addStyleTag({ content: '.m-shell > .toast { transition-duration: 4s !important; }' })
    // The terminal's own place, the foot under it and the dock in the foot: each is found before the watch
    // starts, since a selector that matches nothing reads as one value all through it.
    const watched = ['.m-session > .m-composer', '.m-session .ms-body > .m-pane', '.m-session > .m-composer .ms-dock']
    for (const selector of watched) {
      await expect(page.locator(selector), `the watched element ${selector} is drawn once`).toHaveCount(1)
    }
    await watchWay(page, '.m-session > .m-composer', watched)
    const over = await raiseOnSession(page)

    // At rest it lies above the foot, and no control of the foot has the message at its centre.
    const rest = await page.evaluate(() => {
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
    expect(rest.gap, 'the message rests above the foot, in pixels').toBeGreaterThanOrEqual(-0.5)
    expect(rest.covered, 'controls of the foot with the message at their centre').toEqual([])

    await over.getByRole('button', { name: 'Dismiss' }).click()
    await expect(over, 'the message is gone').toHaveCount(0, { timeout: 10_000 })
    const way = await watchedWay(page)
    expect(way.frames, 'frames read over the way in, the rest and the way out').toBeGreaterThan(60)
    expect(way.moved, 'the terminal, the foot and the dock keep their rectangles').toEqual([])
    expect(way.worst, "the message's foot against the top of the foot, at its worst, in pixels").toBeLessThanOrEqual(0.5)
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

/**
 * A keyboard that the session is first read under. It only has to be up: how much more it must cover for the page's
 * rest to scroll the place is worked out from what the page measures under it, so no height of a bar or of the foot is
 * counted here.
 */
const PROBE_KEYBOARD = 200

/** The least that the page's rest must scroll the place for the case to say anything about a scroll. */
const LEAST_SCROLL = 24

/** What the place is made to scroll beyond the least, so that a fraction of a pixel of layout leaves the case its scroll. */
const SCROLL_MARGIN = 16

interface Box {
  readonly left: number
  readonly top: number
  readonly right: number
  readonly bottom: number
}

/** A box for a failure message, to a tenth of a pixel. */
function boxWords(box: Box): string {
  return `left ${box.left.toFixed(1)}, right ${box.right.toFixed(1)}, top ${box.top.toFixed(1)}, bottom ${box.bottom.toFixed(1)}`
}

/** How far two boxes lie over one another, in each direction: none where they lie apart or only touch. */
function overlapOf(first: Box, second: Box): { readonly width: number; readonly height: number } {
  return {
    width: Math.max(0, Math.min(first.right, second.right) - Math.max(first.left, second.left)),
    height: Math.max(0, Math.min(first.bottom, second.bottom) - Math.max(first.top, second.top))
  }
}

/** Puts the pointer on the message's words, which holds the message while the case reads. */
async function holdMessage(page: Page): Promise<void> {
  const words = await page.locator('.m-shell > .toast .toast-text').boundingBox()
  if (words === null) throw new Error('the message has no words drawn')
  await page.mouse.move(words.x + words.width / 2, words.y + words.height / 2)
}

/**
 * How far the session passes the place (the room the place has to scroll) and how much height the body keeps over its
 * least while it does not. The foot grows by what a keyboard covers, one for one, so the two together say how much more
 * a keyboard must cover for the place to scroll by a given distance: the spare of the body, then that distance, less
 * the room the place already has. Neither reading depends on how far the place has scrolled or on the message.
 */
function readFit(page: Page): Promise<{ readonly room: number; readonly spare: number }> {
  return page.evaluate(() => {
    const place = document.querySelector<HTMLElement>('.m-main')
    const body = document.querySelector<HTMLElement>('.m-session > .ms-body')
    if (place === null || body === null) throw new Error('the place or the body is not drawn')
    const least = parseFloat(getComputedStyle(body).minHeight)
    if (Number.isNaN(least)) throw new Error('the body has no least height')
    return { room: place.scrollHeight - place.clientHeight, spare: Math.max(0, body.getBoundingClientRect().height - least) }
  })
}

/** The keyboard's measure on the document, as the page keeps it. */
function measuredKeyboard(page: Page): Promise<string> {
  return page.evaluate(() => getComputedStyle(document.documentElement).getPropertyValue('--keyboard').trim())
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
 * Where the message, the top bar, Send and the field's line that holds the caret lie, whether the page holds the message
 * under the bar, and how far the place has scrolled. The caret stands at the end of the text and the field is scrolled to
 * its end, so its line is the last that the field shows: from one line's height above the foot of the field's text. `sendHit`
 * and `caretHit` say whether what lies at the centre of Send and of the editable part of that line is Send and the field.
 */
function readHeld(page: Page) {
  return page.evaluate(() => {
    const find = <T extends HTMLElement>(selector: string): T => {
      const found = document.querySelector<T>(selector)
      if (found === null) throw new Error(`nothing matches ${selector}`)
      return found
    }
    const boxOf = (box: DOMRect) => ({ left: box.left, top: box.top, right: box.right, bottom: box.bottom })
    const toast = find('.m-shell > .toast')
    const send = find('[data-watch="send"]')
    const field = find<HTMLTextAreaElement>('.m-session > .m-composer textarea:not([data-program-keyboard])')
    const place = find('.m-main')
    const style = getComputedStyle(field)
    const lineHeight = parseFloat(style.lineHeight)
    if (Number.isNaN(lineHeight)) throw new Error('the field has no line height')
    const fieldBox = field.getBoundingClientRect()
    const foot = fieldBox.top + field.clientTop + field.clientHeight - (parseFloat(style.paddingBottom) || 0)
    const caret = { left: fieldBox.left, top: foot - lineHeight, right: fieldBox.right, bottom: foot }
    const hits = (box: { left: number; top: number; right: number; bottom: number }, owner: HTMLElement): boolean => {
      const found = document.elementFromPoint((box.left + box.right) / 2, (box.top + box.bottom) / 2)
      return found !== null && owner.contains(found)
    }
    const sendBox = boxOf(send.getBoundingClientRect())
    return {
      held: toast.hasAttribute('data-held'),
      title: toast.getAttribute('data-compact') === 'title',
      toast: boxOf(toast.getBoundingClientRect()),
      send: sendBox,
      caret,
      bar: find('.m-topbar').getBoundingClientRect().bottom,
      width: window.innerWidth,
      height: window.innerHeight,
      covered: parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--keyboard')) || 0,
      scrolled: place.scrollTop,
      room: place.scrollHeight - place.clientHeight,
      atEnd: field.selectionStart === field.selectionEnd && field.selectionEnd === field.value.length,
      toEnd: Math.max(0, field.scrollHeight - field.clientHeight - field.scrollTop),
      sendHit: hits(sendBox, send),
      // The line-count button occupies the trailing padding. Keep the full line for the overlap check.
      caretHit: hits({
        ...caret,
        left: caret.left + parseFloat(style.paddingLeft),
        right: caret.right - parseFloat(style.paddingRight)
      }, field)
    }
  })
}

/**
 * With a keyboard that the session passes the place under, the page's own rest scrolls the place to put the field's
 * line on the keyboard's edge. Under the top bar there lies then little of the session above the composer, so the message,
 * which is taller than its own Dismiss, has no room above the composer: the page holds it under the top bar, over the upper
 * part of what lies under it. Held, it stands whole inside the screen and clear of the top bar, and it covers no part
 * of Send and no part of the field's line that holds the caret, so that Send is pressed and the caret is read as they are
 * where there is no message. The keyboard is worked out at run time from the page's measures.
 */
test("a message held under the top bar covers no part of Send or of the caret's line when the page rests the field on a keyboard by scrolling the place, and Send sends", async ({
  page
}) => {
  await openSessionConversation(page, 'ios', SCREENS[1], 1)
  await fillTooLong(page)
  await raiseOnSession(page)
  const field = page.getByLabel('Message this session')
  // The caret stands at the end of the text, as it does after the text is typed, and the field is scrolled to its end.
  await field.evaluate((node) => {
    const area = node as HTMLTextAreaElement
    area.setSelectionRange(area.value.length, area.value.length)
    area.scrollTop = area.scrollHeight
  })
  await field.focus()
  // The keyboard moves the message, and the pointer that held it lies where it was: the message goes its time after the
  // pointer has left it. The pointer is put back on its words after each change that moves them.
  await keyboard(page, PROBE_KEYBOARD)
  await expect
    .poll(() => measuredKeyboard(page), { message: 'the page measures the first keyboard', timeout: PRESENTATION_DEADLINE })
    .toBe(`${String(PROBE_KEYBOARD)}px`)
  await holdMessage(page)
  await settle(page)
  const probed = await readFit(page)
  // What the session passes the place by, or what its body keeps over its least, is made up to the scroll that the case
  // asks for by more keyboard: the foot grows by what the keyboard covers, one for one.
  const covered = Math.ceil(PROBE_KEYBOARD + LEAST_SCROLL + SCROLL_MARGIN + probed.spare - probed.room)
  await keyboard(page, covered)
  await expect
    .poll(() => measuredKeyboard(page), { message: 'the page measures the keyboard', timeout: PRESENTATION_DEADLINE })
    .toBe(`${String(covered)}px`)
  await holdMessage(page)
  await expect
    .poll(() => page.evaluate(() => document.querySelector<HTMLElement>('.m-main')?.scrollTop ?? -1), {
      message: `the page rests the field on the keyboard's edge by scrolling the place (a keyboard of ${String(covered)} points, worked out from the room ${String(probed.room)} and the spare ${String(probed.spare)} under ${String(PROBE_KEYBOARD)})`,
      timeout: PRESENTATION_DEADLINE
    })
    .toBeGreaterThanOrEqual(LEAST_SCROLL)
  await settle(page)
  await holdMessage(page)
  const reading = await readHeld(page)
  const keyboardTop = reading.height - reading.covered
  const boxes = [
    `the message ${boxWords(reading.toast)}`,
    `Send ${boxWords(reading.send)}`,
    `the caret's line ${boxWords(reading.caret)}`,
    `the top bar's foot ${reading.bar.toFixed(1)}`,
    `the keyboard's top ${keyboardTop.toFixed(1)}`,
    `the window ${String(reading.width)} by ${String(reading.height)}`,
    `the place scrolled ${String(reading.scrolled)} of ${String(reading.room)}`
  ].join('; ')

  expect(reading.held, `the page holds the message under the top bar: ${boxes}`).toBe(true)
  expect(
    reading.atEnd && reading.toEnd <= 1,
    `the caret stands at the end of the text, on the last line that the field shows: ${boxes}`
  ).toBe(true)
  // A visible strip of the switch can rule out even a single row below the bar.
  if (!reading.title) {
    expect(reading.toast.top, `the message's top against the top bar's foot, in pixels: ${boxes}`).toBeGreaterThanOrEqual(
      reading.bar - 0.5
    )
  }
  expect(reading.toast.left, `the message's left edge against the screen's, in pixels: ${boxes}`).toBeGreaterThanOrEqual(-0.5)
  expect(reading.toast.right, `the message's right edge against the screen's, in pixels: ${boxes}`).toBeLessThanOrEqual(
    reading.width + 0.5
  )
  expect(reading.toast.bottom, `the message's foot against the keyboard's top, in pixels: ${boxes}`).toBeLessThanOrEqual(
    keyboardTop + 0.5
  )
  // No part of Send, and no part of the field's line that holds the caret, lies under the message.
  const overSend = overlapOf(reading.toast, reading.send)
  expect(
    Math.min(overSend.width, overSend.height),
    `the message covers no part of Send (it lies over Send by ${overSend.width.toFixed(1)} wide and ${overSend.height.toFixed(1)} high): ${boxes}`
  ).toBeLessThanOrEqual(0.5)
  const overCaret = overlapOf(reading.toast, reading.caret)
  expect(
    Math.min(overCaret.width, overCaret.height),
    `the message covers no part of the caret's line (it lies over it by ${overCaret.width.toFixed(1)} wide and ${overCaret.height.toFixed(1)} high): ${boxes}`
  ).toBeLessThanOrEqual(0.5)
  expect(reading.sendHit, `the centre of Send is Send's: ${boxes}`).toBe(true)
  expect(reading.caretHit, `the editable centre of the caret's line is the field's: ${boxes}`).toBe(true)

  await expectNoticeRoom(page)

  // A prompt that can be sent, typed and pressed as a person does, with the keyboard still up and the message held.
  expect(await page.evaluate(() => window.krTestHost?.submissions ?? -1), 'the host has received no send yet').toBe(0)
  await field.fill('Run the tests again.')
  await page.getByRole('button', { name: 'Send', exact: true }).click()
  await expect
    .poll(() => page.evaluate(() => window.krTestHost?.submissions ?? -1), {
      message: 'a press on Send under the held message sends the prompt',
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
    .poll(async () => (await readings()).aboveComposer, {
      message: 'the message rests above the composer',
      timeout: 500
    })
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

// KR-REQ-13.19: sample the visible card on each frame, including the first and last of the fade.
type NoticeWatch = Window & {
  noticeFocus?: { phases: string[]; presses: string[]; mark: (phase: string) => void; finish: () => void }
  noticeWatch?: { frames: number; failures: string[]; announcements: number; finish: () => void }
}

// Listen in the page so there is no extra browser round trip between dismissal and the next press.
async function traceNoticeFocus(page: Page): Promise<void> {
  await page.evaluate(() => {
    const phases: string[] = []
    const presses: string[] = []
    const describe = (node: EventTarget | null) => {
      if (!(node instanceof Element)) return 'none'
      const button = node.closest('button')
      return button?.getAttribute('aria-label') ?? node.tagName
    }
    const mark = (phase: string) => {
      if (phases.length >= 32) return
      const keyboard = getComputedStyle(document.documentElement).getPropertyValue('--keyboard')
      phases.push(`${phase}: ${describe(document.activeElement)} ${keyboard}`)
    }
    const events = ['focusout', 'focusin', 'pointerdown', 'pointerup', 'mousedown', 'click', 'compositionstart', 'compositionend']
    const read = (event: Event) => {
      const node = event.target
      if (event.type === 'pointerdown' && presses.length < 3) {
        const card = node instanceof Element ? node.closest('.toast') : null
        presses.push(card === null ? 'outside' : card.hasAttribute('data-leaving') ? 'leaving' : describe(node))
      }
      mark(`${event.type} on ${describe(node)}`)
    }
    for (const type of events) document.addEventListener(type, read, true)
    const watched = window as NoticeWatch
    watched.noticeFocus = {
      phases, presses, mark,
      finish: () => {
        for (const type of events) document.removeEventListener(type, read, true)
      }
    }
    mark('initial draft')
  })
}

async function checkDraftFocus(page: Page, phase: string): Promise<void> {
  const reading = await page.evaluate((name) => {
    const trace = (window as NoticeWatch).noticeFocus
    if (trace === undefined) throw new Error('missing focus trace')
    trace.mark(name)
    return {
      focused: document.activeElement === document.querySelector('.ms-field textarea'),
      phases: trace.phases
    }
  }, phase)
  expect(reading.focused, reading.phases.join('; ')).toBe(true)
}

/** A theme change animates the buttons independently of the card. */
async function checkNoticeContrast(page: Page, scheme: 'light' | 'dark'): Promise<void> {
  const controls = page.locator('.m-shell > .toast .toast-controls .btn, .m-session .ms-send-button')
  const changing = await controls.evaluateAll((buttons) => buttons.flatMap((button) => {
    const { color, backgroundColor } = getComputedStyle(button)
    return button.getAnimations().map((run) => ({
      label: button.textContent, color, backgroundColor,
      property: run instanceof CSSTransition ? run.transitionProperty : run.playState
    }))
  }))
  await expect.poll(() => controls.evaluateAll((buttons, theme) => {
    return matchMedia(`(prefers-color-scheme: ${theme})`).matches && buttons.length === 2 &&
      buttons.every((button) => button.getAnimations().length === 0)
  }, scheme), { intervals: [50], timeout: 2000 }).toBe(true)
  const readings = await controls.evaluateAll((buttons) => {
    const context = document.createElement('canvas').getContext('2d')
    if (!context) throw new Error('No colour probe')
    // Resolve CSS colour mixes in the same sRGB space as the screenshot.
    const luminance = (colour: string) => {
      context.clearRect(0, 0, 1, 1)
      context.fillStyle = 'transparent'
      context.fillStyle = colour
      context.fillRect(0, 0, 1, 1)
      const [r, g, b, a] = context.getImageData(0, 0, 1, 1).data
      if (a !== 255) throw new Error(colour)
      const linear = (channel: number) => {
        const value = channel / 255
        return value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4
      }
      return 0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
    }
    return buttons.map((button) => {
      const { color, backgroundColor } = getComputedStyle(button)
      const ink = luminance(color)
      const fill = luminance(backgroundColor)
      return { label: button.textContent, color, backgroundColor, ratio: (Math.max(ink, fill) + 0.05) / (Math.min(ink, fill) + 0.05) }
    })
  })
  console.log('NOTICE-CONTRAST', JSON.stringify({ scheme, changing, readings }))
  expect(readings).toHaveLength(2)
  for (const reading of readings) expect(reading.ratio, JSON.stringify(reading)).toBeGreaterThanOrEqual(4.5)
}

async function watchNotice(page: Page, target: number): Promise<void> {
  await installNoticeCheck(page)
  await page.evaluate((minimum) => {
    const observer = new MutationObserver((records) => {
      for (const record of records) {
        for (const node of record.addedNodes) {
          if (node.textContent?.includes('studio needs your confirmation') === true) result.announcements++
        }
      }
    })
    for (const region of document.querySelectorAll('[data-announcements]')) observer.observe(region, { childList: true })
    let next = 0
    const result = {
      frames: 0,
      failures: [] as string[],
      announcements: 0,
      finish: () => {
        cancelAnimationFrame(next)
        observer.disconnect()
        if (performance.now() >= deadline) result.failures.push('sampling ended before the final action')
      }
    }
    const watched = window as NoticeWatch
    watched.noticeWatch = result
    const sample = () => {
      const toast = document.querySelector('.m-shell > .toast')
      if (performance.now() >= deadline) {
        result.failures.push('frame limit reached')
        return
      }
      next = requestAnimationFrame(sample)
      if (toast === null || result.failures.length > 0) return
      result.frames++
      const card = toast.getBoundingClientRect()
      const fail = (what: string, box: DOMRect) => {
        result.failures.push(JSON.stringify({ what, box, card }))
      }
      if (document.querySelector('.m-sessionbar') === null && toast.hasAttribute('data-leaving')) {
        if (toast.getAttribute('data-compact') !== 'title') fail('moved after Review', card)
        return
      }
      result.failures.push(...window.checkNoticeRoom())
      for (const button of toast.querySelectorAll('button')) {
        const box = button.getBoundingClientRect()
        if (box.width < minimum || box.height < minimum || box.left < card.left || box.right > card.right) fail('target', box)
        for (const x of [box.left + 3, box.right - 3]) {
          const hit = document.elementFromPoint(x, box.top + box.height / 2)
          if (!toast.contains(hit)) fail('hit outside notice', box)
          if (!toast.hasAttribute('data-leaving') && !button.contains(hit)) fail('missed control', box)
        }
      }
    }
    const deadline = performance.now() + 25_000
    next = requestAnimationFrame(sample)
  }, target)
}

for (const surface of ['ios', 'android'] as const) {
  for (const scale of [1, LARGEST]) {
    for (const screen of SCREENS) {
      test(`the session notice keeps the keyboard controls clear on ${surface} at scale ${String(scale)} and width ${String(screen.width)}`, async ({ page }) => {
        const target = surface === 'ios' ? 44 : 48
        const narrow = screen.width === 320
        const reducedMotion = (scale === LARGEST) !== narrow ? 'reduce' : 'no-preference'
        await page.emulateMedia({ reducedMotion })
        await openSessionConversation(page, surface, screen, scale)
        const capture = async (place: 'title' | 'row') => {
          for (const colorScheme of ['dark', 'light'] as const) {
            await page.emulateMedia({ colorScheme, reducedMotion })
            await atRest(page)
            await checkNoticeContrast(page, colorScheme)
            const size = `${String(screen.width)}x${String(screen.height)}-${String(Math.round(100 * scale))}`
            const name = `notice-${place}-${surface}-${size}-${colorScheme}-${test.info().project.name}`
            await page.screenshot({ path: screenshotPath(name) })
          }
        }
        const bar = page.locator('.m-sessionbar')
        await expect(bar.getByRole('button', { name: 'Session actions' })).toBeVisible()
        const heading = await bar.getByRole('heading').innerText()
        const state = await bar.locator('.m-sessionbar-state').innerText()
        const field = page.getByLabel('Message this session')
        await field.fill('Keep this draft')
        await traceNoticeFocus(page)
        await checkDraftFocus(page, 'before keyboard')
        await page.evaluate(() => {
          document.documentElement.style.setProperty('--safe-top', '12px')
          document.documentElement.style.setProperty('--safe-left', '10px')
          document.documentElement.style.setProperty('--safe-right', '10px')
          document.documentElement.style.setProperty('--safe-bottom', '16px')
        })
        await keyboard(page, PROBE_KEYBOARD)
        await settle(page)
        await checkDraftFocus(page, 'first keyboard')
        // Set the keyboard edge from the actual height of the row, including any wrapped controls.
        const below = await page.evaluate(() => {
          const line = document.querySelector('.ms-composer-line')?.getBoundingClientRect()
          const bar = document.querySelector('.m-sessionbar')?.getBoundingClientRect()
          if (line === undefined || bar === undefined) throw new Error('missing composer or bar')
          return Math.floor(window.innerHeight - bar.bottom - line.height)
        })
        const covered = below - target + 8
        await keyboard(page, covered)
        await settle(page)
        await checkDraftFocus(page, 'tall keyboard')
        await field.evaluate((node) => {
          const area = node as HTMLTextAreaElement
          area.setSelectionRange(2, 5)
          area.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true, data: 'あ' }))
        })
        await watchNotice(page, target)
        await askForConfirmation(page, 'request-1')
        const toast = page.locator('.m-shell > .toast')
        await expect(toast).toHaveAttribute('data-compact', 'title')
        await expect(toast).toContainText('studio needs your confirmation')
        await expect(page.locator('.m-sessionbar').getByRole('heading')).toHaveCount(1)
        expect(heading).toBe('Session')
        await expect(bar.getByRole('heading')).toHaveAccessibleName(heading)
        expect(await bar.locator('.m-sessionbar-title').ariaSnapshot()).toContain(heading)
        await expect(bar.locator('.m-sessionbar-state')).toHaveText(state)
        if (state !== '') expect(await bar.locator('.m-sessionbar-title').ariaSnapshot()).toContain(state)
        await capture('title')
        const review = toast.getByRole('button', { name: 'Review request', exact: true })
        await expect(review.locator('.toast-reason')).toBeVisible()
        expect(await review.evaluate((node) => node.scrollWidth <= node.clientWidth && node.scrollHeight <= node.clientHeight)).toBe(true)
        await review.click({ trial: true, timeout: PRESENTATION_DEADLINE })
        await atRest(page)
        const dismiss = toast.getByRole('button', { name: 'Dismiss' })
        await dismiss.hover()
        await checkDraftFocus(page, 'notice entry')
        // The last tool control can occupy part of the space below the switch.
        // Lower the keyboard by the measured deficit until a full target fits.
        let rowKeyboard = covered
        const readings = []
        for (let step = 0; step < 10; step++) {
          const space = await page.evaluate(() => {
            window.checkNoticeRoom()
            return window.noticeSpace
          })
          readings.push({ keyboard: rowKeyboard, ...space })
          if (space.height >= target || step === 9) break
          rowKeyboard -= Math.ceil(target - space.height) + 4
          expect(rowKeyboard, JSON.stringify(readings)).toBeGreaterThan(0)
          await keyboard(page, rowKeyboard)
          await settle(page)
        }
        expect(readings.at(-1)?.height, JSON.stringify(readings)).toBeGreaterThanOrEqual(target)
        await expect(toast, JSON.stringify(readings)).toHaveAttribute('data-compact', 'row')
        await capture('row')
        await checkDraftFocus(page, 'compact row')
        await keyboard(page, PROBE_KEYBOARD)
        await settle(page)
        await keyboard(page, 80)
        await page.setViewportSize({ width: screen.height, height: screen.width })
        await settle(page)
        await dismiss.hover()
        await checkDraftFocus(page, 'landscape')
        await expectNoticeRoom(page)
        await page.setViewportSize(screen)
        await settle(page)
        await keyboard(page, covered)
        await settle(page)
        await expect(toast).toHaveAttribute('data-compact', 'title')
        if (narrow) {
          await keyboard(page, rowKeyboard)
          await settle(page)
          await expect(toast).toHaveAttribute('data-compact', 'row')
        }
        await checkDraftFocus(page, 'portrait before dismissal')
        const point = await dismiss.boundingBox()
        if (point === null) throw new Error('missing Dismiss')
        const x = point.x + point.width / 2
        const y = point.y + point.height / 2
        await page.mouse.click(x, y)
        await page.mouse.down()
        await checkDraftFocus(page, 'second press held')
        await expect(toast).toHaveCount(0)
        await page.mouse.up()
        await settle(page)
        const report = await page.evaluate(() => {
          const watch = (window as NoticeWatch).noticeWatch
          if (watch === undefined) throw new Error('missing watch')
          const trace = (window as NoticeWatch).noticeFocus
          if (trace === undefined) throw new Error('missing focus trace')
          trace.mark('released after fade')
          trace.finish()
          return {
            frames: watch.frames, failures: watch.failures, announcements: watch.announcements,
            phases: trace.phases, presses: trace.presses
          }
        })
        console.log(report.phases.join('; '))
        expect(report.presses, report.phases.join('; ')).toEqual(['Dismiss', 'leaving'])
        expect(report.phases.some((phase) => phase.startsWith('focusout') || phase.startsWith('compositionend'))).toBe(false)
        expect(report.failures).toEqual([])
        expect(report.frames).toBeGreaterThan(1)
        expect(report.announcements).toBe(1)
        await expect(field).toBeFocused()
        await expect(field).toHaveValue('Keep this draft')
        expect(await field.evaluate((node) => {
          const area = node as HTMLTextAreaElement
          return [area.selectionStart, area.selectionEnd]
        })).toEqual([2, 5])
        expect(await measuredKeyboard(page)).toBe(`${String(narrow ? rowKeyboard : covered)}px`)
        expect(await page.evaluate(() => window.krTestHost?.submissions ?? -1)).toBe(0)
        await field.dispatchEvent('compositionend', { data: 'あ' })
        await keyboard(page, covered)
        await settle(page)
        await expect(field).toBeFocused()
        await expect(field).toHaveValue('Keep this draft')
        await expect.poll(() => measuredKeyboard(page)).toBe(`${String(covered)}px`)
        await askForConfirmation(page, 'request-2')
        await expect(toast).toHaveAttribute('data-compact', 'title')
        await review.click()
        await expect(toast).toHaveCount(0)
        await expect(page.locator('.m-sessionbar')).toHaveCount(0)
        await expect(page.getByRole('heading', { name: 'Needs you', exact: true })).toBeVisible()
        const row = page.getByTestId('confirmation-row')
        await expect(row).toHaveAttribute('aria-labelledby', 'confirmation-request-2')
        await expect(row).toHaveAccessibleName('Pair a new device · studio')
        await expect(row).toBeFocused()
        await expect(row.getByTestId('confirm-request')).toBeEnabled()
        expect(await page.evaluate(() => window.krTestHost?.reviewed)).toEqual([])
        expect(await page.evaluate(() =>
          window.krTestHost?.terminalViews.flatMap((view) =>
            view.inputs.filter((input) => input.kind !== 'take' && input.kind !== 'release')
          )
        )).toEqual([])
        expect(await page.evaluate(() => window.krTestHost?.submissions ?? -1)).toBe(0)
        expect(await page.evaluate(() => {
          const watch = (window as NoticeWatch).noticeWatch
          if (watch === undefined) throw new Error('missing frame watch')
          watch.finish()
          return watch.failures
        })).toEqual([])
      })
    }
  }
}

test('the session notice keeps the terminal tray and switch reachable after a view change', async ({ page }) => {
  await openSessionConversation(page, 'ios', SCREENS[0], 1)
  await watchNotice(page, 44)
  await askForConfirmation(page, 'tray')
  const toast = page.locator('.m-shell > .toast')
  await expect(toast).toBeVisible()
  await toast.hover()
  await page.getByRole('tab', { name: 'Terminal' }).click()
  await expect(page.getByTestId('mobile-terminal-line').first()).toBeVisible()
  await page.getByRole('button', { name: 'More keys and options' }).click()
  await expect(page.locator('.ms-tray')).toBeVisible()
  await settle(page)
  await expectNoticeRoom(page)
  await page.locator('.ms-tray-grab').click({ trial: true })
  await toast.getByRole('button', { name: 'Dismiss' }).click()
  await expect(toast).toHaveCount(0)
  await expect(page.locator('.ms-tray')).toBeVisible()
  expect(await page.evaluate(() => {
    const watch = (window as NoticeWatch).noticeWatch
    if (watch === undefined || watch.frames < 2) throw new Error('no tray samples')
    watch.finish()
    return watch.failures
  })).toEqual([])
})

test('the session notice ignores a Review press across two different requests', async ({ page }) => {
  await openSessionConversation(page, 'android', SCREENS[1], 1)
  await askForConfirmation(page, 'one')
  const review = page.locator('.m-shell > .toast').getByRole('button', { name: 'Review' })
  await review.hover()
  await page.mouse.down()
  await askForConfirmation(page, 'two')
  await settle(page)
  await page.mouse.up()
  await settle(page)
  await expect(page.locator('.m-sessionbar')).toBeVisible()
  await expect(review).toBeVisible()
  expect(await page.evaluate(() => window.krTestHost?.reviewed)).toEqual([])
})

test.describe('the session notice under a finger', () => {
  test.use({ hasTouch: true })
  test('keeps the draft after Dismiss and a second tap where the title returns', async ({ page }) => {
    await openSessionConversation(page, 'ios', SCREENS[1], 1)
    const field = page.getByLabel('Message this session')
    await field.fill('Keep this draft')
    const covered = await page.evaluate(() => {
      const bar = document.querySelector('.m-sessionbar')?.getBoundingClientRect()
      const line = document.querySelector('.ms-composer-line')?.getBoundingClientRect()
      if (!bar || !line) throw new Error('missing session controls')
      return Math.ceil(innerHeight - bar.bottom - line.height - 36)
    })
    await keyboard(page, covered)
    await settle(page)
    await askForConfirmation(page, 'touch')
    const toast = page.locator('.m-shell > .toast')
    await expect(toast).toHaveAttribute('data-compact', 'title')
    const dismiss = toast.getByRole('button', { name: 'Dismiss' })
    const box = await dismiss.boundingBox()
    if (box === null) throw new Error('no Dismiss target')
    await dismiss.tap()
    await expect(toast).toHaveCount(0)
    await expect(field).toBeFocused()
    expect(await measuredKeyboard(page)).toBe(`${String(covered)}px`)
    await page.touchscreen.tap(box.x + box.width / 2, box.y + box.height / 2)
    await settle(page)
    await expect(field).toHaveValue('Keep this draft')
    expect(await page.evaluate(() => window.krTestHost?.submissions ?? -1)).toBe(0)
    expect(await page.evaluate(() => window.krTestHost?.reviewed)).toEqual([])
  })
})

for (const reducedMotion of ['no-preference', 'reduce'] as const) {
  test(`the session notice preserves ordinary entry motion with ${reducedMotion}`, async ({ page }) => {
    await page.emulateMedia({ reducedMotion })
    await openSessionConversation(page, 'ios', SCREENS[0], 1)
    await page.evaluate(() => {
      document.addEventListener('transitionrun', (event) => {
        if (event.target instanceof HTMLElement && event.target.matches('.m-shell > .toast')) {
          event.target.setAttribute('data-ran-' + event.propertyName, '')
        }
      })
    })
    await askForConfirmation(page, 'motion')
    const toast = page.locator('.m-shell > .toast')
    await expect(toast).toHaveAttribute('data-ran-opacity', '')
    await atRest(page)
    await expect(toast).not.toHaveAttribute('data-held', '')
    if (reducedMotion === 'reduce') await expect(toast).not.toHaveAttribute('data-ran-transform', '')
    else await expect(toast).toHaveAttribute('data-ran-transform', '')
    await expectNoticeRoom(page)
  })
}
