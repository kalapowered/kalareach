import { platform } from 'node:os'

import type { Locator } from '@playwright/test'

import { expect, test, type Page } from './page-errors'
import { SCREENS, TARGET, TEXTS, withSystemTextScale } from './phone-sizes'
import { screenshotPath } from './evidence'
import { androidWindow, settled } from './keyboard'
import { SETTLE_MS } from '../src/mobile/session/settle'

const reply = 'The first agent replied.'
const read = { timeout: 12_000 }

async function tapEntry(page: Page, entry: Locator) {
  await expect(entry).toBeEnabled(read)
  await entry.scrollIntoViewIfNeeded()
  await page.waitForTimeout(SETTLE_MS + 100)
  await entry.tap()
}

function state(page: Page) {
  return page.evaluate(() => {
    const host = window.krTestHost!
    const session = host.standings.opens.at(-1)?.sessionId
    if (!session) throw new Error('Missing session')
    const token = host.standings.tokenOf(session)
    if (!token) throw new Error('Missing opening')
    return {
      session, token, opens: host.standings.opens.length, leaves: host.standings.leaves.length,
      creates: host.sessionCreates.length, presses: host.shortcutPresses.length,
      launches: host.launches, submissions: host.submissions, interrupts: host.interrupts,
      takes: host.terminalViews.flatMap(view => view.inputs.filter(input => input.kind === 'take')).length,
      otherInputs: host.terminalViews.flatMap(view => view.inputs.map(input => input.kind))
        .filter(kind => kind !== 'take' && kind !== 'release'),
      otherViews: host.terminalViews.filter(view => view.sessionId !== session).length,
      writes: host.standings.carried.filter(call => call.command.startsWith('composer') || call.command === 'sessionClose')
    }
  })
}

function reportCodex() {
  window.krTestHost!.setSetup({
    visit: 'found', host_device_id: 'studio', environment_id: 'local',
    rows: [{ plugin_id: 'kalareach/codex', label: 'Codex CLI', attempt: 'fresh', status: 'available',
      reference: 'offer', previous_attempt: null, earlier_unknown: false, previous: null }]
  }, { hosts_known: true, ceremony: 'passcode', requests: [{
    reference: 'review', host_name: 'Studio', title: 'Set up Codex CLI', detail: null, value: null,
    facts: [{ label: 'Package', value: 'kalareach/codex', code: true }], notice: 'Access requested',
    statement: null, placement: null, reading: null, checkable: true, expires_at_ms: Date.now() + 60_000
  }] }, 'completed')
}

test.use({ hasTouch: true, reducedMotion: 'reduce', actionTimeout: 10_000 })

