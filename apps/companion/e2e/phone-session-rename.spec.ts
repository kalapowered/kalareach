import { expect, test, type Page } from './page-errors'
import { screenshotPath } from './evidence'

const session = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const before = 'Release notes'
const after = 'Store review'
const studio = { kind: 'paired', reference: 'studio-reference', name: 'Studio' }

test.use({
  hasTouch: true, reducedMotion: 'reduce', serviceWorkers: 'block',
  viewport: { width: 390, height: 844 }, actionTimeout: 10_000
})

test.beforeEach(async ({ context, baseURL }) => {
  const origin = new URL(baseURL ?? '').origin
  if (!/^http:\/\/localhost:\d+$/.test(origin)) throw new Error('Expected the local harness')
  await context.route('**/*', route => {
    const request = route.request()
    return request.method() === 'GET' && new URL(request.url()).origin === origin ? route.continue() : route.abort()
  })
})

const bar = (page: Page) => page.locator('.m-sessionbar').getByRole('heading', { level: 1 })
const tab = (page: Page, name: string) => page.getByRole('tab', { name, exact: true })

async function expectTitle(page: Page, title: string) {
  const heading = bar(page)
  await expect(heading).toBeVisible()
  await expect(heading).toHaveText(title)
  await expect(heading).toHaveAccessibleName(title)
  await expect(heading).toBeInViewport({ ratio: 1 })
  expect(await heading.evaluate(h => h.scrollWidth <= h.clientWidth + 1 && h.scrollHeight <= h.clientHeight + 1)).toBe(true)
  await expect(page.getByTestId('mobile-conversation').locator(':scope > .m-caption').first())
    .toHaveText('Claude Code · kalareach')
}

async function terminal(page: Page, source: 'pinned' | 'generated') {
  const surface = test.info().project.name === 'webkit' ? 'ios' : 'android'
  await page.goto(`/harness.html?surface=${surface}&tab=attention`)
  const sections = page.getByRole('navigation', { name: 'Sections' })
  await expect(sections).toBeVisible()
  await page.evaluate(({ id, title, source }) => {
    const host = window.krTestHost
    if (!host || '__TAURI_INTERNALS__' in window) throw new Error('Expected the scripted host')
    host.reachAsPhone({ host: 'Studio', rights: ['session.view', 'session.close'] })
    host.describe(id, { title, source, freshness: source === 'generated' ? 'current' : 'none' })
  }, { id: session, title: before, source })
  await sections.getByRole('button', { name: 'Sessions' }).tap()
  const row = page.locator(`button.pl-row[data-session="${session}"]`)
  await expect(row.getByTestId('description-title')).toHaveText(before + (source === 'pinned' ? ' Pinned' : ' Generated'))
  await row.tap()
  await expect(tab(page, 'Chat')).toHaveAttribute('aria-selected', 'true')
  await expectTitle(page, before)
  await tab(page, 'Terminal').tap()
  await expect(tab(page, 'Terminal')).toHaveAttribute('aria-selected', 'true')
  await expect(page.getByTestId('mobile-terminal')).toBeVisible()
  const start = await page.evaluate(id => {
    const host = window.krTestHost!
    const opening = host.standings.tokenOf(id)
    const state = host.connectionHistory().at(-1)
    if (!opening || !state || !host.described.includes(id)) throw new Error('Missing opening or initial read')
    return { read: host.described.length, opening, link: state.link, computer: state.host }
  }, session)
  expect(start.computer).toEqual(studio)
  return start
}

async function actions(page: Page) {
  await page.getByRole('button', { name: 'Session actions' }).tap()
  const sheet = page.getByRole('dialog', { name: 'Session actions' })
  await expect(sheet).toHaveAttribute('data-presentation', 'here')
  await expect(sheet.getByTestId('close-session-action')).toBeVisible()
  await expect(sheet.getByTestId('close-session-confirm')).toHaveCount(0)
  return sheet
}

