/**
 * A phone's first launch in both engines the page runs in, at the default text size and the
 * largest: with no host paired only pairing shows, the value to compare is whole, the two steps
 * after it follow, and every control is a finger tall. The scripted host stands in for native code.
 */

import { expect, test, type Locator, type Page } from './page-errors'

import { screenshotPath } from './evidence'
import { androidWindow, expectKeyboardDown, keyboard } from './keyboard'
import { brokenAddress, brokenWords, overrunning } from './layout'
import type { AccountView, ListedComputer, MachinesView } from '../src/model/account'

/** The largest accessibility size's body text, 53 points, against 17 at the default setting. */
const LARGEST = 53 / 17

/** The narrowest phone: the account's computers are read there with nothing to spare. */
const NARROWEST = { width: 320, height: 568 } as const

/** What a finger needs to hit, in points on iOS and density-independent pixels on Android. */
const TARGET = { ios: 44, android: 48 } as const

const STUDIO = {
  reference: 'studio-reference',
  in_use: true,
  name: 'studio',
  mark: '3fa9-1c07-b2e4-77ab',
  owner: false,
  authority: 'answer questions',
  grant_expires_at_ms: null,
  in_contact: true
}

/** An account that is signed in and may read the list of its computers. */
const SIGNED_IN: AccountView = {
  state: 'signed_in',
  email: 'sam@example.com',
  name: null,
  usage_readable: false,
  machines_readable: true,
  generation: 'grant-1',
  mark: 'an-account-mark',
  outcome: null
}

function listedComputer(number: number, platform: string): ListedComputer {
  return {
    reference: `listed-reference-${String(number)}`,
    platform,
    mark: `90c${String(number)}-77aa-02ee-5d13`,
    here: false,
    listed_at_ms: Date.UTC(2026, 11, 3, 12)
  }
}

/** What the scripted host answers before the screen of the account's computers opens. */
interface Scene {
  readonly account: AccountView
  readonly machines: MachinesView
}

/** The screens that the account's computers draw once the account is signed in, each with what it shows. */
const ACCOUNT_STATES: readonly {
  readonly name: string
  readonly slug: string
  readonly scene: Scene
  readonly heading: string
  readonly buttons: readonly string[]
  /** What the screen shows that is a line or a control: each is whole on the screen when it is scrolled to. */
  readonly shows: readonly string[]
  /** What the screen says in a paragraph, which may be taller than the window at the largest text size. */
  readonly reads: readonly string[]
}[] = [
  {
    name: 'a sign-in that cannot read the list',
    slug: 'no-scope',
    scene: { account: { ...SIGNED_IN, machines_readable: false }, machines: { state: 'no_scope' } },
    heading: "Sign in again to see your account's computers.",
    buttons: ['Sign in', 'Back', 'Sign out'],
    shows: ['account-who'],
    reads: []
  },
  {
    name: 'a list that could not be read',
    slug: 'could-not-read',
    scene: { account: SIGNED_IN, machines: { state: 'could_not_read' } },
    heading: "Could not read your account's computers.",
    buttons: ['Try again', 'Back', 'Sign out'],
    shows: ['account-who'],
    reads: []
  },
  {
    name: 'a service that lists no computers',
    slug: 'not-offered',
    scene: { account: SIGNED_IN, machines: { state: 'not_offered' } },
    heading: 'This service does not list computers.',
    buttons: ['Back', 'Sign out'],
    shows: ['account-who'],
    reads: []
  },
  {
    name: 'a list with no computer in it',
    slug: 'none-listed',
    scene: { account: SIGNED_IN, machines: { state: 'listed', generation: 'grant-1', rows: [] } },
    heading: 'No computers are listed.',
    buttons: ['Back', 'Sign out'],
    shows: ['account-who'],
    reads: ['none-listed-line']
  }
]

/** The scripted host's answers, set before the screen of the account's computers opens. */
async function arrange(page: Page, scene: Scene): Promise<void> {
  await page.evaluate((arranged) => {
    window.krTestHost?.account.setMachines(arranged.machines)
    window.krTestHost?.account.set(arranged.account)
  }, scene)
}

/** A control is whole on the screen and was scrolled to, as a finger reaches it. */
async function reached(control: Locator, name: string): Promise<void> {
  await control.scrollIntoViewIfNeeded()
  await expect(control, `${name} is whole on the screen`).toBeInViewport({ ratio: 1 })
}

/**
 * A paragraph is read by scrolling to it and is not held to lie whole in the window: at the largest
 * text size it can be taller than the window. It starts on the screen once scrolled to, and it runs
 * past neither side of the window.
 */
