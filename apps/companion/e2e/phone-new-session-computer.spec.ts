import { PRESENTATION_DEADLINE } from './bounds'
import { screenshotPath } from './evidence'
import { brokenWords, overrunning } from './layout'
import { expect, test, type Locator, type Page } from './page-errors'
import { ATTENTION_READ_CADENCE_MS } from '../src/model/attention'
import { SETTLE_MS } from '../src/mobile/session/settle'
import { LARGEST, SCREENS, TARGET, TEXTS, withSystemTextScale } from './phone-sizes'

type Surface = keyof typeof TARGET
const INSET = 34
const PATH = '/Users/rs/work/kalareach-web'

test.use({ hasTouch: true })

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
  }, { first, second, inset: INSET })
  await expect(page.getByTestId('computer-heading')).toContainText(first)
  await expect(page.getByTestId('session-second-line').first()).toBeVisible()
  return computers
}

async function sheetAtRest(page: Page) {
  const sheet = page.getByRole('dialog', { name: 'New session' })
  await expect(sheet).toHaveAttribute('data-presentation', 'here', { timeout: PRESENTATION_DEADLINE })
  await expect(sheet.getByRole('button', { name: 'Close new session' })).toBeFocused()
  await page.evaluate(async () => {
    await document.fonts.ready
  })
  return sheet
}

async function changeComputer(page: Page, identifier: string) {
  await page.getByRole('button', { name: 'Change', exact: true }).tap()
  await expect(page.getByTestId('sheet')).toHaveCount(0)
  const other = page.getByTestId('use-host')
  await expect(other).toBeEnabled()
  await expect(other).toContainText(identifier)
  await other.tap()
  await expect(page.getByTestId('host-in-use')).toContainText(identifier)
  await expect.poll(() => page.evaluate(() => window.krTestHost?.usedHosts)).toEqual(['build-reference'])
  await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: 'Sessions' }).tap()
}

async function checkStart(sheet: Locator, surface: Surface) {
  const start = sheet.getByRole('button', { name: 'Start', exact: true })
  await expect(start).toBeEnabled()
  await expect(start).toBeInViewport({ ratio: 1 })
  const target = await start.evaluate((node) => {
    const box = node.getBoundingClientRect()
    return {
      size: Math.min(box.width, box.height),
      clear: innerHeight - box.bottom,
      reachable: [0.2, 0.5, 0.8].every((y) =>
        node.contains(document.elementFromPoint(box.left + box.width / 2, box.top + box.height * y)))
    }
  })
  expect(target.size).toBeGreaterThanOrEqual(TARGET[surface])
  expect(target.clear).toBeGreaterThanOrEqual(INSET - 0.5)
  expect(target.reachable).toBe(true)
  return start
}

async function checkNewSessionLabel(page: Page, opener: Locator) {
  await expect(opener).toHaveAccessibleName('New session')
  await expect(opener).toHaveText('New session', { useInnerText: true })
  await expect(page.getByText('New session', { exact: true }).filter({ visible: true })).toHaveCount(1)
}

async function closed(page: Page, opener: Locator) {
  await expect(page.getByTestId('sheet')).toHaveCount(0, { timeout: PRESENTATION_DEADLINE })
  await expect(opener).toBeFocused()
  expect(await page.evaluate(() => window.krTestHost?.appLeft.count)).toBe(0)
  expect(await page.evaluate(() => window.krTestHost?.sessionCreates)).toEqual([])
}

async function chooseSecondStudio(page: Page, surface: Surface) {
  await page.setViewportSize({ width: 390, height: 844 })
  await page.emulateMedia({ reducedMotion: 'reduce' })
  const computers = await sessions(page, surface, 'Studio', 'Studio')
  const opener = page.getByTestId('new-session-control')
  await opener.tap()
  const sheet = await sheetAtRest(page)
  const label = sheet.getByTestId('new-session-computer')
  await expect(label).toHaveText('On Studio 3fa9')
  await changeComputer(page, '41b2')
  await expect(page.getByTestId('computer-heading')).toContainText('41b2')
  await expect(page.getByTestId('session-second-line').first()).toBeVisible()
  await opener.tap()
  await sheetAtRest(page)
  await expect(label).toHaveText('On Studio 41b2')
  const folder = sheet.getByRole('radio', { name: 'kalareach-web' })
  await folder.tap()
  await expect(folder).toBeChecked()
  const start = await checkStart(sheet, surface)
  await expect(start).toHaveAccessibleDescription('On Studio 41b2')
  return { ...computers, opener, sheet, label, folder, start }
}

