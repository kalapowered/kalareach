/**
 * The phone's terminal when its window can go above the live screen, at the two phone sizes at the default
 * and the largest text: a one-finger drag moves the window in control mode too, while the program reports no
 * mouse, and the window's place is never who holds the input; Live brings the window back with nothing else;
 * a key sent from the history goes to the program from the live screen; a program that reads the mouse still
 * gets the drag; a device that is not given the rows above is offered no room up. The pictures are for a
 * person's eye (the window above with its place words and Live, and after Live); each case asserts the
 * fact its picture claims before it takes it, and each picture is taken when no animation runs.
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

/** One finger's drag (a mouse's, the same pointer events) down the terminal by `rows` rows of its grid, from near its top. */
async function dragDown(page: Page, rows: number): Promise<void> {
  const surface = await page.getByTestId('mobile-terminal').boundingBox()
  const lines = page.getByTestId('mobile-terminal-line')
  const first = await lines.nth(0).boundingBox()
  const second = await lines.nth(1).boundingBox()
  if (surface === null || first === null || second === null) throw new Error('the terminal is not laid out')
  const pitch = second.y - first.y
  const x = surface.x + surface.width / 2
  const y = surface.y + 8
  await page.mouse.move(x, y)
  await page.mouse.down()
  await page.mouse.move(x, y + rows * pitch, { steps: 6 })
  await page.mouse.up()
}

/** What the first view took from the page, by kind, in the order it took it. */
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

/** Asserts the fact the picture claims, waits until no animation runs and two frames have passed, and takes it. */
async function take(page: Page, name: string, fact: () => Promise<void>): Promise<void> {
  await fact()
  await expect.poll(() => page.evaluate(() => document.getAnimations().length)).toBe(0)
  await page.evaluate(
    () =>
      new Promise<void>((done) => {
        requestAnimationFrame(() => {
          requestAnimationFrame(() => {
            done()
          })
        })
      })
  )
  await page.screenshot({ path: screenshotPath(`kr-phone-scrollback-${name}-${test.info().project.name}`) })
}

const live = (page: Page) => page.getByRole('button', { name: 'Back to the live screen' })
const words = /^Showing the history, \d+ rows above the live screen\.$/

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
      await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ echo earlier')
      await expect(live(page)).toBeVisible()
      await expect(live(page)).toHaveText('Live')
      // The window's place is not who holds the input: one take, no release, control kept, nothing sent.
      expect(await inputKinds(page)).toEqual(['take'])
      await expect(page.getByRole('switch', { name: 'Take control', checked: true })).toBeVisible()
      await take(page, `window-above-${size}`, () => expect(live(page)).toBeVisible())
      // The tray open: the place words, and Live beside them in place of the one on the screen.
      await page.getByRole('button', { name: 'More keys and options' }).click()
      await expect(page.getByTestId('terminal-position')).toHaveText(words)
      await expect(live(page)).toHaveCount(1)
      await take(page, `window-above-place-words-${size}`, () => expect(live(page)).toBeVisible())
      // Live is one return to the live screen, and nothing of control: the view still holds it.
      const before = await movesTaken(page)
      await live(page).click()
      await expect(live(page)).toHaveCount(0)
      await expect(page.getByTestId('terminal-position')).toHaveText('')
      await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo test -p kr-client')
      expect((await movesTaken(page)).live).toBe(before.live + 1)
      expect(await inputKinds(page)).toEqual(['take'])
      await expect(page.getByRole('switch', { name: 'Take control', checked: true })).toBeVisible()
      await take(page, `after-live-${size}`, () => expect(page.getByTestId('terminal-position')).toHaveText(''))
    })

    test(`a key sent from a window in the history goes to the program from the live screen, once at ${screen.name} at ${text.name}`, async ({
      page
    }) => {
      await open(page, screen.width, screen.height, text.scale, reportsNoMouse)
      await takeControl(page)
      await dragDown(page, 3)
      await expect(live(page)).toBeVisible()
      const before = await movesTaken(page)
      await page.getByRole('button', { name: 'Escape' }).click()
      // The press and its release, each once, after one return to the live screen.
      await expect.poll(() => inputKinds(page)).toEqual(['take', 'key', 'key'])
      expect((await movesTaken(page)).live).toBe(before.live + 1)
      await expect(live(page)).toHaveCount(0)
      await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo test -p kr-client')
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
      await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo test -p kr-client')
    })

    test(`a device that is not given the rows above is offered no room up at ${screen.name} at ${text.name}`, async ({ page }) => {
      await open(page, screen.width, screen.height, text.scale, async (arranged) => {
        await arranged.evaluate(() => {
          window.krTestHost?.terminalRowsAbove(false)
        })
      })
      await page.getByRole('button', { name: 'More keys and options' }).click()
      await expect(page.getByRole('button', { name: 'Move the window up' })).toBeDisabled()
      await dragDown(page, 3)
      expect((await movesTaken(page)).all).toBe(0)
      await expect(live(page)).toHaveCount(0)
      await expect(page.getByTestId('terminal-position')).toHaveText('')
      await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo test -p kr-client')
      await take(page, `no-room-up-${size}`, () => expect(page.getByRole('button', { name: 'Move the window up' })).toBeDisabled())
    })
  }
}
