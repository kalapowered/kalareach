/**
 * The phone's composer carries the desktop composer's controls (KR-REQ-13.12): the agent's slash
 * commands, and Interrupt, Steer and Queue, each a touch target the screen holds, in a real engine
 * and at the sizes of an iPhone and of an Android phone, the narrowest of them included.
 *
 * The scripted host's agent is running a turn, which is what offers Steer and Interrupt. A case
 * waits only for the conversation, so that at a build without the controls each case fails at its
 * own assertion and not in the set-up they share.
 */

import { expect, test, type Locator, type Page } from '@playwright/test'
import { Buffer } from 'node:buffer'
import { platform } from 'node:os'

import { RECORD_VERSION, SUBMISSIONS_KEY } from '../src/mobile/model/store'
import type { Submission } from '../src/model/receipts'
import { PRESENTATION_DEADLINE } from './bounds'
import { screenshotPath } from './evidence'
import { LARGEST, withSystemTextScale } from './phone-sizes'
import { androidWindow, bringAboveKeyboard, expectCaretInView, expectKeyboardDown, keyboard } from './keyboard'
import { overrunning } from './layout'

// A control that is not there fails its case at once, at the line that asks for it.
test.use({ actionTimeout: 5_000 })

// A page error (an exception that nothing catches, such as React's limit on nested updates, which takes the whole
// screen away) fails the case that met it, whatever that case asserts. ONE notice is allowed, by its whole text: the
// browser's own 'ResizeObserver loop completed with undelivered notifications.' It is no exception of the page: an
// observer's callback changed a layout that it observes, and the browser delivers the rest one frame later. A loop
// through the observers is not caught here but by the cases' steady reads, which compare the page's state over a moment.
// The count of the notices that a case met is printed under OBSERVER-NOTICE.
const OBSERVER_NOTICE = 'ResizeObserver loop completed with undelivered notifications.'
const pageErrors = new WeakMap<Page, string[]>()
const observerNotices = new WeakMap<Page, number>()
test.beforeEach(({ page }) => {
  const seen: string[] = []
  pageErrors.set(page, seen)
  page.on('pageerror', (error) => {
    if (error.message === OBSERVER_NOTICE) {
      observerNotices.set(page, (observerNotices.get(page) ?? 0) + 1)
      return
    }
    seen.push(error.message.slice(0, 200))
  })
})
test.afterEach(({ page }) => {
  const noticed = observerNotices.get(page) ?? 0
  if (noticed > 0) console.log(`OBSERVER-NOTICE ${test.info().project.name}, ${test.info().title}: ${String(noticed)}`)
  expect(pageErrors.get(page) ?? [], 'uncaught page errors during the case').toEqual([])
  // The allowance is bounded: a loop through the observers would bring the notice again and again, so a case that met
  // it more than four times fails.
  expect(noticed, 'notices of the browser about its observers during the case (at most four are allowed)').toBeLessThanOrEqual(4)
})

/**
 * The keys that move between controls. WebKit on a Mac stops at text fields with a plain Tab and
 * moves between every control with Option+Tab; every other engine moves between them with Tab.
 */
function tabKeys(): { readonly forward: string; readonly back: string } {
  const option = test.info().project.name === 'webkit' && platform() === 'darwin'
  return option ? { forward: 'Alt+Tab', back: 'Alt+Shift+Tab' } : { forward: 'Tab', back: 'Shift+Tab' }
}

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** The phone sizes: both platforms at a common size and at their narrowest and shortest. */
const PHONES = [
  { surface: 'ios', label: 'iOS 390 by 844', width: 390, height: 844, target: 44, keyboard: 336 },
  { surface: 'ios', label: 'iOS 320 by 568', width: 320, height: 568, target: 44, keyboard: 260 },
  { surface: 'android', label: 'Android 360 by 800', width: 360, height: 800, target: 48, keyboard: 320 },
  { surface: 'android', label: 'Android 320 by 640', width: 320, height: 640, target: 48, keyboard: 260 }
] as const

type Phone = (typeof PHONES)[number]

/** A window too short for much more than the composer and a few lines of the conversation. */
const SHORT = { height: 480 } as const

/** Where a screenshot for the evidence goes. */
function shot(name: string): string {
  return screenshotPath(`kr-companion-phone-composer-${name}-${test.info().project.name}`)
}

/** Opens the session on the phone and waits for its conversation, which is read with its agent. */
async function openSession(page: Page, phone: Phone): Promise<void> {
  await page.setViewportSize({ width: phone.width, height: phone.height })
  await page.goto(`/harness.html?surface=${phone.surface}&session=${SESSION}`)
  // A session whose conversation the host serves opens on Chat; the press makes sure of it.
  await page.getByRole('tab', { name: 'Chat' }).click()
  await expect(page.getByText('Looking into why the reconnect test is flaky.')).toBeVisible()
  await expect(page.getByLabel('Message this session')).toBeVisible()
}

/** The room the session adds under the composer, beyond the keyboard's own lift, so that the field rests on the keyboard's top edge. */
async function liftOf(page: Page): Promise<number> {
  return page.locator('.m-session').evaluate((node) => parseFloat(node.style.getPropertyValue('--lift-more')) || 0)
}

/**
 * How many pixels of each control lie outside what a person sees of it: past the window, behind a
 * keyboard that covers `covered` pixels, or outside a box around it that clips what it holds. It is
 * read once the layout is steady: every control's box and the pixels it lacks have been the same
 * over two frames in a row, and for longer than the session takes to settle after a keyboard
 * (`SETTLE_MS`, 150 ms, in the view), which moves the field again once nothing has changed for that
 * long. A reading taken at the first moment it passes would be one the layout leaves a moment later.
 */
async function hiddenOf(page: Page, controls: readonly Locator[], covered = 0): Promise<number[]> {
  const nodes = await Promise.all(controls.map((control) => control.elementHandle()))
  return page.evaluate(
    ({ elements, inset, still }) =>
      new Promise<number[]>((resolve, reject) => {
        const outside = (node: Element): number => {
          const box = node.getBoundingClientRect()
          let top = 0
          let bottom = window.innerHeight - inset
          let left = 0
          let right = window.innerWidth
          for (let around = node.parentElement; around !== null; around = around.parentElement) {
            const style = getComputedStyle(around)
            if (style.overflowY === 'visible' && style.overflowX === 'visible') continue
            const clip = around.getBoundingClientRect()
            top = Math.max(top, clip.top)
            bottom = Math.min(bottom, clip.bottom)
            left = Math.max(left, clip.left)
            right = Math.min(right, clip.right)
          }
          const lacking =
            Math.max(0, top - box.top) +
            Math.max(0, box.bottom - bottom) +
            Math.max(0, left - box.left) +
            Math.max(0, box.right - right)
          return Math.round(lacking * 10) / 10
        }
        const read = () =>
          elements.map((node) => {
            const box = node.getBoundingClientRect()
            return [box.top, box.bottom, box.left, box.right, outside(node)].join(',')
          })
        const begun = performance.now()
        let last = read().join('|')
        let changedAt = begun
        let framesSame = 0
        const frame = () => {
          const now = read().join('|')
          if (now === last) framesSame += 1
          else {
            last = now
            framesSame = 0
            changedAt = performance.now()
          }
          if (framesSame >= 2 && performance.now() - changedAt >= still) {
            resolve(elements.map(outside))
          } else if (performance.now() - begun > 4_000) {
            reject(new Error('the layout did not become steady within four seconds'))
          } else {
            requestAnimationFrame(frame)
          }
        }
        requestAnimationFrame(frame)
      }),
    { elements: nodes, inset: covered, still: SETTLE_MS + 50 }
  )
}

/**
 * The most a control may lack of being whole in view: 1 px, which nobody sees of a 44 px target.
 *
 * What lacks it is the field, above a keyboard, and nothing else; every button stands whole to the
 * pixel. The view scrolls the field onto the keyboard's top edge and adds lift only for what is left
 * beyond a pixel (`LIFT_STOPS_WITHIN` in `MobileSession.tsx`), so the field may lie that far from
 * the edge: 0.3 to 0.4 px is what 360 by 800 and 320 by 640 show. At 320 by 568 in WebKit it is
 * 0.94 px: the field's edge falls at a fraction of a pixel (the bar under the session is 85.5 px),
 * and WebKit keeps a scroll position in whole pixels and leaves 36 of the 36.94 it is given
 * (Chromium rounds to 37, and lacks 0.06 px). No lift closes that rest, so the view adds none for it.
 */
const SHORT_OF_VIEW = 1

/** The longest the view waits after a change of the keyboard before it works out the field's rest again. */
const SETTLE_MS = 150

/** Whether a control is a touch target of the platform's size, as it stands, with no scrolling to it. */
async function expectTouchTarget(control: Locator, target: number): Promise<void> {
  const box = await control.boundingBox()
  expect(box, 'the control has a box').not.toBeNull()
  expect(box?.height ?? 0).toBeGreaterThanOrEqual(target - 0.5)
  expect(box?.width ?? 0).toBeGreaterThanOrEqual(target - 0.5)
}

/** A control whose press area is larger than its box: a press at the edge of a target centred on it lands on it. */
async function expectPressable(page: Page, control: Locator, target: number): Promise<void> {
  const box = await control.boundingBox()
  expect(box, 'the control has a box').not.toBeNull()
  const x = (box?.x ?? 0) + (box?.width ?? 0) / 2
  const y = (box?.y ?? 0) + (box?.height ?? 0) / 2
  const reach = target / 2 - 1
  for (const [dx, dy] of [
    [reach, 0],
    [-reach, 0],
    [0, reach],
    [0, -reach]
  ] as const) {
    const hit = await page.evaluate(
      ([px, py]) => document.elementFromPoint(px, py)?.closest('[role="switch"]')?.id ?? null,
      [x + dx, y + dy] as const
    )
    expect(hit, `what a press ${dx}, ${dy} from the centre lands on`).toBe(await control.getAttribute('id'))
  }
}

/** Whether every one of `controls` stands whole in what a person sees, none scrolled to, all at once. */
async function expectInView(page: Page, controls: readonly Locator[], covered = 0): Promise<void> {
  for (const control of controls) await expect(control).toBeVisible()
  const lacking = await hiddenOf(page, controls, covered)
  controls.forEach((control, index) => {
    expect(lacking[index], `pixels of ${String(control)} that a person does not see`).toBeLessThanOrEqual(SHORT_OF_VIEW)
  })
}

/** The time after Stop or Send takes the place of the other during which a press that begins commits nothing (the session's settle time, with room for a slow machine). */
const SLOT_SETTLE_MS = 650

/** The text sizes of the round's cases: the ordinary one, 150 per cent and the largest. */
const SIZES = [
  ['the ordinary text size', '100%'],
  ['150 per cent text', '150%'],
  ['the largest text', '312%']
] as const

/** The names of the two sheets that the composer's openers open (each is the look's sheet, a dialog). */
const ATTACH_SHEET = 'Attach a photo or file'
const SEND_SHEET = 'More ways to send'

/** The longest a sheet takes to come to rest or to leave, with room for a slow machine. */
const SHEET_MS = 3_000

/** Waits until the named sheet stands at its place: its spring has ended and nothing of its travel is left. */
async function sheetAtRest(page: Page, name: string): Promise<void> {
  const sheet = page.getByRole('dialog', { name })
  await expect(sheet).toBeVisible()
  // A sheet has no offset before its spring's first frame, so a read of the offset can pass while it is still to travel:
  // the sheet's own mark says that it has arrived.
  await expect(sheet).toHaveAttribute('data-presentation', 'here', { timeout: PRESENTATION_DEADLINE })
  await expect
    .poll(
      () =>
        sheet.evaluate((node) => {
          const transform = getComputedStyle(node).transform
          return transform === 'none' ? 0 : new DOMMatrix(transform).m42
        }),
      { message: `the offset of the ${name} sheet from its place`, timeout: SHEET_MS }
    )
    .toBe(0)
}

/**
 * Records what a press on `opener` does in the page, so that a sheet that does not stand says why: each pointer, mouse,
 * click and focus event and each resize of the visual viewport, with the time since the record began and where the
 * control lay, how far the shell's scroll and the keyboard's measure stood; and each time a dialog came into the page
 * or left it. The function that is returned gives the record.
 */
async function watchPress(page: Page, opener: Locator): Promise<() => Promise<string>> {
  await opener.evaluate((node) => {
    const held = window as typeof window & { stopPressRecord?: () => void; pressRecord?: string[] }
    held.stopPressRecord?.()
    const lines: string[] = []
    const began = performance.now()
    const named = (target: EventTarget | null): string =>
      target instanceof Element ? `${target.tagName.toLowerCase()}.${target.getAttribute('class') ?? ''}` : 'not an element'
    const stand = (): string => {
      const at = node.getBoundingClientRect()
      const keyboard = getComputedStyle(document.documentElement).getPropertyValue('--keyboard').trim()
      const main = document.querySelector('.m-main')?.scrollTop ?? Number.NaN
      return `control ${at.left.toFixed(1)},${at.top.toFixed(1)} ${at.width.toFixed(1)}x${at.height.toFixed(1)}, main scrolled ${main.toFixed(1)}, keyboard ${keyboard}, expanded ${String(node.getAttribute('aria-expanded'))}, focus on ${named(document.activeElement)}`
    }
    const note = (what: string): void => {
      if (lines.length < 60) lines.push(`${(performance.now() - began).toFixed(0)} ms ${what}; ${stand()}`)
    }
    const types = ['pointerdown', 'mousedown', 'pointerup', 'mouseup', 'click', 'focusin', 'focusout'] as const
    const heard = (event: Event): void => {
      note(`${event.type} on ${named(event.target)}`)
    }
    for (const type of types) document.addEventListener(type, heard, true)
    const viewport = window.visualViewport
    const resized = (): void => {
      note('the visual viewport resized')
    }
    viewport?.addEventListener('resize', resized)
    const holdsDialog = (part: Node): boolean =>
      part instanceof Element && (part.matches('[role="dialog"]') || part.querySelector('[role="dialog"]') !== null)
    const watcher = new MutationObserver((records) => {
      for (const record of records) {
        if (Array.from(record.addedNodes).some(holdsDialog)) note('a dialog came into the page')
        if (Array.from(record.removedNodes).some(holdsDialog)) note('a dialog left the page')
      }
    })
    watcher.observe(document.body, { childList: true, subtree: true })
    held.stopPressRecord = () => {
      for (const type of types) document.removeEventListener(type, heard, true)
      viewport?.removeEventListener('resize', resized)
      watcher.disconnect()
    }
    held.pressRecord = lines
    note('the record begins')
  })
  return () =>
    page.evaluate(() => (window as typeof window & { pressRecord?: string[] }).pressRecord?.join('\n') ?? 'no record')
}

/** Whether the stand-in keyboard is down: the visual viewport has the height of the window. */
async function keyboardIsDown(page: Page): Promise<boolean> {
  return page.evaluate(
    () => window.visualViewport !== null && Math.abs(window.visualViewport.height - window.innerHeight) < 0.5
  )
}

