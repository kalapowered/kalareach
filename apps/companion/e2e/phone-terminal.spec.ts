/**
 * The terminal view of the session screen on a phone: what the program's screen shows and where.
 * Chromium and WebKit, with the stand-in host's terminal; waits are by condition, the focus is set
 * by script where a case needs it (a press does not give a button the focus in WebKit), and a place is
 * read after the layout and the frame the host returned have settled.
 */

import { platform } from 'node:os'

import { expect, test, type Page } from './page-errors'

import { androidWindow, bringAboveKeyboard, keyboard, expectKeyboardDown, settled } from './keyboard'
import { expectGivingWay, roomSums } from './layout'
import { screenshotPath } from './evidence'
import { LARGEST, SCREENS, TARGET, withSystemTextScale } from './phone-sizes'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** Opens the session on its terminal and waits for the program's first line. */
async function openTerminal(
  page: Page,
  width: number,
  height: number,
  /** What the stand-in host is told after the page has loaded and before the terminal's view opens. */
  beforeTerminal?: () => Promise<void>
): Promise<void> {
  await page.setViewportSize({ width, height })
  await page.goto(`/harness.html?surface=ios&session=${SESSION}`)
  await page.waitForFunction(() => window.krTestHost !== undefined)
  await beforeTerminal?.()
  // Every session opens on Chat: the terminal is one tap away.
  await page.getByRole('tab', { name: 'Terminal' }).click()
  await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
  await expect(page.getByTestId('mobile-terminal-line').first()).toBeVisible()
}

/**
 * Waits for the foot's decision about its room once the terminal's first line shows: the foot draws its row of agent
 * starts, or gives the row way, only after the view's own read of the launch surface has answered, and the grid is told
 * again and drawn again by the host after it. What the page shows is the view's read, and then the sizes told to the host,
 * the lines drawn and the row (drawn or not) standing still for ten frames, within 120 frames and 10 s of real time. A
 * tick of the timer is no frame: it only gives up.
 */
async function waitForTheFoot(page: Page): Promise<void> {
  const stood = await page.evaluate(
    async (bound) => {
      const view = () => window.krTestHost?.terminalViews.at(-1)
      const read = (): string =>
        [
          String(view()?.grids.length ?? 0),
          String(document.querySelectorAll('[data-testid="mobile-terminal-line"]').length),
          document.querySelector('[data-testid="launch-chips"]') === null ? 'no row' : 'row'
        ].join(',')
      const until = performance.now() + bound.ms
      const frameDrawn = (): Promise<boolean> =>
        new Promise<boolean>((resolve) => {
          const giveUp = setTimeout(
            () => {
              resolve(false)
            },
            Math.max(0, until - performance.now())
          )
          requestAnimationFrame(() => {
            clearTimeout(giveUp)
            resolve(true)
          })
        })
      let last = read()
      let still = 0
      for (let frame = 0; frame < bound.frames && performance.now() < until; frame += 1) {
        if (!(await frameDrawn())) return false
        const now = read()
        // Frames count only once the view has read the launch surface: before that the foot has decided nothing.
        still = now === last && (view()?.launchReads ?? 0) > 0 ? still + 1 : 0
        last = now
        if (still >= bound.still) return true
      }
      return false
    },
    { frames: 120, still: 10, ms: 10_000 }
  )
  expect(
    stood,
    'the view read the launch surface, and the sizes told to the host, the lines drawn and the foot’s row stood still for ten frames within 120 frames and 10 s'
  ).toBe(true)
}

/** Has the stand-in host's view publish its frame again with `cursor` in it. */
async function placeCursor(
  page: Page,
  cursor: { column: number; line: number; visible: boolean; style: number }
): Promise<void> {
  await page.evaluate((placed) => {
    window.krTestHost?.terminalViews.at(-1)?.show({ cursor: placed })
  }, cursor)
}

/** What a person sees of the cursor: its cell in the grid and whether it lies inside the surface and above the keyboard. */
function seeCursor(page: Page) {
  return page.evaluate(() => {
    const cursor = document.querySelector('[data-testid="terminal-cursor"]')
    const surface = document.querySelector('[data-testid="mobile-terminal"]')
    const grid = document.querySelector('.m-terminal-grid')
    const body = surface?.closest('.ms-body') ?? null
    if (cursor === null || surface === null || grid === null || body === null) return null
    const box = cursor.getBoundingClientRect()
    // What of the frame a person sees: the view's body clips the frame, so the frame's own box may reach past it.
    const whole = surface.getBoundingClientRect()
    const clip = body.getBoundingClientRect()
    const frame = {
      top: Math.max(whole.top, clip.top),
      bottom: Math.min(whole.bottom, clip.bottom),
      left: Math.max(whole.left, clip.left),
      right: Math.min(whole.right, clip.right)
    }
    const style = getComputedStyle(grid)
    const viewport = window.visualViewport
    const bottom = viewport === null ? window.innerHeight : viewport.offsetTop + viewport.height
    return {
      line: cursor.getAttribute('data-line'),
      column: cursor.getAttribute('data-column'),
      shape: cursor.getAttribute('data-shape'),
      width: box.width,
      height: box.height,
      // From the grid's first cell, in pixels.
      across: box.left - grid.getBoundingClientRect().left - parseFloat(style.paddingLeft),
      down: box.top - grid.getBoundingClientRect().top - parseFloat(style.paddingTop),
      inSurface: box.top >= frame.top - 0.5 && box.bottom <= frame.bottom + 0.5 && box.left >= frame.left - 0.5 && box.right <= frame.right + 0.5,
      aboveKeyboard: box.bottom <= bottom + 0.5
    }
  })
}

test.describe('the viewport notice in the terminal tray', () => {
  test.use({ hasTouch: true })
  const sentence = 'This view is shown a viewport because the terminal profile its client declared is not one this build has qualified.'

  test('leaves the tray behind on a Chat visit and keeps the unsent draft reachable', async ({ page }) => {
    await openTerminal(page, 390, 844)
    const more = page.getByRole('button', { name: 'More keys and options' })
    const terminal = page.getByRole('tab', { name: 'Terminal' })
    const draft = page.getByLabel('Message this session')
    await more.tap()
    await expect(more).toHaveAttribute('aria-expanded', 'true')
    await terminal.press('ArrowLeft')
    const chat = page.getByRole('tab', { name: 'Chat' })
    await expect(chat).toBeFocused()
    await expect(page.locator('.ms-tray')).toHaveCount(0)
    await draft.fill('Keep this draft')
    await chat.press('ArrowRight')
    await expect(page.getByTestId('mobile-terminal-line').first()).toBeVisible()
    await expect(terminal).toBeFocused()
    await expect(more).toHaveAttribute('aria-expanded', 'false')
    await expect(page.locator('.ms-tray')).toHaveCount(0)
    await expect(draft).toHaveValue('Keep this draft')
    await draft.tap({ trial: true })
    await page.evaluate(() => window.krTestHost?.terminalViews.at(-1)?.show(undefined, undefined, 'unavailable'))
    await more.tap()
    const note = page.getByTestId('terminal-place-note')
    await expect(note).toHaveAttribute('data-kind', 'unavailable')
    await expect(note).toHaveText('Your place could not be restored.')
    await expect(note).toBeInViewport()
    expect(await page.evaluate(() => window.krTestHost?.terminalViews.flatMap((view) => view.inputs))).toEqual([])
    expect(await page.evaluate(() => window.krTestHost?.submissions)).toBe(0)
  })

  test('returns focus to More after the notice and More open the tray in turn', async ({ page }) => {
    await openTerminal(page, 390, 844)
    const notice = page.getByTestId('terminal-presentation')
    await notice.press('Enter')
    await expect(page.getByTestId('terminal-presentation-whole')).toBeFocused()
    await page.keyboard.press('Escape')
    await expect(notice).toBeFocused()
    const more = page.getByRole('button', { name: 'More keys and options' })
    await more.tap()
    await expect(more).toHaveAttribute('aria-expanded', 'true')
    await page.getByTestId('tray-output').focus()
    await page.keyboard.press('Escape')
    await expect(more).toHaveAttribute('aria-expanded', 'false')
    await expect(more).toBeFocused()
  })

  for (const close of ['Escape', 'Back', 'More'] as const) {
    test(`returns to the notice after opening More first and closing with ${close}`, async ({ page }) => {
      await page.setViewportSize({ width: 390, height: 844 })
      await page.goto(`/harness.html?surface=android&session=${SESSION}`)
      await page.getByRole('tab', { name: 'Terminal' }).click()
      const more = page.getByRole('button', { name: 'More keys and options' })
      await more.press('Enter')
      await expect(more).toHaveAttribute('aria-expanded', 'true')
      const notice = page.getByTestId('terminal-presentation')
      await notice.press('Enter')
      await expect(page.getByTestId('terminal-presentation-whole')).toBeFocused()
      if (close === 'Escape') await page.keyboard.press('Escape')
      else if (close === 'Back') await page.evaluate(() => window.krTestHost?.pressBack())
      else await more.tap()
      await expect(notice).toHaveAttribute('aria-expanded', 'false')
      await expect(notice).toBeFocused()
    })
  }

  test('the entire Output button clears the tray grip above the keyboard at 320x480', async ({ page, browserName }) => {
    const surface = browserName === 'webkit' ? 'ios' : 'android'
    await page.emulateMedia({ reducedMotion: 'reduce' })
    await withSystemTextScale(page, LARGEST)
    await page.setViewportSize({ width: 320, height: 480 })
    await page.goto(`/harness.html?surface=${surface}&session=${SESSION}`)
    if (surface === 'ios') await page.evaluate(() => document.documentElement.style.setProperty('--safe-bottom', '34px'))
    await page.getByRole('tab', { name: 'Terminal' }).tap()
    await takeControl(page)
    const field = page.getByLabel('Type to the program')
    await field.focus()
    if (surface === 'android') await androidWindow(page, 480 - 260, true)
    else await keyboard(page, 260)
    await expect(page.locator('.m-session[data-keyboard]')).toHaveAttribute('data-typing', 'program')
    await expect(field).toBeFocused()
    const more = page.getByRole('button', { name: 'More keys and options' })
    await more.tap()
    await expect(more).toHaveAttribute('aria-expanded', 'true')
    const tray = page.locator('.ms-tray')
    const output = tray.getByRole('button', { name: 'Output', exact: true })
    await expect(output).toBeEnabled()

    // Scroll the tray itself. A locator action on Output could reposition the button.
    const wheel = await tray.evaluate(async (node) => {
      await document.fonts.ready
      const box = node.getBoundingClientRect()
      const grip = node.querySelector('.ms-tray-grab')!.getBoundingClientRect()
      return {
        x: box.left + parseFloat(getComputedStyle(node).paddingLeft) / 2,
        y: (grip.bottom + box.bottom) / 2,
        distance: node.scrollHeight
      }
    })
    await page.mouse.move(wheel.x, wheel.y)
    await page.mouse.wheel(0, wheel.distance)
    await expect.poll(() => tray.evaluate(node => node.scrollTop)).toBeGreaterThan(0)
    await settled(page)
    const area = await output.evaluate((button) => {
      const panel = button.closest('.ms-tray')!
      const grip = panel.querySelector('.ms-tray-grab')!.getBoundingClientRect()
      const viewport = window.visualViewport!
      const bottom = Math.min(
        viewport.offsetTop + viewport.height,
        panel.getBoundingClientRect().bottom - parseFloat(getComputedStyle(panel).borderBottomWidth)
      )
      const box = button.getBoundingClientRect()
      const words = document.createRange()
      words.selectNodeContents(button)
      const fits = (r: DOMRect) => r.top >= grip.bottom && r.bottom <= bottom
      const hit = (y: number) => button.contains(document.elementFromPoint(box.left + box.width / 2, y))
      return {
        height: box.height,
        width: box.width,
        clear: fits(box) && fits(words.getBoundingClientRect()),
        reachable: hit(box.top + 1) && hit(box.bottom - 1)
      }
    })
    expect(Math.min(area.height, area.width)).toBeGreaterThanOrEqual(TARGET[surface])
    expect(area, 'Output and its label fit below the grip at the end of the tray').toMatchObject({
      clear: true,
      reachable: true
    })
    await expect(field).toBeFocused()
    expect(await programInputs(page)).toEqual([])
  })

  test('a tap keeps the program field focused with its keyboard up', async ({ page }) => {
    await page.emulateMedia({ reducedMotion: 'reduce' })
    await openTerminal(page, 390, 844)
    await takeControl(page)
    const program = page.getByLabel('Type to the program')
    await program.focus()
    await keyboard(page, 260)
    const notice = page.getByTestId('terminal-presentation')
    await notice.tap()
    await expect(page.getByTestId('terminal-presentation-whole')).toHaveText(sentence)
    await expect(program).toBeFocused()
    await expect(page.getByTestId('tray-hide-keyboard')).toBeAttached()
    await page.keyboard.press('Escape')
    await expect(notice).toHaveAttribute('aria-expanded', 'false')
    await expect(program).toBeFocused()
    await afterTasks(page)
    expect(await programInputs(page)).toEqual([])
  })

  test('Android Back closes the tray after the keyboard drops and keeps the program field focused', async ({ page }) => {
    await page.setViewportSize({ width: 320, height: 568 })
    await page.goto(`/harness.html?surface=android&session=${SESSION}`)
    await page.getByRole('tab', { name: 'Terminal' }).tap()
    await takeControl(page)
    const field = page.getByLabel('Type to the program')
    await field.focus()
    await androidWindow(page, 308, true)
    await expect(page.locator('.m-session')).toHaveAttribute('data-typing', 'program')
    const notice = page.getByTestId('terminal-presentation')
    await notice.tap()
    await expect(page.getByTestId('tray-hide-keyboard')).toBeAttached()
    await expect(field).toBeFocused()

    // Android handles the first press in the keyboard. Only the next press reaches the page.
    await androidWindow(page, 568, false)
    await expect(page.getByTestId('tray-hide-keyboard')).toHaveCount(0)
    await expect(notice).toHaveAttribute('aria-expanded', 'true')
    await expect(field).toBeFocused()
    await page.evaluate(() => window.krTestHost?.pressBack())
    await expect(notice).toHaveAttribute('aria-expanded', 'false')
    await expect(field).toBeFocused()
    await afterTasks(page)
    expect(await inputs(page)).toEqual(['take'])
    expect(await page.evaluate(() => window.krTestHost?.appLeft.count)).toBe(0)
  })

  for (const surface of ['ios', 'android'] as const) {
    for (const [size, scale] of [['default', 1], ['largest', LARGEST]] as const) {
      test(`both edges of the statement open the tray above the keyboard on ${surface} at ${size} text`, async ({ page }) => {
        await withSystemTextScale(page, scale)
        await page.setViewportSize({ width: 320, height: 568 })
        await page.goto(`/harness.html?surface=${surface}&session=${SESSION}`)
        await page.getByRole('tab', { name: 'Terminal' }).tap()
        await takeControl(page)
        const field = page.getByLabel('Type to the program')
        await field.focus()
        if (surface === 'android') await androidWindow(page, 308, true)
        else await keyboard(page, 260)
        await expect(page.locator('.m-session')).toHaveAttribute('data-typing', 'program')
        const notice = page.getByTestId('terminal-presentation')
        for (const edge of ['top', 'bottom']) {
          await waitForTheFoot(page)
          const area = await notice.evaluate((node) => {
            const box = node.getBoundingClientRect()
            const screen = document.querySelector('[data-testid="mobile-terminal"]')?.getBoundingClientRect()
            const keys = document.querySelector('.ms-keyrow')?.getBoundingClientRect()
            if (!screen || !keys) throw new Error('Missing terminal or keys')
            return { top: box.top, bottom: box.bottom, x: box.left + box.width / 2, screen: screen.bottom, keys: keys.top }
          })
          expect(area.bottom - area.top).toBeGreaterThanOrEqual(TARGET[surface])
          expect(area.screen).toBeLessThanOrEqual(area.top)
          expect(area.bottom).toBeLessThanOrEqual(area.keys)
          await page.touchscreen.tap(area.x, edge === 'top' ? area.top + 1 : area.bottom - 1)
          await expect(notice).toHaveAttribute('aria-expanded', 'true')
          await expect(page.getByTestId('terminal-presentation-whole')).toHaveText(sentence)
          await expect(field).toBeFocused()
          await page.keyboard.press('Escape')
          await expect(notice).toHaveAttribute('aria-expanded', 'false')
          await expect(field).toBeFocused()
        }
        expect(await inputs(page)).toEqual(['take'])
      })
    }
  }

  for (const [screen, scale] of [[SCREENS[0], 1], [SCREENS[1], LARGEST]] as const) {
    for (const action of ['tap', 'Enter'] as const) {
      test(`shows the reason after ${action} at ${screen.name}`, async ({ page, browserName }) => {
        const surface = browserName === 'webkit' ? 'ios' : 'android'
        await page.emulateMedia({ reducedMotion: action === 'Enter' ? 'reduce' : 'no-preference' })
        await page.addInitScript((dark) => {
          window.kalareachSettings = { colour_mode: dark ? 'dark' : 'light' }
        }, browserName === 'webkit')
        await withSystemTextScale(page, scale)
        await page.setViewportSize({ width: screen.width, height: screen.height })
        await page.goto(`/harness.html?surface=${surface}&session=${SESSION}`)
        await page.getByRole('tab', { name: 'Terminal' }).click()
        await waitForTheFoot(page)
        const notice = page.getByRole('button', { name: `Compatibility. ${sentence} Show all of it.`, exact: true })
        if (action === 'tap') await notice.tap()
        else await notice.press('Enter')
        await expect(notice).toHaveAttribute('aria-expanded', 'true')
        const whole = page.getByTestId('terminal-presentation-whole')
        await expect(whole).toHaveText(sentence)
        const edges = () => whole.evaluate(async (node) => {
          const tray = node.closest('.ms-tray')
          const grip = tray?.querySelector('.ms-tray-grab')
          if (!tray || !grip) throw new Error('Missing tray or grip')
          await Promise.all(tray.getAnimations().map((animation) => animation.finished))
          const range = document.createRange()
          range.selectNodeContents(node)
          const lines = Array.from(range.getClientRects()).filter((box) => box.width > 0)
          const first = lines[0]
          const last = lines.at(-1)
          if (!first || !last) throw new Error('Missing notice text')
          const box = tray.getBoundingClientRect()
          const handle = grip.getBoundingClientRect()
          const top = Math.max(0, handle.bottom)
          const mode = node.previousElementSibling?.getBoundingClientRect()
          if (!mode) throw new Error('Missing terminal mode')
          const bottom = Math.min(window.innerHeight, box.bottom - tray.clientTop)
          return {
            noFragments: handle.top <= box.top + tray.clientTop + 0.5 && (mode.bottom <= top + 0.5 || mode.top >= top - 0.5),
            first: first.top >= top - 0.5 && first.bottom <= bottom + 0.5,
            last: last.top >= top - 0.5 && last.bottom <= bottom + 0.5,
            across: lines.every((line) => line.left >= Math.max(0, box.left) - 0.5 && line.right <= Math.min(innerWidth, box.right) + 0.5),
            top, bottom, start: first.top, end: last.bottom
          }
        })
        const opening = await edges()
        await page.screenshot({ path: screenshotPath(`viewport-${surface}-${String(screen.width)}-${action}`) })
        expect(opening.first, JSON.stringify(opening)).toBe(true)
        expect(opening.across).toBe(true)
        expect(opening.noFragments, JSON.stringify(opening)).toBe(true)
        if (action === 'Enter') {
          await expect(whole).toBeFocused()
          await expect(whole).toHaveCSS('outline-style', 'solid')
          expect(await whole.evaluate((node) => node.getClientRects().length)).toBe(1)
        } else {
          await expect(whole).not.toBeFocused()
        }
        if (!opening.last) {
          if (action === 'Enter') await page.keyboard.press('End')
          else {
            await page.locator('.ms-tray').hover()
            await page.mouse.wheel(0, 1000)
          }
          await expect.poll(async () => (await edges()).last).toBe(true)
          await page.screenshot({ path: screenshotPath(`viewport-end-${surface}-${String(screen.width)}-${action}`) })
        }
        await page.keyboard.press('Escape')
        await expect(notice).toHaveAttribute('aria-expanded', 'false')
        await expect(whole).toHaveCount(0)
        if (action === 'Enter') await expect(notice).toBeFocused()
        expect(await page.evaluate(() => window.krTestHost?.terminalViews.flatMap((view) => view.inputs))).toEqual([])
      })
    }
  }
})

