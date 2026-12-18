import { platform } from 'node:os'

import { expect, test, type Page } from './page-errors'
import { LARGEST, TARGET, withSystemTextScale } from './phone-sizes'
import { screenshotPath } from './evidence'
import { androidWindow, bringAboveKeyboard, expectKeyboardDown, keyboard, settled, type Sighting } from './keyboard'
import { SUBMISSIONS_KEY } from '../src/mobile/model/store'
import type { Submission } from '../src/model/receipts'

const session = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const transfer = '8a7b6c50-22bb-4c3d-8e4f-000000000801'
const note = 'Check this report.'
const message = 'A different request'
const review = 'Review earlier prompt'
const answers = {
  accepted: 'The host is still processing the earlier prompt.',
  applied: 'The host applied the earlier prompt.',
  refused: 'The host refused the earlier prompt.',
  unknown: 'The earlier prompt is unconfirmed. Sending again could run it twice.'
}

test.use({ hasTouch: true, deviceScaleFactor: 2, viewport: { width: 320, height: 568 }, actionTimeout: 8000 })

// Keep the original prompt, its file and both IDs. Only the first read on the new opening fails.
async function reopen(page: Page) {
  const host = await page.evaluateHandle(({ session, transfer }) => {
    const host = window.krTestHost!
    host.reachAsPhone({ rights: ['session.view', 'agent.prompt', 'files.upload'] })
    host.setConfirmations({ ceremony: 'touch_id', requests: [], hosts_known: true })
    host.pairedUploads.keep(session, {
      transfer_id: transfer, environment_id: '3f1a2c40-11aa-4b2c-9d3e-000000000001',
      original_file_name: 'report.pdf', byte_len: '1024', content_digest: 'a'.repeat(43), session_id: session,
      declared_media_type: 'application/pdf', presented_as_image: false, preview: null,
      published_at_ms: '1', expires_at_ms: '4102444800000', submitted: false
    })
    host.leaveNextSendUnconfirmed()
    return host
  }, { session, transfer })
  const row = page.locator(`button.pl-row[data-session="${session}"]`)
  const field = page.getByRole('textbox', { name: 'Message this session' })
  await row.tap()
  await expect(page.getByTestId('upload-line')).toHaveText('Added to this draft')
  await field.fill(note)
  await page.getByRole('button', { name: 'Send', exact: true }).tap()
  await expect.poll(() => host.evaluate(h => h.readActions.length)).toBe(1)
  await expect.poll(() => host.evaluate(h => h.drafts.all().map(d => d.text))).toEqual([note])
  await expect.poll(() => page.evaluate(key => {
    const saved = JSON.parse(localStorage.getItem(key) ?? 'null') as { value: Submission[] } | null
    return saved?.value[0]?.actionId
  }, SUBMISSIONS_KEY)).toBeTruthy()
  const original = await host.evaluate((h, { session, key }) => {
    const old = h.standings.tokenOf(session)
    const marker = h.pairedUploads.kept(session)
    const id = marker.submittedActionId
    const rows = (JSON.parse(localStorage.getItem(key) ?? 'null') as { value: Submission[] }).value
    const [entry] = rows
    if (!old || !id || h.readActions[0] !== id || rows.length !== 1 || entry.opening !== old ||
        entry.actionId !== id || !entry.localId || !entry.pairedDraft ||
        ('submittedLocalId' in marker && marker.submittedLocalId !== entry.localId)) {
      throw new Error('Expected one saved file prompt with its own action')
    }
    window.krTestRestart!(() => {
      if (h.standings.tokenOf(session) || !h.standings.leaves.some(v => v.opening === old && v.sessionId === session)) {
        throw new Error('The original opening is still active')
      }
      h.failNextReceiptRead(id)
    })
    return { old, id, entry, draftId: marker.draftId, noteId: h.drafts.all()[0].id }
  }, { session, key: SUBMISSIONS_KEY })
  expect(original.entry).toMatchObject({
    text: note, storedDraftId: original.noteId, shown: { files: true, queued: false },
    pairedDraft: { draftId: original.draftId, transferIds: [transfer], noteId: original.noteId }
  })
  // Stop on the list, before the new opening starts its receipt timer. Slow browser
  // round trips during Write must not spend the four seconds before the next read.
  await expect(row).toBeVisible()
  await page.clock.pauseAt(new Date((await page.evaluate(() => Date.now())) + 5_000))
  expect(await host.evaluate(h => h.readActions)).toEqual([original.id])
  await row.tap()
  await page.getByRole('tab', { name: 'Chat', exact: true }).tap()
  await page.clock.runFor(350)
  await expect(field).toHaveValue(note)
  const earlier = page.getByRole('button', { name: review, exact: true })
  await expect(earlier).toBeEnabled()
  const opening = await host.evaluate((h, session) => h.standings.tokenOf(session), session)
  expect(opening).toBeTruthy()
  expect(opening).not.toBe(original.old)
  await earlier.tap()
  await page.clock.runFor(350)
  return { host, id: original.id, old: original.old, opening }
}