for (const phone of PHONES) {
  test.describe(`the phone's composer on ${phone.label}`, () => {
    test.beforeEach(async ({ page }) => {
      await openSession(page, phone)
    })

    test('draws no list under the field for a slash, and the field stays in view above a keyboard', async ({ page }) => {
      const field = page.getByLabel('Message this session')
      await field.focus()
      await keyboard(page, phone.keyboard)
      await field.fill('/')
      await expect(field).toHaveValue('/')
      await expect(page.getByTestId('slash-commands')).toHaveCount(0)
      await expectInView(page, [field], phone.keyboard)
    })

    test('keeps the lift under the composer the same when the field is worked out again over the same keyboard', async ({
      page
    }) => {
      const field = page.getByLabel('Message this session')
      await field.focus()
      await keyboard(page, phone.keyboard)
      await page.waitForTimeout(SETTLE_MS * 4)
      const first = await liftOf(page)
      for (let again = 0; again < 3; again += 1) {
        // The view works the field's rest out again at a resize and at a focus: over the same keyboard it finds the field where it is, and adds nothing.
        await page.evaluate(() => window.dispatchEvent(new Event('resize')))
        await field.blur()
        await field.focus()
        await page.waitForTimeout(SETTLE_MS * 4)
      }
      expect(
        Math.abs((await liftOf(page)) - first),
        'pixels by which the lift under the composer differs after the field was worked out again over the same keyboard'
      ).toBeLessThanOrEqual(1)
    })

    test('has no extra lift under the foot in the terminal view when the keyboard stays up from the conversation, and no frame draws it', async ({
      page
    }) => {
      const field = page.getByLabel('Message this session')
      await field.focus()
      await keyboard(page, phone.keyboard)
      await page.waitForTimeout(SETTLE_MS * 4)
      // A correction that is not zero, as the conversation's lift is where the field cannot be scrolled to rest on the
      // keyboard's edge: it is set on the session, which no measure of the keyboard changes from here on.
      await page.locator('.m-session').evaluate((node) => {
        node.style.setProperty('--lift-more', '24px')
      })
      expect(await liftOf(page), 'the conversation has an extra lift').toBeGreaterThan(0)
      // Every frame from here on records the view and the lift that it draws with.
      await page.evaluate(() => {
        const frames: string[] = []
        const state = window as unknown as { liftFrames: string[]; liftFrame: number }
        state.liftFrames = frames
        const read = () => {
          const session = document.querySelector<HTMLElement>('.m-session')
          if (session !== null) frames.push(`${session.dataset.pane ?? ''}:${session.style.getPropertyValue('--lift-more')}`)
          state.liftFrame = requestAnimationFrame(read)
        }
        read()
      })
      await page.getByRole('tab', { name: 'Terminal' }).click()
      await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
      await page.waitForTimeout(SETTLE_MS * 4)
      const frames = await page.evaluate(() => {
        const state = window as unknown as { liftFrames: string[]; liftFrame: number }
        cancelAnimationFrame(state.liftFrame)
        return state.liftFrames
      })
      expect(
        frames.filter((frame) => frame.startsWith('terminal:') && frame !== 'terminal:'),
        'frames of the terminal view that were drawn with the conversation\'s extra lift'
      ).toEqual([])
      expect(await liftOf(page), 'the terminal view has no extra lift').toBe(0)
      // The foot rests on the keyboard by its own padding and nothing more: what the keyboard covers beyond what lies under the session.
      const padding = await page.locator('.m-session > .m-composer').evaluate((node) => {
        const session = node.parentElement as HTMLElement
        const covered = parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--keyboard')) || 0
        const under = parseFloat(session.style.getPropertyValue('--under-session')) || 0
        return { has: parseFloat(getComputedStyle(node).paddingBottom), needs: Math.max(0, covered - under) }
      })
      expect(Math.abs(padding.has - padding.needs), `the foot's padding is ${String(padding.has)} px where ${String(padding.needs)} px is what the keyboard covers`).toBeLessThanOrEqual(1)
    })

    test('shows Send with the control beside it, and Steer, Queue and Stop in the panel, each a touch target', async ({
      page
    }) => {
      const field = page.getByLabel('Message this session')
      await field.fill('use the other file')
      const send = page.getByRole('button', { name: 'Send', exact: true })
      const more = page.getByRole('button', { name: 'More ways to send' })
      const attach = page.getByRole('button', { name: 'Attach a photo or file' })
      for (const control of [attach, send, more]) {
        await expect(control).toBeVisible()
        await expect(control).toBeEnabled()
        await expectTouchTarget(control, phone.target)
      }
      await expectInView(page, [field, attach, send, more])
      // The three actions that are not Send stand behind the control, none of them on the line.
      await expect(page.getByTestId('composer-steer')).toHaveCount(0)
      await more.click()
      await sheetAtRest(page, SEND_SHEET)
      const items = [
        page.getByTestId('composer-steer'),
        page.getByTestId('composer-queue'),
        page.getByTestId('composer-interrupt')
      ]
      for (const control of items) {
        await expect(control).toBeVisible()
        await expect(control).toBeEnabled()
        await expectTouchTarget(control, phone.target)
        const box = await control.boundingBox()
        expect(box?.x ?? -1).toBeGreaterThanOrEqual(-0.5)
        expect((box?.x ?? 0) + (box?.width ?? 0)).toBeLessThanOrEqual(phone.width + 0.5)
      }
      expect(await overrunning(page, '[data-testid="sheet"]'), 'what runs past the window or its box').toEqual([])
      await page.screenshot({ path: shot(`actions-${phone.surface}-${phone.width}`) })
    })

    test('opens the attach choices from one control, each a touch target', async ({ page }) => {
      const attach = page.getByRole('button', { name: 'Attach a photo or file' })
      await expect(page.getByRole('button', { name: 'Photo library' })).toHaveCount(0)
      await attach.click()
      await sheetAtRest(page, ATTACH_SHEET)
      for (const name of ['Photo library', 'Files']) {
        const choice = page.getByRole('button', { name })
        await expect(choice).toBeVisible()
        await expectTouchTarget(choice, phone.target)
      }
      await expect(page.getByRole('dialog', { name: ATTACH_SHEET })).toBeInViewport()
      await page.keyboard.press('Escape')
      await expect(page.getByRole('button', { name: 'Photo library' })).toHaveCount(0)
    })

    test('has the switch and the one key row under the terminal, all in view with and without a keyboard', async ({
      page
    }) => {
      await page.getByRole('tab', { name: 'Terminal' }).click()
      await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
      const control = page.getByRole('switch', { name: 'Take control' })
      const keys = page.getByRole('group', { name: 'Terminal keys' })
      // The host offers a send, so the composer's short form stands above the keys: one field.
      await expect(page.getByLabel('Message this session')).toHaveCount(1)
      await expectInView(page, [control, keys])
      await expectPressable(page, control, phone.target)
      for (const key of ['Escape', 'Tab']) await expectTouchTarget(keys.getByRole('button', { name: key }), phone.target)
      await expectTouchTarget(keys.getByRole('button', { name: 'More keys and options' }), phone.target)
      // The terminal takes what the dock leaves of the screen.
      const terminal = await page.getByTestId('mobile-terminal').boundingBox()
      // Where the host's statement stands on the thin line, the terminal gives up that line and no more:
      // its own measured height and the dock's gap beside it.
      const thin = await page.locator('.ms-thin').evaluate((node) => {
        const standing = node.querySelector('.ms-thin-statement') !== null
        const gap = parseFloat(getComputedStyle((node.closest('.ms-thin-row') as Element).parentElement as Element).rowGap) || 0
        return standing ? node.getBoundingClientRect().height + gap : 0
      })
      expect(
        terminal?.height ?? 0,
        'the terminal takes the room the dock and the bars leave, less the statement'
      ).toBeGreaterThan(phone.height * 0.3 - thin)
      // A keyboard stands only for a text field: the terminal has one once the person has taken control.
      await control.click()
      await expect(page.getByRole('switch', { name: 'Take control', checked: true })).toBeVisible()
      await page.getByLabel('Type to the program').focus()
      await keyboard(page, phone.keyboard)
      await expectInView(page, [control, keys], phone.keyboard)
      await page.screenshot({ path: shot(`terminal-${phone.surface}-${phone.width}`) })
      await keyboard(page, 0)

      await page.getByRole('button', { name: 'More keys and options' }).click()
      await expect(page.getByRole('group', { name: 'More terminal keys' })).toBeInViewport()
      expect(await overrunning(page, '.ms-tray'), 'what runs past the window or its box').toEqual([])
      await page.keyboard.press('Escape')
      await expect(page.getByRole('group', { name: 'More terminal keys' })).toHaveCount(0)
    })

    test('stops the running turn from the tray of the terminal view', async ({ page }) => {
      await page.getByRole('tab', { name: 'Terminal' }).click()
      await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
      // Stop is the tray's first item: it is not in the page until the tray is open.
      const stop = page.getByTestId('composer-interrupt')
      await expect(stop).toHaveCount(0)
      await page.getByRole('button', { name: 'More keys and options' }).click()
      await expectInView(page, [stop])
      await expectTouchTarget(stop, phone.target)
      await stop.click()
      await expect(stop).toBeHidden()
    })

    test('queues what was written and clears the field, as Send does', async ({ page }) => {
      const field = page.getByLabel('Message this session')
      await field.fill('then run the linter')
      await page.getByRole('button', { name: 'More ways to send' }).click()
      await page.getByTestId('composer-queue').click()
      await expect(field).toHaveValue('')
      await expect(page.locator('.m-composer').getByText('Applied')).toBeVisible()
      await expect(page.getByRole('dialog', { name: SEND_SHEET }), 'the sheet after a choice that closes it').toHaveCount(0)
    })

    test('steers the running turn with what was written and leaves it in the field', async ({ page }) => {
      const field = page.getByLabel('Message this session')
      await field.fill('use the other file')
      await page.getByRole('button', { name: 'More ways to send' }).click()
      await page.getByTestId('composer-steer').click()
      await expect(page.locator('.m-composer').getByText('Applied')).toBeVisible()
      await expect(field).toHaveValue('use the other file')
      await expect(page.getByRole('dialog', { name: SEND_SHEET }), 'the sheet after a choice that closes it').toHaveCount(0)
    })

    test('stops the running turn with Send gone from the empty field, after which Send is back', async ({ page }) => {
      await expect(page.getByRole('button', { name: 'Send', exact: true })).toHaveCount(0)
      await expectTouchTarget(page.getByTestId('composer-interrupt'), phone.target)
      // Stop took Send's place when the host said a turn runs: a tap begun inside the settle time commits nothing.
      await page.waitForTimeout(SLOT_SETTLE_MS)
      await page.getByTestId('composer-interrupt').click()
      await expect(page.locator('.m-composer').getByText('Applied')).toBeVisible()
      await expect(page.getByTestId('composer-interrupt')).toBeHidden()
      await expect(page.getByRole('button', { name: 'Send', exact: true })).toBeVisible()
      await expect(page.getByRole('button', { name: 'More ways to send' })).toBeVisible()
    })
  })
}

/** What the screen says after a press on Send or Stop that the change of the slot dropped. */
const DROPPED = 'That press did nothing: the button had just changed.'

// A page cannot be built to show where a real click lands once the slot's control has been re-made under a
// finger, so the engines show it: the press goes down on Send, the answer changes the slot, the finger lifts.
test(`a press that goes down on Send and lifts on Stop stops nothing, and a press after the settle time stops once, on ${PHONES[0].label}`, async ({
  page
}) => {
  await openSession(page, PHONES[0])
  const field = page.getByLabel('Message this session')
  await field.fill('then run the linter')
  const send = page.getByRole('button', { name: 'Send', exact: true })
  const box = await send.boundingBox()
  expect(box, 'Send has a box').not.toBeNull()
  if (box === null) return
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2)
  await page.mouse.down()
  // The draft is taken from the field while the finger is down, as the host's answer to a send takes it:
  // the field is empty and Stop takes Send's place under the finger.
  await field.fill('')
  const stop = page.getByTestId('composer-interrupt')
  await expect(stop).toBeVisible()
  await page.mouse.up()
  await expect(page.getByTestId('press-dropped')).toHaveText(DROPPED)
  await expect(stop, 'Stop after the finger lifted on it').toBeVisible()
  await expect(page.locator('.m-composer').getByText('Applied')).toHaveCount(0)

  // A press that begins after the settle time is a press on Stop, and stops the turn once.
  await page.waitForTimeout(SLOT_SETTLE_MS)
  await stop.click()
  await expect(page.locator('.m-composer').getByText('Applied')).toBeVisible()
  await expect(stop).toBeHidden()
  await expect(page.getByRole('button', { name: 'Send', exact: true })).toBeVisible()
})

// The same press, with the finger sliding on to Stop before it lifts there: the control that stands where
// the finger lifts is Stop, and the press that began on Send commits nothing on it, and says so.
test(`a press that goes down on Send and slides to Stop before it lifts stops nothing, and says so, on ${PHONES[0].label}`, async ({
  page
}) => {
  await openSession(page, PHONES[0])
  const field = page.getByLabel('Message this session')
  await field.fill('then run the linter')
  const send = page.getByRole('button', { name: 'Send', exact: true })
  const box = await send.boundingBox()
  expect(box, 'Send has a box').not.toBeNull()
  if (box === null) return
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2)
  await page.mouse.down()
  await field.fill('')
  const stop = page.getByTestId('composer-interrupt')
  await expect(stop).toBeVisible()
  const over = await stop.boundingBox()
  expect(over, 'Stop has a box').not.toBeNull()
  if (over === null) return
  await page.mouse.move(over.x + over.width / 2, over.y + over.height / 2)
  await page.mouse.up()
  await expect(page.getByTestId('press-dropped')).toHaveText(DROPPED)
  await expect(stop, 'Stop after the finger lifted on it').toBeVisible()
  await expect(page.locator('.m-composer').getByText('Applied')).toHaveCount(0)

  // A press that begins after the settle time stops the turn once.
  await page.waitForTimeout(SLOT_SETTLE_MS)
  await stop.click()
  await expect(page.locator('.m-composer').getByText('Applied')).toBeVisible()
  await expect(stop).toBeHidden()
})

/** Sets the root text to `size` (a percentage of the base) before the page loads, as a phone that has it opens the page. */
async function atTextSize(page: Page, size: string): Promise<void> {
  await page.addInitScript((percent) => {
    const apply = (): boolean => {
      const root = document.documentElement as HTMLElement | null
      if (root === null) return false
      root.style.fontSize = percent
      return true
    }
    if (!apply()) {
      new MutationObserver((_, observer) => {
        if (apply()) observer.disconnect()
      }).observe(document, { childList: true })
    }
  }, size)
}

/**
 * Whether a hit test at the centre of `item`, once it is scrolled into view, finds that item: the
 * panel it stands in keeps it in reach, and nothing lies over it.
 */
async function reachedAtCentre(item: Locator): Promise<boolean> {
  await item.scrollIntoViewIfNeeded()
  const box = await item.boundingBox()
  if (box === null) return false
  const at = [box.x + box.width / 2, box.y + box.height / 2] as const
  return item.evaluate((node, [x, y]) => document.elementFromPoint(x, y)?.closest('button') === node, at)
}

// KR-REQ-13.12: the attach sheet and the sheet of Send fit the screen at the largest text on the
// narrowest phones: with the keyboard up before the press, the keyboard is down once the sheet
// stands, and the sheet stands whole between the window's top and its foot, inside the left and right
// edges, scrolls inside where its items do not fit, and every item is reached by a hit test at its
// centre after a scroll into view, on the phone's own height and on a short window. No panel is ever
// drawn over or under a keyboard, because no keyboard stands while a sheet is open.
for (const [size, percent] of SIZES) {
for (const phone of [PHONES[1], PHONES[3]]) {
  for (const where of [
    { name: 'on the phone', height: phone.height, covered: 0 },
    { name: 'on a short window', height: SHORT.height, covered: 0 },
    { name: 'with the keyboard up', height: phone.height, covered: phone.keyboard }
  ]) {
    test(`both sheets fit ${where.name} at ${size}, ${phone.label}`, async ({ page }) => {
      await atTextSize(page, percent)
      await page.setViewportSize({ width: phone.width, height: where.height })
      await page.goto(`/harness.html?surface=${phone.surface}&session=${SESSION}`)
      // The switch row stands above both views at every height, a short window too.
      await page.getByRole('tab', { name: 'Chat' }).click()
      const field = page.getByLabel('Message this session')
      await expect(field).toBeVisible()
      await field.fill('use the other file')
      // The keyboard stands while the field has the focus, as it does on a phone.
      if (where.covered > 0) {
        await field.focus()
        await keyboard(page, where.covered)
        expect(await keyboardIsDown(page), 'the keyboard before the press').toBe(false)
      }
      const sheets = [
        {
          name: 'attach',
          opener: page.getByRole('button', { name: 'Attach a photo or file' }),
          title: ATTACH_SHEET,
          items: [page.getByRole('button', { name: 'Photo library' }), page.getByRole('button', { name: 'Files' })]
        },
        {
          name: 'send',
          opener: page.getByRole('button', { name: 'More ways to send' }),
          title: SEND_SHEET,
          items: [page.getByTestId('composer-steer'), page.getByTestId('composer-queue'), page.getByTestId('composer-interrupt')]
        }
      ]
      for (const each of sheets) {
        // A person scrolls the page to the opener where the keyboard and the bar leave it no room in view.
        await each.opener.evaluate((node) => {
          node.scrollIntoView({ block: 'center' })
        })
        const record = await watchPress(page, each.opener)
        await each.opener.click()
        try {
          await sheetAtRest(page, each.title)
        } catch (error) {
          throw new Error(`the ${each.name} sheet does not stand after the press. What the page heard:\n${await record()}`, {
            cause: error
          })
        }
        const sheet = page.getByRole('dialog', { name: each.title })
        // No keyboard stands while a sheet is open: the press took the focus from the field.
        await expect(field).not.toBeFocused()
        await expectKeyboardDown(page, `the keyboard while the ${each.name} sheet stands`)
        const box = await sheet.boundingBox()
        expect(box?.x ?? -1, `the ${each.name} sheet's left edge`).toBeGreaterThanOrEqual(-0.5)
        expect((box?.x ?? 0) + (box?.width ?? 0), `the ${each.name} sheet's right edge`).toBeLessThanOrEqual(
          phone.width + 0.5
        )
        expect(box?.y ?? -1, `the ${each.name} sheet's top edge`).toBeGreaterThanOrEqual(-0.5)
        // The sheet stands whole between the window's top and its foot, with no keyboard over it.
        expect(
          (box?.y ?? 0) + (box?.height ?? 0),
          `the ${each.name} sheet's foot, from the top of the screen: ${JSON.stringify(box)}`
        ).toBeLessThanOrEqual(where.height + 0.5)
        for (const item of each.items) {
          expect(await reachedAtCentre(item), `a hit test at the centre of an item of the ${each.name} sheet`).toBe(true)
        }
        expect(
          await reachedAtCentre(sheet.getByRole('button', { name: 'Close' })),
          `a hit test at the centre of the ${each.name} sheet's close control`
        ).toBe(true)
        await page.keyboard.press('Escape')
        await expect(sheet).toHaveCount(0, { timeout: SHEET_MS })
      }
    })
  }
}
}

/** What a keyboard covers on the narrowest phones in the cases that follow. */
const NARROW_KEYBOARD = 260

/** Whether the centre of `control`, as it stands, lies above a keyboard that covers `covered` pixels and a hit test there finds it. */
async function expectFoundAbove(page: Page, control: Locator, covered: number, what: string): Promise<void> {
  const box = await control.boundingBox()
  expect(box, `${what} is drawn`).not.toBeNull()
  const at = [(box?.x ?? 0) + (box?.width ?? 0) / 2, (box?.y ?? 0) + (box?.height ?? 0) / 2] as const
  const screen = await page.evaluate(() => window.innerHeight)
  expect(at[1], `${what} has its centre above the keyboard`).toBeLessThan(screen - covered)
  const found = await control.evaluate((node, [x, y]) => {
    const hit = document.elementFromPoint(x, y)
    return hit !== null && (hit === node || node.contains(hit))
  }, at)
  expect(found, `a hit test at the centre of ${what} finds it`).toBe(true)
}

// KR-REQ-13.12: the named limit of this screen. At 320 points wide with the largest text and a keyboard
// up, 308 points (a screen of 568) or 460 (a screen of 720) are left to see, which hold neither the bar,
// the line and a sheet together nor more than the line. What holds there and at the two smaller sizes,
// with a field that has text and with an empty one while the turn runs: the line of the field that
// holds the caret stands above the keyboard, Send (with its control) or Stop stands in view above the
// keyboard and a hit test at each centre finds it, and the openers of the attach sheet and of the sheet
// of Send stand whole in view above the keyboard as the page's own scroll leaves them. In the
// conversation the area that holds the foot has `overflow: hidden`: no finger scrolls it, and the page
// alone moves it, to rest the field's line on the keyboard's edge. So what a person sees of an opener
// is what the page leaves once it has settled. Check that first, then ask the browser to centre
// each opener as it can when it moves focus.
for (const [size, percent] of SIZES) {
for (const screen of [
  { surface: 'ios', height: 568 },
  { surface: 'android', height: 720 }
] as const) {
  for (const typed of [true, false]) {
    test(`at 320 wide, ${size} and a keyboard up, the caret's line and ${typed ? 'Send' : 'Stop'} stand in view and the openers are reached, ${screen.surface} ${String(screen.height)} high, ${typed ? 'with text' : 'with an empty field'}`, async ({
      page
    }) => {
      await atTextSize(page, percent)
      await page.setViewportSize({ width: 320, height: screen.height })
      await page.goto(`/harness.html?surface=${screen.surface}&session=${SESSION}`)
      await page.getByRole('tab', { name: 'Chat' }).click()
      const field = page.getByLabel('Message this session')
      await expect(field).toBeVisible()
      if (typed) {
        await field.fill(
          'use the other file, then run the whole suite again with the log on and tell me which test fails first'
        )
      }
      await field.focus()
      await keyboard(page, NARROW_KEYBOARD)
      const send = page.getByRole('button', { name: 'Send', exact: true })
      const more = page.getByRole('button', { name: 'More ways to send' })
      const stop = page.getByTestId('composer-interrupt')
      const attach = page.getByRole('button', { name: 'Attach a photo or file' })
      // The row with Send or Stop is what the layout puts nearest the keyboard, and the opener of the attach sheet stands in it.
      const row = typed ? [attach, send, more] : [attach, stop]
      await expect(typed ? send : stop).toBeVisible()
      await expectInView(page, row, NARROW_KEYBOARD)
      await expectFoundAbove(page, typed ? send : stop, NARROW_KEYBOARD, typed ? 'Send' : 'Stop')
      if (typed) await expectFoundAbove(page, more, NARROW_KEYBOARD, 'the control beside Send')
      await expectFoundAbove(page, attach, NARROW_KEYBOARD, 'the attach opener')
      await expectCaretInView(field, NARROW_KEYBOARD)
      await expect(field).toBeFocused()
      await expectSessionHeader(page, NARROW_KEYBOARD)
      // Browser centring must keep the same controls clear of the keyboard.
      const openers: Array<[string, Locator]> = [['the attach opener', attach]]
      if (typed) openers.push(['the opener of the sheet of Send', more])
      for (const [name, opener] of openers) {
        const seen = await bringAboveKeyboard(opener, NARROW_KEYBOARD)
        expect(seen.lacking, `what of ${name} a person does not see after the scroll`).toBeLessThanOrEqual(SHORT_OF_VIEW)
        expect(seen.found, `a hit test at the centre of ${name} finds it`).toBe(true)
        await expectInView(page, row, NARROW_KEYBOARD)
        await expectFoundAbove(page, typed ? send : stop, NARROW_KEYBOARD, typed ? 'Send' : 'Stop')
        await expect(field).toBeFocused()
        await expectCaretInView(field, NARROW_KEYBOARD)
      }
    })
  }
}
}

