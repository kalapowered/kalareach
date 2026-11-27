/**
 * What a sheet does to the page behind it while it is open.
 *
 * Every sheet the product opens is the one `Sheet` component. While one is open the page behind
 * cannot be scrolled by a wheel, a touch or a key, cannot take the focus by Tab, a pointer or a
 * reader's cursor, and nothing in it moves when the sheet comes or goes. The sheet's own content
 * still scrolls to its ends and no further, and the focus returns to what opened the sheet however
 * the sheet is closed. The backend is the scripted host the harness serves.
 *
 * Each case opens the sheets the harness can reach by the way a person does: from the keyboard,
 * because one engine deliberately gives a pressed button no focus and the return is to what had it.
 */

import { platform } from 'node:os'

import { expect, test, type Locator, type Page } from '@playwright/test'

import { PRESENTATION_DEADLINE } from './bounds'

/** The largest accessibility size's body text, 53 points, against 17 at the default setting. */
const LARGEST = 53 / 17

const SIZES = [
  ['the ordinary text size', 1],
  ['the largest text size', LARGEST]
] as const

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** A point on the scrim that no sheet covers, at any width the cases use. */
const SCRIM_POINT = { x: 5, y: 200 } as const

interface Opener {
  readonly name: string
  readonly width: number
  readonly height: number
  readonly url: string
  /** Brings the page to the screen that holds the control. */
  readonly prepare?: (page: Page) => Promise<void>
  /** The control that opens the sheet. */
  readonly control: (page: Page) => Locator
  /** What has the focus when the sheet has gone, where that is not the control. */
  readonly returns?: (page: Page) => Locator
  /** A control inside the sheet that closes it and commits nothing, for the sheets that have one. */
  readonly choice?: (page: Page) => Locator
}

async function openFirstSession(page: Page): Promise<void> {
  await page.getByRole('button', { name: 'Sessions' }).click()
  await page.getByTestId('session-row-1').click()
  await page.getByTestId('open-settings').waitFor()
}

const menuOf = (page: Page): Locator =>
  page.locator('.topbar').getByRole('button', { name: 'Menu', exact: true })

const OPENERS: readonly Opener[] = [
  {
    name: 'Account in the wide window',
    width: 900,
    height: 700,
    url: '/harness.html',
    control: (page) => page.getByRole('button', { name: /^Account/ })
  },
  {
    name: 'Account from the open drawer',
    width: 600,
    height: 700,
    url: '/harness.html',
    prepare: async (page) => {
      await page.getByRole('button', { name: 'Menu', exact: true }).click()
      await page.locator('aside.sidebar[data-open="true"]').waitFor()
    },
    control: (page) =>
      page.locator('aside.sidebar[data-open="true"]').getByRole('button', { name: /^Account/ }),
    returns: menuOf
  },
  {
    name: 'New session',
    width: 900,
    height: 700,
    url: '/harness.html',
    prepare: async (page) => {
      await page.getByRole('button', { name: 'Sessions' }).click()
    },
    control: (page) => page.getByRole('button', { name: 'New session' }),
    choice: (page) => page.getByTestId('sheet').getByRole('button', { name: 'Cancel', exact: true })
  },
  {
    name: 'a session’s settings',
    width: 900,
    height: 700,
    url: '/harness.html',
    prepare: openFirstSession,
    control: (page) => page.getByTestId('open-settings')
  },
  {
    name: 'closing a session',
    width: 900,
    height: 700,
    url: '/harness.html',
    prepare: openFirstSession,
    control: (page) => page.getByTestId('close-session'),
    choice: (page) => page.getByRole('button', { name: 'Keep it open', exact: true })
  },
  {
    name: 'what each check does',
    width: 900,
    height: 700,
    url: '/harness.html',
    prepare: async (page) => {
      await page.getByRole('button', { name: 'Set up this Mac' }).click()
      await page.getByTestId('setup').waitFor()
      await page.getByTestId('setup-identity').waitFor()
      await page.getByTestId('setup-step-permissions').click()
      await page.getByTestId('setup-panel-permissions').waitFor()
    },
    control: (page) => page.getByTestId('setup-explain-checks')
  },
  {
    name: 'the phone’s settings',
    width: 390,
    height: 844,
    url: `/harness.html?surface=ios&session=${SESSION}`,
    control: (page) => page.getByRole('button', { name: 'Settings', exact: true })
  },
  {
    name: 'the phone’s invitation',
    width: 390,
    height: 844,
    url: '/harness.html?surface=ios&tab=attention',
    prepare: async (page) => {
      await page.evaluate(() => {
        const host = window.krTestHost
        if (host === undefined) throw new Error('no scripted host')
        host.sharing.offer({ session: '3', role: 'controller', live: true })
        host.sharing.offer({ session: '4' })
        host.reachAsPhone({ host: 'studio-with-a-long-name-that-has-to-wrap' })
      })
      await expect(page.getByTestId('offers')).toBeVisible()
    },
    control: (page) => page.getByTestId('offers').getByRole('button').first()
  }
]

