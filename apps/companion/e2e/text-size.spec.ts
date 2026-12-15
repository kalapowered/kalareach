/**
 * The phone's text follows the person's text size, and every control stays reachable at the
 * largest size, on the narrowest screen.
 *
 * On iOS the web view carries the person's text size to the page as `--text-scale`, the ratio of
 * the system's body text to its size at the default setting (`src/mobile/text-size.ts`), and the
 * root's font size is multiplied by it; on Android the web view multiplies the root itself. These
 * tests set the ratio directly, as the web view's answer, and hold what the page does with it in
 * both engines. That the real web views give the page the size, and a new one when it changes while
 * the application runs, is held on the simulator and the emulator by `e2e/system-text-size.sh` and `e2e/system-text-size-android.sh`.
 */

import { Buffer } from 'node:buffer'
import { platform } from 'node:os'
import { expect, test, type Locator, type Page } from './page-errors'

import { PHONE_SHOWS } from '../src/mobile/hidden-features'
import { PRESENTATION_DEADLINE } from './bounds'
import { screenshotPath } from './evidence'
import { keyboard } from './keyboard'
import { expectNoticeRoom, installNoticeCheck } from './notice-room'
import { brokenWords, overrunning, stopWrapping } from './layout'
import { TARGET, TEXTS } from './phone-sizes'

/**
 * A case that presses a control of a feature this build of the phone leaves out is skipped by the
 * constant that leaves the feature out, and runs again where that constant is true.
 */
function needs(feature: keyof typeof PHONE_SHOWS): void {
  test.skip(!PHONE_SHOWS[feature], `this build of the phone leaves ${feature} out`)
}

/** The longest a passing message stays once nothing holds it, in milliseconds (the application's `TOAST_CEILING_MS`). */
const TOAST_CEILING_MS = 20_000

declare global {
  interface Window {
    krToastTransitions?: WeakMap<Element, string[]>
    /** Lets the start the harness holds be answered. */
    krReleaseStart?: () => void
  }
}

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** The largest accessibility size's body text, 53 points, against 17 at the default setting. */
const LARGEST = 53 / 17

/** Opens the composer's attach control, as a person does, and presses Files, which opens the system's file chooser. */
async function chooseFiles(page: Page): Promise<void> {
  await page.getByRole('button', { name: 'Attach a photo or file' }).click()
  await page.getByRole('button', { name: 'Files', exact: true }).click()
}

/**
 * Raises the stand-in keyboard as a phone does, for a text field with the focus: the session's own,
 * once the sheet that the pick came from has left.
 */
