import { platform } from 'node:os'

import { expect, test, type Locator, type Page } from './page-errors'
import { screenshotPath } from './evidence'
import { androidWindow, caretLine, expectKeyboardDown, keyboard, settled } from './keyboard'
import { TARGET, withSystemTextScale } from './phone-sizes'
import { SUBMISSIONS_KEY } from '../src/mobile/model/store'
import type { Submission } from '../src/model/receipts'

const session = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const transfer = '8a7b6c50-22bb-4c3d-8e4f-000000000801'
const note = 'Check this report.'
const restricted = 'The earlier prompt is unconfirmed. Reopen with permission to check it.'
const pending = 'The host is still processing the earlier prompt.'
const unknown = 'The earlier prompt is unconfirmed. Sending again could run it twice.'
const review = 'Review earlier prompt'
const rights = ['session.view', 'agent.prompt', 'files.upload'] as const
const paths = ['no upload', 'share', 'interrupted'] as const
type Opening = (typeof paths)[number]

test.use({ hasTouch: true, deviceScaleFactor: 2, viewport: { width: 320, height: 568 }, actionTimeout: 8000 })

const button = (page: Page, name: string) => page.getByRole('button', { name, exact: true })
const field = (page: Page) => page.getByRole('textbox', { name: 'Message this session' })
const row = (page: Page) => page.locator(`button.pl-row[data-session="${session}"]`)

async function restart(page: Page, path: Opening) {
  const original = await page.evaluateHandle(({ session, transfer, rights, path }) => {
    const host = window.krTestHost!
    host.reachAsPhone({ rights })
    host.setConfirmations({ ceremony: 'touch_id', requests: [], hosts_known: true })
    host.pairedUploads.keep(session, {
      transfer_id: transfer, environment_id: '3f1a2c40-11aa-4b2c-9d3e-000000000001',
      original_file_name: 'report.pdf', byte_len: '1024', content_digest: 'a'.repeat(43), session_id: session,
      declared_media_type: 'application/pdf', presented_as_image: false, preview: null,
      published_at_ms: '1', expires_at_ms: '4102444800000', submitted: false
    })
    if (path === 'share') host.holdSendsAsReceived()
    else host.leaveNextSendUnconfirmed()
    return { host, held: path === 'interrupted' ? host.holdMutation() : null }
  }, { session, transfer, rights, path })
  await row(page).tap()
  await expect(page.getByTestId('upload-line')).toHaveText('Added to this draft')
  await field(page).fill(note)
  await button(page, 'Send').tap()
  await expect.poll(() => original.evaluate(({ host, held }) =>
    held ? held.count === 1 : host.readActions.length > 0)).toBe(true)
  await expect.poll(() => page.evaluate(key => {
    const record = JSON.parse(localStorage.getItem(key) ?? 'null') as { value: Submission[] } | null
    return record?.value[0]?.pairedDraft?.transferIds
  }, SUBMISSIONS_KEY)).toEqual([transfer])
  const before = await original.evaluate(({ host, held }, { session, path, key, rights }) => {
    const shell = document.querySelector('.m-shell')!
    const old = host.standings.tokenOf(session)
    const marker = host.pairedUploads.kept(session)
    const id = marker.submittedActionId
    const [draft] = host.drafts.all()
    const rows = (JSON.parse(localStorage.getItem(key) ?? 'null') as { value: Submission[] }).value
    const [entry] = rows
    if (!old || !id || rows.length !== 1 || entry.opening !== old || !entry.pairedDraft ||
        entry.actionId !== (held ? null : id) || (held && (entry.state !== 'queued' || host.readActions.length))) {
      throw new Error('The original file prompt was not recorded at the intended boundary')
    }
    let grant: string | null = null
    window.krTestRestart!(() => {
      if (shell.isConnected || host.standings.tokenOf(session) ||
          !host.standings.leaves.some(v => v.opening === old && v.sessionId === session)) throw new Error('Opening still active')
      if (path === 'no upload') {
        localStorage.removeItem(key)
        host.setRights(['session.view', 'agent.prompt'])
      }
      if (path === 'share') grant = host.sharing.hold({ actions: rights, live: true }).grant.grant_id
      if (!held) host.readReceiptsAs('accepted')
    })
    return { old, id, grant, marker, noteId: draft.id, entry, reads: host.readActions.length }
  }, { session, path, key: SUBMISSIONS_KEY, rights })
  expect(before.entry).toMatchObject({
    storedDraftId: before.noteId, text: note, shown: { files: true, queued: false },
    pairedDraft: { draftId: before.marker.draftId, revision: before.marker.revision, transferIds: [transfer], noteId: before.noteId }
  })
  await expect(page.locator('.m-shell')).toBeVisible()
  if (path === 'share') {
    expect(before.grant).toBeTruthy()
    await page.getByTestId('shared-with-you').getByRole('button', { name: /Session 3 · Studio/ }).tap()
  } else await row(page).tap()
  await page.getByRole('tab', { name: 'Chat', exact: true }).tap()
  await expect(field(page)).toHaveValue(note)
  await expect(page.getByTestId('m-upload')).toContainText('report.pdf')
  const current = await original.evaluate(({ host }) => host.standings.opens.at(-1))
  expect(current).toMatchObject({ sessionId: session, grantId: before.grant })
  expect(current?.opening).toBeTruthy()
  expect(current?.opening).not.toBe(before.old)
  return { original, before, current }
}