/**
 * The keys that move between controls. WebKit on a Mac stops at text fields with a plain Tab and
 * moves between every control with Option+Tab; every other engine moves between them with Tab.
 */
function tabKeys(): { readonly forward: string; readonly back: string } {
  const option = test.info().project.name === 'webkit' && platform() === 'darwin'
  return option ? { forward: 'Alt+Tab', back: 'Alt+Shift+Tab' } : { forward: 'Tab', back: 'Shift+Tab' }
}

/** The page's text scale, set before it loads, as a person who chose a larger text size has it. */
async function withTextScale(page: Page, ratio: number): Promise<void> {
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

/** Opens the harness in a window of the opener's size and brings it to the screen with the control. */
async function openPage(page: Page, opener: Opener, ratio = 1, height = opener.height): Promise<void> {
  await withTextScale(page, ratio)
  await page.setViewportSize({ width: opener.width, height })
  await page.goto(opener.url)
  await page.waitForSelector('.app-shell, .m-shell')
  await opener.prepare?.(page)
}

const sheetOf = (page: Page): Locator => page.getByTestId('sheet')

/** Waits until the sheet has come to rest over the screen, which it says of itself. */
async function atRest(page: Page): Promise<void> {
  await expect(sheetOf(page)).toHaveAttribute('data-presentation', 'here', {
    timeout: PRESENTATION_DEADLINE
  })
}

/** Presses a control from the keyboard, so that it has the focus in every engine as it does. */
async function activate(page: Page, control: Locator): Promise<void> {
  await control.focus()
  await page.keyboard.press('Enter')
}

/**
 * Opens the sheet from the keyboard, so that the control has the focus in every engine. Giving a
 * control the focus can scroll the page to it, so what a case measures of the page before the sheet
 * opens is measured in `afterFocus`.
 */
async function openSheet(page: Page, opener: Opener, afterFocus?: () => Promise<void>): Promise<Locator> {
  const control = opener.control(page)
  // A page that is still rising in (the setup screen does, by a few points) moves the control as it
  // settles, and a focus given before that scrolls to where the control was.
  await settle(page)
  await control.focus()
  // The page may be coming to rest (a view that rises in as it opens): it is read once it has.
  await settle(page)
  await afterFocus?.()
  await page.keyboard.press('Enter')
  await atRest(page)
  return control
}

/** Waits for a number of frames, so that what a wheel or a key set going has had its time. */
async function settle(page: Page): Promise<void> {
  await page.evaluate(
    () =>
      new Promise<void>((done) => {
        let frames = 24
        const next = (): void => {
          frames -= 1
          if (frames <= 0) done()
          else requestAnimationFrame(next)
        }
        requestAnimationFrame(next)
      })
  )
}

/** A window low enough that the body of a sheet holds more than it shows, at the text size given. */
function lowWindow(ratio: number): number {
  return ratio === 1 ? 300 : 500
}

/** How far a sheet's body is scrolled, and how far it can go. */
function readBody(body: Locator): Promise<{ top: number; room: number }> {
  return body.evaluate((element) => ({
    top: element.scrollTop,
    room: element.scrollHeight - element.clientHeight
  }))
}

/**
 * Makes the page behind scrollable and takes it away from its top: the window gets a tall block
 * after the page, and every scroller the page already has is marked, so that each can be read again
 * once the sheet is open. It runs after the control has the focus: giving a control the focus
 * scrolls the page back to it, and the control that opens a sheet can lie at the top of the page.
 */
async function scrollablePage(page: Page): Promise<void> {
  await page.evaluate(() => {
    const spacer = document.createElement('div')
    spacer.setAttribute('data-spacer', '')
    spacer.style.cssText = 'height: 4000px; width: 1px;'
    document.body.append(spacer)
    let count = 0
    for (const each of Array.from(document.querySelectorAll<HTMLElement>('body *'))) {
      const overflow = getComputedStyle(each).overflowY
      if ((overflow === 'auto' || overflow === 'scroll') && each.scrollHeight > each.clientHeight + 1) {
        each.setAttribute('data-scroller', String(count))
        count += 1
      }
    }
    window.scrollTo(0, 400)
    for (const each of Array.from(document.querySelectorAll<HTMLElement>('[data-scroller]'))) {
      each.scrollTop = Math.floor((each.scrollHeight - each.clientHeight) / 2)
    }
  })
}

/** Where the page behind is scrolled to: the window and every scroller `scrollablePage` marked. */
async function positions(page: Page): Promise<Record<string, number>> {
  return page.evaluate(() => {
    const read: Record<string, number> = { window: window.scrollY }
    for (const each of Array.from(document.querySelectorAll<HTMLElement>('[data-scroller]'))) {
      read[`scroller ${each.getAttribute('data-scroller') ?? ''}`] = each.scrollTop
    }
    return read
  })
}

/** The boxes of the page behind a sheet, by the mark each carries, with the width the page has. */
interface BoxRead {
  readonly boxes: Record<string, { readonly name: string; readonly box: number[] }>
  readonly width: number
  readonly bars: number
  readonly scrolled: number
}

/** What is not where it was between two reads of the page: the first few parts, by name. */
function boxChanges(was: BoxRead, now: BoxRead): string[] {
  const out: string[] = []
  if (was.scrolled !== now.scrolled) out.push(`the window is scrolled to ${String(was.scrolled)}, then ${String(now.scrolled)}`)
  for (const [mark, one] of Object.entries(was.boxes)) {
    const other = now.boxes[mark]
    if (other === undefined || other.box.join() !== one.box.join()) {
      out.push(`${one.name} ${one.box.join(',')} -> ${other === undefined ? 'gone' : other.box.join(',')}`)
    }
  }
  if (was.width !== now.width || was.bars !== now.bars) {
    out.push(`the page is ${String(was.width)} wide with ${String(was.bars)} bar, then ${String(now.width)} with ${String(now.bars)}`)
  }
  return out.slice(0, 6)
}

/** What has the focus, in a few words. */
function whoHasTheFocus(page: Page): Promise<string> {
  return page.evaluate(() => {
    const own = document.activeElement
    if (own === null) return 'nothing'
    const id = own.getAttribute('data-testid')
    return `${own.tagName.toLowerCase()}${id === null ? '' : `[${id}]`}: ${(own.textContent ?? '').trim().slice(0, 30)}`
  })
}

/** The page controls that take the focus, a press or a reader's cursor, and are not inert. */
async function reachablePageStops(page: Page): Promise<string[]> {
  return page.evaluate(() => {
    const sheet = document.querySelector('[data-testid="sheet"]')
    const scrim = document.querySelector('[data-testid="sheet-scrim"]')
    const stops = document.querySelectorAll<HTMLElement>(
      'a[href], button, input, select, textarea, summary, [tabindex], [contenteditable="true"]'
    )
    const reached: string[] = []
    for (const each of Array.from(stops)) {
      if (sheet?.contains(each) === true || scrim?.contains(each) === true) continue
      // The parts the sheet sits in cannot be held, and a press on them lands on the scrim.
      if (sheet !== null && each.contains(sheet)) continue
      if (each.closest('[inert]') !== null) continue
      reached.push(`${each.tagName.toLowerCase()}${each.id === '' ? '' : `#${each.id}`}: ${(each.textContent ?? '').trim().slice(0, 30)}`)
    }
    return reached
  })
}

/** What the focus is on, as the sheet's own or the page's. */
async function focusIsInSheet(page: Page): Promise<boolean> {
  return page.evaluate(() => {
    const sheet = document.querySelector('[data-testid="sheet"]')
    return sheet !== null && sheet.contains(document.activeElement)
  })
}

for (const opener of OPENERS) {
  test.describe(`the sheet of ${opener.name}`, () => {
    for (const [sizeName, ratio] of SIZES) {
      test.describe(sizeName, () => {
        /** Opens the sheet over a page that is scrolled away from its top, and says where the page is. */
        const holdingAPage = async (page: Page): Promise<Record<string, number>> => {
          await openPage(page, opener, ratio)
          let before: Record<string, number> = {}
          await openSheet(page, opener, async () => {
            await scrollablePage(page)
            before = await positions(page)
          })
          expect(
            Object.values(before).some((each) => each > 0),
            'the page behind is scrolled away from its top'
          ).toBe(true)
          await settle(page)
          expect(await positions(page), 'opening moves nothing').toEqual(before)
          return before
        }

        test('a wheel over the scrim moves nothing behind it', async ({ page }) => {
          const before = await holdingAPage(page)
          await page.mouse.move(SCRIM_POINT.x, SCRIM_POINT.y)
          await page.mouse.wheel(0, 400)
          await page.mouse.wheel(0, -800)
          await settle(page)
          expect(await positions(page)).toEqual(before)
        })

        test('a wheel over a part of the sheet that holds nothing to scroll moves nothing behind it', async ({
          page
        }) => {
          const before = await holdingAPage(page)
          const header = await sheetOf(page).locator('.dialog-header').boundingBox()
          if (header === null) throw new Error('the sheet has no header')
          await page.mouse.move(header.x + header.width / 2, header.y + header.height / 2)
          await page.mouse.wheel(0, 400)
          await page.mouse.wheel(0, -800)
          await settle(page)
          expect(await positions(page)).toEqual(before)
        })

        test('a touch that moves over the scrim is cancelled and one over the sheet is the sheet’s', async ({
          page
        }) => {
          await holdingAPage(page)
          const touches = await page.evaluate(() => {
            const move = (target: Element): boolean => {
              const event = new Event('touchmove', { bubbles: true, cancelable: true })
              target.dispatchEvent(event)
              return event.defaultPrevented
            }
            return {
              scrim: move(document.querySelector('[data-testid="sheet-scrim"]') as Element),
              sheet: move(document.querySelector('[data-testid="sheet"] .dialog-header') as Element)
            }
          })
          expect(touches).toEqual({ scrim: true, sheet: false })
        })

        test('the keys that scroll move nothing behind it, with the focus on the sheet’s first control', async ({
          page
        }) => {
          const before = await holdingAPage(page)
          for (const key of ['PageDown', 'End', 'ArrowDown', 'PageUp', 'Home', 'ArrowUp']) {
            await page.keyboard.press(key)
          }
          await settle(page)
          expect(await positions(page)).toEqual(before)
        })

        test('the keys that scroll move nothing behind it, with the focus on a part that is not a control', async ({
          page
        }) => {
          const before = await holdingAPage(page)
          await page.evaluate(() => {
            const title = document.querySelector<HTMLElement>('[data-testid="sheet"] h2')
            if (title === null) throw new Error('the sheet has no title')
            title.tabIndex = -1
            title.focus()
          })
          for (const key of ['Space', 'Shift+Space', 'PageDown', 'End', 'ArrowDown']) {
            await page.keyboard.press(key)
          }
          await settle(page)
          expect(await positions(page)).toEqual(before)
        })

        test('the sheet’s own content scrolls to its ends and no further', async ({ page }) => {
          // Each turn waits for the frames a wheel sets going, which a loaded machine draws slowly.
          test.slow()
          await openPage(page, opener, ratio, lowWindow(ratio))
          let before: Record<string, number> = {}
          await openSheet(page, opener, async () => {
            await scrollablePage(page)
            before = await positions(page)
          })
          const body = sheetOf(page).locator('.dialog-body')
          const reads = (): Promise<{ top: number; room: number }> => readBody(body)
          const { room } = await reads()
          // A body that has nothing to scroll says that the case does not reach what it is for.
          expect(room, 'the body holds more than it shows').toBeGreaterThan(8)
          const box = await body.boundingBox()
          if (box === null) throw new Error('the sheet has no body')
          await page.mouse.move(box.x + box.width / 2, box.y + Math.min(box.height / 2, 60))

          for (let turn = 0; turn < 40; turn += 1) {
            await page.mouse.wheel(0, 480)
            await settle(page)
            const now = await reads()
            if (now.top >= now.room - 1) break
          }
          const bottom = await reads()
          expect(bottom.top, 'a wheel moved the body').toBeGreaterThan(0)
          expect(bottom.top).toBeGreaterThanOrEqual(bottom.room - 1)
          expect(await positions(page), 'the page stood still while the body scrolled').toEqual(before)

          // At the end, further turns move nothing, the page included.
          await page.mouse.wheel(0, 600)
          await page.mouse.wheel(0, 600)
          await settle(page)
          expect((await reads()).top).toBeGreaterThanOrEqual(bottom.room - 1)
          expect(await positions(page)).toEqual(before)

          for (let turn = 0; turn < 40; turn += 1) {
            await page.mouse.wheel(0, -480)
            await settle(page)
            if ((await reads()).top <= 0) break
          }
          expect((await reads()).top, 'the body came back to its start').toBeLessThanOrEqual(0)
          await page.mouse.wheel(0, -600)
          await page.mouse.wheel(0, -600)
          await settle(page)
          expect(await positions(page)).toEqual(before)
        })

        test('the keys that scroll move the sheet’s own content to its ends and no further, and nothing behind it', async ({
          page
        }) => {
          test.slow()
          await openPage(page, opener, ratio, lowWindow(ratio))
          let before: Record<string, number> = {}
          await openSheet(page, opener, async () => {
            await scrollablePage(page)
            before = await positions(page)
          })
          const body = sheetOf(page).locator('.dialog-body')
          const { room } = await readBody(body)
          expect(room, 'the body holds more than it shows').toBeGreaterThan(8)
          // The body has the focus: a key moves what the focus is in, as far as that goes.
          await body.evaluate((element) => {
            element.tabIndex = -1
            element.focus()
          })

          for (let turn = 0; turn < 40; turn += 1) {
            for (let each = 0; each < 4; each += 1) await page.keyboard.press('PageDown')
            await settle(page)
            if ((await readBody(body)).top >= room - 1) break
          }
          expect((await readBody(body)).top, 'a key moved the body to its end').toBeGreaterThanOrEqual(room - 1)
          expect(await positions(page), 'the page stood still while the body scrolled').toEqual(before)

          // At its end the body takes no more, and what it cannot take does not go to the page.
          for (const key of ['PageDown', 'End', 'ArrowDown', 'Space']) await page.keyboard.press(key)
          await settle(page)
          expect((await readBody(body)).top).toBeGreaterThanOrEqual(room - 1)
          expect(await positions(page), 'a key at the end of the body moved the page').toEqual(before)

          for (let turn = 0; turn < 40; turn += 1) {
            for (let each = 0; each < 4; each += 1) await page.keyboard.press('PageUp')
            await settle(page)
            if ((await readBody(body)).top <= 0) break
          }
          expect((await readBody(body)).top, 'a key moved the body back to its start').toBeLessThanOrEqual(0)
          for (const key of ['PageUp', 'Home', 'ArrowUp', 'Shift+Space']) await page.keyboard.press(key)
          await settle(page)
          expect(await positions(page), 'a key at the start of the body moved the page').toEqual(before)
        })

        test('the page behind takes no focus, no press and no reader, and Tab stays inside', async ({ page }) => {
          await openPage(page, opener, ratio)
          await openSheet(page, opener)
          expect(await reachablePageStops(page), 'page controls that are not inert').toEqual([])

          const keys = tabKeys()
          for (let each = 0; each < 40; each += 1) {
            await page.keyboard.press(keys.forward)
            expect(await focusIsInSheet(page), `forward stop ${String(each + 1)} is in the sheet`).toBe(true)
          }
          for (let each = 0; each < 40; each += 1) {
            await page.keyboard.press(keys.back)
            expect(await focusIsInSheet(page), `backward stop ${String(each + 1)} is in the sheet`).toBe(true)
          }

          // A press at a page control lands on the scrim, not on the control.
          const unreached = await page.evaluate(() => {
            const sheet = document.querySelector('[data-testid="sheet"]')
            const scrim = document.querySelector('[data-testid="sheet-scrim"]')
            const hits: string[] = []
            for (const each of Array.from(document.querySelectorAll<HTMLElement>('button, a[href]'))) {
              if (sheet?.contains(each) === true || scrim?.contains(each) === true) continue
              const box = each.getBoundingClientRect()
              if (box.width === 0 || box.height === 0) continue
              const x = box.x + box.width / 2
              const y = box.y + box.height / 2
              if (x < 0 || y < 0 || x > innerWidth || y > innerHeight) continue
              const hit = document.elementFromPoint(x, y)
              if (hit !== null && sheet?.contains(hit) !== true && scrim?.contains(hit) !== true) {
                hits.push((each.textContent ?? '').trim().slice(0, 30))
              }
            }
            return hits
          })
          expect(unreached, 'page controls a press reaches').toEqual([])
        })

        test('opening and closing shift no box of the page behind', async ({ page }) => {
          await openPage(page, opener, ratio)
          const read = (): Promise<BoxRead> =>
            page.evaluate(() => {
              const boxes: Record<string, { name: string; box: number[] }> = {}
              for (const each of Array.from(document.querySelectorAll<HTMLElement>('[data-box]'))) {
                const box = each.getBoundingClientRect()
                boxes[each.getAttribute('data-box') ?? ''] = {
                  name: `${each.tagName.toLowerCase()}.${each.className}`.slice(0, 50),
                  box: [box.x, box.y, box.width, box.height].map((n) => Math.round(n * 100))
                }
              }
              return {
                boxes,
                width: document.documentElement.clientWidth,
                bars: window.innerWidth - document.documentElement.clientWidth,
                scrolled: Math.round(window.scrollY * 100)
              }
            })
          // A drawer that the sheet closes is not part of the page that stays: it goes as the sheet comes.
          const goes = opener.returns === undefined ? '' : 'aside.sidebar, .scrim, '
          await page.evaluate((apart) => {
            let count = 0
            for (const each of Array.from(document.querySelectorAll<HTMLElement>('body *'))) {
              if (each.closest(`${apart}[data-testid="sheet"]`) !== null) continue
              each.setAttribute('data-box', String(count))
              count += 1
            }
          }, goes)
          const held: { before: BoxRead | null } = { before: null }
          await openSheet(page, opener, async () => {
            held.before = await read()
          })
          const before = held.before
          if (before === null) throw new Error('the page was not read')
          await settle(page)
          expect(boxChanges(before, await read()), 'while the sheet is open').toEqual([])
          await page.keyboard.press('Escape')
          await expect(sheetOf(page)).toBeHidden({ timeout: PRESENTATION_DEADLINE })
          expect(boxChanges(before, await read()), 'after the sheet has gone').toEqual([])
        })
      })
    }


    /** How a sheet is closed: from the keyboard, and by a pointer press on a control of the sheet or on its scrim. */
    const WAYS: readonly (readonly [string, (page: Page) => Promise<void>])[] = [
      ['Escape', (page) => page.keyboard.press('Escape')],
      ['the close control by the keyboard', (page) => activate(page, sheetOf(page).locator('[data-sheet-close]'))],
      ['the close control by a press', (page) => sheetOf(page).locator('[data-sheet-close]').click()],
      ['a press on the scrim', (page) => page.mouse.click(SCRIM_POINT.x, SCRIM_POINT.y)],
      ...(opener.choice === undefined
        ? []
        : ([
            [
              'a choice inside by the keyboard',
              (page: Page) => activate(page, (opener.choice as (page: Page) => Locator)(page))
            ],
            ['a choice inside by a press', (page: Page) => (opener.choice as (page: Page) => Locator)(page).click()]
          ] as const))
    ]
    for (const [way, close] of WAYS) {
      test(`the focus returns to what opened the sheet when ${way} closes it`, async ({ page }) => {
        await openPage(page, opener)
        await openSheet(page, opener)
        await close(page)
        await expect(sheetOf(page)).toBeHidden({ timeout: PRESENTATION_DEADLINE })
        await expect(
          (opener.returns ?? opener.control)(page),
          `the focus is on ${await whoHasTheFocus(page)}`
        ).toBeFocused()
      })
    }

    test('Space presses the sheet’s close control: a key the focused control uses is its own', async ({ page }) => {
      await openPage(page, opener)
      await openSheet(page, opener)
      await sheetOf(page).locator('[data-sheet-close]').focus()
      await page.keyboard.press('Space')
      await expect(sheetOf(page)).toBeHidden({ timeout: PRESENTATION_DEADLINE })
    })

    test('the page is held only while the sheet is open, so that what the focus is sent to is reachable', async ({
      page
    }) => {
      await openPage(page, opener)
      await openSheet(page, opener)
      expect(await reachablePageStops(page)).toEqual([])
      // Closed as the application's own request to go elsewhere closes it, which puts the focus on
      // a control of the page while the sheet is still going: nothing may have taken it from there.
      const state = await page.evaluate(async () => {
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))
        // Until the sheet says it is dismissed, then two frames more for what that sets going.
        await new Promise<void>((done) => {
          let frames = 30
          const next = (): void => {
            frames -= 1
            const dismissed = document.querySelector('[data-testid="sheet"]')?.getAttribute('data-open') === 'false'
            if (dismissed || frames <= 0) {
              requestAnimationFrame(() => {
                requestAnimationFrame(() => {
                  done()
                })
              })
            } else requestAnimationFrame(next)
          }
          requestAnimationFrame(next)
        })
        const sheet = document.querySelector('[data-testid="sheet"]')
        const free = Array.from(document.querySelectorAll<HTMLElement>('button')).find(
          (each) => sheet?.contains(each) !== true && each.closest('[inert]') === null
        )
        free?.focus()
        free?.setAttribute('data-free', '')
        return {
          leaving: sheet?.getAttribute('data-presentation') ?? null,
          modal: sheet?.getAttribute('aria-modal') ?? null,
          found: free !== undefined,
          focusTaken: free !== undefined && document.activeElement === free
        }
      })
      expect(state.leaving, 'the sheet is on its way out').toBe('leaving')
      expect(state.modal).not.toBe('true')
      expect(state.found, 'the page has a control that is not held').toBe(true)
      expect(state.focusTaken, 'a page control took the focus while the sheet went').toBe(true)
      // What the focus was sent to stays the focus: the sheet's own return is for a focus that is lost.
      await expect(sheetOf(page)).toBeHidden({ timeout: PRESENTATION_DEADLINE })
      await expect(page.locator('[data-free]'), 'the sheet took the focus back from a page control').toBeFocused()
    })

    test('the dialog is read as it was: its role, its name and whether it is modal', async ({ page }) => {
      await openPage(page, opener)
      await openSheet(page, opener)
      const dialogs = page.getByRole('dialog')
      await expect(dialogs).toHaveCount(1)
      const title = await sheetOf(page).locator('.dialog-header h2').innerText()
      await expect(page.getByRole('dialog', { name: title, exact: true })).toHaveAttribute('aria-modal', 'true')
      await page.keyboard.press('Escape')
      await expect(sheetOf(page)).toBeHidden({ timeout: PRESENTATION_DEADLINE })
    })
  })
}