async function readable(page: Page, paragraph: Locator, name: string): Promise<void> {
  await paragraph.scrollIntoViewIfNeeded()
  await expect(paragraph, `${name} is on the screen`).toBeInViewport()
  const box = await paragraph.boundingBox()
  const width = page.viewportSize()?.width ?? 0
  expect(box?.x ?? -1, `${name} starts inside the left edge`).toBeGreaterThanOrEqual(0)
  expect((box?.x ?? width + 1) + (box?.width ?? width + 1), `${name} ends inside the right edge`).toBeLessThanOrEqual(
    width
  )
}

/** The ratio the system gives the page, set before it loads, as a phone that already had it opens it. */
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

/** A control is as tall as the platform asks of a finger: the full 44 on iOS and 48 on Android. */
async function expectFingerTall(
  control: Locator,
  surface: keyof typeof TARGET,
  name: string
): Promise<void> {
  const box = await control.boundingBox()
  // The browser's box is a 32-bit float at a fractional position, so it is read to two decimals: 47.99 still fails.
  const height = Math.round((box?.height ?? 0) * 100) / 100
  expect(height, `${name} is a finger tall`).toBeGreaterThanOrEqual(TARGET[surface])
}

function shot(name: string): string {
  return screenshotPath(`kr-first-run-${name}-${test.info().project.name}`)
}

/** A picture of the screen once its own arrival has finished, not of its first frame. */
async function picture(page: Page, name: string): Promise<void> {
  await page.evaluate(() =>
    Promise.all(document.getAnimations().map((animation) => animation.finished)).then(() => undefined)
  )
  await page.screenshot({ path: shot(name) })
}

/**
 * Whether a finger at the centre of the control lands on it once the page has scrolled: the control's
 * centre lies inside the screen and nothing is drawn over it.
 *
 * The law is reach by the page's own scroll, not every control inside one screen: at the largest text
 * the controls cannot all lie in one. For `'middle'` the page's own scroller (`document.scrollingElement`,
 * and no other element's scroll) moves to the position that brings the control's centre to the screen's
 * middle, worked out from the control's box and held inside the scroll range. For `'end'` it moves to
 * the end of the page and the control's lower edge must also lie inside the screen: that holds the
 * page's end, which the old method of scrolling to it held by the way.
 */
async function reachedByScroll(control: Locator, at: 'middle' | 'end'): Promise<boolean> {
  return control.evaluate((element, where) => {
    const root = document.scrollingElement ?? document.documentElement
    const farthest = Math.max(0, root.scrollHeight - root.clientHeight)
    if (where === 'end') {
      root.scrollTo(0, farthest)
    } else {
      const before = element.getBoundingClientRect()
      const wanted = root.scrollTop + before.top + before.height / 2 - window.innerHeight / 2
      root.scrollTo(0, Math.min(Math.max(wanted, 0), farthest))
    }
    const box = element.getBoundingClientRect()
    if (where === 'end' && (box.bottom < 0 || box.bottom > window.innerHeight)) return false
    const x = box.left + box.width / 2
    const y = box.top + box.height / 2
    if (x < 0 || x > window.innerWidth || y < 0 || y > window.innerHeight) return false
    const hit = document.elementFromPoint(x, y)
    return hit !== null && element.contains(hit)
  }, at)
}

/** The camera's refusal, shown under the text: the scripted host answers the scan with a denial. */
async function showCameraRefusal(page: Page): Promise<void> {
  await page.evaluate(() => {
    window.krTestHost?.setIntake('camera', {
      invitation: null,
      failure: 'camera_denied',
      cleared: false,
      declined: false,
      cancelled: false
    })
  })
  await page.getByRole('button', { name: 'Scan code', exact: true }).click()
  await expect(page.getByTestId('paste-failure')).toBeVisible()
}

/**
 * What a small phone holds of the first screen, with whatever stands under its text: one measured
 * root, no line past the screen, the address broken after its slash first, no word of the steps cut
 * that would fit, every control that the screen shows at its thumb reached by the page's own scroll
 * with a hit at its centre, and the lower edge of the last of them inside the screen at the page's end.
 */