test.describe('the cursor', () => {
  test('is drawn on the cell the frame names, in the frame’s own shape', async ({ page }) => {
    await openTerminal(page, 390, 844)
    await placeCursor(page, { column: 3, line: 1, visible: true, style: 3 })
    const cursor = page.getByTestId('terminal-cursor')
    await expect(cursor).toHaveCount(1)
    await expect(cursor).toHaveAttribute('data-shape', 'underline')
    const seen = await seeCursor(page)
    expect(seen?.line).toBe('1')
    expect(seen?.column).toBe('3')
    // Three columns across and one line down, of the cell the grid is measured in.
    const cell = await page.evaluate(() => {
      const grid = document.querySelector('.m-terminal-grid')
      const probe = grid?.firstElementChild
      const pitch = grid === null ? 0 : parseFloat(getComputedStyle(grid).lineHeight)
      return { width: (probe?.getBoundingClientRect().width ?? 0) / 10, pitch }
    })
    expect(Math.abs((seen?.across ?? 0) - 3 * cell.width)).toBeLessThan(1)
    expect(Math.abs((seen?.down ?? 0) - cell.pitch)).toBeLessThan(1)
    expect(Math.abs((seen?.height ?? 0) - cell.pitch)).toBeLessThan(1)
    await placeCursor(page, { column: 3, line: 1, visible: true, style: 5 })
    await expect(cursor).toHaveAttribute('data-shape', 'bar')
    await placeCursor(page, { column: 3, line: 1, visible: true, style: 1 })
    await expect(cursor).toHaveAttribute('data-shape', 'block')
  })

  test('is not drawn where the frame hides it or places it outside its window', async ({ page }) => {
    await openTerminal(page, 390, 844)
    await placeCursor(page, { column: 3, line: 1, visible: true, style: 1 })
    await expect(page.getByTestId('terminal-cursor')).toHaveCount(1)
    await placeCursor(page, { column: 3, line: 1, visible: false, style: 1 })
    await expect(page.getByTestId('terminal-cursor')).toHaveCount(0)
    await placeCursor(page, { column: 3, line: 500, visible: true, style: 1 })
    await expect(page.getByTestId('terminal-cursor')).toHaveCount(0)
    await placeCursor(page, { column: 500, line: 1, visible: true, style: 1 })
    await expect(page.getByTestId('terminal-cursor')).toHaveCount(0)
  })

  for (const screen of SCREENS) {
    test(`stays in view above a keyboard and when the phone is turned, ${screen.name}`, async ({ page }) => {
      await openTerminal(page, screen.width, screen.height)
      await placeCursor(page, { column: 2, line: 1, visible: true, style: 1 })
      await expect.poll(() => seeCursor(page).then((seen) => seen?.inSurface), { message: 'the cursor lies in the surface' }).toBe(true)

      // A keyboard stands only for a text field: the program's field has the focus once the person has taken control.
      await page.getByRole('switch', { name: 'Take control' }).click()
      await expect(page.getByRole('switch', { name: 'Take control', checked: true })).toBeVisible()
      await page.getByLabel('Type to the program').focus()
      await expect(page.getByLabel('Type to the program')).toBeFocused()
      await keyboard(page, 260)
      await expect
        .poll(() => seeCursor(page).then((seen) => (seen === null ? null : seen.inSurface && seen.aboveKeyboard)), {
          message: 'the cursor lies in the surface above the keyboard'
        })
        .toBe(true)
      await keyboard(page, 0)
      await expectKeyboardDown(page, 'the keyboard goes')

      // The phone on its side: the room under the switch row and above the foot can be the terminal's floor of one
      // row, whose window holds line 0 only, and the host draws a cursor only where its window holds the line.
      await page.setViewportSize({ width: screen.height, height: screen.width })
      await placeCursor(page, { column: 2, line: 0, visible: true, style: 1 })
      await expect.poll(() => seeCursor(page).then((seen) => seen?.inSurface), { message: 'the cursor lies in the surface on its side' }).toBe(true)
    })
  }

  test('follows a change of text size that leaves the surface as it was: the grid told to the host and the cursor’s cell', async ({
    page
  }) => {
    await openTerminal(page, 390, 844)
    await placeCursor(page, { column: 3, line: 1, visible: true, style: 1 })
    await expect(page.getByTestId('terminal-cursor')).toHaveCount(1)
    // The surface is held at the size it has, so that only the text changes: a surface that was resized would
    // tell the host its grid whatever the text did.
    await page.evaluate(() => {
      const surface = document.querySelector<HTMLElement>('[data-testid="mobile-terminal"]')
      if (surface === null) return
      const box = surface.getBoundingClientRect()
      surface.style.flex = 'none'
      surface.style.width = `${String(box.width)}px`
      surface.style.height = `${String(box.height)}px`
    })
    /** The grid that the surface and the text give, the grid that the host was last told, and the surface's own size. */
    const readGrid = () =>
      page.evaluate(() => {
        const surface = document.querySelector<HTMLElement>('[data-testid="mobile-terminal"]')
        const grid = document.querySelector<HTMLElement>('.m-terminal-grid')
        const probe = grid?.firstElementChild
        const told = window.krTestHost?.terminalViews.at(-1)?.grids.at(-1)
        if (!surface || !grid || !probe || told === undefined) return null
        const style = getComputedStyle(grid)
        const cell = probe.getBoundingClientRect().width / 10
        const across = surface.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight)
        const down = surface.clientHeight - parseFloat(style.paddingTop) - parseFloat(style.paddingBottom)
        return {
          fits: { columns: Math.floor(across / cell), rows: Math.floor(down / parseFloat(style.lineHeight)) },
          told: { columns: told.columns, rows: told.rows },
          room: { width: surface.clientWidth, height: surface.clientHeight }
        }
      })
    await expect.poll(() => readGrid().then((seen) => seen !== null && seen.told.columns === seen.fits.columns)).toBe(true)
    const before = await readGrid()
    expect(before).not.toBeNull()

    await page.evaluate(() => {
      document.documentElement.style.setProperty('--text-scale', '1.5')
    })
    const after = await readGrid()
    expect(after?.room, 'the surface is as it was').toEqual(before?.room)
    expect(after?.fits.columns ?? 1000, 'the text did grow').toBeLessThan(before?.fits.columns ?? 0)
    await expect
      .poll(() => readGrid().then((seen) => (seen === null ? null : seen.told)), { message: 'the grid told to the host after the text grew' })
      .toEqual(after?.fits)

    // The cursor is on the cell of the new text: three columns across and one line down.
    await expect
      .poll(async () => {
        const seen = await seeCursor(page)
        const cell = await page.evaluate(() => {
          const grid = document.querySelector('.m-terminal-grid')
          const probe = grid?.firstElementChild
          return { width: (probe?.getBoundingClientRect().width ?? 0) / 10, pitch: grid === null ? 0 : parseFloat(getComputedStyle(grid).lineHeight) }
        })
        return seen !== null && Math.abs(seen.across - 3 * cell.width) < 1 && Math.abs(seen.down - cell.pitch) < 1 && Math.abs(seen.height - cell.pitch) < 1
      })
      .toBe(true)
  })
})

/** How many inputs the stand-in host's view has been sent, and what kind each one is. */
function inputs(page: Page): Promise<string[]> {
  return page.evaluate(() => (window.krTestHost?.terminalViews.at(-1)?.inputs ?? []).slice(0, 200).map((input) => input.kind))
}

/**
 * What the program has been sent: the host's log also holds the requests for control and for its return, which
 * are not the program's input and which a view in the states asking, refused and revoked has made.
 */
async function programInputs(page: Page): Promise<string[]> {
  return (await inputs(page)).filter((kind) => kind !== 'take' && kind !== 'release')
}

/** Lets the page run the tasks that follow an event: a send one task later is in the host's log by then. */
function afterTasks(page: Page): Promise<void> {
  return page.evaluate(
    () =>
      new Promise<void>((done) => {
        setTimeout(() => {
          setTimeout(done, 0)
        }, 0)
      })
  )
}

/** Waits for `count` frames of the page (at most 10), so that a change that comes late shows. */
function nextFrames(page: Page, count: number): Promise<void> {
  return page.evaluate(
    (frames) =>
      new Promise<void>((done) => {
        let left = Math.min(Math.max(frames, 1), 10)
        const step = () => {
          left -= 1
          if (left <= 0) done()
          else requestAnimationFrame(step)
        }
        requestAnimationFrame(step)
      }),
    count
  )
}

/** Takes control through the switch, as a person does, and waits until the host has granted it. */
async function takeControl(page: Page): Promise<void> {
  await page.getByRole('switch', { name: 'Take control' }).click()
  await expect(page.getByRole('switch', { name: 'Take control', checked: true })).toBeVisible()
}

