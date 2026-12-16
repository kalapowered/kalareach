import { expect, test, type Locator, type Page } from './page-errors'
import { screenshotPath } from './evidence'
import { settled } from './keyboard'
import { LARGEST, TARGET, withSystemTextScale } from './phone-sizes'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const NOTE = 'Check this report.'

test.use({ hasTouch: true, deviceScaleFactor: 2, viewport: { width: 320, height: 568 } })

for (const action of ['Send', 'Queue'] as const) {
  for (const retained of [true, false]) {
    const label = `${action} ${retained ? 'retained' : 'retired'}`
    test(`late applied receipt for ${label}`, async ({ page, browserName }) => {
      test.setTimeout(75000)
      const surface = browserName === 'chromium' ? 'android' : 'ios'
      const shot = async (stage: string) => {
        await settled(page)
        await page.screenshot({ path: screenshotPath(`receipt-${browserName}-${label.replace(' ', '-')}-${stage}`) })
      }
      await withSystemTextScale(page, action === 'Send' ? 1 : LARGEST)
      await page.emulateMedia({ reducedMotion: action === 'Queue' ? 'reduce' : 'no-preference' })
      await page.goto(`/harness.html?surface=${surface}`)
      await expect(page.locator('.m-shell')).toBeVisible()
      await page.evaluate(({ session, retained }) => {
        const host = window.krTestHost!
        host.reachAsPhone({ rights: ['session.view', 'agent.prompt', 'files.upload'] })
        host.pairedUploads.keep(session, {
          transfer_id: '8a7b6c50-22bb-4c3d-8e4f-000000000801', environment_id: '3f1a2c40-11aa-4b2c-9d3e-000000000001',
          original_file_name: 'report.pdf', byte_len: '1024', content_digest: 'a'.repeat(43), session_id: session,
          declared_media_type: 'application/pdf', presented_as_image: false, preview: null,
          published_at_ms: '1', expires_at_ms: '4102444800000', submitted: false
        })
        // Fail only the native retirement. Keep the successful receipt unchanged.
        if (retained) host.pairedUploads.settlePrompt = () => undefined
        host.leaveNextSendUnconfirmed()
      }, { session: SESSION, retained })
      await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: 'Sessions', exact: true }).tap()
      await page.locator(`button[data-session="${SESSION}"].pl-row`).tap()
      const field = page.getByRole('textbox', { name: 'Message this session' })
      const send = page.getByRole('button', { name: 'Send', exact: true })
      const check = page.getByRole('button', { name: 'Check draft files' })
      await expect(page.getByTestId('upload-line')).toHaveText('Added to this draft')
      await field.fill(NOTE)
      if (action === 'Send') await send.tap()
      else {
        await page.getByRole('button', { name: 'More ways to send' }).tap()
        await page.getByRole('button', { name: 'Queue', exact: true }).tap()
      }
      const retry = page.getByTestId('composer-send-anyway')
      await expect(retry).toBeEnabled()
      await expect(field).toHaveValue(NOTE)
      const summary = () => page.evaluate((session) => {
        const host = window.krTestHost!
        const saved = host.pairedUploads.kept(session)
        return {
          action: saved.submittedActionId, reads: host.readActions, edits: host.pairedUploads.texts.map(item => item.text),
          submissions: host.submissions, ends: host.pairedUploads.ended, notes: host.drafts.all().map(item => item.text)
        }
      }, SESSION)
      await expect.poll(async () => (await summary()).reads.length).toBeGreaterThan(0)
      const before = await summary()
      expect(before.action).toBeTruthy()
      expect(before.reads[0]).toBe(before.action)
      await retry.scrollIntoViewIfNeeded()
      await shot('unknown')
      await page.evaluate(() => {
        window.krTestHost!.readReceiptsAs('applied')
        document.dispatchEvent(new Event('visibilitychange'))
      })
      await expect(retry).toHaveCount(0, { timeout: 10000 })
      if (retained) {
        await expect(check).toBeEnabled()
        await expect(send).toBeDisabled()
        await expect(field).toHaveValue(NOTE)
        await expect(page.getByTestId('upload-line')).toHaveText('Draft status unknown')
        await check.scrollIntoViewIfNeeded()
      } else {
        await expect(check).toHaveCount(0)
        await expect(field).toHaveValue('')
        await expect(page.getByTestId('m-upload')).toHaveCount(0)
      }
      await shot('applied')
      await expect.poll(async () => (await summary()).notes).toEqual(retained ? [NOTE] : [])
      if (retained) {
        await page.getByRole('button', { name: /^Back to sessions/ }).tap()
        await page.locator(`button[data-session="${SESSION}"].pl-row`).tap()
        await page.getByRole('tab', { name: 'Chat', exact: true }).tap()
        await expect(field).toHaveValue(NOTE)
        await expect(check).toBeEnabled()
        await expect(send).toBeDisabled()
        if (action === 'Queue') await observeDecision(page, 'applied')
        await check.tap()
        const dialog = page.getByRole('dialog', { name: 'Review draft files' })
        await expect(dialog).toContainText('report.pdf')
        await expect(dialog.getByRole('button', { name: 'Clear draft files' })).toBeEnabled()
        await shot('review')
        if (action === 'Queue') await decide(page, browserName, 'applied')
      }
      const result = await summary()
      expect(result).toMatchObject({ action: retained ? before.action : null, edits: [NOTE], submissions: 1, ends: [] })
      expect(result.reads.length).toBeGreaterThan(before.reads.length)
      expect(result.reads.every(id => id === before.action)).toBe(true)
    })
  }
}

