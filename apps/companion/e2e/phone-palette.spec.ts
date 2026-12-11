/**
 * The conversation of a session with no agent, on the phone: it holds the palette of the host's agent starts.
 *
 * A session opens on the conversation with the switch drawn. Each start is the row's own control. A press of a
 * start ends in the terminal with the agent started: one take of control and one launch. Where no start can be
 * made, the surface's own reason says why, with the switch's `Terminal` where the person can cure it there; a host
 * that offers no agent says the one line. Every scene runs on the phone's two sizes at the ordinary text size and
 * at the largest, and keeps a picture of the palette in its state.
 */

import { expect, test, type Page } from './page-errors'

import { SETTLE_MS } from '../src/mobile/session/settle'
import { screenshotPath } from './evidence'
import { LARGEST, withSystemTextScale } from './phone-sizes'

const PHONES = [
  { label: '390x844', width: 390, height: 844 },
  { label: '320x568', width: 320, height: 568 }
] as const

/** The ordinary text size and the largest, set as the system's own text size is (some rules read it). */
const TEXTS = [
  { label: 'text-100', scale: 1 },
  { label: 'text-312', scale: LARGEST }
] as const

/** What the host says of the launch surface and its agents in a scene. */
type Scene = 'lit' | 'none' | 'held' | 'prompt' | 'unserved'

/** Before a picture of the starts: no start's words are cut, and a touch at the centre of each reaches it. */
async function expectStartsWhole(page: Page): Promise<void> {
  const buttons = page.getByRole('group', { name: 'Start an agent' }).getByRole('button')
  const count = await buttons.count()
  expect(count, 'the palette draws its starts').toBeGreaterThan(0)
  for (let each = 0; each < count; each += 1) {
    const button = buttons.nth(each)
    await button.scrollIntoViewIfNeeded()
    const seen = await button.evaluate((node) => {
      const box = node.getBoundingClientRect()
      const at = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2)
      const words = node.querySelector('span')
      return {
        reached: at !== null && node.contains(at),
        cut: words === null ? 0 : words.scrollWidth - words.clientWidth,
        within: box.left >= -0.5 && box.right <= window.innerWidth + 0.5
      }
    })
    expect(seen.reached, `a touch at the centre of start ${String(each)} reaches it`).toBe(true)
    expect(seen.cut, `the words of start ${String(each)} are not cut`).toBeLessThanOrEqual(1)
    expect(seen.within, `start ${String(each)} stands within the screen's width`).toBe(true)
  }
}

/** Opens a session that holds no agent, on the phone, with the host saying what the scene says. */
async function openSession(
  page: Page,
  phone: (typeof PHONES)[number],
  text: (typeof TEXTS)[number],
  scene: Scene
): Promise<void> {
  await page.setViewportSize({ width: phone.width, height: phone.height })
  await withSystemTextScale(page, text.scale)
  await page.goto('/harness.html?surface=ios&tab=attention')
  const id = await page.evaluate((name) => {
    const host = window.krTestHost
    if (host === undefined) return ''
    host.offerAgents(name === 'none' ? 0 : 2)
    if (name === 'held') host.computerHoldsInput(true)
    if (name === 'prompt') host.launchScenario('not_at_prompt')
    if (name === 'unserved') host.launchScenario('not_served')
    const added = host.addWorkingSession()
    document.dispatchEvent(new Event('visibilitychange'))
    return added
  }, scene)
  expect(id).not.toBe('')
  await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: /^Sessions/ }).click()
  await page.locator(`.pl-row[data-session="${id}"]`).click()
  await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'semantic')
  await expect(page.getByRole('tablist', { name: 'Session view' })).toHaveCount(1)
}

/** Keeps a picture of the page in the evidence folder, in its state, for the size and the text. */
async function picture(
  page: Page,
  state: string,
  phone: (typeof PHONES)[number],
  text: (typeof TEXTS)[number]
): Promise<void> {
  await page.evaluate(() => Promise.all(document.getAnimations().map((each) => each.finished.catch(() => undefined))))
  const file = `palette-${state}-${phone.label}-${text.label}-${test.info().project.name}`
  await page.screenshot({ path: screenshotPath(file) })
}

