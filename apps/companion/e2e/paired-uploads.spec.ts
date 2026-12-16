/**
 * A phone sends a file to the host it is paired with, in both engines the page runs in, on both
 * phones, at the default text size and the largest, on a screen 320 points wide (KR-REQ-13.12):
 * each state says what it is in words, the control the person presses is a finger tall, the long
 * sentences wrap inside the card, the bar moves with the chunks, and with reduced motion the card
 * arrives in place and the bar jumps.
 *
 * The scripted host stands in for native code and keeps an upload open until the case moves it on;
 * what native code does behind the card is proved in `src-tauri/tests/phone_uploads.rs`, and on the
 * phones themselves by the device legs.
 */

import { Buffer } from 'node:buffer'
import { platform } from 'node:os'

import { expect, test, type Locator, type Page } from './page-errors'

import { PRESENTATION_DEADLINE } from './bounds'
import { screenshotPath } from './evidence'
import { underPointer } from './hover'
import { overrunning } from './layout'
import { expectNoticeRoom } from './notice-room'

/** The largest accessibility size's body text, 53 points, against 17 at the default setting. */
const LARGEST = 53 / 17

/** What a finger needs to hit, in points on iOS and density-independent pixels on Android. */
const TARGET = { ios: 44, android: 48 } as const

/** A box is read through floats, so a control of exactly the target can read a few hundred-thousandths short. */
const BOX_TOLERANCE = 0.01

const RIGHTS = ['session.view', 'files.upload', 'agent.prompt', 'terminal.input'] as const

async function withSystemTextScale(page: Page, ratio: number): Promise<void> {
  await page.addInitScript((value) => {
    const apply = (): boolean => {
      const root = document.documentElement as HTMLElement | null
      if (root === null) return false
      root.style.setProperty('--text-scale', String(value))
      return true
    }
    if (!apply()) {
      new MutationObserver((_, observer) => {
        if (apply()) observer.disconnect()
      }).observe(document, { childList: true })
    }
  }, ratio)
}

/** Opens the first session's composer on a phone paired with a host that lets it send files. */
async function openComposer(page: Page, surface: 'ios' | 'android'): Promise<void> {
  await page.setViewportSize({ width: 320, height: 720 })
  await page.goto(`/harness.html?surface=${surface}`)
  await expect(page.locator('.m-shell')).toBeVisible()
  await page.evaluate((rights) => {
    window.krTestHost?.reachAsPhone({ rights: [...rights] })
  }, RIGHTS)
  await page.getByRole('button', { name: /^Sessions/ }).click()
  await page.getByRole('button', { name: /Session 1/ }).click()
  await page.getByRole('tab', { name: 'Chat' }).click()
  await page.getByRole('button', { name: 'Attach a photo or file' }).click()
  await expect(page.getByRole('group', { name: 'Add an attachment' })).toBeVisible()
}

async function pickFile(page: Page, name = 'quarterly-report-final-version-two.pdf'): Promise<string> {
  await page.locator('input[type="file"][accept="*/*"]').setInputFiles({
    name,
    mimeType: 'application/pdf',
    buffer: Buffer.from('twelve bytes')
  })
  await expect(page.getByTestId('upload-line')).toBeVisible()
  return await page.evaluate(async () => {
    for (let waited = 0; waited < 5000; waited += 20) {
      const key = window.krTestHost?.pairedUploads.started[0]?.key
      if (key !== undefined) return key
      await new Promise((resolve) => setTimeout(resolve, 20))
    }
    throw new Error('the upload was not started')
  })
}

/** Nothing of the card runs past the screen, and every control in it is a finger tall. */
async function fits(page: Page, surface: 'ios' | 'android'): Promise<void> {
  expect(await overrunning(page, '.m-attachments')).toEqual([])
  for (const button of await page.locator('.m-upload button').all()) {
    const box = await button.boundingBox()
    expect(box?.height ?? 0).toBeGreaterThanOrEqual(TARGET[surface] - BOX_TOLERANCE)
    expect(box?.width ?? 0).toBeGreaterThanOrEqual(TARGET[surface] - BOX_TOLERANCE)
  }
}

