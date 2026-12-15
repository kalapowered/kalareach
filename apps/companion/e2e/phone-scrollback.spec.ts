/**
 * The phone's terminal when its window can go above the live screen, at the two phone sizes at the default
 * and the largest text: a one-finger drag moves the window in control mode too, while the program reports no
 * mouse, and the window's place is never who holds the input; Live brings the window back with nothing else;
 * a key sent from the history goes to the program from the live screen; a program that reads the mouse still
 * gets the drag; a device that is not given the rows above is offered no room up. The pictures are for a
 * person's eye (the window above, the window above with its place words and Live, after Live, and no room
 * up); each case asserts the fact its picture claims before it takes it, and each picture is taken when no
 * animation runs. The cases count returns and inputs; the order in which they reach the program is read by
 * the unit cases.
 */

import { expect, test, type Page } from './page-errors'

import { screenshotPath } from './evidence'
import { keyboard } from './keyboard'
import { SCREENS, TARGET, TEXTS, withSystemTextScale } from './phone-sizes'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/**
 * Opens the session on its terminal at a size and a text scale, after `arrange` told the stand-in host how the
 * view that opens is to be: the program's wheel and whether the rows above are given.
 */
async function open(
  page: Page,
  width: number,
  height: number,
  ratio: number,
  arrange: (page: Page) => Promise<void> = () => Promise.resolve()
): Promise<void> {
  await withSystemTextScale(page, ratio)
  await page.setViewportSize({ width, height })
  await page.goto(`/harness.html?surface=ios&session=${SESSION}`)
  await page.waitForFunction(() => window.krTestHost !== undefined)
  await arrange(page)
  // The host serves the session's conversation, so the session opens on Chat: the terminal is one tap away.
  await page.getByRole('tab', { name: 'Terminal' }).click()
  await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
  await expect(page.getByTestId('mobile-terminal-line').first()).toBeVisible()
}

/** The program reports no mouse: it has no wheel for a turn to be taken from. */
async function reportsNoMouse(page: Page): Promise<void> {
  await page.evaluate(() => {
    window.krTestHost?.terminalWheel('unreported')
  })
}

async function takeControl(page: Page): Promise<void> {
  await page.getByRole('switch', { name: 'Take control' }).click()
  await expect(page.getByRole('switch', { name: 'Take control', checked: true })).toBeVisible()
}

/**
 * The terminal can show a single row, so measure the pitch from the grid's line height.
 * Return a point where the finger reaches the terminal, or null if none is visible.
 */
function terminalPress(page: Page): Promise<{ readonly x: number; readonly y: number; readonly pitch: number } | null> {
  return page.evaluate(() => {
    const surface = document.querySelector('[data-testid="mobile-terminal"]')
    const grid = document.querySelector('.m-terminal-grid')
    if (surface === null || grid === null) return null
    const box = surface.getBoundingClientRect()
    const pitch = parseFloat(getComputedStyle(grid).lineHeight)
    const x = (Math.max(box.left, 0) + Math.min(box.right, window.innerWidth)) / 2
    for (let y = Math.max(box.top, 0) + 2; y < Math.min(box.bottom, window.innerHeight) - 2; y += 2) {
      const meets = document.elementFromPoint(x, y)
      if (meets !== null && surface.contains(meets)) return { x, y, pitch }
    }
    return null
  })
}

/** One finger's drag (a mouse's, the same pointer events) down the terminal by `rows` rows of its grid and half a row over. */
async function dragDown(page: Page, rows: number): Promise<void> {
  const press = await terminalPress(page)
  if (press === null) throw new Error('no finger reaches the terminal at this size')
  const viewport = page.viewportSize()
  const end = Math.min(press.y + (rows + 0.5) * press.pitch, (viewport?.height ?? 1e6) - 1)
  await page.mouse.move(press.x, press.y)
  await page.mouse.down()
  await page.mouse.move(press.x, end, { steps: 6 })
  await page.mouse.up()
}

