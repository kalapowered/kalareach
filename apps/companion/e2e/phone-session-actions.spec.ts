/**
 * What a person does inside a session on the phone: one press starts each agent the host offers at a
 * ready prompt, and one control closes the session after a question.
 *
 * Each case runs at the narrowest phone with the largest text and at a common phone with the default
 * text. The host offers two agents and the person has taken control of the terminal, which is where
 * the row of controls stands.
 */

import type { Locator } from '@playwright/test'
import { platform } from 'node:os'

import { expect, test, type Page } from './page-errors'

import { SETTLE_MS } from '../src/mobile/session/settle'
import { androidWindow } from './keyboard'
import { overrunning } from './layout'
import { SCREENS, TARGET, TEXTS, withSystemTextScale } from './phone-sizes'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** The two sizes the cases run at: a common phone at the default text, the narrowest at the largest. */
const SIZES = [
  { screen: SCREENS[0], text: TEXTS[0] },
  { screen: SCREENS[1], text: TEXTS[1] }
] as const

/** The two phone surfaces: each has its own target size, and each shows the same controls. */
const SURFACES = ['ios', 'android'] as const

type Size = (typeof SIZES)[number]
type Surface = (typeof SURFACES)[number]

const labelOf = (surface: Surface, size: Size): string =>
  `${surface}, ${size.screen.name} at ${size.text.name}`

/** Opens the session on its terminal with the person in control, and the host offering `agents`. */
async function openInControl(page: Page, surface: Surface, size: Size, agents: number): Promise<void> {
  await withSystemTextScale(page, size.text.scale)
  await page.setViewportSize({ width: size.screen.width, height: size.screen.height })
  await page.goto(`/harness.html?surface=${surface}&session=${SESSION}`)
  await page.waitForFunction(() => window.krTestHost !== undefined)
  await page.evaluate((count) => {
    window.krTestHost?.offerAgents(count)
  }, agents)
  await page.getByRole('tab', { name: 'Terminal' }).click()
  await page.getByRole('switch', { name: 'Take control' }).click()
  await expect(page.getByRole('switch', { name: 'Take control', checked: true })).toBeVisible()
}

/**
 * Waits until a control of the row is live and its settle time is over. A row's place that comes where nothing of it
 * stood takes no press that begins within the settle time after it came, and the place came before the controls went
 * live, so a press that begins after this is taken.
 */
async function expectPressable(control: Locator): Promise<void> {
  await expect(control).toBeEnabled()
  await control.page().waitForTimeout(SETTLE_MS + 100)
}

/** What a touch at the centre of a control finds: its size, and whether the touch reaches it. */
async function reach(control: Locator): Promise<{ width: number; height: number; reached: boolean }> {
  return control.evaluate((node) => {
    const box = node.getBoundingClientRect()
    const x = box.left + box.width / 2
    const y = box.top + box.height / 2
    const room = window.visualViewport?.height ?? window.innerHeight
    const inside = x > 0 && x < window.innerWidth && y > 0 && y < room
    const hit = document.elementFromPoint(x, y)
    return { width: box.width, height: box.height, reached: inside && hit !== null && node.contains(hit) }
  })
}

/** Waits until a touch at the control's centre reaches it, which a sheet still moving does not allow. */
async function expectReached(control: Locator, least: number): Promise<void> {
  await control.scrollIntoViewIfNeeded()
  await expect.poll(async () => (await reach(control)).reached, { message: 'a touch at the centre' }).toBe(true)
  const { width, height } = await reach(control)
  expect(height, 'the control’s height').toBeGreaterThanOrEqual(least)
  expect(width, 'the control’s width').toBeGreaterThanOrEqual(least)
}

/**
 * Whether the session says it is in its low-room state, as the case expects of its size. The row of agent starts leaves
 * IN the low-room state, not at a size: the state is the session's own measure (the room it has, in lines of its
 * composer field's text), so a case that expects the row gone says first that the session is low on room.
 */
