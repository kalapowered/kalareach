import { expect, test, type Locator, type Page } from './page-errors'
import { androidWindow, expectCaretInView, keyboard, settled } from './keyboard'
import { LARGEST, TARGET, withSystemTextScale } from './phone-sizes'
import { overrunning } from './layout'
import { screenshotPath } from './evidence'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const NOTE = 'Keep the note.'
type Surface = keyof typeof TARGET

declare global {
  interface Window {
    reviewProbe: { reads: number; clears: number; expired: boolean }
  }
}

async function open(page: Page, surface: Surface, empty: boolean) {
  await page.goto(`/harness.html?surface=${surface}`)
  await expect(page.locator('.m-shell')).toBeVisible()
  await page.evaluate(({ session, empty }) => {
    const host = window.krTestHost!
    host.reachAsPhone({ host: 'Studio Mac', rights: ['session.view', 'agent.prompt', 'files.upload'] })
    const saved = host.pairedUploads
    const probe = window.reviewProbe = { reads: 0, clears: 0, expired: false }
    const handles = ['one.pdf', 'quarterly-report-final-version-two.pdf', 'later.pdf'].map((name, i) => ({
      transfer_id: `8a7b6c50-22bb-4c3d-8e4f-00000000080${String(i)}`,
      environment_id: '3f1a2c40-11aa-4b2c-9d3e-000000000001', session_id: session,
      original_file_name: name, byte_len: String(32 + i), content_digest: 'a'.repeat(43),
      declared_media_type: 'application/pdf', presented_as_image: false, preview: null,
      published_at_ms: '1', expires_at_ms: '2', submitted: false
    }))
    for (const handle of handles.slice(0, 2)) saved.keep(session, handle)
    if (empty) saved.kept(session).attachments.length = 0
    const kept = saved.kept.bind(saved)
    const original = kept(session)
    const draftId = original.draftId
    if (!draftId) throw new Error('No draft')
    const local = empty ? [] : handles.slice(0, 2).map(h => h.transfer_id)
    const current = empty ? handles.slice(2) : [handles[1], handles[0], handles[2]]
    let pending = true
    saved.kept = (id) => {
      const view = kept(id)
      return view.made ? { ...view, revision: pending ? original.revision : null, discardPending: pending, discardUnknown: !pending } : view
    }
    saved.review = (id, expected) => {
      probe.reads++
      if (id !== session || expected.draftId !== draftId || expected.revision !== (pending ? original.revision : null) ||
        JSON.stringify(local) !== JSON.stringify(expected.transferIds)) throw new Error('Wrong saved files')
      if (!probe.expired) throw new Error('Still pending')
      pending = false
      return { draftId, revision: '9007199254740995', attachments: current.map(handle => ({ handle })) }
    }
    saved.end = (id, expected) => {
      probe.clears++
      if (pending || id !== session || expected.draftId !== draftId || expected.revision !== '9007199254740995' ||
        JSON.stringify(current.map(h => h.transfer_id)) !== JSON.stringify(expected.transferIds)) throw new Error('Wrong review')
      saved.sent(id)
    }
  }, { session: SESSION, empty })
  await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: 'Sessions', exact: true }).tap()
  await page.locator(`button.pl-row[data-session="${SESSION}"]`).tap()
}

async function inReach(button: Locator, target: number) {
  await button.scrollIntoViewIfNeeded()
  await settled(button.page())
  const result = await button.evaluate((node) => {
    const r = node.getBoundingClientRect()
    const hit = (y: number) => node.contains(document.elementFromPoint(r.x + r.width / 2, y))
    return { size: Math.min(r.width, r.height), visible: hit(r.top + 4) && hit(r.bottom - 4) && hit(r.top + r.height / 2) }
  })
  expect(result.size).toBeGreaterThanOrEqual(target - 0.1)
  expect(result.visible).toBe(true)
}