for (const state of ['accepted', 'applied', 'refused', 'unknown'] as const) {
  test(`keeps the focused new message when the earlier prompt reads ${state}`, async ({ page, browserName }) => {
    const android = browserName === 'chromium'
    await page.clock.install()
    await page.goto(`/harness.html?surface=${android ? 'android' : 'ios'}&tab=sessions&restart-phone`)
    await expect(page.locator('.m-shell')).toBeVisible()
    await page.evaluate(() => document.fonts.ready.then(() => undefined))
    const { host, id, old, opening } = await reopen(page)
    const sheet = page.getByRole('dialog', { name: review })
    const control = (name: string) => sheet.getByRole('button', { name, exact: true })
    const editor = sheet.getByRole('textbox', { name: 'New message', exact: true })
    const send = control('Send new message')
    const result = control('Review result')
    await expect(sheet).toHaveAttribute('data-open', 'true')
    await page.clock.runFor(1_100)
    await expect(sheet).toHaveAttribute('data-presentation', 'here')
    await expect(control('Back to draft')).toBeFocused()
    await control('Write a new message').tap()
    await page.clock.runFor(350)
    await expect(editor).toBeFocused()
    await expect(editor).toHaveValue('')
    if (android) await androidWindow(page, 308, true)
    else await keyboard(page, 260)
    await page.clock.runFor(350)
    const observer = await editor.evaluateHandle(node => {
      const area = node as HTMLTextAreaElement
      const dialog = area.closest('[role=dialog]')!
      const status = dialog.querySelector('[role=status]')
      if (!status) throw new Error('Missing prompt status')
      const outside: string[] = []
      const stop = new AbortController()
      let departures = 0
      for (const type of ['focusin', 'focusout', 'beforeinput', 'input', 'click']) {
        window.addEventListener(type, event => {
          if (!(event.target instanceof Element)) return
          if (type === 'focusout') {
            if (event.target === area) departures++
          } else if (!dialog.contains(event.target)) outside.push(type + ' ' + event.target.tagName)
        }, { capture: true, signal: stop.signal })
      }
      return (finish: boolean) => {
        if (finish) stop.abort()
        if (status !== dialog.querySelector('[role=status]')) throw new Error('The status region changed')
        return {
          open: dialog.isConnected && dialog.matches('[aria-modal=true][data-open=true]'),
          connected: area.isConnected, focused: document.activeElement === area, value: area.value,
          selection: [area.selectionStart, area.selectionEnd], height: window.visualViewport!.height,
          behindInert: !!document.querySelector('.ms-field textarea')?.closest('[inert]'),
          status: status.textContent, outside, departures
        }
      }
    })
    const sample = async (label: string) => {
      const view = await observer.evaluate((read, finish) => read(finish), label === 'end')
      const calls = await host.evaluate((h, session) => ({
        sameHost: h === window.krTestHost, opening: h.standings.tokenOf(session),
        reads: h.readActions, tokens: h.standings.carried.filter(c => c.command === 'actionRead').map(c => c.opening),
        attempts: h.standings.carried.filter(c => ['composerSubmit', 'composerQueue'].includes(c.command)).map(c => c.command),
        submissions: h.submissions, prompts: h.promptParams.length, queues: h.queuedParams.length,
        ends: h.pairedUploads.ended, inputs: h.terminalViews.flatMap(v => v.inputs)
      }), session)
      await test.info().attach(label, { body: JSON.stringify({ view, calls }), contentType: 'application/json' })
      expect(calls).toEqual({
        sameHost: true, opening, reads: label === 'before' ? [id, id] : [id, id, id],
        tokens: label === 'before' ? [old, opening] : [old, opening, opening],
        attempts: ['composerSubmit'], submissions: 1, prompts: 1, queues: 0, ends: [], inputs: []
      })
      return view
    }

    await page.keyboard.type(message)
    await page.keyboard.press('Shift+ArrowLeft')
    await page.keyboard.press('Shift+ArrowLeft')
    await expect(send).toBeEnabled()
    await expect(result).toHaveCount(0)
    const writing = {
      open: true, connected: true, focused: true, behindInert: true, departures: 0, outside: [],
      height: 308, value: message, selection: [message.length - 2, message.length]
    }
    expect(await sample('before')).toEqual({ ...writing, status: '' })
    // Supply only the answer. The application's next scheduled read must request it.
    await host.evaluate((h, { state, message }) => {
      const active = document.activeElement
      if (h.readActions.length !== 2 || !(active instanceof HTMLTextAreaElement) || active.value !== message) {
        throw new Error('The automatic check must start after the edit')
      }
      h.readReceiptsAs(state)
    }, { state, message })
    await page.clock.resume()
    await expect.poll(() => host.evaluate(h => h.readActions.length), { timeout: 10000 }).toBe(3)
    await settled(page)
    const after = await sample('reply')
    await page.screenshot({ path: screenshotPath(`new-message-${browserName}-${state}`) })
    expect(after.open, 'The automatic receipt closed the new message editor').toBe(true)
    expect(after).toEqual({ ...writing, status: answers[state] })
    await expect(sheet.getByRole('status')).toHaveText(answers[state])
    await expect(send).toBeDisabled()

    // Replace the selected suffix using the keyboard, without restoring focus or selection.
    await page.keyboard.type('st here')
    const edited = message + ' here'
    await expect(editor).toHaveValue(edited)
    await expect(send).toBeDisabled()
    expect(await sample('edited')).toEqual({
      ...writing, status: answers[state], value: edited, selection: [edited.length, edited.length]
    })
    // Tab skips buttons in WebKit on a Mac; Option-Tab reaches every control.
    await page.keyboard.press(browserName === 'webkit' && platform() === 'darwin' ? 'Alt+Tab' : 'Tab')
    if (state === 'accepted') {
      await expect(result).toHaveCount(0)
      await expect(control('Back to draft')).toBeFocused()
      await expect(send).toBeDisabled()
    } else {
      await expect(result).toBeFocused()
      await expect(send).toBeDisabled()
    }
    if (android) await androidWindow(page, 568, false)
    else await expectKeyboardDown(page, 'Tab left the new message')
    if (state !== 'accepted') {
      await page.keyboard.press('Enter')
      await expect(result).toHaveCount(0)
      await expect(send).toBeEnabled()
    }
    await editor.tap()
    await expect(editor).toBeFocused()
    await settled(page)
    expect(await sample('end')).toMatchObject({
      open: true, connected: true, focused: true, value: edited, outside: [], behindInert: true
    })
    if (state === 'accepted') await expect(send).toBeDisabled()
    else await expect(send).toBeEnabled()
    await observer.dispose()
    await host.dispose()
  })
}

