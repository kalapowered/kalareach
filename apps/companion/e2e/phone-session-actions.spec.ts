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
import { screenshotPath } from './evidence'
import { SETTLE_MS } from '../src/mobile/session/settle'
import { screenshotPath } from './evidence'
import { androidWindow, expectKeyboardDown, keyboard } from './keyboard'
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

async function askToClose(page: Page) {
  await page.getByRole('button', { name: 'Session actions' }).tap()
  const list = page.getByRole('dialog', { name: 'Session actions' })
  await expect(list).toHaveAttribute('data-presentation', 'here')
  await expect(list.getByRole('button', { name: 'Dismiss the actions' })).toBeFocused()
  await expect(page.getByTestId('close-session-confirm')).toHaveCount(0)
  await list.getByRole('button', { name: 'Close session', exact: true }).tap()
  const question = page.getByRole('dialog', { name: 'Close this session?' })
  await expect(question).toHaveAttribute('aria-modal', 'true')
  const cancel = question.getByRole('button', { name: 'Cancel', exact: true })
  await expect(cancel).toBeFocused()
  return { question, cancel, confirm: question.getByRole('button', { name: 'Close session', exact: true }) }
}

async function expectNoClose(page: Page): Promise<void> {
  const closes = await page.evaluate(() => window.krTestHost!.standings.carried.filter((c) => c.command === 'sessionClose'))
  expect(closes, 'no close request for any session').toEqual([])
}