test.use({ hasTouch: true, deviceScaleFactor: 2 })
for (const surface of ['ios', 'android'] as const) {
  for (const empty of [false, true]) {
    for (const large of [false, true]) {
      const key = `${surface}-${empty ? 'empty' : 'files'}-${large ? 'large' : 'default'}`
      test(`review pending files on ${key}`, async ({ page }) => {
        const shot = async (name: string) => {
          await settled(page)
          await page.screenshot({ path: screenshotPath(`draft-check-${test.info().project.name}-${key}-${name}`) })
        }
        await page.setViewportSize({ width: 320, height: 568 })
        await withSystemTextScale(page, large ? LARGEST : 1)
        await page.emulateMedia({ reducedMotion: large ? 'reduce' : 'no-preference', colorScheme: empty ? 'dark' : 'light' })
        await open(page, surface, empty)
        const field = page.getByLabel('Message this session')
        const check = page.getByRole('button', { name: 'Check draft files' })
        const send = page.getByRole('button', { name: 'Send', exact: true })
        const view = page.getByRole('dialog', { name: 'Review draft files' })
        const probe = () => page.evaluate(() => window.reviewProbe)
        await expect(check).toHaveCount(1)
        await expect(page.getByText('Clear is pending.', { exact: true })).toBeVisible()
        await expect(page.getByTestId('m-upload')).toHaveCount(empty ? 0 : 2)
        await expect(page.getByRole('button', { name: /^Remove \S+[.]pdf|^Clear draft/ })).toHaveCount(0)
        // A pending Clear leaves the way off the phone open: it waits for no host answer.
        await expect(page.getByRole('button', { name: 'Remove from phone' })).toBeEnabled()
        await expect(page.getByRole('button', { name: 'Attach a photo or file' })).toBeDisabled()
        await field.fill(NOTE)
        await expect(send).toBeDisabled()
        if (surface === 'ios') await keyboard(page, 188)
        else await androidWindow(page, 380, true)
        await expectCaretInView(field, surface === 'ios' ? 188 : 0)
        await shot('keyboard')
        if (surface === 'ios') await keyboard(page, 0)
        else await androidWindow(page, 568, false)
        await field.blur()
        await settled(page)
        await inReach(check, TARGET[surface])
        expect(await overrunning(page, '.ms-reason-line')).toEqual([])
        await shot('pending')
        await check.tap()
        await expect(page.locator('.toast .toast-text')).toHaveText('Could not confirm Clear. Check again later.')
        await expect(check).toBeEnabled()
        await expect(view).toHaveCount(0)
        await expect(field).toHaveValue(NOTE)
        await expect.poll(probe).toEqual({ reads: 1, clears: 0, expired: false })
        await page.evaluate(() => {
          window.reviewProbe.expired = true
          document.dispatchEvent(new Event('visibilitychange'))
        })
        await expect(page.locator('.toast')).toHaveCount(0, { timeout: 13_000 })
        expect(await probe()).toEqual({ reads: 1, clears: 0, expired: true })
        await check.tap()
        await expect(view).toBeVisible()
        const names = view.getByRole('list').locator('bdi')
        await expect(names).toHaveText(empty ? ['later.pdf'] : ['quarterly-report-final-version-two.pdf', 'one.pdf', 'later.pdf'])
        await shot('review')
        await view.getByRole('button', { name: 'Back to draft' }).tap()
        await expect(view).toHaveCount(0)
        await expect(field).toHaveValue(NOTE)
        await expect(send).toBeDisabled()
        await expect(page.getByText('An earlier Clear is unconfirmed.', { exact: true })).toBeVisible()
        await inReach(check, TARGET[surface])
        await shot('changed')
        expect(await probe()).toEqual({ reads: 2, clears: 0, expired: true })
        await check.tap()
        const clear = view.getByRole('button', { name: 'Clear draft files' })
        await expect(clear).toBeEnabled()
        await inReach(clear, TARGET[surface])
        await shot('decision')
        expect(await probe()).toEqual({ reads: 3, clears: 0, expired: true })
        await clear.tap()
        await expect(view).toHaveCount(0)
        await expect(check).toHaveCount(0)
        await expect(send).toBeEnabled()
        await expect(field).toHaveValue(NOTE)
        await expect(page.getByTestId('m-upload')).toHaveCount(0)
        expect(await probe()).toEqual({ reads: 3, clears: 1, expired: true })
        expect(await page.evaluate(() => window.krTestHost!.submissions)).toBe(0)
        await shot('after')
      })
    }
  }
}