// KR-REQ-13.12: with reduced motion each sheet arrives and leaves with no travel, as the look's sheet
// does: it cross-fades in place, so no frame of it lies off its place. Without the preference it
// rises from the foot of the screen and sinks back to it, so some frame of each lies off its place.
// The offset is sampled at every frame from before the press until the sheet has left.
for (const motion of ['reduce', 'no-preference'] as const) {
  test(`each sheet arrives and leaves ${motion === 'reduce' ? 'without' : 'with'} travel when motion is ${motion === 'reduce' ? 'reduced' : 'not reduced'}`, async ({
    page
  }) => {
    await page.emulateMedia({ reducedMotion: motion })
    await page.setViewportSize({ width: 390, height: 844 })
    await page.goto(`/harness.html?surface=ios&session=${SESSION}`)
    await page.getByRole('tab', { name: 'Chat' }).click()
    const field = page.getByLabel('Message this session')
    await expect(field).toBeVisible()
    await field.fill('use the other file')
    // The most that any sheet lay off its place, in pixels, over the frames from now on.
    await page.evaluate(() => {
      const held = window as typeof window & { sheetTravel?: { most: number; frames: number; on: boolean } }
      const record = { most: 0, frames: 0, on: true }
      held.sheetTravel = record
      const frame = (): void => {
        const node = document.querySelector('[data-testid="sheet"]')
        if (node !== null) {
          const transform = getComputedStyle(node).transform
          record.most = Math.max(record.most, Math.abs(transform === 'none' ? 0 : new DOMMatrix(transform).m42))
          record.frames += 1
        }
        if (record.on) requestAnimationFrame(frame)
      }
      requestAnimationFrame(frame)
    })
    const travelled = () =>
      page.evaluate(() => {
        const held = window as typeof window & { sheetTravel?: { most: number; frames: number } }
        return held.sheetTravel ?? { most: -1, frames: 0 }
      })
    for (const [opener, title] of [
      ['Attach a photo or file', ATTACH_SHEET],
      ['More ways to send', SEND_SHEET]
    ] as const) {
      const before = await travelled()
      await page.getByRole('button', { name: opener }).click()
      await sheetAtRest(page, title)
      await page.keyboard.press('Escape')
      await expect(page.getByRole('dialog', { name: title })).toHaveCount(0, { timeout: SHEET_MS })
      const after = await travelled()
      expect(after.frames, `frames in which the ${title} sheet was drawn`).toBeGreaterThan(before.frames)
      if (motion === 'reduce') expect(after.most, `how far a sheet lay off its place with reduced motion`).toBe(0)
      else expect(after.most, `how far a sheet lay off its place with full motion`).toBeGreaterThan(1)
    }
  })
}

/** The longest a press must last to count as a long press on Send (`LONG_PRESS_MS` in the session's folder), with room to spare. */
const LONG_PRESS_MS = 600

/** Where a text field's selection lies. */
async function selectionOf(field: Locator): Promise<[number, number]> {
  return field.evaluate((node) => {
    const area = node as HTMLTextAreaElement
    return [area.selectionStart, area.selectionEnd] as [number, number]
  })
}

/** What has the focus: its test id, else its accessible label, else its tag. */
async function focusedOf(page: Page): Promise<string> {
  return page.evaluate(() => {
    const node = document.activeElement
    if (node === null || node === document.body) return 'nothing'
    return node.getAttribute('data-testid') ?? node.getAttribute('aria-label') ?? node.tagName
  })
}

/** Every key, text and paste the newest raw view took for the program, in order. */
async function programInputs(page: Page) {
  return page.evaluate(() =>
    (window.krTestHost?.terminalViews.at(-1)?.inputs ?? []).filter(
      (input) => input.kind !== 'take' && input.kind !== 'release'
    )
  )
}

/** The colours a control is drawn in: its fill, its words, its border and the ring round it. */
async function coloursOf(control: Locator): Promise<{ fill: string; words: string; border: string; ring: string }> {
  return control.evaluate((node) => {
    const style = getComputedStyle(node)
    return { fill: style.backgroundColor, words: style.color, border: style.borderTopColor, ring: style.outlineColor }
  })
}

/** The accent colour, as the engine computes a colour. */
async function accentColour(page: Page): Promise<string> {
  return page.evaluate(() => {
    const probe = document.createElement('span')
    probe.style.color = 'var(--accent)'
    document.body.append(probe)
    const colour = getComputedStyle(probe).color
    probe.remove()
    return colour
  })
}

/**
 * The centre of a control, read once its bounds have been the same over two frames in a row and for 300 ms: twice the
 * session's settle time after a keyboard (`SETTLE_MS`), and the time that `settled` in the keyboard helper waits. The
 * session moves the field again after a keyboard comes up, so a point read before that can lie off the control when
 * the finger lifts, and a release off the control opens nothing. Where the bounds do not come to rest within four
 * seconds, it fails with the bounds it last read.
 */
async function restingCentre(control: Locator): Promise<{ readonly x: number; readonly y: number }> {
  return control.evaluate(
    (node, still) =>
      new Promise<{ x: number; y: number }>((resolve, reject) => {
        const read = () => {
          const box = node.getBoundingClientRect()
          return { x: box.x + box.width / 2, y: box.y + box.height / 2, box: [box.x, box.y, box.width, box.height].join(',') }
        }
        const begun = performance.now()
        let last = read()
        let changedAt = begun
        let framesSame = 0
        const frame = () => {
          const now = read()
          if (now.box === last.box) framesSame += 1
          else {
            last = now
            framesSame = 0
            changedAt = performance.now()
          }
          if (!node.isConnected) {
            reject(new Error('the control left the page before its bounds came to rest'))
          } else if (framesSame >= 2 && performance.now() - changedAt >= still) {
            resolve({ x: now.x, y: now.y })
          } else if (performance.now() - begun > 4_000) {
            reject(new Error(`the control's bounds did not come to rest within four seconds: ${now.box}`))
          } else {
            requestAnimationFrame(frame)
          }
        }
        requestAnimationFrame(frame)
      }),
    SETTLE_MS * 2
  )
}

/** The ways a person opens a sheet from the composer, each as the page receives it. */
const WAYS =['a tap', 'Enter after Tab', "a screen reader's press", 'a long press'] as const

// KR-REQ-13.12, rule A: every way to open a sheet ends with the focus out of the field, so that the
// keyboard goes; the draft, its selection and its scroll stay. A long press on Send opens the send
// sheet at the release, not while the finger is down.
for (const phone of PHONES) {
  for (const way of WAYS) {
    test(`${way} on an opener leaves the field without the focus and the keyboard down, the draft kept, on ${phone.label}`, async ({
      page
    }) => {
      await openSession(page, phone)
      const field = page.getByLabel('Message this session')
      const draft = 'use the other file, then run the whole suite again'
      const openers =
        way === 'a long press'
          ? [{ control: page.getByRole('button', { name: 'Send', exact: true }), title: SEND_SHEET }]
          : [
              { control: page.getByRole('button', { name: ATTACH_SHEET }), title: ATTACH_SHEET },
              { control: page.getByRole('button', { name: SEND_SHEET }), title: SEND_SHEET }
            ]
      for (const { control, title } of openers) {
        await field.fill(draft)
        await field.evaluate((node) => {
          ;(node as HTMLTextAreaElement).setSelectionRange(4, 9)
        })
        await field.focus()
        await keyboard(page, phone.keyboard)
        expect(await keyboardIsDown(page), 'the keyboard before the press').toBe(false)
        const dialog = page.getByRole('dialog', { name: title })
        if (way === 'a tap') {
          await control.click()
        } else if (way === "a screen reader's press") {
          // An activation with no pointer: the field keeps the focus until the control takes it away.
          await control.dispatchEvent('click')
        } else if (way === 'Enter after Tab') {
          for (let tabs = 0; tabs < 6 && !(await control.evaluate((node) => node === document.activeElement)); tabs += 1) {
            await page.keyboard.press(tabKeys().forward)
          }
          await expect(control).toBeFocused()
          await page.keyboard.press('Enter')
        } else {
          const composer = page.locator('.m-composer')
          if (phone === PHONES[0]) await composer.screenshot({ path: shot(`long-press-resting-${phone.surface}-${phone.width}`) })
          await expect(control, 'the control before the press').not.toHaveAttribute('data-long-press-reached')
          const resting = await coloursOf(control)
          // A finger on the page does not move the focus from the field: only the press events come, and a finger
          // has a point: the centre of the control, where it goes down and where it lifts. A person puts it on a
          // control that has come to rest after the keyboard, so the point is read from its bounds at rest.
          const centre = await restingCentre(control)
          const touch = {
            pointerId: 7,
            isPrimary: true,
            pointerType: 'touch',
            button: 0,
            clientX: centre.x,
            clientY: centre.y
          }
          await control.dispatchEvent('pointerdown', touch)
          await page.waitForTimeout(LONG_PRESS_MS)
          await expect(dialog, 'the sheet while the finger is down').toHaveCount(0)
          // The time is reached: the control shows it, so that a person lifts at the right moment.
          await expect(control, 'the control once the long press time is reached').toHaveAttribute(
            'data-long-press-reached',
            'true'
          )
          await expect(control, 'the look of the next press that commits').not.toHaveAttribute('data-armed')
          await expect(control, 'the ring that the mark draws').toHaveCSS('outline-style', 'solid')
          // The ring alone: the accent colour round a Send that keeps its fill, its words and its border.
          const reached = await coloursOf(control)
          expect(reached.ring, 'the ring is the accent colour').toBe(await accentColour(page))
          expect({ ...reached, ring: '' }, 'the fill, the words and the border of Send while the mark stands').toEqual({
            ...resting,
            ring: ''
          })
          if (phone === PHONES[0]) await composer.screenshot({ path: shot(`long-press-armed-${phone.surface}-${phone.width}`) })
          await expect(field).toBeFocused()
          expect(await keyboardIsDown(page), 'the keyboard while the finger is down').toBe(false)
          // The finger lifts where it went down, and a release off the control opens nothing: a page that moved the
          // control from under the finger is named here, not as a sheet that never came.
          const under = await control.boundingBox()
          expect(
            under !== null &&
              Math.abs(under.x + under.width / 2 - touch.clientX) < under.width / 2 &&
              Math.abs(under.y + under.height / 2 - touch.clientY) < under.height / 2,
            `the finger still lies on the control at the release: the finger at ${String(touch.clientX)}, ${String(touch.clientY)}, the control at ${JSON.stringify(under)}`
          ).toBe(true)
          await control.dispatchEvent('pointerup', touch)
          await expect(control, 'the control once the finger has lifted').not.toHaveAttribute('data-long-press-reached')
          await control.dispatchEvent('click', { detail: 1 })
        }
        await sheetAtRest(page, title)
        await expect(field).not.toBeFocused()
        await expectKeyboardDown(page, `the keyboard once the ${title} sheet stands`)
        await expect(field).toHaveValue(draft)
        expect(await selectionOf(field), 'where the selection lies').toEqual([4, 9])
        await page.keyboard.press('Escape')
        await expect(dialog).toHaveCount(0, { timeout: SHEET_MS })
      }
    })
  }
}

// KR-REQ-13.12, rule A: a sheet has the dialog role and a name, takes the focus at its first control,
// keeps Tab and Shift-Tab inside, and at the close (Escape or its close control) gives the focus to its
// opener, never to the field, so the keyboard does not come back.
for (const phone of PHONES) {
  test(`a sheet takes the focus at its first control, keeps it inside and gives it back to its opener, on ${phone.label}`, async ({
    page
  }) => {
    await openSession(page, phone)
    const field = page.getByLabel('Message this session')
    await field.fill('use the other file')
    for (const title of [ATTACH_SHEET, SEND_SHEET]) {
      const opener = page.getByRole('button', { name: title })
      const dialog = page.getByRole('dialog', { name: title })
      for (const way of ['Escape', 'the close control'] as const) {
        await field.focus()
        await keyboard(page, phone.keyboard)
        await opener.click()
        await sheetAtRest(page, title)
        expect(await focusedOf(page), 'where the focus goes as the sheet opens').toBe('Close')
        const keys = tabKeys()
        for (const key of [keys.forward, keys.back]) {
          for (let step = 1; step <= 6; step += 1) {
            await page.keyboard.press(key)
            expect(
              await dialog.evaluate((node) => node.contains(document.activeElement)),
              `the focus is inside the sheet after ${String(step)} presses of ${key}`
            ).toBe(true)
          }
        }
        if (way === 'Escape') await page.keyboard.press('Escape')
        else await dialog.getByRole('button', { name: 'Close' }).click()
        await expect(dialog).toHaveCount(0, { timeout: SHEET_MS })
        expect(await focusedOf(page), `where the focus goes after ${way}`).toBe(title)
        await expect(field).not.toBeFocused()
        await expectKeyboardDown(page, `the keyboard after ${way}`)
      }
    }
  })

  test(`after Queue, with a turn running, the focus goes to the line of the send's state and the keyboard stays down, on ${phone.label}`, async ({
    page
  }) => {
    await openSession(page, phone)
    const field = page.getByLabel('Message this session')
    await field.fill('then run the linter')
    await field.focus()
    await keyboard(page, phone.keyboard)
    await page.getByRole('button', { name: SEND_SHEET }).click()
    await sheetAtRest(page, SEND_SHEET)
    await page.getByTestId('composer-queue').click()
    await expect(page.getByRole('dialog', { name: SEND_SHEET })).toHaveCount(0, { timeout: SHEET_MS })
    await expect.poll(() => focusedOf(page), { message: 'where the focus goes once the opener is gone' }).toBe('send-state')
    await expect(field).not.toBeFocused()
    await expectKeyboardDown(page, 'the keyboard after Queue')
  })
}

// KR-REQ-13.12, rule A: both sheets stand whole through a turn of the phone, on a short window and at
// the three text sizes, with every item and the close control reached by a hit test after a scroll
// inside the sheet.
for (const [size, percent] of SIZES) {
  for (const phone of [PHONES[1], PHONES[3]]) {
    test(`both sheets stay whole and reachable through a turn of the phone at ${size}, ${phone.label}`, async ({
      page
    }) => {
      await atTextSize(page, percent)
      await page.setViewportSize({ width: phone.width, height: phone.height })
      await page.goto(`/harness.html?surface=${phone.surface}&session=${SESSION}`)
      await page.getByRole('tab', { name: 'Chat' }).click()
      const field = page.getByLabel('Message this session')
      await expect(field).toBeVisible()
      await field.fill('use the other file')
      for (const [title, names] of [
        [ATTACH_SHEET, ['Photo library', 'Files']],
        [SEND_SHEET, ['Steer', 'Queue', 'Stop']]
      ] as const) {
        await field.focus()
        await keyboard(page, phone.keyboard)
        await page.getByRole('button', { name: title }).click()
        await sheetAtRest(page, title)
        const sheet = page.getByRole('dialog', { name: title })
        for (const [width, height] of [
          [phone.height, phone.width],
          [phone.width, phone.height]
        ] as const) {
          await page.setViewportSize({ width, height })
          await sheetAtRest(page, title)
          const box = await sheet.boundingBox()
          expect(box?.x ?? -1, `the ${title} sheet's left edge at ${String(width)} by ${String(height)}`).toBeGreaterThanOrEqual(-0.5)
          expect((box?.x ?? 0) + (box?.width ?? 0), `the ${title} sheet's right edge`).toBeLessThanOrEqual(width + 0.5)
          expect(box?.y ?? -1, `the ${title} sheet's top edge`).toBeGreaterThanOrEqual(-0.5)
          expect((box?.y ?? 0) + (box?.height ?? 0), `the ${title} sheet's foot`).toBeLessThanOrEqual(height + 0.5)
          for (const name of names) {
            const item = sheet.getByRole('button', { name })
            expect(await reachedAtCentre(item), `a hit test at the centre of ${name}`).toBe(true)
          }
          expect(
            await reachedAtCentre(sheet.getByRole('button', { name: 'Close' })),
            'a hit test at the centre of the close control'
          ).toBe(true)
        }
        await page.keyboard.press('Escape')
        await expect(sheet).toHaveCount(0, { timeout: SHEET_MS })
      }
    })
  }
}

// KR-REQ-13.12, rule A: a file picked from the photo library or from Files arrives, and the attach
// sheet, which holds the page's file fields while the system's picker is open, closes only after the pick.
for (const phone of [PHONES[0], PHONES[2]]) {
  for (const choice of ['Photo library', 'Files']) {
    test(`a file from ${choice} arrives and the attach sheet closes only after the pick, on ${phone.label}`, async ({
      page
    }) => {
      await openSession(page, phone)
      await page.getByRole('button', { name: ATTACH_SHEET }).click()
      await sheetAtRest(page, ATTACH_SHEET)
      const dialog = page.getByRole('dialog', { name: ATTACH_SHEET })
      const opened = page.waitForEvent('filechooser')
      await page.getByRole('button', { name: choice, exact: true }).click()
      const chooser = await opened
      // The picker stands over the page, and the sheet is still there with its file fields.
      await expect(dialog).toBeVisible()
      expect(await dialog.locator('input[type="file"]').count(), 'the file fields inside the sheet').toBeGreaterThan(0)
      await chooser.setFiles({ name: 'notes.png', mimeType: 'image/png', buffer: Buffer.from('a picked file') })
      await expect(page.locator('.toast')).toContainText('notes.png')
      await expect(dialog).toHaveCount(0, { timeout: SHEET_MS })
    })
  }
}

// KR-REQ-13.12, rule A (the terminal's own keys are not a panel): in the terminal view a key and the
// tray's opener leave the focus on the program's field, and only the key goes to the program.
for (const phone of PHONES) {
  test(`in the terminal view a key and the tray's opener leave the focus on the program's field, on ${phone.label}`, async ({
    page
  }) => {
    await openSession(page, phone)
    await page.getByRole('tab', { name: 'Terminal' }).click()
    await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
    await page.getByRole('switch', { name: 'Take control' }).click()
    await expect(page.getByRole('switch', { name: 'Take control', checked: true })).toBeVisible()
    const program = page.getByLabel('Type to the program')
    await program.focus()
    await keyboard(page, phone.keyboard)
    // A key is its press and its release: the program takes both, and the release may come a moment
    // after the press ends, so what is counted is each key's press and every other input.
    const taken = async () =>
      (await programInputs(page)).filter((input) => !(input.kind === 'key' && input.event === 'release'))
    const before = (await taken()).length
    await page.getByRole('group', { name: 'Terminal keys' }).getByRole('button', { name: 'Tab' }).click()
    await expect(program).toBeFocused()
    const after = await taken()
    expect(after.length - before, 'the inputs the program took for one key').toBe(1)
    expect(after.at(-1)?.kind, 'what the program took').toBe('key')
    await page.getByRole('button', { name: 'More keys and options' }).click()
    await expect(program).toBeFocused()
    expect((await taken()).length, 'the tray opener sends nothing').toBe(before + 1)
    expect(await keyboardIsDown(page), 'the keyboard after the key and the opener').toBe(false)
  })
}

/** A window with room for the whole composer without a keyboard: the form returns to the whole one when the keyboard goes. */
const ROOMY = { height: 844 } as const

/** A ten-line draft with the caret at the start of its fifth line, put in the field and given the focus. */
async function draftWithCaretInTheMiddle(page: Page): Promise<{ readonly field: Locator; readonly caret: number }> {
  const field = page.getByLabel('Message this session')
  const draft = Array.from({ length: 10 }, (_, index) => `line ${String(index + 1)}`).join('\n')
  const caret = draft.indexOf('line 5')
  await field.fill(draft)
  await field.evaluate((node, at) => {
    ;(node as HTMLTextAreaElement).setSelectionRange(at, at)
  }, caret)
  await field.focus()
  return { field, caret }
}