async function raiseKeyboard(page: Page, covered: number): Promise<void> {
  await expect(page.getByRole('dialog')).toHaveCount(0)
  await page.getByLabel('Message this session').focus()
  await keyboard(page, covered)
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

/**
 * Sets the page's face to one as wide as the Linux runner draws with, from the page's first frame.
 * The system's own face differs from one platform to the next, and a layout that holds only for the
 * widths of the face it was drawn with does not hold. DejaVu Sans, which the runner draws the page
 * in, sets the same text about a tenth wider across a line than a phone's or a Mac's face does;
 * Verdana is as wide and every Mac has it, with DejaVu Sans after it for the machine that has none.
 */
async function withWideFace(page: Page): Promise<void> {
  await page.addInitScript(() => {
    const css = ':root { --font-ui: Verdana, "DejaVu Sans", sans-serif !important; }'
    const apply = (): boolean => {
      const root = document.documentElement as HTMLElement | null
      if (root === null) return false
      const style = document.createElement('style')
      style.textContent = css
      root.append(style)
      return true
    }
    if (!apply()) {
      new MutationObserver((_, observer) => {
        if (apply()) observer.disconnect()
      }).observe(document, { childList: true })
    }
  })
}

/**
 * How many lines the text of the first element matching `selector` is set on, counted by the tops
 * of the boxes its text fills. An element that is not on the screen is a failure, not a count.
 */
const lineCount = (page: Page, selector: string): Promise<number> =>
  page.evaluate((target) => {
    const element = document.querySelector(target)
    if (element === null) throw new Error(`${target} is not on the screen`)
    const range = document.createRange()
    range.selectNodeContents(element)
    const tops = Array.from(range.getClientRects())
      .filter((rect) => rect.width > 0)
      .map((rect) => Math.round(rect.top))
    return new Set(tops).size
  }, selector)

const rootSize = (page: Page): Promise<number> =>
  page.evaluate(() => parseFloat(getComputedStyle(document.documentElement).fontSize))

// KR-REQ-13.19: the root's text is the platform's, multiplied by the system's factor.
test.describe('the page follows the system text size', () => {
  test('keeps the root at the platform’s size at the default and multiplies it by the system’s factor', async ({
    page
  }) => {
    await page.goto('/harness.html?surface=ios')
    expect(await rootSize(page)).toBe(16)
    for (const ratio of [0.8235, 1.1765, 1.6471, LARGEST]) {
      await page.evaluate((value) => {
        document.documentElement.style.setProperty('--text-scale', String(value))
      }, ratio)
      expect(await rootSize(page), `at ${ratio}`).toBeCloseTo(16 * ratio, 1)
    }
    // Taken away again, the root is what it was.
    await page.evaluate(() => {
      document.documentElement.style.removeProperty('--text-scale')
    })
    expect(await rootSize(page)).toBe(16)
  })

  test('grows a line of the conversation with it, from the first frame', async ({ page }) => {
    const line = (): ReturnType<Page['getByText']> =>
      page.getByText('Looking into why the reconnect test is flaky.')
    await page.setViewportSize({ width: 390, height: 844 })
    await page.goto(`/harness.html?surface=ios&session=${SESSION}`)
    await page.getByRole('tab', { name: 'Chat' }).click()
    const normal = (await line().boundingBox())?.height ?? 0
    expect(normal).toBeGreaterThan(0)

    await withSystemTextScale(page, LARGEST)
    await page.goto(`/harness.html?surface=ios&session=${SESSION}`)
    await page.getByRole('tab', { name: 'Chat' }).click()
    const large = (await line().boundingBox())?.height ?? 0
    expect(large, 'a line of the conversation at the largest size').toBeGreaterThan(normal * 1.3)
    expect(await rootSize(page)).toBeCloseTo(16 * LARGEST, 1)
  })

  test('leaves a desktop browser and the platform’s own scaling alone: it adds no ratio of its own', async ({
    page
  }) => {
    await page.goto('/harness.html?surface=ios')
    expect(await page.evaluate(() => document.documentElement.style.getPropertyValue('--text-scale'))).toBe('')
    expect(await page.evaluate(() => document.body.children.length)).toBeGreaterThan(0)
  })
})

// KR-REQ-13.19: at the largest size on the narrowest screen, nothing runs past the screen's edge,
// every control can be reached and pressed, and the two bars keep room for what they are the bars
// of: they hold their size at one and a half times the base size, as the platforms' own bars do.
test.describe('at the largest text size on a screen 320 points wide', () => {
  /** A request the host asks this phone to confirm, with the longest words a ceremony's button has. */
  const toConfirm = (ceremony: 'biometric' | 'none') => async (page: Page) => {
    await page.evaluate((kind) => {
      window.krTestHost?.setConfirmations({
        ceremony: kind,
        requests: [
          {
            reference: 'request-1',
            host_name: 'studio-with-a-long-name-that-has-to-wrap',
            title: 'Add a device',
            detail: 'Confirm adding Pixel 8 (Android) to studio, which may view sessions for 60 minutes.',
            value: 'f3c1 46fd',
            facts: [],
            notice: null,
            statement: null,
            placement: null,
            reading: null,
            expires_at_ms: Date.now() + 600_000,
            checkable: true
          }
        ]
      })
    }, ceremony)
    await expect(page.getByTestId('confirmation-row')).toBeVisible()
    // The message that announces the request passes by itself, and the controls are counted once
    // it has gone: one that leaves while they are being tried is not one that was missed.
    const toast = page.locator('.toast')
    await expect(toast).toContainText('needs your confirmation')
    await toast.getByRole('button', { name: 'Dismiss' }).click()
    await expect(toast).toHaveCount(0)
    expect(
      await overrunning(page, '[data-testid="confirmations"]'),
      'lines of the request that run past the screen or their box'
    ).toEqual([])
  }

  /** A screen, where it is, how it is opened, and the feature it belongs to where this build may leave it out. */
  const SCREENS: readonly (readonly [
    string,
    string,
    ((page: Page) => Promise<void>) | null,
    (keyof typeof PHONE_SHOWS)?
  ])[] = [
    ['the attention inbox', '&tab=attention', null],
    ['the attention inbox with a request a ceremony confirms', '&tab=attention', toConfirm('biometric')],
    ['the attention inbox with a request this phone cannot confirm', '&tab=attention', toConfirm('none')],
    ['the session list', '&tab=sessions', null],
    ['the hosts', '&tab=hosts', null],
    ['the hosts when the pairing records could not be opened', '&tab=hosts&pairing_records=unavailable', null],
    [
      'the hosts with one paired',
      '&tab=hosts&paired=studio',
      async (page) => {
        await page.evaluate(() => {
          window.krTestHost?.setPairing({
            hosts: [
              {
                reference: 'studio-reference',
                in_use: false,
                name: 'studio-with-a-long-name-that-has-to-wrap',
                mark: '3fa9-1c07-b2e4-77ab',
                owner: false,
                authority: 'view sessions',
                grant_expires_at_ms: null,
                in_contact: null
              }
            ]
          })
        })
        await expect(page.getByTestId('use-host')).toBeVisible()
      }
    ],
    [
      'the hosts with the question about forgetting one open',
      '&tab=hosts&paired=studio',
      async (page) => {
        await page.evaluate(() => {
          window.krTestHost?.setPairing({
            hosts: [
              {
                reference: 'studio-reference',
                in_use: true,
                name: 'studio-with-a-long-name-that-has-to-wrap',
                mark: '3fa9-1c07-b2e4-77ab',
                owner: false,
                authority: 'view sessions',
                grant_expires_at_ms: null,
                in_contact: null
              }
            ]
          })
        })
        // Forget stands behind the card's details.
        await page.getByTestId('computer-details-toggle').click()
        await page.getByTestId('forget-host').click()
        await expect(page.getByTestId('forget-host-ask')).toBeVisible()
      }
    ],
    [
      'the voice screen',
      '&tab=sessions',
      async (page) => {
        await page.getByTestId('voice-entry').click()
        await expect(page.getByRole('button', { name: 'Start voice session' })).toBeVisible()
      },
      'voice'
    ],
    [
      'the voice screen with what the last call left',
      '&tab=sessions',
      async (page) => {
        await page.evaluate(() => {
          window.krTestHost?.setVoiceProblems([
            {
              kind: 'no_such_call',
              words:
                'The last call found that this voice service has no such call for this account. You can start another, and it may end the same way.',
              over: false
            }
          ])
          window.krTestHost?.oweVoice({
            words:
              'The host did not confirm that it withdrew the grant: the host could not be reached in time.'
          })
          window.krTestHost?.oweVoice({
            kind: 'service_close',
            words:
              'The voice service has not confirmed that it closed the call that Your Mac started.'
          })
        })
        await page.getByTestId('voice-entry').click()
        await expect(page.getByRole('status', { name: 'The last call' })).toBeVisible()
        await expect(page.getByRole('button', { name: 'Start voice session' })).toBeVisible()
      },
      'voice'
    ],
    [
      'a voice call that is running, with a request it did not act on',
      '&tab=sessions',
      async (page) => {
        await page.evaluate(() => {
          window.krTestHost?.holdAVoiceCall()
          window.krTestHost?.announceVoiceDelegation('item_a1')
          window.krTestHost?.setVoiceHost('lost')
        })
        await page.getByTestId('voice-entry').click()
        await expect(page.getByRole('button', { name: 'End session' })).toBeVisible()
        await expect(page.getByText('Not done. The voice was told so.')).toBeVisible()
      },
      'voice'
    ],
    [
      'the voice screen while the device is setting a call up',
      '&tab=sessions',
      async (page) => {
        await page.evaluate(() => {
          window.krTestHost?.settingUpAVoiceCall()
        })
        await page.getByTestId('voice-entry').click()
        await expect(page.getByRole('button', { name: 'End the call' })).toBeVisible()
        await expect(page.getByRole('button', { name: 'Start voice session' })).toHaveCount(0)
      },
      'voice'
    ],
    [
      'the question that allows voice',
      '&tab=sessions',
      async (page) => {
        await page.evaluate(() => {
          window.krTestHost?.requireVoiceGrant('PERMISSION_DENIED: name the sessions this call may reach')
        })
        await page.getByTestId('voice-entry').click()
        await expect(page.getByRole('heading', { name: 'Allow voice on this phone' })).toBeVisible()
        await expect(page.getByTestId('voice-scope')).toBeVisible()
      },
      'voice'
    ],
    ['the account', '&tab=account', null],
    [
      'a session’s conversation',
      `&session=${SESSION}`,
      async (page) => {
        await page.getByRole('tab', { name: 'Chat' }).click()
      }
    ],
    [
      'a session after an action nobody knows the end of',
      `&session=${SESSION}`,
      async (page) => {
        await page.getByRole('tab', { name: 'Chat' }).click()
        await page.evaluate(() => {
          window.krTestHost?.leaveNextSendUnconfirmed()
        })
        await page.getByLabel('Message this session').fill('run the migration')
        await page.getByRole('button', { name: 'Send', exact: true }).click()
        await expect(page.getByRole('button', { name: 'I checked; send anyway' })).toBeVisible()
      }
    ],
    [
      'a session’s terminal',
      `&session=${SESSION}`,
      async (page) => {
        await page.getByRole('tab', { name: 'Terminal' }).click()
        await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
      }
    ],
    [
      'the settings over a session',
      `&session=${SESSION}`,
      async (page) => {
        await page.getByRole('button', { name: 'Settings' }).click()
        await expect(page.getByRole('dialog')).toBeVisible()
        // The sheet arrives over a count of animation frames, and a control that is moving is not
        // one a touch can reach yet: the controls are tried once the sheet has settled.
        await expect(page.getByTestId('sheet')).toHaveAttribute('data-presentation', 'here', {
          timeout: PRESENTATION_DEADLINE
        })
      }
    ]
  ]

  // The reach of every control holds at the ordinary size and at 150 per cent, where the room exists, as
  // well as at the largest size, where it is cut down.
  for (const { surface, size, ratio } of (['ios', 'android'] as const).flatMap((surface) =>
    (
      [
        ['the ordinary text size', 1],
        ['150 per cent text', 1.5],
        ['the largest text size', LARGEST]
      ] as const
    ).map(([size, ratio]) => ({ surface, size, ratio }))
  )) {
    for (const [name, address, open, feature] of SCREENS) {
      test(`keeps ${name} whole and every control on it reachable on ${surface} at ${size}`, async ({ page }) => {
        if (feature !== undefined) needs(feature)
        await withSystemTextScale(page, ratio)
        await page.setViewportSize({ width: 320, height: 720 })
        await page.goto(`/harness.html?surface=${surface}${address}`)
        await expect(page.locator('.m-shell')).toBeVisible()
        if (open !== null) await open(page)

        const across = await page.evaluate(() => ({
          page: document.documentElement.scrollWidth,
          screen: window.innerWidth
        }))
        expect(across.page, 'the page is no wider than the screen').toBeLessThanOrEqual(across.screen)

        // What a person can touch: the enabled controls the page shows, inside the dialog when one
        // is open. Each is scrolled to, and pressed in a trial that stops short of the press: it
        // fails where something else would take the touch. How long the page takes to answer is the
        // machine's, so the trial is bounded by the liveness limit and not by an estimate of how
        // long a press takes: a page that stalls for a few seconds still answers it.
        const scope = open !== null && name.startsWith('the settings') ? page.getByRole('dialog') : page.locator('body')
        const controls = scope.locator(
          'button:visible:not([disabled]):not([aria-disabled="true"]), a[href]:visible, textarea:visible:not([disabled]), input:visible:not([disabled]), [role="tab"]:visible'
        )
        const count = await controls.count()
        expect(count, 'controls found on the screen').toBeGreaterThan(0)
        const unreachable: string[] = []
        for (let index = 0; index < count; index += 1) {
          const control = controls.nth(index)
          const label = (
            (await control.getAttribute('aria-label')) ??
            (await control.innerText().catch(() => ''))
          )
            .replace(/\s+/g, ' ')
            .trim()
            .slice(0, 40)
          // A link in the words that a cut hides lies below the box that cuts: a person does not see it, and reaches it through
          // the row's 'Show more', which is on this list. The link is passed over only where the row has that control.
          const hidden = await control.evaluate((node) => {
            const clip = node.closest('.m-clip')
            if (clip === null) return null
            const own = node.getBoundingClientRect()
            if ((own.top + own.bottom) / 2 < clip.getBoundingClientRect().bottom) return null
            return (node.closest('.m-node')?.querySelector('.m-clip-controls .m-more') ?? null) !== null
          })
          if (hidden === true) continue
          if (hidden === false) {
            unreachable.push(`${label || 'a control with no name'}: hidden by a cut that the row offers no way to open`)
            continue
          }
          try {
            // A wrapped link's centre can lie between lines. Only the label takes a direct mouse click.
            const lines = await control.evaluate((node) => {
              const words = node.querySelector('.md-link-label')
              if (!node.matches('.m-node .md-link') || !words) return null
              const box = node.getBoundingClientRect()
              return Array.from(words.getClientRects())
                .filter((line) => line.width > 0 && line.height > 0)
                .map((line) => ({
                  x: line.left + line.width / 2 - box.left - node.clientLeft,
                  y: line.top + line.height / 2 - box.top - node.clientTop
                }))
            })
            if (lines === null) await control.click({ trial: true, timeout: PRESENTATION_DEADLINE })
            else {
              expect(lines.length, 'the link has visible words').toBeGreaterThan(0)
              for (const position of lines) await control.click({ position, trial: true, timeout: PRESENTATION_DEADLINE })
            }
          } catch (failure) {
            unreachable.push(`${label || 'a control with no name'}: ${String(failure)}`)
          }
        }
        expect(unreachable, 'controls a touch cannot reach').toEqual([])

        // A control that is on the screen to say why it is off (`aria-disabled`) takes no trial press,
        // which waits for a control that is enabled. Each is reached the same way a touch reaches it,
        // at the centre of its box once it is scrolled to, and says why it is off to a screen reader.
        // Two switches of the settings sheet are left out: their screen holds no host to enable them.
        const named = await Promise.all(
          ['Tell me when an agent needs me', 'Show previews'].map((switchName) =>
            scope.getByRole('switch', { name: switchName }).elementHandle({ timeout: 500 }).catch(() => null)
          )
        )
        const left = named.filter((handle) => handle !== null)
        const off = scope.locator('[aria-disabled="true"]:visible')
        const offCount = await off.count()
        const unexplained: string[] = []
        for (let index = 0; index < offCount; index += 1) {
          const control = off.nth(index)
          if (await control.evaluate((node, others) => others.includes(node), left)) continue
          const label =
            ((await control.getAttribute('aria-label')) ?? (await control.innerText().catch(() => '')))
              .replace(/\s+/g, ' ')
              .trim()
              .slice(0, 40) || 'a control with no name'
          await control.scrollIntoViewIfNeeded({ timeout: PRESENTATION_DEADLINE })
          const box = await control.boundingBox()
          const reached =
            box !== null &&
            (await control.evaluate(
              (node, [x, y]) => document.elementFromPoint(x, y)?.closest('[aria-disabled="true"]') === node,
              [box.x + box.width / 2, box.y + box.height / 2] as const
            ))
          if (!reached) unexplained.push(`${label}: a hit test at its centre does not find it`)
          const description = await control.evaluate((node) => {
            const ids = (node.getAttribute('aria-describedby') ?? '').split(/\s+/).filter((id) => id !== '')
            const words = ids.map((id) => document.getElementById(id)?.textContent ?? '').join(' ')
            return `${words} ${node.getAttribute('aria-description') ?? ''}`.trim()
          })
          if (description === '') unexplained.push(`${label}: it says nothing of why it is off`)
        }
        expect(unexplained, 'controls that are off and are not reached or not explained').toEqual([])
      })
    }
  }

  // The sentence that says a read could not tell which computer is in use stands above the one paired
  // computer's card: at the largest size on the narrowest screen it wraps over several lines, and
  // nothing of it, nor of the card, runs past the screen or its box.
  for (const surface of ['ios', 'android'] as const) {
    test(`keeps the sentence about an unread choice whole above one paired computer on ${surface}`, async ({ page }) => {
      await withSystemTextScale(page, LARGEST)
      await page.setViewportSize({ width: 320, height: 720 })
      await page.goto(`/harness.html?surface=${surface}&tab=hosts&paired=studio`)
      await expect(page.locator('.m-shell')).toBeVisible()
      await page.evaluate(() => {
        window.krTestHost?.setPairing({
          hosts: [
            {
              reference: 'studio-reference',
              in_use: false,
              name: 'studio-with-a-long-name-that-has-to-wrap',
              mark: '3fa9-1c07-b2e4-77ab',
              owner: false,
              authority: 'view sessions',
              grant_expires_at_ms: null,
              in_contact: null
            }
          ],
          in_use_known: false
        })
      })
      const said = page.getByTestId('choice-unread')
      await expect(said).toBeVisible()
      await expect(page.getByTestId('host-in-use')).toHaveCount(0)
      await expect(page.getByTestId('use-host')).toBeVisible()
      const lines = await said.evaluate((node) => {
        const style = getComputedStyle(node)
        return node.getBoundingClientRect().height / parseFloat(style.lineHeight)
      })
      expect(lines, 'the sentence wraps over more than one line').toBeGreaterThan(1.5)
      expect(
        await overrunning(page, '[data-testid="choice-unread"]'),
        'lines of the sentence that run past the screen or their box'
      ).toEqual([])
      expect(
        await overrunning(page, '[data-testid="computer-cards"]'),
        'lines of the card that run past the screen or their box'
      ).toEqual([])
      const across = await page.evaluate(() => ({
        page: document.documentElement.scrollWidth,
        screen: window.innerWidth
      }))
      expect(across.page, 'the page is no wider than the screen').toBeLessThanOrEqual(across.screen)
    })
  }

  // The reason an action has no confirmed outcome, and the way past it, are long for their screen:
  // at the largest size on the narrowest one they wrap, and the button stays inside the composer.
  for (const surface of ['ios', 'android'] as const) {
    test(`keeps the reason nothing is sent, and the way past it, whole on ${surface}`, async ({ page }) => {
      await withSystemTextScale(page, LARGEST)
      await page.setViewportSize({ width: 320, height: 720 })
      await page.goto(`/harness.html?surface=${surface}&session=${SESSION}`)
      await page.getByRole('tab', { name: 'Chat' }).click()
      await page.evaluate(() => {
        window.krTestHost?.leaveNextSendUnconfirmed()
      })
      await page.getByLabel('Message this session').fill('run the migration')
      await page.getByRole('button', { name: 'Send', exact: true }).click()
      const release = page.getByRole('button', { name: 'I checked; send anyway' })
      await expect(release).toBeVisible()
      await expect(release).toBeEnabled()
      // The words of the reason are drawn: they have a width and a height, and lie whole across the screen.
      const reason = page.locator('.ms-reason-line .ms-reason')
      await expect(reason).toContainText('no confirmed outcome yet')
      const words = await reason.boundingBox()
      expect(words, 'the reason is drawn').not.toBeNull()
      expect(words?.width ?? 0, "the reason's width").toBeGreaterThan(0)
      expect(words?.height ?? 0, "the reason's height").toBeGreaterThan(0)
      expect(words?.x ?? -1, 'the reason starts inside the screen').toBeGreaterThanOrEqual(0)
      expect((words?.x ?? 0) + (words?.width ?? 0), 'the reason ends inside the screen').toBeLessThanOrEqual(
        page.viewportSize()?.width ?? 0
      )

      const pictures = page.getByTestId('session-images-toggle')
      await pictures.scrollIntoViewIfNeeded()
      await expect(pictures).toBeInViewport({ ratio: 1 })
      await pictures.click({ trial: true })
      await release.scrollIntoViewIfNeeded()
      await expect(release).toBeInViewport({ ratio: 1 })
      await release.click({ trial: true })
      // Check the whole group without another scroll. Even disabled Send must have its own space.
      const controls = []
      for (const action of ['Pictures in this session', 'I checked; send anyway', 'Attach a photo or file', 'Send', 'More ways to send']) {
        const button = page.getByRole('button', { name: action, exact: true })
        await expect(button).toBeInViewport({ ratio: 1 })
        const area = await button.evaluate((node) => {
          const { x, y, width, height, bottom } = node.getBoundingClientRect()
          const hits = [y + 2, y + height / 2, bottom - 2].map((at) =>
            node.contains(document.elementFromPoint(x + width / 2, at))
          )
          return { x, y, width, height, bottom, hits }
        })
        controls.push({ action, ...area })
        expect(area.width, action).toBeGreaterThanOrEqual(TARGET[surface])
        expect(area.height, action).toBeGreaterThanOrEqual(TARGET[surface])
        expect(area.hits, action).toEqual([true, true, true])
      }
      console.log('Held send controls', surface, JSON.stringify(controls))
      const areas = await page.evaluate(() => ['.ms-banners', '.ms-switch', '.ms-view', '.m-images > button',
        '.ms-compose-above', '[data-testid="composer-send-anyway"]', '.ms-field', '.ms-composer-line'].map((selector) => {
        const box = document.querySelector(selector)?.getBoundingClientRect()
        return [selector, box?.top, box?.bottom, box?.height]
      }))
      console.log('Held send areas', JSON.stringify(areas))
      await page.screenshot({
        path: screenshotPath(`kr-text-size-send-anyway-${surface}-${test.info().project.name}`)
      })
      const roots = ['.m-hint', '[data-testid="composer-send-anyway"]']
      for (const root of roots) {
        expect(await overrunning(page, root), `lines of ${root} that run past the screen or their box`).toEqual([])
      }
      // The controls: with the text kept from wrapping, the same measure sees each run out.
      await stopWrapping(page, roots)
      for (const root of roots) {
        expect(await overrunning(page, root), `the measure sees ${root} text that cannot wrap`).not.toEqual([])
      }
    })

    // What the last call left, and a call that runs with a request this version did not act on,
    // at the default size and at the largest: every line stays inside its box, and the screenshot
    // is kept for a person to look at.
    for (const [size, ratio] of [['default', 1], ['largest', LARGEST]] as const) {
      test(`keeps the voice screen with what the last call left, and a running voice call, whole at the ${size} size on ${surface}`, async ({
        page
      }) => {
        needs('voice')
        await withSystemTextScale(page, ratio)
        await page.setViewportSize({ width: size === 'default' ? 390 : 320, height: 720 })
        await page.goto(`/harness.html?surface=${surface}&tab=sessions`)
        await page.evaluate(() => {
          window.krTestHost?.setVoiceProblems([
            {
              kind: 'no_such_call',
              words:
                'The last call found that this voice service has no such call for this account. You can start another, and it may end the same way.',
              over: false
            }
          ])
          window.krTestHost?.oweVoice({
            words:
              'The host did not confirm that it withdrew the grant: the host could not be reached in time.'
          })
          window.krTestHost?.oweVoice({
            kind: 'service_close',
            words:
              'The voice service has not confirmed that it closed the call that Your Mac started.'
          })
        })
        await page.getByTestId('voice-entry').click()
        const left = page.getByRole('status', { name: 'The last call' })
        await expect(left).toBeVisible()
        await page.screenshot({
          path: screenshotPath(`kr-voice-aftermath-${size}-${surface}-${test.info().project.name}`),
          fullPage: true
        })
        expect(await overrunning(page, '.kr-voice__aftermath'), 'lines of what the last call left that run past their box').toEqual([])
        expect(await overrunning(page, '.kr-voice__note'), 'notes that run past their box').toEqual([])

        // A call is held by the device, so a screen shown now finds it running.
        await page.goto(`/harness.html?surface=${surface}&tab=sessions`)
        await page.evaluate(() => {
          window.krTestHost?.holdAVoiceCall()
          window.krTestHost?.announceVoiceDelegation('item_a1')
          window.krTestHost?.setVoiceHost('lost')
        })
        await page.getByTestId('voice-entry').click()
        const told = page.getByText('Not done. The voice was told so.')
        await expect(told).toBeVisible()
        await told.scrollIntoViewIfNeeded()
        await page.screenshot({
          path: screenshotPath(`kr-voice-call-${size}-${surface}-${test.info().project.name}`),
          fullPage: true
        })
        expect(await overrunning(page, '.kr-voice__delegation'), 'lines of a request row that run past their box').toEqual([])
        expect(await overrunning(page, '.kr-voice__refusal'), 'lines of a notice that run past their box').toEqual([])
      })
    }

    // The screen while the device makes a call that has no name yet, at the default size and at the
    // largest: the line that says so and the one control stay inside their boxes, the control is
    // reachable, and ending it hands the screen back to the choice.
    for (const [size, ratio] of [['default', 1], ['largest', LARGEST]] as const) {
      test(`keeps the voice screen whole while a call is being set up at the ${size} size on ${surface}`, async ({
        page
      }) => {
        needs('voice')
        await withSystemTextScale(page, ratio)
        await page.setViewportSize({ width: size === 'default' ? 390 : 320, height: 720 })
        await page.goto(`/harness.html?surface=${surface}&tab=sessions`)
        await page.evaluate(() => {
          window.krTestHost?.settingUpAVoiceCall()
        })
        await page.getByTestId('voice-entry').click()
        const end = page.getByRole('button', { name: 'End the call' })
        await expect(end).toBeVisible()
        await page.screenshot({
          path: screenshotPath(`kr-voice-setup-${size}-${surface}-${test.info().project.name}`),
          fullPage: true
        })
        expect(await overrunning(page, '.kr-voice__note'), 'lines of the setup note that run past their box').toEqual([])
        expect(await overrunning(page, '.kr-voice__control'), 'a control label that runs past its box').toEqual([])

        // The end is answered at once and the device is still busy: the screen says so, offers
        // nothing to press, and gives way to the choice when the device is done.
        await end.click()
        await expect(page.getByRole('heading', { name: 'Ending a voice session' })).toBeVisible()
        await expect(page.getByRole('button', { name: 'End the call' })).toHaveCount(0)
        await page.screenshot({
          path: screenshotPath(`kr-voice-ending-${size}-${surface}-${test.info().project.name}`),
          fullPage: true
        })
        expect(await overrunning(page, '.kr-voice__note'), 'lines of the ending note that run past their box').toEqual([])
        await page.evaluate(() => {
          window.krTestHost?.endVoiceCall({ cause: 'requested', words: 'You ended the call.' })
        })
        await expect(page.getByRole('button', { name: 'Start voice session' })).toBeVisible()
        await expect(page.getByRole('heading', { name: 'Start a voice session' })).toBeFocused()
      })
    }

    // The screen's own start while the host has not answered, at the default size and at the
    // largest: the control that gives it up is on screen without scrolling, inside its box, and
    // says the end has begun once it is pressed. The choice is the person's again when the start
    // is over.
    for (const [size, ratio] of [['default', 1], ['largest', LARGEST]] as const) {
      test(`offers the end of its own start while the host has not answered at the ${size} size on ${surface}`, async ({
        page
      }) => {
        needs('voice')
        await withSystemTextScale(page, ratio)
        await page.setViewportSize({ width: size === 'default' ? 390 : 320, height: 720 })
        await page.goto(`/harness.html?surface=${surface}&tab=sessions`)
        await page.evaluate(() => {
          window.krReleaseStart = window.krTestHost?.holdVoiceStart()
        })
        await page.getByTestId('voice-entry').click()
        const start = page.getByRole('button', { name: 'Start voice session' })
        await start.scrollIntoViewIfNeeded()
        await start.click()

        const end = page.getByRole('button', { name: 'End the call' })
        await expect(end).toBeInViewport()
        await expect(page.getByRole('button', { name: 'Starting…' })).toBeDisabled()
        // The word and its ellipsis are one thing: the ellipsis never sits on a line of its own.
        expect(await lineCount(page, '.kr-voice__start'), 'the start label on one line').toBe(1)
        await page.screenshot({
          path: screenshotPath(`kr-voice-own-start-${size}-${surface}-${test.info().project.name}`)
        })
        expect(await overrunning(page, '.kr-voice__control'), 'a control label that runs past its box').toEqual([])
        expect(await overrunning(page, '.kr-voice__start'), 'the start label that runs past its box').toEqual([])

        await end.click()
        const ending = page.getByRole('button', { name: 'Ending…' })
        await expect(ending).toBeDisabled()
        await expect(ending).toBeInViewport()
        // Focus is on the words that say the end has begun, not on the control that was pressed and is
        // now disabled, and the page did not move to put it there.
        await expect(page.getByText('This device is ending its call.')).toBeFocused()
        await expect(page.getByText('This device is ending its call.')).toBeInViewport()
        expect(await overrunning(page, '.kr-voice__note'), 'the ending note that runs past its box').toEqual([])
        await page.screenshot({
          path: screenshotPath(`kr-voice-own-start-ending-${size}-${surface}-${test.info().project.name}`)
        })
        expect(await overrunning(page, '.kr-voice__control'), 'the ending label that runs past its box').toEqual([])

        await page.evaluate(() => {
          window.krReleaseStart?.()
        })
        await expect(page.getByRole('button', { name: 'Start voice session' })).toBeEnabled()
        await expect(page.getByRole('button', { name: 'Ending…' })).toHaveCount(0)
        // The words that had focus are gone with the start, and focus is on the control that starts
        // again, not on the page.
        await expect(page.getByRole('button', { name: 'Start voice session' })).toBeFocused()
      })
    }

    // The control that was pressed goes with the screen it was on, and focus left on nothing sends a
    // keyboard or screen-reader user back to the top of the document. In both engines, the call
    // this screen's own start began takes focus on its heading.
    test(`puts focus on the call screen's heading after its own start on ${surface}`, async ({
      page
    }) => {
      needs('voice')
      await page.setViewportSize({ width: 390, height: 720 })
      await page.goto(`/harness.html?surface=${surface}&tab=sessions`)
      await page.getByTestId('voice-entry').click()
      const start = page.getByRole('button', { name: 'Start voice session' })
      await start.scrollIntoViewIfNeeded()
      await start.click()

      await expect(page.getByRole('heading', { name: 'Voice session' })).toBeFocused()
    })

    // The same start, in a face as wide as the runner's: the words that say the end has begun take
    // more lines than in a phone's face, and the control that was pressed and the words together are taller than the screen
    // they are on. The control stays on the screen, as the words are brought into view only as far
    // as that allows.
    test(`keeps the control that gives a start up on the screen when the words beside it need more than the screen, in a wide face, on ${surface}`, async ({
      page
    }) => {
      needs('voice')
      await withSystemTextScale(page, LARGEST)
      await withWideFace(page)
      await page.setViewportSize({ width: 320, height: 720 })
      await page.goto(`/harness.html?surface=${surface}&tab=sessions`)
      await page.evaluate(() => {
        window.krReleaseStart = window.krTestHost?.holdVoiceStart()
      })
      await page.getByTestId('voice-entry').click()
      const start = page.getByRole('button', { name: 'Start voice session' })
      await start.scrollIntoViewIfNeeded()
      await start.click()

      const end = page.getByRole('button', { name: 'End the call' })
      await expect(end).toBeInViewport()
      await expect(page.getByRole('button', { name: 'Starting…' })).toBeDisabled()
      await page.screenshot({
        path: screenshotPath(`kr-voice-own-start-wide-${surface}-${test.info().project.name}`)
      })
      expect(await lineCount(page, '.kr-voice__start'), 'the start label on one line').toBe(1)
      expect(await overrunning(page, '.kr-voice__start'), 'the start label that runs past its box').toEqual([])
      await end.click()
      const ending = page.getByRole('button', { name: 'Ending…' })
      await expect(ending).toBeDisabled()
      const words = page.getByText('This device is ending its call.')
      await expect(words).toBeFocused()

      // The face is the one drawn, not only the one named: a machine with neither face would set the
      // page in the fallback, narrower than either, and would fail further down for its heights, not
      // for its face.
      const drawnWide = await page.evaluate(() => {
        const context = document.createElement('canvas').getContext('2d')
        if (context === null) return false
        const sample = 'This device is ending its call. This screen changes when that is done.'
        context.font = '16px Verdana, "DejaVu Sans", monospace'
        const wide = context.measureText(sample).width
        context.font = '16px monospace'
        return wide !== context.measureText(sample).width
      })
      expect(drawnWide, 'a wide face is installed').toBe(true)
      // The case is the form it says it is: the control and the words together are taller than the
      // part of the screen that scrolls, so it cannot go on passing after it has stopped covering
      // that form. An element that is not there is a failure, not a measure of nothing.
      const room = await page.evaluate(() => {
        const box = (selector: string): DOMRect => {
          const found = document.querySelector(selector)
          if (found === null) throw new Error(`${selector} is not on the screen`)
          return found.getBoundingClientRect()
        }
        const control = box('.kr-voice__control--end')
        const note = box('.kr-voice__note[tabindex="-1"]')
        return { needed: note.bottom - control.top, visible: box('.m-main').height }
      })
      expect(room.needed, 'the control and the words are taller than the part of the screen that scrolls').toBeGreaterThan(
        room.visible
      )

      // Whole, give or take a sub-point.
      await expect(ending).toBeInViewport({ ratio: 0.99 })
      await expect(words).toBeInViewport()
      await page.screenshot({
        path: screenshotPath(`kr-voice-own-start-ending-wide-${surface}-${test.info().project.name}`)
      })
      expect(await overrunning(page, '.kr-voice__control'), 'the ending label that runs past its box').toEqual([])

      await page.evaluate(() => {
        window.krReleaseStart?.()
      })
      await expect(page.getByRole('button', { name: 'Start voice session' })).toBeFocused()
    })

    test(`lists the action nobody knows the end of beside the next one, whole, on ${surface}`, async ({ page }) => {
      await withSystemTextScale(page, LARGEST)
      await page.setViewportSize({ width: 320, height: 720 })
      await page.goto(`/harness.html?surface=${surface}&session=${SESSION}`)
      await page.getByRole('tab', { name: 'Chat' }).click()
      await page.evaluate(() => {
        window.krTestHost?.leaveNextSendUnconfirmed()
      })
      await page.getByLabel('Message this session').fill('run the migration of a very long database name')
      await page.getByRole('button', { name: 'Send', exact: true }).click()
      await page.getByRole('button', { name: 'I checked; send anyway' }).click()

      // The earlier action keeps its own status beside the one sent after it.
      const earlier = page.getByTestId('earlier-actions')
      await expect(earlier).toBeVisible()
      await expect(earlier).toContainText('Outcome unknown')
      // The earlier actions scroll above the draft. Read each part at both ends.
      for (const part of [earlier.locator('.badge'), earlier.locator('li > span').last()]) {
        const covered = await part.evaluate((element) => {
          const area = element.closest('.ms-compose-above')
          if (area === null || area.scrollHeight <= area.clientHeight) return true
          const room = area.getBoundingClientRect()
          area.scrollTop += element.getBoundingClientRect().top - room.top
          const box = element.getBoundingClientRect()
          const top = document.elementFromPoint(box.left + box.width / 2, box.top + 4)
          if (top === null || !element.contains(top)) return true
          area.scrollTop += box.bottom - room.bottom
          const end = element.getBoundingClientRect()
          const bottom = document.elementFromPoint(end.left + end.width / 2, end.bottom - 4)
          return bottom === null || !element.contains(bottom)
        })
        expect(covered, 'the start or end of part of the entry is covered').toBe(false)
      }
      await page.screenshot({
        path: screenshotPath(`kr-text-size-earlier-actions-${surface}-${test.info().project.name}`)
      })
      expect(await overrunning(page, '[data-testid="earlier-actions"]'), 'lines of the list that run past the screen or their box').toEqual([])
      await stopWrapping(page, ['[data-testid="earlier-actions"]'])
      expect(
        await overrunning(page, '[data-testid="earlier-actions"]'),
        'the measure sees the list text that cannot wrap'
      ).not.toEqual([])
    })
  }

  // The host's own words are the row's text, and a title or a line can hold a long word: at the
  // largest size on the narrowest screen each line of a described row stays inside the row.
  for (const surface of ['ios', 'android'] as const) {
    test(`keeps what the host says about a session inside its row on ${surface}`, async ({ page }) => {
      await withSystemTextScale(page, LARGEST)
      await page.addInitScript((id) => {
        let held: Window['krTestHost']
        Object.defineProperty(window, 'krTestHost', {
          configurable: true,
          get: () => held,
          set: (controls: Window['krTestHost']) => {
            held = controls
            controls?.describe(id, {
              title: 'Pairing-code-entry-and-host-approval-flow',
              source: 'generated',
              activity_text: 'Checks/the/code-entry/flow/and/host/approval/screen',
              freshness: 'stale'
            })
          }
        })
      }, SESSION)
      await page.setViewportSize({ width: 320, height: 720 })
      await page.goto(`/harness.html?surface=${surface}&tab=sessions`)
      const row = page.locator(`.m-row[data-session="${SESSION}"]`)
      await expect(row.getByTestId('description-freshness')).toBeVisible()
      const label = row.getByTestId('description-source')
      await expect(label).toBeVisible()
      expect(await label.textContent()).toBe(' Generated')
      await expect(label).toHaveCSS('white-space', 'pre-wrap')
      await expect(row.getByTestId('description-title')).toHaveText(/flow Generated$/)
      // Everything in the row, and every line of its text, lies inside the screen and inside the
      // row's own box.
      const described = `.m-row[data-session="${SESSION}"]`
      expect(await overrunning(page, described), 'lines of the row that run past the screen or its box').toEqual([])

      // The control: with the text kept from wrapping, the same measure sees it run out of its box.
      await stopWrapping(page, [described])
      expect(await overrunning(page, described), 'the measure sees text that cannot wrap').not.toEqual([])
    })
  }

  // With the text at its largest, Send beside the message field would leave the field a few letters
  // wide: Send goes on a row of its own instead, and the field keeps room to type in.
  for (const surface of ['ios', 'android'] as const) {
    test(`keeps the message field wide enough to type in, with Send on a row of its own, on ${surface}`, async ({ page }) => {
      await withSystemTextScale(page, LARGEST)
      await page.setViewportSize({ width: 320, height: 720 })
      await page.goto(`/harness.html?surface=${surface}&session=${SESSION}`)
      await page.getByRole('tab', { name: 'Chat' }).click()
      const field = page.getByLabel('Message this session')
      await field.fill('hello there')
      const send = page.getByRole('button', { name: 'Send', exact: true })
      const fieldBox = await field.boundingBox()
      const sendBox = await send.boundingBox()
      expect(fieldBox?.width ?? 0, 'the field is wide enough to read what is typed').toBeGreaterThan(150)
      const fieldTop = fieldBox?.y ?? 0
      const fieldBottom = fieldTop + (fieldBox?.height ?? 0)
      const sendTop = sendBox?.y ?? 0
      const sendBottom = sendTop + (sendBox?.height ?? 0)
      expect(sendTop >= fieldBottom - 1 || sendBottom <= fieldTop + 1, 'Send is not beside the field').toBe(true)
    })
  }

  // KR-REQ-13.19: the text of a card keeps more than half of a screen 320 points wide at the largest
  // size on every tab. Spacing is measured in the bars' unit, so it grows with the text up to one and a
  // half times the base size and stops there: grown without a bound, the gutters of the screen and the
  // insets of a row take nearly two thirds of the screen, and the words of the row break inside
  // themselves.
  // The third part is the card whose insets are measured; the fourth is what the address adds so that
  // the tab has a card (the computers place draws a card for each computer this phone is paired with);
  // the last is the box of the words, whose width is measured, which is the card's own where the card
  // holds nothing but words and is narrower than the card where an icon and a gap stand beside them.
  const CARDS = [
    ['the attention inbox', 'attention', '.nu-card', '', '.nu-card'],
    ['the session list', 'sessions', '.m-row', '', '.m-row'],
    ['the hosts', 'hosts', '.pl-card-main', '&paired=studio', '.pl-body'],
    ['the account', 'account', '.ms-row', '', '.ms-row']
  ] as const

  for (const surface of ['ios', 'android'] as const) {
    for (const [name, tab, , paired, words] of CARDS) {
      test(`keeps more than half of the screen for the text of a card on ${name} on ${surface}`, async ({ page }) => {
        await withSystemTextScale(page, LARGEST)
        await page.setViewportSize({ width: 320, height: 720 })
        await page.goto(`/harness.html?surface=${surface}&tab=${tab}${paired}`)
        await expect(page.locator(words).first()).toBeVisible()
        const column = await page.locator(words).first().evaluate((each) => {
          const style = getComputedStyle(each)
          const around =
            parseFloat(style.paddingLeft) +
            parseFloat(style.paddingRight) +
            parseFloat(style.borderLeftWidth) +
            parseFloat(style.borderRightWidth)
          return each.getBoundingClientRect().width - around
        })
        expect(column / 320, 'the share of the screen the card keeps for its text').toBeGreaterThan(0.5)
        await page.screenshot({ path: screenshotPath(`kr-text-size-card-${tab}-${surface}-${test.info().project.name}`) })
      })
    }
  }

  test('stops the gutters of every tab and the insets of its cards at one and a half times the base size', async ({
    context
  }) => {
    // Each size gets a page of its own, so the only text size a page has is the one it was asked for.
    const spacingAt = async (ratio: number): Promise<Record<string, { gutter: number; inset: number }>> => {
      const page = await context.newPage()
      try {
        await withSystemTextScale(page, ratio)
        await page.setViewportSize({ width: 320, height: 720 })
        const found: Record<string, { gutter: number; inset: number }> = {}
        for (const [, tab, card, paired] of CARDS) {
          await page.goto(`/harness.html?surface=ios&tab=${tab}${paired}`)
          await expect(page.locator(card).first()).toBeVisible()
          found[tab] = await page.evaluate((selector) => {
            const inline = (element: Element | null): number =>
              element === null ? Number.NaN : parseFloat(getComputedStyle(element).paddingLeft)
            return {
              gutter: inline(document.querySelector('.m-main')),
              inset: inline(document.querySelector(selector))
            }
          }, card)
        }
        return found
      } finally {
        await page.close()
      }
    }
    const atTheBase = await spacingAt(1)
    const atOneAndAHalf = await spacingAt(1.5)
    const atTheLargest = await spacingAt(LARGEST)
    for (const [name, tab] of CARDS) {
      for (const part of ['gutter', 'inset'] as const) {
        const at = (found: typeof atTheBase): number => found[tab]?.[part] ?? Number.NaN
        expect(at(atOneAndAHalf), `the ${part} of ${name} grows with the text up to one and a half times`).toBeGreaterThan(
          at(atTheBase)
        )
        expect(at(atTheLargest), `the ${part} of ${name} holds there`).toBeCloseTo(at(atOneAndAHalf), 0)
      }
    }
  })

  test('holds the two bars at one and a half times the base size, with the rest of the screen left to the content', async ({
    context
  }) => {
    // Each size gets a page of its own, so the only text size a page has is the one it was asked for.
    const barsAt = async (ratio: number): Promise<{ top: number; bottom: number }> => {
      const page = await context.newPage()
      try {
        await withSystemTextScale(page, ratio)
        await page.setViewportSize({ width: 320, height: 720 })
        await page.goto('/harness.html?surface=ios&tab=sessions')
        await expect(page.locator('.m-topbar')).toBeVisible()
        expect(await rootSize(page), `the root text at ${ratio}`).toBeCloseTo(16 * ratio, 1)
        return await page.evaluate(() => ({
          top: document.querySelector('.m-topbar')?.getBoundingClientRect().height ?? 0,
          bottom: document.querySelector('.m-tabbar')?.getBoundingClientRect().height ?? 0
        }))
      } finally {
        await page.close()
      }
    }
    const atTheBase = await barsAt(1)
    const atOneAndAHalf = await barsAt(1.5)
    const atTheLargest = await barsAt(LARGEST)
    expect(atOneAndAHalf.top, 'the top bar grows up to one and a half times').toBeGreaterThan(atTheBase.top)
    expect(atTheLargest.top).toBeCloseTo(atOneAndAHalf.top, 0)
    expect(atTheLargest.bottom).toBeCloseTo(atOneAndAHalf.bottom, 0)
    expect(atTheLargest.top + atTheLargest.bottom, 'the bars together').toBeLessThan(720 * 0.4)
  })
})

// KR-REQ-13.19: a message shown in passing takes a part of the screen at every text size.
test.describe('a passing message', () => {
  // A passing message is read in passing: at the largest size on the narrowest screen it takes a
  // part of the screen and no more, its words scroll inside it when they are too many, and Dismiss
  // and the message's action stay on the screen, pressable, whatever the words are.
  const OWNER_REQUEST = (hostName: string) => ({
    ceremony: 'touch_id' as const,
    requests: [
      {
        reference: 'request-1',
        host_name: hostName,
        title: 'Pair a new device',
        detail: null,
        value: 'f3c1 46fd',
        facts: [],
        notice: null,
        statement: null,
        placement: null,
        reading: null,
        expires_at_ms: Date.now() + 600_000,
        checkable: true
      }
    ]
  })

  /** What the toast takes of the screen, and whether its controls are inside it and the screen. */
  const toastLayout = (page: Page) =>
    page.evaluate(() => {
      const toast = document.querySelector<HTMLElement>('.toast')
      if (toast === null) return null
      const edge = { width: window.innerWidth, height: window.innerHeight }
      const box = toast.getBoundingClientRect()
      const inside = (outer: DOMRect, inner: { left: number; right: number; top: number; bottom: number }) =>
        inner.left >= outer.left - 0.5 &&
        inner.right <= outer.right + 0.5 &&
        inner.top >= outer.top - 0.5 &&
        inner.bottom <= outer.bottom + 0.5
      const screen = new DOMRect(0, 0, edge.width, edge.height)
      const controls = [...toast.querySelectorAll<HTMLElement>('button')].map((button) => {
        const where = button.getBoundingClientRect()
        return {
          name: button.getAttribute('aria-label') ?? button.textContent ?? '',
          onScreen: inside(screen, where),
          inToast: inside(box, where)
        }
      })
      const words = toast.querySelector<HTMLElement>('.toast-text')
      const controlsBox = toast.querySelector<HTMLElement>('.toast-controls')?.getBoundingClientRect()
      const wordsBox = toast.querySelector<HTMLElement>('.toast-main')?.getBoundingClientRect()
      return {
        controlsBeside:
          controlsBox !== undefined && wordsBox !== undefined && controlsBox.top < wordsBox.bottom - 1,
        height: box.height,
        screenHeight: edge.height,
        onScreen: inside(screen, box),
        controls,
        scrolls: words !== null && words.scrollHeight > words.clientHeight + 1,
        wordsHeight: words?.clientHeight ?? 0,
        wordsScroll: words?.scrollHeight ?? 0,
        wordsLine: words === null ? 0 : Number.parseFloat(getComputedStyle(words).lineHeight),
        wordsLimit: words === null ? '' : getComputedStyle(words).maxHeight,
        wordsWidth: words?.clientWidth ?? 0
      }
    })

  /**
   * Waits until nothing the toast holds is still moving: its own arrival, and anything a press set going
   * on one of its controls (a control eases into its pressed size and back, `transform` over the press
   * time). A box read while that runs is off the control's size, by up to 3 % (1.44 px at 48), and the
   * case measures to the pixel, so it reads at rest, not within a tolerance. A page with no motion has
   * nothing running and this ends at once. Motion that does not end fails here, in these words, and does
   * not pass. The count holds every animation of the toast and what it holds, so one that never ends, one
   * that is paused and one that keeps its end by fill also fail it on the bound; the toast has none.
   */
  const atRest = (page: Page) =>
    expect
      .poll(
        () =>
          page.locator('.toast').evaluate((toast) => {
            // `getAnimations()` applies pending style changes before it answers, as the Web Animations
            // specification has it; this layout read is a second safeguard.
            toast.getBoundingClientRect()
            return toast.getAnimations({ subtree: true }).length
          }),
        {
          message: 'the toast and its controls come to rest: some motion of them is still running',
          // The toast arrives in 200 ms: a short step ends the wait soon after it has, where the default
          // steps (100, 250, 500, 1000 ms) end it at the next step, which can be 250 ms on.
          intervals: [50],
          timeout: 10_000
        }
      )
      .toBe(0)

  /**
   * Takes the picked file off the draft as a person does, and waits until the composer has come to rest
   * without it. The file's row stands in the composer from the pick, the file's path list comes into it once
   * the upload is done, and the host's answer for the path changes the list again after the message is up;
   * a name that wraps over very many lines makes the composer taller than the screen. The card rests above
   * the composer, and where the composer reaches too high for even one line of the words, the card is held
   * under the top bar as one line that neither wraps nor scrolls. A card read while the composer still
   * changes is read in either form, whichever the answer of the host has brought it to by then, so the card
   * is read in the form it has with no file on the draft, once the composer is at rest. The composer's height
   * is read from layout, but the card's decision to be held follows it in steps that a drawn frame brings
   * (the composer's size is observed, its reach is published, the card decides), so the composer can be at
   * rest while the card still stands held for the file that is gone. The card says of itself that it is
   * held, and the read waits until it is not, with a bound of its own: a card that stays held with the
   * composer at rest fails there, in these words, and is never read in the wrong form. `holding` keeps the
   * message where it is as a pointer resting on it does: the press moves the pointer off the card, which
   * lets it go, and a message of a few words goes within a few seconds.
   */
  const takeFileOffDraft = async (page: Page, holding: boolean) => {
    const holdToast = () => page.locator('.toast').dispatchEvent('pointerover', { pointerType: 'mouse', pointerId: 1 })
    const rows = page.getByTestId('draft-attachments')
    await expect(rows, 'the picked file stands on the draft').toBeVisible()
    await expect(page.getByTestId('attachment-path'), 'the host gave this file a path').toBeVisible()
    await rows.getByRole('button', { name: /^Remove /u }).click()
    if (holding) await holdToast()
    await expect(rows, 'the file is taken off the draft').toHaveCount(0)
    await expect(page.getByTestId('attachment-paths'), 'and its path with it').toHaveCount(0)
    await fileMessageAtRest(page, 'removed')
    await installNoticeCheck(page)
    const layout = await page.evaluate(() => {
      window.checkNoticeRoom()
      const card = document.querySelector('.toast')?.getBoundingClientRect()
      const composer = document.querySelector('.m-composer')?.getBoundingClientRect()
      const main = document.querySelector('.m-main')
      return { card, composer, room: window.noticeSpace, scroll: main?.scrollTop, extent: main?.scrollHeight }
    })
    await expect(
      page.locator('.toast'),
      `the message is still held with the composer at rest and no file on the draft: ${JSON.stringify(layout)}`
    ).not.toHaveAttribute('data-held', { timeout: 10_000 })
    const foot = await page.locator('.m-session > .m-composer').boundingBox()
    const card = await page.locator('.toast').boundingBox()
    if (!foot || !card) throw new Error('The composer and the file notice must both be visible')
    expect(foot.y + foot.height, 'the composer fits after removal').toBeLessThanOrEqual(720.5)
    expect(card.y + card.height, 'the file notice clears the composer').toBeLessThanOrEqual(foot.y + 0.5)
    await expectNoticeRoom(page)
    if (holding) await holdToast()
  }

  /** Lays the toast out once it has come to rest, and says what it takes of the screen. */
  const settledToast = async (page: Page) => {
    // The toast arrives from below the screen: it is measured once it has come to rest on it.
    await expect.poll(async () => (await toastLayout(page))?.onScreen, { timeout: 10_000 }).toBe(true)
    await atRest(page)
    return await toastLayout(page)
  }

  for (const surface of ['ios', 'android'] as const) {
    // The phone's passing messages say what became of a file; the file's name is the person's, and
    // can be as long as a file name is.
    const FILE = {
      name: `${'a-long-name-for-a-file '.repeat(20)}.png`,
      mimeType: 'image/png',
      buffer: Buffer.from('a picked file')
    }

    test(`keeps a long passing message to part of the screen, with Dismiss in view, on ${surface}`, async ({
      page
    }) => {
      await withSystemTextScale(page, LARGEST)
      await page.setViewportSize({ width: 320, height: 720 })
      await page.goto(`/harness.html?surface=${surface}&session=${SESSION}`)
      await page.getByRole('tab', { name: 'Chat' }).click()
      const opened = page.waitForEvent('filechooser')
      await chooseFiles(page)
      await (await opened).setFiles(FILE)
      const toast = page.locator('.toast')
      await expect(toast).toContainText('a-long-name-for-a-file')
      // Held where it is, as a pointer resting on it holds it: this case measures it, and no time decides it.
      await toast.dispatchEvent('pointerover', { pointerType: 'mouse', pointerId: 1 })

      // A name this long wraps over very many lines at this text size, so with the file on the draft the
      // composer is taller than the screen and the card is held under the top bar as one line. The card is
      // measured with no file on the draft, once the composer has come to rest.
      await takeFileOffDraft(page, true)
      await expect(toast, 'the message is still there').toContainText('a-long-name-for-a-file')

      const layout = await settledToast(page)
      expect(layout?.height ?? 720, 'the toast takes under half of the screen').toBeLessThan(720 / 2)
      expect(layout?.scrolls, 'words too many for the box scroll inside it').toBe(true)
      await page.screenshot({ path: screenshotPath(`notice-long-${surface}-${test.info().project.name}`) })
      await expect(toast.locator('.toast-text'), 'the words box takes the keyboard').toHaveAttribute('tabindex', '0')
      expect(await overrunning(page, '.toast'), 'lines of the message that run past the screen or its box').toEqual([])
      expect(
        layout?.controls.filter((control) => !control.onScreen || !control.inToast).map((control) => control.name),
        'controls of the message that are out of view'
      ).toEqual([])
      expect(layout?.controls.map((control) => control.name)).toEqual(['Dismiss'])
      await toast.getByRole('button', { name: 'Dismiss' }).click({ trial: true, timeout: PRESENTATION_DEADLINE })

      // The words reach their last line by scrolling the box, and the control stays where it is. The trial
      // click above is a real press and release at the control, which the page's handlers are not told of;
      // the control takes its pressed state, and its size changes only when a frame is drawn between the
      // two, after which it eases back, so the box is read once that has ended.
      await atRest(page)
      const before = await toast.getByRole('button', { name: 'Dismiss' }).boundingBox()
      await toast.locator('.toast-text').evaluate((element) => {
        element.scrollTop = element.scrollHeight
      })
      expect(await toast.getByRole('button', { name: 'Dismiss' }).boundingBox()).toEqual(before)

      // The control: with the words kept from wrapping, the same measure sees them run out of the box.
      await stopWrapping(page, ['.toast-text'])
      expect(await overrunning(page, '.toast'), 'the measure sees words that cannot wrap').not.toEqual([])

      await toast.getByRole('button', { name: 'Dismiss' }).click()
      await expect(toast).toHaveCount(0)
    })

    // A message read in passing leaves by itself even when its words are too many for their box: a
    // timer that waited for the person to read to the end would leave it on the screen for good. The
    // page's clock is moved on by the case, past the longest a message stays, and no time is waited.
    test(`takes a long passing message away by itself, its words overflowing, on ${surface}`, async ({ page }) => {
      await withSystemTextScale(page, LARGEST)
      await page.setViewportSize({ width: 320, height: 720 })
      await page.goto(`/harness.html?surface=${surface}&session=${SESSION}`)
      await page.getByRole('tab', { name: 'Chat' }).click()
      await expect(page.locator('.m-shell')).toBeVisible()
      await page.clock.install()
      const opened = page.waitForEvent('filechooser')
      await chooseFiles(page)
      await (await opened).setFiles(FILE)
      const toast = page.locator('.toast')
      await expect(toast).toContainText('a-long-name-for-a-file')
      // The message is read with no file on the draft, once the composer has come to rest: with the file on
      // it the card is held as one line, which does not scroll, or is not held, as the host's answer comes.
      // No pointer holds the message here: its time is the page's own, which the case moves on below.
      await takeFileOffDraft(page, false)
      await expect(toast, 'the message is still there').toContainText('a-long-name-for-a-file')
      const layout = await settledToast(page)
      expect(layout?.scrolls, 'the words overflow their box').toBe(true)
      // The pointer that pressed Remove rests where the composer's row was, which can lie under the message
      // now, and a pointer on a message holds it: the engines differ in whether one that is already there
      // counts, so it is moved away.
      await page.mouse.move(1, 1)

      await page.clock.runFor(1_000)
      await expect(toast, 'it is still there a moment later').toBeVisible()
      await page.clock.runFor(TOAST_CEILING_MS)
      await expect(toast, 'and gone once the longest a message stays has gone by').toHaveCount(0)
    })

    test(`keeps the notice of a file with a short name on a few lines at the largest size on ${surface}`, async ({
      page
    }) => {
      await withSystemTextScale(page, LARGEST)
      await page.setViewportSize({ width: 320, height: 720 })
      await page.goto(`/harness.html?surface=${surface}&session=${SESSION}`)
      await page.getByRole('tab', { name: 'Chat' }).click()
      const opened = page.waitForEvent('filechooser')
      await chooseFiles(page)
      await (await opened).setFiles({ name: 'notes.png', mimeType: 'image/png', buffer: Buffer.from('a picked file') })
      const toast = page.locator('.toast')
      await expect(toast).toContainText('notes.png')
      await toast.dispatchEvent('pointerover', { pointerType: 'mouse', pointerId: 1 })
      // The notice is read with no file on the draft, once the composer has come to rest: the file's path
      // list grows the composer after the message is up, and where it reaches high the card is held as one
      // line that does not wrap.
      await takeFileOffDraft(page, true)
      await expect(toast, 'the message is still there').toContainText('notes.png')
      const layout = await settledToast(page)
      const reading = `words ${layout?.wordsWidth} wide, ${layout?.wordsHeight} high of ${layout?.wordsLimit}, text ${layout?.wordsScroll} high in lines of ${layout?.wordsLine}, toast ${layout?.height} high`
      expect(layout?.scrolls, `the shortened notice needs no scrolling (${reading})`).toBe(false)
      await page.screenshot({ path: screenshotPath(`notice-short-${surface}-${test.info().project.name}`) })
      await expect(toast.locator('.toast-text')).not.toHaveAttribute('tabindex')
      expect(layout?.height ?? 720, 'the notice takes under half of the screen').toBeLessThan(720 / 2)
      expect(await overrunning(page, '.toast')).toEqual([])
      expect(layout?.controls.every((control) => control.onScreen && control.inToast)).toBe(true)
      // The words' size: they follow the text up to the one declared cap, which is 24 px at the largest
      // size (smaller than the place's own text), and are the chrome's 12 px at the default size. A
      // return to a smaller cap makes the notice easier to fit and so turns nothing else red.
      const wordsSize = () =>
        toast.locator('.toast-text').evaluate((element) => Number.parseFloat(getComputedStyle(element).fontSize))
      expect(await wordsSize(), 'the words of the notice at the largest size, in px').toBeCloseTo(24, 1)
      await page.evaluate(() => {
        document.documentElement.style.setProperty('--text-scale', '1')
      })
      await expect
        .poll(wordsSize, { message: 'the words of the notice at the default size, in px' })
        .toBeCloseTo(12, 1)
    })
  }

  // The desktop's messages offer an action, and the shared toast keeps it and Dismiss in view on a
  // narrow window too, with its words bounded by the screen.
  const LONG_HOST = 'studio-with-a-name-that-is-long-enough-to-fill-a-narrow-window '.repeat(12)
  for (const [name, viewport, host, scale] of [
    ['one row', { width: 1024, height: 768 }, 'studio', 1],
    ['bounded words', { width: 360, height: 640 }, LONG_HOST, 1],
    // The button that names the action is taller than Dismiss at this size, and the words give up
    // the room it takes: the toast stays under half of the screen with it.
    ['bounded words at the largest size', { width: 360, height: 640 }, LONG_HOST, LARGEST]
  ] as const) {
    test(`keeps a passing message with an action in view: ${name}`, async ({ page }) => {
      await withSystemTextScale(page, scale)
      await page.setViewportSize(viewport)
      await page.goto('/harness.html')
      await page.waitForSelector('.app-shell')
      await page.evaluate((view) => {
        window.krTestHost?.setConfirmations(view)
      }, OWNER_REQUEST(host))
      const toast = page.locator('.toast')
      await expect(toast).toContainText('needs your confirmation')
      await toast.dispatchEvent('pointerover', { pointerType: 'mouse', pointerId: 1 })
      const layout = await settledToast(page)
      expect(await overrunning(page, '.toast'), 'lines of the message that run past the screen or its box').toEqual([])
      expect(layout?.controls.map((control) => control.name)).toEqual(['Review', 'Dismiss'])
      expect(layout?.controls.every((control) => control.onScreen && control.inToast)).toBe(true)
      if (name === 'one row') {
        // One row: the controls lie beside the words, not under them.
        expect(layout?.controlsBeside, 'the controls are beside the words').toBe(true)
      } else {
        expect(layout?.height ?? 640, 'the toast takes under half of the screen').toBeLessThan(640 / 2)
        expect(layout?.scrolls).toBe(true)
      }
      for (const control of ['Review', 'Dismiss']) {
        await toast.getByRole('button', { name: control }).click({ trial: true, timeout: PRESENTATION_DEADLINE })
      }
    })
  }
})

// KR-REQ-13.19: the desktop window's top bar says whether there is contact with the host, and when
// there is none it says why in the host's own words, which can be a sentence or a path as long as a
// window is wide. They wrap inside the bar, at every text size, on a window as narrow as a phone.
test.describe('the connection text in the top bar', () => {
  // A sentence, and a socket address of the kind a host gives: one word wider than a narrow window.
  const REASON =
    'The host refused the connection: unix:///Users/someone/Library/Application%20Support/KalaReach/run/host-0123456789abcdef.sock does not exist'

  for (const [width, height] of [
    [1280, 720],
    [390, 844]
  ] as const) {
    for (const [size, ratio] of [
      ['default', 1],
      ['largest', LARGEST]
    ] as const) {
      test(`wraps a long reason inside the bar at the ${size} text size, ${width} px wide`, async ({ page }) => {
        await withSystemTextScale(page, ratio)
        await withWideFace(page)
        await page.setViewportSize({ width, height })
        await page.goto('/harness.html')
        await page.waitForSelector('.app-shell')
        await page.evaluate((reason) => {
          window.krTestHost?.setConnected(false, reason)
        }, REASON)
        const bar = page.locator('.topbar')
        await expect(bar).toContainText('does not exist')
        await expect(page.locator('.connection')).toBeVisible()

        const sideways = () =>
          page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth)
        expect(await sideways(), 'the page does not scroll sideways for the reason').toBeLessThanOrEqual(0)
        expect(await overrunning(page, '.topbar'), 'lines of the reason that run past the screen or the bar').toEqual([])
        await page.screenshot({ path: screenshotPath(`kr-text-size-topbar-${size}-${width}-${test.info().project.name}`) })

        // The control: kept from wrapping, the same measure sees the reason run out of the bar. On
        // a wide window at the default size the reason fits on one line, and there is nothing to see.
        if (width < 1000 || ratio > 1) {
          await stopWrapping(page, ['.topbar'])
          expect(
            (await sideways()) > 0 || (await overrunning(page, '.topbar')).length > 0,
            'the measure sees a reason that cannot wrap'
          ).toBe(true)
        }
      })
    }
  }
})

