/**
 * Starting a session from the phone: the control at the end of the sessions place is reached and has
 * the size of a finger, the sheet it opens holds its choices and `Start` whole in the screen or
 * within the sheet's own scroll with no line past the right edge, a start opens the new session's
 * screen on its conversation with the palette of the host's agents and takes no control, a press of
 * a start there ends in the terminal with one launch, and a refusal keeps the sheet and says the
 * host's reason.
 *
 * It runs on both profiles of the phone, at 390 by 844 with the default text and at 320 by 568 with
 * the largest text. The scripted host stands in for native code.
 */

import type { Locator } from '@playwright/test'

import { expect, test, type Page } from './page-errors'

import { SETTLE_MS } from '../src/mobile/session/settle'

import { PRESENTATION_DEADLINE } from './bounds'
import { readNow } from './phone-sizes'
import { pressAtCentre } from './press-at'
import { TAP } from './tap'
import { screenshotPath } from './evidence'
import { androidWindow, keyboard, settled as keyboardSettled } from './keyboard'
import { expectGivingWay, overrunning, roomSums } from './layout'

const LARGEST = 53 / 17
const TARGETS = { ios: 44, android: 48 } as const

const SIZES = [
  { name: 'the default text at 390 by 844', width: 390, height: 844, scale: null },
  { name: 'the largest text at 320 by 568', width: 320, height: 568, scale: LARGEST }
] as const

/** A phone's window and its text: `scale` is the factor on the text, or null for the default. */
interface Size {
  readonly name: string
  readonly width: number
  readonly height: number
  readonly scale: number | null
}
type Surface = keyof typeof TARGETS

/** The window where the row of agent starts is weighed with text at 200 per cent: 320 by 720, which is not a short window. */
const TWICE: Size = { name: 'text at 200 per cent at 320 by 720', width: 320, height: 720, scale: 2 }

/** Opens the sessions place of the phone at `size`, with the text scaled where the size says so. */
async function openPlace(page: Page, surface: Surface, size: Size): Promise<void> {
  if (size.scale !== null) {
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
    }, size.scale)
  }
  await page.setViewportSize({ width: size.width, height: size.height })
  await page.goto(`/harness.html?surface=${surface}&tab=sessions`)
  await page.waitForSelector('.m-shell')
}

/** Waits until the sheet has stopped moving: its top has not changed for five frames. */
async function settled(page: Page): Promise<void> {
  await page.evaluate(
    () =>
      new Promise<void>((resolve) => {
        let last = Number.NaN
        let still = 0
        const look = (): void => {
          const top = document.querySelector('[data-testid="sheet"]')?.getBoundingClientRect().top ?? Number.NaN
          still = top === last ? still + 1 : 0
          last = top
          if (still >= 5) resolve()
          else requestAnimationFrame(look)
        }
        requestAnimationFrame(look)
      })
  )
}

/** Whether a touch at the centre of `locator` reaches it or something inside it. */
function reached(locator: Locator): Promise<boolean> {
  return locator.evaluate((element) => {
    const box = element.getBoundingClientRect()
    const hit = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2)
    return hit !== null && element.contains(hit)
  })
}

/** Whether the whole of `locator` lies inside the screen. */
function whole(locator: Locator): Promise<boolean> {
  return locator.evaluate((element) => {
    const box = element.getBoundingClientRect()
    return box.left >= 0 && box.top >= 0 && box.right <= window.innerWidth && box.bottom <= window.innerHeight
  })
}

/** Opens the sheet from the control and waits until it is at rest. */
async function openSheet(page: Page): Promise<void> {
  await page.getByTestId('new-session-control').click()
  await expect(page.getByTestId('sheet')).toHaveAttribute('data-open', 'true')
  await settled(page)
}

/**
 * Starts a session from the sheet, as a person does, where the host serves the new session no conversation: the
 * session opens on its conversation, which holds the palette of the host's agents, and nothing is taken. The host
 * offers `agents` agents, or all of them with null.
 */
async function startSession(page: Page, surface: Surface, size: Size, agents: number | null): Promise<void> {
  await openPlace(page, surface, size)
  await page.evaluate((count) => {
    window.krTestHost?.withDefaultShell('managed', 'default')
    window.krTestHost?.offerAgents(count)
  }, agents)
  await openSheet(page)
  await page.getByRole('button', { name: 'Start' }).click()
  await expect(page.locator('[data-pane]').first()).toHaveAttribute('data-pane', 'semantic')
  await expect(page.getByRole('group', { name: 'Terminal shortcuts' })).toBeVisible()
}

/** After a start, the person chooses the terminal and takes control: the row of agents stands at the ready prompt. */
async function reachTheRow(page: Page): Promise<void> {
  await page.getByRole('tab', { name: 'Terminal' }).click()
  const take = page.getByRole('switch', { name: 'Take control' })
  await expect(take).toBeEnabled()
  await take.click()
  await expect(page.getByRole('switch', { name: 'Take control', checked: true })).toBeVisible()
}

