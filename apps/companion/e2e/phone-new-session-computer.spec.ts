import { PRESENTATION_DEADLINE } from './bounds'
import { screenshotPath } from './evidence'
import { brokenWords, overrunning } from './layout'
import { expect, test, type Locator, type Page } from './page-errors'
import { LARGEST, TARGET, withSystemTextScale } from './phone-sizes'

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
    await page.getByTestId('new-session-control').tap()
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
    await opener.tap()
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
    await checkStart(sheet, surface)
    await page.screenshot({ path: screenshotPath(`new-session-folder-${surface}-${test.info().project.name}`) })
    if (surface === 'android') await page.evaluate(() => window.krTestHost?.pressBack())
    else await page.keyboard.press('Escape')
    await closed(page, opener)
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
