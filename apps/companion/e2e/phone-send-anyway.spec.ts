import { expect, test, type Page } from './page-errors'
import { screenshotPath } from './evidence'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const EARLIER = 'Check the logs'
const DRAFT = 'Review the file'

function sent(page: Page) {
  return page.evaluate(() => {
    const host = window.krTestHost!
    return {
      prompts: host.promptParams.map(prompt => prompt.text),
      submissions: host.submissions,
      interrupts: host.interrupts,
      queued: host.queuedParams.length,
      launches: host.launches.length,
      views: host.terminalViews.length
    }
  })
}

test.use({ hasTouch: true, reducedMotion: 'reduce', actionTimeout: 10000 })

for (const edit of [false, true]) {
  const result = edit ? 'requires a new press after an edit' : 'sends the unchanged draft once'
  test(`Send anyway ${result}`, async ({ page, browserName }) => {
    const touch = browserName === 'chromium'
    await page.setViewportSize(touch ? { width: 360, height: 800 } : { width: 390, height: 844 })
    await page.goto(`/harness.html?surface=${touch ? 'android' : 'ios'}&session=${SESSION}`)
    const field = page.getByLabel('Message this session')
    await expect(field).toBeVisible()
    await page.evaluate(() => window.krTestHost!.leaveNextSendUnconfirmed())
    await field.fill(EARLIER)
    const send = page.getByRole('button', { name: 'Send', exact: true })
    await send.click()
    await expect(page.locator('.m-own', { hasText: EARLIER })).toHaveAttribute('data-phase', 'unknown')
    await field.fill(DRAFT)
    await expect(send).toBeDisabled()
    const release = page.getByTestId('composer-send-anyway')
    await release.click({ trial: true })
    await field.focus()
    const before = await sent(page)
    expect(before).toEqual({ prompts: [EARLIER], submissions: 1, interrupts: 0, queued: 0, launches: 0, views: 0 })
    const box = await release.boundingBox()
    if (!box) throw new Error('Missing Send anyway button')
    const x = box.x + box.width / 2
    const y = box.y + box.height / 2
    const events = await release.evaluateHandle(button => {
      const seen: string[] = []
      for (const type of ['pointerdown', 'pointerup', 'pointercancel']) {
        button.addEventListener(type, (event: Event) => {
          if (event.isTrusted && event instanceof PointerEvent) seen.push(event.type + ':' + event.pointerType)
        }, { once: true })
      }
      document.addEventListener('input', event => {
        if (event.isTrusted && event.target instanceof HTMLTextAreaElement) seen.push('edit')
      }, { once: true })
      return seen
    })

    // Chromium can hold a touch through the protocol. WebKit uses a mouse button on the same control.
    const client = touch ? await page.context().newCDPSession(page) : null
    if (client) await client.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x, y, id: 1 }] })
    else {
      await page.mouse.move(x, y)
      await page.mouse.down()
    }
    await field.press('End')
    if (edit) await page.keyboard.type('s')
    const text = edit ? DRAFT + 's' : DRAFT
    await expect(field).toHaveValue(text)
    await expect(release).toBeEnabled()
    expect(await sent(page)).toEqual(before)
    if (client) {
      await client.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] })
      await client.detach()
    } else await page.mouse.up()
    const pointer = touch ? 'touch' : 'mouse'
    expect(await events.jsonValue()).toEqual(['pointerdown:' + pointer, ...(edit ? ['edit'] : []), 'pointerup:' + pointer])
    await events.dispose()

    if (edit) {
      // Wait for the next poll before checking that the earlier press sent nothing.
      const marker = 'The first check finished.'
      await page.evaluate(({ id, marker }) => window.krTestHost!.records.appendEntry(id, 'message', marker), { id: SESSION, marker })
      await expect(page.getByText(marker, { exact: true })).toBeAttached({ timeout: 10000 })
      expect(await sent(page), 'A held press must not submit the edited draft').toEqual(before)
      await expect(field).toHaveValue(text)
      await expect(release).toBeEnabled()
      await page.screenshot({ path: screenshotPath(`send-anyway-edit-${browserName}`) })
      if (touch) await release.tap()
      else await release.click()
    }
    await expect(field).toHaveValue('')
    await expect(page.locator('.m-own', { hasText: text })).toHaveAttribute('data-phase', 'applied')
    expect(await sent(page)).toEqual({ ...before, prompts: [EARLIER, text], submissions: 2 })
  })
}