async function twoFiles(page: Page, surface: 'ios' | 'android') {
  await withSystemTextScale(page, LARGEST)
  await openComposer(page, surface)
  await page.setViewportSize({ width: 320, height: 568 })
  const first = await pickFile(page, 'shown.pdf')
  await page.evaluate((key) => window.krTestHost?.pairedUploads.finish(key), first)
  const added = page.getByTestId('upload-line').filter({ hasText: 'Added to this draft' })
  await expect(added).toHaveCount(1)
  const attach = page.getByRole('button', { name: 'Attach a photo or file' })
  await attach.click()
  await page.locator('input[type="file"][accept="*/*"]').setInputFiles({
    name: 'later.pdf', mimeType: 'application/pdf', buffer: Buffer.from('second file')
  })
  await expect.poll(() => page.evaluate(() => window.krTestHost?.pairedUploads.started.length)).toBe(2)
  await page.evaluate(() => {
    const uploads = window.krTestHost?.pairedUploads
    const key = uploads?.started[1]?.key
    if (key === undefined) throw new Error('the second upload did not start')
    uploads?.finish(key)
  })
  await expect(added).toHaveCount(2)

  const field = page.getByLabel('Message this session')
  await field.fill('check the draft')
  await field.press('End')
  await field.press('ArrowLeft')
  return { added, attach, field }
}

/** A locator click could move a clipped control into view before it checks the hit. */
function insideChat(target: Locator): Promise<boolean> {
  return target.evaluate((node) => {
    const box = node.getBoundingClientRect()
    const area = node.closest('.m-main')?.getBoundingClientRect()
    return area !== undefined && box.top >= area.top - 1 && box.bottom <= area.bottom + 1 &&
      node.contains(document.elementFromPoint(box.x + box.width / 2, box.y + box.height / 2))
  })
}