for (const surface of ['ios', 'android'] as const) {
  for (const size of SIZES) {
    test(`reaches the control and the sheet's choices and Start, ${size.name}, ${surface}`, async ({ page }) => {
      const target = TARGETS[surface]
      await openPlace(page, surface, size)

      const control = page.getByTestId('new-session-control')
      await expect(control).toBeVisible()
      await expect(control).toHaveAttribute('aria-label', 'New session')
      const box = await control.boundingBox()
      expect(box?.width ?? 0, 'the control is a finger wide').toBeGreaterThanOrEqual(target)
      expect(box?.height ?? 0, 'the control is a finger tall').toBeGreaterThanOrEqual(target)
      // On the trailing side of the place: its centre is in the right half of the screen.
      expect((box?.x ?? 0) + (box?.width ?? 0) / 2, 'the control is at the end of the place').toBeGreaterThan(
        size.width / 2
      )
      expect(await reached(control), 'a touch at its centre reaches it').toBe(true)
      expect(await overrunning(page, '.pl-place'), 'no line of the place passes the right edge').toEqual([])

      await openSheet(page)
      const sheet = page.getByTestId('new-session-sheet')
      await expect(sheet).toBeVisible()
      await expect(page.getByRole('radiogroup', { name: 'Start in' })).toBeVisible()
      // The newest folder is chosen at first, and the default folder stands last: it is chosen only
      // where the list holds no folder.
      const radios = page.getByRole('radiogroup', { name: 'Start in' }).getByRole('radio')
      await expect(radios.last()).toHaveAccessibleName('Default folder')
      await expect(radios.first()).toBeChecked()

      // Every choice, the switch and Start are whole in the screen, or the sheet's own scroll brings
      // them in, and a touch at the centre of each reaches it.
      const choices = sheet.locator('.ns-choice')
      expect(await choices.count()).toBeGreaterThan(0)
      const stops: { name: string; locator: Locator }[] = []
      for (let index = 0; index < (await choices.count()); index += 1) {
        stops.push({ name: `choice ${String(index + 1)}`, locator: choices.nth(index) })
      }
      stops.push({ name: 'the switch row', locator: page.getByTestId('new-session-window') })
      stops.push({ name: 'Start', locator: page.getByRole('button', { name: 'Start' }) })
      for (const stop of stops) {
        await stop.locator.scrollIntoViewIfNeeded()
        expect(await whole(stop.locator), `${stop.name} is whole in the screen`).toBe(true)
        expect(await reached(stop.locator), `a touch at the centre of ${stop.name} reaches it`).toBe(true)
        const reach = await stop.locator.boundingBox()
        expect(reach?.height ?? 0, `${stop.name} is a finger tall`).toBeGreaterThanOrEqual(target)
      }

      expect(await overrunning(page, '[data-testid="new-session-sheet"]'), 'no line of the sheet passes the right edge').toEqual([])
      expect(await overrunning(page, '[data-testid="sheet"]')).toEqual([])
      await page.screenshot({ path: screenshotPath(`kr-phone-new-session-${surface}-${String(size.width)}-${test.info().project.name}`) })
    })
  }
}

for (const surface of ['ios', 'android'] as const) {
  test(`keeps a row's words apart from its edge and from its check, the default text at 390 by 844, ${surface}`, async ({
    page
  }) => {
    await openPlace(page, surface, SIZES[0])
    await openSheet(page)
    const sheet = page.getByTestId('new-session-sheet')
    // A choice: its words stand in from the row's edge by the inset, and the check stands off them.
    const choice = await sheet.locator('.ns-choice').first().evaluate((row) => {
      const style = getComputedStyle(row)
      const edge = row.getBoundingClientRect()
      const words = row.querySelector('.ms-row-text')?.getBoundingClientRect()
      const check = row.querySelector('.ns-check')?.getBoundingClientRect()
      return {
        paddingStart: Number.parseFloat(style.paddingInlineStart),
        paddingEnd: Number.parseFloat(style.paddingInlineEnd),
        gap: Number.parseFloat(style.columnGap),
        wordsFromEdge: words === undefined ? Number.NaN : words.left - edge.left,
        wordsFromCheck: words === undefined || check === undefined ? Number.NaN : check.left - words.right
      }
    })
    expect(choice.paddingStart, 'a row has an inset at its start').toBeGreaterThan(0)
    expect(choice.paddingEnd, 'a row has an inset at its end').toBeGreaterThan(0)
    expect(choice.gap, 'a row has a gap between its words and its check').toBeGreaterThan(0)
    expect(choice.wordsFromEdge, 'the words stand in from the row’s edge by the inset').toBeCloseTo(choice.paddingStart, 0)
    expect(choice.wordsFromCheck, 'the check stands off the words by the gap').toBeCloseTo(choice.gap, 0)
    // The switch's row keeps the same inset.
    const inset = await page
      .getByTestId('new-session-window')
      .evaluate((row) => Number.parseFloat(getComputedStyle(row).paddingInlineStart))
    expect(inset, 'the switch row has an inset at its start').toBeGreaterThan(0)
  })
}