test.describe('what reaches the program', () => {
  // A mutant that lets one input through without control puts one input in the stand-in's log, and each
  // case reads that log with a bound of 200 entries.
  for (const state of ['watched', 'asking', 'refused', 'revoked', 'ended'] as const) {
    test(`nothing is sent without control, by a key of the row or of the tray, ${state}`, async ({ page }) => {
      await openTerminal(page, 390, 844)
      if (state === 'asking' || state === 'refused') {
        // The stand-in holds the take of the views opened after this, so the view that the conversation's tab and the
        // terminal's tab open again waits for the host's answer.
        await page.getByRole('tab', { name: 'Chat' }).click()
        await page.evaluate(() => {
          window.krTestHost?.holdTerminalControl()
        })
        await page.getByRole('tab', { name: 'Terminal' }).click()
        await expect(page.getByTestId('mobile-terminal-line').first()).toBeVisible()
        await page.getByRole('switch', { name: 'Take control' }).click()
        await expect(page.getByRole('switch', { name: 'Take control' })).toHaveAttribute('aria-busy', 'true')
        if (state === 'refused') {
          await page.evaluate(() => {
            window.krTestHost?.terminalViews.at(-1)?.refuseControl('Another person holds the control.')
          })
          await expect(page.getByRole('switch', { name: 'Take control', checked: false })).not.toHaveAttribute('aria-busy', 'true')
        }
      }
      if (state === 'revoked') {
        await takeControl(page)
        await page.evaluate(() => {
          window.krTestHost?.terminalViews.at(-1)?.loseControl()
        })
        await expect(page.getByRole('switch', { name: 'Take control', checked: false })).toBeVisible()
      }
      if (state === 'ended') {
        await page.evaluate(() => {
          window.krTestHost?.terminalViews.at(-1)?.end('The session ended.')
        })
        await expect(page.getByText('Terminal not attached', { exact: true })).toBeVisible()
      }
      const before = await programInputs(page)
      expect(before.length, 'what the program had been sent before any press').toBe(0)
      if (state !== 'ended') await page.getByRole('button', { name: 'More keys and options' }).click()
      const keys = page.locator('.ms-key:not(.ms-key-more)')
      const count = Math.min(await keys.count(), 30)
      expect(count, 'the keys that are drawn').toBeGreaterThan(0)
      for (let each = 0; each < count; each += 1) {
        const key = keys.nth(each)
        await expect(key).toBeDisabled()
        await key.dispatchEvent('click')
      }
      await afterTasks(page)
      expect((await programInputs(page)).length, 'what the program was sent by the keys').toBe(0)
    })
  }

  test('nothing is sent by a press whose control ends before its release', async ({ page }) => {
    await openTerminal(page, 390, 844)
    await takeControl(page)
    const key = page.getByRole('button', { name: 'Escape' })
    const box = await key.boundingBox()
    expect(box).not.toBeNull()
    await page.mouse.move((box?.x ?? 0) + (box?.width ?? 0) / 2, (box?.y ?? 0) + (box?.height ?? 0) / 2)
    await page.mouse.down()
    await page.evaluate(() => {
      window.krTestHost?.terminalViews.at(-1)?.loseControl()
    })
    await expect(page.getByRole('switch', { name: 'Take control', checked: false })).toBeVisible()
    await page.mouse.up()
    await afterTasks(page)
    expect((await inputs(page)).filter((kind) => kind === 'key').length, 'the keys the host was sent').toBe(0)
  })

  test('no tap, no focus change and no change of layout asks for control', async ({ page }) => {
    await openTerminal(page, 390, 844)
    const asked = () =>
      page.evaluate(() => window.krTestHost?.terminalViews.at(-1)?.control.state ?? 'no view')
    expect(await asked()).toBe('watching')
    const surface = page.getByTestId('mobile-terminal')
    await surface.click()
    await page.getByRole('button', { name: 'Escape' }).focus()
    await page.getByRole('button', { name: 'More keys and options' }).click()
    await page.keyboard.press('Escape')
    await page.setViewportSize({ width: 844, height: 390 })
    await page.setViewportSize({ width: 390, height: 844 })
    await afterTasks(page)
    expect(await asked(), 'what the view says of control after taps, a focus change and two turns').toBe('watching')
  })

  test('a one-finger drag with control still turns the program’s wheel', async ({ page }) => {
    await openTerminal(page, 390, 844)
    await takeControl(page)
    const box = await page.getByTestId('mobile-terminal').boundingBox()
    expect(box).not.toBeNull()
    const x = (box?.x ?? 0) + (box?.width ?? 0) / 2
    const top = (box?.y ?? 0) + 60
    await page.mouse.move(x, top)
    await page.mouse.down()
    for (let step = 1; step <= 6; step += 1) await page.mouse.move(x, top + step * 30)
    await page.mouse.up()
    await expect.poll(() => inputs(page).then((kinds) => kinds.filter((kind) => kind === 'wheel').length)).toBeGreaterThan(0)
  })

  test('a composition that ends and is left in one task sends nothing, and one that ends in the field sends once', async ({
    page
  }) => {
    await openTerminal(page, 390, 844)
    await takeControl(page)
    const field = page.getByLabel('Type to the program')
    await field.focus()
    await expect(field).toBeFocused()
    // The end of a composition, then the blur, in one task: nothing is sent.
    await field.evaluate((node) => {
      node.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true, data: '' }))
      node.dispatchEvent(new CompositionEvent('compositionend', { bubbles: true, data: 'left' }))
      ;(node as HTMLElement).blur()
    })
    await afterTasks(page)
    expect((await inputs(page)).filter((kind) => kind === 'text').length, 'text sent for a composition that was left').toBe(0)
    // A composition that ends in the field that has the focus: sent once.
    await field.focus()
    await expect(field).toBeFocused()
    await field.evaluate((node) => {
      node.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true, data: '' }))
      node.dispatchEvent(new CompositionEvent('compositionend', { bubbles: true, data: 'kept' }))
    })
    await expect.poll(() => inputs(page).then((kinds) => kinds.filter((kind) => kind === 'text').length)).toBe(1)
  })

  test('the size told to the host is the size that fits the room, and the lines drawn are not more than it', async ({
    page
  }) => {
    await openTerminal(page, 320, 568)
    // The stand-in host's main screen has 8 rows: the window of the size told holds the lesser of the two, and the frame
    // the host returns for it has that many lines, so a page that draws fewer has dropped some of what it was sent.
    const screenRows = 8
    const read = () =>
      page.evaluate((rowsOfScreen) => {
        const surface = document.querySelector<HTMLElement>('[data-testid="mobile-terminal"]')
        const grid = document.querySelector<HTMLElement>('.m-terminal-grid')
        const told = window.krTestHost?.terminalViews.at(-1)?.grids.at(-1)
        if (surface === null || grid === null || told === undefined) return null
        const style = getComputedStyle(grid)
        const pitch = parseFloat(style.lineHeight)
        const padding = parseFloat(style.paddingTop) + parseFloat(style.paddingBottom)
        const room = surface.clientHeight
        const takes = (rows: number): number => rows * pitch + padding
        return {
          fits: takes(told.rows) <= room + 1 && takes(told.rows + 1) > room,
          told: told.rows,
          expected: Math.min(told.rows, rowsOfScreen),
          drawn: document.querySelectorAll('[data-testid="mobile-terminal-line"]').length
        }
      }, screenRows)
    await expect.poll(() => read().then((seen) => seen?.fits)).toBe(true)
    // The frame for the size told is the one that is drawn, whole: not fewer lines than it holds, and not more than the size told.
    await expect
      .poll(() => read().then((seen) => (seen === null ? null : seen.drawn - seen.expected)), {
        message: 'the lines drawn, less the lines the frame for the size told holds'
      })
      .toBe(0)
    const seen = await read()
    expect(seen?.told ?? 0, 'the rows told').toBeGreaterThan(0)
    expect(seen?.drawn ?? -1, 'the lines drawn against the rows told and the screen').toBe(seen?.expected ?? -2)
  })
})

test.describe('a finger’s tap on the program’s screen, with control', () => {
  test.use({ hasTouch: true })

  for (const surface of ['ios', 'android'] as const) {
    test('reports only the settled grid when a terminal tap raises the keyboard on ' + surface, async ({ page }) => {
      await page.setViewportSize({ width: 390, height: 844 })
      await page.goto('/harness.html?surface=' + surface + '&session=' + SESSION)
      await page.getByRole('tab', { name: 'Terminal' }).tap()
      const take = page.getByRole('switch', { name: 'Take control', exact: true })
      await take.tap()
      await expect(take).toBeChecked()
      const field = page.getByLabel('Type to the program')
      await field.evaluate(node => (node as HTMLElement).blur())
      await keyboard(page, 312)
      await expect(page.locator('.m-session')).not.toHaveAttribute('data-keyboard', '')
      await page.evaluate(async () => { await document.fonts.ready })
      await waitForTheFoot(page)
      const grids = () => page.evaluate(() => window.krTestHost?.terminalViews[0].grids ?? [])
      const before = await grids()
      const initial = before.at(-1)
      if (!initial) throw new Error('Missing initial grid')

      await page.getByTestId('mobile-terminal').tap()
      await expect(field).toBeFocused()
      await expect(page.locator('.m-session')).toHaveAttribute('data-typing', 'program')
      await waitForTheFoot(page)
      const changes = (await grids()).slice(before.length)
      const last = changes.at(-1)
      if (!last) throw new Error('The keyboard did not resize the terminal')
      expect(last.columns).toBe(initial.columns)
      expect(last.rows).toBeLessThan(initial.rows)
      const rows = await page.getByTestId('mobile-terminal').evaluate(node => {
        const grid = node.querySelector('.m-terminal-grid')
        if (!grid) throw new Error('Missing terminal grid')
        const style = getComputedStyle(grid)
        const padding = parseFloat(style.paddingTop) + parseFloat(style.paddingBottom)
        return Math.floor((node.clientHeight - padding) / parseFloat(style.lineHeight))
      })
      expect(last.rows).toBe(rows)
      await expect(page.getByTestId('mobile-terminal-line')).toHaveCount(Math.min(8, rows))
      expect(await inputs(page)).toEqual(['take'])
      // A second resize can hide a transient grid before the next frame. Check the entire history.
      expect(changes, 'intermediate terminal grids').toEqual([last])
    })
  }

  test('a completed terminal touch cancels its compatibility mouse events before the keyboard moves the page', async ({ page }) => {
    await withSystemTextScale(page, LARGEST)
    await openTerminal(page, 402, 874)
    const surface = page.getByTestId('mobile-terminal')
    const take = page.getByRole('switch', { name: 'Take control', exact: true })
    const field = page.getByLabel('Type to the program')
    const composer = page.getByLabel('Message this session')
    const events = await page.evaluateHandle(() => {
      const ends: boolean[] = []
      const mouse: string[] = []
      let terminal = false
      window.addEventListener('pointerdown', (e) => {
        terminal = e.target instanceof Element && e.target.closest('[data-testid="mobile-terminal"]') !== null
      }, true)
      window.addEventListener('touchend', (e) => {
        if (terminal && e.isTrusted) ends.push(e.defaultPrevented)
      })
      for (const name of ['mousedown', 'mouseup', 'click']) {
        window.addEventListener(name, (e) => {
          if (terminal && e.isTrusted) mouse.push(name)
        }, true)
      }
      return { ends, mouse }
    })
    const focusProgram = async () => {
      await take.tap()
      await expect(take).toBeChecked()
      await surface.tap()
      await afterTasks(page)
      await expect(field).toBeFocused()
      await expect(composer).not.toBeFocused()
    }
    await focusProgram()
    await page.getByRole('tab', { name: 'Chat' }).tap()
    await expect(field).toHaveCount(0)
    await page.getByRole('tab', { name: 'Terminal' }).tap()
    await expect(take).toBeEnabled()
    await expect(take).not.toBeChecked()
    await focusProgram()
    expect(await events.evaluate((e) => e.ends)).toEqual([true, true])
    expect(await events.evaluate((e) => e.mouse)).toEqual([])
    await page.keyboard.press('x')
    await composer.tap()
    await expect(composer).toBeFocused()
    await page.keyboard.press('a')
    await expect(composer).toHaveValue('a')
    await take.tap()
    await expect(take).not.toBeChecked()
    await expect.poll(() => page.evaluate(() => window.krTestHost?.terminalViews.map((view) =>
      view.inputs.map((i) => i.kind === 'key' ? [i.key, i.event] : i.kind)
    ))).toEqual([['take'], ['take', ['x', 'press'], ['x', 'release'], 'release']])
  })

  // A touch's tap sends its `mousedown` after the `pointerup`: where that press is left alone the focus goes to
  // the pane and the keyboard goes down again, so the tap that raised it would lower it.
  test('raises the program’s keyboard and a second tap lowers it, sending nothing', async ({ page }) => {
    await openTerminal(page, 390, 844)
    await takeControl(page)
    const field = page.getByLabel('Type to the program')
    await field.evaluate((node) => {
      ;(node as HTMLElement).blur()
    })
    const box = await page.getByTestId('mobile-terminal').boundingBox()
    expect(box).not.toBeNull()
    const x = (box?.x ?? 0) + (box?.width ?? 0) / 2
    const y = (box?.y ?? 0) + 60
    // What the page saw of the tap, in order, so that a field that is not focused is read against it.
    await page.evaluate(() => {
      const seen: string[] = []
      ;(window as unknown as { tapEvents: string[] }).tapEvents = seen
      const name = (node: EventTarget | null): string =>
        node instanceof Element ? `${node.tagName.toLowerCase()}${node.className === '' ? '' : `.${String(node.className).split(' ')[0]}`}` : 'none'
      for (const type of ['pointerdown', 'pointerup', 'pointercancel', 'lostpointercapture', 'mousedown', 'mouseup', 'click', 'focusin', 'focusout']) {
        document.addEventListener(type, (event) => seen.push(`${type} ${name(event.target)}${event.defaultPrevented ? ' prevented' : ''}`))
      }
    })
    await page.touchscreen.tap(x, y)
    await afterTasks(page)
    const events = await page.evaluate(() => (window as unknown as { tapEvents: string[] }).tapEvents.join(', '))
    await expect(field, `the field after one tap; the page saw: ${events}`).toBeFocused()
    await page.touchscreen.tap(x, y)
    await afterTasks(page)
    await expect(field, 'the field after a second tap').not.toBeFocused()
    expect(await programInputs(page), 'what the program was sent by two taps').toEqual([])
  })

  for (const key of ['Space', 'Enter']) {
    test(`a cancelled terminal touch leaves More focused after ${key}`, async ({ page }) => {
      await openTerminal(page, 390, 844)
      await takeControl(page)
      const more = page.getByRole('button', { name: 'More keys and options' })
      await page.getByTestId('mobile-terminal').tap()
      await more.focus()
      await page.keyboard.press(key)
      await expect(more).toHaveAttribute('aria-expanded', 'true')
      await expect(more).toBeFocused()
      await page.keyboard.press('Escape')
      await expect(more).toHaveAttribute('aria-expanded', 'false')
      await expect(more).toBeFocused()
      expect(await inputs(page)).toEqual(['take'])
    })
  }

  test('a tap on conversation text still dismisses the keyboard after a terminal tap', async ({ page }) => {
    await openTerminal(page, 390, 844)
    await takeControl(page)
    await page.getByTestId('mobile-terminal').tap()
    await expect(page.getByLabel('Type to the program')).toBeFocused()
    await page.getByRole('tab', { name: 'Chat' }).tap()
    const field = page.getByLabel('Message this session')
    await field.tap()
    await expect(field).toBeFocused()
    const words = page.getByText('Looking into why the reconnect test is flaky.')
    const seen = await words.evaluateHandle((node) => {
      const taps: boolean[] = []
      window.addEventListener('touchend', (event) => {
        if (event.target instanceof Node && node.contains(event.target)) taps.push(event.isTrusted && !event.defaultPrevented)
      })
      return taps
    })
    await words.tap()
    await expect(field).not.toBeFocused()
    expect(await seen.jsonValue()).toEqual([true])
    expect(await programInputs(page)).toEqual([])
  })
})

