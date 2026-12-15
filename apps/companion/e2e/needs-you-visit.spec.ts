import { expect, test, type Page } from './page-errors'
import { screenshotPath } from './evidence'
import { LARGEST, TARGET, withSystemTextScale } from './phone-sizes'

const main = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const other = '8a7b6c50-22bb-4c3d-8e4f-000000000102'
type Kind = 'waiting' | 'finished'
type Surface = 'ios' | 'android'

async function prepare(page: Page, surface: Surface, kind: Kind) {
  await page.emulateMedia({ reducedMotion: 'reduce' })
  await page.setViewportSize({ width: 390, height: 844 })
  await page.goto('/harness.html?surface=' + surface + '&tab=attention')
  await expect(page.getByTestId('needs-you-list')).toBeVisible()
  await page.evaluate(({ main, other, kind }) => {
    const host = window.krTestHost
    if (!host) throw new Error('No scripted host')
    const row = (name: string, mark: string) => ({
      name, mark, reference: name + '-reference', in_use: name === 'studio',
      owner: false, authority: 'view sessions', grant_expires_at_ms: null, in_contact: true
    })
    const studio = row('studio', '3fa9-1c07-b2e4-77ab')
    const peers = [row('office', '41b2-9c0d-77e1-02aa'), row('laptop', '77bc-db3b-2424-b1f2')]
    host.setPairing({ hosts: [studio, ...peers] })
    host.setHostInUse({ kind: 'paired', reference: studio.reference, name: studio.name })

    // Both peers list Session 1. Only the laptop's ID has the requested conversation.
    host.records.beginWith(main, 'message', 'The migration finished.')
    host.records.beginWith(other, 'message', 'Looking at the failing test now.')
    if (kind === 'waiting') host.records.raiseAgentWaiting(main, 'visit', 'Claude Code needs you')
    else host.records.raiseFinishedTurn(main, 'visit', 'Codex finished a turn')
    const inbox = host.records.attentionRead({
      session_id: null, include_acknowledged: false, max_items: '200', after: null
    })
    const item = inbox.items.find((each) => each.key.endsWith('|~visit'))
    if (!item) throw new Error('Missing scripted alert')
    const visits = peers.map(({ reference, name }, index) => {
      const session_id = name === 'laptop' ? main : other
      return {
        reference, name, inbox_epoch: 3 + index, read_serial: 7 + index, read_at_ms: Date.now(),
        result: { ...inbox, items: [{ ...item, session_id }] },
        sessions: [{ session_id, display_number: '1' }], session_list_empty: false
      }
    })
    host.setInboxHosts(visits)
    host.setOtherHosts(visits.map(({ reference, name, inbox_epoch }) => ({
      reference, name, inbox_epoch, contact: { state: 'in_contact' as const }
    })))
    document.dispatchEvent(new Event('visibilitychange'))
  }, { main, other, kind })
  const item = (host: string) => page.locator('[data-host="' + host + '"][data-attention$="|~visit"]')
  const target = item('laptop')
  await expect(item('office').locator('.nu-who')).toHaveText('Session 1 · office')
  await expect(target.locator('.nu-who')).toHaveText('Session 1 · laptop')
  await expect(target.getByRole('button')).toHaveText(kind === 'waiting' ? ['Open terminal'] : ['Open terminal', 'Dismiss'])
  await expect(page.locator('.m-tab-badge')).toHaveText('7')
  expect(await page.evaluate(() => window.krTestHost?.usedHosts)).toEqual([])
  return target
}

async function back(page: Page, surface: Surface) {
  const button = page.getByRole('button', { name: /^Back to Needs you/ })
  await expect(button).toBeVisible()
  if (surface === 'android') await page.evaluate(() => window.krTestHost?.pressBack())
  else {
    await button.focus()
    await page.keyboard.press('Enter')
  }
  await expect(page.getByRole('heading', { level: 1, name: 'Needs you' })).toBeVisible()
  await expect(page.locator('.m-session')).toHaveCount(0)
}

async function selected(page: Page) {
  await expect.poll(() => page.evaluate(() => {
    const host = window.krTestHost
    const chosen = host?.connectionHistory().at(-1)?.host
    return {
      visits: host?.usedHosts,
      reference: chosen?.kind === 'paired' ? chosen.reference : null,
      sessions: [...new Set(host?.standings.opens.map((s) => s.sessionId))],
      submissions: host?.submissions
    }
  })).toEqual({ visits: ['laptop-reference'], reference: 'laptop-reference', sessions: [main], submissions: 0 })
}