type Decision = 'applied' | 'eligible' | 'unavailable' | 'changed'

declare global {
  interface Window {
    decisionProbe: { reads: number; requests: number; conflicts: number }
  }
}

async function point(target: Locator) {
  return target.evaluate(node => {
    const box = node.getBoundingClientRect()
    const x = box.left + box.width / 2
    const y = box.top + box.height / 2
    const hit = [box.top + 4, y, box.bottom - 4].every(v => node.contains(document.elementFromPoint(x, v)))
    return { x, y, hit, size: Math.min(box.width, box.height) }
  })
}

async function touch(button: Locator, target: number) {
  const { x, y, hit, size } = await point(button)
  expect(hit).toBe(true)
  expect(size).toBeGreaterThanOrEqual(target - 0.1)
  await button.page().touchscreen.tap(x, y)
}

// Keep the viewport still. Browser input alone must bring the last file and the decision into reach.
async function reachEnd(dialog: Locator, chromium: boolean, last: string) {
  const page = dialog.page()
  const body = dialog.locator('.dialog-body')
  const name = dialog.getByRole('list').locator('bdi').last()
  const clear = dialog.getByRole('button', { name: 'Clear draft files' })
  await expect(name).toHaveText(last)
  await expect(clear).toBeEnabled()
  await settled(page)
  const start = await body.evaluate(node => {
    const box = node.getBoundingClientRect()
    return { top: node.scrollTop, x: box.x + box.width / 2, y: box.bottom - 24, travel: box.height - 48 }
  })
  expect(start.travel).toBeGreaterThan(80)
  expect((await point(clear)).hit).toBe(false)
  const moves = await body.evaluateHandle(node => {
    const events: string[] = []
    for (const type of ['touchmove', 'wheel']) {
      node.addEventListener(type, event => {
        if (event.isTrusted) events.push(type)
      }, { passive: true })
    }
    return events
  })
  const client = chromium ? await page.context().newCDPSession(page) : null
  const { x, y, travel } = start
  try {
    for (let turn = 0; turn < 10 && !(await point(clear)).hit; turn++) {
      if (client) {
        for (let step = 0; step <= 10; step++) {
          await client.send('Input.dispatchTouchEvent', {
            type: step === 0 ? 'touchStart' : 'touchMove',
            touchPoints: [{ x, y: y - step * travel / 10, id: 1 }]
          })
        }
        await client.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] })
      } else {
        await page.mouse.move(x, y)
        await page.mouse.wheel(0, travel)
      }
      await settled(page)
    }
    expect(await moves.jsonValue()).toContain(chromium ? 'touchmove' : 'wheel')
  } finally {
    await moves.dispose()
    await client?.detach()
  }
  expect(await body.evaluate(node => node.scrollTop)).toBeGreaterThan(start.top)
  await expect(name).toBeInViewport({ ratio: 0.99 })
  expect((await point(clear)).hit).toBe(true)
  return clear
}