async function expectSmallPhoneWhole(page: Page, name: string): Promise<void> {
  await picture(page, name)
  await expect(page.locator('.first-run-page'), 'one root is measured').toHaveCount(1)
  expect(await overrunning(page, '.first-run-page'), 'no line passes the screen').toEqual([])
  expect(await brokenAddress(page, '[data-testid="setup-guide-address"]'), 'the address breaks after its slash').toEqual(
    []
  )
  expect(await brokenWords(page, '.first-run-steps'), 'no word of the steps is cut that would fit').toEqual([])
  const account = "See your account's computers"
  const names = (await page.getByRole('button', { name: account, exact: true }).count()) > 0
    ? ['Scan code', 'Enter code', account]
    : ['Scan code', 'Enter code']
  for (const [index, control] of names.entries()) {
    const button = page.getByRole('button', { name: control, exact: true })
    expect(await reachedByScroll(button, 'middle'), `${control} is reached by the page's scroll`).toBe(true)
    if (index === names.length - 1) {
      expect(await reachedByScroll(button, 'end'), `${control}, the last control, ends inside the screen at the page's end`).toBe(
        true
      )
    }
  }
}

async function pan(page: Page, top: number): Promise<void> {
  await page.evaluate((offset) => {
    const viewport = window.visualViewport
    if (!viewport) throw new Error('Missing visual viewport')
    Object.defineProperty(viewport, 'offsetTop', { configurable: true, value: offset })
    viewport.dispatchEvent(new Event('scroll'))
  }, top)
}

/** Check the actual hit point. Playwright alone can click through a simulated keyboard. */
async function aboveKeyboard(control: Locator, scroll: boolean): Promise<void> {
  await expect.poll(() => control.evaluate((node, move) => {
    const viewport = window.visualViewport
    if (!viewport) return false
    const form = node.closest('main')
    if (form && form.scrollHeight > form.clientHeight && !/^(auto|scroll)$/.test(getComputedStyle(form).overflowY)) {
      return false
    }
    if (move) node.scrollIntoView({ block: 'center' })
    const box = node.getBoundingClientRect()
    const x = box.left + box.width / 2
    const y = box.top + box.height / 2
    return box.left >= 0 && box.right <= window.innerWidth &&
      box.top >= viewport.offsetTop && box.bottom <= viewport.offsetTop + viewport.height &&
      node.contains(document.elementFromPoint(x, y))
  }, scroll), { message: `Reach ${control.toString()} above the keyboard` }).toBe(true)
}

async function wheelToBack(page: Page, back: Locator): Promise<void> {
  const form = page.getByRole('main')
  await expect(form).toHaveCSS('overflow-y', /^(auto|scroll)$/)
  await page.mouse.move(12, 160)
  await page.mouse.wheel(0, 5000)
  await expect.poll(() => form.evaluate((node) =>
    node.scrollHeight - node.clientHeight - node.scrollTop
  )).toBeLessThanOrEqual(1)
  await aboveKeyboard(back, false)
}