test.describe('cancelling a phone session close', () => {
  test.use({ hasTouch: true })

  for (const surface of SURFACES) {
    test(`Cancel keeps the draft when the keyboard closes at the largest text size on ${surface}`, async ({ page }) => {
      await withSystemTextScale(page, SIZES[1].text.scale)
      await page.setViewportSize({ width: 320, height: 568 })
      await page.goto(`/harness.html?surface=${surface}&tab=sessions&paired=studio`)
      const row = page.locator(`.pl-row[data-session="${SESSION}"]`)
      await expect(row.getByTestId('description-title')).toHaveText('kalareach')
      await row.tap()
      const title = page.getByRole('heading', { level: 1 })
      await expect(title).toHaveText('kalareach')
      const caption = page.getByTestId('mobile-conversation').locator(':scope > .m-caption').first()
      await expect(caption).toHaveText('Claude Code · kalareach')
      const draft = page.getByLabel('Message this session')
      await draft.fill('Keep this draft')
      if (surface === 'android') await androidWindow(page, 308, true)
      else await keyboard(page, 260)
      const session = page.locator('.m-session')
      await expect(session).toHaveAttribute('data-keyboard', '')
      await expect(draft).toBeFocused()
      expect((await reach(page.getByTestId('session-actions'))).reached).toBe(true)

      const { question, confirm, cancel } = await askToClose(page)
      // Android can restore the full window after the question already has focus.
      if (surface === 'android') await androidWindow(page, 568, false)
      else await expectKeyboardDown(page, 'the sheet took focus from the draft')
      await expect(session).not.toHaveAttribute('data-keyboard')
      const words = question.getByTestId('close-session-words')
      await expect(words).toHaveText('Its terminal on studio ends. Claude Code stops, and its work ends.')
      expect(await words.evaluate((node) => parseFloat(getComputedStyle(node).fontSize))).toBeGreaterThanOrEqual(43)
      await expect(cancel).toBeFocused()
      for (const button of [confirm, cancel]) {
        await expect(button).toBeEnabled()
        await expect(button).toBeInViewport({ ratio: 1 })
        const { width, height, reached } = await reach(button)
        expect(reached).toBe(true)
        expect(Math.min(width, height)).toBeGreaterThanOrEqual(TARGET[surface])
      }
      expect(await overrunning(page, '[role="dialog"]')).toEqual([])
      await page.screenshot({ path: screenshotPath(`phone-close-keyboard-${surface}-${test.info().project.name}`) })
      await cancel.tap()
      await expect(page.getByTestId('sheet')).toHaveCount(0)
      await expect(page.getByTestId('session-actions')).toBeFocused()
      await expect(title).toHaveText('kalareach')
      await expect(caption).toHaveText('Claude Code · kalareach')
      await expect(page.getByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
      await expect(draft).toHaveValue('Keep this draft')
      expect(await page.evaluate(() => window.krTestHost!.submissions)).toBe(0)
      await expectNoClose(page)
    })

    test(`Settings blocks Session actions and a cancelled Space cannot close either session on ${surface}`, async ({ page }) => {
      await page.emulateMedia({ reducedMotion: 'reduce' })
      await page.setViewportSize({ width: 390, height: 844 })
      await page.goto(`/harness.html?surface=${surface}&tab=sessions&paired=studio`)
      await page.getByRole('button', { name: /Session 1\b/ }).tap()
      const actions = page.getByTestId('session-actions')
      await expect(actions).toBeVisible()
      const box = await actions.boundingBox()
      if (!box) throw new Error('Session actions is missing')
      await page.getByRole('button', { name: 'Settings' }).tap()
      await expect(page.getByRole('dialog', { name: 'Settings' })).toHaveAttribute('data-presentation', 'here')
      expect(await actions.evaluate((node) => node.closest('[inert]') !== null)).toBe(true)
      await page.touchscreen.tap(box.x + box.width / 2, box.y + box.height / 2)
      await expect(page.getByTestId('sheet')).toHaveCount(0)

      const { confirm } = await askToClose(page)
      await page.keyboard.press(tabKeys().back)
      await expect(confirm).toBeFocused()
      await page.keyboard.down('Space')
      await expect(confirm).toBeEnabled()
      await expectNoClose(page)
      if (surface === 'android') await page.evaluate(() => window.krTestHost!.pressBack())
      else await page.keyboard.press('Escape')
      await expect(page.getByTestId('sheet')).toHaveCount(0)
      await expect(actions).toBeFocused()
      await page.keyboard.up('Space')
      await expect(page.getByTestId('sheet')).toHaveCount(0)
      await expect(page.getByRole('heading', { level: 1 })).toHaveText('kalareach')
      await page.getByRole('button', { name: /^Back to sessions/ }).tap()
      await page.getByRole('button', { name: /Session 2\b/ }).tap()
      const title = page.getByRole('heading', { level: 1 })
      await expect(title).toHaveText('kalareach-web')
      const { question, cancel } = await askToClose(page)
      await expect(question.getByTestId('close-session-words')).toHaveText(
        'Its terminal on studio ends. Codex stops, and its work ends.'
      )
      await expect(cancel).toBeFocused()
      await page.keyboard.press('Enter')
      await expect(page.getByTestId('sheet')).toHaveCount(0)
      await expect(actions).toBeFocused()
      await expect(title).toHaveText('kalareach-web')
      const caption = page.getByTestId('mobile-conversation').locator(':scope > .m-caption').first()
      await expect(caption).toHaveText('Codex · kalareach-web')
      await expectNoClose(page)
    })

    test(`a press interrupted by reconnect cannot close the session after a view change on ${surface}`, async ({ page }) => {
      await openInControl(page, surface, SIZES[0], 2)
      const { confirm, cancel } = await askToClose(page)
      await confirm.hover()
      await page.mouse.down()
      await expect(confirm).toBeEnabled()
      expect(await confirm.evaluate((node) => node.matches(':active'))).toBe(true)
      await expectNoClose(page)
      await page.evaluate((id) => {
        window.krTestHost!.standings.say(id, { state: 'reconnecting', capacity: false, reason: 'Contact lost.' })
      }, SESSION)
      const actions = page.getByTestId('session-actions')
      await expect(actions).toHaveCount(0)
      await expect(page.getByTestId('sheet')).toHaveCount(0)
      await page.evaluate((id) => {
        window.krTestHost!.standings.say(id, {
          state: 'open', via: 'owner', grant_id: '', actions: ['session.view', 'session.close', 'terminal.input', 'agent.prompt'],
          includes_live_screen: true, history_from_ms: null, ends_at_ms: null
        })
      }, SESSION)
      await expect(actions).toBeVisible()
      await expect(page.getByTestId('sheet')).toHaveCount(0)
      await page.getByRole('tab', { name: 'Terminal' }).press('ArrowLeft')
      await expect(page.getByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')

      // Reopen with the keyboard. Release the old press over the new confirmation.
      await actions.press('Enter')
      const list = page.getByRole('dialog', { name: 'Session actions' })
      await expect(list).toHaveAttribute('data-presentation', 'here')
      await list.getByRole('button', { name: 'Close session', exact: true }).press('Enter')
      await expect(cancel).toBeFocused()
      await confirm.hover()
      await page.mouse.up()
      await expect(confirm).toBeEnabled()
      await expect(cancel).toBeFocused()
      await page.keyboard.press('Enter')
      await expect(page.getByTestId('sheet')).toHaveCount(0)
      await expect(actions).toBeFocused()
      await expect(page.getByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
      await expectNoClose(page)
    })
  }
})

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

async function askToClose(page: Page) {
  await page.getByRole('button', { name: 'Session actions' }).tap()
  const list = page.getByRole('dialog', { name: 'Session actions' })
  await expect(list).toHaveAttribute('data-presentation', 'here')
  await expect(list.getByRole('button', { name: 'Dismiss the actions' })).toBeFocused()
  await expect(page.getByTestId('close-session-confirm')).toHaveCount(0)
  await list.getByRole('button', { name: 'Close session', exact: true }).tap()
  const question = page.getByRole('dialog', { name: 'Close this session?' })
  await expect(question).toHaveAttribute('aria-modal', 'true')
  const cancel = question.getByRole('button', { name: 'Cancel', exact: true })
  await expect(cancel).toBeFocused()
  return { question, cancel, confirm: question.getByRole('button', { name: 'Close session', exact: true }) }
}

async function expectNoClose(page: Page): Promise<void> {
  const closes = await page.evaluate(() => window.krTestHost!.standings.carried.filter((c) => c.command === 'sessionClose'))
  expect(closes, 'no close request for any session').toEqual([])
}

async function sessions(page: Page, surface: Surface, first: string, second: string) {
  await page.goto(`/harness.html?surface=${surface}&tab=sessions`)
  await page.waitForSelector('.m-shell')
  const computers = await page.evaluate(({ first, second, inset }) => {
    document.documentElement.style.setProperty('--safe-bottom', `${String(inset)}px`)
    const host = window.krTestHost
    if (!host) throw new Error('Missing test host')
    const studio = {
      reference: 'studio-reference',
      name: first,
      mark: '3fa9-1c07-b2e4-77ab',
      in_use: true,
      owner: true,
      authority: 'view sessions',
      grant_expires_at_ms: null,
      in_contact: true
    }
    const build = { ...studio, reference: 'build-reference', name: second, mark: '41b2-9c0d-77e1-02aa', in_use: false }
    host.setHostInUse({ kind: 'paired', reference: studio.reference, name: first })
    host.setPairing({ hosts: [studio, build] })
    return { studio, build }
  }, { first, second, inset: 34 })
  await expect(page.getByTestId('computer-heading')).toContainText(first)
  await expect(page.getByTestId('session-second-line').first()).toBeVisible()
  return computers
}

async function currentComputer(page: Page) {
  return page.evaluate(() => {
    const state = window.krTestHost?.connectionHistory().at(-1)
    if (!state?.connected || state.host?.kind !== 'paired' || !state.environment_id) throw new Error('No active computer')
    return { reference: state.host.reference, revision: state.revision, environment: state.environment_id }
  })
}

test.describe('cancelling a phone session close', () => {
  test.use({ hasTouch: true, reducedMotion: 'reduce', actionTimeout: 10_000 })

  for (const surface of SURFACES) {
    for (const listed of [true, false]) {
      const row = listed ? 'present' : 'missing'
      test(`a late pairing reply cannot rename the open session with its row ${row} on ${surface}`, async ({ page }) => {
        await page.setViewportSize({ width: 390, height: 844 })
        await page.emulateMedia({ reducedMotion: 'reduce' })
        type HeldWindow = typeof window & {
          firstConnection: { count: number; release(): void }
          refreshComputers(): void
        }
        await page.addInitScript((listed) => {
          let host: typeof window.krTestHost
          Object.defineProperty(window, 'krTestHost', {
            configurable: true,
            get: () => host,
            set: (controls: NonNullable<typeof window.krTestHost>) => {
              host = controls
              const earlier = {
                reference: 'studio-reference', name: listed ? 'Studio' : 'Office', mark: '3fa9-1c07-b2e4-77ab',
                in_use: true, owner: true, authority: 'view sessions', grant_expires_at_ms: null, in_contact: true
              }
              const selected = {
                ...earlier, reference: 'build-reference', name: 'Studio', mark: '41b2-9c0d-77e1-02aa', in_use: false
              }
              controls.reachAsPairedDevice()
              controls.setPairing({ hosts: listed ? [earlier, selected] : [earlier] })
              controls.setHostInUse({ kind: 'paired', reference: selected.reference, name: selected.name })
              const held = window as HeldWindow
              held.firstConnection = controls.hold('connectionState')
              held.refreshComputers = () => controls.setPairing({
                hosts: [{ ...selected, in_use: true }, { ...earlier, in_use: false }]
              })
            }
          })
        }, listed)
        await page.goto(`/harness.html?surface=${surface}&session=${SESSION}`)
        await expect.poll(() => page.evaluate(() => (window as HeldWindow).firstConnection.count)).toBeGreaterThan(0)
        const opening = () => page.evaluate((id) => window.krTestHost!.standings.tokenOf(id), SESSION)
        await expect.poll(opening).toBeDefined()
        const original = await opening()
        await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'semantic')
        const actions = page.getByTestId('session-actions')
        await expect(actions).toHaveCount(0)
        await page.evaluate(() => (window as HeldWindow).firstConnection.release())
        await expect(actions).toBeVisible()
        expect(await opening()).toBe(original)
        const selected = () => page.evaluate(() => window.krTestHost!.connectionHistory().at(-1)?.host)
        expect(await selected()).toEqual({ kind: 'paired', reference: 'build-reference', name: 'Studio' })

        // The pairing read still reports the previous computer. Hold it past the question.
        const pairing = await page.evaluateHandle(() => ({ release: window.krTestHost!.holdPairingView() }))
        const { question, cancel, confirm } = await askToClose(page)
        const words = question.getByTestId('close-session-words')
        await expect(words).toContainText('Its terminal on the computer ends.')
        const changes = await words.evaluateHandle((node) => {
          const seen: string[] = []
          const observer = new MutationObserver(() => seen.push(node.textContent ?? ''))
          observer.observe(node, { subtree: true, childList: true, characterData: true })
          return { observer, seen }
        })
        const expected = listed ? 'Studio 41b2' : 'Studio'
        await page.evaluate(() => (window as HeldWindow).refreshComputers())
        await expect(words).toContainText('Its terminal on ' + expected + ' ends.')
        await expect(confirm).toHaveAccessibleDescription(listed ? expected : '')
        await pairing.evaluate(async (gate) => {
          gate.release()
          await new Promise<void>((done) => requestAnimationFrame(() => requestAnimationFrame(() => done())))
        })
        await pairing.dispose()
        try {
          await expect(words).toContainText('Claude Code stops, and its work ends.')
          await page.screenshot({ path: screenshotPath(`close-late-${row}-${surface}-${test.info().project.name}`) })
          const warning = `Its terminal on ${expected} ends. Claude Code stops, and its work ends.`
          expect(await words.innerText(), 'the late reply must not identify the previous computer').toBe(warning)
          await expect(confirm).toHaveAccessibleDescription(listed ? expected : '')
          await expect(cancel).toBeFocused()
          const history = await changes.evaluate(({ seen }) => seen)
          expect(history.join('\n')).not.toMatch(/3fa9|Office/)
        } finally {
          await changes.evaluate(({ observer }) => observer.disconnect())
          await changes.dispose()
          await cancel.tap()
          await expect(page.getByTestId('sheet')).toHaveCount(0)
          await expect(actions).toBeFocused()
          expect(await opening()).toBe(original)
          expect(await selected()).toEqual({ kind: 'paired', reference: 'build-reference', name: 'Studio' })
          await expectNoClose(page)
          expect(await page.evaluate(() => {
            const host = window.krTestHost!
            return {
              submissions: host.submissions, prompts: host.promptParams.length, queued: host.queuedParams.length,
              starts: host.launches.length, creates: host.sessionCreates.length, terminals: host.terminalViews.length,
              switches: host.usedHosts.length
            }
          })).toEqual({ submissions: 0, prompts: 0, queued: 0, starts: 0, creates: 0, terminals: 0, switches: 0 })
        }
      })
    }

    test(`Cancel stays reachable below a long duplicate computer name on ${surface}`, async ({ page }) => {
      const name = 'תחנת DevelopmentWorkstationEast07 מעבדת בדיקות'
      const inset = 34
      await withSystemTextScale(page, SIZES[1].text.scale)
      await page.emulateMedia({ reducedMotion: 'reduce' })
      await page.setViewportSize({ width: 320, height: 568 })
      await page.goto(`/harness.html?surface=${surface}&tab=sessions`)
      await page.evaluate(({ name, inset }) => {
        const host = window.krTestHost!
        const first = {
          reference: 'studio-reference', name, mark: '3fa9-1c07-b2e4-77ab', in_use: false,
          owner: true, authority: 'view sessions', grant_expires_at_ms: null, in_contact: true
        }
        const second = { ...first, reference: 'build-reference', mark: '41b2-9c0d-77e1-02aa', in_use: true }
        host.setPairing({ hosts: [first, second] })
        host.setHostInUse({ kind: 'paired', reference: second.reference, name })
        document.documentElement.style.setProperty('--safe-bottom', `${inset}px`)
      }, { name, inset })
      await expect(page.getByTestId('computer-heading').locator('.pl-mark')).toHaveText('41b2')
      await page.locator(`.pl-row[data-session="${SESSION}"]`).tap()
      const { question, confirm, cancel } = await askToClose(page)
      const words = question.getByTestId('close-session-words')
      await expect(words).toContainText(name)
      await page.setViewportSize({ width: 320, height: 480 })
      await page.evaluate(async () => { await document.fonts.ready })
      await page.screenshot({ path: screenshotPath(`close-long-${surface}-${test.info().project.name}`) })
      const labels = await words.locator('bdi').allTextContents()
      await expect.soft(confirm).toHaveAccessibleDescription(`${name} 41b2`, { timeout: 1000 })
      expect(await words.evaluate(node => parseFloat(getComputedStyle(node).fontSize))).toBeGreaterThanOrEqual(43)
      const overflow = await question.evaluate(sheet => sheet.scrollWidth - sheet.clientWidth)
      // Bring each line into view by scrolling vertically only, including the separate mark.
      const readable = await words.locator('bdi').evaluateAll(parts => parts.map(part => {
        const sheet = part.closest('.sheet')!
        const box = sheet.getBoundingClientRect()
        const start = sheet.scrollTop
        const range = document.createRange()
        range.selectNodeContents(part)
        const lines = [...range.getClientRects()].filter(r => r.width && r.height)
        if (part.matches('.pl-mark') && lines.some(r => r.top !== lines[0].top)) return false
        return lines.length > 0 && lines.every(r => {
          const y = r.top + r.height / 2 + start
          sheet.scrollTop = y - box.top - box.height / 2
          return r.left >= box.left - 0.5 && r.right <= box.right + 0.5 &&
            part.contains(document.elementFromPoint(r.left + r.width / 2, y - sheet.scrollTop))
        })
      }))
      await page.keyboard.press('End')
      await expect(cancel).toBeFocused()
      await expectReached(cancel, TARGET[surface])
      await expect(cancel).toBeInViewport({ ratio: 1 })
      await expect.poll(() => cancel.evaluate(node => innerHeight - node.getBoundingClientRect().bottom))
        .toBeGreaterThanOrEqual(inset - 0.5)
      await cancel.tap()
      await expect(page.getByTestId('sheet')).toHaveCount(0)
      await expect(page.getByTestId('session-actions')).toBeFocused()
      await expectNoClose(page)
      expect(await page.evaluate(() => window.krTestHost!.submissions)).toBe(0)
      expect.soft(labels).toEqual([name, '41b2'])
      expect.soft(overflow, 'no sideways scroll to read a name').toBeLessThanOrEqual(1)
      expect(readable).toEqual([true, true])
    })

    test(`Close remembers the other Studio from the Sessions row before publication on ${surface}`, async ({ page }) => {
      await page.emulateMedia({ reducedMotion: 'reduce' })
      await page.setViewportSize({ width: 390, height: 844 })
      const { studio, build } = await sessions(page, surface, 'Studio', 'Studio')
      const id = SESSION
      // The other computer lists the same session number and ID, with no Inbox cards.
      await page.evaluate(({ build, id }) => {
        const host = window.krTestHost!
        if ('__TAURI_INTERNALS__' in window || host.standings.opens.length) throw new Error('Expected a fresh test host')
        const peer = { reference: build.reference, name: build.name, inbox_epoch: 3 }
        host.setInboxHosts([{
          ...peer, read_serial: 7, read_at_ms: Date.now(),
          result: { items: [], more: false, dropped: '0', gaps: [], quiet_hours: null, quiet_hours_provable: true, quiet_now: false },
          sessions: [{ session_id: id, display_number: '1' }]
        }])
        host.setOtherHosts([{ ...peer, contact: { state: 'in_contact' } }])
        document.dispatchEvent(new Event('visibilitychange'))
      }, { build, id })
      const group = page.locator('[data-computer="build-reference"]')
      const row = group.locator(`button[data-other-session="${id}"]`)
      await expect(page.getByTestId('computer-heading').locator('.pl-mark')).toHaveText('3fa9')
      await expect(page.locator(`.pl-row[data-session="${id}"]`)).toContainText('Session 1')
      await expect(group.locator('.pl-mark')).toHaveText('41b2')
      await expect(row).toHaveText('Session 1')
      await expect(row).toBeEnabled()
      const previous = await currentComputer(page)
      expect(previous.reference).toBe(studio.reference)
      const actions = page.getByTestId('session-actions')
      const gate = await page.evaluateHandle(() => ({ release: window.krTestHost!.holdPublications() }))
      const opening = () => page.evaluate((id) => window.krTestHost!.standings.tokenOf(id), id)
      let heldOpening: string | undefined
      try {
        await row.tap()
        // If Sessions waits for the connection feed, the actions control cannot appear here.
        await expect(actions).toBeVisible()
        heldOpening = await opening()
        expect(heldOpening).toBeDefined()
        const selected = await currentComputer(page)
        expect(selected.reference).toBe(build.reference)
        expect(selected.revision).toBeGreaterThan(previous.revision)
      } finally {
        await gate.evaluate((held) => held.release())
        await gate.dispose()
      }
      const title = page.getByRole('heading', { level: 1 })
      const chat = page.getByRole('tab', { name: 'Chat', exact: true })
      await expect(chat).toHaveAttribute('aria-selected', 'true')
      await expect(title).toHaveText('Session')
      expect(await opening()).toBe(heldOpening)
      await actions.tap()
      const sheet = page.getByRole('dialog', { name: 'Session actions' })
      await expect(sheet).toHaveAttribute('data-presentation', 'here')
      const monitor = await sheet.evaluateHandle((node) => {
        let wrong = false
        const observer = new MutationObserver(() => {
          if (node.textContent?.includes('3fa9')) wrong = true
        })
        observer.observe(node, { childList: true, subtree: true, characterData: true })
        return { observer, wrong: () => wrong }
      })
      await sheet.getByTestId('close-session-action').tap()
      const question = page.getByRole('dialog', { name: 'Close this session?' })
      const cancel = question.getByRole('button', { name: 'Cancel', exact: true })
      const confirm = question.getByRole('button', { name: 'Close session', exact: true })
      const words = question.getByTestId('close-session-words')
      let shown: { warning: string; description: string; wrong: boolean }
      try {
        await expect(cancel).toBeFocused()
        await expect(cancel).toBeInViewport({ ratio: 1 })
        await expect(words).toContainText('Claude Code stops, and its work ends.')
        await page.screenshot({ path: screenshotPath(`close-selected-${surface}-${test.info().project.name}`) })
        const description = await confirm.evaluate((button) =>
          document.getElementById(button.getAttribute('aria-describedby') ?? '')?.textContent ?? '')
        await expect(confirm).toHaveAccessibleDescription(description)
        shown = { warning: await words.innerText(), description, wrong: await monitor.evaluate((m) => m.wrong()) }
      } finally {
        await monitor.evaluate((m) => m.observer.disconnect())
        await monitor.dispose()
        await cancel.tap()
        await expect(page.getByTestId('sheet')).toHaveCount(0)
        await expect(actions).toBeFocused()
        await expectNoClose(page)
      }
      await expect(chat).toHaveAttribute('aria-selected', 'true')
      await expect(title).toHaveText('Session')
      expect(await opening()).toBe(heldOpening)
      expect((await currentComputer(page)).reference).toBe(build.reference)
      const effects = await page.evaluate(() => {
        const h = window.krTestHost!
        return {
          visits: h.usedHosts, closes: h.standings.carried.filter((call) => call.command === 'sessionClose').length,
          creates: h.sessionCreates.length, sends: h.submissions, prompts: h.promptParams.length, queued: h.queuedParams.length,
          launches: h.launches.length, interrupts: h.interrupts, terminals: h.terminalViews.length
        }
      })
      expect(effects).toEqual({
        visits: [build.reference], closes: 0, creates: 0, sends: 0, prompts: 0, queued: 0, launches: 0, interrupts: 0, terminals: 0
      })
      expect(shown, 'Sessions must identify the Studio selected before publication').toEqual({
        warning: 'Its terminal on Studio 41b2 ends. Claude Code stops, and its work ends.',
        description: 'Studio 41b2',
        wrong: false
      })
    })

    for (const local of [true, false]) {
      test(`Close keeps a ${local ? 'local' : 'removed'} computer out of the wrong pairing on ${surface}`, async ({ page }) => {
        await page.setViewportSize({ width: 390, height: 844 })
        await page.goto(`/harness.html?surface=${surface}&tab=sessions`)
        await page.waitForSelector('.m-shell')
        const other = await page.evaluate(local => {
          const host = window.krTestHost!
          const first = {
            reference: 'studio-reference', name: 'Studio', mark: '3fa9-1c07-b2e4-77ab', in_use: true,
            owner: true, authority: 'view sessions', grant_expires_at_ms: null, in_contact: true
          }
          const second = { ...first, reference: 'build-reference', mark: '41b2-9c0d-77e1-02aa', in_use: false }
          host.setPairing({ hosts: [first, second] })
          if (local) host.reachAsOwner()
          else host.reachAsPairedDevice()
          return second
        }, local)
        await page.locator(`.pl-row[data-session="${SESSION}"]`).tap()
        const actions = page.getByTestId('session-actions')
        const first = await askToClose(page)
        const neutral = 'Its terminal on the computer ends. Claude Code stops, and its work ends.'
        const words = first.question.getByTestId('close-session-words')
        try {
          await expect(words).toHaveText(local ? neutral : 'Its terminal on Studio 3fa9 ends. Claude Code stops, and its work ends.')
          await expect(first.confirm).toHaveAccessibleDescription(local ? '' : 'Studio 3fa9')
          if (!local) await page.evaluate(row => window.krTestHost!.setPairing({ hosts: [row], in_use_known: false }), other)
          await page.screenshot({ path: screenshotPath(`visit-${local ? 'local' : 'removed'}-${surface}-${test.info().project.name}`) })
          await expect(words).toHaveText(neutral)
          await expect(first.confirm).toHaveAccessibleDescription('')
        } finally {
          await first.cancel.tap()
          await expect(actions).toBeFocused()
          await expectNoClose(page)
        }
        if (!local) {
          const again = await askToClose(page)
          try {
            await expect(again.question.getByTestId('close-session-words')).toHaveText(neutral)
            await expect(again.confirm).toHaveAccessibleDescription('')
          } finally {
            await again.cancel.tap()
            await expectNoClose(page)
          }
        }
      })
    }

    test(`Close remembers the computer picked from Needs you before publication on ${surface}`, async ({ page }) => {
      await page.setViewportSize({ width: 390, height: 844 })
      const { studio, build } = await sessions(page, surface, 'Studio', 'STUDIO')
      await page.evaluate(({ id, build }) => {
        const host = window.krTestHost!
        if ('__TAURI_INTERNALS__' in window) throw new Error('Expected the test host')
        host.records.raiseAgentWaiting(id, 'close-identity', 'Claude Code needs you')
        const inbox = host.records.attentionRead({
          session_id: null, include_acknowledged: false, max_items: '200', after: null
        })
        const item = inbox.items.find(row => row.key.endsWith('|~close-identity'))
        if (!item) throw new Error('Missing test alert')
        const peer = { reference: build.reference, name: build.name, inbox_epoch: 3 }
        host.setInboxHosts([{
          ...peer, read_serial: 7, read_at_ms: Date.now(), result: { ...inbox, items: [item] },
          sessions: [{ session_id: id, display_number: '1' }]
        }])
        host.setOtherHosts([{ ...peer, contact: { state: 'in_contact' } }])
        document.dispatchEvent(new Event('visibilitychange'))
      }, { id: SESSION, build })
      await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: /^Needs you/ }).tap()
      const card = page.locator('[data-host="STUDIO"][data-attention$="|~close-identity"]')
      const opener = card.getByRole('button', { name: /^Open terminal/ })
      await opener.scrollIntoViewIfNeeded()
      const actions = page.getByTestId('session-actions')
      const before = await currentComputer(page)
      expect(before.reference).toBe(studio.reference)
      const gate = await page.evaluateHandle(() => ({ release: window.krTestHost!.holdPublications() }))
      const opening = () => page.evaluate(id => window.krTestHost!.standings.tokenOf(id), SESSION)
      let selected: string | undefined
      try {
        await opener.tap()
        await expect(actions).toBeVisible()
        selected = await opening()
        expect(selected).toBeDefined()
        expect((await currentComputer(page)).reference).toBe(build.reference)
      } finally {
        await gate.evaluate(held => held.release())
        await gate.dispose()
      }
      const terminal = page.getByRole('tab', { name: 'Terminal' })
      await expect(terminal).toHaveAttribute('aria-selected', 'true')
      await expect(page.getByTestId('mobile-terminal')).toBeVisible()
      // The older pairing list still points at the first Studio.
      await page.evaluate(hosts => window.krTestHost!.setPairing({ hosts }), [studio, build])
      const { question, cancel, confirm } = await askToClose(page)
      const words = question.getByTestId('close-session-words')
      try {
        await expect(words).toContainText('Claude Code stops')
        await page.screenshot({ path: screenshotPath(`close-from-inbox-${surface}-${test.info().project.name}`) })
        expect(await words.innerText()).toBe('Its terminal on STUDIO 41b2 ends. Claude Code stops, and its work ends.')
        await expect(confirm).toHaveAccessibleDescription('STUDIO 41b2')
      } finally {
        await cancel.tap()
        await expect(page.getByTestId('sheet')).toHaveCount(0)
        await expect(actions).toBeFocused()
        await expectNoClose(page)
        expect(await opening()).toBe(selected)
        expect(await page.evaluate(() => {
          const host = window.krTestHost!
          return {
            visits: host.usedHosts, inputs: host.terminalViews.flatMap(view => view.inputs),
            creates: host.sessionCreates.length, sends: host.submissions, launches: host.launches.length
          }
        })).toEqual({ visits: [build.reference], inputs: [], creates: 0, sends: 0, launches: 0 })
      }
    })

    test(`Close waits for the new foreground after an agent switch on ${surface}`, async ({ page }) => {
      await page.setViewportSize({ width: 390, height: 844 })
      await page.goto(`/harness.html?surface=${surface}&tab=sessions`)
      await page.waitForSelector('.m-shell')
      const session = await page.evaluate(() => {
        const host = window.krTestHost!
        if ('__TAURI_INTERNALS__' in window) throw new Error('Expected the test host')
        host.reachAsPhone({ rights: ['session.view', 'session.close'] })
        host.offerAgents(2)
        const id = host.addWorkingSession()
        host.records.restartAgent(id)
        host.records.bindPlugin(id, 'kalareach/claude-code')
        host.records.setTerminalCommands(id, 'listed')
        document.dispatchEvent(new Event('visibilitychange'))
        return id
      })
      await page.locator(`.pl-row[data-session="${session}"]`).tap()
      const named = 'Its terminal on Studio ends. Claude Code stops, and its work ends.'
      const neutral = 'Its terminal on Studio ends. A program that runs in it stops.'
      const commands = page.getByTestId('palette-commands')
      const caption = page.getByTestId('mobile-conversation').locator(':scope > .m-caption').first()
      await expect(commands).toHaveAccessibleName('Claude Code commands')
      await expect(caption).toHaveText('Claude Code · project-1')
      const initial = await askToClose(page)
      await expect(initial.question.getByTestId('close-session-words')).toHaveText(named)
      await initial.cancel.tap()
      await expect(page.getByTestId('session-actions')).toBeFocused()
      const held = await page.evaluateHandle(id => {
        const host = window.krTestHost!
        const reads = host.hold('sessionRead')
        host.setForeground(id, 'node')
        host.records.restartAgent(id)
        host.records.bindPlugin(id, 'kalareach/codex')
        host.records.setTerminalCommands(id, 'listed')
        return reads
      }, session)
      await expect(commands).toHaveAccessibleName('Codex CLI commands', { timeout: 10_000 })
      const pending = await askToClose(page)
      const words = pending.question.getByTestId('close-session-words')
      await expect(words).toContainText('Its terminal on Studio ends.')
      const switched = await words.innerText()
      await expect.poll(() => held.evaluate(reads => reads.count), { timeout: 12_000 }).toBe(1)
      const delayed = await words.innerText()
      await pending.cancel.tap()
      await expect(page.getByTestId('session-actions')).toBeFocused()
      const final = await askToClose(page)
      await expect(words).toContainText('Its terminal on Studio ends.')
      const reopened = await words.innerText()
      await page.screenshot({ path: screenshotPath(`close-foreground-${surface}-${test.info().project.name}`) })
      try {
        await held.evaluate(reads => reads.release())
        await expect(caption).toHaveText('node · project-1')
        await expect(words).toHaveText(neutral)
        await expect(commands).toHaveAccessibleName('Codex CLI commands')
      } finally {
        await held.dispose()
        await final.cancel.tap()
        await expect(page.getByTestId('session-actions')).toBeFocused()
        await expectNoClose(page)
      }
      expect(await page.evaluate(() => {
        const h = window.krTestHost!
        return [h.standings.opens.length, h.standings.leaves.length, h.launches.length, h.submissions, h.terminalViews.length]
      })).toEqual([1, 0, 0, 0, 0])
      expect([switched, delayed, reopened], 'Close must not name a retired program').toEqual([neutral, neutral, neutral])
    })
  }
})