/** What the newest view took from the page, by kind, in the order it took it. */
function inputKinds(page: Page): Promise<string[]> {
  return page.evaluate(() => (window.krTestHost?.terminalViews.at(-1)?.inputs ?? []).map((input) => input.kind))
}

/** How many returns to the live screen the view took, and how many moves in all. */
function movesTaken(page: Page): Promise<{ readonly live: number; readonly all: number }> {
  return page.evaluate(() => {
    const moves = window.krTestHost?.terminalViews.at(-1)?.moves ?? []
    return { live: moves.filter((move) => 'live' in move).length, all: moves.length }
  })
}

/**
 * Asserts the fact the picture claims, waits until no animation runs and two frames have passed (for at most five
 * seconds), and takes it.
 */
async function take(page: Page, name: string, fact: () => Promise<void>): Promise<void> {
  await fact()
  await expect.poll(() => page.evaluate(() => document.getAnimations().length)).toBe(0)
  await page.evaluate(
    () =>
      new Promise<void>((done, fail) => {
        const limit = setTimeout(() => {
          fail(new Error('two frames did not pass within five seconds'))
        }, 5000)
        requestAnimationFrame(() => {
          requestAnimationFrame(() => {
            clearTimeout(limit)
            done()
          })
        })
      })
  )
  await page.screenshot({ path: screenshotPath(`kr-phone-scrollback-${name}-${test.info().project.name}`) })
}

const live = (page: Page) => page.getByRole('button', { name: 'Back to the live screen' })
const place = (page: Page) => page.getByTestId('terminal-position')
/**
 * The place words of a window in the history: how many rows above the live screen it is. A phone's window is
 * narrower than the session, so a window at the live screen has place words too: which columns and lines of the
 * session it shows, and these never say the history.
 */
const historyWords = /^Showing the history, \d+ rows? above the live screen(, the oldest the session keeps)?\.$/
const liveWords = /^Showing columns \d+–\d+ and lines \d+–\d+ of the session's \d+×\d+\.$/
/** The first row of the live screen, and of a window in the history: cut to the columns the window holds, they start the same way. */
const LIVE_ROW = '$ cargo test'
const HISTORY_ROW = '$ echo earlier'