async function expectRoomState(page: Page, low: boolean): Promise<void> {
  const session = page.locator('.m-session')
  if (low) await expect(session, 'the session is in its low-room state').toHaveAttribute('data-low-room', '')
  else await expect(session, 'the session is not in its low-room state').not.toHaveAttribute('data-low-room')
}

/** Each size on each surface. */
const CASES = SURFACES.flatMap((surface) => SIZES.map((size) => ({ ...size, surface })))

// WebKit on macOS needs Option+Tab to include buttons in keyboard navigation.
function tabKeys(): { readonly forward: string; readonly back: string } {
  const option = test.info().project.name === 'webkit' && platform() === 'darwin'
  return option ? { forward: 'Alt+Tab', back: 'Alt+Shift+Tab' } : { forward: 'Tab', back: 'Shift+Tab' }
}

for (const surface of SURFACES) {
  test(`the keyboard announces a pending close once on ${surface}`, async ({ page }) => {
    await page.emulateMedia({ reducedMotion: 'reduce' })
    await openInControl(page, surface, SIZES[0], 2)
    await page.evaluate(() => window.krTestHost?.withCloseAnswer('closing'))
    await page.getByRole('button', { name: 'Session actions' }).press('Enter')
    const list = page.getByRole('dialog', { name: 'Session actions' })
    await list.getByRole('button', { name: 'Close session', exact: true }).press('Enter')
    const sheet = page.getByRole('dialog', { name: 'Close this session?' })
    await expect(sheet.getByRole('button', { name: 'Cancel' })).toBeFocused()
    await page.keyboard.press(tabKeys().back)
    await expect(sheet.getByRole('button', { name: 'Close session', exact: true })).toBeFocused()
    await page.keyboard.press('Enter')
    await expect(page.getByRole('heading', { level: 1 })).toHaveText('Sessions')
    await expect(page.locator('.toast')).toContainText(/Closing session \d+\./)
    await expect(page.locator('[data-announcements][aria-live="polite"] p').filter({ hasText: /^Closing session \d+\.$/ })).toHaveCount(1)
    expect(await page.evaluate(() => window.krTestHost?.standings.carried.filter((call) => call.command === 'sessionClose'))).toHaveLength(1)
  })
}

for (const phase of ['read', 'submitted'] as const) {
  test(`a reconnect during the close ${phase} never restores the old sheet`, async ({ page }) => {
    await openInControl(page, 'android', SIZES[0], 2)
    await page.getByRole('button', { name: 'Session actions' }).click()
    await page.getByRole('button', { name: 'Close session', exact: true }).click()
    const held = await page.evaluateHandle((step) => {
      const host = window.krTestHost!
      if (step === 'read') return host.hold('sessionRead')
      host.withCloseAnswer('held')
      return null
    }, phase)
    const calls = async (): Promise<number> =>
      await page.evaluate(() => window.krTestHost!.standings.carried.filter((call) => call.command === 'sessionClose').length)
    await page.getByTestId('close-session-confirm').click()
    if (phase === 'read') await expect.poll(async () => await held.evaluate((gate) => gate?.count)).toBeGreaterThan(0)
    else await expect.poll(calls).toBe(1)
    await page.evaluate((id) => {
      window.krTestHost!.standings.say(id, { state: 'reconnecting', capacity: false, reason: 'Contact lost.' })
    }, SESSION)
    await expect(page.getByRole('button', { name: 'Session actions' })).toHaveCount(0)
    await expect(page.getByRole('dialog', { name: 'Close this session?' })).toHaveCount(0)
    if (phase === 'read') await held.evaluate((gate) => gate?.release())
    else await page.evaluate(() => window.krTestHost!.answerHeldCloses())
    await expect(page.locator('.toast')).toContainText(phase === 'read' ? 'Not closed.' : /Session \d+ closed\./)
    await page.evaluate((id) => {
      window.krTestHost!.standings.say(id, {
        state: 'open', via: 'owner', grant_id: '', actions: ['session.close'],
        includes_live_screen: true, history_from_ms: null, ends_at_ms: null
      })
    }, SESSION)
    await expect(page.getByRole('button', { name: 'Session actions' })).toBeVisible()
    await expect(page.getByRole('dialog', { name: 'Close this session?' })).toHaveCount(0)
    expect(await calls()).toBe(phase === 'read' ? 0 : 1)
  })
}