// KR-REQ-13.12, rule B: the caret's line stays in the field through the change to the short form and
// back, with the caret in the middle of a ten-line draft, in a window with room for the whole form.
for (const phone of PHONES) {
  test(`the caret's line stays in the field through the short form and back, on ${phone.label}`, async ({ page }) => {
    await openSession(page, phone)
    await page.setViewportSize({ width: phone.width, height: ROOMY.height })
    await expect(page.locator('.m-session')).not.toHaveAttribute('data-composer', 'line')
    const { field, caret } = await draftWithCaretInTheMiddle(page)
    for (let again = 0; again < 2; again += 1) {
      await keyboard(page, phone.keyboard)
      await expect(page.locator('.m-session')).toHaveAttribute('data-composer', 'line')
      await expectCaretInView(field, phone.keyboard)
      expect(await selectionOf(field), 'the caret with the keyboard up').toEqual([caret, caret])
      await keyboard(page, 0)
      await expect(page.locator('.m-session')).not.toHaveAttribute('data-composer', 'line')
      await expectCaretInView(field, 0)
      expect(await selectionOf(field), 'the caret with the keyboard gone').toEqual([caret, caret])
    }
  })
}

/**
 * The height of a window on the narrowest phone that is low by the style file's measure, with room to spare.
 *
 * The page counts a window low where the session shows fewer lines of the field's text than `--composer-low-room`
 * (17, `session.css`), each the field's line (`--field-size` 1rem by `--field-leading` 1.45, `mobile.css`: 23.2 points):
 * 394.4 points. A session has no tab bar, and two things take the window's height from it, on iOS at the ordinary text
 * size (`--target` 44, `--chrome-unit` 16, so `--gap-2` is 8, `--gap-4` 16 and `--gap-5` 24):
 * - the session's bar and margin, 63.15: it has `--gap-2` padding above and margin below and has a border of 1; its row is the title's
 *   column, 46.15, which is taller than the 44-point target: the title's one line (`h1` of 21 by 1.15, 24.15) and the
 *   state's line under it (`.m-sessionbar-state` keeps 12 by 1.3 and 0.4 of `--chrome-unit`, 22);
 * - the place, 40: `.m-main` pads `--gap-4` above and, around a session, `--gap-5` below.
 * They take 103.15 points of any window, so the session is 464.85 points high in the window of 568 that the other cases
 * open in, 70.45 over the measure, and the form changes at 497.55; in a window of 475 it is 371.85, 22.55 under. The
 * window keeps a margin of at least 20 points under the measure, so that a change of a few points to the bar does not
 * turn it tall again.
 */
const LOW_WINDOW = 475

// KR-REQ-13.12, rule B: on the narrowest phone a window that is low by the style file's measure gives the
// composer its short form with no keyboard too: the caret's line stays in the field with the keyboard up and
// after it has gone, and the form stays the short one.
test(`the caret's line stays in the field in the short form that a low window keeps, on iOS 320 by ${String(LOW_WINDOW)}`, async ({
  page
}) => {
  const phone = PHONES[1]
  await openSession(page, phone)
  await page.setViewportSize({ width: phone.width, height: LOW_WINDOW })
  await expect(page.locator('.m-session')).toHaveAttribute('data-composer', 'line')
  const { field, caret } = await draftWithCaretInTheMiddle(page)
  for (let again = 0; again < 2; again += 1) {
    await keyboard(page, phone.keyboard)
    await expect(page.locator('.m-session')).toHaveAttribute('data-composer', 'line')
    await expectCaretInView(field, phone.keyboard)
    expect(await selectionOf(field), 'the caret with the keyboard up').toEqual([caret, caret])
    await keyboard(page, 0)
    await expect(page.locator('.m-session')).toHaveAttribute('data-composer', 'line')
    await expectCaretInView(field, 0)
    expect(await selectionOf(field), 'the caret with the keyboard gone').toEqual([caret, caret])
  }
})

/** The phones that the cases of the composer's two forms cross between, each with room for the whole form when tall. */
const CROSSING_PHONES = [PHONES[0], PHONES[2]] as const

/** A tall window made short and tall again, twice: each step crosses the boundary of the composer's two forms. */
const CROSSINGS = ['short', 'tall', 'short', 'tall'] as const

/** Sets the window to the height of one of the composer's two forms and waits until the composer has that form. */
async function inForm(page: Page, phone: Phone, form: (typeof CROSSINGS)[number]): Promise<void> {
  const height = form === 'short' ? SHORT.height : ROOMY.height
  await page.setViewportSize({ width: phone.width, height })
  const session = page.locator('.m-session')
  const message = `the composer's form in a window ${String(height)} points high`
  if (form === 'short') await expect(session, message).toHaveAttribute('data-composer', 'line')
  else await expect(session, message).not.toHaveAttribute('data-composer', 'line')
}

// KR-REQ-13.19: the field is the same element through a tall window made short and tall again, twice: its text and
// its caret stay, and so does the focus, whether it stood on the field or on Send.
for (const phone of CROSSING_PHONES) {
  for (const holder of ['the field', 'Send'] as const) {
    test(`keeps the field, its text, its caret and the focus on ${holder} through the short form and the tall one, on ${phone.label}`, async ({
      page
    }) => {
      await openSession(page, phone)
      await inForm(page, phone, 'tall')
      const { field, caret } = await draftWithCaretInTheMiddle(page)
      const send = page.getByRole('button', { name: 'Send', exact: true })
      const fieldBefore = await field.elementHandle()
      const sendBefore = await send.elementHandle()
      if (holder === 'Send') await send.focus()
      const text = await field.inputValue()
      for (const form of CROSSINGS) {
        await inForm(page, phone, form)
        const at = `in the ${form} form`
        expect(await field.evaluate((node, kept) => node === kept, fieldBefore), `the field ${at} is the one before`).toBe(true)
        expect(await send.evaluate((node, kept) => node === kept, sendBefore), `Send ${at} is the one before`).toBe(true)
        await expect(field, `the field's text ${at}`).toHaveValue(text)
        expect(await selectionOf(field), `the caret ${at}`).toEqual([caret, caret])
        if (holder === 'Send') {
          await expect(send, `the focus ${at}`).toBeFocused()
          await expect(field, `the field has no focus ${at}`).not.toBeFocused()
        } else {
          await expect(field, `the focus ${at}`).toBeFocused()
          await expect(send, `Send has no focus ${at}`).not.toBeFocused()
        }
      }
    })
  }
}

// KR-REQ-13.12, rule A: the keyboard reaches the composer's controls in one order in each form: Attach, Send, then
// the small control, after the field.
for (const phone of CROSSING_PHONES) {
  test(`reaches the field's controls in one order in the short form and in the tall one, on ${phone.label}`, async ({
    page
  }) => {
    await openSession(page, phone)
    await inForm(page, phone, 'tall')
    const field = page.getByLabel('Message this session')
    await field.fill('use the other file')
    for (const form of CROSSINGS) {
      await inForm(page, phone, form)
      await field.focus()
      const reached: string[] = []
      for (let tabs = 0; tabs < 6; tabs += 1) {
        await page.keyboard.press(tabKeys().forward)
        const name = await page.evaluate(() => {
          const node = document.activeElement
          if (!(node instanceof HTMLElement) || node.closest('.m-composer') === null) return null
          return node.getAttribute('aria-label') ?? node.textContent ?? ''
        })
        if (name === null) break
        reached.push(name)
      }
      expect(reached, `the controls that Tab reaches after the field in the ${form} form`).toEqual([
        ATTACH_SHEET,
        'Send',
        SEND_SHEET
      ])
    }
  })
}

// KR-REQ-13.12, rule A: Send's sheet keeps its actions in one order, and the focus on the action that has it,
// through a tall window made short and tall again, twice.
for (const phone of CROSSING_PHONES) {
  test(`keeps the actions of Send's sheet in one order and the focus on the action that has it through both forms, on ${phone.label}`, async ({
    page
  }) => {
    await openSession(page, phone)
    await inForm(page, phone, 'tall')
    await page.getByLabel('Message this session').fill('use the other file')
    await page.getByRole('button', { name: SEND_SHEET }).click()
    await sheetAtRest(page, SEND_SHEET)
    const sheet = page.getByRole('dialog', { name: SEND_SHEET })
    const names = () =>
      sheet
        .getByRole('button')
        .evaluateAll((nodes) => nodes.map((node) => node.getAttribute('aria-label') ?? node.textContent ?? ''))
    const ACTIONS = ['Steer', 'Queue', 'Stop']
    expect((await names()).filter((name) => name !== 'Close'), 'the actions as the sheet opens').toEqual(ACTIONS)
    for (const action of ACTIONS) {
      await sheet.getByRole('button', { name: action, exact: true }).focus()
      for (const form of CROSSINGS) {
        await inForm(page, phone, form)
        await sheetAtRest(page, SEND_SHEET)
        expect(
          (await names()).filter((name) => name !== 'Close'),
          `the actions in the ${form} form with the focus on ${action}`
        ).toEqual(ACTIONS)
        await expect(
          sheet.getByRole('button', { name: action, exact: true }),
          `the focus in the ${form} form`
        ).toBeFocused()
      }
    }
  })
}

// KR-REQ-13.12, rule B: while sending is held back, the first reason stands in one line above the
// composer's row, in view above the keyboard, and Send's description names it.
for (const phone of PHONES) {
  test(`with Send held back, the first reason stands in view above the keyboard and Send's description names it, on ${phone.label}`, async ({
    page
  }) => {
    const unconfirmed: Submission = {
      localId: `local:${SESSION}:1`,
      actionId: null,
      label: 'cargo test',
      text: 'cargo test',
      state: 'unknown',
      createdAtMs: 1,
      error: null
    }
    await page.addInitScript(
      ({ key, record }) => {
        localStorage.setItem(key, JSON.stringify(record))
      },
      { key: SUBMISSIONS_KEY, record: { version: RECORD_VERSION, value: [unconfirmed] } }
    )
    await openSession(page, phone)
    const field = page.getByLabel('Message this session')
    await field.fill('keep going')
    await field.focus()
    await keyboard(page, phone.keyboard)
    const reason = page.locator('.ms-reason-line .ms-reason')
    await expect(reason).toContainText('no confirmed outcome yet')
    await expectInView(page, [reason, field], phone.keyboard)
    const send = page.getByRole('button', { name: 'Send', exact: true })
    await expect(send).toBeDisabled()
    const id = await reason.getAttribute('id')
    expect(id, 'the reason has an id').not.toBeNull()
    expect(await send.getAttribute('aria-describedby'), "Send's description").toContain(id ?? 'no id')
    const reasonBox = await reason.boundingBox()
    const lineBox = await page.locator('.ms-composer-line').boundingBox()
    expect(
      (reasonBox?.y ?? Infinity) + (reasonBox?.height ?? 0),
      'the reason ends above the composer row'
    ).toBeLessThanOrEqual((lineBox?.y ?? -Infinity) + 0.5)
  })
}

// KR-REQ-13.12, rule B: a paste of twenty lines shows the mark of more lines at the field's edge, a
// control of a finger's size; a press on it takes the focus from the field, the keyboard goes and the
// whole field comes back, with nothing sent and nothing changed in the draft.
for (const phone of PHONES) {
  test(`a paste of twenty lines shows the mark of more lines, and the whole field comes back when the keyboard goes, on ${phone.label}`, async ({
    page
  }) => {
    await openSession(page, phone)
    const field = page.getByLabel('Message this session')
    const twenty = Array.from({ length: 20 }, (_, index) => `line ${String(index + 1)}`).join('\n')
    await field.focus()
    await keyboard(page, phone.keyboard)
    await field.fill(twenty)
    const mark = page.getByRole('button', { name: /^\d+ lines\. Show more of the draft$/ })
    await expect(mark).toBeVisible()
    await expect(mark).toHaveText(/^\d+ lines$/)
    await expectTouchTarget(mark, phone.target)
    await expectInView(page, [mark], phone.keyboard)
    // The mark says what its press does: the keyboard goes, and the field then shows more of the draft.
    await expect(mark).toHaveAccessibleDescription('Closes the keyboard.')
    const short = await field.boundingBox()
    await mark.click()
    await expect(field).not.toBeFocused()
    await expectKeyboardDown(page, 'the keyboard after the press on the mark')
    // The mark goes with the keyboard, and the focus goes to the composer's line where it goes after a sheet, never to the page's body.
    expect(
      await page.evaluate(() => {
        const active = document.activeElement
        return active !== null && active !== document.body && active.closest('.m-composer') !== null
      }),
      "the focus stands inside the composer once the mark has gone"
    ).toBe(true)
    await expect(field).toHaveValue(twenty)
    await expect(mark).toHaveCount(0)
    const whole = await field.boundingBox()
    expect(whole?.height ?? 0, "the field's height with the keyboard gone, against the short form's").toBeGreaterThan(
      short?.height ?? Infinity
    )
    await expect(page.getByRole('button', { name: 'Send', exact: true })).toBeVisible()
  })
}

/**
 * A test face for the figure two alone, twice as wide as the system face's, first in the mark's font list: the system
 * face's figures are equal in width, and a face whose figures are not draws '20 lines' wider than '31 lines'. The face is
 * a system sans (the build has no face file of its own), limited to that one character, and `expectWideTwo` reads that it
 * took effect, so that a case never passes on a stand-in that did not load.
 */
async function installWideTwo(page: Page): Promise<void> {
  await page.addStyleTag({
    content: [
      "@font-face { font-family: 'KrWideTwo'; unicode-range: U+0032; size-adjust: 200%;",
      " src: local('Liberation Sans'), local('DejaVu Sans'), local('Arimo'), local('Noto Sans'), local('FreeSans'), local('Arial'), local('Helvetica'); }",
      ".ms-field-more, .ms-field-more * { font-family: 'KrWideTwo', var(--font-ui) !important; }"
    ].join('\n')
  })
}

/** The figure two is at least one and a half times as wide as the figure three in the mark's own font. */
async function expectWideTwo(page: Page): Promise<void> {
  const widths = await page.evaluate(async () => {
    // The face loads when it is first needed: ask for it, then read. A face that cannot load fails the reading below.
    await document.fonts.load("16px 'KrWideTwo'", '2').catch(() => [])
    await document.fonts.ready
    const mark = document.querySelector<HTMLElement>('.ms-field-more')
    if (mark === null) return null
    const wide = (text: string): number => {
      const probe = document.createElement('span')
      probe.style.cssText = 'position:absolute;visibility:hidden;white-space:pre'
      probe.textContent = text
      mark.appendChild(probe)
      const width = probe.getBoundingClientRect().width
      probe.remove()
      return width
    }
    return { two: wide('2222'), three: wide('3333') }
  })
  expect(widths, 'the mark is in the page').not.toBeNull()
  expect(
    (widths?.two ?? 0) / Math.max(1, widths?.three ?? 1),
    `the test face for the figure two took effect (four 2s against four 3s): ${JSON.stringify(widths)}`
  ).toBeGreaterThanOrEqual(1.5)
}

/** What the composer shows at one moment: the mark's label, the count of lines that the field draws, the form, the field's height. */
interface Rest {
  readonly standing: boolean
  readonly label: string | null
  readonly drawn: number | null
  readonly form: string | null
  readonly field: number | null
  readonly mark: boolean
  /** Whether the field shows the whole draft (what it holds is no taller than what it shows). */
  readonly whole: boolean
}

async function readRest(page: Page): Promise<Rest> {
  return page.evaluate(() => {
    const session = document.querySelector('.m-session')
    const area = document.querySelector<HTMLTextAreaElement>('.ms-composer-line .ms-field > textarea')
    const mark = document.querySelector<HTMLElement>('.ms-field-more')
    if (session === null || area === null) {
      return { standing: false, label: null, drawn: null, form: null, field: null, mark: false, whole: true }
    }
    const style = getComputedStyle(area)
    const inner = (parseFloat(style.paddingTop) || 0) + (parseFloat(style.paddingBottom) || 0)
    return {
      standing: true,
      label: mark?.textContent ?? null,
      drawn: Math.round((area.scrollHeight - inner) / parseFloat(style.lineHeight)),
      form: session.getAttribute('data-composer'),
      field: Math.round(area.getBoundingClientRect().height),
      mark: mark !== null,
      whole: area.scrollHeight <= area.clientHeight + 1
    }
  })
}

/**
 * Waits for the layout to rest, then reads the composer twice, a moment apart: the page still stands, the two readings
 * are the same (nothing changes by itself), and a label that stands says the count of lines that the field draws. With
 * `needsMark` (a keyboard is up) a draft that the field does not show whole has its mark: a missing mark does not pass.
 */
async function expectRest(page: Page, where: string, truth = true, needsMark = false): Promise<Rest> {
  await page.waitForTimeout(220)
  const first = await readRest(page)
  await page.waitForTimeout(120)
  const second = await readRest(page)
  expect(first.standing && second.standing, `the page still stands ${where}`).toBe(true)
  expect(second, `the composer rests ${where}: ${JSON.stringify([first, second])}`).toEqual(first)
  if (needsMark && !second.whole) {
    expect(second.mark, `the mark stands where the draft does not fit the field ${where}: ${JSON.stringify(second)}`).toBe(true)
  }
  // A case that says the label itself asks for no reading of its truth here, so that its own assertion is the one that fails.
  if (truth && second.label !== null) {
    expect(second.label, `the label says the count of lines that the field draws ${where}: ${JSON.stringify(second)}`).toBe(
      `${String(second.drawn)} lines`
    )
  }
  return second
}

interface SizedRow {
  readonly frame: number
  readonly size: number
  readonly standing: boolean
  /** The reading at 320 ms after the change, before any second try. */
  readonly early: Omit<Rest, 'standing'> | null
  /** The last two readings, a moment apart: equal where the composer came to rest. */
  readonly first: Omit<Rest, 'standing'> | null
  readonly second: Omit<Rest, 'standing'> | null
  /** The reading 300 ms after an equal pair: the same where the composer is at rest (the second where there was no pair). */
  readonly again: Omit<Rest, 'standing'> | null
  /** How many times the second reading was taken: one where the first two readings were equal. */
  readonly tries: number
}

/** How long a reading waits for the composer to come to rest after a change: a try every 100 ms, twenty tries in all. */
const REST_TRIES = 20

/**
 * Takes the text size (the document's font size, in percent) through `sizes` for each frame width in `frames` (0 leaves
 * the width as it is), in the page, and reads the composer at each: at 320 ms after the change, twice the time the
 * session takes to settle, and again 100 ms later. Where the two readings differ the second is taken again every 100 ms
 * until two in a row are equal, for at most two seconds: the composer comes to rest, and a composer that loops never
 * does. An engine can follow a change of the text's size some tenths of a second late by itself. After an equal pair the
 * composer is read once more 300 ms later and must read the same: a composer that flips between two forms with more than
 * 100 ms between the flips gives two equal readings by chance.
 */
