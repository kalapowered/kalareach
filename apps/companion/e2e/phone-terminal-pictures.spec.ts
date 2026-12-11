/**
 * Pictures of the phone's terminal view, for a person to look at: each kind of session at the two phone
 * sizes at the default and the largest text, then the tray open and under a finger, the program's
 * composition, the composer's short form and the keys under a keyboard, upright and on the side. Each
 * picture is taken when no animation or transition runs. The pictures are for a person's eye and prove
 * nothing alone: before each one the case asserts that every line of the frame the host returned is
 * drawn, and the one visible fact that the picture's name claims; the pictures are what a person judges.
 */

import { expect, test, type Page } from './page-errors'

import { screenshotPath } from './evidence'
import { keyboard } from './keyboard'
import { SCREENS, TEXTS, withSystemTextScale } from './phone-sizes'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const SHARE = '5d0e2a40-77aa-4b2c-9d3e-000000000901'

/** Opens the session on its terminal at a size and a text scale, and waits for the program's first line. */
async function open(page: Page, width: number, height: number, ratio: number): Promise<void> {
  await withSystemTextScale(page, ratio)
  await page.setViewportSize({ width, height })
  await page.goto(`/harness.html?surface=ios&session=${SESSION}`)
  // Every session opens on Chat: the terminal is one tap away.
  await page.getByRole('tab', { name: 'Terminal' }).click()
  await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
  await expect(page.getByTestId('mobile-terminal-line').first()).toBeVisible()
  // The foot's row of agent starts is drawn once the view's own read of the launch surface has answered, and it takes
  // room from the terminal: at the largest text that is lines of the grid, which is then told again and drawn again by
  // the host. The lines are counted after the row stands, within a bound of its own.
  await expect(page.getByTestId('launch-chips'), 'the foot draws its row of agent starts').toBeVisible({ timeout: 10_000 })
  // Then the sizes told to the host and the lines drawn stand still for ten frames, within 120 frames.
  const stood = await page.evaluate(async (bound) => {
    const read = (): string =>
      `${String(window.krTestHost?.terminalViews.at(-1)?.grids.length ?? 0)},${String(document.querySelectorAll('[data-testid="mobile-terminal-line"]').length)}`
    let last = read()
    let still = 0
    for (let frame = 0; frame < bound; frame += 1) {
      await new Promise((resolve) => requestAnimationFrame(resolve))
      const now = read()
      still = now === last ? still + 1 : 0
      last = now
      if (still >= 10) return true
    }
    return false
  }, 120)
  expect(stood, 'the sizes told to the host and the lines drawn stood still within 120 frames of the foot row').toBe(true)
}

/** Opens the session as a share that has no live screen, and shows its terminal view. */
async function openShared(page: Page, width: number, height: number, ratio: number): Promise<void> {
  await withSystemTextScale(page, ratio)
  await page.setViewportSize({ width, height })
  await page.addInitScript(
    ([session, share]) => {
      let host: unknown
      Object.defineProperty(window, 'krTestHost', {
        configurable: true,
        get: () => host,
        set: (controls: { standings: { answerOpens: (session: string, answer: object) => void } }) => {
          host = controls
          controls.standings.answerOpens(session, {
            state: 'open',
            via: 'share',
            grant_id: share,
            actions: ['session.view', 'agent.prompt', 'terminal.input'],
            includes_live_screen: false,
            history_from_ms: null,
            ends_at_ms: null
          })
        }
      })
    },
    [SESSION, SHARE] as const
  )
  await page.goto(`/harness.html?surface=ios&session=${SESSION}`)
  await page.getByRole('tab', { name: 'Terminal' }).click()
  await expect(page.getByTestId('no-live-screen')).toBeVisible()
}

async function takeControl(page: Page): Promise<void> {
  await page.getByRole('switch', { name: 'Take control' }).click()
  await expect(page.getByRole('switch', { name: 'Take control', checked: true })).toBeVisible()
}

/**
 * How many lines the page draws beyond the lines of the frame the host returned, or short of them (zero where it draws
 * them all). `frame` is `'told'` where the frame is the one for the size last told: the stand-in host's main screen has
 * 8 rows, and the frame for a window of the size told holds the lesser of the two. A view that has ended is sent no more
 * frames, and the size told after its banner took room has none: its frame is the last one returned, whose lines are
 * counted by the case and given as a number. A page with no live screen has no frame, and draws no line (zero).
 */