for (const surface of ['ios', 'android'] as const) {
  for (const kind of ['waiting', 'finished'] as const) {
    test('opens the right Chat from a remote ' + kind + ' card and returns on ' + surface, async ({ page }) => {
      const target = await prepare(page, surface, kind)
      const line = target.locator('.nu-who')
      const box = await line.boundingBox()
      expect(box).not.toBeNull()
      await line.click()
      expect(await page.evaluate(() => window.krTestHost?.usedHosts), 'the session label selects the laptop').toEqual(['laptop-reference'])
      await selected(page)
      await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'semantic')
      await expect(page.getByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
      const chat = page.getByTestId('mobile-conversation')
      await expect(chat).toContainText('The migration finished.')
      await expect(chat).not.toContainText('Looking at the failing test now.')
      await expect(chat.locator('.m-caption').first()).toContainText('laptop')
      await expect(page.getByTestId('waiting-mark')).toHaveText('6')
      expect(await page.evaluate(() => window.krTestHost?.terminalViews.length)).toBe(0)
      const name = ['alert-chat', surface, kind, test.info().project.name].join('-')
      await page.screenshot({ path: screenshotPath(name) })

      // A different card arrives. For the finished case the opener itself has also changed.
      await page.evaluate(({ kind, main, other }) => {
        const host = window.krTestHost
        if (!host) throw new Error('No scripted host')
        if (kind === 'finished') host.records.raiseFinishedTurn(main, 'visit', 'An agent finished a turn')
        host.records.raiseAgentWaiting(other, 'another', 'An agent needs you')
        document.dispatchEvent(new Event('visibilitychange'))
      }, { kind, main, other })
      await expect(page.getByTestId('waiting-mark')).toHaveText('7')
      await expect(chat).toContainText('The migration finished.')
      await back(page, surface)
      const link = target.getByRole('link', { name: /Session 1 · laptop/ })
      await expect(link).toHaveText('Session 1 · laptop')
      expect(box?.height ?? 0).toBeGreaterThanOrEqual(TARGET[surface] - 0.5)
      if (kind === 'finished') {
        await expect(target.locator('.nu-title')).toHaveText('An agent finished a turn')
        await expect(target.getByRole('button', { name: /^Dismiss/ })).toHaveCount(1)
        const filter = page.getByRole('group', { name: 'Filter the inbox' }).getByRole('button', { name: /^Needs you/ })
        await expect(filter).toBeFocused()
      } else {
        await expect(link).toBeFocused()
        await expect(link).toBeInViewport()
      }
      await page.screenshot({ path: screenshotPath(name + '-back') })
      await link.focus()
      await page.keyboard.press('Enter')
      await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'semantic')
      await expect(chat).toContainText('The migration finished.')
      await selected(page)
    })
  }

  test('preserves the explicit remote terminal action and restores its focus on ' + surface, async ({ page }) => {
    const target = await prepare(page, surface, surface === 'ios' ? 'finished' : 'waiting')
    const terminal = target.getByRole('button', { name: /^Open terminal/ })
    await terminal.focus()
    await page.keyboard.press('Enter')
    await selected(page)
    await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
    await expect(page.getByTestId('mobile-terminal')).toBeVisible()
    await expect(page.getByTestId('waiting-mark')).toHaveText('6')
    await back(page, surface)
    await expect(terminal).toHaveCount(1)
    expect(await terminal.evaluate((button) => button === document.activeElement), 'Back restores the terminal opener').toBe(true)
    await expect(terminal).toBeInViewport()
    await selected(page)
  })
}

for (const surface of ['ios', 'android'] as const) {
  for (const kind of ['waiting', 'finished'] as const) {
    test('identifies the remote ' + kind + ' Chat link at maximum text on ' + surface, async ({ page }) => {
      await withSystemTextScale(page, LARGEST)
      const target = await prepare(page, surface, kind)
      await page.setViewportSize({ width: 320, height: 568 })
      await page.evaluate(async () => { await document.fonts.ready })

      // The two computers use the same session number. The visible name and the accessible
      // name must identify the destination even when the label wraps.
      for (const name of ['office', 'laptop']) {
        const label = 'Session 1 · ' + name
        const link = page.getByRole('link', { name: 'Open the session. ' + label + '. Chat.', exact: true })
        await expect(link).toHaveCount(1)
        await expect(link).toHaveText(label)
        await link.evaluate((node) => node.scrollIntoView({ block: 'center', behavior: 'instant' }))
        await expect(link).toBeInViewport({ ratio: 1 })
        const fit = await link.evaluate((node) => {
          const range = document.createRange()
          range.selectNodeContents(node)
          const lines = [...range.getClientRects()]
          const box = node.getBoundingClientRect()
          const hit = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2)
          return {
            rootSize: parseFloat(getComputedStyle(document.documentElement).fontSize),
            labelSize: parseFloat(getComputedStyle(node).fontSize),
            width: box.width,
            height: box.height,
            lines: lines.length,
            whole: lines.every((r) => r.left >= box.left - 1 && r.right <= box.right + 1 &&
              r.top >= box.top - 1 && r.bottom <= box.bottom + 1),
            inside: box.left >= -0.5 && box.right <= innerWidth + 0.5 && node.scrollWidth <= node.clientWidth + 1,
            underlined: getComputedStyle(node).textDecorationLine.includes('underline'),
            reached: node.contains(hit)
          }
        })
        expect(fit.rootSize).toBeCloseTo(16 * LARGEST, 0)
        expect(fit.labelSize).toBeGreaterThanOrEqual(12 * LARGEST - 0.5)
        expect(fit.lines).toBeGreaterThan(1)
        expect(Math.min(fit.height, fit.width)).toBeGreaterThanOrEqual(TARGET[surface] - 0.5)
        expect(fit).toMatchObject({ whole: true, inside: true, underlined: true, reached: true })
      }

      const laptop = target.getByRole('link')
      await expect(laptop).toHaveAccessibleName('Open the session. Session 1 · laptop. Chat.')
      await expect(target.getByRole('button', { name: /^Open terminal/ })).toHaveAccessibleName(/laptop · Session 1\.$/)
      if (kind === 'finished') {
        await expect(target.getByRole('button', { name: /^Dismiss/ })).toHaveAccessibleName(/laptop · Session 1\.$/)
      }
      const picture = ['alert-largest', surface, kind, test.info().project.name].join('-')
      await page.screenshot({ path: screenshotPath(picture) })
      await laptop.focus()
      await page.keyboard.press('Enter')
      await selected(page)
      await expect(page.getByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
      const chat = page.getByTestId('mobile-conversation')
      await expect(chat).toContainText('The migration finished.')
      await expect(chat).not.toContainText('Looking at the failing test now.')
      await expect(chat.locator('.m-caption').first()).toContainText('laptop')
      expect(await page.evaluate(() => window.krTestHost?.terminalViews.length)).toBe(0)
    })
  }
}