async function sweepSizes(page: Page, frames: readonly number[], sizes: readonly number[]): Promise<SizedRow[]> {
  return page.evaluate(
    async ({ frames: widths, sizes: percents, tries: most }) => {
      const rest = (ms: number): Promise<void> =>
        new Promise<void>((resolve) => {
          setTimeout(resolve, ms)
        })
      const read = (): Omit<Rest, 'standing'> | null => {
        const area = document.querySelector<HTMLTextAreaElement>('.ms-composer-line .ms-field > textarea')
        const session = document.querySelector('.m-session')
        const mark = document.querySelector<HTMLElement>('.ms-field-more')
        if (area === null || session === null) return null
        const style = getComputedStyle(area)
        const inner = (parseFloat(style.paddingTop) || 0) + (parseFloat(style.paddingBottom) || 0)
        return {
          label: mark?.textContent ?? null,
          drawn: Math.round((area.scrollHeight - inner) / parseFloat(style.lineHeight)),
          form: session.getAttribute('data-composer'),
          field: Math.round(area.getBoundingClientRect().height),
          mark: mark !== null,
          whole: area.scrollHeight <= area.clientHeight + 1
        }
      }
      const taken: SizedRow[] = []
      for (const frame of widths) {
        const box = document.querySelector<HTMLElement>('.ms-composer-line .ms-field')
        if (box !== null && frame > 0) {
          box.style.flex = 'none'
          box.style.inlineSize = `${String(frame)}px`
        }
        for (const size of percents) {
          document.documentElement.style.fontSize = `${String(size)}%`
          // Twice the time the session takes to settle after a change (150 ms): the composer fits again once the
          // observers have run and the settle has passed, and a reading before that holds the size before.
          await rest(320)
          const early = read()
          let first = early
          await rest(100)
          let second = read()
          let tries = 1
          // The fit can come late (WebKit, at the narrowest frames): the second reading is taken again until it
          // equals the one before it, at most `most` times; a composer that never rests is read as it stands then.
          while (first !== null && second !== null && tries < most && JSON.stringify(first) !== JSON.stringify(second)) {
            first = second
            await rest(100)
            second = read()
            tries += 1
          }
          // The pair that seems at rest is read once more, 300 ms later: a slow flip between two forms gives two equal
          // readings in a row by chance, and the third tells it.
          let again = second
          if (first !== null && second !== null && JSON.stringify(first) === JSON.stringify(second)) {
            await rest(300)
            again = read()
          }
          taken.push({ frame, size, standing: document.querySelector('.m-session') !== null, early, first, second, again, tries })
          if (first === null || second === null || JSON.stringify(first) !== JSON.stringify(second)) return taken
        }
      }
      document.documentElement.style.fontSize = ''
      return taken
    },
    { frames, sizes, tries: REST_TRIES }
  )
}

// A stable reading must describe the lines on screen without waiting for another edit.
function steadyProblems(rows: readonly SizedRow[], what: string, floor: number): string[] {
  const problems: string[] = []
  for (const row of rows) {
    const at = `${what} at a frame of ${String(row.frame)} px and a text of ${String(row.size)}%`
    if (!row.standing || row.first === null || row.second === null) {
      problems.push(`the page does not stand ${at}: ${JSON.stringify(row)}`)
    } else if (JSON.stringify(row.second) !== JSON.stringify(row.first)) {
      problems.push(`the composer does not rest ${at} after ${String(row.tries)} tries: ${JSON.stringify([row.first, row.second])}`)
    } else if (JSON.stringify(row.again) !== JSON.stringify(row.second)) {
      problems.push(`the composer changed again after it seemed at rest ${at}: ${JSON.stringify([row.second, row.again])}`)
    } else if (row.second.form === 'line' && (row.second.field ?? floor) < floor) {
      problems.push(`the field is lower than its floor of ${String(floor)} px ${at}: ${JSON.stringify(row.second)}`)
    }
    if (row.second !== null) {
      const expected = row.second.whole ? null : `${String(row.second.drawn)} lines`
      if (row.second.label !== expected) {
        problems.push(`the count differs from the text ${at}: ${JSON.stringify(row.second)}`)
      }
    }
    if (problems.length >= 3 || !row.standing) break
  }
  return problems
}

/**
 * Prints each size at which the composer needed more than one try to come to rest, one line each, at most forty for a
 * case: the label and the drawn count are those of the reading at 320 ms, so a run shows how late the fit came. One
 * line before them says how many sizes the sweep held and how long it took, from `began` (a time in milliseconds).
 */
function printLate(rows: readonly SizedRow[], what: string, began: number): void {
  console.log(`SWEEP-TIME ${test.info().project.name}, ${what}: ${String(rows.length)} sizes, ${String(Date.now() - began)} ms`)
  let printed = 0
  for (const row of rows) {
    if (row.tries <= 1) continue
    printed += 1
    if (printed > 40) break
    console.log(
      `LATE-FIT ${test.info().project.name}, ${what}: frame ${String(row.frame)} px, size ${String(row.size)}%, tries ${String(row.tries)}, label ${(row.early?.label ?? '').replace(/\D+/g, '')}, drawn ${String(row.early?.drawn ?? '')}`
    )
  }
}

// KR-REQ-13.12, rule B: a draft on the edge of the text's column comes to rest. The mark's label sets the room the
// text has (the text ends where the mark begins), and the room sets the count in the label. Where the labels of two
// counts differ in width (a face with proportional figures draws '20 lines' wider than '31 lines'), a draft that takes
// 20 lines in the wider room of the narrow label and 31 in the narrower room of the wide one has no count that agrees
// with its own label, and the screen must still stop at one of them. This build's face has figures of equal width, so a
// test face for the one figure two, twice as wide, stands first in the mark's font list (see installWideTwo), as a face
// with a wide two does; the mark's room then follows its number's shape, not only its count of figures. The field's frame
// is set one pixel at a time over a range that crosses the edge in each engine; at each width, once the layout rests,
// the page still stands with its mark, the label does not change over a moment, and it says the count of lines that the
// field draws. The labels met and the widths at which they changed are printed under FIELD-EDGE.
//
// The label comes after the count: the fit runs once the field has its new width, so a slow machine shows the label of
// the width before for longer than a fixed rest. At each width the sweep reads every 80 ms until two readings in a row
// have one label that says the count that the field draws, then reads once more 300 ms later (as `sweepSizes` does) and
// takes the width as at rest only if that reading agrees too; a width that is not at rest within `EDGE_REST_MS` ends
// the sweep and fails with the last readings. A width at rest takes about 460 ms (80, 80 and 300), so the 161 widths
// take about 75 s in the ordinary case. The whole sweep has a budget, `EDGE_BUDGET_MS` (150 s), checked inside the page
// before each width and at each read of a width that is late: where it ends, the sweep returns what it read, with the
// width it had reached, and the case fails with those readings. The budget is
// not 161 times the bound of a width (about 800 s); the case's limit of 240 s stands above the budget with 90 s for
// the set-up. A label that never says the count that the field draws never rests and fails. A label that flips between
// two states that both say the count can still be missed by sampling, as it could before: the confirming read makes
// that less likely and does not rule it out.
const EDGE_REST_MS = 5_000
const EDGE_BUDGET_MS = 150_000

test(`a draft on the edge of the text's column comes to rest with labels of unequal widths, on ${PHONES[1].label}`, async ({
  page
}) => {
  test.setTimeout(240_000)
  const phone = PHONES[1]
  await openSession(page, phone)
  await installWideTwo(page)
  const field = page.getByLabel('Message this session')
  await field.focus()
  await keyboard(page, phone.keyboard)
  await field.fill(Array.from({ length: 20 }, (_, index) => `line ${String(index + 1)}`).join('\n'))
  await expect(page.getByRole('button', { name: /^\d+ lines\. Show more of the draft$/ })).toBeVisible()
  await expectWideTwo(page)
  const { rows, stopped } = await page.evaluate(async ({ bound, budget }) => {
    interface Reading {
      readonly label: string
      readonly drawn: number
    }
    const rest = (ms: number): Promise<void> =>
      new Promise<void>((resolve) => {
        setTimeout(resolve, ms)
      })
    // The label on the mark, and the count of lines that the field draws at the column it has now.
    const read = (): Reading | null => {
      const area = document.querySelector<HTMLTextAreaElement>('.ms-composer-line .ms-field > textarea')
      const mark = document.querySelector<HTMLElement>('.ms-field-more')
      if (area === null || mark === null) return null
      const style = getComputedStyle(area)
      const inner = (parseFloat(style.paddingTop) || 0) + (parseFloat(style.paddingBottom) || 0)
      return { label: mark.textContent ?? '', drawn: Math.round((area.scrollHeight - inner) / parseFloat(style.lineHeight)) }
    }
    // Whether two readings a moment apart have one label and that label says the count that the field draws.
    const agree = (earlier: Reading | null, later: Reading | null): boolean =>
      earlier !== null &&
      later !== null &&
      earlier.label === later.label &&
      earlier.label === `${String(earlier.drawn)} lines` &&
      later.label === `${String(later.drawn)} lines`
    const taken: {
      width: number
      standing: boolean
      rested: boolean
      waited: number
      first: Reading | null
      second: Reading | null
      again: Reading | null
    }[] = []
    // Set where the sweep's budget ends it: the width it had reached, and the time spent.
    let stopped: { width: number; after: number } | null = null
    const began = performance.now()
    const spent = (): boolean => performance.now() - began >= budget
    for (let width = 100; width <= 260; width += 1) {
      const frame = document.querySelector<HTMLElement>('.ms-composer-line .ms-field')
      if (frame === null) {
        taken.push({ width, standing: false, rested: false, waited: 0, first: null, second: null, again: null })
        break
      }
      if (spent()) {
        stopped = { width, after: Math.round(performance.now() - began) }
        break
      }
      frame.style.flex = 'none'
      frame.style.inlineSize = `${String(width)}px`
      const changed = performance.now()
      await rest(80)
      let first = read()
      await rest(80)
      let second = read()
      let again: Reading | null = null
      let rested = false
      while (first !== null && second !== null && performance.now() - changed < bound) {
        if (spent()) {
          stopped = { width, after: Math.round(performance.now() - began) }
          break
        }
        if (agree(first, second)) {
          // A pair that agrees is not yet rest: a label that flips between two states gives such a pair by chance.
          await rest(300)
          again = read()
          if (agree(second, again)) {
            rested = true
            break
          }
          first = second
          second = again
          again = null
        } else {
          await rest(80)
          first = second
          second = read()
        }
      }
      taken.push({
        width,
        standing: document.querySelector('.m-session') !== null,
        rested,
        waited: Math.round(performance.now() - changed),
        first,
        second,
        again
      })
      if (first === null || second === null || !rested) break
    }
    return { rows: taken, stopped }
  }, { bound: EDGE_REST_MS, budget: EDGE_BUDGET_MS })
  // Only the last row can be a bad one: the sweep ends at the first.
  expect(
    stopped,
    `the sweep spent its budget of ${String(EDGE_BUDGET_MS)} ms: it stopped at a frame of ${String(stopped?.width)} px after ${String(stopped?.after)} ms, with ${String(rows.length)} widths read; the last readings: ${JSON.stringify(rows.at(-1))}`
  ).toBeNull()
  const met: string[] = []
  for (const row of rows) {
    const said = JSON.stringify(row)
    expect(
      row.standing && row.first !== null && row.second !== null,
      `the page still stands with its mark at a frame of ${String(row.width)} px (the field's tree gone is the loop's signature): ${said}`
    ).toBe(true)
    if (row.first === null || row.second === null) return
    expect(row.second.label, `the label rests at a frame of ${String(row.width)} px: ${said}`).toBe(row.first.label)
    expect(row.second.label, `the label says the count of lines that the field draws at a frame of ${String(row.width)} px: ${said}`).toBe(
      `${String(row.second.drawn)} lines`
    )
    expect(
      row.rested,
      `the label and the count come to rest, and stay so at a confirming reading, within ${String(EDGE_REST_MS)} ms at a frame of ${String(row.width)} px: ${said}`
    ).toBe(true)
    if (met.at(-1)?.split(' from ')[0] !== row.second.label) met.push(`${row.second.label} from ${String(row.width)} px`)
  }
  console.log(`FIELD-EDGE ${test.info().project.name}, ${phone.label}: labels met over ${String(rows.length)} widths: ${met.join('; ')}`)
  expect(met.length, `the sweep crosses the edge between two counts: ${met.join('; ')}`).toBeGreaterThanOrEqual(2)
})

// KR-REQ-13.12, rule B: the mark's room follows the count of figures in its label and nothing else, so a count that gains
// a figure (9 to 10 lines, 99 to 100) moves the text's room once, and the label still says the lines that the field draws.
// The draft is one letter to a line, so that the count is the same at any column. Up and down through both changes.
test(`the mark's label stays true when the count of lines gains or loses a figure, on ${PHONES[1].label}`, async ({ page }) => {
  test.setTimeout(120_000)
  const phone = PHONES[1]
  await openSession(page, phone)
  const field = page.getByLabel('Message this session')
  await field.focus()
  await keyboard(page, phone.keyboard)
  for (const count of [9, 10, 99, 100, 99, 10, 9]) {
    await field.fill(Array.from({ length: count }, () => 'a').join('\n'))
    const rest = await expectRest(page, `with ${String(count)} lines`, false)
    expect(rest.label, `the label with ${String(count)} lines`).toBe(`${String(count)} lines`)
    expect(rest.drawn, `the lines that the field draws with ${String(count)} lines`).toBe(count)
  }
})

// KR-REQ-13.12, rule B: the field's least height is the same with the mark and without it, so a mark never comes or goes
// by itself. A draft of two lines in the short form, at a text size where two lines are about as high as the least height,
// would be not whole without the mark and whole with it if the mark raised the floor. The text size is taken in steps of a
// half percent over a range that holds that size, with the keyboard up at the smallest phone; at each size the mark and
// the field's height are the same over a moment, and the page stands. Where the mark stands is printed under FLOOR-EDGE.
test(`a draft of two lines at the edge of the field's least height keeps its mark or its absence, on ${PHONES[1].label}`, async ({
  page
}) => {
  // 161 sizes of about 0.72 s each (320, 100 and 300 ms, and the readings), more where a size needs more tries.
  test.setTimeout(300_000)
  const phone = PHONES[1]
  await openSession(page, phone)
  const field = page.getByLabel('Message this session')
  await field.fill('line one\nline two')
  await field.focus()
  await keyboard(page, phone.keyboard)
  const sizes = Array.from({ length: 161 }, (_, index) => 60 + index / 2)
  const began = Date.now()
  const rows = await sweepSizes(page, [0], sizes)
  printLate(rows, 'two lines', began)
  expect(
    steadyProblems(rows, 'with two lines', phone.target + 2),
    'the page stands, the composer rests and the field keeps its floor at every size of the text'
  ).toEqual([])
  const met: string[] = []
  for (const row of rows) {
    const said = `${row.second?.mark === true ? 'mark' : 'no mark'}, field ${String(row.second?.field)} px`
    if (met.at(-1)?.split(' from ')[0] !== said) met.push(`${said} from ${String(row.size)}%`)
  }
  console.log(`FLOOR-EDGE ${test.info().project.name}, ${phone.label}: ${met.join('; ')}`)
  // The next edit must preserve the count too.
  await field.press('x')
  await field.press('Backspace')
  // The draft of two lines does not fit the one line that the field shows at the smallest phone: its mark stands.
  await expectRest(page, 'after a letter typed and taken away at the end of the sizes', true, true)
})

// KR-REQ-13.12, rule B: a keystroke between two widths of the edge changes nothing that breaks the rest. At each width of
// a range around the edge (with the test face for the figure two, as in the sweep above) a letter is typed and taken away
// again, and after each the page stands, the composer rests, and the label says the count of lines that the field draws.
test(`a letter typed and taken away at each width of the edge leaves the composer at rest, on ${PHONES[1].label}`, async ({ page }) => {
  test.setTimeout(240_000)
  const phone = PHONES[1]
  await openSession(page, phone)
  await installWideTwo(page)
  const field = page.getByLabel('Message this session')
  await field.focus()
  await keyboard(page, phone.keyboard)
  await field.fill(Array.from({ length: 20 }, (_, index) => `line ${String(index + 1)}`).join('\n'))
  await expect(page.getByRole('button', { name: /^\d+ lines\. Show more of the draft$/ })).toBeVisible()
  await expectWideTwo(page)
  for (let width = 120; width <= 200; width += 2) {
    await page.evaluate((px) => {
      const box = document.querySelector<HTMLElement>('.ms-composer-line .ms-field')
      if (box === null) return
      box.style.flex = 'none'
      box.style.inlineSize = `${String(px)}px`
    }, width)
    await field.press('x')
    await expectRest(page, `after a letter at a frame of ${String(width)} px`)
    await field.press('Backspace')
    await expectRest(page, `after the letter is taken away at a frame of ${String(width)} px`)
  }
})

// KR-REQ-13.12, rule B: the keyboard closed and raised at widths of the edge. With the keyboard gone the mark goes and the
// whole field returns; raised again the mark comes back with the count of lines that the field draws, at each width.
test(`the keyboard closed and raised at each width of the edge leaves the composer at rest, on ${PHONES[1].label}`, async ({
  page
}) => {
  test.setTimeout(240_000)
  const phone = PHONES[1]
  await openSession(page, phone)
  await installWideTwo(page)
  const field = page.getByLabel('Message this session')
  await field.focus()
  await keyboard(page, phone.keyboard)
  await field.fill(Array.from({ length: 20 }, (_, index) => `line ${String(index + 1)}`).join('\n'))
  await expect(page.getByRole('button', { name: /^\d+ lines\. Show more of the draft$/ })).toBeVisible()
  await expectWideTwo(page)
  for (let width = 120; width <= 200; width += 4) {
    await page.evaluate((px) => {
      const box = document.querySelector<HTMLElement>('.ms-composer-line .ms-field')
      if (box === null) return
      box.style.flex = 'none'
      box.style.inlineSize = `${String(px)}px`
    }, width)
    await keyboard(page, 0)
    const gone = await expectRest(page, `with the keyboard gone at a frame of ${String(width)} px`)
    expect(gone.mark, `no mark with the keyboard gone at a frame of ${String(width)} px`).toBe(false)
    await field.focus()
    await keyboard(page, phone.keyboard)
    const back = await expectRest(page, `with the keyboard raised again at a frame of ${String(width)} px`)
    expect(back.mark, `the mark with the keyboard raised again at a frame of ${String(width)} px`).toBe(true)
  }
})

// Check both directions across the wrapping thresholds. A late fit can settle,
// but the count must agree with the final column before the next keystroke.
test(`a change of the text size on a standing draft at the edge leaves the composer at rest, on ${PHONES[1].label}`, async ({ page }) => {
  test.setTimeout(240_000)
  const phone = PHONES[1]
  await openSession(page, phone)
  await installWideTwo(page)
  const field = page.getByLabel('Message this session')
  await field.focus()
  await keyboard(page, phone.keyboard)
  await field.fill(Array.from({ length: 20 }, (_, index) => `line ${String(index + 1)}`).join('\n'))
  await expect(page.getByRole('button', { name: /^\d+ lines\. Show more of the draft$/ })).toBeVisible()
  await expectWideTwo(page)
  const up = Array.from({ length: 21 }, (_, index) => 90 + index * 2)
  const began = Date.now()
  const rows = await sweepSizes(page, [130, 150, 170], [...up, ...up.slice(0, -1).reverse()])
  printLate(rows, 'text size', began)
  expect(
    steadyProblems(rows, 'on a standing draft', phone.target + 2),
    'the page stands, the composer rests and the field keeps its floor at every size and width'
  ).toEqual([])
  // The next edit must preserve the count too.
  await field.press('x')
  await field.press('Backspace')
  const last = await expectRest(page, 'after a letter typed and taken away at the end of the sizes', true, true)
  expect(last.label, 'the mark stands on the long draft after the letter').not.toBeNull()
})