test.describe('computer marks in New session and Close', () => {
  test.use({ hasTouch: true, reducedMotion: 'reduce', actionTimeout: 10_000 })

  for (const surface of SURFACES) {
    for (const length of [2, 4]) {
      test(`shows ${length} mark groups to distinguish the selected computer on ${surface}`, async ({ page }) => {
        await page.setViewportSize({ width: 320, height: 568 })
        await withSystemTextScale(page, SIZES[1].text.scale)
        const { studio, build } = await sessions(page, surface, 'Studio', 'Office')
        const other = { ...build, name: 'STUDIO', mark: length === 2 ? '3fa9-9c0d-77e1-02aa' : '3fa9-1c07-b2e4-02aa' }
        await page.evaluate(hosts => window.krTestHost!.setPairing({ hosts }), [studio, other])
        const here = page.getByTestId('computer-heading').locator('.pl-mark')
        const there = page.locator('[data-computer="build-reference"] .pl-mark')
        await expect(here).toBeVisible()
        await expect(there).toBeVisible()
        const headings = [await here.textContent(), await there.textContent()]
        const opener = page.getByTestId('new-session-control')
        const markFits = (mark: Locator) => mark.evaluate(node => {
          const sheet = node.closest('.sheet')!
          const box = sheet.getBoundingClientRect()
          const range = document.createRange()
          range.selectNodeContents(node)
          const lines = [...range.getClientRects()].filter(r => r.width > 0)
          return lines.length > 0 && sheet.scrollWidth - sheet.clientWidth <= 1 &&
            lines.every(line => line.left >= box.left - 0.5 && line.right <= box.right + 0.5)
        })
        const description = async (button: Locator) => {
          const value = await button.evaluate(node =>
            document.getElementById(node.getAttribute('aria-describedby') ?? '')?.textContent ?? '')
          await expect(button).toHaveAccessibleDescription(value)
          return value
        }
        const picture = (name: string) => page.screenshot({
          path: screenshotPath(`mark-${length}-${name}-${surface}-${test.info().project.name}`)
        })
        await opener.tap()
        const sheet = page.getByRole('dialog', { name: 'New session' })
        await expect(sheet).toHaveAttribute('data-presentation', 'here')
        const start = sheet.getByRole('button', { name: 'Start', exact: true })
        const computer = sheet.getByTestId('new-session-computer')
        const newMark = computer.locator('.pl-mark')
        await expect(newMark).toBeVisible()
        await page.evaluate(async () => { await document.fonts.ready })
        expect(await computer.evaluate(node => parseFloat(getComputedStyle(node).fontSize))).toBeGreaterThanOrEqual(43)
        const added = [await computer.textContent(), await description(start)]
        const newFits = await markFits(newMark)
        await expectReached(start, TARGET[surface])
        await picture('new')
        await sheet.getByRole('button', { name: 'Close new session' }).tap()
        await expect(opener).toBeFocused()

        await page.locator(`.pl-row[data-session="${SESSION}"]`).tap()
        const { question, cancel, confirm } = await askToClose(page)
        const words = question.getByTestId('close-session-words')
        const closeMark = words.locator('.pl-mark')
        await expect(closeMark).toBeVisible()
        await expect(words).toContainText('Claude Code stops')
        const closed = [await words.textContent(), await description(confirm)]
        const closeFits = await markFits(closeMark)
        await picture('close')
        await expectReached(cancel, TARGET[surface])
        await cancel.tap()
        await expect(page.getByTestId('session-actions')).toBeFocused()
        await expectNoClose(page)
        expect((await currentComputer(page)).reference).toBe(studio.reference)
        expect(await page.evaluate(() => {
          const host = window.krTestHost!
          return [host.usedHosts.length, host.sessionCreates.length, host.submissions, host.launches.length]
        })).toEqual([0, 0, 0, 0])
        const expected = length === 2 ? '3fa9-1c07' : studio.mark
        expect.soft(headings, 'computer headings').toEqual([expected, length === 2 ? '3fa9-9c0d' : other.mark])
        expect.soft(added, 'New session text and Start description').toEqual([`On Studio ${expected}`, `On Studio ${expected}`])
        expect.soft(closed, 'Close warning and button description').toEqual([
          `Its terminal on Studio ${expected} ends. Claude Code stops, and its work ends.`, `Studio ${expected}`
        ])
        expect([newFits, closeFits]).toEqual([true, true])
      })
    }
  }
})