function linesOff(page: Page, frame: 'told' | number): Promise<number | null> {
  return page.evaluate(
    ([rowsOfScreen, returned]) => {
      const drawn = document.querySelectorAll('[data-testid="mobile-terminal-line"]').length
      if (returned !== 'told') return drawn - returned
      const told = window.krTestHost?.terminalViews.at(-1)?.grids.at(-1)
      return told === undefined ? null : drawn - Math.min(told.rows, rowsOfScreen)
    },
    [8, frame] as const
  )
}

/**
 * Where the bottom of the first element that `selector` names lies against the keyboard's top edge, in words that give
 * the measure where it lies below it: `above`, or `below by N px`.
 */
function againstKeyboard(page: Page, selector: string): Promise<string> {
  return page.evaluate((chosen) => {
    const element = document.querySelector(chosen)
    if (element === null) return `no element ${chosen}`
    const viewport = window.visualViewport
    const edge = viewport === null ? window.innerHeight : viewport.offsetTop + viewport.height
    const bottom = element.getBoundingClientRect().bottom
    return bottom <= edge + 0.5 ? 'above' : `below by ${String(Math.round((bottom - edge) * 10) / 10)} px (bottom ${String(Math.round(bottom))}, edge ${String(Math.round(edge))})`
  }, selector)
}

/**
 * Asserts what the picture claims, then waits until no animation or transition runs and two frames have passed, and
 * takes the picture: every line of the frame the host returned is drawn (see `linesOff` for `frame`), and `fact`, the
 * one visible fact that the picture's name says, holds.
 */
async function take(page: Page, name: string, fact: () => Promise<void>, frame: 'told' | number = 'told'): Promise<void> {
  await expect
    .poll(() => linesOff(page, frame), { message: `the lines drawn, less the lines of the frame, before the picture ${name}` })
    .toBe(0)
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
  await page.screenshot({ path: screenshotPath(`kr-phone-terminal-${name}-${test.info().project.name}`) })
}

/** The label of a picture's size and text: `390x844-default`. */
function label(width: number, height: number, text: string): string {
  return `${String(width)}x${String(height)}-${text}`
}

interface Kind {
  readonly name: string
  /** Brings the opened session to the kind; null where it is the kind as it opens. */
  readonly arrange: ((page: Page) => Promise<void>) | null
  /** The one visible fact that the kind's name claims. */
  readonly shows: (page: Page) => Promise<void>
  /** Whether the host sends no more frames once the kind is arranged, so that the screen stays as the last frame drew it. */
  readonly framesStop?: true
}

const KINDS: readonly Kind[] = [
  {
    name: 'watched',
    arrange: null,
    // Watched: this device does not hold the control, so the switch is off.
    shows: (page) => expect(page.getByRole('switch', { name: 'Take control', checked: false })).toBeVisible()
  },
  {
    name: 'controlled',
    arrange: takeControl,
    shows: (page) => expect(page.getByRole('switch', { name: 'Take control', checked: true })).toBeVisible()
  },
  {
    name: 'not-reached',
    arrange: async (page: Page): Promise<void> => {
      await page.evaluate(() => {
        window.krTestHost?.setConnected(false)
      })
      await expect(page.locator('.ms-thin[data-tier="lost"]')).toBeVisible()
    },
    shows: (page) => expect(page.locator('.ms-thin[data-tier="lost"]')).toBeVisible()
  },
  {
    name: 'ended',
    arrange: async (page: Page): Promise<void> => {
      await page.evaluate(() => {
        window.krTestHost?.terminalViews.at(-1)?.end('The session ended.')
      })
      await expect(page.getByText('This terminal has ended', { exact: true })).toBeVisible()
    },
    shows: (page) => expect(page.getByText('This terminal has ended', { exact: true })).toBeVisible(),
    framesStop: true
  }
]