for (const surface of ['ios', 'android'] as const) {
  for (const destination of ['Chat', 'terminal'] as const) {
    test('keeps one ' + destination + ' visit under Settings during an alert refresh on ' + surface, async ({ page }) => {
      const target = await prepare(page, surface, 'waiting')
      const opener = destination === 'Chat'
        ? target.getByRole('link', { name: /Session 1 · laptop/ })
        : target.getByRole('button', { name: /^Open terminal/ })
      await opener.focus()
      await page.keyboard.press('Enter')
      await selected(page)
      const pane = destination === 'Chat' ? 'semantic' : 'terminal'
      const visits = () => page.evaluate(() => window.krTestHost?.standings.opens.map((request) => request.sessionId))
      await expect(page.locator('.m-session')).toHaveAttribute('data-pane', pane)
      await expect(page.getByTestId('waiting-mark')).toHaveText('6')
      expect(await visits()).toEqual([main])

      const settings = page.getByRole('button', { name: 'Settings' })
      await settings.focus()
      await page.keyboard.press('Enter')
      const sheet = page.getByRole('dialog', { name: 'Settings' })
      await expect(sheet).toHaveAttribute('data-presentation', 'here')
      const close = sheet.getByRole('button', { name: 'Close settings' })
      await expect(close).toBeFocused()
      const held = await page.evaluateHandle(({ main, other }) => {
        const host = window.krTestHost
        if (!host) throw new Error('No scripted host')
        const reads = host.hold('attentionRead')
        host.records.raiseAgentWaiting(main, 'visit', 'An agent needs you')
        host.records.raiseFinishedTurn(other, 'other', 'Codex finished a turn')
        document.dispatchEvent(new Event('visibilitychange'))
        return reads
      }, { main, other })
      await expect.poll(() => held.evaluate((reads) => reads.count)).toBe(1)
      await expect(page.getByTestId('waiting-mark')).toHaveText('6')
      await held.evaluate((reads) => reads.release())
      await held.dispose()
      await expect(page.getByTestId('waiting-mark')).toHaveText('7')
      await expect(close).toBeFocused()
      await expect(page.locator('.m-session')).toHaveAttribute('data-pane', pane)
      expect(await visits()).toEqual([main])

      if (surface === 'android') await page.evaluate(() => window.krTestHost?.pressBack())
      else await page.keyboard.press('Escape')
      await expect(sheet).toHaveCount(0)
      await expect(settings).toBeFocused()
      await expect(page.locator('.m-session')).toHaveAttribute('data-pane', pane)
      await expect(page.getByTestId(destination === 'Chat' ? 'mobile-conversation' : 'mobile-terminal')).toBeVisible()
      await back(page, surface)
      await expect(target.locator('.nu-title')).toHaveText('An agent needs you')
      const filter = page.getByRole('group', { name: 'Filter the inbox' }).getByRole('button', { name: /^Needs you/ })
      await expect(filter).toBeFocused()
      await page.keyboard.press('Enter')
      await expect(page.locator('.m-session, .toast-text')).toHaveCount(0)
      expect(await visits()).toEqual([main])
      await selected(page)
      await page.screenshot({ path: screenshotPath(['alert-refresh', surface, destination, test.info().project.name].join('-')) })
    })
  }
}
