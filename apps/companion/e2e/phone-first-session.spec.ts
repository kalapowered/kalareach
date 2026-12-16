import { PRESENTATION_DEADLINE } from './bounds'
import { screenshotPath } from './evidence'
import { keyboard, settled } from './keyboard'
import { expect, test, type Locator } from './page-errors'
import { LARGEST, TARGET, withSystemTextScale } from './phone-sizes'

const folder = '/Users/rs/work/kalareach'
const draft = 'Keep this note for later'
const prompts = ['09:00:00', '09:00:30', '09:01:00', '09:01:30', '09:02:00'].map(time => 'host ~ % ' + time)
const sizes = [
  { width: 390, height: 844, scale: 1 },
  { width: 320, height: 568, scale: LARGEST }
]

test.use({ hasTouch: true, reducedMotion: 'reduce', serviceWorkers: 'block' })

for (const surface of ['ios', 'android'] as const) {
  for (const { width, height, scale } of sizes) {
    for (const method of ['touch', 'keyboard'] as const) {
      const visit = [surface, String(width), method].join('-')
      test('one paired session from Sessions through Output and back to Chat on ' + visit, async ({ page, context, baseURL }) => {
        test.setTimeout(60_000)
        const touch = method === 'touch'
        const origin = new URL(baseURL ?? '').origin
        if (!/^http:\/\/localhost:\d+$/.test(origin)) throw new Error('Expected the local harness')
        const outside: string[] = []
        await context.route('**/*', route => {
          const request = route.request()
          if (request.method() === 'GET' && new URL(request.url()).origin === origin) return route.continue()
          outside.push('request')
          return route.abort()
        })
        page.on('popup', () => outside.push('popup'))
        page.on('websocket', () => outside.push('socket'))
        const picture = async (step: string) => {
          const name = ['paired-session', test.info().project.name, visit, step].join('-')
          await page.screenshot({ path: screenshotPath(name) })
        }
        const activate = async (control: Locator, key = 'Enter') => {
          await expect(control).toBeEnabled()
          await control.scrollIntoViewIfNeeded()
          await expect.poll(() => control.evaluate(node => {
            const box = node.getBoundingClientRect()
            return node.contains(document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2))
          })).toBe(true)
          if (touch) await control.tap()
          else {
            await control.focus()
            await expect(control).toBeFocused()
            await page.keyboard.press(key)
          }
        }

        await page.setViewportSize({ width, height })
        await withSystemTextScale(page, scale)
        await page.goto('/harness.html?surface=' + surface + '&tab=attention')
        await page.waitForSelector('.m-shell')
        await page.evaluate(() => {
          const host = window.krTestHost
          if (!host || '__TAURI_INTERNALS__' in window) throw new Error('Expected the scripted host')
          const rights = host.connectionHistory().at(-1)?.rights
          if (!rights) throw new Error('The scripted host has no access list')
          host.reachAsPhone({ host: 'Studio', rights })
          host.withDefaultShell('managed', 'default')
          host.offerAgents(2)
        })
        const sections = page.getByRole('navigation', { name: 'Sections' })
        await activate(sections.getByRole('button', { name: 'Sessions', exact: true }))
        await activate(page.getByRole('button', { name: 'New session', exact: true }))
        const sheet = page.getByRole('dialog', { name: 'New session', exact: true })
        await expect(sheet).toHaveAttribute('data-presentation', 'here', { timeout: PRESENTATION_DEADLINE })
        const connection = () => page.evaluate(() => {
          const host = window.krTestHost!
          const state = host.connectionHistory().at(-1)!
          return {
            paired: state.paired, connected: state.connected, host: state.host, environment: state.environment_id,
            create: state.rights?.includes('session.create'), view: state.rights?.includes('session.view'),
            revision: state.revision
          }
        })
        const computer = await connection()
        expect(computer).toMatchObject({
          paired: true, connected: true, create: true, view: true,
          host: { kind: 'paired', reference: 'studio-reference', name: 'Studio' }
        })
        expect(computer.environment).toBeTruthy()
        await expect(sheet.getByTestId('new-session-computer')).toHaveText('On Studio')
        const folders = sheet.getByRole('radiogroup', { name: 'Start in' })
        const choice = folders.getByRole('radio', { name: 'kalareach', exact: true })
        await expect(choice).toHaveAccessibleDescription(folder)
        await expect(choice).not.toBeChecked()
        await activate(choice, 'Space')
        await expect(choice).toBeChecked()
        const start = sheet.getByRole('button', { name: 'Start', exact: true })
        await start.scrollIntoViewIfNeeded()
        await expect(start).toBeInViewport({ ratio: 1 })
        const box = await start.boundingBox()
        expect(Math.min(box?.width ?? 0, box?.height ?? 0)).toBeGreaterThanOrEqual(TARGET[surface])
        await expect(start).toBeEnabled()
        await expect(sheet.getByRole('button', { name: 'Change', exact: true })).toHaveCount(0)
        expect(await connection()).toEqual(computer)
        expect(await page.evaluate(() => window.krTestHost!.sessionCreates.length)).toBe(0)
        await picture('start')
        await activate(start)

        const chat = page.getByRole('tab', { name: 'Chat', exact: true })
        const terminal = page.getByRole('tab', { name: 'Terminal', exact: true })
        const field = page.getByRole('textbox', { name: 'Message this session' })
        const session = page.locator('.m-session')
        await expect(sheet).toHaveCount(0)
        await expect(session).toHaveAttribute('data-pane', 'semantic')
        await expect(chat).toHaveAttribute('aria-selected', 'true')
        await expect(page.getByRole('group', { name: 'Terminal shortcuts' })).toBeVisible()
        await expect(field).toHaveCount(0)
        const opening = await page.evaluate(() => window.krTestHost!.standings.opens)
        expect(opening).toHaveLength(1)
        const heading = page.getByRole('heading', { level: 1 })
        await expect(heading).toHaveAccessibleName('Session 4')
        const [{ sessionId }] = opening
        expect(await page.evaluate(() => window.krTestHost!.sessionCreates)).toMatchObject([
          { cwd: folder, environment_id: computer.environment, shell_mode: 'managed', presentation: 'invisible' }
        ])

        // The shell has no composer. The computer reports an agent in this same session.
        const instance = await page.evaluate(({ sessionId, lines }) => {
          const host = window.krTestHost!
          host.records.appendOutput(sessionId, lines.join('\r\u001b[K'))
          host.setForeground(sessionId, 'Claude Code')
          const instance = host.records.restartAgent(sessionId)
          host.records.bindPlugin(sessionId, 'kalareach/claude-code')
          host.records.beginWith(sessionId, 'thread.started', 'The conversation began.')
          host.setConnected(true)
          return instance
        }, { sessionId, lines: prompts })
        await expect(field).toBeVisible({ timeout: 15_000 })
        await expect(page.getByTestId('palette-commands')).toHaveCount(0)
        const resize = async (up: boolean) => {
          if (!touch) return
          if (surface === 'ios') await keyboard(page, up ? 260 : 0)
          else {
            await page.setViewportSize({ width, height: up ? height - 260 : height })
            await page.evaluate(visible => document.documentElement.toggleAttribute('data-native-ime', visible), up)
          }
          await settled(page)
        }
        if (touch) await field.tap()
        else await field.focus()
        await expect(field).toBeFocused()
        await resize(true)
        await page.keyboard.type(draft)
        const drafts = () => page.evaluate(() => window.krTestHost!.drafts.all())
        await expect.poll(drafts).toMatchObject([{ sessionId, applicationInstanceId: instance, text: draft }])
        const saved = await drafts()

        if (touch) await activate(terminal)
        else await chat.press('ArrowRight')
        await resize(false)
        await expect(terminal).toHaveAttribute('aria-selected', 'true')
        await expect(session).toHaveAttribute('data-pane', 'terminal')
        await expect(page.getByTestId('mobile-terminal')).toBeVisible()
        await activate(page.getByRole('button', { name: 'More keys and options', exact: true }))
        await activate(page.getByRole('button', { name: 'Output', exact: true }))
        await expect(session).toHaveAttribute('data-pane', 'output')
        await expect(field).toHaveCount(0)
        const output = page.getByTestId('retained-output')
        const compact = output.getByRole('button', { name: 'Compact', exact: true })
        const all = output.getByRole('button', { name: 'All versions', exact: true })
        const show = output.getByRole('button', { name: 'Show 4 earlier versions', exact: true })
        const hide = output.getByRole('button', { name: 'Hide 4 earlier versions', exact: true })
        const shown = async () => (await output.locator('.output-text [data-after]').allTextContents()).join('')
        await expect(compact).toHaveAttribute('aria-pressed', 'true')
        await expect(show).toHaveAttribute('aria-expanded', 'false')
        const short = scale === LARGEST
        expect(await compact.innerText()).toBe(short ? 'Last' : 'Compact')
        expect(await all.innerText()).toBe(short ? 'All' : 'All versions')
        expect(await show.innerText()).toBe(short ? 'Show 4' : 'Show 4 earlier versions')
        expect(await shown()).toBe(prompts[4])
        await picture('compact')
        await activate(show)
        await expect(hide).toHaveAttribute('aria-expanded', 'true')
        expect(await hide.innerText()).toBe(short ? 'Hide 4' : 'Hide 4 earlier versions')
        if (!touch) await expect(hide).toBeFocused()
        expect(await shown()).toBe(prompts.join('\n'))
        await picture('expanded')
        await activate(hide, 'Space')
        await expect(show).toHaveAttribute('aria-expanded', 'false')
        expect(await shown()).toBe(prompts[4])
        await activate(all)
        await expect(all).toHaveAttribute('aria-pressed', 'true')
        expect(await output.locator('.output-text').textContent()).toBe(prompts.join('\n'))

        if (touch) await activate(chat)
        else await terminal.press('ArrowLeft')
        await expect(session).toHaveAttribute('data-pane', 'semantic')
        await expect(chat).toHaveAttribute('aria-selected', 'true')
        await expect(field).toHaveValue(draft)
        expect(await drafts()).toEqual(saved)
        await expect(heading).toHaveAccessibleName('Session 4')
        await picture('return')
        const effects = await page.evaluate(() => {
          const host = window.krTestHost!
          return {
            opens: host.standings.opens, leaves: host.standings.leaves,
            historyOpenings: [...new Set(host.standings.carried.filter(call => call.command === 'historyPage').map(call => call.opening))],
            creates: host.sessionCreates.map(create => create.cwd),
            output: [...new Set(host.standings.carried.filter(call => call.command === 'historyPage').map(call => call.sessionId))],
            terminal: [...new Set(host.terminalViews.map(view => view.sessionId))],
            inputs: host.terminalViews.flatMap(view => view.inputs.map(input => input.kind)),
            launches: host.launches.length, shortcuts: host.shortcutPresses.length,
            sent: host.promptParams.length + host.queuedParams.length + host.submissions
          }
        })
        expect(effects).toEqual({
          opens: opening, leaves: [], historyOpenings: [opening[0].opening], creates: [folder], output: [sessionId], terminal: [sessionId],
          inputs: [], launches: 0, shortcuts: 0, sent: 0
        })
        expect(await connection()).toEqual(computer)
        expect(outside).toEqual([])
      })
    }
  }
}

