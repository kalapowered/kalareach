import { expect, test } from './page-errors'
import { settled } from './keyboard'
import { screenshotPath } from './evidence'
import { TARGET, withSystemTextScale } from './phone-sizes'
import { SETTLE_MS } from '../src/mobile/session/settle'
const session = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const note = 'Keep this note.'
const refusalLine = 'The file prompt failed. To send text only, tap Remove. If offered, choose Remove from phone.'

test.use({ hasTouch: true, deviceScaleFactor: 2 })

for (const surface of ['ios', 'android'] as const) for (const action of ['Send', 'Queue', 'channel Queue'] as const) {
  test('file recovery after a rejected ' + action + ' keeps the recorded draft after phone removal on ' + surface, async ({ page, browserName }) => {
    const channel = action === 'channel Queue'
    await page.setViewportSize({ width: 320, height: 568 })
    await withSystemTextScale(page, surface === 'ios' ? 1 : 2)
    await page.emulateMedia({ reducedMotion: surface === 'android' ? 'reduce' : 'no-preference' })
    await page.goto(`/harness.html?surface=${surface}`)
    await expect(page.locator('.m-shell')).toBeVisible()
    const id = await page.evaluate(({ sessionId, channel }) => {
      const host = window.krTestHost!
      host.reachAsPhone({ rights: ['session.view', 'files.upload', 'agent.prompt'] })
      const files = host.pairedUploads
      files.keep(sessionId, {
        transfer_id: '8a7b6c50-22bb-4c3d-8e4f-000000000801', environment_id: '3f1a2c40-11aa-4b2c-9d3e-000000000001',
        original_file_name: 'report.pdf', byte_len: '1024', content_digest: 'a'.repeat(43), session_id: sessionId,
        declared_media_type: 'application/pdf', presented_as_image: false, preview: null,
        published_at_ms: '1', expires_at_ms: '4102444800000', submitted: false
      })
      if (channel) {
        for (const name of ['agent.prompt', 'agent.cancel', 'agent.steer']) host.records.withoutCapability(sessionId, name)
        host.records.setCapability(sessionId, 'agent.prompt.queue', 'qualified_available')
        files.rejectNextChannelDraft()
      } else files.rejectNextFilePrompt()
      const draftId = files.kept(sessionId).draftId
      if (!draftId) throw new Error('Missing fixture draft')
      return draftId
    }, { sessionId: session, channel })
    const state = () => page.evaluate(({ sessionId, draftId }) => {
      const host = window.krTestHost!
      const files = host.pairedUploads
      const saved = files.kept(sessionId)
      return {
        retained: files.rejectedDraft(), steps: files.rejectionSteps, reads: host.readActions,
        press: saved.submittedLocalId, pending: saved.discardPending, unknown: saved.discardUnknown,
        local: saved.draftId, mark: saved.submittedActionId, recorded: files.recorded(draftId),
        ended: files.ended, submissions: host.submissions, queued: host.queuedParams.map(({ draft_id, text }) => ({ draft_id, text })),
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
    const local = page.getByRole('button', { name: 'Remove from phone' })
    await expect(remove).toBeEnabled()
    await field.fill(note)
    const queueText = async () => {
      const queue = page.getByRole('button', { name: 'Queue', exact: true })
      if (!await queue.isVisible()) await page.getByRole('button', { name: 'More ways to send' }).tap()
      await expect(queue).toBeEnabled()
      await page.waitForTimeout(SETTLE_MS)
      await queue.tap()
    }
    if (!channel) await expect(send).toBeEnabled()
    if (action === 'Send') await send.tap()
    else await queueText()
    await expect(page.getByTestId('send-state')).toHaveAttribute('data-state', 'refused')
    const toast = page.locator('.toast:not([data-leaving])')
    const words = toast.locator('.toast-text')
    const advice = channel ? 'Queue accepts text only. Tap Remove. If offered, choose Remove from phone.' : refusalLine
    await expect(words).toHaveText(advice)
    await expect(words).not.toContainText('Update this app')
    await expect(words).toBeVisible()
    const reason = page.locator('.m-own-reason')
    await expect(reason).toHaveText('The computer may still have a record of these files.')
    await expect(reason).not.toContainText('Update this app')
    await expect(reason).not.toHaveText(advice)
    await settled(page)
    const measure = () => words.evaluate(node => {
      const text = node.firstChild
      if (!(text instanceof Text) || !text.data.includes('Remove from phone')) throw new Error('Missing conditional removal advice')
      const box = node.getBoundingClientRect()
      const range = document.createRange()
      const chars: number[] = []
      const offset = text.data.indexOf('Remove from phone')
      for (let i = offset; i < text.length; i++) {
        if (text.data[i] === ' ') continue
        range.setStart(text, i)
        range.setEnd(text, i + 1)
        const r = range.getBoundingClientRect()
        const centre = r.top + r.height / 2
        if (r.width > 0 && r.height > 0 && r.left >= Math.max(0, box.left) - 1 &&
          r.right <= Math.min(innerWidth, box.right) + 1 && centre >= Math.max(0, box.top) &&
          centre <= Math.min(innerHeight, box.bottom)) chars.push(i)
      }
      return {
        first: chars[0] ?? null, last: chars.at(-1) ?? null, visible: chars.length,
        total: text.data.slice(offset).replaceAll(' ', '').length,
        height: node.clientHeight, content: node.scrollHeight, top: node.scrollTop,
        overflow: getComputedStyle(node).overflowY, focusable: node.tabIndex === 0
      }
    })
    const initial = await measure()
    let end = initial
    if (initial.content > initial.height && initial.focusable) {
      await words.press('End')
      await settled(page)
      end = await measure()
    }
    if (channel) {
      expect(end.visible).toBe(end.total)
      await page.screenshot({ path: screenshotPath('channel-file-' + browserName + '-' + surface) })
    }
    console.log('REJECT8660', JSON.stringify({ engine: test.info().project.name, surface, action, initial, end }))
    await toast.getByRole('button', { name: 'Dismiss' }).tap()
    await expect(toast).toHaveCount(0)
    await settled(page)
    await expect(page.getByTestId('composer-send-anyway')).toHaveCount(0)
    await expect(page.getByRole('button', { name: 'Check again' })).toHaveCount(0)
    const recorded = (await state()).retained
    expect(recorded).toEqual({ draftId: id, text: note, revision: expect.stringMatching(/^[1-9][0-9]*$/),
      transferIds: ['8a7b6c50-22bb-4c3d-8e4f-000000000801'] })
    const request = { draft_id: id, text: null }
    const first = {
      local: id, mark: null, press: null, pending: false, unknown: false,
      retained: recorded, steps: ['record'], reads: [], recorded: true, ended: [], submissions: 1,
      sent: action === 'Send' ? [request] : [], queued: action !== 'Send' ? [request] : []
    }
    await expect.poll(state).toEqual(first)
    await expect(field).toHaveValue(note)
    await expect(remove).toBeEnabled()
    await remove.tap()
    await expect(dialog.getByRole('list')).toContainText('report.pdf')
    // The review is for the host's Clear alone: the way off the phone is a separate press.
    await expect(dialog.getByRole('button', { name: 'Clear draft files' })).toBeEnabled()
    await expect(dialog.getByRole('button', { name: 'Remove from phone' })).toHaveCount(0)
    expect(await state()).toEqual({ ...first, steps: ['record', 'discard', 'review'] })
    await dialog.getByRole('button', { name: 'Back to draft' }).tap()
    await expect(dialog).toHaveCount(0)
    await expect(local).toBeEnabled()
    await local.scrollIntoViewIfNeeded()
    await settled(page)
    await expect(local).toBeInViewport({ ratio: 0.95 })
    const size = await local.evaluate(node => {
      const rect = node.getBoundingClientRect()
      return Math.min(rect.width, rect.height)
    })
    expect(size).toBeGreaterThanOrEqual(TARGET[surface] - 0.1)
    await local.tap()
    await expect(dialog).toHaveCount(0)
    await expect(page.getByTestId('m-upload')).toHaveCount(0)
    if (!channel) await expect(send).toBeEnabled()
    await page.waitForTimeout(SETTLE_MS)
    await expect(field).not.toBeFocused()
    await expect(field).toHaveValue(note)
    const removed = { ...first, local: null, steps: ['record', 'discard', 'review', 'remove'] }
    expect(await state()).toEqual(removed)
    await settled(page)
    await expect(field).toBeInViewport()
    if (channel) {
      await page.evaluate(() => { window.krTestHost!.leaveNextSendUnconfirmed() })
      await queueText()
      const queued = [request, { draft_id: null, text: note }]
      await expect.poll(state).toMatchObject({ ...removed, submissions: 2, queued, reads: expect.any(Array) })
      await settled(page)
      expect(await state()).toMatchObject({ ...removed, submissions: 2, queued, reads: expect.any(Array) })
      return
    }
    await expect(send).toBeInViewport()
    await send.tap()
    await expect.poll(state).toEqual({ ...removed, submissions: 2,
      sent: [...first.sent, { draft_id: null, text: note }] })
    await expect(page.getByTestId('send-state')).toHaveAttribute('data-state', 'applied')
    expect(await state()).toEqual({ ...removed, submissions: 2, sent: [...first.sent, { draft_id: null, text: note }] })
  })
}
