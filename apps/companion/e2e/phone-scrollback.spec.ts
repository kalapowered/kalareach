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
import { SCREENS, TEXTS, withSystemTextScale } from './phone-sizes'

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
 * Where a finger can press the terminal, and how far a row of its grid is. The room the terminal is given can be one
 * row (at the largest text on the smallest phone it is), so the row's height is the grid's own line height, not the
 * distance between two rows, and the point is one where the surface is what the finger meets: a part of it that lies
 * under another control or off the screen is not reached by any finger. Null where no point of it is reached.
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
      // The drag goes first, with the tray shut: an open tray takes room from the terminal, and at the largest text on
      // the smallest phone the room that is left is the terminal's one row.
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
  await live(page).click()
  await expect(live(page)).toHaveCount(0)
  expect((await movesTaken(page)).live).toBe(before.live + 1)
  // No animated run through the rows: nothing animates once the press is over.
  await expect.poll(() => page.evaluate(() => document.getAnimations().length)).toBe(0)
})