for (const size of CASES) {
  const { surface } = size
  // The narrowest phone at the largest text is the session's low-room state: there the row of agent starts is
  // the first part of the foot to go, before any control of the composer, and the close control stays in the bar.
  const lowRoom = size.text !== TEXTS[0]
  test.describe(`the controls inside a session, ${labelOf(surface, size)}`, () => {
    test('with two agents offered and a ready prompt, both controls are reached at rest and the row is gone in the low-room state, and no line passes the edge', async ({
      page
    }) => {
      await openInControl(page, surface, size, 2)
      await expectRoomState(page, lowRoom)
      const row = page.getByRole('group', { name: 'Terminal shortcuts' })
      if (lowRoom) {
        await expect(row, 'the row is not drawn in the low-room state').toHaveCount(0)
      } else {
        await expect(row).toBeVisible()
        await expect(row.getByRole('button')).toHaveText(['Try Claude Code', 'Try Codex CLI'])
        for (const name of ['Try Claude Code', 'Try Codex CLI']) {
          await expectReached(row.getByRole('button', { name }), TARGET[surface])
        }
        expect(await overrunning(page, '.launch-chips'), 'lines past the screen’s edge in the row').toEqual([])
      }
      expect(await overrunning(page, '.m-sessionbar'), 'lines past the screen’s edge in the bar').toEqual([])
    })

    test('a press launches once and the row goes', async ({ page }) => {
      test.skip(lowRoom, 'the row is not drawn in the low-room state')
      await openInControl(page, surface, size, 2)
      await expectRoomState(page, false)
      const row = page.getByRole('group', { name: 'Terminal shortcuts' })
      await expect(row).toBeVisible()
      const chip = row.getByRole('button', { name: 'Try Claude Code' })
      await expectPressable(chip)
      await chip.click()
      await expect(page.getByRole('group', { name: 'Terminal shortcuts' })).toHaveCount(0)
      const launches = await page.evaluate(
        () => window.krTestHost?.launches.map((launch) => launch.command) ?? []
      )
      expect(launches).toEqual([{ arguments: ['claude'] }])
    })

    test('the sheet of actions, drawn at the page’s top level, keeps its footer above the bottom inset', async ({ page }) => {
      await openInControl(page, surface, size, 2)
      // A stand-in for the home indicator's inset: the page's own variable, which the shell's rule for a sheet reads.
      await page.evaluate(() => {
        document.documentElement.style.setProperty('--safe-bottom', '34px')
      })
      await page.getByRole('button', { name: 'Session actions' }).click()
      const list = page.getByRole('dialog', { name: 'Session actions' })
      await expect(list).toBeVisible()
      const action = list.getByRole('button', { name: 'Close session', exact: true })
      await action.click()
      const question = page.getByRole('dialog', { name: 'Close this session?' })
      await expect(question).toBeVisible()
      // The question's Cancel control has a place on the screen (below the top edge), which a question that is not laid
      // out yet has not. The poll does not say that the sheet stopped moving: the footer's edge is read at once after.
      await expect.poll(async () => (await question.getByRole('button', { name: 'Cancel', exact: true }).boundingBox())?.y).toBeGreaterThan(0)
      const edges = await page.evaluate(() => {
        const footer = document.querySelector('body > .sheet-layer .dialog-footer')
        const height = document.documentElement.clientHeight
        return { footer: footer === null ? Number.NaN : footer.getBoundingClientRect().bottom, height }
      })
      expect(edges.footer, 'the footer ends above the inset').toBeLessThanOrEqual(edges.height - 34 + 1)
    })

    test('the close is asked, done and leads back to the list', async ({ page }) => {
      await openInControl(page, surface, size, 2)
      const actions = page.getByRole('button', { name: 'Session actions' })
      await expectReached(actions, TARGET[surface])
      await actions.click()
      const list = page.getByRole('dialog', { name: 'Session actions' })
      await expect(list).toBeVisible()
      const action = list.getByRole('button', { name: 'Close session', exact: true })
      await expectReached(action, TARGET[surface])
      await action.click()

      const question = page.getByRole('dialog', { name: 'Close this session?' })
      await expect(question).toBeVisible()
      await expect(question).toContainText(
        /Its terminal on .+ ends\. (A program that runs in it stops\.|.+ stops, and its work ends\.)/
      )
      const confirm = question.getByRole('button', { name: 'Close session', exact: true })
      const cancel = question.getByRole('button', { name: 'Cancel', exact: true })
      await expectReached(confirm, TARGET[surface])
      await expectReached(cancel, TARGET[surface])
      expect(await overrunning(page, '[role="dialog"]'), 'lines past the screen’s edge in the sheet').toEqual([])

      await confirm.click()
      await expect(page.getByRole('heading', { level: 1 })).toHaveText('Sessions')
      await expect(page.locator('.toast')).toContainText(/Session \d+ closed\./)

      // The close is made under the opening of the session screen, which a computer this phone is
      // paired with demands: a close with none, or under another, is not the close of this screen.
      const made = await page.evaluate((sessionId) => {
        const host = window.krTestHost
        return {
          closes: host?.standings.carried.filter((call) => call.command === 'sessionClose') ?? [],
          openings:
            host?.standings.opens
              .filter((open) => open.sessionId === sessionId)
              .map((open) => open.opening) ?? []
        }
      }, SESSION)
      expect(made.closes, 'one close was made').toHaveLength(1)
      const opening = made.closes[0]?.opening
      expect(typeof opening, 'the close names an opening').toBe('string')
      expect(made.openings, 'the opening it names is the screen’s own, the newest').toContain(opening)
      expect(made.openings.at(-1)).toBe(opening)
    })

    test('a question that is cancelled closes nothing', async ({ page }) => {
      await openInControl(page, surface, size, 2)
      await page.getByRole('button', { name: 'Session actions' }).click()
      await page
        .getByRole('dialog', { name: 'Session actions' })
        .getByRole('button', { name: 'Close session', exact: true })
        .click()
      const question = page.getByRole('dialog', { name: 'Close this session?' })
      await expect(question).toBeVisible()
      // The question took the place of the control that was pressed: the way out has the focus.
      const cancel = question.getByRole('button', { name: 'Cancel', exact: true })
      await expect(cancel).toBeFocused()
      await cancel.click()
      await expect(page.getByRole('dialog', { name: 'Close this session?' })).toHaveCount(0, { timeout: 3_000 })
      await expect(page.locator('.m-session')).toBeVisible()

      // Nothing was asked of the host, and the session is still the one on the screen.
      const closes = await page.evaluate(
        () => window.krTestHost?.standings.carried.filter((call) => call.command === 'sessionClose') ?? []
      )
      expect(closes, 'no close request reached the host').toEqual([])
      await expect(page.getByRole('tab', { name: 'Terminal' })).toBeVisible()
      await expect(page.getByRole('heading', { level: 1 })).not.toHaveText('Sessions')
      await expect(page.locator('.toast', { hasText: /closed/ })).toHaveCount(0)
    })

    test('a launch pressed from the keyboard leaves the focus on the terminal’s own keyboard', async ({ page }) => {
      test.skip(lowRoom, 'the row is not drawn in the low-room state')
      await openInControl(page, surface, size, 2)
      const chip = page.getByRole('group', { name: 'Terminal shortcuts' }).getByRole('button', { name: 'Try Claude Code' })
      await expectPressable(chip)
      await chip.focus()
      await page.keyboard.press('Enter')
      await expect(page.getByRole('group', { name: 'Terminal shortcuts' })).toHaveCount(0)
      await expect(page.getByRole('textbox', { name: 'Type to the program' })).toBeFocused()
    })
  })
}

