import { expect, test, type Page } from './page-errors'
import { screenshotPath } from './evidence'
import { LARGEST, withSystemTextScale } from './phone-sizes'
import { settled } from './keyboard'
import { SUBMISSIONS_KEY } from '../src/mobile/model/store'
import { DISCARD_PENDING } from '../src/model/transfer-words'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const NOTE = 'Check this report.'
const UNKNOWN = 'The earlier prompt is unconfirmed. Sending again could run it twice.'
const PENDING = 'The host is still processing the earlier prompt.'
const FILE = {
  transfer_id: '8a7b6c50-22bb-4c3d-8e4f-000000000801', environment_id: '3f1a2c40-11aa-4b2c-9d3e-000000000001',
  original_file_name: 'report.pdf', byte_len: '1024', content_digest: 'a'.repeat(43), session_id: SESSION,
  declared_media_type: 'application/pdf', presented_as_image: false, preview: null,
  published_at_ms: '1', expires_at_ms: '4102444800000', submitted: false
}

test.use({ hasTouch: true, deviceScaleFactor: 2, viewport: { width: 320, height: 568 } })

async function visit(page: Page) {
  await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: 'Sessions', exact: true }).tap()
  await page.locator(`button[data-session="${SESSION}"].pl-row`).tap()
}

async function setup(page: Page, engine: string, large: boolean) {
  await withSystemTextScale(page, large ? LARGEST : 1)
  await page.emulateMedia({ reducedMotion: large ? 'reduce' : 'no-preference' })
  await page.goto(`/harness.html?surface=${engine === 'chromium' ? 'android' : 'ios'}&restart-phone`)
  await expect(page.locator('.m-shell')).toBeVisible()
  await page.evaluate(({ session, file }) => {
    const host = window.krTestHost!
    host.reachAsPhone({ rights: ['session.view', 'agent.prompt', 'files.upload'] })
    host.pairedUploads.keep(session, file)
  }, { session: SESSION, file: FILE })
}