async function currentComputer(page: Page) {
  return page.evaluate(() => {
    const state = window.krTestHost?.connectionHistory().at(-1)
    if (!state?.connected || state.host?.kind !== 'paired' || !state.environment_id) throw new Error('No active computer')
    return { reference: state.host.reference, revision: state.revision, environment: state.environment_id }
  })
}

for (const surface of ['ios', 'android'] as const) {
  test(`keeps the choice when the selected Studio disappears and returns first on ${surface}`, async ({ page }) => {
    const { studio, build, sheet, label, folder, start } = await chooseSecondStudio(page, surface)
    const selected = await currentComputer(page)
    expect(selected.reference).toBe(build.reference)
    const other = { ...studio, in_use: false }
    const otherMark = page.locator('[data-computer="studio-reference"] .pl-mark')
    await expect(otherMark).toHaveText('3fa9')
    const held = await page.evaluateHandle(() => {
      const host = window.krTestHost
      if (!host) throw new Error('Missing test host')
      host.withDefaultShell('managed', 'default')
      host.withCreateAnswer('held')
      return host.hold('hostInfo')
    })

    // The refresh omits the selected row. The connection still belongs to the second Studio.
    await page.evaluate((row) => window.krTestHost?.setPairing({ hosts: [row] }), other)
    await expect(otherMark).toHaveCount(0)
    expect(await currentComputer(page)).toEqual(selected)
    await expect(folder).toBeChecked()
    await expect(start).toBeEnabled()
    await page.screenshot({ path: screenshotPath(`new-session-missing-${surface}-${test.info().project.name}`) })
    expect(await label.innerText(), 'the connected Studio keeps its mark while its row is absent').toBe('On Studio 41b2')
    await expect(label.getByText('41b2', { exact: true })).toBeInViewport({ ratio: 1 })
    await expect(start).toHaveAccessibleDescription('On Studio 41b2')
    await start.tap()
    const pending = sheet.getByRole('button', { name: 'Starting…' })
    await expect(pending).toBeDisabled()
    await expect(pending).toHaveAccessibleDescription('On Studio 41b2')
    await expect.poll(() => held.evaluate((reads) => reads.count)).toBeGreaterThan(0)
    expect(await page.evaluate(() => window.krTestHost?.sessionCreates)).toEqual([])

    await page.evaluate((hosts) => window.krTestHost?.setPairing({ hosts }), [{ ...build, in_use: true }, other])
    await expect(otherMark).toHaveText('3fa9')
    await expect(label).toHaveText('On Studio 41b2')
    await expect(folder).toBeChecked()
    await held.evaluate((reads) => reads.release())
    await held.dispose()
    await expect.poll(() => page.evaluate(() => window.krTestHost?.sessionCreates.length)).toBe(1)
    // The fake shares one environment. The revision changes even if the connection switches back.
    expect(await currentComputer(page)).toEqual(selected)
    expect(await page.evaluate(() => window.krTestHost?.sessionCreates.map((request) => ({
      environment: request.environment_id, cwd: request.cwd
    })))).toEqual([{ environment: selected.environment, cwd: PATH }])
    await expect(pending).toHaveAccessibleDescription('On Studio 41b2')
    await page.evaluate(() => window.krTestHost?.answerHeldCreates())
    await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'semantic')
    await expect(page.getByRole('group', { name: 'Terminal shortcuts' })).toBeVisible()
    expect(await page.evaluate(() => window.krTestHost?.usedHosts)).toEqual([build.reference])
    expect(await page.evaluate(() => window.krTestHost?.sessionCreates)).toHaveLength(1)
    expect(await page.evaluate(() => window.krTestHost?.launches)).toEqual([])
  })

  test(`cancels Start when the connection changes and the selected Studio returns first on ${surface}`, async ({ page }) => {
    const { studio, build, opener, sheet, label, start } = await chooseSecondStudio(page, surface)
    const held = await page.evaluateHandle(() => {
      if (!window.krTestHost) throw new Error('Missing test host')
      return window.krTestHost.hold('hostInfo')
    })
    await start.tap()
    await expect(sheet.getByRole('button', { name: 'Starting…' })).toBeDisabled()
    await expect.poll(() => held.evaluate((reads) => reads.count)).toBeGreaterThan(0)
    await page.evaluate((row) => window.krTestHost?.setPairing({ hosts: [row] }), studio)
    await closed(page, opener)
    expect((await currentComputer(page)).reference).toBe(studio.reference)

    // The old choice comes back first in the list. The second row now owns the connection.
    await page.evaluate((hosts) => window.krTestHost?.setPairing({ hosts }), [build, studio])
    await expect(page.getByTestId('computer-heading')).toContainText('3fa9')
    await held.evaluate((reads) => reads.release())
    await held.dispose()
    await expect(page.locator('.toast-text', { hasText: 'Not started. The connection changed.' })).toBeVisible()
    await page.keyboard.press('Enter')
    await sheetAtRest(page)
    await expect(label).toHaveText('On Studio 3fa9')
    await expect(start).toHaveAccessibleDescription('On Studio 3fa9')
    await page.keyboard.press('Escape')
    await closed(page, opener)
    expect(await page.evaluate(() => window.krTestHost?.usedHosts)).toEqual([build.reference])
    expect(await page.evaluate(() => window.krTestHost?.standings.opens)).toEqual([])
    expect(await page.evaluate(() => window.krTestHost?.launches)).toEqual([])
  })

  test(`keeps the selected mark while the computer list is slow on ${surface}`, async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 844 })
    await sessions(page, surface, 'Studio', 'Studio')
    const opener = page.getByTestId('new-session-control')
    await opener.tap()
    const sheet = await sheetAtRest(page)
    const computer = sheet.getByTestId('new-session-computer')
    await expect(computer).toHaveText('On Studio 3fa9')
    await changeComputer(page, '41b2')
    const heading = page.getByTestId('computer-heading')
    await expect(heading).toContainText('41b2')

    // Sessions already knows the mark. Keep any further list reads pending across both openings.
    const list = await page.evaluateHandle(() => {
      if (!window.krTestHost) throw new Error('Missing test host')
      return { release: window.krTestHost.holdPairingView() }
    })
    await opener.tap()
    await sheetAtRest(page)
    const start = await checkStart(sheet, surface)
    await expect(start).toHaveAccessibleName('Start')
    await expect(computer).toHaveText('On Studio 41b2')
    await expect(computer.getByText('41b2', { exact: true })).toBeInViewport({ ratio: 1 })
    await expect(start).toHaveAccessibleDescription('On Studio 41b2')

    // The connection changes first. The list still flags the other Studio as in use.
    await page.evaluate(() => {
      window.krTestHost?.setHostInUse({ kind: 'paired', reference: 'studio-reference', name: 'Studio' })
    })
    await closed(page, opener)
    await expect(heading).toContainText('3fa9')
    await page.keyboard.press('Enter')
    await sheetAtRest(page)
    await expect(computer).toHaveText('On Studio 3fa9')
    await expect(start).toHaveAccessibleDescription('On Studio 3fa9')
    await list.evaluate((gate) => gate.release())
    await list.dispose()
    await page.keyboard.press('Escape')
    await closed(page, opener)
  })

  test(`keeps Start available without a name and with one computer on ${surface}`, async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 844 })
    for (const named of [false, true]) {
      await page.goto(`/harness.html?surface=${surface}&tab=sessions${named ? '&paired=studio' : ''}`)
      await page.waitForSelector('.m-shell')
      await page.evaluate(({ named, inset }) => {
        document.documentElement.style.setProperty('--safe-bottom', `${String(inset)}px`)
        if (named) {
          window.krTestHost?.setHostInUse({ kind: 'paired', reference: 'studio-reference', name: 'studio' })
        }
      }, { named, inset: INSET })
      const opener = page.getByTestId('new-session-control')
      await opener.tap()
      const sheet = await sheetAtRest(page)
      await expect(sheet.getByTestId('new-session-computer')).toHaveText(named ? 'On studio' : 'On your computer')
      await expect(sheet.getByRole('button', { name: 'Change', exact: true })).toHaveCount(0)
      const start = await checkStart(sheet, surface)
      await expect(start).toHaveAccessibleName('Start')
      await expect(start).toHaveAccessibleDescription('')
      await page.keyboard.press('Escape')
      await closed(page, opener)
    }
  })

  test(`identifies same-name computers after Change and cancel on ${surface}`, async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 844 })
    await sessions(page, surface, 'Studio', 'Studio')
    await expect(page.getByTestId('computer-heading')).toContainText('3fa9')
    const control = page.getByTestId('new-session-control')
    await checkNewSessionLabel(page, control)
    await expect(control).toHaveCSS('height', `${String(TARGET[surface])}px`)
    await control.locator('svg').tap()
    const sheet = await sheetAtRest(page)
    const computer = sheet.getByTestId('new-session-computer')
    const before = await computer.innerText()
    await sheet.getByRole('radio', { name: 'kalareach-web' }).tap()
    await expect(sheet.getByRole('radio', { name: 'kalareach-web' })).toBeChecked()
    await changeComputer(page, '41b2')
    await expect(page.getByTestId('computer-heading')).toContainText('41b2')

    // The second computer has no sessions. Its own New session button must get focus back.
    await page.evaluate(() => window.krTestHost?.switchHost('another-environment'))
    const opener = page.locator('.m-empty').getByRole('button', { name: 'New session' })
    await checkNewSessionLabel(page, opener)
    await expect(control).toHaveAccessibleName('New session')
    await opener.tap()
    await sheetAtRest(page)
    await expect(sheet.getByRole('radio')).toHaveCount(1)
    await expect(sheet.getByRole('radio', { name: 'Default folder' })).toBeChecked()
    const after = await computer.innerText()
    const start = await checkStart(sheet, surface)
    await page.keyboard.press('Shift+Tab')
    await expect(start).toBeFocused()
    await page.screenshot({ path: screenshotPath(`new-session-changed-${surface}-${test.info().project.name}`) })
    await expect(start).toHaveCSS('outline-style', 'solid')
    await expect(start).toHaveCSS('outline-width', '2px')
    await expect(start).toHaveCSS('outline-offset', '4px')
    await page.keyboard.press('Escape')
    await closed(page, opener)
    await page.keyboard.press('Enter')
    await sheetAtRest(page)
    const reopened = await computer.innerText()
    expect([before, after, reopened], 'the sheet follows the selected computer mark').toEqual([
      'On Studio 3fa9', 'On Studio 41b2', 'On Studio 41b2'
    ])
    await expect(start).toHaveAccessibleDescription('On Studio 41b2')
    await page.keyboard.press('Enter')
    await closed(page, opener)
  })

  test(`keeps long computer names and folder subtitles readable at the largest text on ${surface}`, async ({ page }) => {
    await page.setViewportSize({ width: 320, height: 568 })
    await page.emulateMedia({ reducedMotion: 'reduce' })
    await withSystemTextScale(page, LARGEST)
    await sessions(page, surface, 'Workshop East', 'Workshop West')
    const opener = page.getByTestId('new-session-control')
    await checkNewSessionLabel(page, opener)
    await page.evaluate(async () => {
      await document.fonts.ready
    })
    await expect(opener).toBeInViewport({ ratio: 1 })
    const label = opener.getByText('New session', { exact: true })
    const { font, lines } = await label.evaluate((node) => {
      const style = getComputedStyle(node)
      return {
        font: parseFloat(style.fontSize),
        lines: node.getBoundingClientRect().height / parseFloat(style.lineHeight)
      }
    })
    expect(font).toBeCloseTo(17 * LARGEST, 1)
    expect(lines).toBeCloseTo(2, 1)
    expect(await brokenWords(page, '.pl-bar')).toEqual([])

    // The two-line action must scroll away so both ends of the list remain reachable.
    const rows = page.locator('.pl-row[data-session]')
    await expect(rows).toHaveCount(3)
    for (const row of [rows.first(), rows.last()]) {
      const number = row.getByTestId('session-number')
      await number.scrollIntoViewIfNeeded()
      await expect(number).toBeInViewport({ ratio: 1 })
      await row.tap({ trial: true })
    }
    await expect(opener).not.toBeInViewport()
    await label.tap()
    const sheet = await sheetAtRest(page)
    const computer = sheet.getByTestId('new-session-computer')
    await expect(computer).toHaveText('On Workshop East')
    await changeComputer(page, 'Workshop West')
    await expect(page.getByTestId('computer-heading')).toContainText('Workshop West')
    await expect(page.getByTestId('session-second-line').first()).toBeVisible()
    await opener.tap()
    await sheetAtRest(page)
    await expect(computer).toHaveText('On Workshop West')
    expect(await computer.evaluate((node) => parseFloat(getComputedStyle(node).fontSize))).toBeGreaterThanOrEqual(43)
    const cuts = await brokenWords(page, '.ns-on')
    await page.screenshot({ path: screenshotPath(`new-session-name-${surface}-${test.info().project.name}`) })
    const start = await checkStart(sheet, surface)

    const folder = sheet.getByRole('radio', { name: 'kalareach-web' })
    await expect(folder).not.toBeChecked()
    await expect(folder).toHaveAccessibleDescription(PATH)
    // Select the folder at its title, with the bottom of its path out of sight.
    const title = await folder.evaluate((input) => {
      const name = input.closest('label')?.querySelector('.ms-row-title')
      if (!name) throw new Error('Missing folder title')
      name.scrollIntoView({ block: 'center' })
      const box = name.getBoundingClientRect()
      return { x: box.left + box.width / 2, y: box.top + box.height / 2 }
    })
    await page.touchscreen.tap(title.x, title.y)
    await expect(folder).toBeChecked()
    const check = sheet.locator('.ns-choice:has(input:checked) .ns-check')
    await expect(check).toHaveCSS('opacity', '1')
    await expect(check).toBeInViewport({ ratio: 1 })
    await sheet.getByRole('radio', { name: 'notes', exact: true }).tap()
    await expect(folder).not.toBeChecked()

    const subtitle = sheet.getByText(PATH, { exact: true })
    const point = await subtitle.evaluate((node) => {
      const body = node.closest('.dialog-body')
      const input = node.closest('label')?.querySelector('input')
      if (!body || !input) throw new Error('Missing folder choice')
      const range = document.createRange()
      range.selectNodeContents(node)
      const lines = Array.from(range.getClientRects()).filter((box) => box.width > 0)
      if (lines.length < 2 || lines.length > 12) throw new Error('Expected a wrapped folder path')
      const clip = body.getBoundingClientRect()
      // Each line must scroll into view and take the same tap as the folder title.
      const origin = body.scrollTop
      const points = lines.map((line) => {
        const x = line.left + line.width / 2
        const centre = origin + line.top + line.height / 2
        body.scrollTop = centre - clip.top - clip.height / 2
        const y = centre - body.scrollTop
        if (
          y - line.height / 2 < clip.top ||
          y + line.height / 2 > clip.bottom ||
          document.elementFromPoint(x, y) !== input
        ) {
          throw new Error('The folder subtitle is clipped or cannot select its folder')
        }
        return { x, y }
      })
      return points[points.length - 1]
    })
    await page.touchscreen.tap(point.x, point.y)
    await expect(folder).toBeChecked()
    await expect(check).toBeInViewport({ ratio: 1 })
    await checkStart(sheet, surface)
    await page.screenshot({ path: screenshotPath(`new-session-folder-${surface}-${test.info().project.name}`) })
    if (surface === 'android') await page.evaluate(() => window.krTestHost?.pressBack())
    else await page.keyboard.press('Escape')
    await closed(page, opener)
    await expect(opener).toBeInViewport({ ratio: 1 })
    await page.keyboard.press('Enter')
    await sheetAtRest(page)
    await expect(sheet.getByRole('radio', { name: 'notes' })).toBeChecked()
    await expect(computer).toHaveText('On Workshop West')
    expect(cuts, 'Change must leave whole words in the computer name').toEqual([])
    await expect(computer).toBeInViewport({ ratio: 1 })
    await expect(start).toHaveAccessibleDescription('On Workshop West')
    expect(await overrunning(page, '[data-testid="new-session-sheet"]')).toEqual([])
    await page.keyboard.press('Enter')
    await closed(page, opener)
  })
}