test.describe("the composer's short form in the terminal view", () => {
  test('stands above the keys with the draft of the conversation, and opens into its whole form', async ({ page }) => {
    await openTerminal(page, 390, 844)
    const field = page.getByLabel('Message this session')
    await expect(field).toHaveCount(1)
    const places = () =>
      page.evaluate(() => {
        const box = (selector: string) => document.querySelector(selector)?.getBoundingClientRect() ?? null
        return { field: box('.ms-compose textarea'), keys: box('.ms-keyrow'), terminal: box('[data-testid="mobile-terminal"]') }
      })
    const placed = await places()
    expect(placed.field !== null && placed.keys !== null && placed.terminal !== null).toBe(true)
    expect((placed.field?.bottom ?? 1e6) <= (placed.keys?.top ?? 0) + 1, 'the field stands above the keys').toBe(true)
    expect((placed.terminal?.bottom ?? 1e6) <= (placed.field?.top ?? 0) + 1, 'the terminal stands above the field').toBe(true)
    // One line in its short form, whatever the draft holds.
    await field.fill('one\ntwo\nthree')
    await expect(page.locator('.m-session')).toHaveAttribute('data-composer', 'line')
    const oneLine = await field.evaluate((node) => node.getBoundingClientRect().height)
    // The same draft is on the conversation.
    await page.getByRole('tab', { name: 'Chat' }).click()
    await expect(page.getByLabel('Message this session')).toHaveValue('one\ntwo\nthree')
    await page.getByRole('tab', { name: 'Terminal' }).click()
    const opener = page.getByRole('button', { name: 'Show all of the composer' })
    await expect(opener).toHaveAttribute('aria-expanded', 'false')
    await opener.click()
    await expect(page.getByRole('button', { name: 'Show less of the composer' })).toHaveAttribute('aria-expanded', 'true')
    await expect(page.locator('.m-session')).not.toHaveAttribute('data-composer', 'line')
    const whole = await page.getByLabel('Message this session').evaluate((node) => node.getBoundingClientRect().height)
    expect(whole, 'the whole form shows more of the draft than one line').toBeGreaterThan(oneLine)
  })

  // The short form holds one line of the draft. The mark that says there is more of it opens the whole form, so a press
  // on it shows more lines, with the keyboard up or down.
  for (const keyboardUp of [false, true]) {
    test(`the mark of more lines opens the whole form and shows more of the draft, with the keyboard ${keyboardUp ? 'up' : 'down'}`, async ({
      page
    }) => {
      await openTerminal(page, 390, 844)
      const field = page.getByLabel('Message this session')
      if (keyboardUp) {
        await field.focus()
        await keyboard(page, 336)
        await expect(page.locator('.m-session')).toHaveAttribute('data-typing', 'composer')
      }
      await field.fill('one\ntwo\nthree\nfour')
      await expect(page.locator('.m-session')).toHaveAttribute('data-composer', 'line')
      const oneLine = await field.evaluate((node) => node.getBoundingClientRect().height)
      const mark = page.getByRole('button', { name: /^\d+ lines\. Show more of the draft$/ })
      await expect(mark).toBeVisible()
      await expect(mark).toHaveAccessibleDescription('Closes the keyboard and opens the whole composer.')
      await mark.click()
      await expect(page.locator('.m-session')).not.toHaveAttribute('data-composer', 'line')
      await expect(page.getByRole('button', { name: 'Show less of the composer' })).toHaveAttribute('aria-expanded', 'true')
      if (keyboardUp) {
        await expectKeyboardDown(page, 'the mark closes the keyboard')
        await expect(page.locator('.m-session')).not.toHaveAttribute('data-typing', /./)
      }
      await expect(field).toBeVisible()
      await expect(field).toHaveValue('one\ntwo\nthree\nfour')
      const whole = await page.getByLabel('Message this session').evaluate((node) => ({
        height: node.getBoundingClientRect().height,
        shown: node.scrollHeight - node.clientHeight
      }))
      expect(whole.height, 'the press shows more lines of the draft than one').toBeGreaterThan(oneLine)
      expect(whole.shown, 'the field holds no line that it does not show').toBeLessThanOrEqual(1)
      await expect(mark, 'the mark goes once the field shows the whole draft').toHaveCount(0)
    })
  }

  test('gives way to the keys where the program’s field has the focus, with a keyboard up, and back', async ({ page }) => {
    await openTerminal(page, 390, 844)
    await takeControl(page)
    const session = page.locator('.m-session')
    const keys = page.getByRole('group', { name: 'Terminal keys' })
    const composer = page.getByLabel('Message this session')
    await composer.focus()
    await expect(composer).toBeFocused()
    await keyboard(page, 336)
    await expect(session).toHaveAttribute('data-typing', 'composer')
    await expect(composer).toBeVisible()
    await expect(keys).toBeHidden()
    await page.getByLabel('Type to the program').focus()
    await expect(session).toHaveAttribute('data-typing', 'program')
    await expect(keys).toBeVisible()
    await expect(composer).toBeHidden()
    await keyboard(page, 0)
    await expectKeyboardDown(page, 'the keyboard goes')
    await expect(session).not.toHaveAttribute('data-typing', /./)
    await expect(keys).toBeVisible()
    await expect(composer).toBeVisible()
  })
})

// The drag is driven by distance: a pull up never closes the tray, and a pull down of more than two fifths of its height
// does, at any speed (the speed rule is tested on the pure function).
test.describe('the tray under a finger', () => {
  /** Draws the open tray by `share` of its height from its grip, down positive; the pointer is let go after. */
  async function draw(page: Page, share: number): Promise<void> {
    const tray = page.locator('.ms-tray')
    await expect(tray).toBeVisible()
    const grip = await page.locator('.ms-tray-grab').boundingBox()
    const height = (await tray.boundingBox())?.height ?? 0
    expect(grip !== null && height > 0).toBe(true)
    const x = (grip?.x ?? 0) + (grip?.width ?? 0) / 2
    const y = (grip?.y ?? 0) + (grip?.height ?? 0) / 2
    await page.mouse.move(x, y)
    await page.mouse.down()
    await page.mouse.move(x, y + height * share, { steps: 6 })
    await page.mouse.up()
  }

  test('returns focus to the notice after a drag closes the tray', async ({ page }) => {
    await openTerminal(page, 390, 844)
    const notice = page.getByTestId('terminal-presentation')
    await notice.press('Enter')
    await expect(page.getByTestId('terminal-presentation-whole')).toBeFocused()
    await draw(page, 0.6)
    await expect(notice).toHaveAttribute('aria-expanded', 'false')
    await expect(notice).toBeFocused()
  })

  test('stays open and returns to its place after a pull up', async ({ page }) => {
    await openTerminal(page, 390, 844)
    await page.getByRole('button', { name: 'More keys and options' }).click()
    await draw(page, -0.3)
    await expect(page.locator('.ms-tray')).toBeVisible()
    await expect.poll(() => page.locator('.ms-tray').evaluate((node) => (node as HTMLElement).style.transform)).toBe('')
    await expect(page.getByRole('button', { name: 'More keys and options' })).toHaveAttribute('aria-expanded', 'true')
  })

  test('closes after a pull down of more than two fifths of its height', async ({ page }) => {
    await openTerminal(page, 390, 844)
    await page.getByRole('button', { name: 'More keys and options' }).click()
    await draw(page, 0.6)
    await expect(page.locator('.ms-tray')).toHaveCount(0)
    await expect(page.getByRole('button', { name: 'More keys and options' })).toHaveAttribute('aria-expanded', 'false')
  })

  test('goes back to its place, and stays open, when the system takes the pointer from a drag down', async ({ page }) => {
    await openTerminal(page, 390, 844)
    await page.getByRole('button', { name: 'More keys and options' }).click()
    const tray = page.locator('.ms-tray')
    await expect(tray).toBeVisible()
    const grip = await page.locator('.ms-tray-grab').boundingBox()
    const height = (await tray.boundingBox())?.height ?? 0
    expect(grip !== null && height > 0).toBe(true)
    const x = (grip?.x ?? 0) + (grip?.width ?? 0) / 2
    const y = (grip?.y ?? 0) + (grip?.height ?? 0) / 2
    await page.evaluate(() => {
      document.addEventListener(
        'pointerdown',
        (event) => {
          const seen = window as unknown as { downId: number }
          seen.downId = event.pointerId
        },
        { once: true, capture: true }
      )
    })
    await page.mouse.move(x, y)
    await page.mouse.down()
    // Far enough that a release here would close the tray.
    await page.mouse.move(x, y + height * 0.6, { steps: 6 })
    await expect.poll(() => tray.evaluate((node) => (node as HTMLElement).style.transform)).not.toBe('')
    await page.evaluate(() => {
      const id = (window as unknown as { downId: number }).downId
      document.querySelector('.ms-tray-grab')?.dispatchEvent(new PointerEvent('pointercancel', { pointerId: id, bubbles: true }))
    })
    await expect.poll(() => tray.evaluate((node) => (node as HTMLElement).style.transform)).toBe('')
    await page.mouse.up()
    await expect(tray).toBeVisible()
    await expect(page.getByRole('button', { name: 'More keys and options' })).toHaveAttribute('aria-expanded', 'true')
  })

  test('puts Hide keyboard first, above the zoom and the moves, while a keyboard is up', async ({ page }) => {
    await openTerminal(page, 390, 844)
    await takeControl(page)
    await page.getByLabel('Type to the program').focus()
    await keyboard(page, 260)
    await page.getByRole('button', { name: 'More keys and options' }).click()
    await expect(page.locator('.ms-tray')).toBeVisible()
    await expect(page.locator('.ms-tray-body button').first()).toHaveAttribute('data-testid', 'tray-hide-keyboard')
  })
})

