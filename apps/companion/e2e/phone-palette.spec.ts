/**
 * The conversation of a session with no agent, on the phone: it holds the palette of the host's agent starts.
 *
 * A session opens on the conversation with the switch drawn. Each start is the row's own control. A press of a
 * start ends in the terminal with one take of control and one launch request for that start. Where no start can be
 * made, the surface's own reason says why, with the switch's `Terminal` where the person can cure it there; a host
 * that offers no agent says the one line. Every scene runs on the phone's two sizes at the ordinary text size and
 * at the largest, and keeps a picture of the palette in its state.
 */

import { expect, test, type Locator, type Page } from './page-errors'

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

/** What `touchAtCentre` says where nothing but the start, or what holds it, stands at the centre. */
const NOTHING_ELSE = 'nothing else'

/** What a touch at the centre of one start meets, and the room its words and its box have. */
interface TouchAtCentre {
  /** `NOTHING_ELSE`, or what stands over the centre of the start. */
  readonly met: string
  /** The centre of the start in the screen, where the measure was made. */
  readonly x: number
  readonly y: number
  /** How far the start's words reach past the room they have, in pixels. */
  readonly cut: number
  /** Whether the start's box stands within the screen's width. */
  readonly within: boolean
}

/**
 * Brings one start to the middle of every scroller that holds it, and says what a touch at its centre meets.
 *
 * The scroll and the measure are one task of the page: no frame runs between them, so a rule of the page that
 * moves a pane afterwards (the stream of a conversation that holds no row keeps following its end) cannot carry
 * the start away before it is measured, and no scroll that an engine left half done is measured. A start that is
 * taller than the room in view still has its centre in view. A control that is dimmed may give a touch to what
 * holds it, in an engine that gives none to the control: only an element that is neither the start nor what holds
 * it counts as standing over it.
 */
async function touchAtCentre(button: Locator): Promise<TouchAtCentre> {
  return button.evaluate((node, nothingElse) => {
    node.scrollIntoView({ block: 'center', inline: 'nearest', behavior: 'instant' })
    const box = node.getBoundingClientRect()
    const x = box.left + box.width / 2
    const y = box.top + box.height / 2
    const over = document.elementsFromPoint(x, y)
    const top = over[0] ?? null
    const holds = top !== null && top.contains(node) && node instanceof HTMLButtonElement && node.disabled
    const words = node.querySelector('span')
    const named = (element: Element): string =>
      `${element.tagName.toLowerCase()}${element.className === '' ? '' : `.${String(element.className).split(' ').join('.')}`}`
    return {
      met: top === null ? 'nothing at that point' : node.contains(top) || holds ? nothingElse : named(top),
      x,
      y,
      cut: words === null ? 0 : words.scrollWidth - words.clientWidth,
      within: box.left >= -0.5 && box.right <= window.innerWidth + 0.5
    }
  }, NOTHING_ELSE)
}

/** Before a picture of the starts: no start's words are cut, and a touch at the centre of each reaches it. */
async function expectStartsWhole(page: Page): Promise<void> {
  const buttons = page.getByRole('group', { name: 'Start an agent' }).getByRole('button')
  const count = await buttons.count()
  expect(count, 'the palette draws its starts').toBeGreaterThan(0)
  for (let each = 0; each < count; each += 1) {
    const button = buttons.nth(each)
    await expect
      .poll(async () => (await touchAtCentre(button)).met, {
        message: `what stands over the centre of start ${String(each)}`,
        timeout: 3000
      })
      .toBe(NOTHING_ELSE)
    const seen = await touchAtCentre(button)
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

    test(`a shell opens on the conversation with the palette, and a press of a start ends in the terminal with one take and one launch request, ${where}`, async ({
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
      await picture(page, 'launch-requested', phone, text)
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
      // The press is made where the start stands in view, so that it is a press on the start and not on what is there.
      const first = await touchAtCentre(palette.getByRole('button').first())
      expect(first.met, 'the press is made on the first start').toBe(NOTHING_ELSE)
      await page.mouse.click(first.x, first.y)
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