// A notice can have its own scrollbar above the field. Read every line through all clipping ancestors.
async function geometry(target: Locator, line: number) {
  return target.evaluate((node, index) => {
    const box = node.getBoundingClientRect()
    const range = document.createRange()
    range.selectNodeContents(node)
    const parts = node.matches('button') ? [box] : [...range.getClientRects()].filter(r => r.width && r.height)
    const r = parts[index]
    const x = (r.left + r.right) / 2
    const y = (r.top + r.bottom) / 2
    let top = 0
    let bottom = Math.min(innerHeight, window.visualViewport!.height)
    const sheet = node.closest('.sheet')
    const parents: HTMLElement[] = []
    for (let p = node.parentElement; p && p !== sheet?.parentElement; p = p.parentElement) {
      if (getComputedStyle(p).overflowY !== 'visible') parents.unshift(p)
    }
    let move = null
    for (const [i, p] of parents.entries()) {
      const clip = p.getBoundingClientRect()
      top = Math.max(top, clip.top)
      bottom = Math.min(bottom, clip.bottom)
      if (p.scrollHeight <= p.clientHeight + 1 || !/^(auto|scroll)$/.test(getComputedStyle(p).overflowY)) continue
      const nested = parents.slice(i + 1).find(a => a.scrollHeight > a.clientHeight + 1 &&
        /^(auto|scroll)$/.test(getComputedStyle(a).overflowY))
      const wanted = nested?.getBoundingClientRect() ?? r
      const up = wanted.top < top - 0.5
      const down = wanted.bottom > bottom + 0.5
      if (!up && !down) continue
      const gap = up ? top - wanted.top : wanted.bottom - bottom
      const travel = Math.min(bottom - top - 16, Math.max(36, gap + 20))
      move = { x: p.matches('.m-main') ? clip.left + 10 : clip.left + clip.width / 2,
        y: up ? top + 8 : bottom - 8, dy: up ? travel : -travel, port: p.className, position: p.scrollTop }
      break
    }
    const hits = [r.top + 3, y, r.bottom - 3].map(v => node.contains(document.elementFromPoint(x, v)))
    return { x, y, width: r.width, height: r.height, lines: parts.length, hits, top, bottom, move,
      rect: [r.left, r.top, r.right, r.bottom], fits: r.left >= -0.5 && r.right <= innerWidth + 0.5 &&
        r.top >= top - 0.5 && r.bottom <= bottom + 0.5 && hits.every(Boolean),
      viewport: [innerWidth, innerHeight, window.visualViewport!.height] }
  }, line)
}

async function reach(target: Locator, label: string, android: boolean) {
  const page = target.page()
  await expect(target).toBeVisible()
  await settled(page)
  const samples = []
  for (let line = 0; ; line++) {
    let g = await geometry(target, line)
    const moved = !g.fits
    for (let step = 0; !g.fits && g.move && step < 8; step++) {
      const { x, y, dy } = g.move
      samples.push(g)
      expect(Math.abs(dy)).toBeGreaterThan(12)
      if (android) {
        const client = await page.context().newCDPSession(page)
        try {
          for (let part = 0; part <= 8; part++) {
            await client.send('Input.dispatchTouchEvent', {
              type: part ? 'touchMove' : 'touchStart', touchPoints: [{ id: 1, x, y: y + dy * part / 8 }]
            })
          }
          await settled(page)
          await client.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] })
        } finally {
          await client.detach()
        }
      } else {
        await page.mouse.move(x, y)
        await page.mouse.wheel(0, -dy)
      }
      await settled(page)
      g = await geometry(target, line)
    }
    samples.push(g)
    if (line === 0 || moved) {
      await page.screenshot({ path: screenshotPath(label + '-' + String(line)) })
    }
    expect(g.fits, JSON.stringify(samples)).toBe(true)
    if (line + 1 === g.lines) {
      await test.info().attach(label, { body: JSON.stringify(samples), contentType: 'application/json' })
      return g
    }
  }
}