test('Chat follows new replies after a setup tap removes its button', async ({ page, browserName }) => {
  test.setTimeout(55_000)
  const surface = browserName === 'webkit' ? 'ios' : 'android'
  await page.setViewportSize({ width: 412, height: 915 })
  await page.goto('/harness.html?surface=' + surface + '&tab=attention')
  await expect(page.locator('.m-shell')).toBeVisible()
  const { id, instance } = await page.evaluate(text => {
    const host = window.krTestHost!
    host.reachAsPhone({ rights: ['session.view', 'terminal.input', 'host.manage'] })
    host.offerAgents(1)
    const id = host.addShellSession()
    host.setForeground(id, 'Claude Code')
    const instance = host.records.restartAgent(id)
    host.records.bindPlugin(id, 'kalareach/claude-code')
    host.records.beginWith(id, 'message', text)
    document.dispatchEvent(new Event('visibilitychange'))
    return { id, instance }
  }, reply)
  await page.evaluate(reportCodex)
  await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: /^Sessions/ }).tap()
  await page.locator('.pl-row[data-session="' + id + '"]').tap()
  await expect(page.getByText(reply, { exact: true })).toBeVisible(read)

  // Keep the cached reply in the same opening while the host returns to the shell.
  await page.evaluate(({ id, instance }) => {
    const host = window.krTestHost!
    const listed = host.records.sessionAgents.bind(host.records)
    host.records.sessionAgents = session => {
      const found = listed(session)
      if (session !== id) return found
      const instances = found.instances.instances.map(each => each.application_instance_id === instance
        ? { ...each, ended_at: String(Number(each.started_at) + 1000) } : each)
      return { ...found, instances: { sequence: String(Number(found.instances.sequence) + 1), instances } }
    }
    host.setForeground(id, null)
  }, { id, instance })
  const pane = page.locator('.m-pane')
  const gap = () => pane.evaluate(node => node.scrollHeight - node.clientHeight - node.scrollTop)
  const offer = page.getByRole('button', { name: 'Set up Codex CLI' })
  await expect(offer).toBeEnabled(read)
  const before = await state(page)
  await expect(page.getByText(reply, { exact: true })).toBeInViewport()
  expect(await gap()).toBeLessThanOrEqual(8)
  await tapEntry(page, offer)
  const review = page.getByRole('region', { name: 'Review setup on Studio' })
  await expect(review.getByRole('button', { name: 'Confirm with your passcode' })).toBeEnabled()
  await page.getByTestId('sheet-scrim').tap({ position: { x: 10, y: 10 } })
  await expect(page.getByText('Codex CLI: Setup cancelled')).toBeVisible()
  await expect(review).toHaveCount(0)
  expect(await gap()).toBeLessThanOrEqual(8)

  await page.evaluate(id => {
    const host = window.krTestHost!
    host.setForeground(id, 'Claude Code')
    host.records.restartAgent(id)
    host.records.beginWith(id, 'message', 'Reply 1.')
    for (let i = 2; i <= 36; i++) host.records.appendEntry(id, 'message', 'Reply ' + String(i) + '.')
  }, id)
  const last = page.getByText('Reply 36.', { exact: true })
  await expect(last).toBeVisible(read)
  await expect(pane.locator('[data-row="message"]')).toHaveCount(37)
  await expect.poll(gap, { message: 'Chat must follow the next reply after setup' }).toBeLessThanOrEqual(8)
  await expect(last).toBeInViewport()
  const fresh = page.getByRole('button', { name: 'New messages' })
  await expect(fresh).toHaveCount(0)

  // A wheel can still leave and return to the end without another finger touching the pane.
  const box = await pane.boundingBox()
  if (!box) throw new Error('Missing conversation pane')
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2)
  await page.mouse.wheel(0, -300)
  await expect.poll(gap).toBeGreaterThan(8)
  await page.evaluate(id => window.krTestHost!.records.appendEntry(id, 'message', 'Reply 37.'), id)
  await expect(fresh).toBeVisible(read)
  await page.mouse.wheel(0, 2000)
  await expect.poll(gap).toBeLessThanOrEqual(8)
  await expect(fresh).toHaveCount(0)
  await page.evaluate(id => window.krTestHost!.records.appendEntry(id, 'message', 'Reply 38.'), id)
  await expect(page.getByText('Reply 38.', { exact: true })).toBeInViewport(read)
  await expect(fresh).toHaveCount(0)
  expect(await state(page)).toEqual(before)
  expect(await page.evaluate(() => window.krTestHost!.reviewed)).toEqual([])
})