async function checkVisit(page: Page, start: Awaited<ReturnType<typeof terminal>>, changed: boolean, reads: string[]) {
  const result = await page.evaluate(({ id, start }) => {
    const h = window.krTestHost!
    const state = h.connectionHistory().at(-1)
    return {
      computer: state?.host, changed: state?.link !== start.link, rights: state?.rights,
      reads: h.described.slice(start.read), current: h.standings.tokenOf(id) === start.opening,
      visits: h.standings.opens.map(o => o.sessionId), leaves: h.standings.leaves.length, switches: h.usedHosts.length,
      closes: h.standings.carried.filter(c => c.command === 'sessionClose').length,
      inputs: h.terminalViews.flatMap(view => view.inputs).length, launches: h.launches.length,
      shortcuts: h.shortcutPresses.length, creates: h.sessionCreates.length, sends: h.submissions
    }
  }, { id: session, start })
  expect(result).toEqual({
    computer: studio, changed, rights: ['session.view', 'session.close'], reads, current: true,
    visits: [session], leaves: 0, switches: 0, closes: 0, inputs: 0, launches: 0, shortcuts: 0, creates: 0, sends: 0
  })
  console.log('PIN8546 ' + JSON.stringify(result))
}

test('shows the new manual name in Chat and the Close question on Studio', async ({ page }) => {
  const start = await terminal(page, 'pinned')
  await page.evaluate(({ id, title }) => window.krTestHost!.describe(id, { source: 'pinned', title }),
    { id: session, title: after })
  await tab(page, 'Chat').tap()
  await expectTitle(page, after)
  await page.screenshot({ path: screenshotPath('session-pin-chat-' + test.info().project.name) })
  const sheet = await actions(page)
  await expect(sheet.getByText(after, { exact: true })).toBeVisible()
  // This action opens the question. Only Cancel is pressed in the question.
  await sheet.getByTestId('close-session-action').tap()
  const question = page.getByRole('dialog', { name: 'Close this session?' })
  const cancel = question.getByRole('button', { name: 'Cancel', exact: true })
  await expect(cancel).toBeFocused()
  await expect(question.getByText(after, { exact: true })).toBeVisible()
  await expect(question.getByText(after, { exact: true })).toBeInViewport({ ratio: 1 })
  await expect(question).not.toContainText(before)
  await expect(question.getByTestId('close-session-words'))
    .toHaveText('Its terminal on Studio ends. Claude Code stops, and its work ends.')
  await page.screenshot({ path: screenshotPath('session-pin-question-' + test.info().project.name) })
  await cancel.tap()
  await expect(page.getByTestId('sheet')).toHaveCount(0)
  await expect(page.getByTestId('session-actions')).toBeFocused()
  await expectTitle(page, after)
  await checkVisit(page, start, false, [session])
  await page.getByRole('button', { name: /^Back to sessions/ }).tap()
  const row = page.locator(`button.pl-row[data-session="${session}"]`)
  await expect(row.getByTestId('description-title')).toHaveText(after + ' Pinned')
  await expect(row.getByTestId('session-number')).toHaveText('Session 1')
})

for (const control of ['generated title', 'replacement connection'] as const) {
  test('no extra title read for a ' + control, async ({ page }) => {
    const changed = control === 'replacement connection'
    const start = await terminal(page, changed ? 'pinned' : 'generated')
    await page.evaluate(({ id, title, changed }) => {
      const host = window.krTestHost!
      host.describe(id, { title, source: changed ? 'pinned' : 'generated' })
      if (changed) host.replaceConnection()
    }, { id: session, title: after, changed })
    await tab(page, 'Chat').tap()
    await expect(tab(page, 'Chat')).toHaveAttribute('aria-selected', 'true')
    await expectTitle(page, before)
    const sheet = await actions(page)
    await expect(sheet).not.toContainText(after)
    if (!changed) await expect(sheet).not.toContainText(before)
    await sheet.getByRole('button', { name: 'Dismiss the actions' }).tap()
    await expect(page.getByTestId('sheet')).toHaveCount(0)
    await checkVisit(page, start, changed, [])
  })
}