// Record the initiating press and any compatibility click or change of focus that follows it.
async function press(control: Locator, label: string, android: boolean, typing: boolean, action: 'check' | 'review' | 'write' | 'back') {
  const page = control.page()
  await expect(control).toBeEnabled()
  const point = await reach(control, label, android)
  expect(Math.min(point.width, point.height)).toBeGreaterThanOrEqual(android ? TARGET.android - 0.1 : TARGET.ios - 0.1)
  const trace = await control.evaluateHandle((node, writing) => {
    const stop = new AbortController()
    const events: string[] = []
    const ids: number[] = []
    const leaks: string[] = []
    const reads = () => window.krTestHost!.readActions.length
    const count: number[] = []
    const selection = () => {
      const area = document.querySelector<HTMLTextAreaElement>('.ms-field textarea')!
      return [area.selectionStart, area.selectionEnd]
    }
    const before = selection()
    const typing = document.activeElement?.matches('.ms-field textarea') === true
    for (const type of ['touchstart', 'touchend', 'pointerdown', 'pointerup', 'pointercancel', 'click', 'focusin', 'input', 'beforeinput']) {
      window.addEventListener(type, e => {
        if (!(e.target instanceof Element)) return
        const intended = writing && type === 'focusin' && events.at(-1) === 'pointerup' && e.target.matches('.sheet[aria-modal=true] textarea')
        if (!intended && e.target.closest('textarea, input, [contenteditable=true]')) leaks.push(type)
        if (e instanceof PointerEvent && e.type !== 'click') {
          if (!node.contains(e.target) || !e.isTrusted || e.pointerType !== 'touch') leaks.push(type)
          ids.push(e.pointerId)
          events.push(type)
          count.push(reads())
        }
        if (type === 'click' && !node.contains(e.target) && e.target.closest('button,a,[role=button]')) leaks.push(type)
      }, { signal: stop.signal, capture: true })
    }
    window.addEventListener('pointerup', () => count.push(reads()), { signal: stop.signal })
    return () => {
      stop.abort()
      return { before, after: selection(), events, ids, leaks, count, typing }
    }
  }, action === 'write')
  await page.touchscreen.tap(point.x, point.y)
  await settled(page)
  const result = await trace.evaluate(finish => finish())
  await trace.dispose()
  await test.info().attach(label + '-press', { body: JSON.stringify(result), contentType: 'application/json' })
  expect(result.events).toEqual(['pointerdown', 'pointerup'])
  expect(result.ids[1]).toBe(result.ids[0])
  expect(result.leaks).toEqual([])
  expect(result.typing).toBe(typing && action !== 'back')
  expect(point.viewport[2]).toBe(typing ? 308 : 568)
  expect(result.after).toEqual(result.before)
  if (action === 'check') expect(result.count).toEqual([result.count[0], result.count[0], result.count[0] + 1])
}
for (const path of paths) {
  for (const scale of [1, 2]) {
    test(`reaches prompt recovery after restart, ${path}, ${String(scale * 100)}% text`, async ({ page, browserName }) => {
      test.setTimeout(75000)
      const android = browserName === 'chromium'
      const large = scale === 2
      const interrupted = path === 'interrupted'
      const key = `prompt-${browserName}-${path.replace(' ', '-')}-${String(scale)}`
      const check = button(page, 'Check again')
      const earlier = button(page, review)
      const send = button(page, 'Send')
      const later = page.getByTestId('composer-send-anyway')
      const status = page.locator('.ms-reason-line').getByRole('status')
      await withSystemTextScale(page, scale)
      await page.emulateMedia({ reducedMotion: large ? 'reduce' : 'no-preference' })
      await page.goto(`/harness.html?surface=${android ? 'android' : 'ios'}&tab=sessions&restart-phone`)
      await expect(page.locator('.m-shell')).toBeVisible()
      await page.evaluate(() => document.fonts.ready.then(() => undefined))
      expect(await page.evaluate(() => parseFloat(getComputedStyle(document.documentElement).fontSize))).toBeCloseTo(16 * scale, 1)
      const { before, original, current } = await restart(page, path)
      const snapshot = () => original.evaluate(({ host, held }, { session, key }) => {
        const files = host.pairedUploads
        const record = JSON.parse(localStorage.getItem(key) ?? 'null') as { value: Submission[] } | null
        return {
          sameHost: host === window.krTestHost, marker: files.kept(session), opening: host.standings.tokenOf(session),
          notes: host.drafts.all().map(d => [d.id, d.text, d.attachments.map(a => a.transfer_id)]),
          saved: record?.value.map(v => [v.localId, v.actionId]) ?? [], reads: host.readActions,
          calls: host.standings.carried.filter(c => c.command === 'actionRead').map(c => c.opening),
          submissions: host.submissions, sent: host.promptParams.length, queued: host.queuedParams.length,
          waiting: held?.count ?? 0, edits: files.texts, ends: files.ended,
          other: [host.interrupts, host.launches.length, host.terminalViews.flatMap(v => v.inputs).length,
            host.standings.carried.filter(c => c.command === 'draftEnd' || c.command === 'draftRead').length]
        }
      }, { session, key: SUBMISSIONS_KEY })
      const preserved = {
        sameHost: true, marker: before.marker, notes: [[before.noteId, note, [transfer]]],
        saved: path === 'no upload' ? [] : [[before.entry.localId, before.entry.actionId]],
        submissions: 1, sent: 1, queued: 0, waiting: interrupted ? 1 : 0, edits: [{ sessionId: session, text: note }],
        ends: [], other: [0, 0, 0, 0]
      }
      if (!interrupted) {
        await expect(status).toHaveText(restricted)
        await expect(field(page)).toHaveAccessibleDescription(restricted)
        await expect(send).toBeDisabled()
        await expect(later).toHaveCount(0)
        await expect(earlier).toHaveCount(0)
        await expect(check).toHaveCount(0)
        await reach(status, key + '-restricted', android)
        const limited = await snapshot()
        expect(limited).toMatchObject({ ...preserved, opening: current?.opening })
        expect(limited.reads).toHaveLength(before.reads)
        expect(limited.calls).toHaveLength(before.reads)
        if (path === 'share') {
          await page.getByRole('button', { name: /^Back to sessions/ }).tap()
          await expect(row(page)).toBeVisible()
          await row(page).tap()
          await page.getByRole('tab', { name: 'Chat', exact: true }).tap()
        } else await page.evaluate(rights => window.krTestHost!.setRights(rights), rights)
      }
      const warning = interrupted ? unknown : pending
      await expect(status).toHaveText(warning)
      await expect(field(page)).toHaveAccessibleDescription(warning)
      await expect(check).toBeEnabled()
      await expect(send).toBeDisabled()
      await expect(later).toHaveCount(0)
      if (interrupted) await expect(earlier).toBeEnabled()
      else await expect(earlier).toHaveCount(0)
      const restored = await snapshot()
      expect(restored).toMatchObject(preserved)
      expect(restored.opening).toBeTruthy()
      if (path === 'share') expect(restored.opening).not.toBe(current?.opening)
      expect(restored.reads.length).toBeGreaterThan(before.reads)
      if (large) {
        await field(page).tap()
        await expect(field(page)).toBeFocused()
        if (android) await androidWindow(page, 308, true)
        else await keyboard(page, 260)
        await expect(page.locator('.m-session')).toHaveAttribute('data-keyboard', '')
      }
      await reach(status, key + '-warning', android)
      if (large) await expect(field(page)).toBeFocused()
      else await expect(field(page)).not.toBeFocused()
      if (!interrupted) await press(check, key + '-control', android, large, 'check')
      else await followReviewFocus(page, key, async () => {
        await press(earlier, key + '-control', android, large, 'review')
        const sheet = page.getByRole('dialog', { name: review })
        await expect(sheet).toBeVisible()
        const back = sheet.getByRole('button', { name: 'Back to draft', exact: true })
        await expect(back).toBeFocused()
        if (large && android) await androidWindow(page, 568, false)
        if (large && !android) await expectKeyboardDown(page, 'The review moves focus off the note')
        await expect(sheet).toHaveAttribute('aria-modal', 'true')
        await expect(sheet).toHaveAttribute('data-presentation', 'here')
        const write = sheet.getByRole('button', { name: 'Write a new message', exact: true })
        const blank = sheet.getByRole('textbox', { name: 'New message', exact: true })
        await expect(write).toBeEnabled()
        await expect(blank).toHaveCount(0)
        await expect(back).toBeFocused()
        const explanation = sheet.getByText('The earlier prompt may still run. Check the session before sending another message.', { exact: true })
        const kept = sheet.getByText('Your note and files stay on this draft.', { exact: true })
        await reach(explanation, key + '-explanation', android)
        await reach(kept, key + '-kept', android)
        await expect(back).toBeFocused()
        // Tab skips buttons in WebKit on a Mac; Option-Tab reaches every control.
        const option = browserName === 'webkit' && platform() === 'darwin'
        await page.keyboard.press(option ? 'Alt+Tab' : 'Tab')
        await expect(write).toBeFocused()
        await page.keyboard.press(option ? 'Alt+Shift+Tab' : 'Shift+Tab')
        await expect(back).toBeFocused()
        await press(write, key + '-write', android, false, 'write')
        await expect(blank).toBeFocused()
        await expect(blank).toHaveValue('')
        await expect(write).toHaveCount(0)
        await expect(sheet.getByRole('button', { name: 'Send new message', exact: true })).toBeDisabled()
        const height = large ? 308 : 568
        const resize = async (pixels: number) => {
          if (android) await androidWindow(page, pixels, pixels < 568)
          else await keyboard(page, 568 - pixels)
        }
        if (large && android) await resize(height)
        await checkLine(blank, key + '-editor', '', height)
        expect(await snapshot()).toMatchObject({ ...preserved, opening: restored.opening })
        await page.keyboard.type('Hi')
        await checkLine(blank, key + '-typed', 'Hi', height)
        await resize(344)
        await checkLine(blank, key + '-resized', 'Hi', 344)
        // Explicit newlines put the caret on row four independently of font metrics.
        const extra = ['A', 'B', 'C']
        for (const text of extra) {
          await page.keyboard.press('Enter')
          await page.keyboard.type(text)
        }
        const four = ['Hi', ...extra].join('\n')
        await checkLine(blank, key + '-fourth', four, 344)
        await resize(height)
        await checkLine(blank, key + '-last', four, height)
        for (let i = four.length; i > 2; i--) await page.keyboard.press('Backspace')
        await checkLine(blank, key + '-restored', 'Hi', height)
        await page.keyboard.press('Backspace')
        await page.keyboard.press('Backspace')
        await checkLine(blank, key + '-erased', '', height)
        await expect(sheet.getByRole('button', { name: 'Send new message', exact: true })).toBeDisabled()
        expect(await snapshot()).toMatchObject({ ...preserved, opening: restored.opening })
        await press(back, key + '-back', android, large, 'back')
        if (large && android) await androidWindow(page, 568, false)
        if (large && !android) await expectKeyboardDown(page, 'Back leaves the new message')
        await expect(sheet).toHaveCount(0)
        await expect(page.locator('.ms-composer-line')).toBeFocused()
        await expect(earlier).toBeEnabled()
      })
      await expect(status).toHaveText(warning)
      await expect(check).toBeEnabled()
      await expect(later).toHaveCount(0)
      await expect(send).toBeDisabled()
      await expect(field(page)).toHaveValue(note)
      const result = await snapshot()
      expect(result).toMatchObject({ ...preserved, opening: restored.opening })
      expect(result.reads.every(id => id === before.id)).toBe(true)
      expect(result.calls).toHaveLength(result.reads.length)
      expect(result.calls.slice(before.reads).every(token => token === restored.opening)).toBe(true)
      await test.info().attach('recovery', { body: JSON.stringify(result), contentType: 'application/json' })
      await original.dispose()
    })
  }
}