test.describe('New session and Close', () => {
  test.use({ reducedMotion: 'reduce', serviceWorkers: 'block', viewport: { width: 390, height: 844 } })

  for (const { name, scale } of TEXTS) {
    test('starts in the default folder and closes only the selected Studio session at ' + name, async ({ page, browserName }) => {
      test.setTimeout(55_000)
      const surface = browserName === 'webkit' ? 'ios' : 'android'
      const { width, height } = scale === 1 ? SCREENS[0] : SCREENS[1]
      await page.setViewportSize({ width, height })
      await withSystemTextScale(page, scale)
      const { build } = await sessions(page, surface, 'Studio', 'Studio')
      await page.evaluate(() => {
        const host = window.krTestHost
        if (!host || '__TAURI_INTERNALS__' in window) throw new Error('Expected the scripted host')
        host.reachAsPairedDevice()
        host.withDefaultShell('managed', 'default')
        host.offerAgents(1)
      })
      const picture = (step: string) => page.screenshot({
        path: screenshotPath(['studio-close', browserName, String(width), step].join('-'))
      })
      const effects = () => page.evaluate(() => {
        const host = window.krTestHost!
        const calls = (name: string) => host.standings.carried.filter(call => call.command === name)
          .map(({ sessionId, opening }) => ({ sessionId, opening }))
        return {
          choices: host.usedHosts,
          creates: host.sessionCreates.map(({ cwd, presentation, environment_id }) => ({ cwd, presentation, environment_id })),
          opens: host.standings.opens.map(({ sessionId, opening }) => ({ sessionId, opening })),
          leaves: host.standings.leaves,
          views: calls('openTerminalView'), closes: calls('sessionClose'),
          launches: host.launches.map(({ sessionId, command }) => ({ sessionId, command })),
          shortcuts: host.shortcutPresses.length,
          inputs: host.terminalViews.flatMap(view => view.inputs.map(input => input.kind)).filter(kind => kind !== 'release'),
          sends: host.submissions + host.queuedParams.length + host.promptParams.length, interrupts: host.interrupts
        }
      })

      const opener = page.getByTestId('new-session-control')
      await opener.tap()
      const first = await sheetAtRest(page)
      await expect(first.getByTestId('new-session-computer')).toHaveText('On Studio 3fa9')
      await changeComputer(page, '41b2')
      const selected = await currentComputer(page)
      expect(selected.reference).toBe(build.reference)
      const rows = page.locator('.pl-row[data-session]')
      const numbers = rows.getByTestId('session-number')
      const sessionsBefore = ['Session 1', 'Session 2', 'Session 3']
      await expect(numbers).toHaveText(sessionsBefore)
      const identifiers = () => rows.evaluateAll(items => items.map(item => item.getAttribute('data-session')))
      const original = await identifiers()
      await opener.tap()
      const sheet = await sheetAtRest(page)
      const computer = sheet.getByTestId('new-session-computer')
      await expect(computer).toHaveText('On Studio 41b2')
      await expect(computer.locator('.pl-mark')).toBeInViewport({ ratio: 0.99 })
      const folder = sheet.getByRole('radio', { name: 'Default folder' })
      await expect(folder).not.toBeChecked()
      await folder.tap()
      await expect(folder).toBeChecked()
      const start = await checkStart(sheet, surface)
      await expect(start).toHaveAccessibleDescription('On Studio 41b2')
      await picture('start')
      expect((await effects()).creates).toEqual([])
      await start.tap()

      const chat = page.getByRole('tab', { name: 'Chat', exact: true })
      const terminal = page.getByRole('tab', { name: 'Terminal', exact: true })
      const shortcut = page.getByRole('button', { name: 'Try Claude Code' })
      await expect(chat).toHaveAttribute('aria-selected', 'true')
      await expect(page.getByRole('heading', { level: 1 })).toHaveAccessibleName('Session 4')
      await expect(shortcut).toBeEnabled()
      const initial = await effects()
      expect(initial).toEqual({
        choices: [build.reference], creates: [{ cwd: null, presentation: 'invisible', environment_id: selected.environment }],
        opens: [{ sessionId: '8a7b6c50-22bb-4c3d-8e4f-000000000204', opening: expect.any(String) }],
        leaves: [], views: [], closes: [], launches: [], shortcuts: 0, inputs: [], sends: 0, interrupts: 0
      })
      const [visit] = initial.opens
      const { sessionId } = visit
      await shortcut.scrollIntoViewIfNeeded()
      await page.waitForTimeout(SETTLE_MS + 100)
      await shortcut.tap()
      await expect(terminal).toHaveAttribute('aria-selected', 'true')
      await expect.poll(async () => (await effects()).launches).toHaveLength(1)
      const launched = {
        ...initial, views: [visit], inputs: ['take'], shortcuts: 1,
        launches: [{ sessionId, command: { arguments: ['claude'] } }]
      }
      expect(await effects()).toEqual(launched)
      await page.evaluate(id => {
        const host = window.krTestHost!
        host.setForeground(id, 'Claude Code')
        host.records.restartAgent(id)
        host.records.bindPlugin(id, 'kalareach/claude-code')
        host.records.beginWith(id, 'message', 'Ready for the next task.')
      }, sessionId)

      const actions = page.getByRole('button', { name: 'Session actions' })
      const question = page.getByRole('dialog', { name: 'Close this session?' })
      const ask = async (choice: 'Cancel' | 'Close session') => {
        await actions.tap()
        const menu = page.getByRole('dialog', { name: 'Session actions' })
        await expect(menu).toHaveAttribute('data-presentation', 'here')
        await menu.getByRole('button', { name: 'Close session', exact: true }).tap()
        await expect(question.getByRole('button', { name: 'Cancel' })).toBeFocused()
        const words = question.getByTestId('close-session-words')
        await expect(words).toHaveText('Its terminal on Studio 41b2 ends. A program that runs in it stops.')
        const mark = words.locator('.pl-mark')
        await mark.scrollIntoViewIfNeeded()
        await expect(mark).toBeInViewport({ ratio: 0.99 })
        await expect(question.getByTestId('close-session-confirm')).toHaveAccessibleDescription('Studio 41b2')
        const button = question.getByRole('button', { name: choice, exact: true })
        await expect(button).toBeInViewport({ ratio: 0.99 })
        expect(await currentComputer(page)).toEqual(selected)
        await picture(choice === 'Cancel' ? 'cancel' : 'confirm')
        await button.tap()
      }
      await ask('Cancel')
      await expect(actions).toBeFocused()
      await expect(terminal).toHaveAttribute('aria-selected', 'true')
      expect(await effects()).toEqual(launched)
      await chat.tap()
      await expect(page.getByText('Ready for the next task.', { exact: true })).toBeVisible({ timeout: 12_000 })
      await expect(chat).toHaveAttribute('aria-selected', 'true')
      expect(await effects()).toEqual(launched)
      await ask('Close session')
      await expect(page.getByRole('heading', { level: 1, name: 'Sessions' })).toBeVisible()
      await expect(page.locator('.toast')).toContainText('Session 4 closed.')
      await expect(page.getByTestId('computer-heading')).toContainText('41b2')
      await expect.poll(effects).toEqual({ ...launched, closes: [visit], leaves: [visit] })
      await expect(numbers).toHaveText(sessionsBefore, { timeout: 2 * ATTENTION_READ_CADENCE_MS })
      expect(await identifiers()).toEqual(original)
      await expect(page.locator(`.pl-row[data-session="${sessionId}"]`)).toHaveCount(0)
      expect(await currentComputer(page)).toEqual(selected)
      await picture('closed')
    })
  }

  test('identifies each Studio when its session number and ID match the other computer', async ({
    page, context, baseURL, browserName
  }) => {
    test.setTimeout(60_000)
    const surface = browserName === 'webkit' ? 'ios' : 'android'
    const origin = new URL(baseURL ?? '').origin
    expect(origin).toMatch(/^http:\/\/localhost:\d+$/)
    const outside: string[] = []
    await context.route('**/*', route => {
      const request = route.request()
      if (request.method() === 'GET' && new URL(request.url()).origin === origin) return route.continue()
      outside.push(request.method())
      return route.abort()
    })
    page.on('popup', () => outside.push('popup'))
    page.on('websocket', () => outside.push('socket'))

    // Both computers list the same session. Only the host reference and opening distinguish the visits.
    const id = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
    const { studio, build } = await sessions(page, surface, 'Studio', 'Studio')
    const opener = page.getByTestId('new-session-control')
    const row = page.locator('.pl-row[data-session="' + id + '"]')
    const chat = page.getByRole('tab', { name: 'Chat', exact: true })
    const terminal = page.getByRole('tab', { name: 'Terminal', exact: true })
    const actions = page.getByTestId('session-actions')
    const picture = (stage: string) => page.screenshot({
      path: screenshotPath(['studio-visit', browserName, surface, stage].join('-'))
    })
    const visits: string[][] = []
    const seen: { warning: string; description: string }[] = []
    const state = () => page.evaluate(id => {
      const h = window.krTestHost
      if (!h || '__TAURI_INTERNALS__' in window) throw new Error('Expected the scripted host')
      const calls = h.standings.carried.filter(c => c.command === 'openTerminalView')
      return {
        token: h.standings.tokenOf(id) ?? null,
        opens: h.standings.opens.map(r => [r.sessionId, r.opening]),
        leaves: h.standings.leaves.map(r => [r.sessionId, r.opening]),
        terminal: calls.map(c => [c.sessionId, c.opening]),
        screens: h.terminalViews.filter(v => !v.closed && !v.ended).map(v => v.sessionId),
        choices: h.usedHosts,
        creates: h.sessionCreates.length,
        closes: h.standings.carried.filter(c => c.command === 'sessionClose').length,
        launches: h.launches.length, shortcuts: h.shortcutPresses.length,
        sends: h.submissions, prompts: h.promptParams.length, queued: h.queuedParams.length,
        interrupts: h.interrupts, inputs: h.terminalViews.flatMap(v => v.inputs), forgotten: h.forgottenHosts,
        left: h.appLeft.count
      }
    }, id)
    const checkList = async (mark: string) => {
      await expect(page.getByRole('heading', { level: 1, name: 'Sessions' })).toBeVisible()
      await expect(page.getByTestId('computer-heading').locator('.pl-mark')).toHaveText(mark)
      await expect(row.getByTestId('session-number')).toHaveText('Session 1')
      await expect(row.getByTestId('session-second-line')).toContainText('/Users/rs/work/kalareach')
    }

    const chooser = async (mark: string, change = false) => {
      await checkList(mark)
      await opener.tap()
      const sheet = await sheetAtRest(page)
      const name = 'On Studio ' + mark
      const label = sheet.getByTestId('new-session-computer')
      await expect(label).toHaveText(name)
      await expect(label.locator('.pl-mark')).toBeInViewport({ ratio: 1 })
      const start = await checkStart(sheet, surface)
      await expect(start).toHaveAccessibleDescription(name)
      const folder = sheet.getByRole('radio', { name: 'kalareach', exact: true })
      await expect(folder).toHaveAccessibleDescription('/Users/rs/work/kalareach')
      await folder.tap()
      await expect(folder).toBeChecked()
      if (change) return changeComputer(page, '41b2')
      await picture('chooser-' + mark)
      await sheet.getByRole('button', { name: 'Close new session' }).tap()
      await closed(page, opener)
    }

    const visit = async (mark: string, reference: string, hold: boolean) => {
      expect((await currentComputer(page)).reference).toBe(reference)
      const gate = hold ? await page.evaluateHandle(() => window.krTestHost!.hold('sessionRead')) : null
      try {
        await row.tap()
        await expect(chat).toHaveAttribute('aria-selected', 'true')
        await expect(page.getByTestId('mobile-conversation')).toBeVisible()
        await expect.poll(async () => (await state()).token).not.toBeNull()
        const fromChat = await state()
        if (!fromChat.token) throw new Error('Missing opening from Chat')
        expect(visits.map(v => v[1])).not.toContain(fromChat.token)
        visits.push([id, fromChat.token])
        expect(fromChat.opens).toEqual(visits)
        if (gate) await expect.poll(() => gate.evaluate(h => h.count)).toBeGreaterThan(0)
        await terminal.tap()
        await expect(terminal).toHaveAttribute('aria-selected', 'true')
        await expect(page.getByTestId('mobile-terminal')).toBeVisible()
        await expect.poll(async () => (await state()).screens).toEqual([id])
        const fromTerminal = await state()
        expect(fromTerminal.token).toBe(fromChat.token)
        expect(fromTerminal.terminal).toEqual(visits)
        expect(fromTerminal.leaves).toEqual(visits.slice(0, -1))

        await actions.tap()
        const list = page.getByRole('dialog', { name: 'Session actions' })
        await expect(list).toHaveAttribute('data-presentation', 'here')
        await list.getByTestId('close-session-action').tap()
        const question = page.getByRole('dialog', { name: 'Close this session?' })
        const cancel = question.getByRole('button', { name: 'Cancel', exact: true })
        const confirm = question.getByRole('button', { name: 'Close session', exact: true })
        const words = question.getByTestId('close-session-words')
        const read = async (stage: string, agent: string) => {
          await expect(words).toContainText('Its terminal on Studio')
          await expect(words).toContainText(agent)
          await expect(cancel).toBeFocused()
          await expect(cancel).toBeInViewport({ ratio: 1 })
          const description = await confirm.evaluate(button =>
            document.getElementById(button.getAttribute('aria-describedby') ?? '')?.textContent ?? '')
          await expect(confirm).toHaveAccessibleDescription(description)
          seen.push({ warning: await words.innerText(), description })
          await picture(stage + '-' + mark)
        }
        try {
          // Wait for the second Studio to confirm its own program.
          if (gate) {
            await read('pending', 'A program that runs in it stops.')
            await gate.evaluate(h => h.release())
          }
          await read('confirmed', 'Claude Code stops, and its work ends.')
        } finally {
          await cancel.tap()
        }
        await expect(page.getByTestId('sheet')).toHaveCount(0)
        await expect(actions).toBeFocused()
        await expect(terminal).toHaveAttribute('aria-selected', 'true')
        expect(await state()).toEqual(fromTerminal)
        expect((await currentComputer(page)).reference).toBe(reference)
        await page.getByRole('button', { name: /^Back to sessions/ }).tap()
        await checkList(mark)
        await expect.poll(async () => (await state()).leaves).toEqual(visits)
        await expect.poll(async () => (await state()).screens).toEqual([])
      } finally {
        if (gate) {
          await gate.evaluate(h => h.release())
          await gate.dispose()
        }
      }
    }

    expect((await state()).opens).toEqual([])
    const first = await currentComputer(page)
    await chooser('3fa9')
    await visit('3fa9', studio.reference, false)
    await chooser('3fa9', true)
    await chooser('41b2')
    const second = await currentComputer(page)
    expect(second.revision).toBeGreaterThan(first.revision)
    expect(second.environment).toBe(first.environment)
    await visit('41b2', build.reference, true)
    expect(outside).toEqual([])
    expect(await state()).toEqual({
      token: null, opens: visits, leaves: visits, terminal: visits, screens: [], choices: [build.reference],
      creates: 0, closes: 0, launches: 0, shortcuts: 0, sends: 0, prompts: 0, queued: 0,
      interrupts: 0, inputs: [], forgotten: [], left: 0
    })
    await test.info().attach('studio-visits', { body: JSON.stringify(seen), contentType: 'application/json' })
    expect(seen, 'New session and Close must identify the same computer').toEqual([
      { warning: 'Its terminal on Studio 3fa9 ends. Claude Code stops, and its work ends.', description: 'Studio 3fa9' },
      { warning: 'Its terminal on Studio 41b2 ends. A program that runs in it stops.', description: 'Studio 41b2' },
      { warning: 'Its terminal on Studio 41b2 ends. Claude Code stops, and its work ends.', description: 'Studio 41b2' }
    ])
  })
})
