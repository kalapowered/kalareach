import { expect, test, type Page } from './page-errors'

import { screenshotPath } from './evidence'
import { SETTLE_MS } from '../src/mobile/session/settle'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

function state(page: Page) {
  return page.evaluate((session) => {
    const { records, interrupts, submissions } = window.krTestHost!
    const { binding } = records.agentOf(session)
    return {
      instance: records.sessionAgents(session).instances.instances[0].application_instance_id,
      revision: binding.binding_revision,
      turn: binding.turn_id,
      interrupts,
      submissions
    }
  }, SESSION)
}

// Chat draws the new message and the turn from the same poll.
async function update(page: Page, message: string, replace = false) {
  await page.evaluate(({ session, message, replace }) => {
    const { records } = window.krTestHost!
    if (replace) {
      records.endTurn(session)
      records.startTurn(session)
    }
    records.appendEntry(session, 'message', message)
  }, { session: SESSION, message, replace })
  await expect(page.getByText(message, { exact: true })).toBeVisible({ timeout: 10_000 })
}

test.use({ hasTouch: true, reducedMotion: 'reduce' })

for (const replace of [false, true]) {
  const effect = replace ? 'spares the next turn' : 'stops the same turn'
  test(`a held Space on Chat Stop ${effect} after a poll`, async ({ page, browserName }) => {
    const ios = browserName === 'webkit'
    await page.setViewportSize(ios ? { width: 390, height: 844 } : { width: 360, height: 800 })
    await page.goto(`/harness.html?surface=${ios ? 'ios' : 'android'}&session=${SESSION}`)
    await expect(page.getByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
    const stop = page.getByRole('button', { name: 'Stop', exact: true })
    await expect(stop).toBeEnabled()
    const ready = await page.evaluate((delay) => performance.now() + delay, SETTLE_MS)
    const events = await stop.evaluateHandle((button) => {
      const seen: string[] = []
      for (const type of ['keydown', 'keyup', 'click']) {
        button.addEventListener(type, (event: Event) => {
          if (event.isTrusted) seen.push(event.type)
        }, { once: true })
      }
      return seen
    })
    await stop.focus()
    await page.waitForFunction((at) => performance.now() >= at, ready, { timeout: 5000 })
    const before = await state(page)
    expect(before.turn).not.toBeNull()
    await page.keyboard.down('Space')
    expect(await events.jsonValue()).toEqual(['keydown'])
    await update(page, 'The first check passed.', replace)
    const current = await state(page)
    expect(current).toEqual({ ...before, turn: current.turn, interrupts: 0, submissions: 0 })
    expect(current.turn).not.toBeNull()
    expect(current.turn !== before.turn).toBe(replace)
    await expect(stop).toBeFocused()
    await page.keyboard.up('Space')
    expect(await events.jsonValue()).toEqual(['keydown', 'keyup', 'click'])
    await events.dispose()

    if (replace) {
      await update(page, 'The second check passed.')
      expect(await state(page), 'a held Stop must spare the replacement turn').toEqual(current)
      await expect(stop).toBeEnabled()
      await expect(stop).toBeFocused()
      await page.screenshot({ path: screenshotPath(`stop-new-turn-${browserName}`) })
      await page.keyboard.press('Space')
    }
    await expect(stop).toBeHidden()
    await expect(page.getByRole('button', { name: 'Send', exact: true })).toBeVisible()
    expect(await state(page)).toEqual({ ...current, turn: null, interrupts: 1 })
  })
}