test('a session whose host serves no conversation has its close control in its bar, beside the switch row', async ({
  page
}) => {
  await page.setViewportSize({ width: 390, height: 844 })
  await page.goto('/harness.html?surface=ios&tab=attention')
  // A session in which no conversation is served: it opens on its conversation and draws the switch row.
  const working = await page.evaluate(() => {
    const added = window.krTestHost?.addWorkingSession() ?? ''
    document.dispatchEvent(new Event('visibilitychange'))
    return added
  })
  expect(working).not.toBe('')
  await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: /^Sessions/ }).click()
  await page.locator(`.pl-row[data-session="${working}"]`).click()
  await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'semantic')
  await expect(page.getByRole('tablist', { name: 'Session view' })).toHaveCount(1)
  await expectReached(page.locator('.m-sessionbar').getByRole('button', { name: 'Session actions' }), TARGET.ios)
})

// An applied close leads where Back leads. The case above, in which the session was opened by its address, ends on
// Sessions; a session that was opened from Needs you ends on Needs you.
test('a session opened from Needs you leads back to Needs you once its close is applied', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 })
  await page.goto('/harness.html?surface=ios&tab=attention')
  await page.getByRole('button', { name: /^Open terminal/ }).first().click()
  await expect(page.locator('.m-session')).toBeVisible()
  await expect(page.getByRole('button', { name: /^Back to Needs you/ })).toBeVisible()
  await page.getByRole('button', { name: 'Session actions' }).click()
  await page
    .getByRole('dialog', { name: 'Session actions' })
    .getByRole('button', { name: 'Close session', exact: true })
    .click()
  const question = page.getByRole('dialog', { name: 'Close this session?' })
  await expect(question).toBeVisible()
  await question.getByRole('button', { name: 'Close session', exact: true }).click()
  await expect(page.getByRole('heading', { level: 1, name: 'Needs you' })).toBeVisible()
  await expect(page.locator('.m-session')).toHaveCount(0)
})