test.describe('Escape after a tray tap', () => {
  test.use({ hasTouch: true, viewport: { width: 390, height: 844 } })

  for (const held of [false, true]) {
    test('keeps Android Escape with the tray and recovers by ' + (held ? 'release' : 'touch'), async ({ page }) => {
      await page.goto('/harness.html?surface=android&session=' + SESSION)
      await page.getByRole('tab', { name: 'Terminal' }).tap()
      const take = page.getByRole('switch', { name: 'Take control', exact: true })
      const more = page.getByRole('button', { name: 'More keys and options' })
      const field = page.getByLabel('Type to the program')
      const terminal = page.getByTestId('mobile-terminal')
      const sheet = page.getByRole('dialog', { name: 'Session actions' })
      const sent = () => page.evaluate(() =>
        window.krTestHost?.terminalViews.at(-1)?.inputs.map((item) =>
          item.kind === 'key' ? [item.key, item.event, item.take] : item.kind
        )
      )
      await take.tap()
      await expect(take).toBeChecked()
      await terminal.tap()
      await expect(field).toBeFocused()
      await more.tap()
      await expect(more).toHaveAttribute('aria-expanded', 'true')
      await expect(field).toBeFocused()
      const record = await page.evaluateHandle((drop) => {
        const origin = document.querySelector('.ms-dock')
        const changes: string[] = []
        const keys: (string | boolean)[][] = []
        const intercepted: boolean[] = []
        const contacts: boolean[][] = []
        const releases: (string | boolean)[][] = []
        window.addEventListener('pointerdown', event => {
          if (event.target instanceof Element && event.target.closest('[data-sheet-close]')) {
            contacts.push([event.pointerType === 'touch', event.isTrusted])
          }
        }, true)
        window.addEventListener('keyup', event => {
          if (event.key === 'Escape') {
            const el = event.target instanceof Element ? event.target : null
            releases.push([el?.closest('[role="dialog"]') ? 'dialog' : el?.matches('[data-program-keyboard]') ? 'field' : 'other', event.isTrusted])
          }
        }, true)
        window.addEventListener('blur', () => changes.push('blur'))
        document.addEventListener('visibilitychange', () => changes.push(document.visibilityState))
        window.addEventListener('keydown', event => {
          if (event.key !== 'Escape') return
          const el = event.target instanceof Element ? event.target : null
          const at = el?.closest('[role="dialog"]') ? 'dialog' : el?.matches('[data-program-keyboard]') ? 'field' : 'other'
          keys.push([at, event.repeat, event.isTrusted])
        }, true)
        if (drop) window.addEventListener('keyup', event => {
          intercepted.push(event.key === 'Escape' && event.isTrusted)
          event.stopPropagation()
        }, { capture: true, once: true })
        return () => ({ changes, keys, contacts, releases, intercepted, attached: origin?.isConnected })
      }, !held)
      await page.keyboard.down('Escape')
      if (!held) await page.keyboard.up('Escape')
      await expect(more).toHaveAttribute('aria-expanded', 'false')
      await page.getByRole('button', { name: 'Session actions', exact: true }).tap()
      await expect(sheet).toHaveAttribute('aria-modal', 'true')
      await expect.poll(() => sheet.evaluate(el => el.contains(document.activeElement))).toBe(true)
      const dismiss = sheet.getByRole('button', { name: 'Dismiss the actions' })
      await expect(dismiss).toBeFocused()
      if (held) {
        await page.keyboard.down('Escape')
        await dismiss.dispatchEvent('keydown', { key: 'Escape', code: 'Escape', repeat: false, bubbles: true, cancelable: true })
        await afterTasks(page)
        await expect(sheet).toHaveAttribute('data-open', 'true')
        await expect(dismiss).toBeFocused()
        await page.keyboard.up('Escape')
        await afterTasks(page)
        await expect(sheet).toHaveAttribute('data-open', 'true')
        await page.keyboard.press('Escape')
      } else {
        // Without a release or focus loss the next down looks like a repeat.
        await page.keyboard.press('Escape')
        await afterTasks(page)
        await expect(sheet).toHaveAttribute('data-open', 'true')
        await dismiss.tap()
      }
      await expect(sheet).toHaveCount(0)
      await expect(take).toBeChecked()
      await expect(more).toHaveAttribute('aria-expanded', 'false')
      if (!await field.evaluate(el => el === document.activeElement)) await terminal.tap()
      await expect(field).toBeFocused()
      await afterTasks(page)
      expect(await sent()).toEqual(['take'])
      await page.keyboard.press('Escape')
      await afterTasks(page)
      expect(await sent()).toEqual(['take', ['Escape', 'press', 1], ['Escape', 'release', 1]])
      const observed = await record.evaluate(read => read())
      expect(observed.intercepted).toEqual(held ? [] : [true])
      expect(observed.contacts).toEqual(held ? [] : [[true, true]])
      expect(observed.changes).toEqual([])
      expect(observed.attached).toBe(true)
      expect(observed.releases[0]).toEqual([held ? 'dialog' : 'field', true])
      expect(observed.releases.at(-1)).toEqual(['field', true])
      expect(observed.releases).toHaveLength(3)
      expect(observed.keys).toEqual([
        ['field', false, true],
        ...(held ? [['dialog', true, true], ['dialog', false, false]] : []),
        ['dialog', false, true],
        ['field', false, true]
      ])
      expect(await page.evaluate(() => {
        const host = window.krTestHost!
        return [host.terminalViews.length, host.standings.leaves.length, host.launches.length,
          host.submissions, host.standings.carried.filter(call => call.command === 'sessionClose').length]
      })).toEqual([1, 0, 0, 0, 0])
      await record.dispose()
    })
  }

  for (const surface of ['android', 'ios'] as const) {
    for (const path of ['marked', 'unmarked', 'lost release on blur'] as const) {
      test(surface + ' ' + path + ' Escape after a tray tap', async ({ page }) => {
        await page.goto('/harness.html?surface=' + surface + '&session=' + SESSION)
        await page.getByRole('tab', { name: 'Terminal' }).tap()
        const take = page.getByRole('switch', { name: 'Take control', exact: true })
        const more = page.getByRole('button', { name: 'More keys and options' })
        const field = page.getByLabel('Type to the program')
        const sent = () => page.evaluate(() =>
          window.krTestHost?.terminalViews.at(-1)?.inputs.map((item) =>
            item.kind === 'key' ? [item.key, item.event, item.take] : item.kind
          )
        )
        const pair = [['Escape', 'press', 1], ['Escape', 'release', 1]]
        await take.tap()
        await expect(take).toBeChecked()
        await page.getByTestId('mobile-terminal').tap()
        await expect(field).toBeFocused()
        await more.tap()
        await expect(more).toHaveAttribute('aria-expanded', 'true')
        await expect(field).toBeFocused()
        const escape = { code: 'Escape', key: 'Escape', repeat: false, bubbles: true, cancelable: true }
        if (path === 'lost release on blur') await field.dispatchEvent('keydown', escape)
        else await page.keyboard.down('Escape')
        await expect(more).toHaveAttribute('aria-expanded', 'false')
        await expect(field).toBeFocused()
        expect(await sent()).toEqual(['take'])
        if (path === 'lost release on blur') {
          await page.evaluate(() => { window.dispatchEvent(new Event('blur')) })
        } else {
          for (let i = 0; i < 3; i++) {
            if (path === 'marked') await page.keyboard.down('Escape')
            else await field.dispatchEvent('keydown', escape)
          }
          await page.keyboard.up('Escape')
        }
        await afterTasks(page)
        const interrupted = await sent()
        await expect(field).toBeFocused()
        await page.keyboard.press('Escape')
        await afterTasks(page)
        const fresh = await sent()
        await expect(take).toBeChecked()
        await expect(more).toHaveAttribute('aria-expanded', 'false')
        // On iOS each unmarked down is a new press. The previous release may have been lost.
        const expected = path === 'unmarked' && surface === 'ios'
          ? ['take', pair[0], pair[0], ...pair]
          : ['take']
        expect({ interrupted, fresh }).toEqual({ interrupted: expected, fresh: [...expected, ...pair] })
      })
    }
  }
})

test.describe('Android terminal switch state', () => {
  test.use({ hasTouch: true, viewport: { width: 390, height: 844 } })

  // Android WebView can report repeat=false for a held hardware key. Only the second down is synthetic.
  for (const code of ['Space', 'Enter', 'KeyX', 'Backspace'] as const) {
    const press = code === 'KeyX' ? 'x' : code
    const key = code === 'Space' ? ' ' : press
    const unmarkedDown = (page: Page) => page.getByLabel('Type to the program').dispatchEvent('keydown', {
      key, code, repeat: false, bubbles: true, cancelable: true
    })
    const open = async (page: Page) => {
      await page.goto(`/harness.html?surface=android&session=${SESSION}`)
      await page.getByRole('tab', { name: 'Terminal' }).tap()
      const take = page.getByRole('switch', { name: 'Take control', exact: true })
      await expect(take).toBeEnabled()
      return take
    }

    if (code === 'Space' || code === 'Enter') {
      test(`keeps an unmarked ${code} repeat on the switch after a terminal tap`, async ({ page }) => {
        const take = await open(page)
        if (code === 'Space') await take.tap()
        await take.focus()
        await page.keyboard.down(code)
        await expect(take).toBeChecked()
        expect(await inputs(page)).toEqual(['take'])
        await page.getByTestId('mobile-terminal').tap()
        await expect(page.getByLabel('Type to the program')).toBeFocused()
        await unmarkedDown(page)
        await page.keyboard.up(code)
        await afterTasks(page)
        await expect(take).toBeChecked()
        expect(await inputs(page)).toEqual(['take'])
        await page.keyboard.press(code)
        await expect.poll(() => inputs(page)).toEqual(['take', 'key', 'key'])
        await take.press(code)
        await expect(take).not.toBeChecked()
        await expect.poll(() => inputs(page)).toEqual(['take', 'key', 'key', 'release'])
      })
    } else {
      test('interrupts an unmarked ' + code + ' hold from the Android switch before the next field press', async ({ page, browserName }) => {
        const take = await open(page)
        // WebKit on a Mac goes back in history on a Backspace that no text field takes. This runs after every
        // handler of the page, so it drops only that default and the page sees the key as it does elsewhere.
        if (browserName === 'webkit' && platform() === 'darwin') {
          await page.evaluate(() => window.addEventListener('keydown', (event) => {
            if (event.key === 'Backspace' && !(event.target instanceof HTMLTextAreaElement)) event.preventDefault()
          }))
        }
        const field = page.getByLabel('Type to the program')
        const ctrl = page.locator('.ms-key[data-key="ctrl"]')
        const sent = () => page.evaluate(() =>
          window.krTestHost?.terminalViews.at(-1)?.inputs.map((input) =>
            input.kind === 'key' ? [input.key, input.event, input.control] : input.kind
          )
        )
        await take.tap()
        await expect(take).toBeChecked()
        await ctrl.tap()
        await expect(ctrl).toHaveAttribute('data-latch', 'once')
        await take.focus()
        await expect(take).toBeFocused()
        await page.keyboard.down(press)
        await expect(take).toBeChecked()
        expect(await sent()).toEqual(['take'])
        await page.getByTestId('mobile-terminal').tap()
        await expect(field).toBeFocused()
        await unmarkedDown(page)
        await page.keyboard.up(press)
        await afterTasks(page)
        const interrupted = await sent()
        const latch = await ctrl.getAttribute('data-latch')
        await expect(take).toBeChecked()
        await expect(field).toBeFocused()
        await page.keyboard.press(press)
        await afterTasks(page)
        const fresh = await sent()
        await expect(ctrl).toHaveAttribute('data-latch', 'off')
        expect({ interrupted, latch, fresh }).toEqual({
          interrupted: ['take'],
          latch: 'once',
          fresh: ['take', [key, 'press', true], [key, 'release', true]]
        })
      })
    }

    test(`sends an unmarked ${code} repeat only for an uninterrupted field press`, async ({ page }) => {
      const take = await open(page)
      await take.tap()
      await expect(take).toBeChecked()
      const terminal = page.getByTestId('mobile-terminal')
      const field = page.getByLabel('Type to the program')
      await terminal.tap()
      await expect(field).toBeFocused()
      const sent = () => page.evaluate(() =>
        window.krTestHost?.terminalViews.at(-1)?.inputs.map((input) =>
          input.kind === 'key' ? [input.key, input.event] : input.kind
        )
      )
      await page.keyboard.down(press)
      await unmarkedDown(page)
      await page.keyboard.up(press)
      await afterTasks(page)
      const held = ['take', [key, 'press'], [key, 'repeat'], [key, 'release']]
      expect(await sent()).toEqual(held)

      await page.keyboard.down(press)
      await take.focus()
      await field.focus()
      await unmarkedDown(page)
      await page.keyboard.up(press)
      await afterTasks(page)
      expect(await sent()).toEqual([...held, [key, 'press']])

      await page.keyboard.down(press)
      await page.evaluate(() => window.krTestHost?.terminalViews.at(-1)?.loseControl())
      await expect(field).toHaveCount(0)
      await take.tap()
      await expect(take).toBeChecked()
      await terminal.tap()
      await expect(field).toBeFocused()
      await unmarkedDown(page)
      await page.keyboard.up(press)
      await afterTasks(page)
      expect(await sent()).toEqual([...held, [key, 'press'], [key, 'press'], 'take'])
      await page.keyboard.press(press)
      await expect.poll(sent).toEqual([...held, [key, 'press'], [key, 'press'], 'take', [key, 'press'], [key, 'release']])
    })
  }

  for (const action of ['tap', 'Space', 'Enter'] as const) {
    test(`keeps the switch off until grant and clears it after release with ${action}`, async ({ page, browserName }) => {
      await page.emulateMedia({ reducedMotion: 'reduce' })
      await page.goto(`/harness.html?surface=android&session=${SESSION}`)
      await page.evaluate(() => window.krTestHost?.holdTerminalControl())
      await page.getByRole('tab', { name: 'Terminal' }).tap()
      const toggle = page.getByRole('switch', { name: 'Take control', exact: true })
      await expect(toggle).toBeEnabled()
      const tree = browserName === 'chromium' ? await page.context().newCDPSession(page) : null
      await tree?.send('Accessibility.enable')
      const frames = await toggle.evaluateHandle((control) => {
        const dock = control.closest('.ms-dock')
        const track = dock?.querySelector('.ms-take-switch')
        const thumb = track?.querySelector('.switch-thumb')
        if (!dock || !track || !thumb) throw new Error('Missing switch')
        const sequence: string[] = []
        let frame = 0
        let ticks = 0
        const sample = () => {
          const box = track.getBoundingClientRect()
          const dot = thumb.getBoundingClientRect()
          const right = dot.left + dot.width / 2 > box.left + box.width / 2
          const checked = control instanceof HTMLInputElement ? control.checked : control.getAttribute('aria-checked') === 'true'
          const busy = control.getAttribute('aria-busy') === 'true'
          const held = dock.hasAttribute('data-held')
          const state = !control.isConnected || checked !== held || checked !== right || (busy && checked)
            ? 'inconsistent' : checked ? 'on' : busy ? 'pending' : 'off'
          if (sequence.at(-1) !== state) sequence.push(state)
          ticks += 1
          frame = requestAnimationFrame(sample)
        }
        sample()
        return { sequence, ticks: () => ticks, stop: () => cancelAnimationFrame(frame) }
      })
      const check = async (on: boolean, pending: boolean) => {
        const start = await frames.evaluate((f) => f.ticks())
        await expect.poll(() => frames.evaluate((f) => f.ticks())).toBeGreaterThan(start + 2)
        await expect(toggle).toBeChecked({ checked: on })
        expect((await toggle.ariaSnapshot()).includes('[checked]')).toBe(on)
        expect(await toggle.getAttribute('aria-busy')).toBe(pending ? 'true' : null)
        await expect(page.getByLabel('Type to the program')).toHaveCount(on ? 1 : 0)
        if (tree) {
          const { nodes } = await tree.send('Accessibility.getFullAXTree')
          const switches = nodes.filter((node) => !node.ignored && node.role?.value === 'switch' && node.name?.value === 'Take control')
          expect(switches).toHaveLength(1)
          expect(String(switches[0].properties?.find((prop) => prop.name === 'checked')?.value.value)).toBe(String(on))
        }
      }
      const activate = async () => {
        if (action === 'tap') await toggle.tap()
        else await toggle.press(action)
      }
      try {
        await check(false, false)
        await activate()
        await expect(toggle).toHaveAttribute('aria-busy', 'true')
        await check(false, true)
        expect(await frames.evaluate((f) => f.sequence)).toEqual(['off', 'pending'])
        await page.evaluate(() => window.krTestHost?.terminalViews[0]?.grantControl())
        await expect(toggle).toBeChecked()
        await check(true, false)
        await activate()
        await expect(toggle).not.toBeChecked()
        await check(false, false)
        expect(await frames.evaluate((f) => f.sequence)).toEqual(['off', 'pending', 'on', 'off'])
        expect(await inputs(page)).toEqual(['take', 'release'])
      } finally {
        await frames.evaluate((f) => { f.stop() })
        await tree?.detach()
      }
    })
  }
})

test.describe('Enter after a control handoff', () => {
  test('a held Enter from the field cannot take control again', async ({ page }) => {
    await openTerminal(page, 390, 844)
    await takeControl(page)
    const field = page.getByLabel('Type to the program')
    const take = page.getByRole('switch', { name: 'Take control', exact: true })
    const sent = () => page.evaluate(() =>
      window.krTestHost?.terminalViews.at(-1)?.inputs.map((input) =>
        input.kind === 'key' ? [input.key, input.event] : input.kind
      )
    )
    const pressed = ['take', ['Enter', 'press']]
    await field.focus()
    await expect(field).toBeFocused()
    await page.keyboard.down('Enter')
    await expect.poll(sent).toEqual(pressed)
    await page.evaluate(() => window.krTestHost?.terminalViews.at(-1)?.loseControl())
    await expect(field).toHaveCount(0)
    await expect(take).not.toBeChecked()
    await expect(take).toBeFocused()
    const downs = await take.evaluateHandle((button) => {
      const seen: boolean[][] = []
      button.addEventListener('keydown', (event) => {
        if (event instanceof KeyboardEvent && event.key === 'Enter') seen.push([event.isTrusted, event.repeat])
      })
      return seen
    })
    await page.keyboard.down('Enter')
    await afterTasks(page)
    const onRepeat = await sent()
    await page.keyboard.up('Enter')
    await afterTasks(page)
    expect(await downs.jsonValue()).toEqual([[true, true]])
    expect(onRepeat, 'a repeated Enter must not request control').toEqual(pressed)
    expect(await sent()).toEqual(pressed)
    await expect(take).not.toBeChecked()
    await expect(take).toBeFocused()

    await page.keyboard.press('Enter')
    await expect(take).toBeChecked()
    expect(await downs.jsonValue()).toEqual([[true, true], [true, false]])
    await expect.poll(sent).toEqual([...pressed, 'take'])
  })

  for (const method of ['pointer', 'click without a key or pointer'] as const) {
    test(`takes control once after a handoff by ${method}`, async ({ page }) => {
      await openTerminal(page, 390, 844)
      await takeControl(page)
      const field = page.getByLabel('Type to the program')
      const take = page.getByRole('switch', { name: 'Take control', exact: true })
      await field.focus()
      await expect(field).toBeFocused()
      await page.evaluate(() => window.krTestHost?.terminalViews.at(-1)?.loseControl())
      await expect(take).not.toBeChecked()
      await expect(take).toBeFocused()
      if (method === 'pointer') await take.click()
      else await take.dispatchEvent('click', { detail: 0 })
      await expect(take).toBeChecked()
      await afterTasks(page)
      expect(await inputs(page)).toEqual(['take', 'take'])
    })
  }
})

