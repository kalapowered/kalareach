/**
 * Keyboard focus in the shell's views, below the top bar that lies over the page.
 *
 * At 720 points and below the shell's top bar is sticky, and an engine that brings a focused control
 * into view knows nothing of it. The page keeps the bar's height, measured by the shell and published
 * as `--workspace-bar-room`, above whatever takes focus in `main`, and the ring that the page draws
 * round a control with it. These cases walk the keyboard through every view of the shell at the
 * windows where the bar is sticky, at the largest text size, and read the room by its value.
 */

import { platform } from 'node:os'

import { expect, test, type Page } from '@playwright/test'

import { settle, type Figures, type Settled, type Settling } from './focus-settle'

/** The largest accessibility size's body text, 53 points, against 17 at the default setting. */
const LARGEST = 53 / 17

/** The shell's narrow query and the height of the windows the cases are held in. */
const SHELL_NARROW = 720
const WINDOW_HEIGHT = 800

/** The windows from the smallest a desktop window is to the widest that has the sticky bar. */
const WIDTHS = [480, 600, 720] as const

/** The ring that the page draws round a control: 2 px, 4 px outside it (`base.css`). */
const FOCUS_RING_ROOM = 6

/** Where the harness bundle is served from (see `setup.spec.ts`). */
const HARNESS =
  (globalThis as { process?: { env?: Record<string, string | undefined> } }).process?.env
    ?.KR_COMPANION_HARNESS_URL ?? '/harness.html'

/** A draft its session no longer has, in the store the harness keeps, before the page loads. */
async function withAnOrphan(page: Page): Promise<void> {
  await page.addInitScript(() => {
    window.localStorage.setItem(
      'kr.fake.device-drafts',
      JSON.stringify({
        counter: 1,
        clock: 1,
        drafts: [
          {
            id: '00000000-0000-4000-8000-000000000001',
            revision: '1',
            sessionId: 'aaaaaaaa-aaaa-4aaa-8aaa-00000000dead',
            applicationInstanceId: null,
            agentBindingRevision: null,
            state: 'orphaned',
            text: 'for a session that went',
            attachments: [],
            copyOf: null,
            createdAtMs: '1700000000001',
            updatedAtMs: '1700000000001'
          }
        ]
      })
    )
  })
}

/**
 * The views that `main` holds, each with what takes the person there from the desktop layout. The
 * kept drafts need a draft that no composer shows, which is the smallest fixture that lists one.
 */
interface View {
  readonly name: string
  readonly orphan?: true
  readonly open: (page: Page) => Promise<void>
}

const nav = (label: string) => async (page: Page) => {
  await page.getByRole('button', { name: label }).first().click()
}

const VIEWS: readonly View[] = [
  { name: 'attention', open: nav('Attention') },
  { name: 'sessions', open: nav('Sessions') },
  { name: 'hosts', open: nav('Hosts') },
  { name: 'devices', open: nav('Devices') },
  { name: 'change sets', open: nav('Change sets') },
  { name: 'plugins', open: nav('Plugins') },
  { name: 'pairing', open: nav('Pair with a host') },
  {
    name: 'kept drafts',
    orphan: true,
    open: async (page) => {
      await nav('Sessions')(page)
      await page.getByTestId('kept-drafts-entry').getByRole('button').click()
    }
  },
  {
    name: 'session conversation',
    open: async (page) => {
      await nav('Sessions')(page)
      await page.locator('[data-testid^="session-row-"]').first().click()
      await page.getByTestId('conversation-scroll').waitFor()
    }
  },
  // The session's other two panes, which a walk of the conversation does not reach: the program's
  // output, which is one pane that takes focus itself, and the raw terminal where the view only looks
  // (a terminal that is controlled gives the keyboard to the program; the cases below take it).
  {
    name: 'session output',
    open: async (page) => {
      await nav('Sessions')(page)
      await page.locator('[data-testid^="session-row-"]').first().click()
      await page.getByRole('tab', { name: 'Output' }).click()
      await page.getByTestId('output-scroll').waitFor()
    }
  },
  {
    name: 'session terminal',
    open: async (page) => {
      await nav('Sessions')(page)
      await page.locator('[data-testid^="session-row-"]').first().click()
      await page.getByRole('tab', { name: 'Terminal' }).click()
      await page.getByTestId('raw-terminal').waitFor()
    }
  }
]

/** Fixed fonts, so that the widths are the runner's own wherever it runs, and the text size. */
async function sizeTo(page: Page, width: number, height: number, ratio: number): Promise<void> {
  await page.addStyleTag({ content: ':root { --font-ui: Verdana, "DejaVu Sans", sans-serif !important; }' })
  await page.setViewportSize({ width, height })
  await page.evaluate((value) => {
    document.documentElement.style.setProperty('--text-scale', String(value))
  }, ratio)
  expect(await page.evaluate(() => parseFloat(getComputedStyle(document.documentElement).fontSize))).toBeCloseTo(
    16 * ratio,
    1
  )
}

/** Two frames, so that what the shell measures and writes on a change has been drawn. */
function frames(page: Page): Promise<unknown> {
  return page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))))
}

/** Waits for every motion that has an end to end. */
async function settled(page: Page): Promise<void> {
  await page.evaluate(() =>
    Promise.all(
      document
        .getAnimations()
        .filter((each) => Number.isFinite(Number(each.effect?.getComputedTiming().endTime)))
        .map((each) => each.finished.catch(() => undefined))
    )
  )
}

/** Opens a view from the desktop layout, then makes the window the case asks for. */
async function openView(page: Page, view: View, width: number, height: number, ratio: number): Promise<void> {
  if (view.orphan === true) await withAnOrphan(page)
  await page.setViewportSize({ width: 1280, height: 720 })
  await page.goto(HARNESS)
  await page.waitForSelector('.app-shell')
  await view.open(page)
  await page.mouse.move(0, 0)
  await sizeTo(page, width, height, ratio)
  await settled(page)
  await frames(page)
}

/** One stop of the keyboard, read where the engine left the window. */
interface Stop {
  label: string
  inMain: boolean
  radio: boolean
  ring: number
  top: number
  bottom: number
  lineTop: number
  /** The visible box of the panes that scroll inside the page and hold the control (the window's own edges when none do). */
  clipTop: number
  clipBottom: number
  /** The control is a pane that scrolls itself and is not a form control, which Chromium places by its own rule (see `expectFocusWhole`). */
  scrolls: boolean
  scrollY: number
  innerHeight: number
}

/**
 * Where the focused control lies, with the ring that the page draws round it, and the line it must
 * stay below: the top bar's lower edge where that bar is sticky (it lies over the page), the window's
 * top where it scrolls away with the page. A pane that scrolls inside the page cuts what lies in it at
 * its own edges, so the visible box of each such pane the control lies in is read too. A frame that
 * clips and does not scroll, like the table of sessions, is not a pane: each row fills the table, so
 * the table cuts the sides of every row's ring and the lower line of the last row's ring (the head
 * row protects the first row's top). That cut is the product's, older than the room, and is not what
 * these cases read.
 */
