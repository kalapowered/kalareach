import { expect, test } from './page-errors'
import { screenshotPath } from './evidence'
import { settled } from './keyboard'
import { TARGET, withSystemTextScale } from './phone-sizes'
import { SETTLE_MS } from '../src/mobile/session/settle'

const session = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const note = 'Keep this note.'

test.use({ hasTouch: true, deviceScaleFactor: 2 })

for (const surface of ['ios', 'android'] as const) {
  test('a refused file prompt leaves the computer record and permits a text Send on ' + surface, async ({ page }) => {
    await page.setViewportSize({ width: 320, height: 568 })
    await withSystemTextScale(page, surface === 'ios' ? 1 : 2)
    await page.emulateMedia({ reducedMotion: surface === 'android' ? 'reduce' : 'no-preference' })
    await page.goto(`/harness.html?surface=${surface}`)
    await expect(page.locator('.m-shell')).toBeVisible()
    const id = await page.evaluate(sessionId => {
      const host = window.krTestHost!
      host.reachAsPhone({ rights: ['session.view', 'files.upload', 'agent.prompt'] })
      const files = host.pairedUploads
      files.keep(sessionId, {
        transfer_id: '8a7b6c50-22bb-4c3d-8e4f-000000000801', environment_id: '3f1a2c40-11aa-4b2c-9d3e-000000000001',
        original_file_name: 'report.pdf', byte_len: '1024', content_digest: 'a'.repeat(43), session_id: sessionId,
        declared_media_type: 'application/pdf', presented_as_image: false, preview: null,
        published_at_ms: '1', expires_at_ms: '4102444800000', submitted: false
      })
      files.refuseNextPrompt()
      const draftId = files.kept(sessionId).draftId
      if (!draftId) throw new Error('Missing fixture draft')
      return draftId
    }, session)
    const state = () => page.evaluate(({ sessionId, draftId }) => {
      const host = window.krTestHost!
      const files = host.pairedUploads
      const saved = files.kept(sessionId)
      return {
        local: saved.draftId, mark: saved.submittedActionId, recorded: files.recorded(draftId),
        ended: files.ended, submissions: host.submissions, queued: host.queuedParams.length,
        sent: host.promptParams.map(({ draft_id, text }) => ({ draft_id, text }))
      }
    }, { sessionId: session, draftId: id })
    await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: 'Sessions', exact: true }).tap()
    await page.locator(`button.pl-row[data-session="${session}"]`).tap()
    await page.getByRole('tab', { name: 'Chat' }).tap()
    const field = page.getByRole('textbox', { name: 'Message this session' })
    const send = page.getByRole('button', { name: 'Send', exact: true })
    const remove = page.getByRole('button', { name: /^Remove report[.]pdf/ })
    const dialog = page.getByRole('dialog', { name: 'Review draft files' })
    // The review is for the host's Clear alone. Remove from phone is its own press, outside the sheet.
    const clear = dialog.getByRole('button', { name: 'Clear draft files' })
    const local = page.getByRole('button', { name: 'Remove from phone' })
    await expect(remove).toBeEnabled()
    await field.fill(note)
    await expect(send).toBeEnabled()
    await send.tap()
    const first = { local: id, mark: null, recorded: true, ended: [], submissions: 1, queued: 0,
      sent: [{ draft_id: id, text: null }] }
    await expect.poll(state).toEqual(first)
    await expect(field).toHaveValue(note)
    await remove.tap()
    await expect(dialog.getByRole('list')).toContainText('report.pdf')
    await expect(clear).toBeVisible()
    await expect(dialog.getByRole('button', { name: 'Remove from phone' })).toHaveCount(0)
    const browserName = test.info().project.name
    const body = dialog.locator('.dialog-body')
    const measure = () => dialog.evaluate(sheet => {
      const element = (selector: string) => {
        const node = sheet.querySelector<HTMLElement>(selector)
        if (!node) throw new Error('Missing review element ' + selector)
        return node
      }
      const pane = element('.dialog-body')
      const clip = pane.getBoundingClientRect()
      const visible = (node: Element, box: DOMRect, inPane: boolean) => {
        if (box.width <= 0 || box.height <= 0 || box.top < -0.5 || box.bottom > innerHeight + 0.5 ||
          box.left < -0.5 || box.right > innerWidth + 0.5) return false
        if (inPane && (box.top < clip.top - 0.5 || box.bottom > clip.bottom + 0.5 ||
          box.left < clip.left - 0.5 || box.right > clip.right + 0.5)) return false
        return [0.15, 0.5, 0.85].every(x => [0.15, 0.5, 0.85].every(y =>
          node.contains(document.elementFromPoint(box.x + box.width * x, box.y + box.height * y))))
      }
      const lines = (selector: string) => {
        const node = element(selector)
        const text = document.createTreeWalker(node, NodeFilter.SHOW_TEXT)
        const rects: DOMRect[] = []
        for (let part = text.nextNode(); part; part = text.nextNode()) {
          const range = document.createRange()
          range.selectNodeContents(part)
          rects.push(...[...range.getClientRects()].filter(rect => rect.width > 0.5))
        }
        return rects.map(rect => visible(node, rect, true))
      }
      const back = element('[data-sheet-close]')
      const option = element('.dialog-body button')
      const notice = sheet.querySelector('.toast-dock > .toast')?.getBoundingClientRect()
      const header = element('.dialog-header').getBoundingClientRect()
      return {
        top: pane.scrollTop, x: clip.x + clip.width / 2, y: clip.bottom - 15, height: clip.height,
        back: visible(back, back.getBoundingClientRect(), false),
        option: visible(option, option.getBoundingClientRect(), true),
        warning: lines('.ms-file-review > p'), name: lines('.ms-file-review bdi'),
        notice: notice ? [notice.top, notice.bottom] : null,
        headerEnd: header.bottom, bodyEnd: clip.bottom
      }
    })
    const picture = (stage: string) => page.screenshot({
      scale: 'device', path: screenshotPath(`local-release-${test.info().project.name}-${surface}-${stage}`)
    })
    await expect(dialog).toHaveAttribute('data-presentation', 'here')
    const initial = await measure()
    console.log('INITIAL8660', JSON.stringify({ browserName, surface, initial }))
    await picture('initial')
    expect(initial.top).toBe(0)
    expect(initial.back).toBe(true)
    expect(initial.warning[0]).toBe(true)
    if (surface === 'android') {
      expect(initial.notice).not.toBeNull()
      expect(initial.notice![0]).toBeGreaterThanOrEqual(initial.headerEnd)
      expect(initial.notice![0]).toBeGreaterThanOrEqual(initial.bodyEnd - 1)
    }
    await dialog.getByRole('button', { name: 'Back to draft' }).tap()
    await expect(dialog).toHaveCount(0)
    await expect(remove).toBeEnabled()
    expect(await state()).toEqual(first)

    await remove.tap()
    await expect(clear).toBeEnabled()
    if (surface === 'android') {
      await expect(dialog).toHaveAttribute('data-presentation', 'here')
      const start = await measure()
      const seen = [...start.warning, ...start.name]
      expect(start.top).toBe(0)
      expect(start.warning.length).toBeGreaterThan(0)
      expect(start.name.length).toBeGreaterThan(0)
      const input = await body.evaluateHandle(node => {
        const trusted: string[] = []
        for (const type of ['touchmove', 'wheel']) {
          node.addEventListener(type, event => {
            if (event.isTrusted) trusted.push(type)
          }, { passive: true })
        }
        return trusted
      })
      const client = browserName === 'chromium' ? await page.context().newCDPSession(page) : null
      let position = start
      // The notice leaves after its time and the sheet may then fit whole and return to the top: the most it scrolled counts.
      let reached = start.top
      let captured = false
      try {
        for (let turn = 0; turn < 12 && !position.option; turn++) {
          const { x, y, height } = position
          expect(height).toBeGreaterThan(80)
          const distance = Math.min(60, height * 0.45)
          if (client) {
            for (let i = 0; i <= 6; i++) {
              await client.send('Input.dispatchTouchEvent', {
                type: i === 0 ? 'touchStart' : 'touchMove',
                touchPoints: [{ x, y: y - i * distance / 6, id: 1 }]
              })
            }
            // Pause with the finger down so momentum cannot skip a line of the explanation.
            await settled(page)
            await client.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] })
          } else {
            await page.mouse.move(x, y)
            await page.mouse.wheel(0, distance)
          }
          await settled(page)
          position = await measure()
          reached = Math.max(reached, position.top)
          console.log('SCROLL8660', JSON.stringify({ browserName, surface, turn, position }))
          expect(position.back).toBe(true)
          const now = [...position.warning, ...position.name]
          expect(now).toHaveLength(seen.length)
          now.forEach((hit, i) => { if (hit) seen[i] = true })
          if (!captured && position.name.every(Boolean)) {
            await picture('filename')
            captured = true
          }
        }
        expect(await input.jsonValue()).toContain(client ? 'touchmove' : 'wheel')
      } finally {
        await input.dispose()
        if (client) await client.detach()
      }
      expect(reached).toBeGreaterThan(start.top)
      expect(seen.every(Boolean)).toBe(true)
      expect(captured).toBe(true)
      expect(position.option).toBe(true)
      expect(await state()).toEqual(first)
      console.log('REACHED8660', JSON.stringify({ browserName, surface, lines: seen.length, top: reached }))
    }
    await expect(clear).toBeEnabled()
    await dialog.getByRole('button', { name: 'Back to draft' }).tap()
    await expect(dialog).toHaveCount(0)
    expect(await state()).toEqual(first)
    await expect(local).toBeEnabled()
    await local.scrollIntoViewIfNeeded()
    await settled(page)
    const size = await local.evaluate(node => {
      const rect = node.getBoundingClientRect()
      return Math.min(rect.width, rect.height)
    })
    expect(size).toBeGreaterThanOrEqual(TARGET[surface] - 0.1)
    const shot = (step: 'option' | 'after') => page.screenshot({
      scale: 'device', path: screenshotPath(`local-release-${test.info().project.name}-${surface}-${step}`)
    })
    await expect(local).toBeInViewport({ ratio: 0.95 })
    await expect(local).toBeEnabled()
    await shot('option')
    await local.tap()
    await expect(page.getByTestId('m-upload')).toHaveCount(0)
    await expect(send).toBeEnabled()
    // Observe the full guard period before the independent text press.
    await page.waitForTimeout(SETTLE_MS)
    await expect(field).not.toBeFocused()
    await expect(field).toHaveValue(note)
    expect(await state()).toEqual({ ...first, local: null })
    await settled(page)
    await expect(field).toBeInViewport()
    await expect(send).toBeInViewport()
    await shot('after')
    await send.tap()
    await expect.poll(state).toEqual({ ...first, local: null, submissions: 2,
      sent: [...first.sent, { draft_id: null, text: note }] })
  })
}