// The upload notice can arrive before the path. Keep the file for the cases that need
// its row under the notice. After removal neither the row nor the path may return.
async function fileMessageAtRest(page: Page, draft: 'attached' | 'removed' | 'failed', observeMs = 100): Promise<void> {
  await page.locator('.m-shell > .toast').evaluate(
    (toast, { draft, observeMs }) =>
      new Promise<void>((done, fail) => {
        const composer = document.querySelector('.m-session > .m-composer')
        const frame = toast.parentElement
        if (!composer || !frame) throw new Error('the file message has no composer or frame')
        let last = ''
        let since = 0
        let frames = 0
        let next = 0
        const timeout = setTimeout(() => {
          cancelAnimationFrame(next)
          fail(new Error(`File message did not settle with file ${draft}: ${last}`))
        }, 10_000)
        const look = (time: number): void => {
          const row = composer.querySelector('[data-testid="draft-attachments"]')
          const paths = composer.querySelector('[data-testid="attachment-paths"]')
          const ready = draft === 'attached'
            ? !!row && !!paths?.querySelector('[data-testid="attachment-path"]')
            : !paths && (draft === 'failed' ? !!row?.querySelector('[data-upload="failed"]') : !row)
          const box = composer.getBoundingClientRect()
          const card = toast.getBoundingClientRect()
          const room = Number.parseFloat(document.documentElement.style.getPropertyValue('--toast-composer-room'))
          const reach = Math.max(0, Math.ceil(frame.getBoundingClientRect().bottom - box.top))
          const moving = toast.getAnimations({ subtree: true }).length > 0
          const current = JSON.stringify({
            ready, room, reach, moving, held: toast.hasAttribute('data-held'),
            composer: [box.top, box.height], message: [card.top, card.height]
          })
          if (!toast.isConnected || !composer.isConnected || toast.hasAttribute('data-leaving')) {
            clearTimeout(timeout)
            fail(new Error('the composer or file message left before the measurement'))
            return
          }
          if (last !== current || !ready || moving || room !== reach || document.fonts.status !== 'loaded') {
            last = current
            since = time
            frames = 0
          } else {
            frames += 1
          }
          if (frames >= 4 && time - since >= observeMs) {
            clearTimeout(timeout)
            done()
            return
          }
          next = requestAnimationFrame(look)
        }
        next = requestAnimationFrame(look)
      }),
    { draft, observeMs },
    { timeout: 10_000 }
  )
}