for (const screen of SCREENS) {
  for (const text of TEXTS) {
    const size = `${String(screen.width)}x${String(screen.height)}-${text.scale === 1 ? 'default' : 'largest'}`

    test(`a drag moves the window in control mode over a program with no mouse, and Live brings it back at ${screen.name} at ${text.name}`, async ({
      page
    }) => {
      await open(page, screen.width, screen.height, text.scale, reportsNoMouse)
      await takeControl(page)
      await expect(live(page)).toHaveCount(0)
      await dragDown(page, 3)
      // The window is in the history: its first row is an earlier one, and Live stands on the screen, the tray shut.
      await expect(page.getByTestId('mobile-terminal-line').first()).toContainText(HISTORY_ROW)
      await expect(live(page)).toBeVisible()
      await expect(live(page)).toHaveText('Live')
      // The window's place is not who holds the input: one take, no release, control kept, nothing sent.
      expect(await inputKinds(page)).toEqual(['take'])
      await expect(page.getByRole('switch', { name: 'Take control', checked: true })).toBeVisible()
      // The control that stands on the screen lies wholly inside the terminal's area, at this size and text.
      const areas = await page.evaluate(() => {
        const terminal = document.querySelector('[data-testid="mobile-terminal"]')?.getBoundingClientRect()
        const floating = document.querySelector('.m-terminal-live')?.getBoundingClientRect()
        if (terminal === undefined || floating === undefined) return null
        return {
          terminal: { left: terminal.left, top: terminal.top, right: terminal.right, bottom: terminal.bottom },
          floating: { left: floating.left, top: floating.top, right: floating.right, bottom: floating.bottom }
        }
      })
      expect(areas, 'the terminal and the floating control are both drawn').not.toBeNull()
      const inside =
        areas !== null &&
        areas.floating.left >= areas.terminal.left &&
        areas.floating.top >= areas.terminal.top &&
        areas.floating.right <= areas.terminal.right &&
        areas.floating.bottom <= areas.terminal.bottom
      expect(inside, JSON.stringify(areas)).toBe(true)
      await take(page, `window-above-${size}`, () => expect(live(page)).toBeVisible())
      // The floating control is pressed once: one return to the live screen, and nothing of control.
      const floated = await movesTaken(page)
      await live(page).click()
      await expect(live(page)).toHaveCount(0)
      await expect(page.getByTestId('mobile-terminal-line').first()).toContainText(LIVE_ROW)
      expect((await movesTaken(page)).live).toBe(floated.live + 1)
      expect(await inputKinds(page)).toEqual(['take'])
      // Into the history again, the tray open: the place words, and Live beside them in place of the one on the screen.
      await dragDown(page, 3)
      await expect(page.getByTestId('mobile-terminal-line').first()).toContainText(HISTORY_ROW)
      await page.getByRole('button', { name: 'More keys and options' }).click()
      await expect(place(page)).toHaveText(historyWords)
      await expect(live(page)).toHaveCount(1)
      await take(page, `window-above-place-words-${size}`, () => expect(live(page)).toBeVisible())
      // Live is one return to the live screen, and nothing of control: the view still holds it.
      const before = await movesTaken(page)
      await live(page).click()
      await expect(live(page)).toHaveCount(0)
      // The window is back at the live screen: the place words are those of a window that is narrower than the session.
      await expect(place(page)).toHaveText(liveWords)
      await expect(page.getByTestId('mobile-terminal-line').first()).toContainText(LIVE_ROW)
      expect((await movesTaken(page)).live).toBe(before.live + 1)
      expect(await inputKinds(page)).toEqual(['take'])
      await expect(page.getByRole('switch', { name: 'Take control', checked: true })).toBeVisible()
      await take(page, `after-live-${size}`, () => expect(place(page)).toHaveText(liveWords))
    })

    test(`a key sent from a window in the history is sent once, with one return to the live screen at ${screen.name} at ${text.name}`, async ({
      page
    }) => {
      await open(page, screen.width, screen.height, text.scale, reportsNoMouse)
      await takeControl(page)
      await dragDown(page, 3)
      await expect(live(page)).toBeVisible()
      const before = await movesTaken(page)
      await page.getByRole('button', { name: 'Escape' }).click()
      // The press and its release, each once, and one return to the live screen.
      await expect.poll(() => inputKinds(page)).toEqual(['take', 'key', 'key'])
      expect((await movesTaken(page)).live).toBe(before.live + 1)
      await expect(live(page)).toHaveCount(0)
      await expect(page.getByTestId('mobile-terminal-line').first()).toContainText(LIVE_ROW)
      await expect(page.getByRole('switch', { name: 'Take control', checked: true })).toBeVisible()
    })

    test(`a drag reaches a program that reads the mouse, and the window stands at ${screen.name} at ${text.name}`, async ({
      page
    }) => {
      await open(page, screen.width, screen.height, text.scale)
      await takeControl(page)
      const before = await movesTaken(page)
      await dragDown(page, 3)
      await expect.poll(async () => (await inputKinds(page)).filter((kind) => kind === 'wheel').length).toBeGreaterThan(0)
      expect(await movesTaken(page)).toEqual(before)
      await expect(live(page)).toHaveCount(0)
      await expect(page.getByTestId('mobile-terminal-line').first()).toContainText(LIVE_ROW)
    })

    test(`a device that is not given the rows above is offered no room up at ${screen.name} at ${text.name}`, async ({ page }) => {
      // The same drag is a move where the rows above are given: the gesture does begin at this size and text.
      await open(page, screen.width, screen.height, text.scale)
      await dragDown(page, 3)
      expect((await movesTaken(page)).all).toBeGreaterThan(0)
      await open(page, screen.width, screen.height, text.scale, async (arranged) => {
        await arranged.evaluate(() => {
          window.krTestHost?.terminalRowsAbove(false)
        })
      })
      // Drag before the tray covers the bottom of the terminal.
      await dragDown(page, 3)
      expect((await movesTaken(page)).all).toBe(0)
      await expect(live(page)).toHaveCount(0)
      await expect(page.getByTestId('mobile-terminal-line').first()).toContainText(LIVE_ROW)
      // The tray offers no room up, and says what it says at the live screen: never the history.
      await page.getByRole('button', { name: 'More keys and options' }).click()
      await expect(page.getByRole('button', { name: 'Move the window up' })).toBeDisabled()
      await expect(place(page)).toHaveText(liveWords)
      await take(page, `no-room-up-${size}`, () => expect(page.getByRole('button', { name: 'Move the window up' })).toBeDisabled())
    })

    test(`control mode over a program with no mouse and no rows above moves nothing up at ${screen.name} at ${text.name}`, async ({
      page
    }) => {
      // The gesture begins where the rows above are given: the same drag moves the window in control mode.
      await open(page, screen.width, screen.height, text.scale, reportsNoMouse)
      await takeControl(page)
      const taken = await movesTaken(page)
      await dragDown(page, 3)
      expect((await movesTaken(page)).all).toBeGreaterThan(taken.all)
      // Where no rows above are given the same drag moves nothing, and control stays as it was.
      await open(page, screen.width, screen.height, text.scale, async (arranged) => {
        await reportsNoMouse(arranged)
        await arranged.evaluate(() => {
          window.krTestHost?.terminalRowsAbove(false)
        })
      })
      await takeControl(page)
      const held = await movesTaken(page)
      await dragDown(page, 3)
      expect(await movesTaken(page)).toEqual(held)
      await expect(live(page)).toHaveCount(0)
      expect(await inputKinds(page)).toEqual(['take'])
      await expect(page.getByRole('switch', { name: 'Take control', checked: true })).toBeVisible()
    })
  }
}