function focusedStop(page: Page): Promise<Stop | null> {
  return page.evaluate(() => {
    const main = document.getElementById('main')
    const active = document.activeElement
    if (!main || !active || active === document.body) return null
    const topBar = document.querySelector('.topbar')
    const lineTop =
      topBar !== null && getComputedStyle(topBar).position === 'sticky' ? topBar.getBoundingClientRect().bottom : 0
    const box = active.getBoundingClientRect()
    const style = getComputedStyle(active)
    const ring = style.outlineStyle === 'none' ? 0 : parseFloat(style.outlineOffset) + parseFloat(style.outlineWidth)
    let top = box.top - ring
    let bottom = box.bottom + ring
    // A frame that shows the focus for what lies in it (the search field's) draws its ring round the
    // frame and not round the control, so its box and its ring are the control's too.
    for (let up = active.parentElement; up !== null && up !== document.body; up = up.parentElement) {
      const frameStyle = getComputedStyle(up)
      if (!up.matches(':focus-within') || frameStyle.outlineStyle === 'none') continue
      const reach = parseFloat(frameStyle.outlineOffset) + parseFloat(frameStyle.outlineWidth)
      const frame = up.getBoundingClientRect()
      top = Math.min(top, frame.top - reach)
      bottom = Math.max(bottom, frame.bottom + reach)
    }
    let clipTop = -Infinity
    let clipBottom = Infinity
    const scrolls = (each: Element): boolean => ['auto', 'scroll'].includes(getComputedStyle(each).overflowY)
    for (let up = active.parentElement; up !== null && up !== document.body; up = up.parentElement) {
      if (!scrolls(up)) continue
      const pane = up.getBoundingClientRect()
      clipTop = Math.max(clipTop, pane.top + up.clientTop)
      clipBottom = Math.min(clipBottom, pane.top + up.clientTop + up.clientHeight)
    }
    const text = (active.getAttribute('aria-label') ?? active.getAttribute('data-testid') ?? active.textContent ?? '')
      .trim()
      .slice(0, 40)
    return {
      label: text.length > 0 ? text : active.tagName.toLowerCase(),
      inMain: main.contains(active),
      radio: active instanceof HTMLInputElement && active.type === 'radio',
      ring,
      top,
      bottom,
      lineTop,
      clipTop,
      clipBottom,
      scrolls: scrolls(active) && !(active instanceof HTMLInputElement || active instanceof HTMLSelectElement || active instanceof HTMLTextAreaElement),
      scrollY: window.scrollY,
      innerHeight: window.innerHeight
    }
  })
}

/**
 * What `settle` compares of a stop: the control, and every quantity that says where it stands and
 * what bounds its room: the scroll, the lines of its box with its ring, the top bar's lower edge, the
 * visible box of the pane that holds it, and the window's height. `label` names the stop in a finding.
 */
function stopFigures(stop: Stop, label = stop.label): Figures {
  return {
    label,
    at: {
      scroll: stop.scrollY,
      top: stop.top,
      bottom: stop.bottom,
      ring: stop.ring,
      'room top': stop.lineTop,
      'pane top': stop.clipTop,
      'pane bottom': stop.clipBottom,
      'window height': stop.innerHeight
    }
  }
}

/**
 * Reads what a key or a focus call has moved focus to once the page has answered it (`settle`). A
 * case that reads where a control stands goes through this, not through a wait of its own, and takes
 * the stop's findings from `found`: nothing, where the stop settled in its room.
 */
async function answered<T>(page: Page, how: Settling<T>): Promise<Settled<T>> {
  const stop = await settle(page, how)
  if (stop === null) throw new Error(`${how.site}: focus was lost from the page`)
  return stop
}

/**
 * Every control of `main` that the keyboard reaches, by its text, in the page's order. A radio is
 * left out: the keyboard stops at one radio of a group, which one depends on the engine and on the
 * choice made, and a walk leaves the rest to the arrow keys. The walk still reads where it stops.
 */
function reachableInMain(page: Page): Promise<string[]> {
  return page.evaluate(() => {
    const main = document.getElementById('main')
    if (!main) throw new Error('the page has no main region')
    return Array.from(
      main.querySelectorAll<HTMLElement>('a[href], button, input, select, textarea, summary, [tabindex]')
    )
      .filter(
        (each) =>
          !each.matches(':disabled') &&
          !each.matches('input[type="radio"]') &&
          each.getAttribute('tabindex') !== '-1' &&
          each.closest('[inert], [aria-hidden="true"]') === null &&
          each.checkVisibility({ visibilityProperty: true })
      )
      .map((each) => {
        const text = (each.getAttribute('aria-label') ?? each.getAttribute('data-testid') ?? each.textContent ?? '')
          .trim()
          .slice(0, 40)
        return text.length > 0 ? text : each.tagName.toLowerCase()
      })
  })
}

/**
 * Moves focus through the whole page with the keyboard and reads every stop in `main`: forward from
 * the skip link to the first control after `main`, or back from the harness's own control, which
 * stands after the shell, to the first control before `main`. Each stop in `main` is read once the
 * page has answered the key, by what `findingsOf` says of it. WebKit on a Mac moves through buttons
 * only with Option held, as Safari does; no other engine or platform does.
 */
async function walkFocus(
  page: Page,
  back: boolean,
  option: boolean,
  findingsOf: (stop: Stop) => string[]
): Promise<Settled<Stop>[]> {
  await page.evaluate((towardsTheEnd) => {
    window.scrollTo({ top: towardsTheEnd ? document.documentElement.scrollHeight : 0, behavior: 'instant' })
    const from = towardsTheEnd ? document.getElementById('kr-strip-toggle') : document.querySelector('.skip-link')
    if (!(from instanceof HTMLElement)) throw new Error('the walk has nowhere to start')
    from.focus({ preventScroll: true })
  }, back)
  const stops: Settled<Stop>[] = []
  let entered = false
  for (let move = 0; move < 120; move += 1) {
    await page.keyboard.press(`${option ? 'Alt+' : ''}${back ? 'Shift+Tab' : 'Tab'}`)
    // A stop outside `main` is not checked and is read once; one in it is read once the page has answered.
    const stop = await answered(page, {
      site: `the walk of main ${back ? 'back' : 'forward'}, after key ${String(move + 1)}`,
      read: () => focusedStop(page),
      figures: (each) => stopFigures(each, `${back ? 'back' : 'forward'}, ${each.label}`),
      findingsOf: (each) => (each.inMain ? findingsOf(each) : null)
    })
    if (stop.reading.inMain) {
      entered = true
      stops.push(stop)
    } else if (entered) {
      return stops
    }
  }
  throw new Error(`focus did not leave the main region going ${back ? 'back' : 'forward'} in 120 moves`)
}

/**
 * Every control that takes focus in the open view is shown whole: its box with its ring lies below
 * the top bar's lower edge (the window's top where the bar scrolls away), above the window's foot,
 * and inside the visible box of every pane that scrolls inside the page and holds it. A control
 * taller than the room between the bar and the foot cannot be shown whole by any scroll, and is a
 * fault here at the foot; no fixture of a view has one. A pane that takes focus itself (the kept
 * draft's text) is brought to the foot by Chromium's focus a pixel lower than `scrollIntoView` puts
 * the same box (measured: the box ends 795.5 against 794.5, where the room asks for 794), so at the
 * foot such a pane is allowed 2 px in Chromium. WebKit, and a form control that scrolls (a text area:
 * the engines give it `overflow-y: auto`), are held to 0.5 like every other control.
 */