// KR-REQ-13.12, rule B: the window's height sets the composer's form (the short form where the session shows fewer lines
// of the field's text than the style file's room says) and the form sets the composer's height, which can move what the
// session shows. The window's height is taken up and down in coarse steps (twenty pixels) over a range that holds the
// line, to find where the form changes in each direction (the case fails where the range never crosses it), then up and
// down in steps of two pixels from eighty pixels before the first change to twenty after the last, a band wider than the
// composer's change of height. At each height, once the layout rests, the page still stands and the form and the field's
// height are the same over a moment: the form never changes under a person's eyes. Without a keyboard, and with one over
// the field. Where the form changes going up and going down is printed under FORM-EDGE: where the two differ, a window
// inside that band shows the short or the whole form by the way it was reached.
for (const keyboardUp of [false, true]) {
  test(`the form of the composer rests at each height of a window across the line of the low room, ${keyboardUp ? 'with' : 'without'} a keyboard, on ${PHONES[1].label}`, async ({
    page
  }) => {
    test.setTimeout(240_000)
    const phone = PHONES[1]
    await openSession(page, phone)
    const field = page.getByLabel('Message this session')
    await field.fill(Array.from({ length: 6 }, (_, index) => `line ${String(index + 1)} of the draft`).join('\n'))
    if (keyboardUp) {
      await field.focus()
      await keyboard(page, phone.keyboard)
    }
    const form = (): Promise<{ composer: string | null; field: number; mark: boolean } | null> =>
      page.evaluate(() => {
        const session = document.querySelector('.m-session')
        const area = document.querySelector('.ms-composer-line .ms-field > textarea')
        if (session === null || area === null) return null
        return {
          composer: session.getAttribute('data-composer'),
          field: Math.round(area.getBoundingClientRect().height),
          mark: document.querySelector('.ms-field-more') !== null
        }
      })
    // The form at a height, once the layout rests (the same over a moment), as a short word: the form, how much the field
    // shows (one line, or more) and whether the mark stands.
    const at = async (height: number): Promise<string> => {
      await page.setViewportSize({ width: phone.width, height })
      await page.waitForTimeout(220)
      const first = await form()
      await page.waitForTimeout(120)
      const second = await form()
      expect(first !== null && second !== null, `the page still stands at a window of ${String(height)} px`).toBe(true)
      expect(second, `the form and the field rest at a window of ${String(height)} px: ${JSON.stringify([first, second])}`).toEqual(first)
      return `${second?.composer ?? 'whole'} form, ${(second?.field ?? 0) <= 60 ? 'one line' : 'more lines'}${second?.mark === true ? ', mark' : ''}`
    }
    const heights = (from: number, to: number, step: number): number[] => {
      const out: number[] = []
      for (let height = from; step > 0 ? height <= to : height >= to; height += step) out.push(height)
      return out
    }
    // Where the form first differs from the first height's, going up from the range's foot and going down from 1000.
    // The session fills the window under its own bar, so the line of the low room lies lower than it did between
    // the shell's bars.
    const foot = 300
    let up: number | null = null
    const bottom = await at(foot)
    for (const height of heights(foot + 20, 1000, 20)) {
      if (up === null && (await at(height)) !== bottom) up = height
    }
    let down: number | null = null
    const top = await at(1000)
    for (const height of heights(980, foot, -20)) {
      if (down === null && (await at(height)) !== top) down = height
    }
    expect(up !== null && down !== null, `the range of ${String(foot)} to 1000 px crosses the line of the low room (going up ${String(up)}, going down ${String(down)})`).toBe(true)
    const low = Math.min(up ?? foot, down ?? foot) - 80
    const high = Math.max(up ?? 1000, down ?? 1000) + 20
    // The two-pixel passes, up and then down: the forms met, in order, with the heights at which they began.
    const met: string[] = []
    for (const height of [...heights(low, high, 2), ...heights(high, low, -2)]) {
      const said = await at(height)
      if (met.at(-1)?.split(' from ')[0] !== said) met.push(`${said} from ${String(height)} px`)
    }
    console.log(
      `FORM-EDGE ${test.info().project.name}, ${phone.label}, ${keyboardUp ? 'keyboard up' : 'no keyboard'}: coarse change going up at ${String(up)} px, going down at ${String(down)} px; fine passes from ${String(low)} to ${String(high)} px: ${met.join('; ')}`
    )
  })
}

// KR-REQ-13.12, rule B: the mark of more lines stands beside the field's text inside the field's frame, never over
// it: the text's box ends where the mark begins and the text wraps before it, and the mark is whole inside the frame
// and a finger's size. A draft of six lines (more than the short form shows), with a keyboard up, at the ordinary
// text size on 390 by 844 and at the largest on 320 by 568. The room left to the text is printed under FIELD-MARK.
for (const [phone, percent] of [
  [PHONES[0], '100%'],
  [PHONES[1], '312%']
] as const) {
  test(`the mark of more lines stands beside the field's text and not over it, with the text at ${percent}, on ${phone.label}`, async ({
    page
  }) => {
    await atTextSize(page, percent)
    await openSession(page, phone)
    const field = page.getByLabel('Message this session')
    await field.focus()
    await keyboard(page, phone.keyboard)
    await field.fill(Array.from({ length: 6 }, (_, index) => `line ${String(index + 1)} of the draft`).join('\n'))
    const mark = page.getByRole('button', { name: /^\d+ lines\. Show more of the draft$/ })
    await expect(mark).toBeVisible()
    await expect(mark).toHaveText(/^\d+ lines$/)
    await expectCaretInView(field, phone.keyboard)
    const read = await field.evaluate((area) => {
      const control = area.parentElement?.querySelector('.ms-field-more')
      if (!(area instanceof HTMLTextAreaElement) || control === null || control === undefined) return null
      const frame = area.getBoundingClientRect()
      const own = getComputedStyle(area)
      const sides = (name: 'Left' | 'Right' | 'Top' | 'Bottom') => ({
        border: parseFloat(own.getPropertyValue(`border-${name.toLowerCase()}-width`)) || 0,
        padding: parseFloat(own.getPropertyValue(`padding-${name.toLowerCase()}`)) || 0
      })
      const drawn = control.getBoundingClientRect()
      return {
        frame: { left: frame.left, right: frame.right, top: frame.top, bottom: frame.bottom },
        text: {
          left: frame.left + sides('Left').border + sides('Left').padding,
          right: frame.right - sides('Right').border - sides('Right').padding
        },
        mark: { left: drawn.left, right: drawn.right, top: drawn.top, bottom: drawn.bottom },
        wrapsInside: area.scrollWidth <= area.clientWidth + 1
      }
    })
    expect(read, 'the field and its mark are drawn').not.toBeNull()
    if (read === null) return
    // The text's box ends where the mark begins: no pixel of the mark lies over it.
    expect(read.mark.left, `where the mark begins, against where the text's box ends: ${JSON.stringify(read)}`).toBeGreaterThanOrEqual(read.text.right - 0.5)
    // The mark is whole inside the field's frame, and a finger's size.
    expect(read.mark.left, 'the mark inside the frame, at its start').toBeGreaterThanOrEqual(read.frame.left - 0.5)
    expect(read.mark.right, 'the mark inside the frame, at its end').toBeLessThanOrEqual(read.frame.right + 0.5)
    expect(read.mark.top, 'the mark inside the frame, at its top').toBeGreaterThanOrEqual(read.frame.top - 0.5)
    expect(read.mark.bottom, 'the mark inside the frame, at its foot').toBeLessThanOrEqual(read.frame.bottom + 0.5)
    expect(read.mark.right - read.mark.left, "the mark's width against a finger's size").toBeGreaterThanOrEqual(phone.target - 0.5)
    expect(read.mark.bottom - read.mark.top, "the mark's height against a finger's size").toBeGreaterThanOrEqual(phone.target - 0.5)
    // The words wrap inside the text's box: the field scrolls up and down, never across.
    expect(read.wrapsInside, "the shown line's words wrap inside the text's box").toBe(true)
    console.log(
      `FIELD-MARK ${phone.label} at ${percent}: the room for the text beside the mark is ${String(Math.round((read.text.right - read.text.left) * 10) / 10)} px of a frame ${String(Math.round((read.frame.right - read.frame.left) * 10) / 10)} px wide, the mark is ${String(Math.round((read.mark.right - read.mark.left) * 10) / 10)} px wide`
    )
    await page.screenshot({ path: shot(`lines-mark-${String(phone.width)}x${String(phone.height)}-${percent.replace('%', '')}`) })
  })
}

// KR-REQ-13.12, rule B: the text's room follows the mark's own size. A change of the text size on a standing draft
// makes the mark wider with the count of lines unchanged, and the text must still end where the mark begins.
test(`the text still ends where the mark begins after the text size grows on a standing draft, on ${PHONES[0].label}`, async ({
  page
}) => {
  await openSession(page, PHONES[0])
  const field = page.getByLabel('Message this session')
  await field.focus()
  await keyboard(page, PHONES[0].keyboard)
  await field.fill(Array.from({ length: 6 }, (_, index) => `line ${String(index + 1)} of the draft`).join('\n'))
  const mark = page.getByRole('button', { name: /^\d+ lines\. Show more of the draft$/ })
  await expect(mark).toBeVisible()
  /** How far the mark's start lies beyond the text's end: negative where the mark lies over the text. */
  const clearance = (): Promise<number> =>
    field.evaluate((area) => {
      const found = area.parentElement?.querySelector('.ms-field-more')
      if (found === null || found === undefined) return Number.NaN
      const style = getComputedStyle(area)
      const textRight = area.getBoundingClientRect().right - parseFloat(style.borderInlineEndWidth) - parseFloat(style.paddingInlineEnd)
      return found.getBoundingClientRect().left - textRight
    })
  expect(await clearance(), 'the mark against the text before the text grows').toBeGreaterThanOrEqual(-0.5)
  await page.evaluate(() => {
    document.documentElement.style.fontSize = '312%'
  })
  await page.waitForTimeout(500)
  await expect(mark).toBeVisible()
  expect(await clearance(), 'the mark against the text after the text grows').toBeGreaterThanOrEqual(-0.5)
})

// KR-REQ-13.12, rule B: a press on the mark takes the composition guard's snapshot, as every press that takes the
// focus from the field does: marked text that the engine drops at the blur is put back.
test(`marked text that the engine drops at the press on the mark is put back, on ${PHONES[0].label}`, async ({ page }) => {
  await openSession(page, PHONES[0])
  const field = page.getByLabel('Message this session')
  const twenty = Array.from({ length: 20 }, (_, index) => `line ${String(index + 1)}`).join('\n')
  await field.focus()
  await keyboard(page, PHONES[0].keyboard)
  await field.fill(twenty)
  const mark = page.getByRole('button', { name: /^\d+ lines\. Show more of the draft$/ })
  await expect(mark).toBeVisible()
  // The input method marks the last six letters.
  await field.evaluate((area) => {
    if (!(area instanceof HTMLTextAreaElement)) throw new Error('the field is not a text area')
    area.setSelectionRange(area.value.length, area.value.length)
    area.dispatchEvent(new CompositionEvent('compositionstart', { data: '' }))
  })
  await field.pressSequentially('mornin')
  await field.evaluate((area) => {
    area.dispatchEvent(new CompositionEvent('compositionupdate', { data: 'mornin' }))
  })
  await mark.click()
  // The engine drops the marked text at the blur and says the composition has ended.
  await field.fill(twenty)
  await field.evaluate((area) => {
    area.dispatchEvent(new CompositionEvent('compositionend', { data: '' }))
  })
  await page.waitForTimeout(700)
  expect(await field.inputValue(), 'the draft after the engine dropped the marked text').toBe(`${twenty}mornin`)
})

/** What a finger meets in the composer: the tops of the field, of the controls' row and of the control in the slot, and the height of the line of a dropped press. */
interface Room {
  readonly form: string
  readonly field: number
  readonly row: number
  readonly control: number
  readonly line: number
}

/** The composer's tops and the line's height, read once the layout has been the same over two frames. */
async function roomOf(page: Page): Promise<Room> {
  return page.evaluate(
    () =>
      new Promise<Room>((resolve) => {
        const top = (selector: string): number =>
          document.querySelector(selector)?.getBoundingClientRect().top ?? Number.NaN
        const read = (): Room => {
          const line = document.querySelector('[data-testid="press-dropped"]')
          return {
            form: document.querySelector<HTMLElement>('.m-session')?.dataset.composer ?? 'full',
            field: top('.m-composer textarea:not([data-program-keyboard])'),
            row: top('.ms-composer-actions'),
            control: top('.ms-send > button'),
            line: line === null || (line.textContent ?? '') === '' ? 0 : line.getBoundingClientRect().height
          }
        }
        let latest = read()
        let last = JSON.stringify(latest)
        let still = 0
        let frames = 0
        // Two frames the same in a row end the wait; a layout that never settles ends it after 120 frames.
        const frame = (): void => {
          latest = read()
          const now = JSON.stringify(latest)
          still = now === last ? still + 1 : 0
          last = now
          frames += 1
          if (still >= 2 || frames >= 120) resolve(latest)
          else requestAnimationFrame(frame)
        }
        requestAnimationFrame(frame)
      })
  )
}

function roomSaid(room: Room): string {
  const at = (pixels: number): string => pixels.toFixed(1)
  return `form ${room.form}, field ${at(room.field)}, row ${at(room.row)}, control ${at(room.control)}, line ${at(room.line)}`
}

/** A signed distance in pixels: negative is up. */
function moved(from: number, to: number): string {
  const delta = to - from
  return `${delta > 0 ? '+' : ''}${delta.toFixed(1)}`
}

// A press that goes down on Send, with the slot re-made under the finger and lifted, drops, and the line says so
// in a row of its own. This reads out where the field, the controls' row and the control in the slot stand before
// the line, with it and after the commit that takes it away; it asserts nothing on the numbers.
const LINE_ROOMS = [
  [PHONES[0], 'the ordinary text size', '100%'],
  [PHONES[0], 'the largest text', '312%'],
  [PHONES[1], 'the largest text', '312%']
] as const

for (const [phone, size, percent] of LINE_ROOMS) {
  test(`reads where the controls stand before the line of a dropped press, with it and after the commit, at ${size}, ${phone.label}`, async ({
    page
  }) => {
    await atTextSize(page, percent)
    await openSession(page, phone)
    const field = page.getByLabel('Message this session')
    await field.fill('then run the linter')
    const send = page.getByRole('button', { name: 'Send', exact: true })
    await send.scrollIntoViewIfNeeded()
    const box = await send.boundingBox()
    expect(box, 'Send has a box').not.toBeNull()
    if (box === null) return
    await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2)
    await page.mouse.down()
    await field.fill('')
    const stop = page.getByTestId('composer-interrupt')
    await expect(stop).toBeVisible()
    const before = await roomOf(page)
    await page.mouse.up()
    await expect(page.getByTestId('press-dropped')).toHaveText(DROPPED)
    const during = await roomOf(page)

    // The next press goes down and lifts on Stop with the line in place, and its commit takes the line away.
    await page.waitForTimeout(SLOT_SETTLE_MS)
    await stop.click()
    await expect(page.locator('.m-composer').getByText('Applied')).toBeVisible()
    await expect(stop).toBeHidden()
    await expect(page.getByTestId('press-dropped')).toHaveText('')
    const after = await roomOf(page)

    const tag = `LINE-ROOM ${test.info().project.name}, ${phone.label}, ${size}`
    console.log(`${tag}: before the line: ${roomSaid(before)}`)
    console.log(`${tag}: with the line: ${roomSaid(during)}`)
    console.log(`${tag}: after the commit: ${roomSaid(after)}`)
    console.log(
      `${tag}: with the line the field moves ${moved(before.field, during.field)}, the row ${moved(before.row, during.row)}, the control ${moved(before.control, during.control)}; after the commit they stand ${moved(before.field, after.field)}, ${moved(before.row, after.row)} and ${moved(before.control, after.control)} from where they stood before the line (negative is up)`
    )
  })
}

/** The box of an element, as the page draws it now. */
interface Box {
  readonly x: number
  readonly y: number
  readonly width: number
  readonly height: number
}

/** The boxes of the controls that a finger meets in the composer: the field, the control in the slot, the small control and Attach. */
interface Controls {
  readonly field: Box
  readonly slot: Box
  readonly more: Box
  readonly attach: Box
}

/**
 * The composer's controls, read once their boxes have been the same over two frames in a row (at most 120 frames).
 * A box is where the control stands in the page, whatever the scroll offsets are: the focus that the case's own
 * fills give the field scrolls the page's box, and a scroll of the case's own is no move of a control. It is also
 * the box that the layout gives the control, not the one it is drawn in: a control that is pressed is drawn smaller
 * (the press's own feedback, a scale about its centre), and that is no move either.
 */
async function controlsOf(page: Page): Promise<Controls> {
  return page.evaluate(
    () =>
      new Promise<Controls>((resolve, reject) => {
        const box = (selector: string): Box => {
          const found = document.querySelector(selector)
          if (found === null) throw new Error(`no ${selector} in the page`)
          const drawn = found.getBoundingClientRect()
          // The transform that the control is drawn under (a scale about its centre while it is pressed, and no
          // other), taken off: the layout's box has the same centre and the size before the scale.
          const transform = getComputedStyle(found).transform
          const matrix = transform === 'none' ? new DOMMatrixReadOnly() : new DOMMatrixReadOnly(transform)
          const width = drawn.width / (matrix.a === 0 ? 1 : matrix.a)
          const height = drawn.height / (matrix.d === 0 ? 1 : matrix.d)
          const x = drawn.x + drawn.width / 2 - matrix.e - width / 2
          const y = drawn.y + drawn.height / 2 - matrix.f - height / 2
          let across = 0
          let down = 0
          for (let up = found.parentElement; up !== null; up = up.parentElement) {
            across += up.scrollLeft
            down += up.scrollTop
          }
          return { x: x + across, y: y + down, width, height }
        }
        const read = (): Controls => ({
          field: box('.m-composer textarea:not([data-program-keyboard])'),
          slot: box('.ms-send > button'),
          more: box('.ms-send-more'),
          attach: box('.ms-attach-button')
        })
        try {
          let latest = read()
          let last = JSON.stringify(latest)
          let still = 0
          let frames = 0
          const frame = (): void => {
            try {
              latest = read()
              const now = JSON.stringify(latest)
              still = now === last ? still + 1 : 0
              last = now
              frames += 1
              if (still >= 2 || frames >= 120) resolve(latest)
              else requestAnimationFrame(frame)
            } catch (error) {
              reject(error instanceof Error ? error : new Error(String(error)))
            }
          }
          requestAnimationFrame(frame)
        } catch (error) {
          reject(error instanceof Error ? error : new Error(String(error)))
        }
      })
  )
}

/** Where the words of a dropped press stand, and what a hit test finds at the words' corners and centre once they take a pointer. */
interface Words {
  /** Whether the page draws the words as a box, and what it draws where it does not: a clipped point for a screen reader. */
  readonly drawn: boolean
  readonly standing: {
    readonly width: number
    readonly height: number
    readonly clipped: boolean
    readonly border: string
    readonly shadow: string
    readonly background: string
    readonly display: string
    readonly visibility: string
    readonly ariaHidden: boolean
  }
  /** Where the words stand, or would stand if they were drawn. */
  readonly box: Box
  readonly inView: boolean
  /** Whether the words lie wholly above the composer's top edge, and the room between that edge and the top of what a person sees. */
  readonly aboveComposer: boolean
  readonly room: number
  /** Whether the words are as wide as the composer, whole (no cut, no ellipsis), and the size of their type in pixels. */
  readonly wide: boolean
  readonly whole: boolean
  readonly fontSize: number
  readonly onTop: boolean
  /** What a hit test finds at each of the five points, by tag, class and test id. */
  readonly hits: string
  /**
   * Each control whose visible box overlaps the words' box, by its name and tag: which box was measured (the control's own, or,
   * for a control that takes no pointer itself, those of its parts that do), whether the overlap fills a fingertip (8 points each
   * way) and so is judged, whether a tap at the middle of the overlap reaches the control, whether it finds the words instead,
   * the part of the box that a person can see, the overlap, and what the tap finds there.
   */
  readonly under: readonly {
    readonly name: string
    readonly tag: string
    readonly from: string
    readonly fingertip: boolean
    readonly judged: boolean
    readonly reached: boolean
    readonly takenByWords: boolean
    readonly seen: Box
    readonly overlap: Box
    readonly gave: string
  }[]
}