/**
 * Waits, with a bound, until the composer's resize has published its reach on the document
 * (`--toast-composer-room`, which the message is held by): when a keyboard comes, the message's foot
 * moves at once and the composer's own resize follows a frame or two later. With a keyboard of
 * `covered` pixels up, the composer lifted over it reaches at least that high. This waits for what the
 * hold reads, never for the hold itself.
 */
async function composerReaches(page: Page, covered: number): Promise<void> {
  await expect
    .poll(
      () =>
        page.evaluate(() => Number.parseFloat(document.documentElement.style.getPropertyValue('--toast-composer-room'))),
      { message: "the composer's reach is published for the message", timeout: PRESENTATION_DEADLINE }
    )
    .toBeGreaterThanOrEqual(covered)
}

// KR-REQ-13.19: a notice fits above the keyboard without obscuring session controls.
test.describe('a passing message on the phone, above the bar and the keyboard', () => {
  for (const surface of ['ios', 'android'] as const) {
    for (const [width, height] of [
      [390, 844],
      [320, 720]
    ] as const) {
      for (const [size, ratio] of [
        ['default', 1],
        ['largest', LARGEST]
      ] as const) {
        test(`clears the foot of the screen and the keyboard on ${surface}, ${width} px wide at the ${size} text size`, async ({
          page
        }) => {
          await withSystemTextScale(page, ratio)
          await withWideFace(page)
          await page.setViewportSize({ width, height })
          await page.goto(`/harness.html?surface=${surface}&session=${SESSION}`)
          await page.getByRole('tab', { name: 'Chat' }).click()
          // A session has no tab bar: its foot carries the platform's inset, which a phone holds from the first
          // frame (a home indicator, as a device in landscape has it), so the first reading is made against it.
          await expect(page.locator('.m-tabbar')).toHaveCount(0)
          await page.evaluate(() => {
            document.documentElement.style.setProperty('--safe-bottom', '21px')
          })
          const opened = page.waitForEvent('filechooser')
          await chooseFiles(page)
          await (await opened).setFiles({ name: 'notes.png', mimeType: 'image/png', buffer: Buffer.from('a picked file') })
          const toast = page.locator('.toast')
          await expect(toast).toContainText('notes.png')
          await toast.dispatchEvent('pointerover', { pointerType: 'mouse', pointerId: 1 })

          await fileMessageAtRest(page, 'attached')
          const where = () =>
            page.evaluate(() => {
              const toast = document.querySelector('.toast')
              const message = toast?.getBoundingClientRect()
              // The lowest the message may reach: the window's foot less the platform's inset.
              const inset = Number.parseFloat(document.documentElement.style.getPropertyValue('--safe-bottom')) || 0
              return message === undefined
                ? null
                : {
                    bottom: message.bottom,
                    top: message.top,
                    bar: window.innerHeight - inset,
                    window: window.innerHeight,
                    topBar: document.querySelector('.m-topbar')?.getBoundingClientRect().bottom ?? 0,
                    composer: document.querySelector('.m-session > .m-composer')?.getBoundingClientRect().top ?? null,
                    held: toast?.hasAttribute('data-held') ?? false
                  }
            })
          // It comes up from below the screen, so it is read once it has come to rest.
          await expect
            .poll(async () => {
              const now = await where()
              return now !== null && now.bottom <= now.bar + 0.5
            }, 'the message ends above the foot of the screen')
            .toBe(true)
          await toast.getByRole('button', { name: 'Dismiss' }).click({ trial: true, timeout: PRESENTATION_DEADLINE })

          if (width === 390 && ratio === 1) {
            // A control occupies the space where the receipt would rest. A full card higher up
            // would detach it from the file. Only the compact notice can move there.
            await page.locator('.m-session').evaluate((session) => {
              const composer = session.querySelector('.m-composer')
              if (!composer) throw new Error('Missing composer')
              const control = document.createElement('button')
              control.id = 'receipt-obstacle'
              control.textContent = 'More'
              const top = composer.getBoundingClientRect().top - 58
              control.style.cssText = `position:absolute;left:40px;top:0;width:90px;height:48px`
              session.append(control)
              control.style.top = `${String(top - control.getBoundingClientRect().top)}px`
            })
            await expect(toast, 'the file receipt stays compact above an intervening control')
              .toHaveAttribute('data-compact', /row|title/)
            await expectNoticeRoom(page)
            await page.locator('#receipt-obstacle').evaluate((node) => { node.remove() })
          }

          // The platform's inset under the foot grows (a device turned upright, a home indicator): the foot is
          // taller by the difference, and the message stays above it.
          await page.evaluate(() => {
            document.documentElement.style.setProperty('--safe-bottom', '34px')
          })
          await fileMessageAtRest(page, 'attached')
          await expect
            .poll(async () => {
              const now = await where()
              return now !== null && now.bottom <= now.bar + 0.5
            }, 'the message stays above the foot when the inset under it grows')
            .toBe(true)
          await page.evaluate(() => {
            document.documentElement.style.removeProperty('--safe-bottom')
          })

          // A software keyboard over the page: the message goes up with it, and the bar is under it.
          const covered = 336
          await raiseKeyboard(page, covered)
          await fileMessageAtRest(page, 'attached')
          await expect
            .poll(async () => {
              const now = await where()
              return now === null ? false : now.bottom <= now.window - covered + 0.5
            }, 'the message ends above the keyboard')
            .toBe(true)
          await composerReaches(page, covered)
          await expectNoticeRoom(page)
          await toast.getByRole('button', { name: 'Dismiss' }).click({ trial: true, timeout: PRESENTATION_DEADLINE })
          await page.screenshot({ path: screenshotPath(`kr-text-size-toast-keyboard-${surface}-${size}-${String(width)}-${test.info().project.name}`) })

          // Lower the keyboard and check the space again.
          await keyboard(page, 0)
          await fileMessageAtRest(page, 'attached')
          await expect
            .poll(async () => {
              const now = await where()
              if (now === null || now.bottom > now.bar + 0.5) return false
              if (now.held) return now.top >= 0
              return now.composer !== null && now.bottom <= now.composer + 0.5 && now.bottom > now.composer - 60
            }, 'the message rests on the composer again, or is held clear of its controls')
            .toBe(true)
          await expectNoticeRoom(page)
        })
      }
    }
  }
})