test.describe('terminal dock targets', () => {
  test.use({ hasTouch: true })

  test('a held Space stays with the switch when a tap moves focus to the terminal', async ({ page }) => {
    await page.emulateMedia({ reducedMotion: 'reduce' })
    await openTerminal(page, 390, 844)
    const take = page.getByRole('switch', { name: 'Take control', exact: true })
    await take.tap()
    await expect(take).toHaveAttribute('aria-checked', 'true')
    await take.focus()
    await page.keyboard.down('Space')
    await expect(take).toHaveAttribute('aria-checked', 'true')
    expect(await inputs(page)).toEqual(['take'])

    const terminal = page.getByTestId('mobile-terminal')
    await terminal.tap()
    const field = page.getByLabel('Type to the program')
    await expect(field).toBeFocused()
    await page.keyboard.down('Space')
    await page.keyboard.up('Space')
    await afterTasks(page)
    await expect(take).toHaveAttribute('aria-checked', 'true')
    expect(await inputs(page)).toEqual(['take'])

    await page.keyboard.down('Space')
    await page.keyboard.down('Space')
    await page.keyboard.up('Space')
    const sent = () => page.evaluate(() =>
      window.krTestHost?.terminalViews.at(-1)?.inputs.map((input) =>
        input.kind === 'key' ? [input.key, input.event] : input.kind
      )
    )
    await expect.poll(sent).toEqual(['take', [' ', 'press'], [' ', 'repeat'], [' ', 'release']])
    await take.focus()
    await page.keyboard.down('Space')
    await afterTasks(page)
    await expect(take).toHaveAttribute('aria-checked', 'true')
    expect(await inputs(page)).toEqual(['take', 'key', 'key', 'key'])
    await page.keyboard.up('Space')
    await expect(take).toHaveAttribute('aria-checked', 'false')
    await expect(take).toBeFocused()
    await expect.poll(sent).toEqual(['take', [' ', 'press'], [' ', 'repeat'], [' ', 'release'], 'release'])
  })

  test('a repeated Space changes control once and an interrupted press changes nothing', async ({ page }) => {
    await page.goto(`/harness.html?surface=ios&session=${SESSION}`)
    await page.evaluate(() => window.krTestHost?.holdTerminalControl())
    await page.getByRole('tab', { name: 'Terminal' }).tap()
    const take = page.getByRole('switch', { name: 'Take control', exact: true })
    const more = page.getByRole('button', { name: 'More keys and options' })
    await expect(take).toBeEnabled()
    await take.focus()
    await page.keyboard.down('Space')
    await page.keyboard.down('Space')
    expect(await inputs(page)).toEqual([])
    await page.keyboard.up('Space')
    await expect(take).toHaveAttribute('aria-busy', 'true')
    await page.keyboard.down('Space')
    await page.evaluate(() => window.krTestHost?.terminalViews[0]?.grantControl())
    await expect(take).toHaveAttribute('aria-checked', 'true')
    await page.keyboard.up('Space')
    await expect(take).toBeFocused()
    await page.keyboard.down('Space')
    await more.focus()
    await take.focus()
    await page.keyboard.up('Space')
    await expect(take).toHaveAttribute('aria-checked', 'true')
    expect(await inputs(page)).toEqual(['take'])
    await take.press('Enter')
    await expect(take).toHaveAttribute('aria-checked', 'false')
    await expect.poll(() => inputs(page)).toEqual(['take', 'release'])
  })

  test('a touch followed by a held Space releases control once per press', async ({ page }) => {
    await page.emulateMedia({ reducedMotion: 'reduce' })
    await withSystemTextScale(page, LARGEST)
    await page.setViewportSize({ width: 320, height: 568 })
    await page.goto(`/harness.html?surface=ios&session=${SESSION}`)
    await page.getByRole('tab', { name: 'Terminal' }).click()
    const take = page.getByRole('switch', { name: 'Take control', exact: true })
    await expect(take).toBeEnabled()
    await expect(take).toHaveAttribute('aria-checked', 'false')
    await take.focus()
    const point = await take.evaluate((node) => {
      const box = node.getBoundingClientRect()
      return { x: box.left + box.width / 2, y: box.bottom - 4 }
    })
    const expected: string[] = []
    // Vary the length of the key press so that the previous tap can finish during it.
    for (const delay of [0, 4, 12, 22, 40, 90, 130, 160, 0, 4, 12, 22, 40, 90, 130, 160]) {
      await page.touchscreen.tap(point.x, point.y)
      await page.waitForFunction(
        () => document.querySelector('.ms-take')?.getAttribute('aria-checked') === 'true',
        undefined,
        { polling: 'raf', timeout: 5000 }
      )
      await take.focus()
      await page.keyboard.press('Space', { delay })
      expected.push('take', 'release')
      await expect(take).toHaveAttribute('aria-checked', 'false')
      await expect(take).toBeFocused()
      await expect.poll(() => inputs(page)).toEqual(expected)
    }
  })

  for (const surface of ['android', 'ios'] as const) {
    for (const scale of [1, LARGEST]) {
      const size = scale === 1 ? 'default' : 'largest'
      for (const reducedMotion of ['no-preference', 'reduce'] as const) {
        test(`one switch and More on ${surface}, ${size} text, motion ${reducedMotion}`, async ({ page, browserName }) => {
          await page.emulateMedia({ reducedMotion })
          await withSystemTextScale(page, scale)
          await page.setViewportSize(scale === 1 ? { width: 412, height: 842 } : { width: 320, height: 568 })
          await page.goto(`/harness.html?surface=${surface}&session=${SESSION}`)
          await page.getByRole('tab', { name: 'Terminal' }).click()
          await expect(page.getByTestId('mobile-terminal-line').first()).toBeVisible()
          const row = page.locator('.ms-keyrow')
          const take = row.getByRole('switch', { name: 'Take control', exact: true })
          const more = row.getByRole('button', { name: 'More keys and options' })
          await expect(take).toBeEnabled()
          await expect(row.getByRole('switch')).toHaveCount(1)
          await expect(take.locator('.ms-take-label')).toHaveAttribute('aria-hidden', 'true')
          const track = take.locator('.ms-take-switch')
          await expect(track).toHaveCSS('width', '52px')
          await expect(track).toHaveCSS('height', '32px')
          for (const control of [take, more]) {
            await expect(control).toBeInViewport({ ratio: 1 })
            const box = await control.evaluate((node) => {
              const r = node.getBoundingClientRect()
              const cx = r.left + r.width / 2
              const cy = r.top + r.height / 2
              // Test the edges to one pixel and stay inside the rounded corners.
              const hits = [r.left + 1, cx, r.right - 1].flatMap((x) =>
                [r.top + 1, cy, r.bottom - 1].map((y) => {
                  const corner = x !== cx && y !== cy
                  const px = corner ? x + Math.sign(cx - x) * 4 : x
                  const py = corner ? y + Math.sign(cy - y) * 4 : y
                  return node.contains(document.elementFromPoint(px, py))
                }))
              return { hits, least: Math.min(r.width, r.height), clearance: innerHeight - r.bottom }
            })
            expect(box.least, 'the accessible box is a full target').toBeGreaterThanOrEqual(TARGET[surface])
            expect(box.hits, 'the centre, edges and corners take a press').toEqual(Array<boolean>(9).fill(true))
            if (surface === 'android') expect(box.clearance, 'room for native rounding').toBeGreaterThanOrEqual(2)
          }
          await more.focus()
          // On macOS, WebKit includes buttons in keyboard navigation with Option held.
          await page.keyboard.press(browserName === 'webkit' && platform() === 'darwin' ? 'Alt+Tab' : 'Tab')
          await expect(take).toBeFocused()
          await page.screenshot({ path: screenshotPath(`dock-${surface}-${size}-${reducedMotion}-${test.info().project.name}`) })
          const point = await take.evaluate((node) => {
            const box = node.getBoundingClientRect()
            return { x: box.left + box.width / 2, y: box.bottom - 4 }
          })
          await page.touchscreen.tap(point.x, point.y)
          await expect(take).toHaveAttribute('aria-checked', 'true')
          const thumb = track.locator('.switch-thumb')
          await expect.poll(() => thumb.evaluate((node) => new DOMMatrix(getComputedStyle(node).transform).m41)).toBe(20)
          if (reducedMotion === 'reduce') await expect(thumb).toHaveCSS('transition-duration', '0s')
          await take.focus()
          await page.keyboard.press('Space')
          await expect(take).toHaveAttribute('aria-checked', 'false')
          await expect(take).toBeFocused()
          await more.tap()
          await expect(more).toHaveAttribute('aria-expanded', 'true')
          await page.keyboard.press('Escape')
          await expect(more).toHaveAttribute('aria-expanded', 'false')
          expect(await inputs(page)).toEqual(['take', 'release'])
        })
      }
    }
  }
})

// A label that is cut or that overlaps at the largest text is a fault of the screen that draws it: the keys keep their
// labels inside them and apart, and the switch's caption goes at the largest text only, while its name stays.
test.describe('the keys and the switch of the foot', () => {
  for (const [name, ratio] of [
    ['the default text', 1],
    ['twice the default text', 2],
    ['the largest text', LARGEST]
  ] as const) {
    test(`hold their labels at 320 by 568 at ${name}`, async ({ page }) => {
      await withSystemTextScale(page, ratio)
      await openTerminal(page, 320, 568)
      const read = await page.evaluate(() => {
        const keys = Array.from(document.querySelectorAll<HTMLElement>('.ms-keyrow .ms-keys .ms-key'))
        const boxes = keys.map((key) => key.getBoundingClientRect())
        const range = document.createRange()
        const cut = keys
          .filter((key) => {
            range.selectNodeContents(key)
            return range.getBoundingClientRect().width > key.clientWidth + 0.5
          })
          .map((key) => key.textContent ?? '')
        const overlapping = boxes.filter((box, index) => index > 0 && box.left < (boxes[index - 1]?.right ?? 0) - 0.5).length
        const caption = document.querySelector<HTMLElement>('.ms-take-label')
        const cell = document.querySelector<HTMLElement>('.ms-take')?.getBoundingClientRect()
        const words = caption?.getBoundingClientRect()
        return {
          keys: keys.length,
          cut,
          overlapping,
          caption: caption === null ? null : getComputedStyle(caption).fontSize,
          // The caption's words lie inside the cell, which is as wide as they need.
          captionInside:
            cell === undefined || words === undefined || words.width === 0
              ? true
              : words.left >= cell.left - 0.5 && words.right <= cell.right + 0.5,
          cell: cell === undefined ? null : { width: cell.width, right: cell.right }
        }
      })
      expect(read.keys, 'the row has its keys').toBeGreaterThan(0)
      expect(read.cut, 'a label that is wider than its key').toEqual([])
      expect(read.overlapping, 'keys that meet').toBe(0)
      expect(read.caption, "the switch's caption: 12 px, and none at the largest text only").toBe(ratio === LARGEST ? '0px' : '12px')
      // The cell has a least width (64 px, 52 px at the largest text) and takes the caption's words whole where they need more.
      if (ratio === LARGEST) expect(read.cell?.width ?? 0, "the switch's cell").toBeCloseTo(52, 0)
      else expect(read.cell?.width ?? 0, "the switch's cell").toBeGreaterThanOrEqual(64)
      expect(read.captionInside, "the caption's words lie inside the switch's cell").toBe(true)
      expect(read.cell?.right ?? 1000, 'the cell lies inside the window').toBeLessThanOrEqual(320)
      await expect(page.getByRole('switch', { name: 'Take control' })).toBeVisible()
    })
  }
})

test.describe("the host's statement", () => {
  async function checkSummary(page: Page): Promise<void> {
    const notice = page.getByTestId('terminal-presentation')
    await expect(notice).toHaveText('Compatibility')
    await page.evaluate(() => document.fonts.ready.then(() => true))
    const read = await notice.evaluate((button) => {
      const words = button.querySelector<HTMLElement>('.ms-thin-opener-words > span')
      const group = button.closest('.ms-above')
      if (!words || !group) throw new Error('Missing presentation label')
      const range = document.createRange()
      range.selectNodeContents(words)
      const text = range.getBoundingClientRect()
      const bounds = words.getBoundingClientRect()
      const style = getComputedStyle(group)
      const masked = style.maskImage !== 'none' && group.getAttribute('data-cut')?.includes('after')
      const fade = masked ? parseFloat(style.getPropertyValue('--target')) / 3 : 0
      return {
        lines: range.getClientRects().length,
        beyond: Math.max(bounds.left - text.left, text.right - bounds.right, text.right - innerWidth),
        below: text.bottom - (group.getBoundingClientRect().bottom - fade)
      }
    })
    expect(read.lines).toBe(1)
    expect(read.beyond).toBeLessThanOrEqual(1)
    expect(read.below).toBeLessThanOrEqual(1)
  }

  for (const [name, ratio] of [['the default text', 1], ['the largest text', LARGEST]] as const) {
    test(`shows the full summary on one line at 320 by 568 at ${name}`, async ({ page }) => {
      await withSystemTextScale(page, ratio)
      await openTerminal(page, 320, 568)
      await checkSummary(page)
    })
  }

  test('keeps the summary whole with a keyboard up at 320 by 568 at the largest text', async ({ page }) => {
    await withSystemTextScale(page, LARGEST)
    await openTerminal(page, 320, 568)
    await takeControl(page)
    await page.getByLabel('Type to the program').focus()
    await keyboard(page, 260)
    await expect(page.locator('.m-session')).toHaveAttribute('data-keyboard', '')
    await checkSummary(page)
  })
})