// Read where the page placed the caret. Do not scroll the editor to take the measurement.
async function checkLine(editor: Locator, label: string, value: string, height: number) {
  const page = editor.page()
  await settled(page)
  await expect(editor).toBeFocused()
  await expect(editor).toHaveValue(value)
  const line = await caretLine(editor)
  const view = await editor.evaluate((el, line) => {
    const area = el as HTMLTextAreaElement
    const body = area.closest('.dialog-body')!
    const sheet = area.closest('.sheet')!
    const height = window.visualViewport!.height
    const box = area.getBoundingClientRect()
    const x = box.left + box.width / 2
    let top = 0
    let bottom = height
    for (let p = area.parentElement; p && p !== sheet.parentElement; p = p.parentElement) {
      if (getComputedStyle(p).overflowY === 'visible') continue
      const r = p.getBoundingClientRect()
      top = Math.max(top, r.top + p.clientTop)
      bottom = Math.min(bottom, r.bottom, r.top + p.clientTop + p.clientHeight)
    }
    const hits = [line.top + 1, (line.top + line.bottom) / 2, line.bottom - 1].map(y =>
      document.elementFromPoint(x, y) === area)
    const visible = line.top < line.bottom && line.top >= Math.max(line.fieldTop, top) &&
      line.bottom <= Math.min(line.fieldBottom, bottom) && hits.every(Boolean)
    return { line, height, visible, hits, clip: [top, bottom], scroll: body.scrollTop,
      remaining: body.scrollHeight - body.clientHeight - body.scrollTop,
      selection: [area.selectionStart, area.selectionEnd], value: area.value }
  }, line)
  await test.info().attach(label, { body: JSON.stringify(view), contentType: 'application/json' })
  await page.screenshot({ path: screenshotPath(label + '-0') })
  expect(view.height).toBe(height)
  expect(view.selection).toEqual([value.length, value.length])
  expect(view.visible, label + ' ' + JSON.stringify(view)).toBe(true)
}

