import { expect, test, type Page } from './page-errors'

import { LONG_PRESS_MS } from '../src/mobile/session/long-press'
import { SETTLE_MS } from '../src/mobile/session/settle'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const DRAFT = 'Review the file'

function sent(page: Page) {
  return page.evaluate(() => {
    const host = window.krTestHost!
    return {
      prompts: host.promptParams.map(prompt => prompt.text),
      submissions: host.submissions,
      queued: host.queuedParams.length,
      interrupts: host.interrupts
    }
  })
}

test.use({ hasTouch: true, reducedMotion: 'reduce', actionTimeout: 10000 })

for (const scenario of ['unchanged draft', 'key during press', 'long press after rotation']) {
  test('Ordinary Send with ' + scenario, async ({ page, browserName }) => {
    const touch = browserName === 'chromium'
    const size = touch ? { width: 360, height: 800 } : { width: 390, height: 844 }
    await page.setViewportSize(size)
    await page.goto(`/harness.html?surface=${touch ? 'android' : 'ios'}&session=${SESSION}`)
    await expect(page.getByText('Looking into why the reconnect test is flaky.')).toBeVisible()
    const field = page.getByLabel('Message this session')
    await field.click()
    await page.keyboard.type(DRAFT)
    await expect(field).toHaveValue(DRAFT)
    await expect(field).toBeFocused()
    const long = scenario === 'long press after rotation'
    if (long) await page.setViewportSize({ width: size.height, height: size.width })
    await page.waitForTimeout(SETTLE_MS + 50)
    const send = page.getByRole('button', { name: 'Send', exact: true })
    await expect(send).toBeEnabled()
    await send.scrollIntoViewIfNeeded()
    const box = await send.boundingBox()
    if (!box) throw new Error('Missing Send button')
    const x = box.x + box.width / 2
    const y = box.y + box.height / 2
    const before = { prompts: [], submissions: 0, queued: 0, interrupts: 0 }
    const events = await send.evaluateHandle(button => {
      const seen: string[] = []
      for (const name of ['pointerdown', 'pointerup', 'pointercancel']) {
        button.addEventListener(name, event => {
          if (event.isTrusted && event instanceof PointerEvent) seen.push(name + '-' + event.pointerType)
        }, { once: true })
      }
      document.addEventListener('input', event => {
        if (event.isTrusted && event.target instanceof HTMLTextAreaElement && document.activeElement === event.target) {
          seen.push('edit')
        }
      }, { once: true })
      return seen
    })

    const client = touch ? await page.context().newCDPSession(page) : null
    if (client) {
      await client.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x, y, id: 1 }] })
    } else {
      await page.mouse.move(x, y)
      await page.mouse.down()
    }
    // Do not refocus the field. A key reaches the textarea only if the engine left focus there.
    if (scenario === 'key during press') await page.keyboard.press('s')
    if (long) await expect(send).toHaveAttribute('data-long-press-reached', 'true', { timeout: LONG_PRESS_MS + 3000 })
    const atRelease = await field.inputValue()
    const held = await sent(page)
    if (client) {
      await client.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] })
      await client.detach()
    } else await page.mouse.up()
    const pointer = touch ? 'touch' : 'mouse'
    const edited = atRelease === DRAFT + 's'
    expect(await events.jsonValue()).toEqual(['pointerdown-' + pointer, ...(edited ? ['edit'] : []), 'pointerup-' + pointer])
    await events.dispose()
    expect(held).toEqual(before)
    if (scenario === 'key during press' && touch) expect(edited).toBe(true)
    else if (scenario !== 'key during press') expect(edited).toBe(false)
    if (long) {
      await expect(page.getByRole('dialog', { name: 'More ways to send' })).toBeVisible()
      await expect(field).toHaveValue(DRAFT)
      expect(await sent(page)).toEqual(before)
      return
    }
    if (edited) {
      await expect(page.getByTestId('press-dropped')).toHaveText('The draft changed, so this press sent nothing.')
      await expect(field).toHaveValue(atRelease)
      expect(await sent(page), 'A held Send must not submit the edit').toEqual(before)
      if (touch) await send.tap()
      else await send.click()
    }
    await expect(field).toHaveValue('')
    expect(await sent(page)).toEqual({ ...before, prompts: [edited ? DRAFT + 's' : DRAFT], submissions: 1 })
  })
}