// The status row is one line high whatever it says or a person composes: what is composed stands over the row, outside the
// live line, and a long reason ends in an ellipsis where the tray holds it whole. The foot's top edge is read on every
// frame, because two readings miss a foot that moves and comes back.
test.describe('the status row', () => {
  const PROGRAM_FIELD = 'textarea[data-program-keyboard]'

  /** Runs one composition in the program's field as an input method does: it begins, shows `text`, and ends with it. */
  async function compose(page: Page, text: string, whileShown: () => Promise<void>): Promise<void> {
    await page.evaluate(
      ({ selector, words }) => {
        const field = document.querySelector(selector)
        field?.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true, data: '' }))
        field?.dispatchEvent(new CompositionEvent('compositionupdate', { bubbles: true, data: words }))
      },
      { selector: PROGRAM_FIELD, words: text }
    )
    await whileShown()
    await page.evaluate(
      ({ selector, words }) => {
        document.querySelector(selector)?.dispatchEvent(new CompositionEvent('compositionend', { bubbles: true, data: words }))
      },
      { selector: PROGRAM_FIELD, words: text }
    )
  }

  /** A paste that is longer than one input can carry, which the program's field refuses. */
  async function pasteTooLong(page: Page): Promise<void> {
    await page.evaluate((selector) => {
      const data = new DataTransfer()
      data.setData('text/plain', 'x'.repeat(64 * 1024))
      document.querySelector(selector)?.dispatchEvent(new ClipboardEvent('paste', { clipboardData: data, bubbles: true, cancelable: true }))
    }, PROGRAM_FIELD)
  }

  test('keeps the foot’s top edge and its own height on every frame through three compositions, outside the live line', async ({
    page
  }) => {
    await openTerminal(page, 390, 844)
    await takeControl(page)
    await page.getByLabel('Type to the program').focus()
    await keyboard(page, 336)
    await expect(page.locator('.m-session')).toHaveAttribute('data-keyboard', '')
    const line = page.locator('.ms-thin')
    const reading = (node: Element) =>
      JSON.stringify({ words: node.textContent, tier: node.getAttribute('data-tier'), parts: node.children.length })
    const before = await line.evaluate(reading)
    await page.evaluate(() => {
      const watch = window as unknown as { rows: string[]; watching: boolean }
      watch.rows = []
      watch.watching = true
      const read = () => {
        const foot = document.querySelector('.m-session > .m-composer')
        const row = document.querySelector('.ms-thin-row')
        if (foot !== null && row !== null) {
          watch.rows.push(`${String(Math.round(foot.getBoundingClientRect().top * 10) / 10)} ${String(Math.round(row.getBoundingClientRect().height * 10) / 10)}`)
        }
        if (watch.watching) requestAnimationFrame(read)
      }
      requestAnimationFrame(read)
    })
    const words = [
      'good morning to everybody who is reading this long line',
      'x'.repeat(240),
      'a composition of many words that runs well past the edge of a small phone and wraps if it is let to'
    ]
    for (const text of words) {
      await compose(page, text, async () => {
        const composing = page.getByTestId('terminal-composing')
        await expect(composing).toHaveText(text)
        await expect(composing).toBeVisible()
        await expect(page.locator('.ms-thin [data-testid="terminal-composing"]'), 'it is not in the live line').toHaveCount(0)
        const oneLine = await composing.evaluate(
          (node) => node.getBoundingClientRect().height < Number.parseFloat(getComputedStyle(node).fontSize) * 2
        )
        expect(oneLine, 'what is composed stands on one line').toBe(true)
        await nextFrames(page, 2)
      })
      await expect(page.getByTestId('terminal-composing')).toHaveCount(0)
      await nextFrames(page, 2)
    }
    const rows = await page.evaluate(() => {
      const watch = window as unknown as { rows: string[]; watching: boolean }
      watch.watching = false
      return watch.rows
    })
    expect(rows.length, 'frames read').toBeGreaterThan(6)
    expect(Array.from(new Set(rows)), 'the foot’s top edge and the row’s height on each frame').toHaveLength(1)
    expect(await line.evaluate(reading), 'the live line is as it was before the compositions').toBe(before)
  })

  test('reaches every required control at 320 by 568 at the largest text with a keyboard up, through a long composition and a long refusal', async ({
    page
  }) => {
    await withSystemTextScale(page, LARGEST)
    await openTerminal(page, 320, 568)
    await takeControl(page)
    await page.getByLabel('Type to the program').focus()
    await keyboard(page, 260)
    await expect(page.locator('.m-session')).toHaveAttribute('data-keyboard', '')
    await pasteTooLong(page)
    const refusal = page.locator('.ms-thin[data-tier="unsent"] [data-testid="terminal-status"]')
    await expect(refusal).toHaveText('That paste did not reach the program: it is longer than one input can carry.')
    const controls = [
      page.getByRole('switch', { name: 'Take control' }),
      page.getByRole('button', { name: 'Escape' }),
      page.getByRole('button', { name: 'More keys and options' })
    ]
    await compose(page, 'a composition of many words that runs well past the edge of a small phone and wraps if it is let to', async () => {
      await expect(page.getByTestId('terminal-composing')).toBeVisible()
      // At 320 by 568 with the largest text and a keyboard of 260 the room above the keyboard is about 195 px, against
      // floors of about 279 px before the air was trimmed (measured at that size for the program's field): the branch
      // is the one the measured sum names. The key row and the status line lie whole above the keyboard with no
      // scroll in either; the body keeps its floor where the sum fits and is given less where it cannot.
      await expectGivingWay(page, await roomSums(page), 'a long composition and a long refusal at 320 by 568 at the largest text')
      for (const control of controls) {
        const seen = await bringAboveKeyboard(control, 260)
        expect(seen.lacking, 'the part of the control that no finger reaches').toBeLessThanOrEqual(1)
        expect(seen.found, 'a hit test at the control finds it').toBe(true)
      }
      // The reason stands whole in the tray while it stands: the composition that ends after this is an input
      // that reaches the program, and an input that goes ends the words of one that did not.
      await page.getByRole('button', { name: 'More keys and options' }).click()
      await expect(page.getByTestId('terminal-unsent')).toHaveText(
        'That paste did not reach the program: it is longer than one input can carry.'
      )
    })
  })
})