// Start before the tap. A later Tab could conceal a loss of focus on release.
async function followReviewFocus(page: Page, key: string, visit: () => Promise<void>) {
  const observer = await page.evaluateHandle(() => {
    const stop = new AbortController()
    const events: string[][] = []
    const outside: string[] = []
    const tabs: string[] = []
    const arrivals: string[] = []
    const name = (target: EventTarget | null) => {
      if (!(target instanceof Element)) return 'none'
      if (target.matches('.ms-composer-line')) return 'composer'
      if (target.matches('.sheet textarea')) return 'New message'
      if (target.matches('.sheet button') && !target.hasAttribute('aria-label')) return target.textContent?.trim() ?? 'button'
      return target.getAttribute('aria-label') ?? target.tagName
    }
    for (const type of ['pointerup', 'mousedown', 'click', 'focusin', 'focusout', 'keydown']) {
      window.addEventListener(type, event => {
        if (!(event.target instanceof Element)) return
        const modal = document.querySelector('.sheet[aria-modal="true"]')
        const target = name(event.target)
        const next = event instanceof FocusEvent ? event.relatedTarget : null
        events.push([type, target, name(document.activeElement), name(next), modal ? 'open' : 'closed'])
        if (!modal) return
        if (type === 'focusin') {
          if (modal.contains(event.target)) arrivals.push(target)
          else outside.push(target)
        }
        if (type === 'focusout' && modal.contains(event.target) && !(next instanceof Node && modal.contains(next))) {
          // Removing Write can send a null relatedTarget before the layout effect focuses the new field.
          if (next === null && target === 'Write a new message') {
            queueMicrotask(() => {
              if (!modal.contains(document.activeElement)) outside.push(name(document.activeElement))
            })
          } else outside.push(name(next))
        }
        if (event instanceof KeyboardEvent && event.key === 'Tab' && event.isTrusted && modal.contains(event.target)) {
          tabs.push((event.shiftKey ? 'Shift+Tab ' : 'Tab ') + target)
        }
      }, { capture: true, passive: true, signal: stop.signal })
    }
    return () => {
      stop.abort()
      return { events, outside, arrivals, tabs, active: name(document.activeElement) }
    }
  })
  let trace
  try {
    await visit()
  } finally {
    trace = await observer.evaluate(finish => finish())
    await observer.dispose()
    await test.info().attach(key + '-focus', { body: JSON.stringify(trace), contentType: 'application/json' })
  }
  expect(trace.arrivals[0]).toBe('Back to draft')
  expect(trace.tabs).toEqual(['Tab Back to draft', 'Shift+Tab Write a new message'])
  expect(trace.arrivals).toContain('Write a new message')
  expect(trace.arrivals).toContain('New message')
  expect(trace.outside, JSON.stringify(trace.events)).toEqual([])
  expect(trace.active).toBe('composer')
}