async function wordsOf(page: Page): Promise<Words> {
  return page.evaluate(() => {
    const words = document.querySelector<HTMLElement>('[data-testid="press-dropped"]')
    if (words === null) throw new Error('no line of a dropped press in the page')
    // What the page draws now: a box, or (where the words do not fit) a clipped point that holds the line for a screen reader.
    const unseen = words.hasAttribute('data-unseen')
    const shown = getComputedStyle(words)
    const standing = {
      width: words.getBoundingClientRect().width,
      height: words.getBoundingClientRect().height,
      clipped: shown.clipPath.startsWith('inset(50%'),
      border: shown.borderTopWidth,
      shadow: shown.boxShadow,
      background: shown.backgroundColor,
      display: shown.display,
      visibility: shown.visibility,
      ariaHidden: words.closest('[aria-hidden="true"]') !== null
    }
    // The words as they would be drawn, to read where they would stand and how high they are: drawn for this reading
    // alone and put away again before it ends.
    words.removeAttribute('data-unseen')
    const at = words.getBoundingClientRect()
    const height = window.visualViewport?.height ?? window.innerHeight
    // Where the words must lie to be whole: inside the window, under the top bar and inside the scroll box that holds the page.
    const top = Math.max(
      document.querySelector('.m-topbar')?.getBoundingClientRect().bottom ?? 0,
      document.querySelector('.m-main')?.getBoundingClientRect().top ?? 0
    )
    const inView =
      at.width > 0 && at.height > 0 && at.top >= top - 0.5 && at.left >= -0.5 && at.right <= window.innerWidth + 0.5 && at.bottom <= height + 0.5
    const composer = document.querySelector('.m-composer')?.getBoundingClientRect()
    const composerTop = composer?.top ?? Number.NaN
    const style = getComputedStyle(words)
    const label = (node: Element | null): string =>
      node === null
        ? 'nothing'
        : `${node.tagName.toLowerCase()}.${String(node.getAttribute('class') ?? '').split(' ')[0]}[${node.getAttribute('data-testid') ?? ''}]`
    // The controls under the words, hit where the words and each control overlap, with the words as the page gives them (no pointer).
    const hits = Array.from(
      document.querySelectorAll<HTMLElement>(
        'button, a[href], input, textarea, select, summary, [role="button"], [role="switch"], [role="tab"], [tabindex]:not([tabindex="-1"])'
      )
    ).flatMap((control) => {
      if (words.contains(control)) return []
      // What a person can see of a box: inside every box that clips what it holds (a scroll box, or one that hides its
      // overflow), and the part of it that the words overlap. A box scrolled out of such a box is not under the words for a
      // person.
      const overlapOf = (start: Element, box: DOMRect) => {
        let seenLeft = box.left
        let seenRight = box.right
        let seenTop = box.top
        let seenBottom = box.bottom
        // A fixed box is clipped by none of them, and an absolute one only by the boxes from its containing block up.
        let passing = false
        for (let held: Element = start; held.parentElement !== null; held = held.parentElement) {
          const where = getComputedStyle(held).position
          if (where === 'fixed') break
          if (where === 'absolute') passing = true
          const holder = held.parentElement
          const holds = getComputedStyle(holder)
          if (passing && holds.position !== 'static') passing = false
          if (passing || (holds.overflowX === 'visible' && holds.overflowY === 'visible')) continue
          const clip = holder.getBoundingClientRect()
          seenLeft = Math.max(seenLeft, clip.left)
          seenRight = Math.min(seenRight, clip.right)
          seenTop = Math.max(seenTop, clip.top)
          seenBottom = Math.min(seenBottom, clip.bottom)
        }
        const left = Math.max(seenLeft, at.left)
        const right = Math.min(seenRight, at.right)
        const upper = Math.max(seenTop, at.top, 0)
        const lower = Math.min(seenBottom, at.bottom, height)
        return {
          seen: { x: seenLeft, y: seenTop, width: seenRight - seenLeft, height: seenBottom - seenTop },
          overlap: { x: left, y: upper, width: right - left, height: lower - upper },
          area: Math.max(0, right - left) * Math.max(0, lower - upper)
        }
      }
      const takesPointer = (node: Element): boolean => getComputedStyle(node).pointerEvents !== 'none'
      // A control that takes no pointer itself (a message's link: it is padded to the least touch size, and its words take
      // the pointer) is as large, for a tap, as its parts that do: the topmost descendants that take one, by their client
      // boxes. A tap on the padded room goes to the text under it, which is not the control's.
      const own = takesPointer(control)
      const parts: Element[] = own
        ? [control]
        : Array.from(control.querySelectorAll('*')).filter(
            (node) => takesPointer(node) && (node.parentElement === control || (node.parentElement !== null && !takesPointer(node.parentElement)))
          )
      const boxes = (own || parts.length === 0 ? [{ part: control, box: control.getBoundingClientRect() }] : parts.flatMap((part) => Array.from(part.getClientRects()).map((box) => ({ part, box })))).filter(
        ({ box }) => box.width >= 2 && box.height >= 2
      )
      // Of the boxes that the words overlap, the one with the most overlap is the control's place under them.
      const measured = boxes
        .map(({ part, box }) => ({ part, ...overlapOf(part, box) }))
        .filter((each) => each.area > 0)
        .sort((one, other) => other.area - one.area)[0]
      if (measured === undefined) return []
      const found = document.elementFromPoint(measured.overlap.x + measured.overlap.width / 2, measured.overlap.y + measured.overlap.height / 2)
      const name = control.getAttribute('aria-label') ?? control.textContent?.trim().slice(0, 40) ?? control.tagName
      // A control that takes no pointer and holds no part that does is no control under the words for a tap: it is named.
      const judgeable = own || parts.length > 0
      return [
        {
          name,
          tag: control.tagName,
          from: own ? 'its own box' : judgeable ? 'the boxes of its parts that take a pointer' : 'none: it takes no pointer and no part of it does',
          // Only an overlap that a fingertip fills is judged for what a tap reaches: a sliver of a control at the edge of
          // a scroll box is named and not judged, as the engines lay text out with their own metrics. That the words take
          // no touch is judged at every overlap.
          fingertip: measured.overlap.width >= 8 && measured.overlap.height >= 8,
          judged: judgeable && measured.overlap.width >= 8 && measured.overlap.height >= 8,
          reached: found !== null && parts.some((part) => part === found || part.contains(found)),
          takenByWords: found !== null && words.contains(found),
          seen: measured.seen,
          overlap: measured.overlap,
          gave: label(found)
        }
      ]
    })
    // Put away again where the page had put them away: the hit test below is of what the page draws.
    if (unseen) words.setAttribute('data-unseen', '')
    // The words take a pointer for the hit test alone: nothing may draw over them at the corners or the middle.
    const kept = words.style.pointerEvents
    words.style.pointerEvents = 'auto'
    // The corners of the words are rounded (9 px): a point 2 px in from a corner lies outside the curve and belongs to
    // what is beneath, so the corner points lie 5 px in, which is inside the curve.
    const points: readonly (readonly [number, number])[] = [
      [at.left + 5, at.top + 5],
      [at.right - 5, at.top + 5],
      [at.left + 5, at.bottom - 5],
      [at.right - 5, at.bottom - 5],
      [at.left + at.width / 2, at.top + at.height / 2]
    ]
    const found = points.map(([x, y]) => document.elementFromPoint(x, y))
    const onTop = found.every((node) => node !== null && words.contains(node))
    const hitsSaid = found.map((node, index) => `${String(index)}:${words.contains(node) ? 'the words' : label(node)}`).join(' ')
    words.style.pointerEvents = kept
    return {
      drawn: !unseen,
      standing,
      box: { x: at.x, y: at.y, width: at.width, height: at.height },
      inView,
      aboveComposer: at.bottom <= composerTop + 0.5,
      room: composerTop - top,
      wide: composer !== undefined && Math.abs(at.width - composer.width) <= 0.5,
      whole:
        words.scrollWidth <= words.clientWidth + 1 &&
        words.scrollHeight <= words.clientHeight + 1 &&
        style.textOverflow !== 'ellipsis' &&
        style.overflow === 'visible',
      fontSize: parseFloat(style.fontSize),
      onTop,
      hits: hitsSaid,
      under: hits
    }
  })
}

/** Whether two boxes are the same box, within half a pixel. */
function sameBox(a: Box, b: Box): boolean {
  return (['x', 'y', 'width', 'height'] as const).every((side) => Math.abs(a[side] - b[side]) <= 0.5)
}

/**
 * Where in the field a tap reaches the field itself, as an offset from its top left corner: its middle where nothing
 * stands over it, else the nearest point of its text on its start side. Try the middle before the other eight points.
 */
async function fieldPoint(page: Page): Promise<{ readonly x: number; readonly y: number; readonly middle: boolean }> {
  return page.evaluate(() => {
    const field = document.querySelector<HTMLElement>('.m-composer textarea:not([data-program-keyboard])')
    if (field === null) throw new Error('no field in the page')
    const box = field.getBoundingClientRect()
    for (const down of [0.5, 0.25, 0.75] as const) {
      for (const across of [0.5, 0.25, 0.1] as const) {
        const x = box.width * across
        const y = box.height * down
        if (document.elementFromPoint(box.left + x, box.top + y) === field) return { x, y, middle: down === 0.5 && across === 0.5 }
      }
    }
    throw new Error(`no point of the field takes a tap itself: ${JSON.stringify({ x: box.x, y: box.y, width: box.width, height: box.height })}`)
  })
}

/** What scrolls above the composer and where the composer and its children stand, as numbers that a failure can be read from. */
interface Layout {
  /** The scroll offsets of the window and of every scroll container above the composer, and of the conversation's pane. */
  readonly scrolls: string
  /** The composer's rectangle and the rectangle of each of its children, as the window draws them now. */
  readonly rects: string
}

async function layoutOf(page: Page): Promise<Layout> {
  return page.evaluate(() => {
    const composer = document.querySelector('.m-composer')
    if (composer === null) throw new Error('no composer in the page')
    const name = (node: Element): string => `${node.tagName.toLowerCase()}.${String(node.getAttribute('class') ?? '').split(' ')[0]}`
    const scrolls = [`window ${String(window.scrollX)},${String(window.scrollY)}`]
    for (let up: Element | null = composer.parentElement; up !== null; up = up.parentElement) {
      if (up.scrollTop !== 0 || up.scrollLeft !== 0 || up.scrollHeight > up.clientHeight + 1) {
        scrolls.push(`${name(up)} ${String(up.scrollLeft)},${String(up.scrollTop)} of ${String(up.scrollHeight)} in ${String(up.clientHeight)}`)
      }
    }
    const pane = document.querySelector('.m-pane')
    if (pane !== null) scrolls.push(`${name(pane)} ${String(pane.scrollLeft)},${String(pane.scrollTop)} of ${String(pane.scrollHeight)} in ${String(pane.clientHeight)}`)
    const at = (node: Element): string => {
      const box = node.getBoundingClientRect()
      return `${box.x.toFixed(1)},${box.y.toFixed(1)} ${box.width.toFixed(1)}x${box.height.toFixed(1)}`
    }
    return {
      scrolls: scrolls.join(' | '),
      rects: `composer ${at(composer)}; ${Array.from(composer.children)
        .map((child) => `${name(child)} ${at(child)}`)
        .join('; ')}`
    }
  })
}

// A press that goes down on Stop, with the slot re-made under the finger by a letter, drops and is said. The words
// stand where no control moves and none is covered or kept from a tap: the field, the control in the slot, the
// small control and Attach are where they stood before the words, while they stand and after they go; a tap at the
// middle of each reaches it; the words are whole in view and nothing draws over them; and every control that lies
// under them still takes a tap where they overlap. The words take no touch at any overlap, whatever its size; that the
// control is reached is judged where the overlap fills a fingertip (8 points each way), since an engine lays out the
// sliver of a control that its scroll box leaves under the words by its own text metrics. A control that takes no
// pointer itself (a message's link, padded to the least touch size, whose words take the pointer) is as large for a
// tap as its parts that do, and is measured by their boxes.
//
// The last context is the limit: on the smallest screen at the largest text with a keyboard up, the room between the
// top of what a person sees and the composer is less than the words' height, so no box is drawn there; the line stays
// in the page for a screen reader, nothing is drawn or covered, and the controls take their taps.
const WORDS_AT = [
  [PHONES[0], 'the ordinary text size', '100%', false, true],
  [PHONES[0], 'the ordinary text size with a keyboard up', '100%', true, true],
  [PHONES[0], 'the largest text', '312%', false, true],
  [PHONES[1], 'the largest text', '312%', false, true],
  [PHONES[1], 'the largest text with a keyboard up', '312%', true, false]
] as const

for (const [phone, size, percent, up, fits] of WORDS_AT) {
  test(`says a dropped press where it moves no control and covers none, at ${size}, ${phone.label}`, async ({ page }) => {
    await atTextSize(page, percent)
    await openSession(page, phone)
    if (up) await keyboard(page, phone.keyboard)
    const field = page.getByLabel('Message this session')
    const stop = page.getByTestId('composer-interrupt')
    const send = page.getByRole('button', { name: 'Send', exact: true })
    const more = page.getByRole('button', { name: 'More ways to send' })
    const attach = page.locator('.ms-attach-button')
    const words = page.getByTestId('press-dropped')
    const draft = 'then run the linter'
    await expect(stop).toBeVisible()
    await page.waitForTimeout(SLOT_SETTLE_MS)

    // The field empties and Stop takes the slot; a press goes down on Stop, a letter puts Send in its place under the
    // finger, and the finger lifts on Send.
    await field.fill(draft)
    await expect(more).toBeVisible()
    await field.fill('')
    await expect(stop).toBeVisible()
    await page.waitForTimeout(SLOT_SETTLE_MS)
    await stop.scrollIntoViewIfNeeded()
    const over = await stop.boundingBox()
    expect(over, 'Stop has a box').not.toBeNull()
    if (over === null) return
    await page.mouse.move(over.x + over.width / 2, over.y + over.height / 2)
    await page.mouse.down()
    await field.fill(draft)
    await expect(send).toBeVisible()
    await expect(more).toBeVisible()
    // Before the words: Send and the small control stand with the draft, the finger is still down and nothing has
    // scrolled since: the next reading differs from this one by the words alone.
    const before = await controlsOf(page)
    const layoutBefore = await layoutOf(page)
    await page.mouse.up()
    await expect(words).toHaveText(DROPPED)
    const during = await controlsOf(page)
    const layoutDuring = await layoutOf(page)

    const said = await wordsOf(page)
    const tag = `DROPPED-WORDS ${test.info().project.name}, ${phone.label}, ${size}`
    console.log(`${tag}: the words stand at ${JSON.stringify(said.box)}, the room above the composer ${said.room.toFixed(1)}, type ${said.fontSize.toFixed(1)}px, whole in view ${String(said.inView)}, above the composer ${String(said.aboveComposer)}, as wide as the composer ${String(said.wide)}, whole ${String(said.whole)}, on top ${String(said.onTop)} (${said.hits}); ${String(said.under.length)} control(s) lie under them`)
    console.log(`DROPPED-LAYOUT ${test.info().project.name}, ${phone.label}, ${size}: before: ${layoutBefore.scrolls}; ${layoutBefore.rects}`)
    console.log(`DROPPED-LAYOUT ${test.info().project.name}, ${phone.label}, ${size}: with the words: ${layoutDuring.scrolls}; ${layoutDuring.rects}`)
    expect(layoutDuring.scrolls, 'no scroll container moves when the words come').toBe(layoutBefore.scrolls)
    for (const [name, now] of [
      ['the field', 'field'],
      ['the control in the slot', 'slot'],
      ['the small control', 'more'],
      ['Attach', 'attach']
    ] as const) {
      expect(sameBox(during[now], before[now]), `${name} with the words standing: ${JSON.stringify(during[now])} against ${JSON.stringify(before[now])} before them`).toBe(true)
    }
    const numbers = `the words' height ${said.box.height.toFixed(1)}, the room above the composer ${said.room.toFixed(1)}: ${JSON.stringify(said.box)}`
    console.log(`${tag}: drawn by the page ${String(said.drawn)}, ${numbers}, as the page stands now ${JSON.stringify(said.standing)}`)
    // Every control that the words overlap: its visible box, the overlap, and what a tap at the overlap's middle gave.
    for (const control of said.under) {
      console.log(`DROPPED-OVERLAP ${tag}: ${control.name} (${control.tag}), measured from ${control.from}: visible ${JSON.stringify(control.seen)}, overlap ${JSON.stringify(control.overlap)}, a fingertip fills it ${String(control.fingertip)}, judged for reach ${String(control.judged)}, a tap there gave ${control.gave}, reached ${String(control.reached)}, the words took it ${String(control.takenByWords)}`)
    }
    // The words take no touch, at any overlap, at any size of it.
    expect(said.under.filter((control) => control.takenByWords).map((control) => control.name), 'controls under the words whose overlap the words take').toEqual([])
    if (fits) {
      expect(said.drawn, `the page draws the words as a box, since they fit: ${numbers}`).toBe(true)
      expect(said.inView, `the words are whole in view: ${numbers}`).toBe(true)
      expect(said.aboveComposer, `the words lie above the composer's top edge: ${JSON.stringify(said.box)}`).toBe(true)
      expect(said.wide, `the words are as wide as the composer: ${JSON.stringify(said.box)}`).toBe(true)
      expect(said.whole, 'the whole sentence is drawn: no cut, no ellipsis').toBe(true)
      // The type grows with the text up to one and a half times the ordinary 13 px and no further.
      expect(said.fontSize, 'the size of the words').toBeLessThanOrEqual(19.5 + 0.05)
      expect(said.onTop, `nothing draws over the words at their corners and middle: ${said.hits}`).toBe(true)
      expect(said.under.filter((control) => control.judged && !control.reached).map((control) => control.name), 'controls under the words that a tap at the overlap does not reach').toEqual([])
    } else {
      // The limit: the words are higher than the room, so no box is drawn, and nothing of the words is drawn or covered.
      expect(said.inView, `the words would not be whole in view here, so this context is the limit: ${numbers}`).toBe(false)
      expect(said.room, `the room is less than the words' height: ${numbers}`).toBeLessThan(said.box.height)
      expect(said.drawn, `no box is drawn where the words do not fit: ${numbers}`).toBe(false)
      expect(said.standing.width, 'the line holds no box with a size: width').toBeLessThanOrEqual(1.5)
      expect(said.standing.height, 'the line holds no box with a size: height').toBeLessThanOrEqual(1.5)
      expect(said.standing.clipped, 'the line is clipped to nothing').toBe(true)
      expect(said.standing.border, 'the line has no border').toBe('0px')
      expect(said.standing.shadow, 'the line has no shadow').toBe('none')
      expect(said.standing.background, 'the line has no background').toBe('rgba(0, 0, 0, 0)')
      expect(said.onTop, `no part of the words is at the points where their box would stand: ${said.hits}`).toBe(false)
      // The line stays in the page for a screen reader: the status line holds the sentence, and nothing hides it.
      await expect(words).toHaveAttribute('role', 'status')
      expect(said.standing.display, 'the line is in the page').not.toBe('none')
      expect(said.standing.visibility, 'the line is in the accessibility tree').toBe('visible')
      expect(said.standing.ariaHidden, 'nothing hides the line from a screen reader').toBe(false)
    }
    // A tap at the middle of each control of the composer reaches it (the check of the hit, which acts on nothing). The
    // field's own mark of more lines can stand over its middle: the field is then tapped at the nearest point of its text
    // that the mark does not cover, and the line says where.
    await field.scrollIntoViewIfNeeded()
    const spot = await fieldPoint(page)
    console.log(`DROPPED-FIELD-TAP ${test.info().project.name}, ${phone.label}, ${size}: the field takes the tap at ${JSON.stringify(spot)}`)
    await field.click({ trial: true, position: { x: spot.x, y: spot.y } })
    for (const control of [send, more, attach]) await control.click({ trial: true })
    await page.screenshot({ path: shot(`dropped-words-${String(phone.width)}x${String(phone.height)}-${percent.replace('%', '')}${up ? '-keyboard' : ''}`) })

    // The next change of the slot takes the words away, and the controls stand where they stood.
    await field.fill('')
    await expect(stop).toBeVisible()
    await expect(words).toHaveText('')
    await field.fill(draft)
    await expect(more).toBeVisible()
    const after = await controlsOf(page)
    for (const [name, now] of [
      ['the field', 'field'],
      ['the control in the slot', 'slot'],
      ['the small control', 'more'],
      ['Attach', 'attach']
    ] as const) {
      expect(sameBox(after[now], before[now]), `${name} after the words have gone: ${JSON.stringify(after[now])} against ${JSON.stringify(before[now])} before them`).toBe(true)
    }
  })
}