for (const pane of ['Chat', 'Terminal']) {
  test('starts another agent in the same session after a normal quit in ' + pane, async ({ page, browserName }) => {
    test.setTimeout(55_000)
    const ios = browserName === 'webkit'
    await page.setViewportSize(ios ? { width: 390, height: 844 } : { width: 360, height: 800 })
    await page.goto('/harness.html?surface=' + (ios ? 'ios' : 'android') + '&tab=sessions')
    await page.waitForSelector('.m-shell')
    await page.evaluate(() => {
      const host = window.krTestHost!
      host.withDefaultShell('managed', 'default')
      host.offerAgents(2)
    })
    await page.getByTestId('new-session-control').tap()
    await expect(page.getByTestId('sheet')).toHaveAttribute('data-open', 'true')
    await page.getByRole('button', { name: 'Start', exact: true }).tap()

    const chat = page.getByRole('tab', { name: 'Chat', exact: true })
    const terminal = page.getByRole('tab', { name: 'Terminal', exact: true })
    const field = page.getByLabel('Message this session')
    const starts = page.getByRole('group', { name: 'Terminal shortcuts' })
    const claude = starts.getByRole('button', { name: 'Try Claude Code' })
    const codex = starts.getByRole('button', { name: 'Try Codex CLI' })
    const commands = page.getByTestId('palette-commands')
    const shell = async () => {
      await expect(chat).toHaveAttribute('aria-selected', 'true', read)
      await expect(starts.getByRole('button')).toHaveText(['Try Claude Code', 'Try Codex CLI'], read)
      await expect(claude).toBeEnabled(read)
      await expect(codex).toBeEnabled(read)
      await expect(field).toHaveCount(0)
      await expect(commands).toHaveCount(0)
      await expect(page.getByTestId('palette-commands-heading')).toHaveCount(0)
    }
    await shell()
    const before = await state(page)
    expect(before).toMatchObject({
      creates: 1, presses: 0, launches: [], submissions: 0, interrupts: 0,
      takes: 0, otherInputs: [], otherViews: 0, writes: []
    })
    const id = before.session
    const scene = 'palette-quit-' + browserName + '-' + pane
    await tapEntry(page, claude)
    await expect(terminal).toHaveAttribute('aria-selected', 'true')
    await expect.poll(async () => (await state(page)).launches.length, read).toBe(1)
    const first = await state(page)
    expect(first).toEqual({
      ...before, presses: 1, takes: 1,
      launches: [{ sessionId: id, command: { arguments: ['claude'] }, promptGeneration: expect.any(String) }]
    })

    const instance = await page.evaluate(({ id, reply }) => {
      const host = window.krTestHost!
      host.setForeground(id, 'Claude Code')
      const instance = host.records.restartAgent(id)
      host.records.bindPlugin(id, 'kalareach/claude-code')
      host.records.setTerminalCommands(id, 'listed')
      host.records.beginWith(id, 'message', reply)
      return instance
    }, { id, reply })
    await expect(field).toBeVisible(read)
    await chat.tap()
    await expect(page.getByTestId('palette-commands-heading')).toHaveText('Claude Code commands', read)
    const help = commands.getByRole('button', { name: /\/help/ })
    await expect(help).toHaveAccessibleDescription('Shows Terminal')
    await expect(page.getByText(reply, { exact: true })).toBeVisible()
    await expect(starts).toHaveCount(0)
    await page.screenshot({ path: screenshotPath(scene + '-active') })
    if (pane === 'Terminal') {
      await tapEntry(page, help)
      await expect(terminal).toHaveAttribute('aria-selected', 'true')
      await expect(page.getByTestId('mobile-terminal')).toBeVisible()
      await page.waitForTimeout(500)
    }
    expect(await state(page)).toEqual(first)

    // The host reports the same instance as ended and a new shell prompt. No terminal input simulates the quit.
    await page.evaluate(({ id, instance }) => {
      const host = window.krTestHost!
      const listed = host.records.sessionAgents.bind(host.records)
      host.records.sessionAgents = (session) => {
        const found = listed(session)
        if (session !== id) return found
        const instances = found.instances.instances.map(each => each.application_instance_id === instance
          ? { ...each, ended_at: String(Number(each.started_at) + 1000) }
          : each)
        return { ...found, instances: { sequence: String(Number(found.instances.sequence) + 1), instances } }
      }
      host.setForeground(id, null)
    }, { id, instance })
    if (pane === 'Terminal') await chat.tap()
    await shell()
    await expect(page.getByText(reply, { exact: true })).toBeVisible()
    expect(await state(page)).toEqual(first)
    await page.screenshot({ path: screenshotPath(scene + '-returned') })

    await tapEntry(page, codex)
    await expect(terminal).toHaveAttribute('aria-selected', 'true')
    await expect.poll(async () => (await state(page)).launches.length, read).toBe(2)
    await page.waitForTimeout(500)
    const next = await state(page)
    expect(next).toEqual({
      ...first, presses: 2, takes: 2,
      launches: [first.launches[0], {
        sessionId: id, command: { arguments: ['codex'] },
        promptGeneration: String(Number(first.launches[0].promptGeneration) + 1)
      }]
    })
    console.log('Agent launches', JSON.stringify({
      pane, browserName, opens: next.opens, leaves: next.leaves, creates: next.creates,
      commands: next.launches.map(launch => launch.command), prompts: next.launches.map(launch => launch.promptGeneration),
      takes: next.takes, writes: next.writes, otherInputs: next.otherInputs, submissions: next.submissions
    }))
  })
}