async function expectFocusWhole(page: Page, browserName: string, topBarLies: boolean): Promise<void> {
  const option = browserName === 'webkit' && platform() === 'darwin'
  const expected = (await reachableInMain(page)).sort()
  expect(expected.length, 'the controls of the view that the page holds').toBeGreaterThan(0)
  const found: string[] = []
  for (const direction of ['forward', 'back'] as const) {
    const stops = await walkFocus(page, direction === 'back', option, (stop) =>
      wholeFindings(stop, direction, browserName, topBarLies)
    )
    expect(
      stops
        .filter((each) => !each.reading.radio)
        .map((each) => each.reading.label)
        .sort(),
      `the controls that focus reached going ${direction}, against the enabled controls of the view`
    ).toEqual(expected)
    for (const stop of stops) found.push(...stop.found)
  }
  expect(found, 'where a control that took focus is not whole below the top bar').toEqual([])
}

/** What is wrong with one stop of the walk: a function of the stop alone, which `settle` asks of every reading. */
function wholeFindings(stop: Stop, direction: 'forward' | 'back', browserName: string, topBarLies: boolean): string[] {
  const found: string[] = []
  const where = `${direction}, ${stop.label}, scroll ${String(Math.round(stop.scrollY))}`
  if ((stop.lineTop > 0) !== topBarLies) {
    found.push(`${where}: the top bar ${topBarLies ? 'does not lie' : 'lies'} over the page (its lower edge ${stop.lineTop.toFixed(1)})`)
  }
  const sizes = `ring box ${stop.top.toFixed(1)} to ${stop.bottom.toFixed(1)}, the line at ${stop.lineTop.toFixed(1)}, the window ${String(stop.innerHeight)} high`
  if (stop.top < stop.lineTop - 0.5) {
    found.push(`${where}: its ring starts ${(stop.lineTop - stop.top).toFixed(1)} px above the top bar's lower edge (${sizes})`)
  }
  const atTheFoot = stop.scrolls && browserName === 'chromium' ? 2 : 0.5
  if (stop.bottom > stop.innerHeight + atTheFoot) {
    found.push(`${where}: its ring ends ${(stop.bottom - stop.innerHeight).toFixed(1)} px below the window's foot (${sizes})`)
  }
  if (stop.top < stop.clipTop - 0.5) {
    found.push(`${where}: its ring starts ${(stop.clipTop - stop.top).toFixed(1)} px above the visible box of the pane it lies in (${sizes}, the pane from ${stop.clipTop.toFixed(1)})`)
  }
  if (stop.bottom > stop.clipBottom + 0.5) {
    found.push(`${where}: its ring ends ${(stop.bottom - stop.clipBottom).toFixed(1)} px below the visible box of the pane it lies in (${sizes}, the pane to ${stop.clipBottom.toFixed(1)})`)
  }
  return found
}

/** Where the page stands once what a focus scheduled for a later frame has run: a few frames and a beat. */
async function restingScroll(page: Page): Promise<number> {
  await frames(page)
  await page.waitForTimeout(100)
  await frames(page)
  return page.evaluate(() => window.scrollY)
}

/** Opens the first session's raw terminal at 480 wide and, where asked, takes control of it as the person does. */
async function openTerminal(page: Page, control: boolean): Promise<void> {
  await openView(page, VIEWS[8], 480, WINDOW_HEIGHT, LARGEST)
  await page.getByRole('tab', { name: 'Terminal' }).click()
  await page.getByTestId('raw-terminal').waitFor()
  if (control) {
    await page.getByRole('button', { name: 'Take control' }).click()
    await expect(page.getByRole('button', { name: 'Look around' })).toBeVisible()
    await expect(page.getByTestId('terminal-keyboard')).toBeAttached()
  }
  await page.mouse.move(0, 0)
  await frames(page)
}

/**
 * Scrolls the page until the top of the box that `selector` names lies `below` px under the top bar's
 * lower edge (above it where `below` is negative), and reads where the box and that edge then are.
 */
async function placeBelowBar(page: Page, selector: string, below: number) {
  await page.evaluate(
    ([target, by]) => {
      const bar = document.querySelector('.topbar')
      const box = document.querySelector(target)?.getBoundingClientRect()
      if (!bar || !box) throw new Error('the page has no top bar or the box to place')
      window.scrollBy({ top: box.top - bar.getBoundingClientRect().bottom - by, behavior: 'instant' })
    },
    [selector, below] as const
  )
  await frames(page)
  return page.evaluate((target) => {
    const bar = document.querySelector('.topbar')
    const box = document.querySelector(target)?.getBoundingClientRect()
    if (!bar || !box) throw new Error('the page has no top bar or the box to place')
    return { line: bar.getBoundingClientRect().bottom, top: box.top, bottom: box.bottom, left: box.left, right: box.right }
  }, selector)
}

/** Puts the focus, with no scroll, on the control that comes just before the one `selector` names in the page's order. */
async function focusBefore(page: Page, selector: string): Promise<void> {
  await page.evaluate((target) => {
    const field = document.querySelector<HTMLElement>(target)
    const reachable = Array.from(
      document.querySelectorAll<HTMLElement>('a[href], button, input, select, textarea, summary, [tabindex]')
    ).filter(
      (each) =>
        each === field ||
        (!each.matches(':disabled') &&
          each.getAttribute('tabindex') !== '-1' &&
          each.closest('[inert], [aria-hidden="true"]') === null &&
          each.checkVisibility({ visibilityProperty: true }))
    )
    const at = field === null ? -1 : reachable.indexOf(field)
    if (at < 1) throw new Error('no control comes before the one to reach')
    reachable[at - 1].focus({ preventScroll: true })
    if (document.activeElement !== reachable[at - 1]) throw new Error('the control before the one to reach took no focus')
  }, selector)
}

/**
 * What is wrong with a control that the keyboard has brought to a pane that scrolls inside the page:
 * its ring starts above the top bar's lower edge or the pane's top edge, or ends below the window's
 * foot or the pane's lower edge. A function of the stop alone, which `settle` asks of every reading.
 */
function paneFindings(stop: Stop, thing: string): string[] {
  const found: string[] = []
  const sizes = `ring box ${stop.top.toFixed(1)} to ${stop.bottom.toFixed(1)}, the bar's lower edge ${stop.lineTop.toFixed(1)}, the pane shows ${stop.clipTop.toFixed(1)} to ${stop.clipBottom.toFixed(1)}, the window ${String(stop.innerHeight)} high`
  const top = Math.max(stop.lineTop, stop.clipTop)
  if (stop.top < top - 0.5) found.push(`the ${thing}'s ring starts ${(top - stop.top).toFixed(1)} px above the top bar or the pane (${sizes})`)
  const bottom = Math.min(stop.innerHeight, stop.clipBottom)
  if (stop.bottom > bottom + 0.5) {
    found.push(`the ${thing}'s ring ends ${(stop.bottom - bottom).toFixed(1)} px below the window's foot or the pane (${sizes})`)
  }
  return found
}