// A press that begins on a control of the foot ends on that control at the same place: the foot's top edge is read on
// every frame, because two readings miss a foot that moves and comes back.
test.describe('the foot under a thumb', () => {
  // The row of agent starts follows control wherever this phone can take it: four sequences of what the host reads
  // before the row's controls go live. Each is a take of control, and the foot's top edge holds through all of it. At
  // every take the host's first reading is 'held here, no fence' and the verified one follows. The last sequence holds
  // the fence until the host has answered that reading and two frames have passed, with the row dimmed in its place,
  // and lets it go then.
  interface Take {
    readonly name: string
    /** What the stand-in host is told before the terminal's view opens. */
    readonly before?: (page: Page) => Promise<void>
    /** Whether the host holds the fence of the view that takes the input, until the case lets it go. */
    readonly holdsFence?: boolean
  }
  const TAKES: readonly Take[] = [
    { name: 'control is free and the take brings the prompt' },
    {
      name: 'the computer’s window holds the input and the phone takes it over',
      before: async (page) => {
        await page.evaluate(() => {
          window.krTestHost?.computerHoldsInput(true)
        })
      }
    },
    {
      name: 'the computer’s window holds the input and its prompt is not verified, and the phone takes it over',
      before: async (page) => {
        await page.evaluate(() => {
          window.krTestHost?.computerHoldsInput(true, false)
        })
      }
    },
    { name: 'the phone holds the input and the fence is exchanged after the take', holdsFence: true }
  ]
  /** Has the stand-in host hold the fence of a view that holds the input, or let it go. */
  async function holdFence(page: Page, on: boolean): Promise<void> {
    await page.evaluate((hold) => {
      window.krTestHost?.holdFence(hold)
    }, on)
  }
  /** Waits for two frames, so that a reading that the page took is drawn. */
  async function twoFrames(page: Page): Promise<void> {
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
  }
  for (const take of TAKES) {
    test(`keeps its top edge on every frame while control is taken, with its place for the program’s field: ${take.name}`, async ({ page }) => {
      await foot(page, take)
    })
  }

  async function foot(page: Page, take: Take): Promise<void> {
    await openTerminal(page, 390, 844, async () => {
      await take.before?.(page)
      if (take.holdsFence === true) await holdFence(page, true)
    })
    // The row of agent starts follows control: it stands in its place before control, dimmed, once the host has said so.
    // That reading is the start of the watch, not what it watches: the take is.
    const start = page.getByRole('button', { name: 'Try Claude Code' })
    await expect(start).toBeDisabled()
    await page.evaluate(() => {
      const watch = window as unknown as { tops: number[]; watching: boolean }
      watch.tops = []
      watch.watching = true
      const read = () => {
        const foot = document.querySelector('.m-session > .m-composer')
        if (foot !== null) watch.tops.push(Math.round(foot.getBoundingClientRect().top * 10) / 10)
        if (watch.watching) requestAnimationFrame(read)
      }
      requestAnimationFrame(read)
    })
    await expect(page.locator('.ms-program')).toHaveCount(1)
    expect((await page.locator('.ms-program').boundingBox())?.height ?? 0, 'the place is there before control').toBeLessThanOrEqual(1.5)
    await takeControl(page)
    await expect(page.getByLabel('Type to the program')).toHaveCount(1)
    // The host's first reading after the take says that this phone holds the input and has no verified prompt. The page
    // shows nothing that tells that reading from the one before the take (the row is dimmed in its place in both, and
    // the words of the switch are gone once control is held), so what the case holds is the order of the host's answers
    // (`host-fake-launch.test.ts`): the host has counted the reading, and two frames pass before the next step.
    await expect
      .poll(() => page.evaluate(() => window.krTestHost?.launchUnprovedReads ?? 0), {
        message: 'the reading held here, no fence, answered by the host'
      })
      .toBeGreaterThan(0)
    await twoFrames(page)
    if (take.holdsFence === true) {
      // The host holds the fence: the row stands in its place, dimmed, and the words of the switch that gives the
      // control are not on it, since control is held.
      await expect(start).toBeDisabled()
      await expect(start).not.toHaveAttribute('aria-describedby')
      await holdFence(page, false)
    }
    // The host's next reading, the verified one, makes the row's controls live: they go live where they stand.
    await expect(start).toBeEnabled()
    // Two frames after the program's field is there, so that a foot that moved late would show.
    await twoFrames(page)
    const tops = await page.evaluate(() => {
      const watch = window as unknown as { tops: number[]; watching: boolean }
      watch.watching = false
      return watch.tops
    })
    expect(tops.length, 'frames read').toBeGreaterThan(2)
    expect(Array.from(new Set(tops)), 'the foot’s top edge on each frame').toHaveLength(1)
    expect((await page.locator('.ms-program').boundingBox())?.height ?? 0, 'the place is as high with the field').toBeLessThanOrEqual(1.5)
  }

  test('draws the row of agent starts dimmed before control, in the box it has once control is held, and a press on it takes no control', async ({
    page
  }) => {
    await openTerminal(page, 390, 844)
    const start = page.getByRole('button', { name: 'Try Claude Code' })
    await expect(start).toBeDisabled()
    // Each dimmed control says what it waits for, in the words of the switch that gives the control.
    await expect(start).toHaveAccessibleDescription('Take control')
    // The description is named by the control, and the element it names holds the words: a description from another
    // part of the markup (a title, the control's own text) is not this one.
    const named = await start.getAttribute('aria-describedby')
    expect(named, 'the control names its description').not.toBeNull()
    await expect(page.locator(`[id="${named ?? ''}"]`)).toHaveText('Take control')
    const frame = page.getByTestId('launch-chips')
    const before = await frame.boundingBox()
    expect(before?.height ?? 0, 'the row is drawn before control, with a control’s height').toBeGreaterThanOrEqual(44)
    // A press at the centre of a dimmed control reaches nothing: no control is taken and no launch is sent.
    const at = await start.boundingBox()
    await page.mouse.click((at?.x ?? 0) + (at?.width ?? 0) / 2, (at?.y ?? 0) + (at?.height ?? 0) / 2)
    await expect(page.getByRole('switch', { name: 'Take control' })).toHaveAttribute('aria-checked', 'false')
    expect(await page.evaluate(() => window.krTestHost?.launches.length)).toBe(0)
    await takeControl(page)
    await expect(start).toBeEnabled()
    await expect(start).not.toHaveAttribute('aria-describedby')
    const after = await frame.boundingBox()
    for (const side of ['x', 'y', 'width', 'height'] as const) {
      expect(after?.[side] ?? Number.NaN, `the row's ${side} through the take`).toBeCloseTo(before?.[side] ?? Number.NaN, 0)
    }
  })

  // The session of this harness has a composer field, so the window must show more than 17 lines of the field's text for
  // the foot to draw its starts (`--composer-low-room`). A line of the field is 1rem times a leading of 1.45, 23.2 px, times
  // the text scale. At 320 by 568 at the largest text (3.12) the session shows about 467 px of the 1231 that 17 lines take
  // (17 * 23.2 * 3.12), so it is in its low-room state and the foot draws no starts. At 2.6 times the text the lines take
  // 17 * 23.2 * 2.6 = about 1025 px and a window 1400 px tall shows more than that. The first start's words are wider than the row's 272 px there
  // (243 px at twice the text, in a session with no composer), so they wrap to the row's width and it is as wide as the row.
  const WIDE_TEXT = 2.6
  const TALL_WINDOW = 1400

  /** The foot's starts, in the row that holds them. */
  const startsOf = (page: Page) => page.getByTestId('launch-chips').getByRole('button')

  /** Each start's width and the width of the row that holds it, in pixels. */
  const measureStarts = (page: Page) =>
    startsOf(page).evaluateAll((nodes) =>
      nodes.map((node) => ({ start: node.getBoundingClientRect().width, row: node.parentElement?.clientWidth ?? Number.NaN }))
    )

  /** Opens the terminal at the wide text in a window `width` wide, and waits until the foot has decided to draw its starts. */
  const openWithStarts = async (page: Page, width: number): Promise<void> => {
    await withSystemTextScale(page, WIDE_TEXT)
    await openTerminal(page, width, TALL_WINDOW)
    await waitForTheFoot(page)
    await expect(
      page.locator('.m-session'),
      'the session is not in its low-room state: the window shows more than 17 lines of the composer field at this text size'
    ).not.toHaveAttribute('data-low-room')
    await expect(startsOf(page), 'the foot draws its starts').not.toHaveCount(0)
  }

  /** Holds that no start reaches outside the row or is cut, at rest and after a scroll that brings each to the row's edge. */
  const expectStartsInTheRow = async (page: Page): Promise<void> => {
    const starts = startsOf(page)
    const count = await starts.count()
    // How far a start's box reaches outside the row's padding box on each side, how far its words reach outside the
    // start's own box, and how far its content is wider than its box.
    const reachOf = (node: Element) => {
      const row = node.parentElement
      const words = node.querySelector('span')
      if (row === null || words === null) return null
      const frame = row.getBoundingClientRect()
      const box = node.getBoundingClientRect()
      const text = words.getBoundingClientRect()
      const left = frame.left + row.clientLeft
      return {
        before: left - box.left,
        past: box.right - (left + row.clientWidth),
        wordsOutside: Math.max(box.left - text.left, text.right - box.right),
        spill: node.scrollWidth - node.clientWidth
      }
    }
    const atRest = await starts.first().evaluate(reachOf)
    expect(atRest, 'the first start has a row and words').not.toBeNull()
    expect(atRest?.before ?? Number.NaN, 'how far the first start reaches before the row at rest').toBeLessThanOrEqual(0.5)
    expect(atRest?.past ?? Number.NaN, 'how far the first start reaches past the row at rest').toBeLessThanOrEqual(0.5)
    expect(atRest?.wordsOutside ?? Number.NaN, 'how far the first start’s words reach outside its box at rest').toBeLessThanOrEqual(0.5)
    expect(atRest?.spill ?? Number.NaN, 'how far the first start’s content is wider than its box at rest').toBeLessThanOrEqual(1)
    for (let each = 0; each < count; each += 1) {
      const start = starts.nth(each)
      // One scroll, as a snap leaves the row: the start's edge at the row's edge. A start as wide as the row has no room
      // to spare there, so any space that the row keeps at its edge pushes the start's far side out of the row.
      await start.evaluate((node) => {
        node.scrollIntoView({ block: 'nearest', inline: 'start', behavior: 'instant' })
      })
      // The frames are bounded in real time too: a page that draws none would otherwise wait for the case's own time-out.
      // A tick of the timer is no frame: it only gives up.
      const stood = await start.evaluate(
        async (node, bound) => {
          const place = (): string => {
            const box = node.getBoundingClientRect()
            return `${box.left.toFixed(2)},${box.right.toFixed(2)},${String(node.parentElement?.scrollLeft ?? 0)}`
          }
          const until = performance.now() + bound.ms
          const frameDrawn = (): Promise<boolean> =>
            new Promise<boolean>((resolve) => {
              const giveUp = setTimeout(
                () => {
                  resolve(false)
                },
                Math.max(0, until - performance.now())
              )
              requestAnimationFrame(() => {
                clearTimeout(giveUp)
                resolve(true)
              })
            })
          let last = place()
          let still = 0
          for (let frame = 0; frame < bound.frames && performance.now() < until; frame += 1) {
            if (!(await frameDrawn())) return false
            const now = place()
            still = now === last ? still + 1 : 0
            last = now
            if (still >= 3) return true
          }
          return false
        },
        { frames: 120, ms: 10_000 }
      )
      expect(stood, `the place of start ${String(each)} stood still within 120 frames and 10 s of its scroll`).toBe(true)
      const seen = await start.evaluate(reachOf)
      expect(seen, `start ${String(each)} has a row and words`).not.toBeNull()
      expect(seen?.before ?? Number.NaN, `how far start ${String(each)} reaches before the row's left edge`).toBeLessThanOrEqual(0.5)
      expect(seen?.past ?? Number.NaN, `how far start ${String(each)} reaches past the row's right edge`).toBeLessThanOrEqual(0.5)
      expect(seen?.wordsOutside ?? Number.NaN, `how far the words of start ${String(each)} reach outside its box`).toBeLessThanOrEqual(0.5)
      expect(seen?.spill ?? Number.NaN, `how far the content of start ${String(each)} is wider than its box`).toBeLessThanOrEqual(1)
    }
  }

  test('keeps a start as wide as the row whole inside the row, at rest and after a scroll to its edge, in a tall window at 2.6 times the text', async ({
    page
  }) => {
    await openWithStarts(page, 320)
    // Where a start's words wrap to the row's width the start is as wide as the row and has no room to spare. The row's
    // peek (a least width for the start nearest its edge) once made such a start wider than the row, so the case holds
    // that one stands here before it measures: without one it would pass for any row. Each start's width is logged with
    // the row's, so that the run says what stood.
    const widths = await measureStarts(page)
    console.log(`FOOT-STARTS ${test.info().project.name}, 320x${String(TALL_WINDOW)}, text at ${String(WIDE_TEXT)}: ${JSON.stringify(widths)}`)
    const asWide = widths.filter((one) => one.start >= one.row - 0.5).length
    expect(asWide, 'a start as wide as the row stands: the number of starts as wide as the row').toBeGreaterThan(0)
    await expectStartsInTheRow(page)
  })

  test('keeps a start 10 px short of the row whole inside the row, at rest and after a scroll to its edge, in a tall window at 2.6 times the text', async ({
    page
  }) => {
    // Where the first start stays off its width the scene waits for the foot twice and for the place of each start to
    // stand still (each bound 10 s): together more than the runner's default of 30 s. The scene's own limit lets a failing
    // state end at its sentence and not be cut by the runner.
    test.setTimeout(120_000)
    // A window of 480 holds the first start whole beside its row's room. The start's width there is what its words need:
    // the window is wide, so the start ends far short of the row's edge and the row gives it no peek. The row's width
    // there less the window's is what the window's sides take. The window is then set once, to the width at which the row
    // is 10 px wider than that start, and the scene asserts that precondition before the foot's assertions.
    const probe = 480
    await openWithStarts(page, probe)
    const natural = (await measureStarts(page))[0]
    if (natural === undefined) throw new Error('the foot draws no first start')
    expect(natural.row - natural.start, 'the window of 480 holds the first start with room to spare: the row less the start').toBeGreaterThan(10)
    await page.setViewportSize({ width: Math.round(natural.start + 10 + (probe - natural.row)), height: TALL_WINDOW })
    await waitForTheFoot(page)
    const widths = await measureStarts(page)
    console.log(
      `FOOT-STARTS ${test.info().project.name}, ${String(page.viewportSize()?.width ?? 0)}x${String(TALL_WINDOW)}, text at ${String(WIDE_TEXT)}: ${JSON.stringify(widths)}`
    )
    // The precondition is held from the probe's measure: the row here less the first start's natural width. The live
    // start is judged by the assertions that follow, so that a start that the row's peek made wider than the row fails at
    // the assertion that shows it (how far it reaches past the row) and not here. Its live width is held last.
    const roomAtNatural = (widths[0]?.row ?? Number.NaN) - natural.start
    expect(roomAtNatural, 'the row stands 5 to 15 px wider than the first start’s natural width: the row less that width, at least 5').toBeGreaterThanOrEqual(5)
    expect(roomAtNatural, 'the row stands 5 to 15 px wider than the first start’s natural width: the row less that width, at most 15').toBeLessThanOrEqual(15)
    await expectStartsInTheRow(page)
    const short = (widths[0]?.row ?? Number.NaN) - (widths[0]?.start ?? Number.NaN)
    expect(short, 'a first start 5 to 15 px short of the row stands: the row less the first start, at least 5').toBeGreaterThanOrEqual(5)
    expect(short, 'a first start 5 to 15 px short of the row stands: the row less the first start, at most 15').toBeLessThanOrEqual(15)
  })

  test('keeps the control under a held pointer where it is while a focus change asks for the other row', async ({ page }) => {
    await openTerminal(page, 390, 844)
    await takeControl(page)
    const composer = page.getByLabel('Message this session')
    await composer.focus()
    await expect(composer).toBeFocused()
    await keyboard(page, 336)
    const session = page.locator('.m-session')
    await expect(session).toHaveAttribute('data-typing', 'composer')
    const opener = page.getByTestId('composer-form')
    await expect(opener).toBeVisible()
    const box = await opener.boundingBox()
    expect(box).not.toBeNull()
    const x = (box?.x ?? 0) + (box?.width ?? 0) / 2
    const y = (box?.y ?? 0) + (box?.height ?? 0) / 2
    // The foot's top edge and what stands under the pointer, on every frame (at most 600 are kept).
    await page.evaluate(
      ({ px, py }) => {
        const watch = window as unknown as { frames: { top: number; held: boolean }[]; watching: boolean }
        watch.frames = []
        watch.watching = true
        const read = () => {
          const foot = document.querySelector('.m-session > .m-composer')
          const under = document.elementFromPoint(px, py)
          if (foot !== null) {
            watch.frames.push({
              top: Math.round(foot.getBoundingClientRect().top * 10) / 10,
              held: under?.closest('[data-testid="composer-form"]') != null
            })
          }
          if (watch.watching && watch.frames.length < 600) requestAnimationFrame(read)
        }
        requestAnimationFrame(read)
      },
      { px: x, py: y }
    )
    await page.mouse.move(x, y)
    await page.mouse.down()
    // The program's field takes the focus while the pointer is down, which asks for the keys in place of the field.
    const program = page.getByLabel('Type to the program')
    await program.focus()
    await expect(program).toBeFocused()
    await nextFrames(page, 3)
    await expect(session, 'which row stands while the pointer is down').toHaveAttribute('data-typing', 'composer')
    const frames = await page.evaluate(() => {
      const watch = window as unknown as { frames: { top: number; held: boolean }[]; watching: boolean }
      watch.watching = false
      return watch.frames
    })
    expect(frames.length, 'frames read').toBeGreaterThan(3)
    expect(Array.from(new Set(frames.map((frame) => frame.top))), 'the foot’s top edge on each frame').toHaveLength(1)
    expect(
      frames.every((frame) => frame.held),
      'the control stands under the pointer on each frame'
    ).toBe(true)
    // The pointer is let go away from the control, so the press does nothing of its own; the swap comes after.
    await page.mouse.move(x, Math.max(y - 300, 1))
    await page.mouse.up()
    await expect(session, 'the row that the focus asked for, after the release').toHaveAttribute('data-typing', 'program')
    await expect(page.getByRole('group', { name: 'Terminal keys' })).toBeVisible()
  })

  /**
   * Starts the page's watch of the foot's top edge and of whether the point `px`, `py` is over the control that
   * opens the composer's whole form, on every frame (at most 600 are kept).
   */
  function watchFoot(page: Page, point: { px: number; py: number }): Promise<void> {
    return page.evaluate(({ px, py }) => {
      const watch = window as unknown as { frames: { top: number; held: boolean }[]; watching: boolean }
      watch.frames = []
      watch.watching = true
      const read = () => {
        const foot = document.querySelector('.m-session > .m-composer')
        const under = document.elementFromPoint(px, py)
        if (foot !== null) {
          watch.frames.push({
            top: Math.round(foot.getBoundingClientRect().top * 10) / 10,
            held: under?.closest('[data-testid="composer-form"]') != null
          })
        }
        if (watch.watching && watch.frames.length < 600) requestAnimationFrame(read)
      }
      requestAnimationFrame(read)
    }, point)
  }

  /** Ends the watch that `watchFoot` began and returns what it read on each frame. */
  function readFoot(page: Page): Promise<{ top: number; held: boolean }[]> {
    return page.evaluate(() => {
      const watch = window as unknown as { frames: { top: number; held: boolean }[]; watching: boolean }
      watch.watching = false
      return watch.frames
    })
  }

  /**
   * Puts a pointer down on the control that opens the composer's whole form, with the composer's keyboard up and
   * control taken, and gives the focus to the program's field while the pointer is down, which asks for the other
   * row. The control counts its own activations in `window.opened`.
   */
  async function pressOpener(page: Page) {
    await openTerminal(page, 390, 844)
    await takeControl(page)
    const composer = page.getByLabel('Message this session')
    await composer.focus()
    await expect(composer).toBeFocused()
    await keyboard(page, 336)
    const session = page.locator('.m-session')
    await expect(session).toHaveAttribute('data-typing', 'composer')
    const opener = page.getByTestId('composer-form')
    await expect(opener).toBeVisible()
    const box = await opener.boundingBox()
    expect(box).not.toBeNull()
    const x = (box?.x ?? 0) + (box?.width ?? 0) / 2
    const y = (box?.y ?? 0) + (box?.height ?? 0) / 2
    await opener.evaluate((element) => {
      const seen = window as unknown as { opened: number }
      seen.opened = 0
      element.addEventListener('click', () => {
        seen.opened += 1
      })
    })
    await watchFoot(page, { px: x, py: y })
    await page.mouse.move(x, y)
    await page.mouse.down()
    const program = page.getByLabel('Type to the program')
    await program.focus()
    await expect(program).toBeFocused()
    await nextFrames(page, 3)
    await expect(session, 'which row stands while the pointer is down').toHaveAttribute('data-typing', 'composer')
    return { session, opener }
  }

  /** The foot's top edge and the control under the pointer were the same on every frame that `watchFoot` read. */
  async function expectHeld(page: Page): Promise<void> {
    const frames = await readFoot(page)
    expect(frames.length, 'frames read').toBeGreaterThan(3)
    expect(Array.from(new Set(frames.map((frame) => frame.top))), 'the foot’s top edge on each frame').toHaveLength(1)
    expect(
      frames.every((frame) => frame.held),
      'the control stands under the pointer on each frame'
    ).toBe(true)
  }

  /** The control was activated once by the release on it, and stays as that one activation left it. */
  async function expectOpenedOnce(page: Page, opener: ReturnType<Page['getByTestId']>): Promise<void> {
    await expect(opener, 'the action of the control').toHaveAttribute('aria-expanded', 'true')
    await nextFrames(page, 10)
    await expect(opener, 'one activation, not two').toHaveAttribute('aria-expanded', 'true')
    expect(await page.evaluate(() => (window as unknown as { opened: number }).opened), 'activations').toBe(1)
  }

  test('keeps the control under a pointer that is released on it, and its action happens once', async ({ page }) => {
    const { opener } = await pressOpener(page)
    await expectHeld(page)
    await page.mouse.up()
    await expectOpenedOnce(page, opener)
  })

  test('keeps the control under a pointer while another finger is released, and its action happens once at its own release', async ({
    page
  }) => {
    const { session, opener } = await pressOpener(page)
    // A second finger comes down and lifts somewhere else while the first stays down.
    await page.evaluate(() => {
      for (const type of ['pointerdown', 'pointerup']) {
        document.body.dispatchEvent(new PointerEvent(type, { pointerId: 2, pointerType: 'touch', isPrimary: false, bubbles: true }))
      }
    })
    await nextFrames(page, 3)
    await expect(session, 'the other finger frees no row').toHaveAttribute('data-typing', 'composer')
    await expectHeld(page)
    await page.mouse.up()
    await expectOpenedOnce(page, opener)
  })
})