for (const surface of ['ios', 'android'] as const) {
  for (const [size, ratio] of [
    ['the default text size', 1],
    ['the largest text size', LARGEST]
  ] as const) {
    test.describe(`a file sent to a paired host on ${surface} at ${size}`, () => {
      test.beforeEach(async ({ page }) => {
        await withSystemTextScale(page, ratio)
        await openComposer(page, surface)
      })

      test('says each state in words, with the bar, and ends added to the draft', async ({ page }) => {
        const key = await pickFile(page)
        const line = page.getByTestId('upload-line')
        await expect(line).toHaveText('Checking with the host')
        await fits(page, surface)

        await page.evaluate((id) => {
          window.krTestHost?.pairedUploads.progress(id, 3, 12)
        }, key)
        await expect(line).toHaveText('Sending, 25%')
        await expect(page.getByRole('progressbar')).toHaveAttribute('aria-valuenow', '25')
        await fits(page, surface)
        await page.screenshot({ path: screenshotPath(`kr-paired-upload-sending-${surface}-${String(ratio)}-${test.info().project.name}`) })

        await page.evaluate((id) => {
          window.krTestHost?.pairedUploads.pause(id)
        }, key)
        await expect(line).toHaveText('Paused: the host is out of reach. Sending resumes when contact returns.')
        await fits(page, surface)
        await page.evaluate((id) => {
          window.krTestHost?.pairedUploads.resume(id)
        }, key)
        await expect(line).toHaveText('Resuming at chunk 4 of 12')
        await page.evaluate((id) => {
          window.krTestHost?.pairedUploads.finish(id)
        }, key)
        await expect(line).toHaveText('Added to this draft')
        await expect(page.getByRole('progressbar')).toHaveCount(0)
        await fits(page, surface)
        await page.screenshot({ path: screenshotPath(`kr-paired-upload-added-${surface}-${String(ratio)}-${test.info().project.name}`) })
      })

      test('shows a cancel only as the host answers it, and keeps the control where it was', async ({ page }) => {
        await pickFile(page)
        await page.evaluate(() => {
          window.krTestHost?.pairedUploads.holdCancels()
        })
        const cancel = page.getByRole('button', { name: /^Cancel sending/ })
        await cancel.click()
        const line = page.getByTestId('upload-line')
        await expect(line).toHaveText('Cancelling')
        await expect(cancel).toHaveAttribute('aria-disabled', 'true')
        await page.evaluate(() => {
          window.krTestHost?.pairedUploads.releaseCancels()
        })
        await expect(line).toHaveText('Cancelled. The host released 12 bytes.')
        await expect(page.getByRole('button', { name: /^Remove/ })).toBeVisible()
        await fits(page, surface)
      })

      test('gives a cancel that waits for the host no hover of its own', async ({ page }) => {
        await pickFile(page)
        const cancel = page.getByRole('button', { name: /^Cancel sending/ })
        const enabled = await underPointer(page, cancel)
        expect(enabled.hovered, 'a cancel that can be pressed answers a pointer').not.toBe(enabled.resting)

        await page.evaluate(() => {
          window.krTestHost?.pairedUploads.holdCancels()
        })
        await cancel.click()
        await expect(cancel).toHaveAttribute('aria-disabled', 'true')
        const inert = await underPointer(page, cancel)
        expect(inert.hovered, 'a cancel that waits answers no pointer').toBe(inert.resting)
      })

      test('wraps the longest refusal inside the card and says what to do', async ({ page }) => {
        await page.evaluate(() => {
          window.krTestHost?.pairedUploads.refuseNext({
            code: 'PERMISSION_DENIED',
            message: 'two files are open on this host already: wait for one to finish, or cancel one'
          })
        })
        await pickFile(page).catch(() => undefined)
        await expect(page.getByTestId('upload-line')).toHaveText(
          'Two files are open on this host already: wait for one to finish, or cancel one'
        )
        await fits(page, surface)
        await page.screenshot({ path: screenshotPath(`kr-paired-upload-refused-${surface}-${String(ratio)}-${test.info().project.name}`) })
      })
    })
  }

  test.describe(`a refused Clear on ${surface}`, () => {
    test.use({ hasTouch: true, isMobile: surface === 'android', deviceScaleFactor: 2, viewport: { width: 320, height: 568 } })

    for (const [size, scale] of [['default', 1], ['smallest', 14 / 17], ['largest', LARGEST]] as const) {
      test(`shows the whole host update notice on ${surface} at ${size} text`, async ({ page }) => {
        await withSystemTextScale(page, scale)
        await page.emulateMedia({ reducedMotion: scale === 1 ? 'reduce' : 'no-preference' })
        await page.goto(`/harness.html?surface=${surface}`)
        await expect(page.locator('.m-shell')).toBeVisible()
        const session = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
        const message = 'Update the host to review or clear draft files.'
        const before = await page.evaluate(async ({ session, message, rights }) => {
          const host = window.krTestHost!
          host.reachAsPhone({ rights: [...rights] })
          const uploads = host.pairedUploads
          for (const [i, name] of ['shown.pdf', `warehouse-east.${'X'.repeat(20)}.pdf`].entries()) {
            const key = `8a7b6c50-22bb-4c3d-8e4f-00000000080${String(i)}`
            const file = uploads.send({ name, bytes: new Uint8Array(i + 1) }, session, key)
            uploads.finish(key)
            uploads.keep(session, await file)
          }
          const kept = uploads.kept.bind(uploads)
          uploads.kept = (id) => ({ ...kept(id), revision: null })
          uploads.refuseNextEnd({ code: 'RESOURCE_UNAVAILABLE', message })
          return uploads.kept(session)
        }, { session, message, rights: RIGHTS })
        await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: 'Sessions', exact: true }).tap()
        await page.locator(`button.pl-row[data-session="${session}"]`).tap()
        await expect(page.getByRole('tab', { name: 'Chat', selected: true })).toBeVisible()
        const field = page.getByRole('textbox', { name: 'Message this session' })
        await field.fill('keep this message')
        const clear = page.getByRole('button', { name: 'Clear draft files, including shown.pdf' })
        await clear.scrollIntoViewIfNeeded()
        await clear.tap()

        const toast = page.locator('.m-shell > .toast[data-placed]')
        const words = toast.locator('.toast-text')
        await expect(words).toHaveText(message)
        await toast.evaluate(async (node) => {
          await document.fonts.ready
          await Promise.all(node.getAnimations().map((motion) => motion.finished))
        })
        await expectNoticeRoom(page)
        const dismiss = toast.getByRole('button', { name: 'Dismiss', exact: true })
        const box = await dismiss.boundingBox()
        expect(box?.width ?? 0).toBeGreaterThanOrEqual(TARGET[surface] - BOX_TOLERANCE)
        expect(box?.height ?? 0).toBeGreaterThanOrEqual(TARGET[surface] - BOX_TOLERANCE)
        const overflow = await words.evaluate((node) => ({
          horizontal: node.scrollWidth - node.clientWidth,
          vertical: node.scrollHeight - node.clientHeight
        }))
        if (scale === LARGEST) await expect(words).toHaveCSS('font-size', '24px')
        expect(overflow, 'the entire notice fits without scrolling').toEqual({ horizontal: 0, vertical: 0 })
        await dismiss.tap()
        await expect(toast).toHaveCount(0)
        await expect(field).toHaveValue('keep this message')
        expect(await page.evaluate((id) => window.krTestHost!.pairedUploads.kept(id), session)).toEqual(before)

        const files = Array.from({ length: 20 }, (_, i) => `report-${String(i + 1)}.pdf`)
        const detail = `Could not clear these files. ${files.join(', ')}.`
        for (const end of ['first', 'last'] as const) {
          await page.evaluate((message) => {
            window.krTestHost!.pairedUploads.refuseNextEnd({ code: 'RESOURCE_UNAVAILABLE', message })
          }, detail)
          await clear.tap()
          await expect(words).toHaveText(detail)
          await expect(words).toHaveAccessibleName('Message')
          await words.focus()
          await expect(words).toBeFocused()
          await expectNoticeRoom(page)
          if (scale === LARGEST) await expect(words).toHaveCSS('font-size', '24px')
          if (end === 'last') {
            // Taking a temporary measurement must keep both the reader's place and the last line.
            const checkPosition = async () => {
              const [before, after] = await words.evaluate(async (node) => {
                const top = node.scrollTop
                window.dispatchEvent(new Event('resize'))
                await new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)))
                return [top, node.scrollTop] as const
              })
              expect(after, 'the notice keeps its scroll position during placement').toBeCloseTo(before, 1)
            }
            await words.evaluate((node) => { node.scrollTop = Math.floor((node.scrollHeight - node.clientHeight) / 2) })
            await checkPosition()
            await words.press('End')
            await expect.poll(() => words.evaluate((node) => node.scrollHeight - node.clientHeight - node.scrollTop))
              .toBeLessThanOrEqual(1)
            // End can still be moving one pixel from the bottom. Resize only at rest.
            await expect.poll(() => words.evaluate(async (node) => {
              const bottom = node.scrollHeight - node.clientHeight
              if (bottom <= 0 || node.scrollTop !== bottom) return false
              for (let frame = 0; frame < 3; frame++) {
                await new Promise<void>((done) => requestAnimationFrame(() => done()))
                if (!node.isConnected || node.scrollTop !== bottom || node.scrollHeight - node.clientHeight !== bottom) return false
              }
              return true
            }), { timeout: PRESENTATION_DEADLINE, message: 'End reaches the bottom of the notice and stops' }).toBe(true)
            await checkPosition()
          }
          await expect.poll(() => words.evaluate((node, edge) => {
            const text = node.firstChild
            if (!(text instanceof Text) || node.scrollHeight <= node.clientHeight) return false
            const line = document.createRange()
            const start = edge === 'first' ? 0 : text.length - '20.pdf.'.length
            line.setStart(text, start)
            line.setEnd(text, edge === 'first' ? 'Could'.length : text.length)
            const box = node.getBoundingClientRect()
            const rect = line.getBoundingClientRect()
            return node.scrollWidth === node.clientWidth && rect.top >= box.top - 1 && rect.bottom <= box.bottom + 1 &&
              rect.left >= box.left - 1 && rect.right <= box.right + 1 &&
              node.contains(document.elementFromPoint(rect.x + rect.width / 2, rect.y + rect.height / 2))
          }, end)).toBe(true)
          await dismiss.tap()
          await expect(toast).toHaveCount(0)
          await expect(field).toHaveValue('keep this message')
          expect(await page.evaluate((id) => window.krTestHost!.pairedUploads.kept(id), session)).toEqual(before)
        }
      })
    }
  })

  test(`Tab returns from both paired files to the whole draft field on ${surface}`, async ({ page }) => {
    const { added, attach, field } = await twoFiles(page, surface)
    const option = test.info().project.name === 'webkit' && platform() === 'darwin' ? 'Alt+' : ''
    const reach = async (target: Locator, key: 'Tab' | 'Shift+Tab') => {
      // A group with its own scroll can also take a tab stop at this text size.
      for (let step = 0; step < 5; step += 1) {
        await page.keyboard.press(option + key)
        if (await target.evaluate((node) => document.activeElement === node)) break
      }
      await expect(target).toBeFocused()
      await expect.poll(() => insideChat(target), { message: 'the whole focused control fits inside Chat' }).toBe(true)
    }
    const later = page.getByRole('button', { name: /^Remove later[.]pdf/ })
    await reach(later, 'Shift+Tab')
    await reach(page.getByRole('button', { name: /^Remove shown[.]pdf/ }), 'Shift+Tab')
    await reach(later, 'Tab')
    await reach(field, 'Tab')
    await reach(attach, 'Tab')
    await reach(field, 'Shift+Tab')
    await expect(field).toHaveValue('check the draft')
    await expect(added).toHaveCount(2)
  })

  test.describe('a draft taller than Chat', () => {
    test.use({ hasTouch: true })

    test(`scrolls from the paired files to the field and back on ${surface}`, async ({ page, browserName }) => {
      const { added, field } = await twoFiles(page, surface)
      await page.mouse.move(0, 0)
      await expect(page.locator('.toast')).toHaveCount(0, { timeout: 13_000 })
      const touch = browserName === 'chromium' ? await page.context().newCDPSession(page) : null
      const reach = async (target: Locator, direction: 1 | -1) => {
        for (let attempt = 0; attempt < 10 && !(await insideChat(target)); attempt += 1) {
          const { x, y } = await page.evaluate((sign) => {
            const main = document.querySelector('.m-main')?.getBoundingClientRect()
            if (!main) throw new Error('missing Chat')
            const x = main.left + main.width / 2
            // Start inside the cards, clear of buttons. A positive stroke takes the finger down.
            for (let inset = 12; inset < main.height - 180; inset += 8) {
              const y = sign > 0 ? main.top + inset : main.bottom - inset
              const n = document.elementFromPoint(x, y)
              if (n?.closest('.m-attachments') && !n.closest('button')) return { x, y }
            }
            throw new Error('no visible file to start a swipe')
          }, direction)
          const distance = direction * 170
          if (touch) {
            await touch.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x, y }] })
            for (let step = 1; step <= 6; step += 1) {
              await touch.send('Input.dispatchTouchEvent', {
                type: 'touchMove', touchPoints: [{ x, y: y + distance * step / 6 }]
              })
            }
            // Rest the finger before release so a fling cannot skip the next control.
            await page.waitForTimeout(160)
            await touch.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] })
          } else {
            await page.mouse.move(x, y)
            await page.mouse.wheel(0, -distance)
          }
          await page.waitForTimeout(100)
        }
        expect(await insideChat(target), `the scroll reaches ${String(target)}`).toBe(true)
      }
      const chat = page.getByRole('tab', { name: 'Chat', exact: true })
      await reach(chat, 1)
      await reach(page.getByRole('button', { name: /^Remove shown[.]pdf/ }), -1)
      await reach(page.getByRole('button', { name: /^Remove later[.]pdf/ }), -1)
      await reach(field, -1)
      await reach(chat, 1)
      expect(await insideChat(page.getByRole('tab', { name: 'Terminal', exact: true }))).toBe(true)
      await expect(field).toHaveValue('check the draft')
      await expect(added).toHaveCount(2)
      await touch?.detach()
    })
  })

  test.describe(`motion of a file sent to a paired host on ${surface}`, () => {
    test('moves the bar and brings the card in, and with reduced motion does neither', async ({ page }) => {
      await openComposer(page, surface)
      const key = await pickFile(page)
      await page.evaluate((id) => {
        window.krTestHost?.pairedUploads.progress(id, 3, 12)
      }, key)
      await expect(page.getByTestId('upload-line')).toHaveText('Sending, 25%')
      const fill = page.locator('.m-progress-fill')
      const card = page.locator('.m-upload')
      const styles = () =>
        page.evaluate(() => {
          const bar = getComputedStyle(document.querySelector('.m-progress-fill') as Element)
          const box = getComputedStyle(document.querySelector('.m-upload') as Element)
          return {
            fill: [bar.transitionProperty, bar.transitionDuration, bar.transitionTimingFunction],
            card: box.transitionProperty
          }
        })
      expect(await styles()).toEqual({
        fill: ['transform', '0.2s', 'linear'],
        card: 'opacity, transform, border-color'
      })
      await expect(fill).toHaveCSS('transform-origin', /^0px /)

      await page.emulateMedia({ reducedMotion: 'reduce' })
      // No transition at all on the bar, and the card changes its border colour and nothing that moves.
      expect(await styles()).toEqual({ fill: ['none', '0s', 'ease'], card: 'border-color' })
      await expect(card).toBeVisible()
    })
  })
}