test.describe('the number on a new session', () => {
  for (const surface of ['ios', 'android'] as const) {
    for (const { width, height, scale } of sizes) {
      test(surface + ' keeps the confirmed number visible at ' + String(width), async ({ page }) => {
        await page.setViewportSize({ width, height })
        await withSystemTextScale(page, scale)
        await page.goto('/harness.html?surface=' + surface + '&tab=attention&sessions=38')
        await page.waitForSelector('.m-shell')
        await page.evaluate(() => {
          const host = window.krTestHost!
          const rights = host.connectionHistory().at(-1)?.rights
          if (!rights) throw new Error('Missing access list')
          host.reachAsPhone({ host: 'Studio', rights })
          host.withDefaultShell('managed', 'default')
        })
        const sections = page.getByRole('navigation', { name: 'Sections' })
        await sections.getByRole('button', { name: 'Sessions', exact: true }).tap()
        await page.getByRole('button', { name: 'New session', exact: true }).tap()
        const sheet = page.getByRole('dialog', { name: 'New session' })
        await expect(sheet).toHaveAttribute('data-presentation', 'here', { timeout: PRESENTATION_DEADLINE })
        await expect(sheet.getByTestId('new-session-computer')).toHaveText('On Studio')
        const start = sheet.getByRole('button', { name: 'Start', exact: true })
        await start.press('Enter')
        await expect(page.getByRole('tab', { name: 'Chat', selected: true })).toBeVisible()
        const heading = page.getByRole('heading', { level: 1 })
        await expect(heading).toHaveAccessibleName('Session 42')
        expect(await heading.innerText()).toBe(scale === 1 ? 'Session 42' : '42')
        const fits = await heading.evaluate(node => {
          const box = node.getBoundingClientRect()
          const line = parseFloat(getComputedStyle(node).lineHeight)
          return node.scrollWidth <= node.clientWidth && box.height <= line + 1 &&
            node.contains(document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2))
        })
        expect(fits).toBe(true)
        await page.screenshot({ path: screenshotPath(['started', test.info().project.name, surface, String(width)].join('-')) })
        await page.getByRole('tab', { name: 'Chat' }).press('ArrowRight')
        await expect(page.getByRole('tab', { name: 'Terminal' })).toBeFocused()
        await expect(heading).toHaveAccessibleName('Session 42')
        await page.getByRole('tab', { name: 'Terminal' }).press('ArrowLeft')
        await expect(page.getByRole('tab', { name: 'Chat' })).toBeFocused()
        await page.getByRole('button', { name: /^Back to sessions/ }).tap()
        await expect(heading).toHaveAccessibleName('Sessions')
        expect(await page.evaluate(() => {
          const host = window.krTestHost!
          return [host.sessionCreates.length, host.launches.length, host.terminalViews.flatMap(view => view.inputs).length]
        })).toEqual([1, 0, 0])
      })
    }
  }
})