for (const scenario of ['pending', 'explicit', 'legacy'] as const) {
  test(`recovers a paired submission in a new provider after ${scenario}`, async ({ page, browserName }) => {
    test.setTimeout(60000)
    await setup(page, browserName, scenario !== 'explicit')
    const shot = async (state: string) => {
      await settled(page)
      await page.screenshot({ path: screenshotPath(`restored-${browserName}-${scenario}-${state}`) })
    }
    const field = page.getByRole('textbox', { name: 'Message this session' })
    const send = page.getByRole('button', { name: 'Send', exact: true })
    const check = page.getByRole('button', { name: 'Check again', exact: true })
    const later = page.getByTestId('composer-send-anyway')
    const summary = () => page.evaluate(session => {
      const host = window.krTestHost!
      return { submissions: host.submissions, reads: [...host.readActions], ends: host.pairedUploads.ended,
        marker: host.pairedUploads.kept(session).submittedActionId,
        notes: host.drafts.all().map(d => d.text) }
    }, SESSION)
    await page.evaluate(() => window.krTestHost!.leaveNextSendUnconfirmed())
    await visit(page)
    await expect(page.getByTestId('upload-line')).toHaveText('Added to this draft')
    await field.fill(NOTE)
    await send.tap()
    await expect(later).toBeEnabled()
    await expect.poll(async () => (await summary()).reads.length).toBeGreaterThan(0)
    await expect.poll(async () => (await summary()).notes).toEqual([NOTE])
    const before = await summary()
    if (!before.marker) throw new Error('Missing action')
    const host = await page.evaluateHandle(() => window.krTestHost!)
    const restart = await page.evaluate(({ key, scenario, id, file, session }) => {
      const root = document.querySelector('.m-shell')!
      const original = window.krTestHost!
      const old = original.standings.tokenOf(session)
      if (!old) throw new Error('No initial opening')
      const record = JSON.parse(localStorage.getItem(key) ?? 'null') as {
        value: { actionId: string; pairedDraft?: object }[]
      }
      const row = record.value.find(item => item.actionId === id)
      if (!row?.pairedDraft) throw new Error('No recorded draft')
      let left = false
      let beforeOpening = -1
      let unmounted = false
      let empty = false
      window.krTestRestart!(() => {
        unmounted = !root.isConnected && !document.querySelector('.m-shell')
        left = !original.standings.tokenOf(session) && original.standings.leaves.some(
          visit => visit.sessionId === session && visit.opening === old
        )
        beforeOpening = original.readActions.length
        if (!left || !unmounted) throw new Error('The original opening is still live')
        if (scenario === 'legacy') {
          delete row.pairedDraft
          localStorage.setItem(key, JSON.stringify(record))
          original.pairedUploads.keep(session, {
            ...file, transfer_id: '8a7b6c50-22bb-4c3d-8e4f-000000000802', original_file_name: 'later.pdf'
          })
          original.pairedUploads.setText(session, 'Check this report.')
          original.readReceiptsAs('applied')
        } else {
          localStorage.removeItem(key)
          empty = localStorage.getItem(key) === null
          if (scenario === 'pending') original.readReceiptsAs('accepted')
        }
      })
      return { old, beforeOpening, unmounted, left, empty, same: original === window.krTestHost }
    }, { key: SUBMISSIONS_KEY, scenario, id: before.marker, file: FILE, session: SESSION })
    expect(restart).toMatchObject({ left: true, unmounted: true, empty: scenario !== 'legacy', same: true })
    expect(restart.beforeOpening).toBeGreaterThanOrEqual(before.reads.length)
    await expect(page.locator('.m-shell')).toBeVisible()
    await visit(page)
    await expect.poll(async () => (await summary()).reads.length).toBeGreaterThan(restart.beforeOpening)
    const current = await page.evaluate(session => window.krTestHost!.standings.tokenOf(session), SESSION)
    expect(current).toBeTruthy()
    expect(current).not.toBe(restart.old)
    expect(await host.evaluate(original => original === window.krTestHost)).toBe(true)
    await host.dispose()
    const first = await summary()
    expect(first.reads[restart.beforeOpening]).toBe(before.marker)
    if (scenario !== 'legacy') {
      const rows = await page.evaluate(key => (JSON.parse(localStorage.getItem(key) ?? 'null') as {
        value: unknown[]
      } | null)?.value ?? [], SUBMISSIONS_KEY)
      expect(rows).toEqual([])
    }
    expect(first.reads.every(id => id === before.marker)).toBe(true)
    expect(first.submissions).toBe(1)
    expect(first.ends).toEqual([])
    await expect(field).toHaveValue(NOTE)
    await expect(send).toBeDisabled()
    if (scenario === 'legacy') {
      const inspect = page.getByRole('button', { name: 'Check draft files' })
      await expect(inspect).toBeEnabled()
      await expect(page.getByTestId('m-upload')).toHaveCount(2)
      await inspect.scrollIntoViewIfNeeded()
      await shot('review')
      expect(first.notes).toEqual([NOTE])
      return
    }
    const words = scenario === 'pending' ? PENDING : UNKNOWN
    const warning = page.getByRole('status').filter({ hasText: words })
    await expect(warning).toHaveText(words)
    await warning.locator('..').scrollIntoViewIfNeeded()
    await expect(check).toBeEnabled()
    await shot('warning')
    await expect(warning).toBeInViewport({ ratio: 0.99, timeout: 2000 })
    await expect(check).toBeInViewport({ ratio: 0.99, timeout: 2000 })
    expect(await check.evaluate(button => {
      const r = button.getBoundingClientRect()
      return [r.top + 3, r.y + r.height / 2, r.bottom - 3].every(y =>
        button.contains(document.elementFromPoint(r.x + r.width / 2, y)))
    })).toBe(true)
    if (scenario === 'pending') {
      await expect(later).toHaveCount(0)
      await field.fill('A newer note.')
      await page.evaluate(() => window.krTestHost!.readReceiptsAs('applied'))
      await check.tap()
      await expect(page.getByTestId('m-upload')).toHaveCount(0)
      await expect(field).toHaveValue('A newer note.')
      await expect.poll(async () => (await summary()).notes).toEqual(['A newer note.'])
      expect(await summary()).toMatchObject({ submissions: 1, marker: null, ends: [] })
    } else {
      await expect(later).toBeEnabled()
      await page.evaluate(() => window.krTestHost!.leaveNextSendUnconfirmed())
      await later.tap()
      await expect.poll(async () => (await summary()).submissions).toBe(2)
      const second = await summary()
      expect(second.marker).toBeTruthy()
      expect(second.marker).not.toBe(before.marker)
      expect(second.reads.filter(id => id === before.marker).length).toBeGreaterThan(first.reads.length)
      expect(second.ends).toEqual([])
    }
    await shot('after')
  })
}

test('guides a pending Clear to a new connection and keeps read failures separate', async ({ page, browserName }) => {
  await setup(page, browserName, false)
  await page.evaluate(pending => {
    const files = window.krTestHost!.pairedUploads
    const kept = files.kept.bind(files)
    files.kept = session => ({ ...kept(session), discardPending: true })
    let first = true
    files.review = () => {
      if (!first) throw new Error('Read unavailable')
      first = false
      throw Object.assign(new Error(pending), { code: 'OUTCOME_UNKNOWN', retry: 'outcome_unknown' })
    }
  }, DISCARD_PENDING)
  await visit(page)
  const field = page.getByRole('textbox', { name: 'Message this session' })
  const check = page.getByRole('button', { name: 'Check draft files' })
  const warning = page.locator('.toast .toast-text')
  await field.fill(NOTE)
  await check.tap()
  await expect(warning).toHaveText('Clear is unconfirmed. Reconnect to the computer and check again.')
  await settled(page)
  await page.screenshot({ path: screenshotPath(`restored-${browserName}-reconnect`) })
  await page.locator('.toast').getByRole('button', { name: 'Dismiss' }).tap()
  await expect(warning).toHaveCount(0)
  await check.tap()
  await expect(warning).toHaveText('Could not confirm Clear. Check again later.')
  await expect(page.getByRole('button', { name: 'Send', exact: true })).toBeDisabled()
  await expect(field).toHaveValue(NOTE)
  await expect(page.getByTestId('m-upload')).toHaveCount(1)
  expect(await page.evaluate(() => ({
    submissions: window.krTestHost!.submissions,
    ends: window.krTestHost!.pairedUploads.ended
  }))).toEqual({ submissions: 0, ends: [] })
})