test('the floating Live brings the window back in one step, with reduced motion', async ({ page }) => {
  await page.emulateMedia({ reducedMotion: 'reduce' })
  const screen = SCREENS[0]
  const text = TEXTS[0]
  if (screen === undefined || text === undefined) throw new Error('no phone size to try')
  await open(page, screen.width, screen.height, text.scale, reportsNoMouse)
  await takeControl(page)
  await dragDown(page, 3)
  await expect(live(page)).toBeVisible()
  const before = await movesTaken(page)
  // Installed before the press: every CSS animation and every CSS transition that starts on the terminal from now on
  // (its rows and the floating control) is counted as it starts, so one that ends before any read is still counted.
  // It does not read an animation that a script starts, which raises neither event, or anything outside the terminal.
  await page.evaluate(() => {
    const seen = { started: 0 }
    const count = (event: Event) => {
      const terminal = document.querySelector('[data-testid="mobile-terminal"]')
      if (event.target instanceof Node && terminal?.contains(event.target) === true) seen.started += 1
    }
    document.addEventListener('animationstart', count, true)
    document.addEventListener('transitionrun', count, true)
    Reflect.set(window, '__startedOnTerminal', seen)
  })
  await live(page).click()
  await expect(live(page)).toHaveCount(0)
  expect((await movesTaken(page)).live).toBe(before.live + 1)
  // Read once the window is back: nothing animated or transitioned on the terminal while the press was made.
  expect(
    await page.evaluate((): number => (Reflect.get(window, '__startedOnTerminal') as { started: number }).started)
  ).toBe(0)
})

/**
 * The floating control as the page draws it: its box, the line its text stands on, how many lines its text is
 * drawn on, the style that sizes it, and the room the terminal leaves it (what the style calls `--live-room`, read
 * through a probe that is sized by that variable, set on the control's holder and taken off again).
 */