async function decide(page: Page, engine: string, decision: Decision) {
  const chromium = engine === 'chromium'
  const target = chromium ? TARGET.android : TARGET.ios
  const field = page.getByRole('textbox', { name: 'Message this session' })
  const check = page.getByRole('button', { name: 'Check draft files' })
  const dialog = page.getByRole('dialog', { name: 'Review draft files' })
  const back = dialog.getByRole('button', { name: 'Back to draft' })
  const files = dialog.getByRole('list').locator('bdi')
  const send = page.getByRole('button', { name: 'Send', exact: true })
  const matching = decision === 'applied'
  const names = matching ? ['report.pdf'] : ['one.pdf', 'two.pdf']
  const probe = () => page.evaluate(() => window.decisionProbe)
  const snapshot = () => page.evaluate(id => {
    const host = window.krTestHost!
    return {
      kept: host.pairedUploads.kept(id), notes: host.drafts.all().map(d => d.text),
      submissions: host.submissions, ended: host.pairedUploads.ended
    }
  }, SESSION)
  const shot = async (step: string) => {
    await page.screenshot({ path: screenshotPath(`receipt-${engine}-${decision}-${step}`) })
  }
  await expect(files).toHaveText(names)
  const before = await snapshot()
  expect(before.submissions).toBe(matching ? 1 : 0)
  const last = matching ? 'report.pdf' : 'two.pdf'
  await reachEnd(dialog, chromium, last)
  await shot('back')
  await touch(back, target)
  await expect(dialog).toHaveCount(0)
  await expect(field).toHaveValue(NOTE)
  await expect(check).toBeEnabled()
  await expect(send).toBeDisabled()
  expect(await snapshot()).toEqual(before)
  expect(await probe()).toEqual({ reads: 1, requests: 0, conflicts: 0 })
  await check.tap()
  if (decision === 'unavailable') {
    const warning = page.locator('.toast .toast-text')
    await expect(warning).toBeVisible()
    await expect(warning).toHaveText('Could not check the draft files.')
    await expect(dialog).toHaveCount(0)
    expect(await probe()).toEqual({ reads: 2, requests: 0, conflicts: 0 })
  } else {
    await expect(files).toHaveText(names)
    const clear = await reachEnd(dialog, chromium, last)
    expect(await probe()).toEqual({ reads: 2, requests: 0, conflicts: 0 })
    await shot('clear')
    await touch(clear, target)
    if (decision === 'eligible') {
      await expect(dialog).toHaveCount(0)
      await expect(page.getByTestId('m-upload')).toHaveCount(0)
      await expect(send).toBeEnabled()
      await expect(field).toHaveValue(NOTE)
      expect(await probe()).toEqual({ reads: 2, requests: 1, conflicts: 0 })
      expect(await snapshot()).toMatchObject({ kept: { made: false }, submissions: 0, ended: [SESSION] })
      return
    }
    await expect.poll(probe).toEqual({ reads: 3, requests: 1, conflicts: 1 })
    if (matching) {
      const warning = page.locator('.toast .toast-text')
      const words = 'Clear failed. The files are still on this draft.'
      await expect(warning).toHaveText(words)
      await expect(warning).toBeVisible()
      await expect(dialog).toHaveCount(0)
      await settled(page)
      const spoken = page.locator('[data-announcements][aria-live="polite"] p', { hasText: words })
      await expect(spoken).toHaveCount(1, { timeout: 2000 })
      await expect(spoken).toHaveText(words)
      expect(await spoken.evaluate(node => node.closest('[aria-hidden="true"], [inert], [role="dialog"]') === null)).toBe(true)
      await expect(warning).toBeInViewport({ ratio: 0.99 })
      expect(await warning.evaluate(node => {
        const r = node.getBoundingClientRect()
        const toast = node.closest('.toast')
        return {
          horizontal: node.scrollWidth <= node.clientWidth + 1,
          vertical: node.scrollHeight <= node.clientHeight + 1,
          visible: toast !== null && Number(getComputedStyle(toast).opacity) > 0.95 &&
            node.contains(document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2))
        }
      })).toEqual({ horizontal: true, vertical: true, visible: true })
      await shot('refused')
      await page.locator('.toast').getByRole('button', { name: 'Dismiss' }).tap()
      await expect(warning).toHaveCount(0)
    } else {
      await expect(files).toHaveText([...names].reverse())
      await reachEnd(dialog, chromium, 'one.pdf')
      await shot('refused')
      await touch(back, target)
      await expect(dialog).toHaveCount(0)
    }
    expect(await probe()).toEqual({ reads: 3, requests: 1, conflicts: 1 })
  }
  await expect(field).toHaveValue(NOTE)
  await expect(check).toBeEnabled()
  await expect(send).toBeDisabled()
  await expect(page.getByTestId('m-upload')).toHaveCount(names.length)
  expect(await snapshot()).toEqual(before)
  if (matching) {
    const newer = 'Keep this note.'
    await expect(field).toBeEditable()
    await field.tap()
    await field.fill(newer)
    await expect(field).toHaveValue(newer)
    await expect.poll(async () => (await snapshot()).notes).toContain(newer)
    await expect(send).toBeDisabled()
    const after = await snapshot()
    expect(after.kept).toEqual(before.kept)
    expect(after.ended).toEqual([])
    expect(after.submissions).toBe(1)
    expect(await probe()).toEqual({ reads: 3, requests: 1, conflicts: 1 })
    await field.scrollIntoViewIfNeeded()
    await settled(page)
    await shot('edited')
  }
}