for (const { name, scale } of TEXTS) {
  test('Chat adds a confirmed shortcut and follows the active plugin at ' + name, async ({ page, browserName }) => {
    test.setTimeout(55_000)
    const surface = browserName === 'webkit' ? 'ios' : 'android'
    const { width, height } = scale === 1 ? SCREENS[0] : SCREENS[1]
    await page.setViewportSize({ width, height })
    await withSystemTextScale(page, scale)
    await page.goto('/harness.html?surface=' + surface + '&tab=attention')
    await page.waitForSelector('.m-shell')
    await page.evaluate(() => {
      const host = window.krTestHost
      if (!host || '__TAURI_INTERNALS__' in window) throw new Error('Expected the scripted host')
      const rights = host.connectionHistory().at(-1)?.rights
      if (!rights) throw new Error('Missing owner rights')
      host.reachAsPhone({ host: 'Studio', rights })
      host.withDefaultShell('managed', 'default')
      host.offerAgents(1)
    })
    const show = async (entry: Locator, step: string) => {
      await expect(entry).toBeEnabled(read)
      await entry.scrollIntoViewIfNeeded()
      await entry.tap({ trial: true })
      await expect(entry).toBeInViewport({ ratio: 0.99 })
      const box = await entry.boundingBox()
      expect(Math.min(box?.width ?? 0, box?.height ?? 0)).toBeGreaterThanOrEqual(TARGET[surface])
      await page.screenshot({ path: screenshotPath(['palette-setup', browserName, String(width), step].join('-')) })
    }
    const setup = () => page.evaluate(() => {
      const host = window.krTestHost!
      return { requests: host.setupCalls.filter(call => /^(ask|finish):/.test(call)), reviewed: host.reviewed }
    })
    await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: /^Sessions/ }).tap()
    await page.getByRole('button', { name: 'New session', exact: true }).tap()
    const sheet = page.getByRole('dialog', { name: 'New session' })
    await expect(sheet).toHaveAttribute('data-presentation', 'here')
    await sheet.getByRole('button', { name: 'Start', exact: true }).tap()
    const chat = page.getByRole('tab', { name: 'Chat' })
    const terminal = page.getByRole('tab', { name: 'Terminal' })
    const starts = page.getByRole('group', { name: 'Terminal shortcuts' }).getByRole('button')
    const offer = page.getByRole('button', { name: 'Set up Codex CLI' })
    const commands = page.getByTestId('palette-commands')
    await expect(chat).toHaveAttribute('aria-selected', 'true', read)
    await expect(page.getByRole('button', { name: 'Refresh setup' })).toBeEnabled(read)
    await expect(offer).toHaveCount(0)
    await expect(commands).toHaveCount(0)
    await expect(starts).toHaveText(['Try Claude Code'])
    await show(starts, 'shell')
    const before = await state(page)
    expect(before).toMatchObject({ opens: 1, creates: 1, presses: 0, takes: 0, launches: [], otherInputs: [], writes: [] })

    // The computer finds Codex while the phone is away. Returning to Chat should suffice.
    await page.evaluate(() => {
      Object.defineProperty(document, 'visibilityState', { configurable: true, value: 'hidden' })
      document.dispatchEvent(new Event('visibilitychange'))
    })
    await page.evaluate(reportCodex)
    await page.evaluate(() => {
      Reflect.deleteProperty(document, 'visibilityState')
      document.dispatchEvent(new Event('visibilitychange'))
    })
    await show(offer, 'found')
    await expect(offer).not.toHaveClass(/btn-primary/)
    const later = page.getByRole('button', { name: 'Not now: Codex CLI' })
    await expect(later).toBeInViewport({ ratio: 0.99 })
    const box = await later.boundingBox()
    expect(Math.min(box?.width ?? 0, box?.height ?? 0)).toBeGreaterThanOrEqual(TARGET[surface])
    expect(box?.y).toBe((await offer.boundingBox())?.y)
    await later.tap()
    await expect(offer).toHaveCount(0)
    await page.getByRole('button', { name: 'Show hidden agents' }).tap()
    await expect(offer).toBeEnabled()
    expect(await setup()).toEqual({ requests: [], reviewed: [] })
    await expect(starts).toHaveText(['Try Claude Code'])
    await tapEntry(page, offer)
    const review = page.getByRole('region', { name: 'Review setup on Studio' })
    await expect(review).toContainText('kalareach/codex')
    const confirm = review.getByRole('button', { name: 'Confirm with your passcode' })
    await show(confirm, 'review')
    expect(await setup()).toEqual({ requests: ['ask:offer'], reviewed: [] })
    await tapEntry(page, confirm)
    await expect(page.getByText('Codex CLI: Previous request: Setup complete')).toBeVisible()
    const completed = { requests: ['ask:offer', 'finish:offer'], reviewed: ['review'] }
    expect(await setup()).toEqual(completed)
    await expect(offer).toHaveCount(0)
    await expect(starts).toHaveText(['Try Claude Code'])

    // A setup receipt alone grants no shortcut. Wait for the host's new list.
    await page.evaluate(() => window.krTestHost!.offerAgents(2))
    await expect(starts).toHaveText(['Try Claude Code', 'Try Codex CLI'], read)
    const codex = page.getByRole('button', { name: 'Try Codex CLI' })
    await show(codex, 'ready')
    await expect(page.getByRole('group', { name: 'Agent setup' })).toBeFocused()
    const history = page.getByLabel('Codex CLI: Setup complete', { exact: true })
    const receipt = page.getByText('Codex CLI: Previous request: Setup complete')
    await expect(receipt).toBeHidden()
    await history.tap()
    await expect(receipt).toBeVisible()
    await history.tap()
    await expect(receipt).toBeHidden()
    await page.getByRole('button', { name: 'Refresh setup' }).tap()
    await expect(history).toBeVisible()
    await expect(receipt).toBeHidden()
    expect(await setup()).toEqual(completed)
    expect(await state(page)).toEqual(before)
    await tapEntry(page, codex)
    await expect(terminal).toHaveAttribute('aria-selected', 'true')
    await expect.poll(async () => (await state(page)).launches.length, read).toBe(1)
    const launched = await state(page)
    expect(launched).toEqual({
      ...before, presses: 1, takes: 1,
      launches: [{ sessionId: before.session, command: { arguments: ['codex'] }, promptGeneration: expect.any(String) }]
    })

    // Give each scripted instance a different command at the same binding revision.
    const foreground = (label: string, plugin: string, command: string, summary: string) =>
      page.evaluate(({ id, label, plugin, command, summary }) => {
        const host = window.krTestHost!
        host.setForeground(id, label)
        const { records } = host
        records.restartAgent(id)
        records.bindPlugin(id, plugin)
        records.beginWith(id, 'thread.started', label + ' started.')
        const binding = records.agentOf(id).binding
        records.setTerminalCommands(id, { raw: { state: 'listed', binding, commands: [{ name: command, summary }] } })
      }, { id: before.session, label, plugin, command, summary })
    await foreground('Codex CLI', 'kalareach/codex', 'help', 'Shows shortcuts.')
    await expect(page.getByLabel('Message this session')).toBeVisible(read)
    await chat.tap()
    await expect(commands).toHaveAccessibleName('Codex CLI commands', read)
    const entry = commands.getByRole('button')
    await expect(entry).toHaveText([/\/help\s*Shows shortcuts\./])
    await expect(starts).toHaveCount(0)
    const cue = page.getByText('Shows Terminal', { exact: true })
    await expect(entry).toHaveAccessibleDescription('Shows Terminal')
    await show(entry, 'codex')
    await expect(cue).toBeInViewport({ ratio: 0.99 })
    await expect(page.getByTestId('palette-commands-heading')).toBeInViewport({ ratio: 0.99 })
    await foreground('Claude Code', 'kalareach/claude-code', 'compact', 'Shortens the chat.')
    await expect(commands).toHaveAccessibleName('Claude Code commands', read)
    await expect(entry).toHaveText([/\/compact\s*Shortens the chat\./])
    await expect(entry).toHaveAccessibleDescription('Shows Terminal')
    await show(entry, 'claude')
    await expect(cue).toBeInViewport({ ratio: 0.99 })
    await expect(page.getByTestId('palette-commands-heading')).toBeInViewport({ ratio: 0.99 })
    await tapEntry(page, entry)
    await expect(terminal).toHaveAttribute('aria-selected', 'true')
    await expect(page.getByTestId('mobile-terminal')).toBeVisible()
    expect(await state(page)).toEqual(launched)
    expect(await setup()).toEqual(completed)
  })
}

