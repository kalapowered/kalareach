import { expect, test, type Page } from './page-errors'

import { screenshotPath } from './evidence'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const DRAFT = 'Check the other file.'

function state(page: Page) {
  return page.evaluate((session) => {
    const { records, standings } = window.krTestHost!
    const { binding } = records.agentOf(session)
    return {
      instance: records.sessionAgents(session).instances.instances[0].application_instance_id,
      revision: binding.binding_revision,
      turn: binding.turn_id,
      opening: standings.opens.findLast((request) => request.sessionId === session)?.opening,
      actions: standings.carried.filter(({ command }) => command.startsWith('composer'))
    }
  }, SESSION)
}

// The sheet covers Chat. The new entry behind it shows which poll reached the phone.
async function update(page: Page, message: string, replace = false) {
  await page.evaluate(({ session, message, replace }) => {
    const { records } = window.krTestHost!
    if (replace) {
      records.endTurn(session)
      records.startTurn(session)
    }
    records.appendEntry(session, 'message', message)
  }, { session: SESSION, message, replace })
  await expect(page.getByText(message, { exact: true })).toBeAttached({ timeout: 10_000 })
}

test.use({ hasTouch: true, reducedMotion: 'reduce' })

for (const replace of [false, true]) {
  const effect = replace ? 'leaves the next turn alone' : 'changes the same turn once'
  test(`a held Space on Steer ${effect} after a poll`, async ({ page, browserName }) => {
    const ios = browserName === 'webkit'
    await page.setViewportSize(ios ? { width: 390, height: 844 } : { width: 360, height: 800 })
    await page.goto(`/harness.html?surface=${ios ? 'ios' : 'android'}&session=${SESSION}`)
    await expect(page.getByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
    const field = page.getByLabel('Message this session')
    await field.fill(DRAFT)
    await page.getByRole('button', { name: 'More ways to send' }).click()
    const sheet = page.getByRole('dialog', { name: 'More ways to send' })
    const steer = sheet.getByRole('button', { name: 'Steer', exact: true })
    await expect(steer).toBeEnabled()
    await steer.focus()
    const before = await state(page)
    expect(before.turn).not.toBeNull()
    expect(before.opening).toBeTruthy()
    await page.keyboard.down('Space')
    await expect(steer).toHaveAttribute('data-pressed', 'true')
    await update(page, 'The first file passed.', replace)
    const current = await state(page)
    expect(current).toEqual({ ...before, turn: current.turn, actions: [] })
    expect(current.turn).not.toBeNull()
    expect(current.turn !== before.turn).toBe(replace)
    await expect(steer).toBeFocused()
    await page.keyboard.up('Space')

    if (replace) {
      await update(page, 'The second file passed.')
      expect(await state(page), `a held Steer must spare the replacement turn ${String(current.turn)}`).toEqual(current)
      await expect(steer).toBeFocused()
      await expect(steer).not.toHaveAttribute('data-pressed')
      await expect(field).toHaveValue(DRAFT)
      await page.screenshot({ path: screenshotPath(`steer-new-turn-${browserName}`) })
      await page.keyboard.press('Space')
    }
    await expect(sheet).toHaveCount(0)
    await expect(page.locator('.m-composer').getByText('Applied')).toBeVisible()
    await expect(field).toHaveValue(DRAFT)
    expect(await state(page)).toEqual({
      ...current,
      actions: [{ command: 'composerSteer', sessionId: SESSION, opening: current.opening }]
    })
  })
}
