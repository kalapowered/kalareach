import { platform } from 'node:os'

import { expect, test, type Page } from './page-errors'
import { screenshotPath } from './evidence'

const session = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const text = 'Check this draft'

function state(page: Page) {
  return page.evaluate((id) => {
    const { records, drafts, submissions, interrupts, launches, terminalViews } = window.krTestHost!
    const current = records.sessionAgents(id).instances.instances[0]
    const saved = drafts.all().find((entry) => entry.sessionId === id)
    return {
      agent: current.application_instance_id,
      revision: records.agentOf(id).binding.binding_revision,
      saved: saved && { id: saved.id, text: saved.text, agent: saved.applicationInstanceId, revision: saved.agentBindingRevision },
      moves: drafts.calls.filter((call) => call.kind === 'retarget').length,
      submissions, interrupts, launches: launches.length, inputs: terminalViews.flatMap((view) => view.inputs).length
    }
  }, session)
}

async function replace(page: Page, message: string) {
  await page.evaluate(({ session, message }) => {
    const { records } = window.krTestHost!
    records.restartAgent(session)
    records.appendEntry(session, 'message', message)
  }, { session, message })
  await expect(page.getByText(message, { exact: true })).toBeAttached({ timeout: 10_000 })
}

test.use({ hasTouch: true, reducedMotion: 'reduce' })

for (const input of ['Space', 'touch', 'assistive click']) {
  test('moves a saved draft only to a confirmed conversation by ' + input, async ({ page, browserName }) => {
    const ios = browserName === 'webkit'
    await page.setViewportSize(ios ? { width: 390, height: 844 } : { width: 360, height: 800 })
    await page.goto(`/harness.html?surface=${ios ? 'ios' : 'android'}&session=${session}`)
    const field = page.getByLabel('Message this session')
    const move = page.getByRole('button', { name: 'Move draft here', exact: true })
    await field.fill(text)
    await expect.poll(async () => (await state(page)).saved?.text).toBe(text)
    const first = await state(page)
    expect(first.saved?.agent).toBe(first.agent)
    expect(first).toMatchObject({ moves: 0, submissions: 0, interrupts: 0, launches: 0, inputs: 0 })
    await replace(page, 'The second agent is ready.')
    await expect(move).toBeEnabled()
    const second = await state(page)
    expect(second.agent).not.toBe(first.agent)
    expect(second).toEqual({ ...first, agent: second.agent })

    if (input === 'Space') {
      await move.focus()
      await page.keyboard.down('Space')
      await replace(page, 'The third agent is ready.')
      await expect(move).toBeFocused()
      await page.keyboard.up('Space')
    } else {
      await page.evaluate(() => window.krTestHost!.records.refuseHistory('No snapshot'))
      await expect(page.getByTestId('chat-notices').getByText('This conversation could not be read', { exact: true })).toBeVisible({ timeout: 10_000 })
      await expect(move, 'Move must wait after a failed poll').toBeDisabled()
      await page.evaluate(() => window.krTestHost!.records.refuseHistory(null))
      await replace(page, 'The third agent is ready.')
    }
    const current = await state(page)
    expect(current.agent).not.toBe(second.agent)
    expect(current, 'A change of agent must not move the draft').toEqual({ ...first, agent: current.agent })
    await expect(move).toBeEnabled()
    await expect(field).toHaveValue(text)
    if (input === 'Space') {
      await expect(move).toBeFocused()
      await page.screenshot({ path: screenshotPath('move-changed-' + browserName) })
      await page.keyboard.press('Space')
    } else if (input === 'touch') {
      await field.focus()
      await page.keyboard.press('Control+Shift+Tab')
      await expect(move).toBeFocused()
      const events = await move.evaluateHandle(button => {
        const seen: string[] = []
        document.addEventListener('focusin', event => {
          if (event.target instanceof Element && event.target.matches('.ms-composer-line')) seen.push('line')
        })
        button.addEventListener('pointerup', event => {
          if (event.isTrusted && event instanceof PointerEvent) seen.push(event.pointerType)
        }, true)
        return seen
      })
      await move.tap()
      await expect(move).toHaveCount(0)
      expect(await events.jsonValue(), 'A touch must not pass focus to the composer line').toEqual(['touch'])
      await events.dispose()
    } else {
      await move.focus()
      await move.evaluate((button) => (button as HTMLButtonElement).click())
    }
    await expect(move).toHaveCount(0)
    await expect.poll(() => state(page)).toEqual({
      ...current, moves: 1, saved: { ...first.saved, agent: current.agent, revision: current.revision }
    })
    await expect(field).toHaveValue(text)
    if (input === 'touch') await field.tap()
    else {
      await expect(page.locator('.ms-composer-line')).toBeFocused()
      await page.keyboard.press('Tab')
    }
    await expect(field).toBeFocused()
    // End scrolls instead of moving the caret in both browsers on a Mac, whose key for a line's end is Command with Right Arrow.
    await page.keyboard.press(platform() === 'darwin' ? 'Meta+ArrowRight' : 'End')
    await page.keyboard.type('!')
    await expect(field).toHaveValue(text + '!')
    await expect.poll(() => state(page)).toEqual({
      ...current, moves: 1, saved: { ...first.saved, text: text + '!', agent: current.agent, revision: current.revision }
    })
  })
}