for (const surface of ['ios', 'android'] as const) {
  for (const [size, ratio] of [
    ['the default text size', 1],
    ['the largest text size', LARGEST]
  ] as const) {
    const label = `${surface}-${ratio === 1 ? 'default' : 'largest'}`

    test.describe(`the first launch on ${surface} at ${size}`, () => {
      test.beforeEach(async ({ page }) => {
        await withSystemTextScale(page, ratio)
        await page.setViewportSize({ width: 390, height: 844 })
        await page.goto(`/harness.html?surface=${surface}&first_run=1&scan=both`)
        await expect(page.getByRole('heading', { name: 'Pair your computer' })).toBeVisible()
      })

      for (const phone of [NARROWEST, { width: 390, height: 844 }]) {
        test(`keeps pairing actions above the keyboard at ${String(phone.width)}px`, async ({ page }) => {
          const small = phone.width === 320
          const inset = small ? 224 : 330
          if (small) await page.emulateMedia({ reducedMotion: 'reduce', contrast: 'more' })
          await page.setViewportSize(phone)
          await page.evaluate(() => document.documentElement.style.setProperty('--safe-bottom', '34px'))
          await page.getByRole('button', { name: 'Enter code' }).click()
          const field = page.getByTestId('code-input')
          const pair = page.getByTestId('pair')
          const back = page.getByTestId('enter-back')
          await expect(field).toBeFocused()
          if (small) {
            expect(await page.evaluate(() => matchMedia('(prefers-contrast: more)').matches)).toBe(true)
            await expect(field).toHaveCSS('border-top-width', '2px')
          }
          await field.fill('123')
          await expect(pair).toBeDisabled()
          await keyboard(page, inset)
          await aboveKeyboard(field, false)
          await field.fill('AbCd-EfG-H23')
          await expect(pair).toBeEnabled()
          await picture(page, `keyboard-${label}-${String(phone.width)}`)
          const scroll = small || ratio !== 1
          await aboveKeyboard(pair, scroll)
          expect(await field.evaluate((node) => parseFloat(getComputedStyle(node).fontSize))).toBeGreaterThanOrEqual(16)
          await pan(page, 64)
          await expect.poll(async () => (await page.getByRole('main').boundingBox())?.y).toBe(64)
          for (const id of ['code-input', 'pair', 'paste-invitation', 'choose-photo', 'enter-back']) {
            await aboveKeyboard(page.getByTestId(id), scroll)
          }
          const bounds = await back.evaluate((node) => {
            const main = node.closest('main')
            if (!main) throw new Error('Missing form page')
            main.scrollTop = main.scrollHeight
            return { bottom: node.getBoundingClientRect().bottom, overflow: main.scrollWidth - main.clientWidth }
          })
          expect(bounds.bottom).toBeLessThanOrEqual(64 + phone.height - inset - 33)
          expect(bounds.overflow).toBe(0)
          await pan(page, 0)
          if (ratio === 1) {
            await keyboard(page, 144)
            await page.setViewportSize({ width: phone.height, height: phone.width })
            await expect.poll(async () => (await page.getByRole('main').boundingBox())?.height).toBe(phone.width - 144)
            await aboveKeyboard(field, false)
            await aboveKeyboard(pair, true)
            await aboveKeyboard(back, true)
            await page.setViewportSize(phone)
          }
          await keyboard(page, 0)
          await expect.poll(async () => (await page.getByRole('main').boundingBox())?.height).toBe(phone.height)
          await expect(field).toHaveValue('AbCd-EfG-H23')
          await keyboard(page, inset)
          await aboveKeyboard(back, true)
          await back.click()
          await expectKeyboardDown(page, 'Back closes the keyboard')
          await expect(page.getByRole('heading', { name: 'Pair your computer' })).toBeVisible()
          expect(await page.evaluate(() => window.krTestHost?.startedCodes)).toEqual([])
        })
      }

      test('keeps service actions and a rejected address in reach above the keyboard', async ({ page }) => {
        await page.setViewportSize(NARROWEST)
        await page.evaluate(() => {
          window.krTestHost?.setPairing({
            state: {
              state: 'ended',
              failure: { kind: 'service_not_pairing', tries_left: null },
              mode: 'code',
              service: 'reach.kala.to'
            }
          })
        })
        await page.getByTestId('failure-action').click()
        const field = page.getByTestId('service-input')
        const current = page.getByTestId('service-current')
        const back = page.getByTestId('service-back')
        await expect(current).toHaveText('reach.kala.to')
        await field.fill('invalid')
        await keyboard(page, 224)
        await pan(page, 96)
        await aboveKeyboard(field, true)
        await aboveKeyboard(page.getByTestId('save-service'), true)
        await wheelToBack(page, back)
        await expect(field).toBeFocused()
        await expect(current).toHaveText('reach.kala.to')
        expect(await page.evaluate(() => window.krTestHost?.requestedOrigins)).toEqual([])
        await aboveKeyboard(field, true)
        await field.press('Enter')
        const notice = page.locator('.toast')
        await expect(notice).toContainText('That is not a service this device can use.')
        await expect(field).toBeFocused()
        await aboveKeyboard(notice, false)
        await aboveKeyboard(field, false)
        await aboveKeyboard(notice.getByRole('button', { name: 'Dismiss' }), false)
        await picture(page, `service-error-${label}`)
        await expect(current).toHaveText('reach.kala.to')
        await notice.getByRole('button', { name: 'Dismiss' }).click()
        await expect(notice).toHaveCount(0)
        await field.fill('https://pair.example.org')
        await keyboard(page, 224)
        await wheelToBack(page, back)
        await back.click()
        await pan(page, 0)
        await expectKeyboardDown(page, 'Back closes the service keyboard')
        await expect(page.getByRole('heading', { name: 'Pair your computer' })).toBeVisible()
        expect(await page.evaluate(() => window.krTestHost?.requestedOrigins)).toEqual(['invalid'])
      })

      test('lets a person paste above the keyboard and cancel before pairing', async ({ page }) => {
        await page.evaluate(() => {
          window.krTestHost?.setIntake('pasteboard', {
            invitation: {
              mode: 'code',
              origin_host: 'reach.kala.to',
              names_another_origin: false,
              rights: null,
              authority: null,
              grant_expires_at_ms: null,
              expires_at_ms: null
            },
            failure: null,
            cleared: false,
            declined: false,
            cancelled: false
          })
        })
        await page.getByRole('button', { name: 'Enter code' }).click()
        await expect(page.getByTestId('code-input')).toBeFocused()
        await keyboard(page, 330)
        const paste = page.getByTestId('paste-invitation')
        await aboveKeyboard(paste, true)
        await paste.click()
        await expectKeyboardDown(page, 'A pasted invitation closes the keyboard')
        await expect(page.getByRole('heading', { name: 'Pair with this code?' })).toBeFocused()
        await expect(page.getByTestId('pair-invitation')).toBeEnabled()
        expect(await page.evaluate(() => window.krTestHost?.startedReads.count)).toBe(0)
        expect(await page.evaluate(() => window.krTestHost?.stops.count)).toBe(0)
        await page.getByTestId('cancel-invitation').click()
        await expect(page.getByRole('heading', { name: 'Enter code' })).toBeFocused()
        expect(await page.evaluate(() => window.krTestHost?.stops.count)).toBe(1)
        expect(await page.evaluate(() => window.krTestHost?.startedReads.count)).toBe(0)
        expect(await page.evaluate(() => window.krTestHost?.startedCodes)).toEqual([])
        await paste.click()
        await page.getByTestId('pair-invitation').click()
        await expect(page.getByTestId('pairing-status')).toBeVisible()
        expect(await page.evaluate(() => window.krTestHost?.startedReads.count)).toBe(1)
      })

      test('shows only pairing, with no tab, and Scan code and Enter code a finger tall', async ({ page }) => {
        await expect(page.locator('.m-shell')).toHaveCount(0)
        for (const name of ['Scan code', 'Enter code']) {
          await expectFingerTall(page.getByRole('button', { name, exact: true }), surface, name)
        }
        await picture(page, `pair-${label}`)
        expect(await overrunning(page, '.first-run-page')).toEqual([])
      })

      test('says how KalaReach gets onto the computer, with no line past the screen of a small phone and every control at its thumb in reach', async ({
        page
      }) => {
        await page.setViewportSize({ width: 320, height: 568 })
        const steps = page.getByTestId('install-steps').getByRole('listitem')
        await expect(steps).toHaveCount(3)
        await expect(page.getByTestId('setup-guide-address')).toHaveText('reach.kala.to/tester')
        await expectSmallPhoneWhole(page, `pair-small-${label}`)
      })

      test('holds the same on a small phone with the camera refusal shown and its details open', async ({
        page
      }) => {
        await page.setViewportSize({ width: 320, height: 568 })
        await showCameraRefusal(page)
        await page.getByText('Details', { exact: true }).click()
        await expectSmallPhoneWhole(page, `pair-small-refusal-${label}`)
      })

      test('gives the way to the settings and the long words a finger of room', async ({ page }) => {
        await showCameraRefusal(page)
        await expectFingerTall(page.getByRole('button', { name: 'Open Settings', exact: true }), surface, 'Open Settings')
        await expectFingerTall(page.getByText('Details', { exact: true }), surface, 'Details')
      })

      test('shows the value whole, then who is paired, then the question about notifications', async ({
        page
      }) => {
        await page.evaluate(() => {
          window.krTestHost?.setPairing({
            state: {
              state: 'awaiting_approval',
              value: 'f3c1 46fd',
              expires_at_ms: Date.now() + 5 * 60_000,
              rights: ['view'],
              authority: 'answer questions',
              grant_expires_at_ms: null
            }
          })
        })
        await expect(page.getByRole('heading', { name: 'Type this value on your computer' })).toBeVisible()
        await expect(page.getByTestId('verification-value')).toBeVisible()
        await expectFingerTall(page.getByRole('button', { name: 'Stop waiting', exact: true }), surface, 'Stop waiting')
        await picture(page, `value-${label}`)
        expect(await overrunning(page, '.first-run-page'), 'the value runs past no edge').toEqual([])
        await page.evaluate(() => {
          window.scrollTo(0, 400)
        })

        await page.evaluate((host) => {
          window.krTestHost?.setPairing({
            state: {
              state: 'paired',
              host: { name: 'studio', owner: false, authority: 'answer questions', grant_expires_at_ms: null }
            },
            hosts: [host]
          })
        }, STUDIO)
        await expect(page.getByRole('heading', { name: 'Paired with studio' })).toBeVisible()
        await expect(page.locator('.m-shell')).toHaveCount(0)
        expect(await page.evaluate(() => window.scrollY), 'a new screen starts at its top').toBe(0)
        await expectFingerTall(
          page.getByRole('button', { name: 'Set up notifications', exact: true }),
          surface,
          'Set up notifications'
        )
        await picture(page, `paired-${label}`)
        await page.getByRole('button', { name: 'Set up notifications', exact: true }).click()

        await expect(page.getByRole('heading', { name: 'Tell me when an agent needs me' })).toBeVisible()
        for (const name of ['Turn on notifications', 'Not now']) {
          await expectFingerTall(page.getByRole('button', { name, exact: true }), surface, name)
        }
        await picture(page, `notify-${label}`)
        expect(await overrunning(page, '.first-run-page')).toEqual([])

        // The question takes a press once it has stood still.
        await expect(page.getByRole('main')).toHaveAttribute('data-settled', 'true')
        await page.getByRole('button', { name: 'Not now', exact: true }).click()
        await expect(page.locator('.m-shell')).toBeVisible()
      })

      test('does not answer the question for a press that began on Set up notifications', async ({ page }) => {
        await page.evaluate((host) => {
          const controls = window.krTestHost
          ;(window as unknown as { heldStop?: { answer(): void } }).heldStop = controls?.holdStop()
          controls?.setPairing({
            state: {
              state: 'paired',
              host: { name: 'studio', owner: false, authority: 'answer questions', grant_expires_at_ms: null }
            },
            hosts: [host]
          })
        }, STUDIO)
        const done = page.getByRole('button', { name: 'Set up notifications', exact: true })
        await expect(done).toBeVisible()
        await done.click()
        // A second press begins on Set up notifications, and the question shows before it ends.
        const box = await done.boundingBox()
        const x = (box?.x ?? 0) + (box?.width ?? 0) / 2
        const y = (box?.y ?? 0) + (box?.height ?? 0) / 2
        await page.mouse.move(x, y)
        await page.mouse.down()
        await page.evaluate(() => {
          ;(window as unknown as { heldStop?: { answer(): void } }).heldStop?.answer()
        })
        await expect(page.getByRole('heading', { name: 'Tell me when an agent needs me' })).toBeVisible()
        await page.mouse.up()
        await expect(page.getByRole('heading', { name: 'Tell me when an agent needs me' })).toBeVisible()
        await expect(page.locator('.m-shell')).toHaveCount(0)
      })

      test.describe('at 320 by 568', () => {
        test.beforeEach(async ({ page }) => {
          await page.setViewportSize(NARROWEST)
          await expect(page.getByRole('heading', { name: 'Pair your computer' })).toBeVisible()
        })

        test('keeps the first screen whole with the quiet way to the account, and Back returns to it', async ({
          page
        }) => {
          const see = page.getByRole('button', { name: "See your account's computers", exact: true })
          for (const name of ['Scan code', 'Enter code']) {
            await reached(page.getByRole('button', { name, exact: true }), name)
          }
          await reached(see, "See your account's computers")
          await expectFingerTall(see, surface, "See your account's computers")
          expect(await overrunning(page, '.first-run-page')).toEqual([])
          await picture(page, `pair-narrow-${label}`)

          await see.click()
          const title = page.getByRole('heading', { name: "Sign in to see your account's computers." })
          await expect(title).toBeVisible()
          await expect(title, 'the heading takes the focus when the screen opens').toBeFocused()
          await expect(page.locator('.m-shell')).toHaveCount(0)
          for (const name of ['Sign in', 'Back']) {
            const control = page.getByRole('button', { name, exact: true })
            await reached(control, name)
            await expectFingerTall(control, surface, name)
          }
          expect(await overrunning(page, '.first-run-page')).toEqual([])
          await picture(page, `account-signed-out-${label}`)

          await page.getByRole('button', { name: 'Back', exact: true }).click()
          await expect(page.getByRole('heading', { name: 'Pair your computer' })).toBeVisible()
          await expect(see, 'Back returns the focus to the button that opened the screen').toBeFocused()
        })

        for (const state of ACCOUNT_STATES) {
          test(`shows ${state.name}: its heading takes the focus, each line and control is whole on the screen, each control is a finger tall, and no sentence runs past an edge`, async ({
            page
          }) => {
            await arrange(page, state.scene)
            await page.getByRole('button', { name: "See your account's computers", exact: true }).click()
            const title = page.getByRole('heading', { name: state.heading })
            await expect(title).toBeVisible()
            await expect(title, 'the heading takes the focus when the screen opens').toBeFocused()
            await expect(page.locator('.m-shell')).toHaveCount(0)
            for (const name of state.buttons) {
              const control = page.getByRole('button', { name, exact: true })
              await reached(control, name)
              await expectFingerTall(control, surface, name)
            }
            for (const id of state.shows) await reached(page.getByTestId(id), id)
            for (const id of state.reads) await readable(page, page.getByTestId(id), id)
            expect(await overrunning(page, '.first-run-page')).toEqual([])
            await picture(page, `account-${state.slug}-${label}`)
          })
        }

        test('shows the listed computers, their details and the question before a removal, whole', async ({
          page
        }) => {
          await arrange(page, {
            account: SIGNED_IN,
            machines: {
              state: 'listed',
              generation: 'grant-1',
              rows: [listedComputer(1, 'macOS'), listedComputer(2, 'Windows')]
            }
          })
          await page.getByRole('button', { name: "See your account's computers", exact: true }).click()
          const title = page.getByRole('heading', { name: 'Listed in your account' })
          await expect(title).toBeVisible()
          await expect(title, 'the heading takes the focus when the screen opens').toBeFocused()
          await expect(page.getByTestId('listed-card')).toHaveCount(2)
          for (const name of ['Details of macOS', 'Details of Windows', 'Back', 'Sign out']) {
            const control = page.getByRole('button', { name, exact: true })
            await reached(control, name)
            await expectFingerTall(control, surface, name)
          }
          await reached(page.getByTestId('listed-pair-line'), 'On that computer, run kr pair.')
          expect(await overrunning(page, '.first-run-page')).toEqual([])
          await picture(page, `account-listed-${label}`)

          await page.getByRole('button', { name: 'Details of macOS', exact: true }).click()
          await reached(page.getByTestId('listed-day'), 'the day it was listed')
          const remove = page.getByTestId('remove-listed')
          await reached(remove, 'Remove')
          await expectFingerTall(remove, surface, 'Remove')
          expect(await overrunning(page, '.first-run-page')).toEqual([])
          await picture(page, `account-details-${label}`)

          await remove.click()
          for (const id of ['keep-listed', 'remove-listed-confirm']) {
            const control = page.getByTestId(id)
            await reached(control, id)
            await expectFingerTall(control, surface, id)
          }
          expect(await overrunning(page, '.first-run-page')).toEqual([])
          await picture(page, `account-remove-${label}`)
          await page.getByTestId('keep-listed').click()
          await expect(page.getByTestId('listed-card')).toHaveCount(2)
        })

        test('gives the screen to a pairing that waits for approval when it starts while the account shows', async ({
          page
        }) => {
          await arrange(page, {
            account: SIGNED_IN,
            machines: { state: 'listed', generation: 'grant-1', rows: [listedComputer(1, 'macOS')] }
          })
          await page.getByRole('button', { name: "See your account's computers", exact: true }).click()
          await expect(page.getByRole('heading', { name: 'Listed in your account' })).toBeVisible()
          await page.evaluate(() => {
            window.krTestHost?.setPairing({
              state: {
                state: 'awaiting_approval',
                value: 'f3c1 46fd',
                expires_at_ms: Date.now() + 5 * 60_000,
                rights: ['view'],
                authority: 'answer questions',
                grant_expires_at_ms: null
              }
            })
          })
          await expect(page.getByRole('heading', { name: 'Type this value on your computer' })).toBeVisible()
          await expect(page.getByRole('heading', { name: 'Listed in your account' })).toHaveCount(0)
          await expect(page.getByTestId('verification-value')).toBeVisible()
          expect(await overrunning(page, '.first-run-page'), 'the value runs past no edge').toEqual([])
        })

        test('gives the screen to a pasted invitation that arrives while the account shows', async ({ page }) => {
          await arrange(page, {
            account: SIGNED_IN,
            machines: { state: 'listed', generation: 'grant-1', rows: [listedComputer(1, 'macOS')] }
          })
          await page.getByRole('button', { name: "See your account's computers", exact: true }).click()
          await expect(page.getByRole('heading', { name: 'Listed in your account' })).toBeVisible()
          await expect(page.getByTestId('listed-card')).toHaveCount(1)
          await page.evaluate(() => {
            window.krTestHost?.setPairing({
              invitation: {
                mode: 'code',
                origin_host: 'reach.kala.to',
                names_another_origin: false,
                rights: null,
                authority: null,
                grant_expires_at_ms: null,
                expires_at_ms: null
              }
            })
          })
          await expect(page.getByRole('heading', { name: 'Pair with this code?' })).toBeVisible()
          await expect(page.getByRole('heading', { name: 'Listed in your account' })).toHaveCount(0)
          await expect(page.getByTestId('listed-card')).toHaveCount(0)
          await expect(page.getByTestId('account-who')).toHaveCount(0)
          expect(await overrunning(page, '.first-run-page')).toEqual([])
        })
      })
    })
  }
}