function floatingBox(page: Page): Promise<{
  readonly width: number
  readonly height: number
  readonly line: number
  readonly lines: number
  readonly fontSize: number
  readonly paddingBlock: readonly [number, number]
  readonly paddingInline: readonly [number, number]
  readonly room: number
} | null> {
  return page.evaluate(() => {
    const button = document.querySelector('.m-terminal-live [data-testid="terminal-live"]')
    const holder = button?.closest('.m-terminal-live') ?? null
    if (button === null || holder === null) return null
    const probe = document.createElement('div')
    probe.style.cssText = 'position:absolute;visibility:hidden;inline-size:0;block-size:var(--live-room)'
    holder.appendChild(probe)
    const room = probe.getBoundingClientRect().height
    probe.remove()
    const box = button.getBoundingClientRect()
    const style = getComputedStyle(button)
    const words = document.createRange()
    words.selectNodeContents(button)
    return {
      room,
      width: box.width,
      height: box.height,
      line: parseFloat(style.lineHeight),
      lines: new Set(Array.from(words.getClientRects(), (rect) => Math.round(rect.top))).size,
      fontSize: parseFloat(style.fontSize),
      paddingBlock: [parseFloat(style.paddingTop), parseFloat(style.paddingBottom)] as const,
      paddingInline: [parseFloat(style.paddingLeft), parseFloat(style.paddingRight)] as const
    }
  })
}

test('the floating control keeps its text on one line and a press of it returns the window, with the font capped only where the measured room is short', async ({
  page
}) => {
  // The narrowest phone at the largest text leaves the terminal its one row, which is lower than the control is by
  // itself where the fonts of the platform give the bar its usual height. The room is read from the page, and the cap
  // is asserted where that room needs it.
  const screen = SCREENS[1]
  const text = TEXTS[1]
  if (screen === undefined || text === undefined) throw new Error('no phone size to try')
  await open(page, screen.width, screen.height, text.scale, reportsNoMouse)
  await takeControl(page)
  await dragDown(page, 3)
  await expect(page.getByTestId('mobile-terminal-line').first()).toContainText(HISTORY_ROW)
  await expect(live(page)).toBeVisible()
  await expect(live(page)).toHaveText('Live')

  // The short status line leaves room for the full label at this size until the keyboard opens.
  const full = await floatingBox(page)
  if (full === null) throw new Error('the floating control is not drawn')
  expect(full.lines).toBe(1)
  expect(full.fontSize).toBeCloseTo(0.75 * 16 * text.scale, 1)
  expect(full.paddingBlock).toEqual([8, 8])
  expect(full.height).toBeGreaterThanOrEqual(TARGET.ios)

  const field = page.getByLabel('Type to the program')
  await field.focus()
  await keyboard(page, 260)
  await expect(page.locator('.m-session')).toHaveAttribute('data-typing', 'program')
  await expect(page.getByTestId('mobile-terminal-line')).toHaveCount(1)
  await expect(page.getByTestId('mobile-terminal-line').first()).toContainText(HISTORY_ROW)
  const room = await live(page).evaluate((button) => {
    const terminal = button.closest('.m-terminal')
    const area = button.closest('.m-terminal-live-room')
    const inset = button.parentElement
    if (!terminal || !area || !inset) throw new Error('the floating control has no terminal')
    return {
      terminal: terminal.getBoundingClientRect().height,
      available: area.getBoundingClientRect().height - 2 * parseFloat(getComputedStyle(inset).bottom)
    }
  })
  expect(room.terminal).toBeLessThan(full.height)
  expect(room.available).toBeGreaterThan(0)
  expect(room.available).toBeLessThan(full.line)
  const drawn = await floatingBox(page)
  if (drawn === null) throw new Error('the floating control is not drawn')
  expect(drawn.width).toBeGreaterThanOrEqual(TARGET.ios)
  expect(drawn.height).toBeCloseTo(room.available, 1)
  // Leave only the two 1 px borders outside the label when the full line cannot fit.
  expect(drawn.fontSize).toBeCloseTo((room.available - 2) / 1.4, 1)
  // One line: the control is not as high as two of its lines, and its text is drawn on one.
  expect(drawn.height, JSON.stringify(drawn)).toBeLessThan(2 * drawn.line)
  expect(drawn.lines, JSON.stringify(drawn)).toBe(1)
  // The cap is what keeps it so where the room is short: the padding gives way first, and the text only once the room
  // is under one line of it and the border (a border of 1 px, a line that is 1.4 times the button's own 0.75rem).
  // Where the room is as tall as that, the text is the button's own. Within a tenth of a pixel of that height a read of
  // the room cannot say which it is, and neither is asserted.
  const own = 0.75 * 16 * text.scale
  const oneLine = 2 + 1.4 * own
  if (drawn.room < oneLine - 0.1) expect(drawn.fontSize, JSON.stringify(drawn)).toBeLessThan(own)
  else if (drawn.room > oneLine + 0.1) expect(drawn.fontSize, JSON.stringify(drawn)).toBeCloseTo(own, 1)
  await take(page, 'live-above-keyboard', () => expect(field).toBeFocused())
  // The press returns the window once, and nothing of control.
  const floated = await movesTaken(page)
  await live(page).click()
  await expect(live(page)).toHaveCount(0)
  await expect(page.getByTestId('mobile-terminal-line').first()).toContainText(LIVE_ROW)
  expect((await movesTaken(page)).live).toBe(floated.live + 1)
  expect(await inputKinds(page)).toEqual(['take'])
  await expect(field).toBeFocused()
})