test.describe('keyboard focus below the sticky top bar', () => {
  for (const view of VIEWS) {
    for (const width of WIDTHS) {
      test(`shows a control that takes focus whole below the top bar in the ${view.name} view at the largest text size, ${width} wide`, async ({
        page,
        browserName
      }) => {
        await openView(page, view, width, WINDOW_HEIGHT, LARGEST)
        await expectFocusWhole(page, browserName, true)
      })
    }
  }

  // The page itself takes focus from the skip link, which scrolls to it: its top lies below the bar,
  // so what the page starts with is not under it.
  for (const view of VIEWS) {
    for (const width of WIDTHS) {
      test(`brings the start of the ${view.name} view below the top bar when the skip link is followed at the largest text size, ${width} wide`, async ({
        page
      }) => {
        await openView(page, view, width, WINDOW_HEIGHT, LARGEST)
        await page.evaluate(() => {
          window.scrollTo({ top: 0, behavior: 'instant' })
        })
        await page.locator('.skip-link').focus()
        await page.keyboard.press('Enter')
        const start = await answered(page, {
          site: `the start of the ${view.name} view after the skip link, ${String(width)} wide`,
          read: () =>
            page.evaluate(() => {
              const main = document.getElementById('main')
              const bar = document.querySelector('.topbar')
              if (!main || !bar) throw new Error('the page has no main region or top bar')
              return {
                focused: document.activeElement === main,
                mainTop: main.getBoundingClientRect().top,
                barBottom: bar.getBoundingClientRect().bottom,
                sticky: getComputedStyle(bar).position === 'sticky',
                scrollY: window.scrollY
              }
            }),
          figures: (each) => ({
            label: 'the start of the view',
            at: { scroll: each.scrollY, 'page top': each.mainTop, 'bar bottom': each.barBottom }
          }),
          findingsOf: (each) => {
            const found: string[] = []
            if (!each.sticky) found.push('the top bar does not lie over the page')
            if (!each.focused) found.push('the page did not take focus')
            if (each.mainTop < each.barBottom - 0.5) {
              found.push(`the page's top ${each.mainTop.toFixed(1)} lies above the bar's lower edge ${each.barBottom.toFixed(1)}`)
            }
            return found
          }
        })
        expect(start.found, 'where the start of the view is not below the top bar once the skip link is followed').toEqual([])
      })
    }
  }

  // The room above a control that takes focus, read by its value in every view: the top bar's own
  // height and the ring where that bar lies over the page, measured again when the bar's height
  // changes with the text size; the ring alone where the bar scrolls away with the page and the
  // shell holds no room at all.
  test('keeps the room under the top bar above a control that takes focus in every view, in a narrow window and in no wide one', async ({
    context
  }) => {
    // Eleven views, each on a page of its own and each read at three widths and three text sizes: opening
    // one view takes about as long as a whole case of this spec (two to three seconds), so the default
    // time of a case does not reach the end of the walk.
    test.setTimeout(180_000)
    const found: string[] = []
    // Each view is opened on a page of its own: the kept drafts' fixture is set before a page loads.
    let page = await context.newPage()
    const read = (): Promise<{ page: number; control: number; bar: number; sticky: boolean; held: string }> =>
      page.evaluate(() => {
        const main = document.getElementById('main')
        const topBar = document.querySelector('.topbar')
        const workspace = document.querySelector('.workspace')
        const control = main?.querySelector('a[href], button, input, select, textarea, summary, [tabindex]')
        if (!main || !topBar || !(workspace instanceof HTMLElement) || !control) throw new Error('the view is not on the page')
        return {
          page: parseFloat(getComputedStyle(main).scrollMarginTop),
          control: parseFloat(getComputedStyle(control).scrollMarginTop),
          bar: topBar.getBoundingClientRect().height,
          sticky: getComputedStyle(topBar).position === 'sticky',
          held: workspace.style.getPropertyValue('--workspace-bar-room')
        }
      })
    for (const view of VIEWS) {
      await page.close()
      page = await context.newPage()
      await openView(page, view, WIDTHS[0], WINDOW_HEIGHT, 1)
      for (const width of WIDTHS) {
        await page.setViewportSize({ width, height: WINDOW_HEIGHT })
        for (const ratio of [1, LARGEST, 1]) {
          await page.evaluate((value) => {
            document.documentElement.style.setProperty('--text-scale', String(value))
          }, ratio)
          await settled(page)
          await frames(page)
          const now = await read()
          const form = `${view.name}, ${String(width)} wide, text at ${ratio.toFixed(2)} times (the bar ${now.bar.toFixed(1)} px, the ring ${String(FOCUS_RING_ROOM)} px)`
          if (!now.sticky) found.push(`${form}: the top bar does not lie over the page`)
          if (Math.abs(now.control - (now.bar + FOCUS_RING_ROOM)) > 0.1) {
            found.push(`${form}: the room above a control that takes focus is ${now.control.toFixed(1)} px`)
          }
          if (Math.abs(now.page - (now.bar + FOCUS_RING_ROOM)) > 0.1) {
            found.push(`${form}: the room above the page itself is ${now.page.toFixed(1)} px`)
          }
        }
      }
      // The sidebar stands beside the page from 721 points: the bar scrolls away with the page and
      // keeps nothing of it, so the shell holds no room and a control keeps its ring alone.
      await page.setViewportSize({ width: SHELL_NARROW + 1, height: WINDOW_HEIGHT })
      await frames(page)
      const wide = await read()
      if (wide.sticky) found.push(`${view.name}, 721 wide: the top bar lies over the page`)
      if (wide.held !== '') found.push(`${view.name}, 721 wide: the shell holds a room of ${wide.held}`)
      if (Math.abs(wide.control - FOCUS_RING_ROOM) > 0.1) {
        found.push(`${view.name}, 721 wide: the room above a control that takes focus is ${wide.control.toFixed(1)} px`)
      }
      if (Math.abs(wide.page - FOCUS_RING_ROOM) > 0.1) {
        found.push(`${view.name}, 721 wide: the room above the page itself is ${wide.page.toFixed(1)} px`)
      }
    }
    expect(found, 'where the room above a control that takes focus is not the top bar and the ring').toEqual([])
    await page.close()
  })

  // A search field shows its focus on the frame round the input (a border, padding and a ring), so
  // the room the input keeps reaches to the frame's ring: the bar and that reach above, that reach
  // below. The frame is as tall as the platform's target, 36 or 44 px, whatever the text size, so
  // the reach is read at both, and at the default and the largest text.
  for (const view of [VIEWS[1], VIEWS[5]]) {
    test(`keeps the frame and the ring of the search field in the ${view.name} view inside the room above and below the field`, async ({
      page
    }) => {
      await openView(page, view, 480, WINDOW_HEIGHT, 1)
      const found: string[] = []
      for (const target of ['36px', '44px']) {
        for (const ratio of [1, LARGEST]) {
          await page.evaluate(
            ([size, scale]) => {
              document.documentElement.style.setProperty('--target', size)
              document.documentElement.style.setProperty('--text-scale', String(scale))
            },
            [target, String(ratio)] as const
          )
          await settled(page)
          await frames(page)
          const read = await page.evaluate(() => {
            const field = document.querySelector<HTMLInputElement>('.search-field input')
            const frame = field?.closest('.search-field')
            const bar = document.querySelector('.topbar')
            if (!field || !frame || !bar) throw new Error('the view has no search field or top bar')
            field.focus({ preventScroll: true })
            const input = field.getBoundingClientRect()
            const box = frame.getBoundingClientRect()
            const frameStyle = getComputedStyle(frame)
            const reach = parseFloat(frameStyle.outlineOffset) + parseFloat(frameStyle.outlineWidth)
            const margin = getComputedStyle(field)
            return {
              ring: frameStyle.outlineStyle,
              above: input.top - (box.top - reach),
              below: box.bottom + reach - input.bottom,
              top: parseFloat(margin.scrollMarginTop),
              bottom: parseFloat(margin.scrollMarginBottom),
              bar: bar.getBoundingClientRect().height
            }
          })
          const form = `target ${target}, text at ${ratio.toFixed(2)} times`
          if (read.ring === 'none') found.push(`${form}: the frame shows no ring while the field has the focus`)
          if (read.top < read.bar + read.above - 0.1) {
            found.push(`${form}: the room above the field is ${read.top.toFixed(1)} px, the bar ${read.bar.toFixed(1)} px and the frame's ring ${read.above.toFixed(1)} px above the field need ${(read.bar + read.above).toFixed(1)}`)
          }
          if (read.bottom < read.below - 0.1) {
            found.push(`${form}: the room below the field is ${read.bottom.toFixed(1)} px, the frame's ring ${read.below.toFixed(1)} px below the field needs it`)
          }
        }
      }
      expect(found, 'where the room round the search field does not reach its frame and ring').toEqual([])
    })
  }

  // Where a host's answer removes the control the person is on, focus goes to the first control the
  // descriptions card still has. That control can be a screen above where the person is, and it is
  // brought into view: below the top bar where that bar lies over the page, above the setup bar, and
  // inside the window in the wide form.
  for (const [width, height] of [
    [480, WINDOW_HEIGHT],
    [1280, 500]
  ] as const) {
    test(`keeps the control that takes focus in view when a host's answer removes the one the person is on, ${width} wide`, async ({
      page
    }) => {
      await page.setViewportSize({ width: 1280, height: 720 })
      await page.goto(HARNESS)
      await page.waitForSelector('.app-shell')
      await page.getByRole('button', { name: 'Set up this Mac' }).click()
      await page.getByTestId('setup').waitFor()
      await page.getByTestId('setup-step-host').click()
      await page.getByTestId('setup-panel-host').waitFor()
      await page.mouse.move(0, 0)
      await sizeTo(page, width, height, LARGEST)
      await settled(page)
      const card = page.getByTestId('setup-model')
      const enable = card.getByRole('switch', { name: 'Describe my sessions' })
      const band = (): Promise<{
        top: number
        bottom: number
        lineTop: number
        barTop: number
        innerHeight: number
        scrollY: number
      }> =>
        page.evaluate(() => {
          const control = Array.from(document.querySelectorAll('[data-testid="setup-model"] [role="switch"]')).find(
            (each) => each.getAttribute('aria-label') === 'Describe my sessions' || /Describe my sessions/.test(each.textContent ?? '')
          )
          const bar = document.querySelector('.setup-controls')
          const topBar = document.querySelector('.topbar')
          if (!control || !bar || !topBar) throw new Error('the card is not on the page')
          const box = control.getBoundingClientRect()
          const style = getComputedStyle(control)
          const ring = style.outlineStyle === 'none' ? 0 : parseFloat(style.outlineOffset) + parseFloat(style.outlineWidth)
          return {
            top: box.top - ring,
            bottom: box.bottom + ring,
            lineTop: getComputedStyle(topBar).position === 'sticky' ? topBar.getBoundingClientRect().bottom : 0,
            barTop: bar.getBoundingClientRect().top,
            innerHeight: window.innerHeight,
            scrollY: window.scrollY
          }
        })
      // The person is on the button that stops a fetch, which is further down the card than its first control.
      // WebKit can finish scrolling to a distant focus target after Enter changes the same button to Cancel.
      const download = card.getByTestId('setup-model-download')
      await download.evaluate((button) => button.scrollIntoView({ block: 'center', behavior: 'instant' }))
      await download.focus()
      const ready = await answered(page, {
        site: 'the download button before Enter',
        read: () => focusedStop(page),
        figures: stopFigures,
        findingsOf: () => []
      })
      expect(ready.found, 'the download button must be at rest before Enter').toEqual([])
      await expect(download).toBeFocused()
      await page.keyboard.press('Enter')
      const cancel = card.getByRole('button', { name: 'Cancel the download' })
      await expect(cancel).toBeFocused()
      // The key moved focus to the button that stops the fetch: where the page leaves it is read once it
      // has stood still for three readings, a frame apart. A move after the third reading is not seen,
      // and this case asks nothing else of the button's place (its findings are always empty).
      const cancelled = await answered(page, {
        site: 'the button that stops the download, after Enter',
        read: () => focusedStop(page),
        figures: stopFigures,
        findingsOf: () => []
      })
      expect(cancelled.found, 'the page was still moving when the read of the button that stops the fetch ended').toEqual([])
      // The view is scrolled until the card's first control lies wholly above the top line, with the
      // button that the person is on still in the window: the person has read on down the card.
      const first = await band()
      const need = first.bottom - first.lineTop + 24
      if (need > 0) await page.evaluate((by) => { window.scrollBy({ top: by, behavior: 'instant' }) }, need)
      await frames(page)
      const before = await band()
      expect(before.bottom, "the card's first control lies above the top bar or the window's top before the answer").toBeLessThan(
        before.lineTop
      )
      const person = await cancel.boundingBox()
      expect(person?.y ?? -1, 'the button that the person is on is in the window').toBeGreaterThanOrEqual(before.lineTop)
      expect((person?.y ?? Infinity) + (person?.height ?? 0), 'the button that the person is on is in the window').toBeLessThanOrEqual(
        before.barTop
      )
      await page.evaluate(() => {
        window.krTestHost?.changeDescriptionSetup({
          download: 'verified',
          can_cancel: false,
          fetched_bytes: '1561318368'
        })
      })
      await expect(cancel).toHaveCount(0)
      await expect(enable).toBeFocused()
      const after = await answered(page, {
        site: "the descriptions card's first control, after the download button went",
        read: band,
        figures: (each) => ({
          label: "the descriptions card's first control",
          at: {
            scroll: each.scrollY,
            top: each.top,
            bottom: each.bottom,
            'room top': each.lineTop,
            'bar top': each.barTop,
            'window height': each.innerHeight
          }
        }),
        findingsOf: (each) => {
          const found: string[] = []
          const where = `ring box ${each.top.toFixed(1)} to ${each.bottom.toFixed(1)}, the top line at ${each.lineTop.toFixed(1)}, the setup bar at ${each.barTop.toFixed(1)}, the window ${String(each.innerHeight)} high`
          if (each.top < each.lineTop - 0.5) {
            found.push(`the first control's ring starts ${(each.lineTop - each.top).toFixed(1)} px above the top line (${where})`)
          }
          if (each.bottom > each.barTop + 0.5) {
            found.push(`the first control's ring ends ${(each.bottom - each.barTop).toFixed(1)} px below the top of the setup bar (${where})`)
          }
          if (each.bottom > each.innerHeight + 0.5) {
            found.push(`the first control ends ${(each.bottom - each.innerHeight).toFixed(1)} px below the window (${where})`)
          }
          return found
        }
      })
      expect(after.found, "where the first control's ring is not below the top line and above the setup bar, inside the window").toEqual([])
    })
  }

  // WebKit brings a text field it focuses into view by its caret, so the shell moves the field a
  // frame later. Only a field that the keyboard reached is moved: a pointer that presses a field
  // chose where it is, and the page stays where the person left it.
  test('leaves the page where it is when a pointer presses a text field that lies partly under the top bar', async ({
    page
  }) => {
    await openView(page, VIEWS[1], 480, WINDOW_HEIGHT, LARGEST)
    const at = await placeBelowBar(page, 'input[type="search"]', -20)
    expect(at.bottom - at.line, 'the part of the field that lies below the top bar').toBeGreaterThan(20)
    const before = await page.evaluate(() => window.scrollY)
    await page.mouse.click(at.left + 20, (at.line + at.bottom) / 2)
    await expect(page.getByRole('searchbox', { name: 'Search sessions' })).toBeFocused()
    expect(await restingScroll(page), 'the page after a pointer pressed the field').toBe(before)
  })

  // The terminal's program keyboard takes the focus from a click with an explicit request not to
  // scroll: the terminal is clipped by its own edge, and a scroll to the cursor's cell would take the
  // view away from where the person clicked.
  test('leaves the page where it is when a click puts the focus in the terminal while its cursor lies under the top bar', async ({
    page
  }) => {
    await openTerminal(page, true)
    const at = await placeBelowBar(page, '[data-testid="terminal-surface"]', -150)
    const cursor = await page.getByTestId('terminal-keyboard').boundingBox()
    expect(cursor?.y ?? Infinity, "the cursor's cell lies under the top bar").toBeLessThan(at.line)
    expect(at.bottom - at.line, 'the part of the terminal that lies below the top bar').toBeGreaterThan(150)
    const before = await page.evaluate(() => window.scrollY)
    await page.mouse.click((at.left + at.right) / 2, at.line + 120)
    await expect(page.getByTestId('terminal-keyboard')).toBeFocused()
    expect(await restingScroll(page), 'the page after the click gave the terminal the focus').toBe(before)
  })

  // A window that gets its focus back sends the field that had it a focus event, and a person who
  // had scrolled on to read must find the page where they left it.
  test('leaves the page where it is when the window gets its focus back with a text field out of view', async ({
    page
  }) => {
    await openView(page, VIEWS[1], 480, WINDOW_HEIGHT, LARGEST)
    // The keyboard was the last input, as it is for a person who changed windows with it.
    await page.keyboard.press('Shift')
    await page.evaluate(() => {
      window.scrollTo({ top: document.documentElement.scrollHeight, behavior: 'instant' })
    })
    await frames(page)
    const before = await page.evaluate(() => window.scrollY)
    await page.evaluate(() => {
      const field = document.querySelector<HTMLInputElement>('input[type="search"]')
      if (!field) throw new Error('the view has no search field')
      window.dispatchEvent(new Event('focus'))
      field.focus({ preventScroll: true })
    })
    await expect(page.getByRole('searchbox', { name: 'Search sessions' })).toBeFocused()
    expect(await restingScroll(page), 'the page after the window got its focus back').toBe(before)
  })

  // The keyboard reaches the terminal's program keyboard after the mode button, at the cursor's
  // cell, and the cell is where the person looks: below the top bar and above the foot, whether it
  // lay under the bar or past the foot when the key was pressed.
  for (const [where, below] of [
    ['under the top bar', -150],
    ['past the window', 640]
  ] as const) {
    test(`brings the terminal's cursor into view when the keyboard reaches it from ${where}`, async ({ page }) => {
      await openTerminal(page, true)
      await page.getByRole('button', { name: 'Look around' }).focus()
      const at = await placeBelowBar(page, '[data-testid="terminal-surface"]', below)
      const cursor = await page.getByTestId('terminal-keyboard').boundingBox()
      const window_ = page.viewportSize()?.height ?? 0
      expect(
        (cursor?.y ?? 0) < at.line || (cursor?.y ?? 0) + (cursor?.height ?? 0) > window_,
        `the cursor's cell lies out of view before the key (${where})`
      ).toBe(true)
      await page.keyboard.press('Tab')
      await expect(page.getByTestId('terminal-keyboard')).toBeFocused()
      const cell = await answered(page, {
        site: `the terminal's cursor cell, reached from ${where}`,
        read: () =>
          page.evaluate(() => {
            const bar = document.querySelector('.topbar')
            const box = document.querySelector('[data-testid="terminal-keyboard"]')?.getBoundingClientRect()
            if (!bar || !box) throw new Error('the page has no top bar or program keyboard')
            return {
              line: bar.getBoundingClientRect().bottom,
              top: box.top,
              bottom: box.bottom,
              height: window.innerHeight,
              scrollY: window.scrollY
            }
          }),
        figures: (each) => ({
          label: "the cursor's cell",
          at: { scroll: each.scrollY, top: each.top, bottom: each.bottom, 'room top': each.line, 'window height': each.height }
        }),
        findingsOf: (each) => {
          const found: string[] = []
          if (each.top < each.line - 0.5) {
            found.push(`the cursor's cell starts ${(each.line - each.top).toFixed(1)} px above the top bar's lower edge`)
          }
          if (each.bottom > each.height + 0.5) {
            found.push(`the cursor's cell ends ${(each.bottom - each.height).toFixed(1)} px below the window's foot`)
          }
          return found
        }
      })
      expect(cell.found, "where the cursor's cell is not below the top bar and above the window's foot").toEqual([])
    })
  }

  // A pane that scrolls inside the page takes the same margin on what is in it, and the margin
  // applies in the pane as well as in the page. With the pane's top under the bar and a control
  // scrolled under the bar inside the pane, focus from the keyboard brings the control below the bar
  // and inside what the pane shows of itself, which the window alone does not say.
  test('shows a control in the conversation pane whole when the pane and the control lie under the top bar, 480 wide', async ({
    page,
    browserName
  }) => {
    await openView(page, VIEWS[8], 480, WINDOW_HEIGHT, LARGEST)
    const controlSelector = '[data-testid="conversation-scroll"] button'
    const before = await page.evaluate((selector) => {
      const control = document.querySelector<HTMLElement>(selector)
      const reachable = Array.from(
        document.getElementById('main')?.querySelectorAll<HTMLElement>('a[href], button, input, select, textarea, summary, [tabindex]') ?? []
      ).filter((each) => !each.matches(':disabled') && each.getAttribute('tabindex') !== '-1')
      const at = control === null ? -1 : reachable.indexOf(control)
      if (control === null || at < 1) throw new Error('the conversation holds no control that a control comes before')
      // The control that comes before it takes focus without a scroll, so the key is what moves it.
      reachable[at - 1].focus({ preventScroll: true })
      return reachable[at - 1].tagName
    }, controlSelector)
    expect(before, 'the control before the one under test').not.toBe('')
    // The pane's top lies 100 px above the bar's lower edge, and the pane is scrolled until the control
    // lies 40 px above it: the control is under the bar and inside the pane.
    await placeBelowBar(page, '[data-testid="conversation-scroll"]', -100)
    await page.evaluate((selector) => {
      const pane = document.querySelector<HTMLElement>('[data-testid="conversation-scroll"]')
      const control = document.querySelector<HTMLElement>(selector)
      const bar = document.querySelector('.topbar')
      if (!pane || !control || !bar) throw new Error('the page has no conversation pane, control or top bar')
      pane.scrollTop += control.getBoundingClientRect().top - (bar.getBoundingClientRect().bottom - 40)
    }, controlSelector)
    await frames(page)
    const under = await page.evaluate((selector) => {
      const control = document.querySelector(selector)?.getBoundingClientRect()
      const bar = document.querySelector('.topbar')?.getBoundingClientRect()
      return { control: control?.top ?? 0, line: bar?.bottom ?? 0 }
    }, controlSelector)
    expect(under.control, 'the control lies under the top bar before the key').toBeLessThan(under.line)
    // WebKit on a Mac reaches a button with Option held, as in the walks.
    await page.keyboard.press(`${browserName === 'webkit' && platform() === 'darwin' ? 'Alt+' : ''}Tab`)
    const stop = await answered(page, {
      site: "the conversation pane's control, after Tab",
      read: () => focusedStop(page),
      figures: stopFigures,
      findingsOf: (each) => paneFindings(each, 'control')
    })
    expect(stop.reading.label, 'the control that the key reached').toBe('the reconnect notes')
    expect(stop.found, "where the control's ring is not below the top bar, above the window's foot and inside the pane").toEqual([])
  })

  // The conversation of the harness holds no text field of its own (its form nodes come from a
  // plugin), so the case puts one at the pane's top. The pane lies clear of the bar and is scrolled,
  // and the field is in view 20 px below the pane's top edge, inside the band that the margin keeps
  // above a control. What the shell does a frame after the keyboard reaches a field does not move
  // it: the field is clear of the bar, and WebKit has revealed its caret. Chromium applies the
  // margin itself, so there the pane may move by the band, and the field must end whole.
  test('leaves a text field that is in view in the conversation pane where it is when the keyboard reaches it, 480 wide', async ({
    page,
    browserName
  }) => {
    await openView(page, VIEWS[8], 480, WINDOW_HEIGHT, LARGEST)
    await page.evaluate(() => {
      const pane = document.querySelector<HTMLElement>('[data-testid="conversation-scroll"]')
      if (!pane) throw new Error('the page has no conversation pane')
      const field = document.createElement('input')
      field.type = 'text'
      field.setAttribute('data-testid', 'pane-field')
      field.setAttribute('aria-label', 'a field in the pane')
      pane.prepend(field)
      const reachable = Array.from(
        document.getElementById('main')?.querySelectorAll<HTMLElement>('a[href], button, input, select, textarea, summary, [tabindex]') ?? []
      ).filter((each) => !each.matches(':disabled') && each.getAttribute('tabindex') !== '-1')
      const at = reachable.indexOf(field)
      if (at < 1) throw new Error('nothing comes before the field')
      reachable[at - 1].focus({ preventScroll: true })
    })
    // The pane's top lies 60 px under the bar's lower edge and the pane is scrolled on, with the
    // field 20 px below the pane's top edge: it is in view and clear of the bar, in the band.
    const at = await placeBelowBar(page, '[data-testid="conversation-scroll"]', 60)
    await page.evaluate(() => {
      const pane = document.querySelector<HTMLElement>('[data-testid="conversation-scroll"]')
      const field = document.querySelector<HTMLElement>('[data-testid="pane-field"]')
      if (!pane || !field) throw new Error('the page has no conversation pane or field')
      field.style.marginTop = '300px'
      pane.scrollTop += field.getBoundingClientRect().top - (pane.getBoundingClientRect().top + 20)
    })
    await frames(page)
    const placed = await page.evaluate(() => {
      const pane = document.querySelector<HTMLElement>('[data-testid="conversation-scroll"]')?.getBoundingClientRect()
      const field = document.querySelector('[data-testid="pane-field"]')?.getBoundingClientRect()
      return { paneTop: pane?.top ?? 0, field: field?.top ?? 0 }
    })
    expect(placed.field - placed.paneTop, 'the field lies below the pane top edge before the key').toBeCloseTo(20, 0)
    expect(placed.paneTop, 'the pane lies clear of the top bar before the key').toBeGreaterThan(at.line)
    const scrolled = await page.evaluate(() => ({
      pane: document.querySelector('[data-testid="conversation-scroll"]')?.scrollTop ?? -1,
      page: window.scrollY
    }))
    await page.keyboard.press(`${browserName === 'webkit' && platform() === 'darwin' ? 'Alt+' : ''}Tab`)
    await expect(page.getByTestId('pane-field')).toBeFocused()
    const field = await answered(page, {
      site: 'the field in the conversation pane, after Tab',
      read: async () => {
        const stop = await focusedStop(page)
        if (stop === null) return null
        const pane = await page.evaluate(() => document.querySelector('[data-testid="conversation-scroll"]')?.scrollTop ?? -1)
        return { stop, pane }
      },
      figures: (each) => {
        const figures = stopFigures(each.stop)
        return { ...figures, at: { ...figures.at, 'pane scroll': each.pane } }
      },
      findingsOf: (each) => {
        const found = paneFindings(each.stop, 'field')
        // WebKit has revealed the caret of a field that was in view, and the shell moves nothing a frame later.
        if (browserName === 'webkit' && (each.pane !== scrolled.pane || each.stop.scrollY !== scrolled.page)) {
          found.push(
            `the pane (scrolled ${String(scrolled.pane)} to ${String(each.pane)}) or the page (${String(scrolled.page)} to ${String(each.stop.scrollY)}) moved when the key reached a field that was in view`
          )
        }
        return found
      }
    })
    expect(field.found, 'where the field is not below the top bar, above the foot and inside the pane, or the page moved').toEqual([])
    // What the shell does a frame after the field takes focus has run by now: the field is still where
    // the key left it. The watch is a few frames and a beat, and in WebKit only: a move later than that
    // is not seen, and in Chromium the field is held only to ending whole at the settle above.
    const resting = await restingScroll(page)
    const restingPane = await page.evaluate(() => document.querySelector('[data-testid="conversation-scroll"]')?.scrollTop ?? -1)
    if (browserName === 'webkit') {
      expect({ pane: restingPane, page: resting }, 'where the pane and the page stand once the shell has done what it does a frame later').toEqual(
        scrolled
      )
    }
  })

  // The same pane with the text field across its lower edge: the edge cuts the field's lower padding
  // and its ring but not its caret line, and WebKit, which brings a text field into view by its
  // caret, leaves it cut. The pane lies clear of the foot, so the pane's edge alone is in question.
  test('brings a text field that the conversation pane cuts at its lower edge whole into the pane when the keyboard reaches it, 480 wide', async ({
    page,
    browserName
  }) => {
    await openView(page, VIEWS[8], 480, WINDOW_HEIGHT, LARGEST)
    await page.evaluate(() => {
      const pane = document.querySelector<HTMLElement>('[data-testid="conversation-scroll"]')
      if (!pane) throw new Error('the page has no conversation pane')
      const field = document.createElement('input')
      field.type = 'text'
      field.setAttribute('data-testid', 'pane-field')
      field.setAttribute('aria-label', 'a field in the pane')
      pane.prepend(field)
      // The field's box ends 3 px below what the pane shows of itself, at the pane's start.
      pane.scrollTop = 0
      const shown = pane.getBoundingClientRect().top + pane.clientTop + pane.clientHeight
      field.style.marginTop = `${String(shown + 3 - field.getBoundingClientRect().bottom)}px`
      pane.scrollTop = 0
    })
    await placeBelowBar(page, '[data-testid="conversation-scroll"]', 40)
    await focusBefore(page, '[data-testid="pane-field"]')
    const cut = await page.evaluate(() => {
      const pane = document.querySelector<HTMLElement>('[data-testid="conversation-scroll"]')
      const field = document.querySelector('[data-testid="pane-field"]')?.getBoundingClientRect()
      if (!pane || !field) throw new Error('the page has no conversation pane or field')
      const shown = pane.getBoundingClientRect().top + pane.clientTop + pane.clientHeight
      return { below: field.bottom - shown, foot: window.innerHeight - shown, height: field.height }
    })
    expect(cut.below, "the pane's edge cuts the field's lower edge before the key").toBeGreaterThan(1)
    expect(cut.below, "the pane's edge leaves the field's caret line before the key").toBeLessThan(cut.height / 3)
    expect(cut.foot, 'the pane lies clear of the window foot before the key').toBeGreaterThan(40)
    await page.keyboard.press(`${browserName === 'webkit' && platform() === 'darwin' ? 'Alt+' : ''}Tab`)
    await expect(page.getByTestId('pane-field')).toBeFocused()
    const stop = await answered(page, {
      site: "the field at the conversation pane's lower edge, after Tab",
      read: () => focusedStop(page),
      figures: stopFigures,
      findingsOf: (each) => paneFindings(each, 'field')
    })
    expect(stop.found, "where the field's ring is not below the top bar, above the window's foot and inside the pane").toEqual([])
  })

  // The margins apply in the wide form too, and so does WebKit's way of placing a text field by its
  // caret. The bar scrolls away with the page there and lies over nothing, so the foot is what is in
  // question: a field half past it, reached by the keyboard, is brought in whole with its ring.
  test('brings the pairing code field that lies half past the foot whole into the window when the keyboard reaches it, in the wide form', async ({
    page,
    browserName
  }) => {
    await openView(page, VIEWS[6], 1280, 600, 1)
    await page.evaluate(() => {
      const field = document.getElementById('pairing-code')
      const form = field?.closest('form')
      if (!field || !form) throw new Error('the pairing view has no code field')
      form.style.marginTop = `${String(window.innerHeight - field.getBoundingClientRect().height / 2 - field.getBoundingClientRect().top)}px`
      window.scrollTo({ top: 0, behavior: 'instant' })
    })
    await frames(page)
    await focusBefore(page, '#pairing-code')
    const before = await page.evaluate(() => {
      const field = document.getElementById('pairing-code')?.getBoundingClientRect()
      const bar = document.querySelector('.topbar')
      if (!field || !bar) throw new Error('the page has no code field or top bar')
      return { top: field.top, bottom: field.bottom, height: window.innerHeight, sticky: getComputedStyle(bar).position === 'sticky' }
    })
    expect(before.sticky, 'the top bar scrolls away with the page in the wide form').toBe(false)
    expect(before.top, 'the field starts in the window before the key').toBeLessThan(before.height)
    expect(before.bottom, 'the field ends past the window before the key').toBeGreaterThan(before.height + 10)
    await page.keyboard.press(`${browserName === 'webkit' && platform() === 'darwin' ? 'Alt+' : ''}Tab`)
    await expect(page.locator('#pairing-code')).toBeFocused()
    const stop = await answered(page, {
      site: 'the pairing code field, after Tab',
      read: () => focusedStop(page),
      figures: stopFigures,
      findingsOf: (each) => {
        const found: string[] = []
        const sizes = `ring box ${each.top.toFixed(1)} to ${each.bottom.toFixed(1)}, the window ${String(each.innerHeight)} high`
        if (each.top < -0.5) found.push(`the field's ring starts ${(-each.top).toFixed(1)} px above the window (${sizes})`)
        if (each.bottom > each.innerHeight + 0.5) {
          found.push(`the field's ring ends ${(each.bottom - each.innerHeight).toFixed(1)} px below the window's foot (${sizes})`)
        }
        return found
      }
    })
    expect(stop.found, "where the field's ring is not inside the window").toEqual([])
  })

  // A sheet lies over the page and the top bar and scrolls inside itself: what is in one keeps no room
  // for the bar, which a scroll inside the sheet would otherwise hold above it.
  test('keeps no room for a control inside a sheet, which lies over the top bar', async ({ page }) => {
    await openView(page, VIEWS[1], 480, WINDOW_HEIGHT, LARGEST)
    const scrollBefore = await page.evaluate(() => window.scrollY)
    await page.getByRole('button', { name: 'New session' }).first().click()
    const sheet = page.locator('main .sheet')
    await sheet.first().waitFor({ state: 'visible' })
    // A field of the sheet takes focus and the page behind it stays where it was.
    await sheet.locator('input').first().focus()
    await frames(page)
    expect(await page.evaluate(() => window.scrollY), 'the page behind the sheet stays where it was').toBe(scrollBefore)
    const read = await page.evaluate(() => {
      const inSheet = document.querySelector('main .sheet')
      const control = inSheet?.querySelector('button, input, textarea, select, [tabindex]')
      if (!inSheet || !control) throw new Error('the sheet is not on the page')
      return {
        sheet: parseFloat(getComputedStyle(inSheet).scrollMarginTop),
        control: parseFloat(getComputedStyle(control).scrollMarginTop)
      }
    })
    expect(read.sheet, 'the room above the sheet').toBe(0)
    expect(read.control, 'the room above a control in the sheet').toBe(0)
  })

  // The room is a margin and moves nothing itself: the page asks for no smooth scroll to a control
  // that takes focus, and with reduced motion asked for the walk through a view is the same.
  test('adds no smooth scroll to a control that takes focus, whether or not reduced motion is asked for', async ({
    page,
    browserName
  }) => {
    for (const reducedMotion of ['no-preference', 'reduce'] as const) {
      await page.emulateMedia({ reducedMotion })
      await openView(page, VIEWS[1], 480, WINDOW_HEIGHT, LARGEST)
      expect(await page.evaluate(() => window.matchMedia('(prefers-reduced-motion: reduce)').matches)).toBe(
        reducedMotion === 'reduce'
      )
      const behaviours = await page.evaluate(() => {
        const control = document.getElementById('main')?.querySelector('button')
        return [document.documentElement, document.getElementById('main'), control].map((each) =>
          each === null || each === undefined ? 'missing' : getComputedStyle(each).scrollBehavior
        )
      })
      expect(behaviours, `the scroll behaviour of the document, the page and a control (${reducedMotion})`).toEqual([
        'auto',
        'auto',
        'auto'
      ])
    }
    await expectFocusWhole(page, browserName, true)
  })
})