test.describe('the pieces the cure adds', () => {
  const opener = OPENERS[0]
  if (opener === undefined) throw new Error('no sheet to open')

  test('the sheet’s layer has no role and no name of its own and draws no box', async ({ page }) => {
    await openPage(page, opener)
    await openSheet(page, opener)
    const layer = await page.evaluate(() => {
      const sheet = document.querySelector('[data-testid="sheet"]')
      const own = sheet?.parentElement
      if (own === null || own === undefined) return null
      return {
        display: getComputedStyle(own).display,
        attributes: own.getAttributeNames().sort(),
        holds: Array.from(own.children).map((each) => each.getAttribute('data-testid'))
      }
    })
    expect(layer).toEqual({
      display: 'contents',
      attributes: ['class'],
      holds: ['sheet-scrim', 'sheet']
    })
  })

  test('the page’s own announcement region is never silenced', async ({ page }) => {
    await openPage(page, opener)
    await openSheet(page, opener)
    const regions = await page.evaluate(() =>
      Array.from(document.querySelectorAll<HTMLElement>('[data-announcements]'))
        .filter((each) => each.closest('[data-testid="sheet"]') === null)
        .map((each) => ({ live: each.getAttribute('aria-live'), silenced: each.closest('[inert]') !== null }))
    )
    expect(regions.length, 'the page has its region').toBeGreaterThan(0)
    expect(regions.every((each) => each.live === 'polite' && !each.silenced)).toBe(true)
    await page.keyboard.press('Escape')
    await expect(sheetOf(page)).toBeHidden({ timeout: PRESENTATION_DEADLINE })
  })

  test('the keys a text field and a radio use are theirs, in the sheet of a new session', async ({ page }) => {
    const opener = OPENERS[2]
    if (opener === undefined) throw new Error('no sheet to open')
    await openPage(page, opener)
    await openSheet(page, opener)
    const field = sheetOf(page).getByLabel('Directory')
    await field.focus()
    // What a key does in a field differs by system (Home scrolls on a Mac), so the case reads whether
    // the key was left alone, at the end of the way it travels, and what Space typed.
    await page.evaluate(() => {
      const cancelled: string[] = []
      ;(window as unknown as { cancelledKeys: string[] }).cancelledKeys = cancelled
      window.addEventListener('keydown', (event) => {
        if (event.defaultPrevented) cancelled.push(event.key)
      })
    })
    await page.keyboard.type('a b')
    for (const key of ['Home', 'End', 'ArrowDown', 'ArrowUp', 'PageDown', 'PageUp']) {
      await page.keyboard.press(key)
    }
    expect(
      await page.evaluate(() => (window as unknown as { cancelledKeys: string[] }).cancelledKeys),
      'a key the field reads for itself was cancelled'
    ).toEqual([])
    await expect(field, 'Space typed a space').toHaveValue('a b')
    const radios = sheetOf(page).getByRole('radio')
    await expect(radios).toHaveCount(2)
    await radios.first().check()
    await radios.first().focus()
    await page.keyboard.press('ArrowDown')
    await expect(radios.nth(1), 'an arrow key moves the choice of a radio').toBeChecked()
  })

  test('the drawer’s own inert state is what it was after the sheet it opened has gone', async ({ page }) => {
    const drawer = OPENERS[1]
    if (drawer === undefined) throw new Error('no drawer')
    await openPage(page, drawer)
    await openSheet(page, drawer)
    const sidebar = page.locator('aside.sidebar')
    // The drawer is closed, and a closed drawer is inert, whoever else holds the page.
    await expect(sidebar).toHaveAttribute('inert', '')
    await page.keyboard.press('Escape')
    await expect(sheetOf(page)).toBeHidden({ timeout: PRESENTATION_DEADLINE })
    await expect(sidebar, 'a closed drawer stays inert').toHaveAttribute('inert', '')
    await expect(page.locator('.workspace')).not.toHaveAttribute('inert', /.*/)
    await expect(menuOf(page)).toBeFocused()
    // Opened again, the drawer is not inert, and its own stillness is its own.
    await menuOf(page).press('Enter')
    await expect(page.locator('aside.sidebar[data-open="true"]')).not.toHaveAttribute('inert', /.*/)
  })
})