/** What a host asks the owner to confirm, for the message that says so. */
const REQUEST = {
  ceremony: 'touch_id' as const,
  requests: [
    {
      reference: 'request-1',
      host_name: 'studio',
      title: 'Pair a new device',
      detail: null,
      value: 'f3c1 46fd',
      facts: [],
      notice: null,
      statement: null,
      placement: null,
      reading: null,
      expires_at_ms: Date.now() + 600_000,
      checkable: true
    }
  ]
}

async function expectHeldUpload(page: Page, name: string, outcome: 'Uploaded' | 'Failed'): Promise<void> {
  const toast = page.locator('.m-shell > .toast[data-held]')
  const detail = toast.locator('.toast-detail')
  if (outcome === 'Uploaded') await expect(detail).toHaveText(`${name} is uploaded and kept with this draft.`)
  else await expect(detail).toContainText(`${name} was not uploaded:`)
  const result = toast.locator('.toast-result')
  await expect(result).toHaveText(outcome)
  await expect(result).toBeInViewport({ ratio: 1 })
  const visible = await result.evaluate((node) => {
    const range = document.createRange()
    range.selectNodeContents(node)
    const ink = range.getBoundingClientRect()
    const words = node.closest('.toast-text')?.getBoundingClientRect()
    const dismiss = node.closest('.toast')?.querySelector('button')?.getBoundingClientRect()
    return words && dismiss && ink.width > 0 && ink.height > 0 &&
      ink.left >= words.left && ink.right <= Math.min(words.right, dismiss.left) &&
      ink.top >= words.top - 1 && ink.bottom <= words.bottom + 1
  })
  expect(visible).toBe(true)
  await expectNoticeRoom(page)
}

