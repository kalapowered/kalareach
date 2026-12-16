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
    const local = dialog.getByRole('button', { name: 'Remove from phone' })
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
    await expect(local).toBeVisible()
    await expect(dialog).toContainText('The computer keeps its record of these files.')
    await expect(dialog.getByRole('button', { name: 'Clear draft files' })).toHaveCount(0)
    await dialog.getByRole('button', { name: 'Back to draft' }).tap()
    await expect(dialog).toHaveCount(0)
    await expect(remove).toBeEnabled()
    expect(await state()).toEqual(first)

    await remove.tap()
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
    await expect(dialog).toHaveCount(0)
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