for (const surface of ['ios', 'android'] as const) {
  test(`opens the new session's screen after a start, ${surface}`, async ({ page }) => {
    await openPlace(page, surface, SIZES[0])
    await page.evaluate(() => {
      window.krTestHost?.withDefaultShell('managed', 'default')
    })
    await openSheet(page)
    // The folder that is chosen at first: the path on its row, or none for the default folder.
    const chosen = await page
      .getByRole('radio', { checked: true })
      .evaluate((radio) => radio.closest('label')?.getAttribute('title') ?? null)
    await page.getByRole('button', { name: 'Start' }).click()

    await expect(page.locator('.m-session')).toBeVisible()
    await expect(page.getByTestId('sheet')).toHaveCount(0)
    const sent = await page.evaluate(() =>
      (window.krTestHost?.sessionCreates ?? []).map((each) => ({ cwd: each.cwd, presentation: each.presentation }))
    )
    // The request carries the folder that was chosen, and the switch is off at first.
    expect(sent).toEqual([{ cwd: chosen, presentation: 'invisible' }])
  })

  test(`closes the sheet and says so once where it is not known whether a session started, ${surface}`, async ({
    page
  }) => {
    await openPlace(page, surface, SIZES[0])
    await page.evaluate(() => {
      window.krTestHost?.withDefaultShell('managed', 'default')
      window.krTestHost?.withCreateAnswer('unknown')
    })
    await openSheet(page)
    await page.getByRole('button', { name: 'Start' }).click()

    await expect(page.getByTestId('sheet')).toHaveCount(0)
    await expect(
      page.locator('.toast-text', { hasText: 'Not known whether the session started. The list shows it if it did.' })
    ).toBeVisible()
    await expect(page.getByText('The session was not started')).toHaveCount(0)
    await expect(page.locator('.m-session')).toHaveCount(0)
    const asked = await page.evaluate(() => window.krTestHost?.sessionCreates.length)
    expect(asked, 'the one request was the only one').toBe(1)
  })

  test(`says the reason that the host's receipt carries after a refusal, ${surface}`, async ({ page }) => {
    await openPlace(page, surface, SIZES[0])
    await page.evaluate(() => {
      window.krTestHost?.withDefaultShell('managed', 'default')
      window.krTestHost?.withCreateAnswer('refused')
    })
    await openSheet(page)
    await page.getByRole('button', { name: 'Start' }).click()

    const sheet = page.getByTestId('new-session-sheet')
    await expect(sheet.getByText('The session was not started')).toBeVisible()
    await expect(sheet).toContainText('This computer is at its limit of sessions.')
    await expect(sheet).not.toContainText('The host refused that.')
    await expect(page.getByRole('button', { name: 'Start' })).toBeEnabled()
    await expect(page.locator('.m-session')).toHaveCount(0)
  })

  test(`opens the session and says that the terminal window did not open, ${surface}`, async ({ page }) => {
    await openPlace(page, surface, SIZES[0])
    await page.evaluate(() => {
      window.krTestHost?.withDefaultShell('managed', 'default')
      window.krTestHost?.withCreateAnswer('window_failed')
    })
    await openSheet(page)
    await page.getByRole('switch', { name: 'Window on the computer' }).click()
    await page.getByRole('button', { name: 'Start' }).click()

    await expect(page.locator('.m-session')).toBeVisible()
    await expect(
      page.locator('.toast-text', { hasText: 'The terminal window did not open on the computer.' })
    ).toBeVisible()
  })

  test(`cannot be dragged away while its start is out, ${surface}`, async ({ page }) => {
    await openPlace(page, surface, SIZES[0])
    await page.evaluate(() => {
      window.krTestHost?.withDefaultShell('managed', 'default')
      window.krTestHost?.withCreateAnswer('held')
    })
    await openSheet(page)
    const sheet = page.getByTestId('sheet')
    const before = await sheet.boundingBox()
    await page.getByRole('button', { name: 'Start' }).click()
    await expect(page.getByRole('button', { name: 'Starting…' })).toBeDisabled()

    // A drag down from the grip, far enough to dismiss the sheet when it may be dismissed.
    const grip = await page.getByTestId('sheet-grip').boundingBox()
    if (grip === null || before === null) throw new Error('the sheet and its grip are on the screen')
    const x = grip.x + grip.width / 2
    const y = grip.y + grip.height / 2
    await page.mouse.move(x, y)
    await page.mouse.down()
    await page.mouse.move(x, y + 300, { steps: 12 })
    await page.mouse.up()
    await settled(page)

    const after = await sheet.boundingBox()
    expect(Math.abs((after?.y ?? Number.NaN) - before.y), 'the sheet did not move').toBeLessThan(1)
    await expect(sheet).toHaveAttribute('data-open', 'true')

    // The host answers at last: the sheet closes into the new session.
    await page.evaluate(() => {
      window.krTestHost?.answerHeldCreates()
    })
    await expect(page.locator('.m-session')).toBeVisible()
  })

  for (const size of SIZES) {
    test(`opens a started session on its conversation with the palette and both agents reached, ${size.name}, ${surface}`, async ({
      page
    }) => {
      // Nothing is pressed after Start: the conversation shows, with the palette of the host's agents, and nothing is taken.
      await startSession(page, surface, size, 2)
      const palette = page.getByRole('group', { name: 'Terminal shortcuts' })
      await expect(palette.getByRole('button')).toHaveText(['Try Claude Code', 'Try Codex CLI'])
      for (const name of ['Try Claude Code', 'Try Codex CLI']) {
        const control = palette.getByRole('button', { name })
        await control.scrollIntoViewIfNeeded()
        await expect.poll(() => reached(control), { message: `a touch at the centre of ${name}` }).toBe(true)
      }
      const takes = await page.evaluate(
        () => window.krTestHost?.terminalViews.flatMap((view) => view.inputs).filter((input) => input.kind === 'take').length ?? 0
      )
      expect(takes, 'opening on the conversation takes no control').toBe(0)
    })

    test(`reaches the row of agents in the terminal once the person takes control, ${size.name}, ${surface}`, async ({
      page
    }) => {
      await startSession(page, surface, size, 2)
      await reachTheRow(page)
      // A session started here has no composer field (the host serves it no conversation), so it has nothing to
      // count the lines of and is not in the low-room state at any size: the row, which gives way first in low
      // room, stands at the largest text as at the default.
      await expect(page.locator('.m-session')).not.toHaveAttribute('data-low-room')
      const row = page.getByRole('group', { name: 'Terminal shortcuts' })
      await expect(row).toBeVisible()
      await expect(row.getByRole('button')).toHaveText(['Try Claude Code', 'Try Codex CLI'])
      // The room's own check, with the row standing as a part of the foot and before any scroll of ours: nothing of
      // the foot is cut, covered or out of reach at this size.
      await expectGivingWay(page, await roomSums(page), `a started session with the row of agents, ${size.name}`)
      for (const name of ['Try Claude Code', 'Try Codex CLI']) {
        const control = row.getByRole('button', { name })
        await control.scrollIntoViewIfNeeded()
        await expect.poll(() => reached(control), { message: `a touch at the centre of ${name}` }).toBe(true)
      }
    })

    // The launch cases: a press on a start of the palette ends in the terminal with a launch requested. A palette that
    // comes where nothing of it stood takes no press for its settle time, so each case waits that time out once the
    // starts are live.
    test(`launches once from a press on the palette and ends in the terminal, ${size.name}, ${surface}`, async ({ page }) => {
      await startSession(page, surface, size, 2)
      const palette = page.getByRole('group', { name: 'Terminal shortcuts' })
      const start = palette.getByRole('button', { name: 'Try Claude Code' })
      await expect(start).toBeEnabled()
      await page.waitForTimeout(SETTLE_MS + 100)
      await start.click()
      await expect(page.locator('[data-pane]').first()).toHaveAttribute('data-pane', 'terminal')
      await expect.poll(() => page.evaluate(() => window.krTestHost?.launches.length ?? 0)).toBe(1)
      await page.waitForTimeout(500)
      const launches = await page.evaluate(() => window.krTestHost?.launches.map((launch) => launch.command) ?? [])
      expect(launches).toEqual([{ arguments: ['claude'] }])
      const takes = await page.evaluate(
        () => window.krTestHost?.terminalViews.flatMap((view) => view.inputs).filter((input) => input.kind === 'take').length ?? 0
      )
      expect(takes, 'control was taken once, by the press').toBe(1)
      await expect(page.getByRole('switch', { name: 'Take control', checked: true })).toBeVisible()
      // The focus goes where the person turns to the program next, once the row of starts has left.
      await expect
        .poll(() => page.evaluate(() => document.activeElement?.hasAttribute('data-program-keyboard') === true), {
          message: "the focus is on the program's keyboard after the launch"
        })
        .toBe(true)
    })

    test(`launches from a start pressed from the keyboard, ${size.name}, ${surface}`, async ({ page }) => {
      await startSession(page, surface, size, 2)
      const start = page.getByRole('group', { name: 'Terminal shortcuts' }).getByRole('button', { name: 'Try Claude Code' })
      await expect(start).toBeEnabled()
      await page.waitForTimeout(SETTLE_MS + 100)
      await start.focus()
      await page.keyboard.press('Enter')
      await expect(page.locator('[data-pane]').first()).toHaveAttribute('data-pane', 'terminal')
      await expect.poll(() => page.evaluate(() => window.krTestHost?.launches.length ?? 0)).toBe(1)
      // A start that was pressed from the keyboard leaves the focus where a press does: on the program's keyboard.
      await expect
        .poll(() => page.evaluate(() => document.activeElement?.hasAttribute('data-program-keyboard') === true), {
          message: "the focus is on the program's keyboard after the launch"
        })
        .toBe(true)
    })
  }

  test.describe(`manual Terminal launches at the largest text, ${surface}`, () => {
    test.use({ hasTouch: true })

    for (const action of ['tap', 'Enter'] as const) {
      test(`launches once with ${action} and returns to the new session in the list`, async ({ page }) => {
        await startSession(page, surface, SIZES[1], 2)
        await reachTheRow(page)
        await expect(page.locator('.m-session')).not.toHaveAttribute('data-low-room')
        const row = page.getByTestId('launch-chips')
        const start = row.getByRole('button', { name: 'Try Claude Code' })
        await expect(start).toBeEnabled()
        await start.scrollIntoViewIfNeeded()
        await expect.poll(() => reached(start)).toBe(true)
        // The row rejects presses that begin within SETTLE_MS of its appearance.
        const ready = await page.evaluate((delay) => performance.now() + delay, SETTLE_MS)
        await page.waitForFunction((time) => performance.now() >= time, ready)
        const id = await page.evaluate(() => window.krTestHost?.terminalViews[0]?.sessionId)
        if (!id) throw new Error('Missing terminal session')
        const presses = () => page.evaluate(() => window.krTestHost?.shortcutPresses)
        expect(await presses()).toEqual([])
        if (action === 'tap') await start.tap()
        else {
          await start.focus()
          await page.keyboard.press('Enter')
        }
        await expect(row).toHaveCount(0)
        await expect(page.getByRole('tab', { name: 'Terminal' })).toHaveAttribute('aria-selected', 'true')
        const keyboard = page.getByRole('textbox', { name: 'Type to the program' })
        await expect(keyboard).toBeEnabled()
        if (action === 'Enter') await expect(keyboard).toBeFocused()
        await expect.poll(() => page.evaluate(() => window.krTestHost?.launches)).toEqual([
          expect.objectContaining({ sessionId: id, command: { arguments: ['claude'] } })
        ])
        await page.getByRole('button', { name: /^Back to sessions/ }).click()
        await expect(page.locator(`.pl-row[data-session="${id}"]`)).toBeVisible()
        await expect(page.locator('.m-session')).toHaveCount(0)
        expect(await presses()).toEqual([0])
        expect(await page.evaluate(() => window.krTestHost?.sessionCreates)).toHaveLength(1)
      })
    }
  })

  // The row's edge at 200 per cent text: where the row holds more than it shows, its edge cuts one control part way,
  // so that a part of the next one is in sight and a part is out of it, never a clean cut at a control's end. The
  // session has no composer field, so 320 by 720 is not its low-room state and the row stands.
  test(`shows that more agents follow at the row's edge at 320 by 720 with text at 200 per cent, ${surface}`, async ({
    page
  }) => {
    await startSession(page, surface, TWICE, null)
    await reachTheRow(page)
    await expect(page.locator('.m-session')).not.toHaveAttribute('data-low-room')
    const row = page.getByRole('group', { name: 'Terminal shortcuts' })
    await expect(row).toBeVisible()
    await expect(row.getByRole('button').first()).toBeEnabled()
    const read = await row.evaluate((node) => ({
      scrolls: node.scrollWidth > node.clientWidth + 1,
      scrolled: node.scrollLeft,
      edge: node.getBoundingClientRect().right,
      controls: Array.from(node.querySelectorAll('button')).map((child) => {
        const box = child.getBoundingClientRect()
        return { left: Math.round(box.left), right: Math.round(box.right) }
      })
    }))
    console.log(
      `AGENT-ROW ${test.info().project.name}, ${surface}, 320x720, text at 200%: edge ${Math.round(read.edge)}, controls ${JSON.stringify(read.controls)}`
    )
    expect(read.scrolls, 'the controls are wider than the row').toBe(true)
    expect(read.scrolled, 'the row is at its start').toBe(0)
    // At least 12 px of the control in sight and 12 px of it out of sight, either side of the edge.
    const cut = read.controls.filter((box) => box.left <= read.edge - 12 && box.right >= read.edge + 12)
    expect(cut, 'the controls the row’s edge cuts part way').toHaveLength(1)
  })

  test(`takes no control by itself in a session opened from the list, ${surface}`, async ({ page }) => {
    await openPlace(page, surface, SIZES[0])
    await page.evaluate(() => {
      window.krTestHost?.offerAgents(2)
    })
    await page.locator('.pl-row[data-session]').first().click()
    await expect(page.locator('.m-session')).toBeVisible()
    await page.getByRole('tab', { name: 'Terminal' }).click()
    const take = page.getByRole('switch', { name: 'Take control' })
    await expect(take).toBeEnabled()
    // Give a take the screen would make by itself the time to show.
    await page.evaluate(
      () =>
        new Promise<void>((resolve) => {
          let frames = 0
          const look = (): void => {
            frames += 1
            if (frames >= 12) setTimeout(resolve, 200)
            else requestAnimationFrame(look)
          }
          requestAnimationFrame(look)
        })
    )
    await expect(page.getByRole('switch', { name: 'Take control', checked: false })).toBeVisible()
    const takes = await page.evaluate(
      () => window.krTestHost?.terminalViews.flatMap((view) => view.inputs).filter((input) => input.kind === 'take').length
    )
    expect(takes, 'no take was made by the screen').toBe(0)
    // The row of agents follows control: it stands in its place, dimmed, and nothing in it is pressed.
    const dimmed = page.getByRole('group', { name: 'Terminal shortcuts' }).getByRole('button')
    await expect(dimmed).toHaveText(['Try Claude Code', 'Try Codex CLI'])
    for (const control of await dimmed.all()) await expect(control).toBeDisabled()
  })

  test(`asks for a window when the switch is on, and keeps the switch for the next start, ${surface}`, async ({
    page
  }) => {
    await openPlace(page, surface, SIZES[0])
    await openSheet(page)
    const toggle = page.getByRole('switch', { name: 'Window on the computer' })
    await expect(toggle).toHaveAttribute('aria-checked', 'false')
    await toggle.click()
    await expect(toggle).toHaveAttribute('aria-checked', 'true')
    await page.getByRole('button', { name: 'Start' }).click()
    await expect(page.locator('.m-session')).toBeVisible()
    const presentation = await page.evaluate(() => window.krTestHost?.sessionCreates.at(-1)?.presentation)
    expect(presentation).toBe('terminal')

    // The choice is this phone's: the application read again finds the switch where it was left.
    await openPlace(page, surface, SIZES[0])
    await openSheet(page)
    await expect(page.getByRole('switch', { name: 'Window on the computer' })).toHaveAttribute(
      'aria-checked',
      'true'
    )
  })

  test(`keeps the sheet and says the host's reason after a refusal, ${surface}`, async ({ page }) => {
    await openPlace(page, surface, SIZES[0])
    await page.evaluate(() => {
      window.krTestHost?.withDefaultShell('managed', 'default')
      window.krTestHost?.withoutQualifiedShell()
    })
    await openSheet(page)
    await page.getByRole('button', { name: 'Start' }).click()

    const sheet = page.getByTestId('new-session-sheet')
    await expect(sheet.getByText('The session was not started')).toBeVisible()
    await expect(sheet).toContainText(/qualified shell/)
    await expect(page.getByTestId('sheet')).toHaveAttribute('data-open', 'true')
    await expect(page.getByRole('button', { name: 'Start' })).toBeEnabled()
    expect(await overrunning(page, '[data-testid="new-session-sheet"]')).toEqual([])
    await expect(page.locator('.m-session')).toHaveCount(0)
  })
}