test.describe('Discard after an automatic receipt', () => {
  test.use({ isMobile: true })

  for (const [input, receipt] of [['touch', 'accepted'], ['keyboard', 'accepted'], ['touch', 'unknown']] as const) {
    const large = receipt === 'unknown'
    const name = large ? 'shows the whole discard explanation and both actions at double text size'
      : 'keeps the final Discard press on its button with ' + input
    test(name, async ({ page, browserName }) => {
      await page.clock.install()
      if (large) await withSystemTextScale(page, 2)
      await page.goto('/harness.html?surface=ios&tab=sessions&restart-phone')
      await expect(page.locator('.m-shell')).toBeVisible()
      await page.evaluate(() => document.fonts.ready.then(() => undefined))
      const { host, id, old, opening } = await reopen(page)
      const sheet = page.getByRole('dialog', { name: review })
      const editor = sheet.getByRole('textbox', { name: 'New message' })
      const send = sheet.getByRole('button', { name: 'Send new message' })
      const field = page.getByRole('textbox', { name: 'Message this session' })
      const selection = () => editor.evaluate(n => n instanceof HTMLTextAreaElement && [n.selectionStart, n.selectionEnd])
      await page.clock.runFor(1_100)
      await sheet.getByRole('button', { name: 'Write a new message' }).tap()
      await page.clock.runFor(350)
      await expect(editor).toBeFocused()
      await keyboard(page, 260)
      await page.clock.runFor(350)
      await page.keyboard.type(message)
      await page.keyboard.press('Shift+ArrowLeft')
      await page.keyboard.press('Shift+ArrowLeft')
      expect(await selection()).toEqual([17, 19])
      await expect(send).toBeEnabled()
      expect(await host.evaluate(h => h.readActions)).toEqual([id, id])
      await host.evaluate((h, state) => h.readReceiptsAs(state), receipt)
      // Use the real clock for the receipt, keyboard transitions and final tap.
      await page.clock.resume()
      await expect(sheet.getByRole('status')).toHaveText(answers[receipt], { timeout: 10_000 })
      await expect(send).toBeDisabled()
      await expect(editor).toBeFocused()
      expect(await selection()).toEqual([17, 19])
      await page.keyboard.type('st here')
      const question = page.getByRole('alertdialog', { name: 'Discard new message?' })
      const keep = question.getByRole('button', { name: 'Keep editing' })
      const discard = question.getByRole('button', { name: 'Discard', exact: true })
      for (const visit of [1, 2]) {
        await expect(editor).toBeFocused()
        await expect(editor).toHaveValue(message + ' here')
        expect(await selection()).toEqual([24, 24])
        await expect.poll(() => page.evaluate(() => window.visualViewport?.height)).toBe(308)
        await expect(send).toBeDisabled()
        await sheet.getByRole('button', { name: 'Back to draft' }).tap()
        await expect(question).toHaveAccessibleDescription('This discards only your new message.')
        await expect(keep).toBeFocused()
        await expectKeyboardDown(page, 'The question has focus')
        await expect(discard).toBeEnabled()
        if (large) {
          // A tap can scroll a clipped button into view. Check the initial layout on both visits.
          await expect(question.getByRole('status')).toHaveText(answers.unknown)
          const explanation = question.getByText('This discards only your new message.', { exact: true })
          for (const part of [question.getByRole('heading'), question.getByRole('status'), explanation, keep, discard]) {
            await expect(part, 'The discard question must fit before a tap').toBeInViewport({ ratio: 1 })
          }
        }
        if (visit === 1) {
          if (input === 'touch') await keep.tap()
          else await page.keyboard.press('Escape')
        }
      }

      // Observe the original button directly. A detached touchend cannot reach the window.
      const trace = await discard.evaluateHandle(button => {
        const alert = button.closest('[role=alertdialog]')!
        const behind = document.querySelector('.ms-field textarea:not([data-program-keyboard])')!
        const events: { type: string; target: string; same: boolean; live: boolean; trusted: boolean; pointer: number | null }[] = []
        const stop = new AbortController()
        const record = (event: Event) => {
          const target = event.target
          events.push({ type: event.type, target: target instanceof Element ? target.tagName : '',
            same: target === button, trusted: event.isTrusted,
            live: button.isConnected && alert.contains(button) && alert.getAttribute('data-open') === 'true' &&
              !!behind.closest('[inert]'),
            pointer: event instanceof PointerEvent && event.pointerType === 'touch' ? event.pointerId : null })
        }
        for (const type of ['pointerdown', 'pointerup', 'pointercancel', 'click', 'keydown', 'keyup']) {
          window.addEventListener(type, record, { capture: true, signal: stop.signal })
        }
        for (const type of ['touchstart', 'touchend', 'touchcancel']) {
          button.addEventListener(type, record, { capture: true, passive: true, signal: stop.signal })
        }
        return () => { stop.abort(); return events }
      })
      if (input === 'touch') await discard.tap()
      else {
        await page.keyboard.press(browserName === 'webkit' && platform() === 'darwin' ? 'Alt+Tab' : 'Tab')
        await expect(discard).toBeFocused()
        await page.keyboard.down('Enter')
        await expect(question).toBeVisible()
        await page.keyboard.up('Enter')
      }
      await expect(page.locator('.sheet')).toHaveCount(0)
      await settled(page)
      const events = await trace.evaluate(read => read())
      await expect(page.locator('.ms-composer-line')).toBeFocused()
      await expectKeyboardDown(page, 'Discard returns to the composer row')
      await expect(field).toHaveValue(note)
      await expect(page.getByTestId('m-upload')).toContainText('report.pdf')
      const calls = await host.evaluate((h, sid) => ({
        opening: h.standings.tokenOf(sid), reads: h.readActions, actions: h.standings.carried
          .filter(c => c.command === 'actionRead').map(c => c.opening),
        attempts: h.standings.carried.filter(c => ['composerSubmit', 'composerQueue'].includes(c.command)).map(c => c.command),
        sent: h.submissions, prompts: h.promptParams.length, marker: h.pairedUploads.kept(sid).submittedActionId,
        notes: h.drafts.all().map(d => d.text),
        side: [h.queuedParams.length, h.interrupts, h.launches.length, h.terminalViews.length,
          h.shortcutPresses.length, h.sessionCreates.length, h.reviewed.length, h.forgottenHosts.length,
          h.releaseAttempts, h.releasedActions.length, h.pairedUploads.ended.length, h.pairedUploads.cancels.length,
          h.pairedUploads.binds.length, h.pairedUploads.started.length, h.pairedUploads.open().length, h.account.signIns,
          h.appLeft.count, h.standings.carried.filter(c => ['sessionClose', 'draftRead', 'draftEnd'].includes(c.command)).length]
      }), session)
      expect(calls).toEqual({ opening, reads: [id, id, id], actions: [old, opening, opening], attempts: ['composerSubmit'],
        sent: 1, prompts: 1, marker: id, notes: [note], side: Array<number>(18).fill(0) })
      if (input === 'touch') {
        expect(events.map(e => e.type).sort()).toEqual(['click', 'pointerdown', 'pointerup', 'touchend', 'touchstart'])
        const down = events.find(e => e.type === 'pointerdown')!
        expect(down.pointer).not.toBeNull()
        expect(events.find(e => e.type === 'pointerup')?.pointer).toBe(down.pointer)
        expect(events.at(-1)?.type).toBe('click')
        expect(events.every(e => e.trusted && e.live && e.same), 'Discard lost the original tap target').toBe(true)
      } else {
        expect(events.slice(-2).map(e => e.type)).toEqual(['keydown', 'keyup'])
        expect(events.slice(-2).every(e => e.trusted && e.live && e.same)).toBe(true)
        expect(events.some(e => e.type === 'click')).toBe(false)
      }
      await trace.dispose()
      await host.dispose()
    })
  }
})