test('Android keyboard resize keeps the service error clear of the address and Dismiss', async ({ page }) => {
  await withSystemTextScale(page, LARGEST)
  await page.setViewportSize(NARROWEST)
  await page.goto('/harness.html?surface=android&first_run=1&scan=both')
  await expect(page.getByRole('heading', { name: 'Pair your computer' })).toBeVisible()
  await page.evaluate(() => {
    window.krTestHost?.setPairing({
      state: {
        state: 'ended',
        failure: { kind: 'service_not_pairing', tries_left: null },
        mode: 'code',
        service: 'reach.kala.to'
      }
    })
  })
  await page.getByTestId('failure-action').click()
  const field = page.getByTestId('service-input')
  await field.fill('invalid')
  await androidWindow(page, 260, true)
  await aboveKeyboard(field, true)
  await field.press('Enter')
  const notice = page.locator('.toast')
  const dismiss = notice.getByRole('button', { name: 'Dismiss' })
  await expect(notice).toContainText('That is not a service this device can use.')
  await expect(field).toBeFocused()
  await expect.poll(() => field.evaluate((input) => {
    const message = document.querySelector('.toast')
    return message !== null && message.getBoundingClientRect().bottom <= input.getBoundingClientRect().top
  }), { message: 'Android service error clears the address' }).toBe(true)
  await aboveKeyboard(field, false)
  await aboveKeyboard(notice, false)
  await aboveKeyboard(dismiss, false)
  await picture(page, 'android-resized-error')
  // Scrolling to Back leaves focus in the field. A suggestion row then reduces the height again.
  await androidWindow(page, 390, true)
  const form = page.getByRole('main')
  const back = page.getByTestId('service-back')
  await wheelToBack(page, back)
  const scrolled = await form.evaluate((node) => node.scrollTop)
  expect(scrolled).toBeGreaterThan(0)
  await expect(field).toBeFocused()
  expect(await field.evaluate((input) =>
    input.getBoundingClientRect().top < (input.closest('main')?.getBoundingClientRect().top ?? 0)
  )).toBe(true)
  await androidWindow(page, 372, true)
  await page.evaluate(() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))))
  expect(await form.evaluate((node) => node.scrollTop), 'A shorter window preserves the scroll to Back')
    .toBeGreaterThanOrEqual(scrolled - 1)
  await expect(field).toBeFocused()
  await aboveKeyboard(back, false)
  await aboveKeyboard(dismiss, false)
  await dismiss.click()
  await expect(notice).toHaveCount(0)
  await androidWindow(page, 568, false)
  await expect(field).toHaveValue('invalid')
  await expect(page.getByTestId('service-current')).toHaveText('reach.kala.to')
  expect(await page.evaluate(() => window.krTestHost?.requestedOrigins)).toEqual(['invalid'])
})