for (const screen of SCREENS) {
  for (const text of TEXTS) {
    const size = label(screen.width, screen.height, text.scale === 1 ? 'default' : 'largest')
    for (const kind of KINDS) {
      test(`the terminal view of a ${kind.name} session at ${screen.name} at ${text.name}`, async ({ page }) => {
        await open(page, screen.width, screen.height, text.scale)
        // The frame the host returned for the size told is drawn whole before the kind is arranged. A view that ends is
        // sent no more frames, so its screen keeps the lines of that frame, whatever size is told after its banner.
        await expect.poll(() => linesOff(page, 'told'), { message: `the lines drawn before the session is ${kind.name}` }).toBe(0)
        const returned = await page.getByTestId('mobile-terminal-line').count()
        expect(returned, 'the lines of the frame the host returned').toBeGreaterThan(0)
        if (kind.arrange !== null) await kind.arrange(page)
        await take(page, `${kind.name}-${size}`, () => kind.shows(page), kind.framesStop === true ? returned : 'told')
      })
    }

    test(`the terminal view of a share with no live screen at ${screen.name} at ${text.name}`, async ({ page }) => {
      await openShared(page, screen.width, screen.height, text.scale)
      await take(page, `no-live-screen-${size}`, () => expect(page.getByTestId('no-live-screen')).toBeVisible(), 0)
    })

    test(`the tray open and under a finger at ${screen.name} at ${text.name}`, async ({ page }) => {
      await open(page, screen.width, screen.height, text.scale)
      await takeControl(page)
      await page.getByRole('button', { name: 'More keys and options' }).click()
      const tray = page.locator('.ms-tray')
      await expect(tray).toBeVisible()
      await take(page, `tray-open-${size}`, () => expect(page.getByRole('group', { name: 'More terminal keys' })).toBeVisible())
      const grip = await page.locator('.ms-tray-grab').boundingBox()
      const height = (await tray.boundingBox())?.height ?? 0
      expect(grip !== null && height > 0, 'the tray has a grip and a height').toBe(true)
      const x = (grip?.x ?? 0) + (grip?.width ?? 0) / 2
      const y = (grip?.y ?? 0) + (grip?.height ?? 0) / 2
      await page.mouse.move(x, y)
      await page.mouse.down()
      await page.mouse.move(x, y + height * 0.3, { steps: 6 })
      // The tray follows the finger: it is off its place by the drag.
      await take(page, `tray-drag-${size}`, () =>
        expect.poll(() => tray.evaluate((node) => (node as HTMLElement).style.transform), { message: 'the tray is off its place' }).not.toBe('')
      )
      await page.mouse.up()
    })
  }
}

// A keyboard's height is a stand-in for what the platform reports: 291 and 260 on the tall phone and the small one.
const WITH_KEYBOARD = [
  { width: 390, height: 844, covered: 291, text: 'default', scale: 1 },
  { width: 320, height: 568, covered: 260, text: 'default', scale: 1 },
  { width: 320, height: 568, covered: 260, text: 'largest', scale: TEXTS[1].scale },
  { width: 320, height: 480, covered: 260, text: 'default', scale: 1 },
  { width: 844, height: 390, covered: 200, text: 'default', scale: 1 }
] as const

for (const where of WITH_KEYBOARD) {
  const size = label(where.width, where.height, where.text)
  test(`the program's composition and its keys under a keyboard at ${size}`, async ({ page }) => {
    await open(page, where.width, where.height, where.scale)
    await takeControl(page)
    const field = page.getByLabel('Type to the program')
    await field.focus()
    await expect(field).toBeFocused()
    await keyboard(page, where.covered)
    await expect(page.locator('.m-session')).toHaveAttribute('data-typing', 'program')
    await take(page, `keys-under-keyboard-${size}`, () =>
      expect.poll(() => againstKeyboard(page, '.ms-keys-row'), { message: 'the key row against the keyboard' }).toBe('above')
    )
    await field.evaluate((node) => {
      node.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true, data: '' }))
      node.dispatchEvent(new CompositionEvent('compositionupdate', { bubbles: true, data: 'ne' }))
    })
    await expect(page.getByTestId('terminal-composing')).toBeVisible()
    await take(page, `composition-${size}`, () => expect(page.getByTestId('terminal-composing')).toBeVisible())
  })

  test(`the composer's short form under a keyboard at ${size}`, async ({ page }) => {
    await open(page, where.width, where.height, where.scale)
    await takeControl(page)
    const composer = page.getByLabel('Message this session')
    await composer.fill('A line of the draft that the short form shows')
    await composer.focus()
    await expect(composer).toBeFocused()
    await keyboard(page, where.covered)
    await expect(page.locator('.m-session')).toHaveAttribute('data-typing', 'composer')
    await take(page, `composer-short-${size}`, () =>
      expect
        .poll(() => againstKeyboard(page, '.m-composer textarea:not([data-program-keyboard])'), {
          message: 'the composer field against the keyboard'
        })
        .toBe('above')
    )
  })
}
