import type { Locator } from '@playwright/test'

import { expect, test, type Page } from './page-errors'
import { screenshotPath } from './evidence'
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

test.use({ hasTouch: true, reducedMotion: 'reduce', actionTimeout: 10_000 })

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