for (const [height, ime] of [[300, false], [560, true]] as const) {
  test(`Tab reaches Close session in a terminal at height ${String(height)} before the window grows`, async ({ page }) => {
    await openInControl(page, 'android', SIZES[1], 2)
    await androidWindow(page, height, ime)
    const actions = page.getByTestId('session-actions')
    const terminal = page.getByRole('tab', { name: 'Terminal' })
    const bar = page.locator('.m-sessionbar')
    const back = bar.locator('.m-back')
    const settings = bar.getByRole('button', { name: 'Settings' })
    await expect(terminal).toHaveAttribute('aria-selected', 'true')
    await expectReached(actions, TARGET.android)
    await back.focus()
    await page.keyboard.press(tabKeys().forward)
    await expect(actions, 'Tab reaches the session actions').toBeFocused()
    await expect(actions).toHaveCSS('clip-path', 'none')
    await expect.poll(async () => (await reach(actions)).reached).toBe(true)
    await page.keyboard.press('Enter')
    const sheet = page.getByTestId('sheet')
    await expect(sheet).toHaveAttribute('data-presentation', 'here')
    await page.keyboard.press(tabKeys().forward)
    const close = page.getByTestId('close-session-action')
    await expect(close).toBeFocused()
    await page.keyboard.press('Enter')
    const cancel = page.getByRole('button', { name: 'Cancel', exact: true })
    await expect(cancel).toBeFocused()
    await page.keyboard.press('Enter')
    await expect(sheet).toHaveCount(0)
    await expect(actions).toBeFocused()
    await expect(actions).toHaveCSS('clip-path', 'none')
    await expect(terminal).toHaveAttribute('aria-selected', 'true')
    expect(await page.evaluate(() => window.krTestHost?.standings.carried.filter((c) => c.command === 'sessionClose')))
      .toEqual([])
    await page.keyboard.press(tabKeys().back)
    await expect(back).toBeFocused()
    await expect(actions).toHaveCSS('clip-path', 'none')
    await page.keyboard.press(tabKeys().forward)
    await expect(actions).toBeFocused()
    await page.keyboard.press(tabKeys().forward)
    await expect(settings).toBeFocused()
    await page.keyboard.press(tabKeys().back)
    await expect(actions).toBeFocused()
    await androidWindow(page, 568, false)
    await expectReached(actions, TARGET.android)
  })
}