test.describe('a draft in a new session', () => {
  test.use({ hasTouch: true, reducedMotion: 'reduce' })

  for (const surface of ['ios', 'android'] as const) {
    test(`keeps the same draft after switching tabs and tapping /help on ${surface}`, async ({ page }) => {
      test.setTimeout(45_000)
      await startSession(page, surface, SIZES[1], 2)
      const field = page.getByRole('textbox', { name: 'Message this session' })
      const chat = page.getByRole('tab', { name: 'Chat', exact: true })
      const terminal = page.getByRole('tab', { name: 'Terminal', exact: true })
      const palette = page.getByRole('group', { name: 'Terminal shortcuts' })
      const tapEntry = async (entry: Locator) => {
        await expect(entry).toBeEnabled()
        await entry.scrollIntoViewIfNeeded()
        // Neither a start nor a command accepts a touch that began as its list appeared.
        const ready = await page.evaluate((delay) => performance.now() + delay, SETTLE_MS)
        await page.waitForFunction((time) => performance.now() >= time, ready)
        await entry.tap()
      }
      await expect(field).toHaveCount(0)
      await expect(palette.getByRole('button')).toHaveText(['Try Claude Code', 'Try Codex CLI'])
      await tapEntry(palette.getByRole('button', { name: 'Try Claude Code' }))
      await expect(terminal).toHaveAttribute('aria-selected', 'true')
      await expect(page.getByRole('switch', { name: 'Take control', checked: true })).toBeVisible()
      await expect.poll(() => page.evaluate(() => window.krTestHost!.launches.length)).toBe(1)

      // The scripted host records a launch. Report the agent the host now sees in that session.
      const { sessionId, instance } = await page.evaluate(() => {
        const host = window.krTestHost!
        const { sessionId } = host.launches[0]
        host.setForeground(sessionId, 'Claude Code')
        const instance = host.records.restartAgent(sessionId)
        host.records.bindPlugin(sessionId, 'kalareach/claude-code')
        host.records.setTerminalCommands(sessionId, 'listed')
        host.records.beginWith(sessionId, 'thread.started', 'The conversation began.')
        host.setConnected(true)
        return { sessionId, instance }
      })
      await expect(field).toBeVisible({ timeout: 15_000 })
      await chat.tap()
      await expect(page.getByTestId('palette-commands-heading')).toHaveText('Claude Code commands')
      await expect(palette).toHaveCount(0)
      await expect(page.locator('.toast')).toHaveCount(0, { timeout: 15_000 })
      const help = page.getByTestId('palette-commands').getByRole('button', { name: /\/help/ })
      await expect(help).toHaveAccessibleDescription('Shows Terminal')

      const resize = async (up: boolean) => {
        if (surface === 'android') await androidWindow(page, up ? 308 : 568, up)
        else await keyboard(page, up ? 260 : 0)
        await keyboardSettled(page)
      }
      const drafts = () => page.evaluate(() => window.krTestHost!.drafts.all())
      const text = 'check the draft'
      await field.tap()
      await expect(field).toBeFocused()
      await resize(true)
      await page.keyboard.type(text)
      const saved = { sessionId, applicationInstanceId: instance, text }
      await expect.poll(drafts).toMatchObject([saved])
      const [{ id }] = await drafts()
      await field.evaluate((node: HTMLTextAreaElement) => node.setSelectionRange(2, 8))
      await terminal.tap()
      await resize(false)
      await expect(page.getByTestId('mobile-terminal')).toBeVisible()
      await chat.tap()
      await expect(field).toHaveValue(text)
      expect(await field.evaluate((node: HTMLTextAreaElement) => [node.selectionStart, node.selectionEnd])).toEqual([2, 8])
      expect(await drafts()).toMatchObject([{ ...saved, id }])

      await tapEntry(help)
      await expect(terminal).toHaveAttribute('aria-selected', 'true')
      await expect(page.getByTestId('mobile-terminal')).toBeVisible()
      await chat.tap()
      await expect(field, 'the draft survives /help').toHaveValue(text)
      await field.tap()
      await expect(field).toBeFocused()
      await resize(true)
      await page.keyboard.press('Control+End')
      await page.keyboard.press('End')
      await page.keyboard.type('!')
      await expect(field).toHaveValue(text + '!')
      await expect.poll(drafts).toMatchObject([{ ...saved, id, text: text + '!' }])

      const effects = await page.evaluate(() => {
        const host = window.krTestHost!
        return {
          creates: host.sessionCreates.length,
          launches: host.launches.map((launch) => launch.command),
          presses: host.shortcutPresses.length,
          inputs: host.terminalViews.flatMap((view) => view.inputs.map((input) => input.kind)),
          sends: host.promptParams.length + host.queuedParams.length + host.submissions
        }
      })
      expect([['take'], ['take', 'release']]).toContainEqual(effects.inputs)
      expect(effects).toMatchObject({ creates: 1, launches: [{ arguments: ['claude'] }], presses: 1, sends: 0 })
    })
  }
})