test.describe('where the web view has no inert', () => {
  test.beforeEach(async ({ page }) => {
    await page.addInitScript(() => {
      delete (HTMLElement.prototype as unknown as { inert?: boolean }).inert
    })
  })

  for (const opener of OPENERS.slice(0, 3)) {
    test(`the keyboard and the pointer still cannot reach the page behind: ${opener.name}`, async ({ page }) => {
      await openPage(page, opener)
      expect(await page.evaluate(() => 'inert' in HTMLElement.prototype), 'the feature test is off').toBe(false)
      let before: Record<string, number> = {}
      await openSheet(page, opener, async () => {
        await scrollablePage(page)
        before = await positions(page)
      })

      const keys = tabKeys()
      for (let each = 0; each < 40; each += 1) {
        await page.keyboard.press(each % 2 === 0 ? keys.forward : keys.back)
        expect(await focusIsInSheet(page), `stop ${String(each + 1)} is in the sheet`).toBe(true)
      }
      const reached = await page.evaluate(() => {
        const sheet = document.querySelector('[data-testid="sheet"]')
        const scrim = document.querySelector('[data-testid="sheet-scrim"]')
        return Array.from(document.querySelectorAll<HTMLElement>('button, a[href]')).filter((each) => {
          if (sheet?.contains(each) === true || scrim?.contains(each) === true) return false
          // The harness's own strip sits above every scrim and is not part of the product's page.
          if (each.closest('#kr-strip') !== null) return false
          const box = each.getBoundingClientRect()
          if (box.width === 0 || box.height === 0) return false
          const x = box.x + box.width / 2
          const y = box.y + box.height / 2
          if (x < 0 || y < 0 || x > innerWidth || y > innerHeight) return false
          const hit = document.elementFromPoint(x, y)
          return hit !== null && sheet?.contains(hit) !== true && scrim?.contains(hit) !== true
        }).length
      })
      expect(reached, 'page controls a press reaches').toBe(0)

      // The wheel is held by the sheet's own listener, which does not need `inert`.
      await page.mouse.move(SCRIM_POINT.x, SCRIM_POINT.y)
      await page.mouse.wheel(0, 400)
      await page.mouse.wheel(0, -800)
      await settle(page)
      expect(await positions(page)).toEqual(before)
    })
  }
})

test.describe('with a touch screen', () => {
  test('a touch that scrolls over the scrim moves nothing behind it', async ({ page, browserName }) => {
    test.skip(browserName !== 'chromium', 'only this engine can be given a scroll by touch from the test')
    const opener = OPENERS[0]
    if (opener === undefined) throw new Error('no sheet to open')
    // The page is a touch screen's from the start, as it is for a person who holds one.
    const client = await page.context().newCDPSession(page)
    await client.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 1 })
    await openPage(page, opener)
    let before: Record<string, number> = {}
    await openSheet(page, opener, async () => {
      await scrollablePage(page)
      before = await positions(page)
    })
    const after: Record<string, number>[] = []
    for (const distance of [-300, 300]) {
      await client.send('Input.synthesizeScrollGesture', {
        x: SCRIM_POINT.x,
        y: SCRIM_POINT.y + 100,
        yDistance: distance,
        gestureSourceType: 'touch',
        speed: 1200
      })
      await settle(page)
      after.push(await positions(page))
    }
    expect(after, 'where the page is after each gesture').toEqual([before, before])
  })
})