test('the floating control is the size of a button where the terminal leaves it the room, at the ordinary phone and text', async ({
  page
}) => {
  const screen = SCREENS[0]
  const text = TEXTS[0]
  if (screen === undefined || text === undefined) throw new Error('no phone size to try')
  await open(page, screen.width, screen.height, text.scale, reportsNoMouse)
  await takeControl(page)
  await dragDown(page, 3)
  await expect(live(page)).toBeVisible()
  const drawn = await floatingBox(page)
  if (drawn === null) throw new Error('the floating control is not drawn')
  // The numbers are those of the button's own style, which the control keeps: a text of 0.75rem on a line of 1.4 (the
  // root is 16 px at the default text), a padding of 8 px over and under and 12 px at the sides, a border of 1 px, and
  // the platform's target as its least height.
  const fontSize = 0.75 * 16 * text.scale
  expect(drawn.fontSize).toBeCloseTo(fontSize, 1)
  expect(drawn.paddingBlock).toEqual([8, 8])
  expect(drawn.paddingInline).toEqual([12, 12])
  expect(drawn.height, JSON.stringify(drawn)).toBeCloseTo(Math.max(TARGET.ios, 2 + 16 + 1.4 * fontSize), 1)
  expect(drawn.width, JSON.stringify(drawn)).toBeGreaterThanOrEqual(TARGET.ios)
  // The cap changes nothing here: the whole box, and the place it stands at, equal those of the control with
  // the button's own three declarations set on it.
  const against = await cappedAgainstUncapped(page)
  if (against === null) throw new Error('the floating control is not drawn')
  for (const side of ['x', 'y', 'width', 'height'] as const) {
    expect(against.capped[side], `${side} of ${JSON.stringify(against)}`).toBeCloseTo(against.uncapped[side], 1)
  }
})

/**
 * The floating control's box and place as drawn, and as drawn with the button's own text size, padding and least
 * height set on it in place of the cap (set on the control itself, and taken off again).
 */
function cappedAgainstUncapped(page: Page): Promise<{
  readonly capped: { readonly x: number; readonly y: number; readonly width: number; readonly height: number }
  readonly uncapped: { readonly x: number; readonly y: number; readonly width: number; readonly height: number }
} | null> {
  return page.evaluate(() => {
    const button = document.querySelector<HTMLElement>('.m-terminal-live [data-testid="terminal-live"]')
    if (button === null) return null
    const read = () => {
      const box = button.getBoundingClientRect()
      return { x: box.x, y: box.y, width: box.width, height: box.height }
    }
    const capped = read()
    const kept = button.getAttribute('style')
    button.style.fontSize = '0.75rem'
    button.style.paddingBlock = '8px'
    button.style.minBlockSize = 'var(--target)'
    button.style.maxBlockSize = 'none'
    const uncapped = read()
    if (kept === null) button.removeAttribute('style')
    else button.setAttribute('style', kept)
    return { capped, uncapped }
  })
}