async function observeDecision(page: Page, decision: Decision) {
  await page.evaluate(({ decision, session }) => {
    const saved = window.krTestHost!.pairedUploads
    const observed = window.decisionProbe = { reads: 0, requests: 0, conflicts: 0 }
    const kept = saved.kept.bind(saved)
    const review = saved.review.bind(saved)
    const end = saved.end.bind(saved)
    const applied = decision === 'applied'
    if (!applied) {
      for (const [i, name] of ['one.pdf', 'two.pdf'].entries()) {
        saved.keep(session, {
          transfer_id: `8a7b6c50-22bb-4c3d-8e4f-00000000080${String(i)}`, environment_id: '3f1a2c40-11aa-4b2c-9d3e-000000000001',
          original_file_name: name, byte_len: '1024', content_digest: 'a'.repeat(43), session_id: session,
          declared_media_type: 'application/pdf', presented_as_image: false, preview: null,
          published_at_ms: '1', expires_at_ms: '4102444800000', submitted: false
        })
      }
      // Only the phone lost the revision. The host still has the original, unsent draft.
      saved.kept = id => ({ ...kept(id), revision: null })
    }
    const local = saved.kept(session)
    const ids = (local.attachments as { handle: { transfer_id: string } }[]).map(row => row.handle.transfer_id)
    const same = (actual: readonly string[]) => actual.length === ids.length && actual.every((id, i) => id === ids[i])
    // Unsent files are staged before the session opens. Capture its actual first review.
    let original: ReturnType<typeof review> | undefined
    let visit: number | undefined
    saved.review = (id, expected, opening) => {
      observed.reads++
      visit ??= opening
      if (!opening || visit !== opening) throw new Error('The review changed openings')
      original ??= review(session, { draftId: local.draftId!, revision: local.revision, transferIds: ids }, opening)
      if (id !== session || expected.draftId !== original.draftId || !same(expected.transferIds) ||
        expected.revision !== (observed.requests ? original.revision : local.revision)) throw new Error('Unexpected review')
      if (decision === 'unavailable' && observed.reads === 2) throw new Error('The draft cannot be read')
      if (decision === 'changed' && observed.requests) {
        return { ...original, revision: String(BigInt(original.revision) + 1n), attachments: [...original.attachments].reverse() }
      }
      return original
    }
    saved.end = (id, expected, opening, nextAction, localRelease) => {
      observed.requests++
      if (!original || opening !== visit || localRelease !== undefined || id !== session || observed.reads !== 2 || expected.draftId !== original.draftId ||
        expected.revision !== original.revision || !same(expected.transferIds)) throw new Error('Unreviewed Clear')
      // The transfer store refuses both sent prompts and changed lists. Native code asks for a new review.
      if (applied || decision === 'changed') {
        saved.refuseNextEnd({ code: 'DRAFT_CONFLICT', message: 'The files changed. Check the draft and try again.' })
      } else if (decision !== 'eligible') throw new Error('Clear without a current list')
      const device = saved.kept.bind(saved)
      saved.kept = kept
      try {
        end(id, expected, opening, nextAction, localRelease)
      } catch (error) {
        if (error && typeof error === 'object' && 'code' in error && error.code === 'DRAFT_CONFLICT') observed.conflicts++
        throw error
      } finally {
        saved.kept = device
      }
    }
  }, { session: SESSION, decision })
}

for (const decision of ['eligible', 'unavailable', 'changed'] as const) {
  test(`second review of an unsent draft when ${decision}`, async ({ page, browserName }) => {
    test.setTimeout(75000)
    const surface = browserName === 'chromium' ? 'android' : 'ios'
    await withSystemTextScale(page, LARGEST)
    await page.emulateMedia({ reducedMotion: decision === 'eligible' ? 'no-preference' : 'reduce' })
    await page.goto(`/harness.html?surface=${surface}`)
    await expect(page.locator('.m-shell')).toBeVisible()
    await page.evaluate(() => window.krTestHost!.reachAsPhone({ rights: ['session.view', 'agent.prompt', 'files.upload'] }))
    await observeDecision(page, decision)
    await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: 'Sessions', exact: true }).tap()
    await page.locator(`button[data-session="${SESSION}"].pl-row`).tap()
    await page.getByRole('textbox', { name: 'Message this session' }).fill(NOTE)
    await expect.poll(() => page.evaluate(() => window.krTestHost!.drafts.all().map(d => d.text))).toEqual([NOTE])
    await page.getByRole('button', { name: 'Check draft files' }).tap()
    await decide(page, browserName, decision)
  })
}