test.describe('Start during a folder refresh', () => {
  test.use({ hasTouch: true, reducedMotion: 'reduce', serviceWorkers: 'block' })

  for (const removed of [false, true]) {
    test(removed ? 'requires a fresh press after the folder disappears' : 'starts once in the retained folder',
      async ({ page, context, browserName, baseURL }) => {
        const outside: string[] = []
        const origin = new URL(baseURL ?? '').origin
        if (!/^http:\/\/localhost:\d+$/.test(origin)) throw new Error('Expected a local harness')
        await context.route('**/*', route => {
          const request = route.request()
          if (request.method() === 'GET' && new URL(request.url()).origin === origin) return route.continue()
          outside.push('request')
          return route.abort()
        })
        page.on('popup', () => outside.push('popup'))
        page.on('websocket', () => outside.push('socket'))
        const touch = browserName === 'chromium'
        await openPlace(page, touch ? 'android' : 'ios', SIZES[0])
        const rows = page.locator('.pl-row[data-session]')
        await expect(rows).toHaveCount(3)
        const revision = await page.evaluate(() => {
          const host = window.krTestHost
          if (!host || '__TAURI_INTERNALS__' in window) throw new Error('Expected the scripted host')
          host.withCreateAnswer('refused')
          return host.connectionHistory().at(-1)!.revision
        })
        await openSheet(page)
        const sheet = page.getByRole('dialog', { name: 'New session', exact: true })
        await expect(sheet).toHaveAttribute('data-presentation', 'here', { timeout: PRESENTATION_DEADLINE })
        const folder = sheet.getByRole('radio', { name: 'kalareach', exact: true })
        const start = sheet.getByRole('button', { name: 'Start', exact: true })
        const chosen = '/Users/rs/work/kalareach'
        await expect(sheet.getByRole('radio')).toHaveCount(4)
        await expect(folder).not.toBeChecked()
        await expect(folder).toHaveAccessibleDescription(chosen)
        await folder.tap()
        await expect(folder).toBeChecked()
        await expect(start).toBeEnabled()
        await expect(start).toBeInViewport({ ratio: 1 })
        await page.evaluate(async () => { await document.fonts.ready })
        await expect.poll(() => reached(start)).toBe(true)

        // The third new folder displaces the selected path from the five most recent folders.
        const held = await start.evaluateHandle((button, count) => {
          const host = window.krTestHost!
          const list = host.hold('sessionList')
          host.addSessions(count)
          const events: string[] = []
          for (const type of ['pointerdown', 'pointerup', 'pointercancel']) {
            button.addEventListener(type, event => {
              if (event.isTrusted && event instanceof PointerEvent) {
                const hit = button.contains(document.elementFromPoint(event.clientX, event.clientY))
                events.push(hit ? event.type + '-' + event.pointerType : 'miss')
              }
            }, true)
          }
          return { list, events }
        }, removed ? 3 : 2)
        await readNow(page)
        await expect.poll(() => held.evaluate(h => h.list.count)).toBeGreaterThan(0)
        const pointer = touch ? 'touch' : 'mouse'
        const client = touch ? await context.newCDPSession(page) : null
        const creates = () => page.evaluate(() => window.krTestHost!.sessionCreates)
        try {
          if (client) {
            const box = await start.boundingBox()
            if (!box) throw new Error('Missing Start')
            const point = { x: box.x + box.width / 2, y: box.y + box.height / 2, id: 1 }
            await client.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [point] })
          } else await pressAtCentre(page, start, 'Start')
          await expect.poll(() => held.evaluate(h => h.events)).toEqual(['pointerdown-' + pointer])
          await held.evaluate(h => h.list.release())
          await expect(rows).toHaveCount(removed ? 6 : 5)
          await expect(sheet.getByRole('radio')).toHaveCount(6)
          await expect(folder).toHaveCount(removed ? 0 : 1)
          await expect(removed ? sheet.getByRole('radio', { name: 'Default folder' }) : folder).toBeChecked()
          await page.waitForTimeout(TAP)
          expect(await creates()).toEqual([])
          if (client) await client.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] })
          else await page.mouse.up()
          await expect.poll(() => held.evaluate(h => h.events)).toEqual(['pointerdown-' + pointer, 'pointerup-' + pointer])
        } finally {
          await client?.detach()
          await held.dispose()
        }

        const refusal = sheet.locator('.banner').filter({ hasText: 'This computer is at its limit of sessions.' })
        const next = '/Users/rs/work/project-1'
        if (removed) {
          await page.waitForTimeout(TAP)
          const requests = (await creates()).map(request => request.cwd)
          expect(requests, 'A stale release must not start in the default folder').toEqual([])
          await expect(refusal).toHaveCount(0)
          const replacement = sheet.getByRole('radio', { name: 'project-1', exact: true })
          await expect(replacement).toHaveAccessibleDescription(next)
          await replacement.tap()
          await expect(replacement).toBeChecked()
          expect(await creates()).toEqual([])
          if (touch) await start.tap()
          else await start.click()
        }
        await expect(refusal).toBeVisible()
        await expect(start).toBeEnabled()
        await page.waitForTimeout(TAP)
        expect(await creates()).toEqual([{
          environment_id: '3f1a2c40-11aa-4b2c-9d3e-000000000001', cwd: removed ? next : chosen,
          presentation: 'invisible', shell: null, shell_mode: 'managed', dimensions: null, worker_profile: 'desktop_bound',
          environment_snapshot: [], palette: null, terminal: null,
          launch_profile: { startup: 'host_default', fenced_launch: true, command_integrations: [] }
        }])
        expect(await page.evaluate(() => {
          const host = window.krTestHost!
          return [host.connectionHistory().at(-1)!.revision, host.standings.opens.length, host.launches.length,
            host.submissions, host.usedHosts.length, host.forgottenHosts.length, host.terminalViews.length]
        })).toEqual([revision, 0, 0, 0, 0, 0, 0])
        expect(outside).toEqual([])
      })
  }
})