async function noticePair(page: Page, surface: Surface, otherName: string) {
  await page.goto('/harness.html?surface=' + surface + '&tab=attention')
  await expect(page.getByTestId('needs-you-list')).toBeVisible()
  return page.evaluate(({ id, otherName }) => {
    const host = window.krTestHost
    if (!host || '__TAURI_INTERNALS__' in window || host.standings.opens.length) throw new Error('Expected a fresh test host')
    const studio = {
      reference: 'studio-reference', name: 'Studio', mark: '3fa9-1c07-b2e4-77ab', in_use: true,
      owner: true, authority: 'view sessions', grant_expires_at_ms: null, in_contact: true
    }
    const build = { ...studio, reference: 'build-reference', name: otherName, mark: '41b2-9c0d-77e1-02aa', in_use: false }
    host.setHostInUse({ kind: 'paired', reference: studio.reference, name: studio.name })
    host.setPairing({ hosts: [studio, build] })
    host.records.raiseNotices(id, 1)
    const inbox = host.records.attentionRead({
      session_id: null, include_acknowledged: false, max_items: '200', after: null
    })
    const item = inbox.items.find(row =>
      row.session_id === id && row.rule === 'attention.application_notice' && row.summary === 'Notice 1')
    if (!item) throw new Error('Missing the application notice')
    const peer = { reference: build.reference, name: build.name, inbox_epoch: 3 }
    host.setInboxHosts([{
      ...peer, read_serial: 7, read_at_ms: Date.now(), result: { ...inbox, items: [item] },
      sessions: [{ session_id: id, display_number: '1' }]
    }])
    host.setOtherHosts([{ ...peer, contact: { state: 'in_contact' } }])
    document.dispatchEvent(new Event('visibilitychange'))
    return { studio, build, key: item.key }
  }, { id: SESSION, otherName })
}