for (const [surface, outcome] of [
  ['ios', 'Uploaded'],
  ['android', 'Uploaded'],
  ['ios', 'Failed']
] as const) {
  test(`a held notice keeps the upload result ahead of a long name on ${surface}, ${outcome}`, async ({ page }) => {
    await withSystemTextScale(page, LARGEST)
    await withWideFace(page)
    await page.setViewportSize({ width: 320, height: 568 })
    await page.goto(`/harness.html?surface=${surface}&session=${SESSION}`)
    await page.getByRole('tab', { name: 'Chat' }).click()
    const name = `${'a-long-file-name-'.repeat(8)}.png`
    const opened = page.waitForEvent('filechooser')
    await chooseFiles(page)
    if (outcome === 'Failed') {
      await page.evaluate(() => {
        File.prototype.arrayBuffer = () => Promise.reject(new Error('File unavailable'))
      })
    }
    await (await opened).setFiles({ name, mimeType: 'image/png', buffer: Buffer.from('a picked file') })
    const toast = page.locator('.m-shell > .toast')
    await expect(toast.locator('.toast-detail')).toContainText(name)
    await toast.hover()
    await raiseKeyboard(page, 336)
    await fileMessageAtRest(page, outcome === 'Failed' ? 'failed' : 'attached')
    await expectHeldUpload(page, name, outcome)
    await page.screenshot({ path: screenshotPath(`kr-held-file-${surface}-${outcome}-${test.info().project.name}`) })
    await toast.getByRole('button', { name: 'Dismiss' }).click()
    await expect(toast).toHaveCount(0)
    await expect(page.getByLabel('Message this session')).toBeFocused()
    await expect(page.getByTestId('draft-attachments')).toContainText(name)
    expect(await page.evaluate(() => window.krTestHost?.submissions)).toBe(0)
  })
}