for (const phone of PHONES) {
  for (const text of TEXTS) {
    const where = `${phone.label}, ${text.label}`

    test(`a shell opens on the conversation with the palette, and a press of a start ends in the terminal with the agent started, ${where}`, async ({
      page
    }) => {
      await openSession(page, phone, text, 'lit')
      const palette = page.getByRole('group', { name: 'Start an agent' })
      await expect(palette.getByRole('button')).toHaveText(['Start Claude Code', 'Start Codex CLI'])
      await expect(page.getByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
      // No field that cannot send, and not the hint that messages do not reach the session.
      await expect(page.getByLabel('Message this session')).toHaveCount(0)
      await expect(page.locator('body')).not.toContainText('Messages from the phone do not reach this session')
      const start = palette.getByRole('button', { name: 'Start Claude Code' })
      await expect(start).toBeEnabled()
      await expectStartsWhole(page)
      await picture(page, 'lit', phone, text)
      await page.waitForTimeout(SETTLE_MS + 100)
      await start.click()
      await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
      await expect.poll(() => page.evaluate(() => window.krTestHost?.launches.length ?? 0)).toBe(1)
      await page.waitForTimeout(500)
      const launches = await page.evaluate(() => window.krTestHost?.launches.map((launch) => launch.command) ?? [])
      expect(launches).toEqual([{ arguments: ['claude'] }])
      const takes = await page.evaluate(
        () => window.krTestHost?.terminalViews.flatMap((view) => view.inputs).filter((input) => input.kind === 'take').length ?? 0
      )
      expect(takes, 'control was taken once, by the press').toBe(1)
      await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
      await picture(page, 'started', phone, text)
    })

    test(`a host that offers no agent says the one line, ${where}`, async ({ page }) => {
      await openSession(page, phone, text, 'none')
      const line = page.getByText('No agent is set up on this computer.')
      await expect(line).toBeVisible()
      await expect(page.getByRole('group', { name: 'Start an agent' })).toHaveCount(0)
      await line.scrollIntoViewIfNeeded()
      await picture(page, 'no-offer', phone, text)
    })

    test(`a terminal that another holds dims the starts and names the holder, with the act that shows the terminal, ${where}`, async ({
      page
    }) => {
      await openSession(page, phone, text, 'held')
      const palette = page.getByRole('group', { name: 'Start an agent' })
      await expect(palette.getByRole('button').first()).toBeDisabled()
      await expect(page.getByTestId('palette-reason')).toHaveText("Another connection holds this terminal's input.")
      await expect(page.getByRole('button', { name: 'Terminal' })).toBeVisible()
      await expectStartsWhole(page)
      await picture(page, 'held-elsewhere', phone, text)
      // A press on a dimmed start reaches nothing: the holder has the input, so nothing was armed, and no take and no
      // launch were asked, and the view stays where it was.
      const first = await palette.getByRole('button').first().boundingBox()
      if (first === null) throw new Error('the first start has no box')
      await page.mouse.click(first.x + first.width / 2, first.y + first.height / 2)
      await page.waitForTimeout(SETTLE_MS + 300)
      await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'semantic')
      expect(await page.evaluate(() => window.krTestHost?.launches.length ?? 0)).toBe(0)
      const takes = await page.evaluate(
        () => window.krTestHost?.terminalViews.flatMap((view) => view.inputs).filter((input) => input.kind === 'take').length ?? 0
      )
      expect(takes).toBe(0)
    })

    test(`a terminal that is not at a prompt says the surface's reason, with the act that shows the terminal, ${where}`, async ({
      page
    }) => {
      await openSession(page, phone, text, 'prompt')
      const palette = page.getByRole('group', { name: 'Start an agent' })
      await expect(palette.getByRole('button').first()).toBeDisabled()
      await expect(page.getByTestId('palette-reason')).toHaveText(
        'The terminal is not at a prompt: something is running in it.'
      )
      await expect(page.getByRole('button', { name: 'Terminal' })).toBeVisible()
      await expectStartsWhole(page)
      await picture(page, 'not-at-prompt', phone, text)
    })

    test(`a host that does not serve the surface says so and draws no start, ${where}`, async ({ page }) => {
      await openSession(page, phone, text, 'unserved')
      await expect(page.getByTestId('palette-reason')).toHaveText('Starting something here is not available on this host.')
      await expect(page.getByRole('group', { name: 'Start an agent' })).toHaveCount(0)
      await picture(page, 'not-served', phone, text)
    })
  }
}