test.describe('the session opened from an application notice', () => {
  test.use({ hasTouch: true, reducedMotion: 'reduce', viewport: { width: 390, height: 844 }, serviceWorkers: 'block' })

  for (const surface of SURFACES) {
    for (const source of ['here', 'published', 'delayed'] as const) {
      test(`Close follows the ${source} computer from the main notice row on ${surface}`, async ({ page }) => {
        const { studio, build, key } = await noticePair(page, surface, 'STUDIO')

        const inbox = page.getByRole('group', { name: 'Filter the inbox' })
        const row = (name: string) => page.locator(`button[data-host="${name}"][data-kind="notice"][data-attention="${key}"]`)
        await expect(row(build.name)).toHaveCount(0)
        await inbox.getByRole('button', { name: 'All', exact: true }).tap()
        const selected = source === 'here' ? studio : build
        const entry = row(selected.name)
        await expect(entry).toHaveCount(1)
        await expect(entry).toContainText('Session 1')
        await expect(entry.locator('..').getByRole('button', { name: 'Open terminal', exact: true })).toHaveCount(1)
        await entry.scrollIntoViewIfNeeded()
        const before = await currentComputer(page)
        expect(before.reference).toBe(studio.reference)
        const gate = source === 'published' ? null :
          await page.evaluateHandle(() => ({ release: window.krTestHost!.holdPublications() }))
        const visits = source === 'here' ? [] : [build.reference]
        const expected = selected.name + ' ' + selected.mark.split('-')[0]
        const chat = page.getByRole('tab', { name: 'Chat', exact: true })
        const actions = page.getByTestId('session-actions')
        const token = () => page.evaluate(id => window.krTestHost!.standings.tokenOf(id), SESSION)
        let opening: string | undefined
        const seen: string[][] = []
        const inspect = async (stage: string) => {
          const { question, cancel, confirm } = await askToClose(page)
          const words = question.getByTestId('close-session-words')
          try {
            await expect(words.locator('.pl-mark')).toBeVisible()
            await expect(words).toContainText('Claude Code stops, and its work ends.')
            await expect(cancel).toBeFocused()
            await expectReached(cancel, TARGET[surface])
            const description = await confirm.evaluate(button =>
              document.getElementById(button.getAttribute('aria-describedby') ?? '')?.textContent ?? '')
            await expect(confirm).toHaveAccessibleDescription(description)
            seen.push([stage, await words.innerText(), description])
            await page.screenshot({ path: screenshotPath(`notice-row-${source}-${stage}-${surface}-${test.info().project.name}`) })
          } finally {
            await cancel.tap()
            await expect(page.getByTestId('sheet')).toHaveCount(0)
            await expect(actions).toBeFocused()
            await expectNoClose(page)
          }
          await expect(chat).toHaveAttribute('aria-selected', 'true')
          expect(await token()).toBe(opening)
        }
        try {
          // Tap the notice itself. Its adjacent Open terminal button takes a different route.
          await entry.tap()
          await expect(actions).toBeVisible()
          await expect(chat).toHaveAttribute('aria-selected', 'true')
          await expect(page.getByRole('button', { name: /^Back to Needs you/ })).toBeVisible()
          opening = await token()
          expect(opening).toBeDefined()
          expect((await currentComputer(page)).reference).toBe(selected.reference)
          expect(await page.evaluate(() => window.krTestHost!.usedHosts)).toEqual(visits)
          await inspect('first')
        } finally {
          if (gate) {
            await gate.evaluate(held => held.release())
            await gate.dispose()
          }
        }
        if (source === 'delayed') await inspect('reopened')
        expect(await page.evaluate(() => {
          const h = window.krTestHost!
          return {
            visits: h.usedHosts, opens: h.standings.opens.map(row => row.sessionId), leaves: h.standings.leaves.length,
            creates: h.sessionCreates.length, launches: h.launches.length, terminals: h.terminalViews.length,
            sends: h.submissions, interrupts: h.interrupts, prompts: h.promptParams.length, queued: h.queuedParams.length
          }
        })).toEqual({ visits, opens: [SESSION], leaves: 0, creates: 0, launches: 0, terminals: 0, sends: 0, interrupts: 0, prompts: 0, queued: 0 })
        const stages = source === 'delayed' ? ['first', 'reopened'] : ['first']
        expect(seen, 'Close and the accessible description must identify the computer of the notice').toEqual(
          stages.map(stage => [stage, `Its terminal on ${expected} ends. Claude Code stops, and its work ends.`, expected])
        )
      })
    }

    test(`distinguishes application notices from two computers named Studio on ${surface}`, async ({ page }) => {
      const { key } = await noticePair(page, surface, 'Studio')
      const entries = page.locator(`button[data-host="Studio"][data-kind="notice"][data-attention="${key}"]`)
      const inbox = page.getByRole('group', { name: 'Filter the inbox' })
      await inbox.getByRole('button', { name: 'All', exact: true }).tap()
      await expect(entries).toHaveCount(2)
      await page.evaluate(async () => { await document.fonts.ready })
      const observed = []
      for (const index of [0, 1]) {
        const row = entries.nth(index)
        const where = row.locator('.m-row-where')
        await where.scrollIntoViewIfNeeded()
        await expect(where).toBeInViewport()
        await expect(row.locator('.m-row-title')).toHaveText('Notice 1')
        const terminal = row.locator('..').getByRole('button', { name: 'Open terminal', exact: true })
        const name = await row.getAttribute('aria-label')
        const description = await terminal.evaluate(node =>
          document.getElementById(node.getAttribute('aria-describedby') ?? '')?.textContent ?? '')
        await expect(row).toHaveAccessibleName(name!)
        await expect(terminal).toHaveAccessibleDescription(description)
        observed.push({ where: await where.innerText(), name, description })
        await page.screenshot({ path: screenshotPath(`notice-studio-${index}-${surface}-${test.info().project.name}`) })
      }
      expect(await page.evaluate(() => {
        const h = window.krTestHost!
        return [h.usedHosts.length, h.standings.opens.length, h.terminalViews.length, h.launches.length, h.submissions]
      })).toEqual([0, 0, 0, 0, 0])
      // Both notices have the same time. The one on the computer in use comes first.
      expect(observed, 'each notice and its terminal action must identify the same Studio').toEqual(
        ['Studio 3fa9 · Session 1', 'Studio 41b2 · Session 1'].map(where => ({
          where, name: expect.stringContaining(where), description: where
        }))
      )
    })

    test(`updates each notice mark when the paired list changes on ${surface}`, async ({ page }) => {
      await page.setViewportSize({ width: 320, height: 568 })
      await withSystemTextScale(page, SIZES[1].text.scale)
      const { studio, build, key } = await noticePair(page, surface, 'Studio')
      const rows = page.locator(`button[data-kind="notice"][data-attention="${key}"]`)
      await page.getByRole('group', { name: 'Filter the inbox' }).getByRole('button', { name: 'All', exact: true }).tap()
      const locations = rows.locator('.m-row-where')
      await expect(locations).toHaveText(['Studio 3fa9 · Session 1', 'Studio 41b2 · Session 1'])
      const publish = (known: boolean, other: typeof build) => page.evaluate(
        change => window.krTestHost!.setPairing(change), { hosts_known: known, hosts: [other, studio] }
      )
      await publish(false, build)
      await expect(locations).toHaveText(['Studio · Session 1', 'Studio · Session 1'])
      const terminal = (index: number) =>
        rows.nth(index).locator('..').getByRole('button', { name: 'Open terminal', exact: true })
      for (const index of [0, 1]) {
        await expect(rows.nth(index)).toHaveAccessibleName(/ Studio · Session 1\.$/)
        await expect(terminal(index)).toHaveAccessibleDescription('')
      }
      const other = { ...build, mark: '3fa9-1c07-b2e4-02aa' }
      await publish(true, other)
      const marks = [studio.mark, other.mark]
      await expect(locations).toHaveText(marks.map(mark => `Studio ${mark} · Session 1`))
      await page.evaluate(async () => { await document.fonts.ready })
      for (const index of [0, 1]) {
        const mark = rows.nth(index).locator('.pl-mark')
        await expect(mark).toHaveText(marks[index])
        await mark.scrollIntoViewIfNeeded()
        await expect(mark).toBeInViewport()
        expect(await mark.evaluate(node => {
          const row = node.closest('button')!
          const box = row.getBoundingClientRect()
          const range = document.createRange()
          range.selectNodeContents(node)
          const lines = [...range.getClientRects()].filter(r => r.width > 0)
          return parseFloat(getComputedStyle(node).fontSize) > 30 && lines.length > 0 &&
            row.scrollWidth <= row.clientWidth + 1 && box.left >= 0 && box.right <= window.innerWidth &&
            lines.every(line => line.left >= box.left && line.right <= box.right)
        })).toBe(true)
        const where = `Studio ${marks[index]} · Session 1`
        await expect(rows.nth(index)).toHaveAccessibleName(new RegExp(where))
        await expect(terminal(index)).toHaveAccessibleDescription(where)
        await page.screenshot({ path: screenshotPath(`notice-full-${index}-${surface}-${test.info().project.name}`) })
      }
      expect((await currentComputer(page)).reference).toBe(studio.reference)
      expect(await page.evaluate(() => window.krTestHost!.usedHosts)).toEqual([])
    })

    test(`keeps unique computer names unchanged in application notices on ${surface}`, async ({ page }) => {
      const { key } = await noticePair(page, surface, 'Office')
      await page.getByRole('group', { name: 'Filter the inbox' }).getByRole('button', { name: 'All', exact: true }).tap()
      for (const name of ['Studio', 'Office']) {
        const row = page.locator(`button[data-host="${name}"][data-kind="notice"][data-attention="${key}"]`)
        await expect(row.locator('.m-row-where')).toHaveText(`${name} · Session 1`)
        await expect(row).toHaveAccessibleName(new RegExp(` ${name} · Session 1\\.$`))
        await expect(row.locator('.pl-mark')).toHaveCount(0)
        const terminal = row.locator('..').getByRole('button', { name: 'Open terminal', exact: true })
        await expect(terminal).toHaveAccessibleDescription('')
      }
    })

    test(`keeps both notices distinct until the connection drops the removed Studio on ${surface}`, async ({ page }) => {
      const { key, studio } = await noticePair(page, surface, 'Studio')
      const rows = page.locator(`button[data-kind="notice"][data-attention="${key}"]`)
      const places = rows.locator('.m-row-where')
      await page.getByRole('group', { name: 'Filter the inbox' }).getByRole('button', { name: 'All', exact: true }).tap()
      await expect(places).toHaveText(['Studio 3fa9 · Session 1', 'Studio 41b2 · Session 1'])
      const held = await page.evaluateHandle(remaining => {
        const host = window.krTestHost!
        const release = host.holdPublications()
        host.setPairing({ hosts: [remaining] })
        return { release }
      }, studio)
      const terminal = (row: Locator) => row.locator('..').getByRole('button', { name: 'Open terminal', exact: true })
      try {
        await expect(places).toHaveText(['Studio · Session 1', 'A computer · Session 1'])
        await expect(rows.locator('.pl-mark')).toHaveCount(0)
        await expect(rows.first()).toHaveAccessibleName(/ Studio · Session 1\.$/)
        await expect(terminal(rows.first())).toHaveAccessibleDescription('')
        await expect(rows.last()).toHaveAccessibleName(/ A computer · Session 1\.$/)
        await expect(terminal(rows.last())).toHaveAccessibleDescription('A computer · Session 1')
        await expect(terminal(rows.last())).toHaveAttribute('aria-describedby', (await places.last().getAttribute('id'))!)
        await rows.last().scrollIntoViewIfNeeded()
        await page.screenshot({ path: screenshotPath(`removed-notice-${surface}-${test.info().project.name}`) })
      } finally {
        await held.evaluate(gate => gate.release())
        await held.dispose()
      }
      await expect(places).toHaveText(['Session 1'])
      await expect(rows).not.toHaveAccessibleName(/Studio|3fa9|41b2|A computer/)
      await expect(rows.locator('.pl-mark')).toHaveCount(0)
      await expect(terminal(rows)).not.toHaveAttribute('aria-describedby')
      await expect(terminal(rows)).toHaveAccessibleDescription('')
      expect(await page.evaluate(() => {
        const h = window.krTestHost!
        return [h.usedHosts.length, h.forgottenHosts.length, h.standings.opens.length, h.terminalViews.length, h.submissions]
      })).toEqual([0, 0, 0, 0, 0])
    })
  }
})