test('Android resizes the whole WebView once and Back stays reachable at the largest text size', async ({ page }) => {
  await withSystemTextScale(page, LARGEST)
  await page.setViewportSize(NARROWEST)
  await page.goto('/harness.html?surface=android&first_run=1&scan=both')
  await page.getByRole('button', { name: 'Enter code' }).click()
  const field = page.getByTestId('code-input')
  await expect(field).toBeFocused()
  await field.fill('123')
  // Native padding shrinks the layout and visual viewports together.
  await androidWindow(page, 300, true)
  const form = page.getByRole('main')
  await expect.poll(async () => (await form.boundingBox())?.height).toBe(300)
  await aboveKeyboard(field, false)
  await expect(field).toBeFocused()
  await expect(field).toHaveValue('123')
  await picture(page, 'android-resized-field')
  await aboveKeyboard(page.getByTestId('pair'), true)
  await aboveKeyboard(page.getByTestId('paste-invitation'), true)
  const back = page.getByTestId('enter-back')
  await wheelToBack(page, back)
  await expect(field).toBeFocused()
  // A suggestion row can disappear while the person is reading the actions.
  await page.setViewportSize({ width: 320, height: 340 })
  await expect.poll(async () => (await form.boundingBox())?.height).toBe(340)
  await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))))
  await aboveKeyboard(back, false)
  await expect(field).toBeFocused()
  await form.evaluate((node) => { node.scrollTop = node.scrollHeight })
  await aboveKeyboard(back, false)
  await picture(page, 'android-resized-back')
  await back.click()
  await androidWindow(page, 568, false)
  await expect(page.getByRole('heading', { name: 'Pair your computer' })).toBeInViewport()
  expect(await page.evaluate(() => window.krTestHost?.startedCodes)).toEqual([])
})

test('in the dark, the first launch keeps its words and its controls', async ({ page }) => {
  await page.emulateMedia({ colorScheme: 'dark' })
  await page.setViewportSize({ width: 390, height: 844 })
  await page.goto('/harness.html?surface=ios&first_run=1&scan=both')
  await expect(page.getByRole('heading', { name: 'Pair your computer' })).toBeVisible()
  await expect(page.getByRole('button', { name: 'Scan code', exact: true })).toBeVisible()
  await picture(page, 'pair-dark')
})