test.describe('Live in View mode', () => {
  test.use({ hasTouch: true, reducedMotion: 'reduce' })

  test('the first tap returns to Live after scrolling replaces the row under the finger', async ({ page, browserName }) => {
    const touch = browserName === 'chromium'
    await withSystemTextScale(page, TEXTS[1].scale)
    await page.setViewportSize({ width: 390, height: 844 })
    await page.goto(`/harness.html?surface=${touch ? 'android' : 'ios'}&session=${SESSION}`)
    await reportsNoMouse(page)
    await page.getByRole('tab', { name: 'Terminal' }).tap()
    const terminal = page.getByTestId('mobile-terminal')
    const first = terminal.getByTestId('mobile-terminal-line').first()
    await expect(first).toContainText(LIVE_ROW)
    await expect(terminal).toHaveAttribute('data-mode', 'view')
    await page.evaluate(() => document.fonts.ready.then(() => true))

    const client = touch ? await page.context().newCDPSession(page) : null
    const scroll = async () => {
      if (client === null) {
        // Playwright provides a mouse drag and a touch tap in WebKit.
        await dragDown(page, 3)
        return null
      }
      const press = await terminalPress(page)
      if (!press) throw new Error('No point reaches the terminal')
      const { x, pitch } = press
      const y = Math.round(press.y + pitch)
      // Chromium keeps delivering touch events to the original text after the grid replaces it.
      const drag = await page.evaluateHandle(({ x, y }) => {
        const line = document.elementFromPoint(x, y)
        if (!(line instanceof HTMLElement) || !line.closest('[data-testid="mobile-terminal-line"]')) throw new Error('No text')
        const moves: { event: TouchEvent; attached: boolean }[] = []
        const stop = new AbortController()
        line.addEventListener('touchmove', event => moves.push({ event, attached: line.isConnected }),
          { capture: true, passive: true, signal: stop.signal })
        return { moves, stop }
      }, { x, y })
      try {
        for (let i = 0; i <= 6; i++) {
          const dy = i === 1 ? Math.floor(pitch / 2) : Math.round(i * pitch / 2)
          await client.send('Input.dispatchTouchEvent', {
            type: i ? 'touchMove' : 'touchStart', touchPoints: [{ id: 0, x, y: y + dy }]
          })
        }
        await client.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] })
        const moves = await drag.evaluate(({ moves }, y) => moves.map(({ event, attached }) => ({
          dy: event.changedTouches[0].clientY - y, trusted: event.isTrusted,
          cancelable: event.cancelable, claimed: event.defaultPrevented, attached
        })), y)
        return { moves, pitch }
      } finally {
        await drag.evaluate(({ stop }) => stop.abort()).finally(() => drag.dispose())
      }
    }

    try {
      const contact = await scroll()
      await expect(first).toContainText(HISTORY_ROW)
      const before = await movesTaken(page)
      expect(before.live).toBe(0)
      const button = live(page)
      const clicks = await button.evaluateHandle(node => {
        const seen: boolean[] = []
        node.addEventListener('click', event => seen.push(event.isTrusted), { passive: true })
        return seen
      })
      try {
        await button.tap()
        if (contact !== null) {
          const { moves, pitch } = contact
          expect(moves[0].dy).toBeGreaterThan(0)
          expect(moves[0].dy).toBeLessThan(pitch / 2)
          expect.soft(moves[0]).toMatchObject({ trusted: true, cancelable: true, claimed: true, attached: true })
          expect(moves.some(move => !move.attached)).toBe(true)
          expect.soft(moves.filter(move => !move.attached).every(move => move.claimed)).toBe(true)
        }
        await expect(first).toContainText(LIVE_ROW)
        await expect(button).toHaveCount(0)
        expect(await clicks.jsonValue()).toEqual([true])
        expect(await movesTaken(page)).toEqual({ live: 1, all: before.all + 1 })
        expect(await inputKinds(page)).toEqual([])
        await expect(terminal).toHaveAttribute('data-mode', 'view')
      } finally {
        await clicks.dispose()
      }
    } finally {
      await client?.detach()
    }
  })
})