test.describe('renaming a paired computer during a visit', () => {
  test.use({ hasTouch: true, reducedMotion: 'reduce', viewport: { width: 390, height: 844 }, serviceWorkers: 'block' })

  async function stayed(page: Page, reference: string, token: string | undefined) {
    await expectNoClose(page)
    await expect(page.getByTestId('sheet')).toHaveCount(0)
    await expect(page.getByTestId('session-actions')).toBeFocused()
    expect((await currentComputer(page)).reference).toBe(reference)
    expect(await page.evaluate(id => {
      const h = window.krTestHost!
      return {
        opening: h.standings.tokenOf(id), visits: h.usedHosts, forgotten: h.forgottenHosts,
        opens: h.standings.opens.map(row => row.sessionId), leaves: h.standings.leaves.length,
        creates: h.sessionCreates.length, terminals: h.terminalViews.length, launches: h.launches.length,
        messages: h.submissions, queued: h.queuedParams.length, prompts: h.promptParams.length
      }
    }, SESSION)).toEqual({ opening: token, visits: [reference], forgotten: [], opens: [SESSION], leaves: 0,
      creates: 0, terminals: 0, launches: 0, messages: 0, queued: 0, prompts: 0 })
  }

  for (const surface of SURFACES) {
    test('opens the right computer from a notice during a rename on ' + surface, async ({ page }) => {
      const { key, studio, build } = await noticePair(page, surface, 'Studio')
      const rows = page.locator('button[data-kind="notice"][data-attention="' + key + '"]')
      await page.getByRole('group', { name: 'Filter the inbox' }).getByRole('button', { name: 'All', exact: true }).tap()
      const places = rows.locator('.m-row-where')
      const other = rows.last()
      const terminal = other.locator('..').getByRole('button', { name: 'Open terminal', exact: true })
      const verify = async (first: string, second: string) => {
        await expect(places).toHaveText([first + ' · Session 1', second + ' · Session 1'])
        await expect(other).toHaveAccessibleName(new RegExp(' ' + second + ' · Session 1\\.$'))
        await expect(terminal).toHaveAccessibleDescription(second + ' · Session 1')
        await expect(terminal).toHaveAttribute('aria-describedby', (await places.last().getAttribute('id'))!)
      }
      await verify('Studio 3fa9', 'Studio 41b2')
      const paused = await page.evaluateHandle(() => ({ release: window.krTestHost!.holdPublications() }))
      try {
        const rename = (name: string) => page.evaluate(
          hosts => window.krTestHost!.setPairing({ hosts }), [studio, { ...build, name }]
        )
        await rename('Office')
        await verify('Studio', 'A computer')
        await expect(rows.locator('.pl-mark')).toHaveCount(0)
        await rename('Studio')
        await verify('Studio 3fa9', 'Studio 41b2')
        await rename('Office')
        await verify('Studio', 'A computer')
        await other.scrollIntoViewIfNeeded()
        await other.tap()
        await expect(page.getByTestId('session-actions')).toBeVisible()
        expect((await currentComputer(page)).reference).toBe(build.reference)
      } finally {
        await paused.evaluate(gate => gate.release())
        await paused.dispose()
      }
      const token = await page.evaluate(id => window.krTestHost!.standings.tokenOf(id), SESSION)
      expect(token).toBeDefined()
      await expect(page.getByRole('tab', { name: 'Chat', exact: true })).toHaveAttribute('aria-selected', 'true')
      const { question, confirm, cancel } = await askToClose(page)
      try {
        await expect(question.getByTestId('close-session-words')).toContainText('Its terminal on Office ends.')
        await expect(confirm).toHaveAccessibleDescription('')
        await expect(question.locator('.pl-mark')).toHaveCount(0)
      } finally {
        await cancel.tap()
      }
      await stayed(page, build.reference, token)
    })

    test('refreshes the open Close question and waits for the next read after a rename on ' + surface, async ({ page }) => {
      const { key, studio, build } = await noticePair(page, surface, 'Office')
      await page.getByRole('group', { name: 'Filter the inbox' }).getByRole('button', { name: 'All', exact: true }).tap()
      const row = page.locator('button[data-kind="notice"][data-host="Office"][data-attention="' + key + '"]')
      await expect(row.locator('.m-row-where')).toHaveText('Office · Session 1')
      await row.tap()
      await expect(page.getByTestId('session-actions')).toBeVisible()
      const token = await page.evaluate(id => window.krTestHost!.standings.tokenOf(id), SESSION)
      expect(token).toBeDefined()
      const rename = (first: string) => page.evaluate(hosts => {
        const h = window.krTestHost!
        h.setPairing({ hosts })
        h.setHostInUse({ kind: 'paired', reference: hosts[1].reference, name: hosts[1].name })
      }, [{ ...studio, name: first, in_use: false }, { ...build, name: 'Studio', in_use: true }])
      const words = page.getByTestId('close-session-words')
      const open = await askToClose(page)
      try {
        await expect(words).toContainText('Its terminal on Office ends.')
        await expect(open.confirm).toHaveAccessibleDescription('')
        // Both references and both endpoint marks stay fixed. Office now names the other computer.
        await rename('Office')
        await expect(open.cancel).toBeFocused()
        await expect(words).toContainText('Its terminal on Studio ends.')
        await expect(open.confirm).toHaveAccessibleDescription('')
      } finally {
        await open.cancel.tap()
      }
      await stayed(page, build.reference, token)
      await rename('Studio')
      const paused = await page.evaluateHandle(() => ({ release: window.krTestHost!.holdPairingView() }))
      const next = await askToClose(page)
      try {
        await expect(next.cancel).toBeFocused()
        await expect(words).toContainText('Its terminal on the computer ends.')
        await expect(next.confirm).toHaveAccessibleDescription('')
        await paused.evaluate(gate => gate.release())
        await expect(words).toContainText('Its terminal on Studio 41b2 ends.')
        await expect(next.confirm).toHaveAccessibleDescription('Studio 41b2')
        await expect(next.cancel).toBeFocused()
      } finally {
        await paused.evaluate(gate => gate.release())
        await paused.dispose()
        await next.cancel.tap()
      }
      await stayed(page, build.reference, token)
    })

    test('ignores late pairing replies and hides the name when records are unavailable on ' + surface, async ({ page }) => {
      const { key, studio, build } = await noticePair(page, surface, 'Studio')
      await page.getByRole('group', { name: 'Filter the inbox' }).getByRole('button', { name: 'All', exact: true }).tap()
      const rows = page.locator('button[data-kind="notice"][data-attention="' + key + '"]')
      await expect(rows.locator('.pl-mark')).toHaveText(['3fa9', '41b2'])
      await rows.last().tap()
      await expect(page.getByTestId('session-actions')).toBeVisible()
      const token = await page.evaluate(id => window.krTestHost!.standings.tokenOf(id), SESSION)
      expect(token).toBeDefined()
      const update = (first: string, second: string) => page.evaluate(
        hosts => window.krTestHost!.setPairing({ hosts, hosts_known: true }),
        [{ ...studio, name: first, in_use: false }, { ...build, name: second, in_use: true }]
      )
      const words = page.getByTestId('close-session-words')
      const check = async (name: string, marked: boolean) => {
        await expect(words).toContainText('Its terminal on ' + name + ' ends.')
        await expect(words.locator('.pl-mark')).toHaveCount(marked ? 1 : 0)
        await expect(page.getByTestId('close-session-confirm')).toHaveAccessibleDescription(marked ? name : '')
        await expect(page.getByRole('button', { name: 'Cancel', exact: true })).toBeFocused()
      }
      const first = await askToClose(page)
      try {
        await check('Studio 41b2', true)
        await update('Studio', 'Office')
        await check('Office', false)
        await update('OFFICE', 'Office')
        await check('Office 41b2', true)
        await page.evaluate(() => window.krTestHost!.setPairing({ hosts_known: false, hosts: [] }))
        await check('the computer', false)
        await update('OFFICE', 'Office')
        await check('Office 41b2', true)
      } finally {
        await first.cancel.tap()
      }
      await stayed(page, build.reference, token)
      const paused = await page.evaluateHandle(() => ({ release: window.krTestHost!.holdPairingView() }))
      const latest = await askToClose(page)
      try {
        await check('the computer', false)
        await update('Studio', 'Studio')
        await check('Studio 41b2', true)
        await paused.evaluate(gate => gate.release())
        await check('Studio 41b2', true)
        await page.evaluate(() => window.krTestHost!.failPairingRecords())
        await check('the computer', false)
        await page.evaluate(() => window.krTestHost!.openPairingRecords())
        await check('Studio 41b2', true)
      } finally {
        await paused.evaluate(gate => gate.release())
        await paused.dispose()
        await latest.cancel.tap()
      }
      await stayed(page, build.reference, token)
    })
  }
})