// KR-REQ-13.19: a short screen still shows a line of the file notice and a full Dismiss target.
test.describe('a passing message on a short phone with a keyboard up', () => {
  for (const surface of ['ios', 'android'] as const) {
    test(`keeps a line of words and leaves the session controls clear when there is no room, on ${surface}`, async ({
      page
    }) => {
      await withSystemTextScale(page, LARGEST)
      await withWideFace(page)
      await page.setViewportSize({ width: 320, height: 568 })
      await page.goto(`/harness.html?surface=${surface}&session=${SESSION}`)
      await page.getByRole('tab', { name: 'Chat' }).click()
      await expect(page.locator('.m-tabbar')).toHaveCount(0)
      const opened = page.waitForEvent('filechooser')
      await chooseFiles(page)
      await (await opened).setFiles({ name: 'notes.png', mimeType: 'image/png', buffer: Buffer.from('a picked file') })
      const toast = page.locator('.toast')
      await expect(toast).toContainText('notes.png')
      await toast.dispatchEvent('pointerover', { pointerType: 'mouse', pointerId: 1 })
      await raiseKeyboard(page, 336)
      await fileMessageAtRest(page, 'attached')
      const read = () =>
        page.evaluate(() => {
          const message = document.querySelector('.toast')?.getBoundingClientRect()
          const words = document.querySelector<HTMLElement>('.toast-text')
          const bar = document.querySelector('.m-topbar')?.getBoundingClientRect()
          if (message === undefined || words === null || bar === undefined) return null
          const style = getComputedStyle(words)
          // One line of the words is the line height that the style gives them.
          const line = Number.parseFloat(style.lineHeight) || Number.parseFloat(style.fontSize) * 1.25
          return {
            top: message.top,
            bottom: message.bottom,
            bar: bar.bottom,
            words: words.clientHeight,
            line,
            window: window.innerHeight,
            held: document.querySelector('.toast')?.hasAttribute('data-held') ?? false,
            ellipsis: style.textOverflow
          }
        })
      await expect
        .poll(async () => {
          const now = await read()
          return now !== null && now.bottom <= now.window - 336 + 0.5
        }, 'the message ends above the keyboard')
        .toBe(true)
      await composerReaches(page, 336)
      const now = await read()
      expect(now?.words ?? 0, 'at least a line of the words shows').toBeGreaterThanOrEqual((now?.line ?? 0) - 1)
      expect(now?.held, 'with no room for it above the keyboard the message is held').toBe(true)
      await expectHeldUpload(page, 'notes.png', 'Uploaded')
      await expectNoticeRoom(page)
      expect(now?.top ?? -1, 'the message is not above the screen').toBeGreaterThanOrEqual(0)
      expect(now?.words ?? 0, 'held, its words are at one line').toBeLessThanOrEqual((now?.line ?? 0) + 1)
      expect(now?.ellipsis, 'held, its words end in an ellipsis').toBe('ellipsis')
      await toast.getByRole('button', { name: 'Dismiss' }).click({ trial: true, timeout: PRESENTATION_DEADLINE })
    })
  }
})

// KR-REQ-13.19: pressing the file notice leaves the draft and its focus alone.
test.describe('a held file notice with a keyboard up', () => {
  for (const [width, height, ratio, size] of [
    [320, 568, LARGEST, 'largest'],
    [390, 844, 1, 'default']
  ] as const) {
    test(`is one line and takes a press on it, at ${String(width)} by ${String(height)} with the ${size} text`, async ({
      page
    }) => {
      await withSystemTextScale(page, ratio)
      await withWideFace(page)
      await page.setViewportSize({ width, height })
      await page.goto(`/harness.html?surface=ios&session=${SESSION}`)
      await page.getByRole('tab', { name: 'Chat' }).click()
      await expect(page.locator('.m-tabbar')).toHaveCount(0)
      const opened = page.waitForEvent('filechooser')
      await chooseFiles(page)
      await (await opened).setFiles({ name: 'notes.png', mimeType: 'image/png', buffer: Buffer.from('a picked file') })
      const toast = page.locator('.toast')
      await expect(toast).toContainText('notes.png')
      await toast.dispatchEvent('pointerover', { pointerType: 'mouse', pointerId: 1 })
      await raiseKeyboard(page, 336)
      await fileMessageAtRest(page, 'attached')
      await expect(toast, 'the message is held under the top bar').toHaveAttribute('data-held', '')
      await expectHeldUpload(page, 'notes.png', 'Uploaded')
      const held = await page.evaluate(() => {
        const message = document.querySelector('.toast')?.getBoundingClientRect()
        const words = document.querySelector<HTMLElement>('.toast-text')
        const bar = document.querySelector('.m-topbar')?.getBoundingClientRect()
        if (message === undefined || words === null || bar === undefined) return null
        const style = getComputedStyle(words)
        return {
          top: message.top,
          bar: bar.bottom,
          words: words.clientHeight,
          line: Number.parseFloat(style.lineHeight) || Number.parseFloat(style.fontSize) * 1.25,
          ellipsis: style.textOverflow,
          sentence: words.textContent ?? ''
        }
      })
      expect(held, 'the message is drawn').not.toBeNull()
      await expectNoticeRoom(page)
      expect(held?.words ?? 0, 'its words are one line').toBeLessThanOrEqual((held?.line ?? 0) + 1)
      expect(held?.ellipsis, 'cut with an ellipsis').toBe('ellipsis')
      expect(held?.sentence, 'the whole sentence is in the page for a reader').toContain('notes.png')
      await page.screenshot({
        path: screenshotPath(`kr-held-message-${String(width)}-${String(height)}-${size}-${test.info().project.name}`)
      })

      const state = () =>
        page.evaluate(() => {
          const composer = document.querySelector('.m-session > .m-composer')
          const field = document.querySelector<HTMLTextAreaElement>('textarea')
          const active = document.activeElement
          return {
            composer: composer?.textContent ?? '',
            field: field?.value ?? '',
            active: active === null ? '' : `${active.tagName}:${active.getAttribute('aria-label') ?? active.textContent ?? ''}`.slice(0, 60),
            submissions: (window as unknown as { krTestHost?: { submissions: number } }).krTestHost?.submissions ?? -1
          }
        })
      const before = await state()
      const field = page.getByLabel('Message this session')
      await expect(field).toBeFocused()
      await toast.locator('.toast-text').click()
      // Observe the message over the full post-press interval, including delayed clicks.
      await fileMessageAtRest(page, 'attached', 400)
      const after = await state()
      expect(after, 'a press on the held message changes nothing under it').toEqual(before)
      await expect(field).toBeFocused()
      await expectNoticeRoom(page)
      await expect(toast, 'the message goes on standing after the press').toContainText('notes.png')
      await expectHeldUpload(page, 'notes.png', 'Uploaded')
    })
  }
})

// KR-REQ-13.19: a message in passing that comes while a sheet is open is drawn inside it, where a
// keyboard and a screen reader stay: its Dismiss is named, and reached after the sheet's body, and
// focus does not go to it by itself. It goes back to the screen when the sheet goes.
test.describe('a passing message that comes while a sheet is open', () => {
  for (const [size, ratio] of [
    ['default', 1],
    ['largest', LARGEST]
  ] as const) {
    test(`is inside the sheet, reached by keyboard after its body and named, at the ${size} text size`, async ({
      page,
      browserName
    }) => {
      await withSystemTextScale(page, ratio)
      await withWideFace(page)
      await page.setViewportSize({ width: 1280, height: 720 })
      await page.goto('/harness.html')
      await page.waitForSelector('.app-shell')
      await page.getByRole('button', { name: /^Account/ }).click()
      const sheet = page.getByTestId('sheet')
      await expect(sheet).toHaveAttribute('data-presentation', 'here', { timeout: PRESENTATION_DEADLINE })
      const before = await page.evaluate(() => `${document.activeElement?.tagName ?? ''}.${document.activeElement?.className ?? ''} ${document.activeElement?.getAttribute('aria-label') ?? ''}`)

      await page.evaluate((view) => {
        window.krTestHost?.setConfirmations(view)
      }, REQUEST)
      const toast = page.locator('.toast')
      await expect(toast).toContainText('needs your confirmation')
      await toast.dispatchEvent('pointerover', { pointerType: 'mouse', pointerId: 1 })
      // Inside the dialog, and named by what it does.
      const dismiss = page.getByRole('dialog').getByRole('button', { name: 'Dismiss' })
      await expect(dismiss, 'its Dismiss is in the dialog, named').toBeVisible()
      await expect(page.getByRole('dialog').getByRole('button', { name: 'Review' })).toBeVisible()
      // Focus is where it was: the message does not take it.
      expect(await page.evaluate(() => `${document.activeElement?.tagName ?? ''}.${document.activeElement?.className ?? ''} ${document.activeElement?.getAttribute('aria-label') ?? ''}`)).toBe(before)
      await expect(toast.locator(':focus')).toHaveCount(0)
      // A screen reader inside the dialog hears the region that is in it, so the words are said
      // there and not in the page's region behind it.
      const heard = await page.evaluate(() => {
        const dialog = document.querySelector('[role="dialog"]')
        const regions = Array.from(document.querySelectorAll('[data-announcements]'))
        const said = (region: Element): string[] =>
          Array.from(region.querySelectorAll('p')).map((paragraph) => paragraph.textContent ?? '')
        return {
          inside: regions.filter((region) => dialog?.contains(region)).flatMap(said),
          outside: regions.filter((region) => !dialog?.contains(region)).flatMap(said)
        }
      })
      expect(heard.inside.join(' '), 'said in the dialog’s own region').toContain('needs your confirmation')
      expect(heard.outside.join(' '), 'and not outside it').not.toContain('needs your confirmation')
      // After the body, in the order of the document.
      expect(
        await page.evaluate(() => {
          const body = document.querySelector('.sheet .dialog-body')
          const message = document.querySelector('.sheet .toast')
          return Boolean(body && message && body.compareDocumentPosition(message) & Node.DOCUMENT_POSITION_FOLLOWING)
        }),
        'the message follows the sheet’s body'
      ).toBe(true)
      // The message is the foot of what the sheet holds: nothing of the body lies under its box.
      const clear = await page.evaluate(() => {
        const message = document.querySelector('.sheet .toast')?.getBoundingClientRect()
        const header = document.querySelector('.sheet .dialog-header')?.getBoundingClientRect()
        return message !== undefined && header !== undefined && message.top >= header.bottom - 0.5
      })
      expect(clear, 'the message lies below the sheet’s header').toBe(true)

      // Chromium takes the keyboard to every stop in turn; WebKit on macOS passes over buttons unless
      // the system's keyboard setting asks for them, so there the order above is what holds.
      if (browserName === 'chromium') {
        await page.locator('.sheet .dialog-body').locator('button, input, select, [tabindex="0"]').last().focus()
        const stops: string[] = []
        for (let press = 0; press < 6; press += 1) {
          await page.keyboard.press('Tab')
          stops.push(
            await page.evaluate(() =>
              document.activeElement?.closest('.toast') !== null
                ? `the message: ${document.activeElement?.getAttribute('aria-label') ?? document.activeElement?.textContent ?? ''}`
                : 'elsewhere'
            )
          )
          if (await dismiss.evaluate((element) => element === document.activeElement)) break
        }
        expect(stops.at(-1), `the stops after the body: ${stops.join(', ')}`).toBe('the message: Dismiss')
      }

      // The sheet goes and the message stays, on the screen again.
      await page.keyboard.press('Escape')
      await expect(sheet).toBeHidden({ timeout: PRESENTATION_DEADLINE })
      await expect(toast).toBeVisible()
      expect(await toast.evaluate((element) => element.closest('[role="dialog"]') !== null)).toBe(false)
      await toast.getByRole('button', { name: 'Dismiss' }).click()
      await expect(toast).toHaveCount(0)
    })
  }

  // The message's action takes the person to the request it announces. A sheet that is open is
  // in the way of where that leads, so it closes, and the focus goes to the request, where the
  // person can act on it, and is still there when the sheet has gone.
  test('takes the person to the request it announces, out of the sheet that was open', async ({ page }) => {
    await page.setViewportSize({ width: 1280, height: 720 })
    await page.goto('/harness.html')
    await page.waitForSelector('.app-shell')
    await page.getByRole('button', { name: /^Account/ }).click()
    const sheet = page.getByTestId('sheet')
    await expect(sheet).toHaveAttribute('data-presentation', 'here', { timeout: PRESENTATION_DEADLINE })
    await page.evaluate((view) => {
      window.krTestHost?.setConfirmations(view)
    }, REQUEST)
    await page.getByRole('dialog').getByRole('button', { name: 'Review' }).click()
    await expect(sheet).toBeHidden({ timeout: PRESENTATION_DEADLINE })
    // The sheet's own return of the focus to the control that opened it does not take it from the row.
    await expect(page.getByTestId('confirmation-row')).toBeFocused()
  })

  // A sheet keeps the focus: a message that goes while it has the focus does not leave it on the page
  // behind. It goes back to where it came from in the sheet, and where that is gone (a press that
  // left the focus on nothing) to the control that closes the sheet, which commits nothing.
  test('keeps the focus in the sheet when the message that has it goes', async ({ page, browserName }) => {
    await page.setViewportSize({ width: 1280, height: 720 })
    await page.goto('/harness.html')
    await page.waitForSelector('.app-shell')
    await page.getByRole('button', { name: /^Account/ }).click()
    const sheet = page.getByTestId('sheet')
    await expect(sheet).toHaveAttribute('data-presentation', 'here', { timeout: PRESENTATION_DEADLINE })
    const arrive = async (reference: string) => {
      await page.evaluate(
        ([view, ref]) => {
          window.krTestHost?.setConfirmations({
            ...view,
            requests: [{ ...view.requests[0], reference: ref }]
          })
        },
        [REQUEST, reference] as const
      )
      await expect(page.locator('.toast')).toContainText('needs your confirmation')
      await page.locator('.toast').dispatchEvent('pointerover', { pointerType: 'mouse', pointerId: 1 })
    }
    const toast = page.locator('.toast')
    const dismiss = toast.getByRole('button', { name: 'Dismiss' })
    const where = () =>
      page.evaluate(() => {
        const here = document.activeElement
        if (here === null || here === document.body) return 'nothing'
        if (here.closest('[data-sheet-close]') !== null) return 'the control that closes the sheet'
        return here.closest('[role="dialog"]') !== null ? 'the dialog' : 'the page behind'
      })

    // From the keyboard, with the focus in the message: it goes back to the control in the sheet's
    // body it came from, and not to the control that closes the sheet.
    await arrive('request-1')
    const body = page.getByRole('dialog').locator('.dialog-body').locator('button, input, select, [tabindex="0"]').first()
    await body.focus()
    await expect(body).toBeFocused()
    await dismiss.focus()
    await page.keyboard.press('Enter')
    await expect(toast).toHaveCount(0)
    await expect(body, 'the focus is back where it came from').toBeFocused()

    // Dismissed by a press while the focus was on nothing (a press on text of the sheet): where the
    // engine gives a button the focus on a press, the focus goes to the control that closes the sheet,
    // and WebKit, which takes no focus on a press, moves nothing; neither puts it on the page behind.
    await arrive('request-2')
    await page.getByRole('dialog').getByText('Sessions keep running while this is open.').click()
    expect(await where(), 'the press left the focus on nothing').toBe('nothing')
    await dismiss.click()
    await expect(toast).toHaveCount(0)
    if (browserName === 'chromium') {
      expect(await where(), 'the focus is on the control that closes the sheet').toBe('the control that closes the sheet')
    } else {
      expect(await where(), 'the focus is not on the page behind').not.toBe('the page behind')
    }
  })
})