test.describe('a published file after the session reopens', () => {
  test.use({ hasTouch: true })

  test('a cancelled touch on Add to draft binds nothing until a separate tap', async ({ page, browserName }) => {
    test.skip(browserName !== 'chromium', 'Only Chromium exposes an external touch cancellation in Playwright.')
    test.setTimeout(60_000)
    const { attach, added, field } = await twoFiles(page, 'ios')
    await expect(added).toHaveCount(2)
    await page.setViewportSize({ width: 402, height: 874 })
    const { session, original } = await page.evaluate(() => {
      const uploads = window.krTestHost!.pairedUploads
      const id = uploads.started[0]?.sessionId
      if (!id) throw new Error('Missing session')
      const kept = uploads.kept.bind(uploads)
      const original = kept(id)
      const prior = original.draftId
      // The last edit is unconfirmed. Both earlier files remain on this draft.
      uploads.kept = (key) => {
        const draft = kept(key)
        return draft.draftId === prior ? { ...draft, revision: null } : draft
      }
      return { session: id, original }
    })
    await attach.click()
    await page.locator('input[type="file"][accept="*/*"]').setInputFiles({
      name: 'next.pdf', mimeType: 'application/pdf', buffer: Buffer.from('third file')
    })
    await expect.poll(() => page.evaluate(() => window.krTestHost?.pairedUploads.started.length)).toBe(3)
    await page.evaluate(() => {
      const uploads = window.krTestHost!.pairedUploads
      uploads.finish(uploads.started[2].key)
    })
    const hide = page.getByRole('button', { name: 'Hide this file, next.pdf' })
    await expect(hide).toBeEnabled()
    await expect(page.locator('.toast')).toHaveCount(0, { timeout: 15_000 })
    await hide.tap()
    await page.getByRole('button', { name: /^Back to sessions/ }).tap()
    await page.getByRole('button', { name: /Session 1/ }).tap()
    await page.getByRole('tab', { name: 'Chat', exact: true }).tap()
    const add = page.getByRole('button', { name: 'Add to draft', exact: true })
    await expect(add).toBeEnabled()
    const retained = page.locator('.m-upload[data-phase="bound"]')
    const unchanged = async () => {
      await expect(retained.locator('.m-attachment-name')).toHaveText(['shown.pdf', 'later.pdf'])
      await expect(retained.getByTestId('upload-line')).toHaveText(['Draft status unknown', 'Draft status unknown'])
      await expect(added).toHaveCount(0)
    }
    await unchanged()
    await expect(page.locator('.toast')).toHaveCount(0, { timeout: 15_000 })
    await add.scrollIntoViewIfNeeded()
    await expect.poll(() => insideChat(add)).toBe(true)
    const point = await add.evaluate((node) => {
      const box = node.getBoundingClientRect()
      return { x: box.left + box.width / 2, y: box.top + box.height / 2 }
    })
    const events = await add.evaluateHandle((node) => {
      const seen: string[] = []
      for (const type of ['pointerdown', 'pointercancel', 'pointerup', 'click']) {
        node.addEventListener(type, (event) => seen.push(event.isTrusted ? type : 'untrusted'), { passive: true })
      }
      return seen
    })
    const state = () => page.evaluate((id) => {
      const host = window.krTestHost!
      const uploads = host.pairedUploads
      return {
        draft: uploads.kept(id), pending: uploads.open(), uploads: uploads.started.length,
        binds: uploads.binds.length, ends: uploads.ended.length, sends: host.promptParams.length + host.queuedParams.length
      }
    }, session)
    const before = await state()
    expect(original.revision).not.toBeNull()
    expect(original.attachments).toHaveLength(2)
    expect(before.draft).toEqual({ ...original, revision: null })
    expect(before).toMatchObject({ uploads: 3, binds: 3, ends: 0, sends: 0, pending: [{ fileName: 'next.pdf' }] })
    const touch = await page.context().newCDPSession(page)
    try {
      await touch.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [point] })
      await touch.send('Input.dispatchTouchEvent', { type: 'touchCancel', touchPoints: [] })
    } finally {
      await touch.detach()
    }
    // Leave time for a compatibility click. A cancelled press must not produce one.
    await page.waitForTimeout(400)
    expect(await events.jsonValue()).toEqual(['pointerdown', 'pointercancel'])
    expect(await state()).toEqual(before)
    await expect(add).toBeEnabled()
    await page.touchscreen.tap(point.x, point.y)
    await expect(page.getByRole('button', { name: 'Add again', exact: true })).toBeEnabled()
    expect(await events.jsonValue()).toEqual(['pointerdown', 'pointercancel', 'pointerdown', 'pointerup', 'click'])
    expect(await state()).toEqual({ ...before, binds: before.binds + 1 })
    await unchanged()
    await expect(field).toHaveValue('check the draft')
  })
})