// Stop takes Send's place when the field empties, and the small control goes. The controls beside Send must not move
// into the place that a second tap meant for Send lands on: a tap at Send's old centre meets Stop (which drops it
// inside its quiet time) or nothing, never Attach or the small control, and no sheet opens.
for (const [phone, size, percent] of LINE_ROOMS) {
  test(`keeps the room of the small control while Stop stands, so a second tap at Send's old centre opens nothing, at ${size}, ${phone.label}`, async ({
    page
  }) => {
    await atTextSize(page, percent)
    await openSession(page, phone)
    const field = page.getByLabel('Message this session')
    const stop = page.getByTestId('composer-interrupt')
    const send = page.getByRole('button', { name: 'Send', exact: true })
    await expect(stop).toBeVisible()
    await page.waitForTimeout(SLOT_SETTLE_MS)
    await field.fill('then run the linter')
    await expect(send).toBeVisible()
    await send.scrollIntoViewIfNeeded()
    const box = await send.boundingBox()
    expect(box, 'Send has a box').not.toBeNull()
    if (box === null) return
    const x = box.x + box.width / 2
    const y = box.y + box.height / 2
    await field.fill('')
    await expect(stop).toBeVisible()
    const met = await page.evaluate(
      ([px, py]) => {
        const hit = document.elementFromPoint(px, py)
        const inside = (selector: string): boolean => hit !== null && hit.closest(selector) !== null
        return {
          attach: inside('.ms-attach-button'),
          more: inside('.ms-send-more'),
          stop: inside('[data-testid="composer-interrupt"]'),
          button: inside('button')
        }
      },
      [x, y] as const
    )
    expect(met.attach, "Attach at Send's old centre").toBe(false)
    expect(met.more, "the small control at Send's old centre").toBe(false)
    expect(met.stop || !met.button, "Stop or no control at Send's old centre").toBe(true)
    await page.mouse.click(x, y)
    await expect(page.getByRole('dialog'), 'a sheet after a tap at where Send stood').toHaveCount(0)
    await page.screenshot({ path: shot(`stop-room-${String(phone.width)}x${String(phone.height)}-${percent.replace('%', '')}`) })
  })
}

async function expectSessionHeader(page: Page, covered: number): Promise<void> {
  await expect(page.locator('.m-tabbar')).toHaveCount(0)
  const bar = page.locator('.m-sessionbar')
  const back = bar.getByRole('button', { name: /^Back to sessions/ })
  const settings = bar.getByRole('button', { name: 'Settings' })
  await expectInView(page, [bar, back, settings], covered)
  await expectFoundAbove(page, back, covered, 'Back')
  await expectFoundAbove(page, settings, covered, 'Settings')
}

for (const scale of [1, LARGEST]) {
  test(`Android keyboard resize keeps a long draft accessible at scale ${String(scale)}`, async ({ page }) => {
    await withSystemTextScale(page, scale)
    await openSession(page, PHONES[3])
    const field = page.getByLabel('Message this session')
    const mark = page.getByRole('button', { name: /^\d+ lines\. Show more of the draft$/ })
    const draft = Array.from({ length: 20 }, (_, i) => String(i)).join('\n')
    await field.fill(draft)
    await expect(field).toBeFocused()
    await expectSessionHeader(page, 0)
    await expect(mark).toHaveCount(0)
    await androidWindow(page, 380, true)
    await expect(mark, 'Android draft expansion').toBeVisible()
    await expectSessionHeader(page, 0)
    await expectCaretInView(field, 0)
    await expect(field).toBeFocused()
    await expect(field).toHaveValue(draft)
    await expectInView(page, [mark], 0)
    await expectFoundAbove(page, mark, 0, 'Show more of the draft')
    await androidWindow(page, 640, false)
    await expect(field).toBeFocused()
    await expect(mark).toHaveCount(0)
    await expectSessionHeader(page, 0)
    await androidWindow(page, 380, true)
    await mark.click()
    await expect(field).not.toBeFocused()
    await expect(page.locator('.m-composer-line')).toBeFocused()
    await androidWindow(page, 640, false)
    await expect(field).toHaveValue(draft)
    await expectSessionHeader(page, 0)
  })
}

test('Android keyboard resize lets Tab reach the clipped navigation without closing the keyboard', async ({ page }) => {
  await openSession(page, PHONES[3])
  const field = page.getByLabel('Message this session')
  await field.focus()
  await androidWindow(page, 380, true)
  await expect(field).toBeFocused()
  await expectSessionHeader(page, 0)
  const back = page.getByRole('button', { name: /^Back to sessions/ })
  for (let stop = 0; stop < 40; stop++) {
    await page.keyboard.press(tabKeys().back)
    if (await back.evaluate((button) => button === document.activeElement)) break
  }
  await expect(back).toBeFocused()
  await expectSessionHeader(page, 0)
  await page.keyboard.press('Enter')
  await expect(page.getByRole('heading', { level: 1, name: 'Sessions' })).toBeVisible()
  await expect(page.locator('html')).toHaveAttribute('data-native-ime', '')
  const tabs = page.getByRole('navigation', { name: 'Sections' })
  await expect(tabs.getByRole('button'), 'Android tabs stay accessible').toHaveCount(3)
  await expect(tabs).toHaveCSS('clip-path', 'inset(50%)')
  const first = tabs.getByRole('button').first()
  for (let stop = 0; stop < 20; stop++) {
    await page.keyboard.press(tabKeys().forward)
    if (await first.evaluate((button) => button === document.activeElement)) break
  }
  await expect(first).toBeFocused()
  await expect(tabs).toHaveCSS('clip-path', 'none')
  await expect(first).toBeInViewport({ ratio: 0.99 })
  await expect(page.locator('html')).toHaveAttribute('data-native-ime', '')
  await page.keyboard.press(tabKeys().back)
  await expect(tabs).toHaveCSS('clip-path', 'inset(50%)')
  await androidWindow(page, 640, false)
  await expect(tabs).toBeVisible()
  await expect(tabs).toHaveCSS('clip-path', 'none')
  await expect(tabs).toBeInViewport({ ratio: 0.99 })
})

// At 200% the controls wrap on a 320px screen. At 390px they fit beside the
// field, leaving less room for text. Resize with a draft in place in both directions.
for (const phone of [PHONES[1], PHONES[3]]) {
  for (const [scale, sizes] of [
    // Window width, compact mark, minimum text width in em.
    [1, [[320, true, 3], [390, false, 3], [320, true, 3]]],
    [2, [[320, false, 3], [373, true, 1.5], [390, true, 2], [320, false, 3]]],
    [LARGEST, [[320, true, 3], [390, true, 3], [320, true, 3]]]
  ] as const) {
    test(`the line count leaves room to edit on ${phone.surface} at ${String(Math.round(100 * scale))}%`, async ({ page }) => {
      await withSystemTextScale(page, scale)
      await openSession(page, phone)
      const field = page.getByLabel('Message this session')
      const mark = page.getByRole('button', { name: /^\d+ lines\. Show more of the draft$/ })
      await field.focus()
      await keyboard(page, phone.keyboard)

      const checkRoom = async (compact: boolean, minimum: number): Promise<void> => {
        await expect(mark).toBeVisible()
        const rest = await expectRest(page, 'with the keyboard up', true, true)
        await expect(mark).toHaveAccessibleDescription('Closes the keyboard.')
        await expectTouchTarget(mark, phone.target)
        await expectCaretInView(field, phone.keyboard)
        const room = await field.evaluate((area: HTMLTextAreaElement) => {
          const style = getComputedStyle(area)
          const frame = area.getBoundingClientRect()
          const text = area.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight)
          const centre = document.elementFromPoint(frame.left + frame.width / 2, frame.top + frame.height / 2)
          return { text, em: parseFloat(style.fontSize), width: frame.width, editable: centre === area }
        })
        expect(room.editable).toBe(true)
        expect(room.text).toBeGreaterThanOrEqual(room.em * minimum)
        expect(room.width).toBeGreaterThanOrEqual(4.5 * room.em - 1)
        const count = mark.locator('.ms-field-more-count')
        await expect(count).toBeVisible()
        await expect(count).toHaveText(String(rest.drawn))
        const caption = await count.evaluate((node) => parseFloat(getComputedStyle(node).fontSize))
        expect(caption).toBeGreaterThanOrEqual(12 * scale - 0.1)
        await expect(mark.locator('svg')).toBeVisible({ visible: compact })
        await expect(mark.locator('.ms-field-more-unit')).toBeVisible({ visible: !compact })
      }

      if (scale === LARGEST) {
        await page.keyboard.type('check the draft')
        await checkRoom(true, 3)
        await page.keyboard.type('!')
        await expect(field).toHaveValue('check the draft!')
        for (const lines of [9, 10, 99, 100, 10]) {
          await field.fill(Array.from({ length: lines }, () => 'x').join('\n'))
          await checkRoom(true, 3)
          await expect(mark).toHaveText(`${String(lines)} lines`)
        }
      }

      const draft = 'i\n'.repeat(99) + 'W'
      await field.fill(draft)
      for (const [width, compact, minimum] of sizes) {
        await page.setViewportSize({ width, height: phone.height })
        await checkRoom(compact, minimum)
        await expect(mark).toHaveText('100 lines')
        await expect(field).toHaveValue(draft)
      }
      await mark.click()
      await expectKeyboardDown(page, 'after expanding the draft')
      await expect(mark).toHaveCount(0)
      await expect(field).toHaveValue(draft)
      await expect(page.locator('.m-composer-line')).toBeFocused()
    })
  }
}

// Just above the width at which the buttons wrap, a 48px target takes almost half the field.
test('a wide letter fits beside the line count at the Android wrap boundary', async ({ page }) => {
  await withSystemTextScale(page, 1.36)
  await openSession(page, PHONES[3])
  await page.setViewportSize({ width: 321, height: 640 })
  const field = page.getByLabel('Message this session')
  await field.focus()
  await keyboard(page, PHONES[3].keyboard)
  const inset = (): Promise<number> => field.evaluate((area) => parseFloat(getComputedStyle(area).paddingInlineStart))
  expect(await inset()).toBeGreaterThan(0)
  await field.fill('i\n'.repeat(99))
  await page.keyboard.type('W')
  await expectRest(page, 'at the Android wrap boundary', true, true)
  await expectCaretInView(field, PHONES[3].keyboard)
  const mark = page.getByRole('button', { name: '100 lines. Show more of the draft' })
  await expectTouchTarget(mark, PHONES[3].target)
  const space = await field.evaluate((area) => {
    const style = getComputedStyle(area)
    const room = area.clientWidth - parseFloat(style.paddingInlineStart) - parseFloat(style.paddingInlineEnd)
    const left = area.getBoundingClientRect().left
    const button = area.parentElement?.querySelector('.ms-field-more')
    return { room, em: parseFloat(style.fontSize), target: (button?.getBoundingClientRect().left ?? left) - left }
  })
  expect(space.room).toBeGreaterThanOrEqual(space.em)
  expect(space.target).toBeGreaterThanOrEqual(PHONES[3].target)
  expect(await inset()).toBeGreaterThan(0)
})

// A change in the system text size can leave the frame width and the button width unchanged.
test('the draft refits when only the system text size changes', async ({ page }) => {
  const phone = PHONES[1]
  await withSystemTextScale(page, 2.25)
  await openSession(page, phone)
  const field = page.getByLabel('Message this session')
  const draft = 'WWWWW'
  await field.fill(draft)
  await keyboard(page, phone.keyboard)
  await field.evaluate((area: HTMLTextAreaElement) => area.setSelectionRange(1, 3, 'backward'))
  const original = await expectRest(page, 'before the text grows', true, true)
  expect(original.whole).toBe(true)
  const width = (await field.boundingBox())?.width
  for (const scale of [LARGEST, 2.25]) {
    await page.evaluate((ratio) => document.documentElement.style.setProperty('--text-scale', String(ratio)), scale)
    const fit = await expectRest(page, `at scale ${String(scale)}`, true, true)
    expect(fit.label).toBe(scale === LARGEST ? '2 lines' : null)
    expect(fit.whole).toBe(scale !== LARGEST)
    expect((await field.boundingBox())?.width).toBe(width)
    await expect(field).toBeFocused()
    await expect(field).toHaveValue(draft)
    expect(await field.evaluate((area: HTMLTextAreaElement) => [
      area.selectionStart, area.selectionEnd, area.selectionDirection
    ])).toEqual([1, 3, 'backward'])
  }
  await page.keyboard.type('x')
  await expect(field).toHaveValue('WxWW')
  await expectRest(page, 'after replacing the selection', true, true)
})

// At 200% the line height is 46.4px. A WebView can lay out each line at 46px.
test('the count includes every hard and soft line of a long phone draft', async ({ page }) => {
  const phone = PHONES[0]
  await withSystemTextScale(page, 2)
  await openSession(page, phone)
  const field = page.getByLabel('Message this session')
  await field.focus()
  await keyboard(page, phone.keyboard)
  for (const lines of [1, 20, 99, 100, 300]) {
    await field.fill(Array.from({ length: lines }, () => 'W').join('\n'))
    const hard = await expectRest(page, `with ${String(lines)} explicit lines`, false, true)
    expect(hard.label).toBe(lines === 1 ? null : `${String(lines)} lines`)
    if (lines === 1) continue

    // Check the width independently of both the label and the field's scroll height.
    const wrapped = 'W'.repeat(2 * lines)
    await field.fill(wrapped)
    const soft = await expectRest(page, `with ${String(lines)} wrapped lines`, false, true)
    const perLine = await field.evaluate((area) => {
      const style = getComputedStyle(area)
      const canvas = document.createElement('canvas').getContext('2d')
      if (!canvas) throw new Error('missing text measurement')
      canvas.font = `${style.fontWeight} ${style.fontSize} ${style.fontFamily}`
      const width = area.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight)
      return Math.floor(width / canvas.measureText('W').width)
    })
    expect(perLine).toBe(2)
    expect(soft.label).toBe(`${String(lines)} lines`)
    await expect(field).toHaveValue(wrapped)
    await expect(field).toBeFocused()
    await expectCaretInView(field, phone.keyboard)
  }
})

// At this width WebKit wraps the draft differently if the text column is rounded to whole pixels.
async function openReflowDraft(page: Page): Promise<{ field: Locator; draft: string }> {
  await openSession(page, PHONES[0])
  await page.setViewportSize({ width: 412, height: 915 })
  const field = page.getByLabel('Message this session')
  const draft = [
    'Keep my notes about the staging issue.',
    'Read the last failing case and preserve the log.',
    'Check these sample sets in order:',
    ...Array.from({ length: 22 }, (_, index) => `Run ${String(index + 1)} with the original settings.`),
    'Report the first failure and stop.',
    'Do not deploy.'
  ].join('\n')
  await field.focus()
  await keyboard(page, 330)
  await field.fill(draft.slice(0, -1))
  await page.keyboard.type('.')
  await expectCaretInView(field, 330)
  return { field, draft }
}

test('the end caret stays visible when a long draft wraps again at a larger text size', async ({ page }) => {
  const { field, draft } = await openReflowDraft(page)
  for (const scale of [2.25, LARGEST, 1]) {
    await page.evaluate((value) => document.documentElement.style.setProperty('--text-scale', String(value)), scale)
    await expectCaretInView(field, 330)
    await expect(field).toBeFocused()
    await expect(field).toHaveValue(draft)
    expect(await selectionOf(field)).toEqual([draft.length, draft.length])
  }
})

// Ask the browser to reveal the same caret with the arrow keys. If it scrolls
// a full line to do that, the fit left the active end outside the field.
for (const direction of ['forward', 'backward', 'collapsed'] as const) {
  test(`rescaling a long draft keeps the active end in view for a ${direction} selection`, async ({ page }) => {
    const { field, draft } = await openReflowDraft(page)
    const start = draft.indexOf('Run 11 ') + 1
    const at = direction === 'collapsed' ? start + 6 : start
    const key = async (name: string, times = 1): Promise<void> => {
      for (let i = 0; i < times; i++) await page.keyboard.press(name)
    }
    for (let i = 0; i < 65 && (await selectionOf(field))[0] > at + 24; i++) await key('ArrowUp')
    const offset = (await selectionOf(field))[0] - at
    expect(Math.abs(offset)).toBeLessThanOrEqual(32)
    await key(offset > 0 ? 'ArrowLeft' : 'ArrowRight', Math.abs(offset))
    if (direction === 'backward') await key('ArrowRight', 8)
    const select = async (): Promise<void> => {
      if (direction === 'forward') await key('Shift+ArrowRight', 8)
      if (direction === 'backward') await key('Shift+ArrowLeft', 8)
    }
    await select()
    const expected = [at, direction === 'collapsed' ? at : at + 8]
    expect(await selectionOf(field)).toEqual(expected)
    await page.evaluate(() => document.documentElement.style.setProperty('--text-scale', '2.25'))
    await expectRest(page, 'after the draft wraps again', false, true)
    const read = async () => {
      await expect(field).toBeFocused()
      await expect(field).toHaveValue(draft)
      expect(await selectionOf(field)).toEqual(expected)
      const state = await field.evaluate((area: HTMLTextAreaElement) => ({
        top: area.scrollTop,
        room: area.clientHeight - parseFloat(getComputedStyle(area).lineHeight),
        direction: area.selectionDirection
      }))
      if (direction !== 'collapsed') expect(state.direction).toBe(direction)
      return state
    }
    const fitted = await read()
    await key(direction === 'forward' ? 'ArrowLeft' : 'ArrowRight')
    if (direction === 'collapsed') await key('ArrowLeft')
    else await select()
    const revealed = await read()
    expect(Math.abs(revealed.top - fitted.top)).toBeLessThanOrEqual(fitted.room + 1)
  })
}