// KR-REQ-13.19: a message appears and goes by a change of its opacity alone when the person asked for
// less motion, on the screen and inside a sheet. Without that request it comes up from below, which is
// the control: the same measure sees the travel.
test.describe('a passing message and reduced motion', () => {
  // An upload can finish while the picker sheet is leaving. Only the card
  // under test can supply evidence of its own entrance.
  test.beforeEach(async ({ page }) => {
    await page.addInitScript(() => {
      const events = new WeakMap<Element, string[]>()
      window.krToastTransitions = events
      for (const type of ['transitionrun', 'transitionend', 'transitioncancel'] as const) {
        document.addEventListener(type, (event) => {
          const node = event.target
          if (!(node instanceof Element) || !node.matches('.toast') || node.hasAttribute('data-leaving')) return
          const seen = events.get(node) ?? []
          seen.push(type + ' ' + event.propertyName)
          events.set(node, seen)
        }, true)
      }
    })
  })

  async function expectEntrance(toast: Locator, moves: boolean): Promise<void> {
    const evidence = () => toast.evaluate((node) => ({
      events: window.krToastTransitions?.get(node) ?? [],
      active: node.getAnimations().length,
      leaving: node.hasAttribute('data-leaving')
    }))
    const required = ['transitionrun opacity', 'transitionend opacity']
    if (moves) required.push('transitionrun transform', 'transitionend transform')
    await expect.poll(evidence, 'the entrance completes on the same message').toEqual({
      events: expect.arrayContaining(required), active: 0, leaving: false
    })
    const { events } = await evidence()
    expect(events.includes('transitionrun transform'), 'only a moving notice travels').toBe(moves)
  }

  for (const [name, reduced] of [
    ['without', false],
    ['with', true]
  ] as const) {
    for (const held of [false, true]) {
      const motion = reduced || held ? 'moves nothing' : 'comes up from below'
      test(`${motion} when it arrives${held ? ' above a control' : ''}, ${name} a request for less motion`, async ({ page }) => {
        await page.emulateMedia({ reducedMotion: reduced ? 'reduce' : 'no-preference' })
        await page.setViewportSize({ width: 390, height: 844 })
        // The default conversation has a tool button that can land under the
        // receipt as its path arrives. Give each case a known amount of room.
        await page.goto('/harness.html?surface=ios&tab=sessions')
        await page.waitForFunction(() => window.krTestHost !== undefined)
        await page.evaluate((id) => {
          window.krTestHost?.records.beginWith(id, 'message', 'Ready for the file.')
        }, SESSION)
        await page.getByRole('button', { name: /Session 1/ }).click()
        await page.getByRole('tab', { name: 'Chat' }).click()
        await expect(page.getByText('Ready for the file.', { exact: true }).first()).toBeVisible()
        await expect(page.locator('.m-tabbar')).toHaveCount(0)
        if (held) {
          // Keep a button in the receipt's path as the composer grows.
          await page.locator('.m-session > .m-composer').evaluate((composer) => {
            const button = document.createElement('button')
            button.textContent = 'More'
            button.style.cssText = 'position:absolute;left:40px;top:-58px;width:90px;height:48px'
            composer.style.position = 'relative'
            composer.append(button)
          })
        }
        const opened = page.waitForEvent('filechooser')
        await chooseFiles(page)
        await (await opened).setFiles({ name: 'notes.png', mimeType: 'image/png', buffer: Buffer.from('a picked file') })
        const toast = page.locator('.m-shell > .toast')
        await expect(toast).toContainText('notes.png')
        await expectEntrance(toast, !reduced && !held)
        await expect(page.getByTestId('attachment-paths')).toBeVisible()
        await fileMessageAtRest(page, 'attached')
        if (held) {
          await expect(toast).toHaveAttribute('data-compact', /row|title/)
          await expect(toast).toHaveAttribute('data-still', '')
        } else {
          await expect(toast).not.toHaveAttribute('data-held', '')
          await expect(toast).not.toHaveAttribute('data-still', '')
        }
        await expectNoticeRoom(page)
      })
    }

    // The same inside a sheet, where the message has rules of its own.
    test(`${reduced ? 'moves nothing' : 'comes up a short way'} when it arrives in a sheet, ${name} a request for less motion`, async ({
      page
    }) => {
      await page.emulateMedia({ reducedMotion: reduced ? 'reduce' : 'no-preference' })
      await page.setViewportSize({ width: 1280, height: 720 })
      await page.goto('/harness.html')
      await page.waitForSelector('.app-shell')
      await page.getByRole('button', { name: /^Account/ }).click()
      await expect(page.getByTestId('sheet')).toHaveAttribute('data-presentation', 'here', {
        timeout: PRESENTATION_DEADLINE
      })
      await page.evaluate((view) => {
        window.krTestHost?.setConfirmations(view)
      }, REQUEST)
      const toast = page.locator('.sheet .toast')
      await expect(toast).toContainText('needs your confirmation')
      await expectEntrance(toast, !reduced)
    })
  }
})

for (const surface of ['ios', 'android'] as const) {
  for (const text of TEXTS) {
    test(`keeps each word of Pair another computer whole at 320 points on ${surface} with ${text.name}`, async ({
      page,
      browserName
    }) => {
      await withSystemTextScale(page, text.scale)
      await page.setViewportSize({ width: 320, height: 568 })
      await page.goto(`/harness.html?surface=${surface}&tab=hosts&paired=studio`)
      const details = page.getByTestId('computer-details-toggle')
      const pair = page.getByTestId('pair-another')
      await expect(pair).toBeVisible()
      await expect(pair).toHaveText('Pair another computer')
      await expect(pair).toHaveAccessibleName('Pair another computer')
      await page.evaluate(() => document.fonts.ready)
      await details.press(browserName === 'webkit' && platform() === 'darwin' ? 'Alt+Tab' : 'Tab')
      await expect(pair).toBeFocused()
      await expect(pair).toHaveCSS('outline-style', 'solid')
      await expect(pair).toHaveCSS('outline-width', '2px')
      for (const action of [details, pair]) {
        const box = await action.boundingBox()
        expect(Math.min(box?.width ?? 0, box?.height ?? 0)).toBeGreaterThanOrEqual(TARGET[surface])
      }
      await pair.scrollIntoViewIfNeeded()
      await expect(pair).toBeInViewport({ ratio: 0.99 })
      await pair.click({ trial: true, timeout: PRESENTATION_DEADLINE })
      const size = await pair.evaluate((button) => parseFloat(getComputedStyle(button).fontSize))
      expect(size).toBeCloseTo(17 * text.scale, 1)
      expect(await overrunning(page, '.pl-pair')).toEqual([])
      const scale = text.scale === 1 ? 'default' : 'largest'
      await page.screenshot({ path: screenshotPath(`kr-pair-another-${surface}-${scale}-${browserName}`) })
      // Measure against the full row. The button's own padding can cause the split.
      expect(await brokenWords(page, '.pl-pair'), 'split words in Pair another computer').toEqual([])
      expect(await lineCount(page, '[data-testid="pair-another"]')).toBe(text.scale === 1 ? 1 : 3)
    })

    test(`returns keyboard focus to Pair another computer on ${surface} with ${text.name}`, async ({
      page,
      browserName
    }) => {
      await withSystemTextScale(page, text.scale)
      await page.setViewportSize({ width: 320, height: 568 })
      await page.goto(`/harness.html?surface=${surface}&tab=hosts&paired=studio`)
      const tab = browserName === 'webkit' && platform() === 'darwin' ? 'Alt+Tab' : 'Tab'
      const pair = page.getByTestId('pair-another')
      await expect(pair).toBeVisible()
      await expect(pair).not.toBeFocused()
      await page.getByTestId('computer-details-toggle').press(tab)
      await expect(pair).toBeFocused()
      await page.keyboard.press('Enter')
      const back = page.getByTestId('pairing-back')
      await expect(page.getByRole('heading', { name: 'Pair another computer' })).toBeVisible()
      await expect(page.getByTestId('code-input')).toHaveValue('')
      await expect(page.getByTestId('code-input')).not.toBeFocused()
      await expect(page.getByTestId('pair')).toBeDisabled()
      await page.getByRole('button', { name: 'Settings' }).press(tab)
      await expect(back).toBeFocused()
      await page.keyboard.press('Enter')
      await expect(back).toHaveCount(0)
      await expect(pair, 'focus after Back to computers').toBeFocused()
      await expect(pair).toBeInViewport()
      await expect(pair).toHaveCSS('outline-width', '2px')

      // The next Tab moves on. A separate visit leaves focus on the tab that opened the list.
      await page.keyboard.press(tab)
      const tabs = page.getByRole('navigation', { name: 'Sections' })
      await expect(tabs.getByRole('button', { name: /^Needs you/ })).toBeFocused()
      await page.keyboard.press('Enter')
      await expect(pair).toHaveCount(0)
      const computers = tabs.getByRole('button', { name: 'Computers' })
      await computers.press('Enter')
      await expect(pair).toBeVisible()
      await expect(computers).toBeFocused()
    })
  }
}