// The keyboard can still cover the window when focus leaves the field for a command.
for (const surface of ['ios', 'android'] as const) {
  test('keeps commands and shell starts readable above the keyboard on ' + surface, async ({ page, browserName }) => {
    test.setTimeout(45_000)
    // Tab skips buttons in WebKit on a Mac; Option-Tab reaches every control.
    const option = browserName === 'webkit' && platform() === 'darwin'
    const forward = option ? 'Alt+Tab' : 'Tab'
    const back = option ? 'Alt+Shift+Tab' : 'Shift+Tab'
    await withSystemTextScale(page, TEXTS[1].scale)
    await page.setViewportSize({ width: 320, height: 568 })
    await page.goto('/harness.html?surface=' + surface + '&tab=attention')
    const id = await page.evaluate(() => {
      const host = window.krTestHost!
      const id = host.addShellSession()
      host.offerAgents(2)
      host.setForeground(id, 'Claude Code')
      host.records.restartAgent(id)
      host.records.bindPlugin(id, 'kalareach/claude-code')
      host.records.setTerminalCommands(id, 'listed')
      document.dispatchEvent(new Event('visibilitychange'))
      return id
    })
    await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: /^Sessions/ }).tap()
    await page.locator('.pl-row[data-session="' + id + '"]').tap()
    const commands = page.getByTestId('palette-commands')
    await expect(commands).toHaveAccessibleName('Claude Code commands', read)
    const field = page.getByRole('textbox', { name: 'Message this session' })
    await field.tap()
    if (surface === 'android') await androidWindow(page, 308, true)
    else await page.evaluate(() => {
      const viewport = window.visualViewport!
      Object.defineProperty(viewport, 'height', { configurable: true, value: 308 })
      viewport.dispatchEvent(new Event('resize'))
    })
    await expect(page.locator('.m-session')).toHaveAttribute('data-keyboard', '')
    const readable = async (button: Locator) => {
      await expect(button).toBeFocused()
      await settled(page)
      const whole = await button.evaluate(node => {
        const label = node.querySelector('code, span')!
        const range = document.createRange()
        range.selectNodeContents(label)
        const lines = [...range.getClientRects()].filter(r => r.width && r.height)
        return lines.length > 0 && lines.every(r => r.top >= 0 && r.bottom <= window.visualViewport!.height &&
          [r.top + 1, r.bottom - 1].every(y => node.contains(document.elementFromPoint(r.left + r.width / 2, y))))
      })
      expect(whole, 'The focused label must clear the tabs and the keyboard').toBe(true)
    }
    await page.keyboard.insertText('A')
    const before = await state(page)
    const send = page.getByRole('button', { name: 'Send', exact: true })
    await expect(send).toBeEnabled()
    await page.keyboard.press(back)
    await readable(commands.getByRole('button', { name: /\/compact/ }))
    await page.keyboard.press(back)
    await readable(commands.getByRole('button', { name: /\/help/ }))
    expect(await send.evaluate(node => node.getBoundingClientRect().bottom)).toBeLessThanOrEqual(308.5)
    await page.keyboard.press('Enter')
    const terminal = page.getByRole('tab', { name: 'Terminal', exact: true })
    await expect(terminal).toHaveAttribute('aria-selected', 'true')
    expect(await state(page)).toEqual(before)
    await page.evaluate(id => {
      const host = window.krTestHost!
      const list = host.records.sessionAgents.bind(host.records)
      host.records.sessionAgents = session => {
        const current = list(session)
        return session !== id ? current : { ...current, instances: {
          sequence: String(BigInt(current.instances.sequence) + 1n), instances: []
        } }
      }
      host.setForeground(id, null)
    }, id)
    const chat = page.getByRole('tab', { name: 'Chat', exact: true })
    await chat.tap()
    const starts = page.getByRole('group', { name: 'Terminal shortcuts' })
    const first = starts.getByRole('button', { name: 'Try Claude Code' })
    await expect(first).toBeEnabled(read)
    await chat.focus()
    for (let step = 0; step < 20 && !await first.evaluate(n => document.activeElement === n); step++) {
      await page.keyboard.press(forward)
    }
    await readable(first)
    await page.keyboard.press(forward)
    await readable(starts.getByRole('button', { name: 'Try Codex CLI' }))
    await expect(page.locator('.m-session')).toHaveAttribute('data-keyboard', '')
    expect(await state(page)).toEqual(before)
  })
}