test.describe('Move new message here at the largest text', () => {
  test('stands whole above the keyboard, at its own size and as a touch target, and only a press moves the message', async ({
    page, browserName
  }) => {
    test.setTimeout(75_000)
    const android = browserName === 'chromium'
    await page.clock.install()
    await withSystemTextScale(page, LARGEST)
    await page.goto(`/harness.html?surface=${android ? 'android' : 'ios'}&tab=sessions&restart-phone`)
    await expect(page.locator('.m-shell')).toBeVisible()
    await page.evaluate(() => document.fonts.ready.then(() => undefined))
    expect(await page.evaluate(() => parseFloat(getComputedStyle(document.documentElement).fontSize))).toBeCloseTo(16 * LARGEST, 1)
    const { host } = await reopen(page)
    const sheet = page.getByRole('dialog', { name: review })
    const control = (name: string) => sheet.getByRole('button', { name, exact: true })
    const editor = sheet.getByRole('textbox', { name: 'New message', exact: true })
    const move = control('Move new message here')
    const send = control('Send new message')
    await expect(sheet).toHaveAttribute('data-open', 'true')
    await page.clock.runFor(1_100)
    await expect(sheet).toHaveAttribute('data-presentation', 'here')
    await control('Write a new message').tap()
    await page.clock.runFor(350)
    await expect(editor).toBeFocused()
    if (android) await androidWindow(page, 308, true)
    else await keyboard(page, 260)
    await page.clock.runFor(350)
    await page.keyboard.type(message)
    await page.clock.resume()
    const sent = () => host.evaluate(h => ({ submissions: h.submissions, prompts: h.promptParams.length, queued: h.queuedParams.length }))
    const before = await sent()
    // The session's agent starts again: the message is no longer written for where it would go.
    await host.evaluate((h, id) => {
      h.offerAgents(2)
      h.records.restartAgent(id)
      h.records.bindPlugin(id, 'kalareach/claude-code')
      h.records.appendEntry(id, 'message', 'The second agent is ready.')
    }, session)
    // The next scheduled read of the earlier prompt is an answer that came meanwhile, and the sheet asks for
    // its review again, in the place of Move. Wait for that read first, so that no later one takes Move away.
    await expect.poll(() => host.evaluate(h => h.readActions.length), { timeout: 15_000 }).toBeGreaterThanOrEqual(3)
    await settled(page)
    // The answer is reviewed first, as a person does, and Move follows it.
    const result = control('Review result')
    let found = undefined as Sighting | undefined
    await expect(async () => {
      if (await result.isVisible()) {
        await settled(page)
        await result.tap()
      }
      await expect(move).toBeEnabled({ timeout: 3_000 })
      found = await bringAboveKeyboard(move, android ? 0 : 260)
    }).toPass({ timeout: 40_000 })
    if (!found) throw new Error('Move was not measured')
    const seen = found
    expect(await sent(), 'the change of agent moved or sent nothing by itself').toEqual(before)
    await page.screenshot({ path: screenshotPath(`move-new-message-${browserName}`) })
    expect(seen.found, 'a hit at the middle of Move finds Move').toBe(true)
    expect(seen.lacking, 'pixels of Move outside the room above the keyboard').toBeLessThanOrEqual(0.5)
    expect(seen.height, 'Move is a touch target').toBeGreaterThanOrEqual(TARGET[android ? 'android' : 'ios'])
    expect(seen.room, 'the scrolling area is taller than Move').toBeGreaterThanOrEqual(seen.height)
    // Move keeps the type of the other control of the sheet, which the page sets from the system's text size.
    const type = (name: string) => control(name).evaluate(node => parseFloat(getComputedStyle(node).fontSize))
    expect(await type('Move new message here')).toBe(await type('Send new message'))
    expect(await sent(), 'looking at Move moved or sent nothing').toEqual(before)
    await move.tap()
    await expect(move).toHaveCount(0)
    await settled(page)
    await expect(send).toBeEnabled()
    expect(await sent(), 'the press on Move moved the message and sent nothing').toEqual(before)
    await host.dispose()
  })
})
