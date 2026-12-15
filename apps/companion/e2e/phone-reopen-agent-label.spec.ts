import { expect, test } from './page-errors'
import { screenshotPath } from './evidence'
import { LARGEST, withSystemTextScale } from './phone-sizes'

const session = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

test.use({ hasTouch: true, reducedMotion: 'reduce' })

test('names the same agent on a second Chat visit without using a command', async ({ page, browserName }) => {
  const surface = browserName === 'webkit' ? 'ios' : 'android'
  await withSystemTextScale(page, LARGEST)
  await page.setViewportSize({ width: 320, height: 844 })
  await page.goto(`/harness.html?surface=${surface}&tab=sessions`)
  const row = page.locator(`.pl-row[data-session="${session}"]`)
  await expect(row).toBeVisible()
  await page.evaluate((id) => {
    const host = window.krTestHost!
    host.reachAsPairedDevice()
    host.records.bindPlugin(id, 'kalareach/claude-code')
    host.records.setTerminalCommands(id, 'listed')
  }, session)
  const list = page.getByTestId('palette-commands')
  await row.tap()
  await expect(list).toHaveAccessibleName('Claude Code commands')
  if (surface === 'android') await page.evaluate(() => window.krTestHost!.pressBack())
  else await page.getByRole('button', { name: /^Back to sessions/ }).tap()
  await expect(row).toBeVisible()
  await row.tap()
  await expect(list).toBeVisible()
  await expect.poll(() => page.evaluate(() => {
    const { opens, carried } = window.krTestHost!.standings
    return opens.length === 2 && carried.some((call) => call.opening === opens[1].opening && call.command === 'launchSurface')
  })).toBe(true)
  const visit = await page.evaluate((id) => {
    const host = window.krTestHost!
    const { opens, carried } = host.standings
    const calls = carried.filter((call) => call.sessionId === id && call.opening === opens[1]?.opening)
    return {
      plugin: host.records.sessionAgents(id).instances.instances[0].plugin_id,
      opened: opens.map((open) => open.sessionId),
      distinct: opens[0]?.opening !== opens[1]?.opening,
      reads: calls.map((call) => call.command).filter((name) => ['agentTerminalCommands', 'launchSurface'].includes(name)),
      actions: [host.terminalViews.length, host.launches.length, host.submissions]
    }
  }, session)
  console.log('LABEL-REOPEN', browserName, JSON.stringify(visit))
  expect(visit.plugin).toBe('kalareach/claude-code')
  expect(visit.opened).toEqual([session, session])
  expect(visit.distinct).toBe(true)
  expect(visit.actions).toEqual([0, 0, 0])
  await expect(list, 'the current opening has a matching offer').toHaveAccessibleName('Claude Code commands')
  expect(visit.reads.slice(0, 2)).toEqual(['agentTerminalCommands', 'launchSurface'])
  await page.getByTestId('palette-commands-heading').scrollIntoViewIfNeeded()
  await page.screenshot({ path: screenshotPath(`reopened-heading-${browserName}`) })
})
