/**
 * The pairing column of a phone, in both engines the page runs in, whole at the default text size
 * and at the largest: the scanner, the picker and the pasteboard each a finger tall, the value both
 * devices show wrapping between its groups and never running past the screen, and the words that
 * say a camera is not allowed or that a picture shows no code.
 *
 * The scripted host stands in for native code. It offers the sources the address asks for
 * (`scan=camera`, `scan=photo` or `scan=both`) and answers what a test tells it to, so what these
 * hold is what the page does with them. The native scanner and the system's picker are proved on the
 * phones themselves, in `scripts/e2e-pairing-device.sh`.
 */

import { expect, test, type Page } from './page-errors'

import { screenshotPath } from './evidence'
import { underPointer } from './hover'
import { brokenAddress, overrunning } from './layout'

/** The largest accessibility size's body text, 53 points, against 17 at the default setting. */
const LARGEST = 53 / 17

/** What a finger needs to hit, in points on iOS and density-independent pixels on Android. */
const TARGET = { ios: 44, android: 48 } as const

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

function shot(name: string): string {
  return screenshotPath(`kr-pairing-phone-${name}-${test.info().project.name}`)
}

for (const surface of ['ios', 'android'] as const) {
  for (const [size, ratio] of [
    ['the default text size', 1],
    ['the largest text size', LARGEST]
  ] as const) {
    const label = `${surface}-${ratio === 1 ? 'default' : 'largest'}`

    test.describe(`pairing on ${surface} at ${size}`, () => {
      test.beforeEach(async ({ page }) => {
        await withSystemTextScale(page, ratio)
        await page.setViewportSize({ width: 320, height: 720 })
        await page.goto(`/harness.html?surface=${surface}&tab=hosts&scan=both`)
        await expect(page.locator('.m-shell')).toBeVisible()
      })

      test('offers the scanner, the picker and the pasteboard, each a finger tall, and speaks of this phone', async ({
        page
      }) => {
        await expect(page.getByRole('heading', { name: 'Pair another computer' })).toBeVisible()
        for (const name of ['Scan code', 'Pair', 'Choose a photo', 'Paste code']) {
          const button = page.getByRole('button', { name, exact: true })
          await expect(button).toBeVisible()
          const box = await button.boundingBox()
          expect(box?.height ?? 0, `${name} is a finger tall`).toBeGreaterThanOrEqual(TARGET[surface] - 1)
        }
        await expect(
          page.getByText('On that computer, run kr pair in a new terminal window, outside any KalaReach session.')
        ).toBeVisible()
        // The address stands inside the quiet line's own paragraph, which says what it is.
        const guide = page.locator('p', { hasText: 'Not installed there yet? Its setup guide is at' })
        await expect(guide).toBeVisible()
        await expect(guide.getByTestId('setup-guide-address')).toHaveText('reach.kala.to/tester')
        await expect(page.getByTestId('device-name')).toContainText('This phone appears as')
        await page.locator('.pairing-column').screenshot({ path: shot(`entry-${label}`) })
        expect(await overrunning(page, '.pairing-column'), 'nothing runs past the screen').toEqual([])
      })

      test('breaks the setup guide address after its slash first, and never past the screen of a small phone', async ({
        page
      }) => {
        await page.setViewportSize({ width: 320, height: 568 })
        await expect(page.getByTestId('setup-guide-address')).toHaveCount(1)
        expect(await brokenAddress(page, '[data-testid="setup-guide-address"]')).toEqual([])
        expect(await overrunning(page, '.pairing-column'), 'nothing runs past the screen').toEqual([])
      })

      test('shows the value whole while the owner decides, and the words when a camera is not allowed', async ({
        page
      }) => {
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
        await expect(page.getByTestId('paste-failure')).toContainText(/camera/)
        const settings = await page.getByTestId('open-settings').boundingBox()
        expect(settings?.height ?? 0, 'Open Settings is a finger tall').toBeGreaterThanOrEqual(TARGET[surface] - 1)
        await page.locator('.pairing-column').screenshot({ path: shot(`denied-${label}`) })
        expect(await overrunning(page, '.pairing-column')).toEqual([])

        await page.evaluate(() => {
          window.krTestHost?.setPairing({
            state: {
              state: 'awaiting_approval',
              value: 'f3c1 46fd',
              expires_at_ms: Date.now() + 4 * 60_000,
              rights: ['session.view'],
              authority: 'view sessions',
              grant_expires_at_ms: null
            }
          })
        })
        await expect(page.getByRole('heading', { name: 'Type this value on your computer' })).toBeVisible()
        await expect(
          page.getByText(/If another phone is already paired, approve this phone there only if it shows the same value/)
        ).toBeVisible()
        // The value wraps between its groups, and each group stays whole.
        const groups = await page.locator('.verification-group').evaluateAll((all) =>
          all.map((each) => {
            const box = each.getBoundingClientRect()
            return { left: box.left, right: box.right, lines: each.getClientRects().length }
          })
        )
        expect(groups).toHaveLength(2)
        for (const group of groups) {
          expect(group.lines, 'a group is on one line').toBe(1)
          expect(group.right, 'a group is inside the screen').toBeLessThanOrEqual(320)
        }
        await page.locator('.pairing-column').screenshot({ path: shot(`value-${label}`) })
        expect(await overrunning(page, '.pairing-column')).toEqual([])
      })

      test('gives a Cancel that waits for a stop no hover of its own', async ({ page }) => {
        await page.evaluate(() => {
          window.krTestHost?.setPairing({
            invitation: {
              mode: 'direct',
              origin_host: null,
              names_another_origin: false,
              rights: ['session.view'],
              authority: 'view sessions',
              grant_expires_at_ms: null,
              expires_at_ms: Date.now() + 5 * 60_000
            }
          })
        })
        const cancel = page.getByTestId('cancel-invitation')
        await expect(cancel).toBeVisible()
        const enabled = await underPointer(page, cancel)
        expect(enabled.hovered, 'a Cancel that can be pressed answers a pointer').not.toBe(enabled.resting)

        // The host holds the stop's answer, so the control stays inert.
        await page.evaluate(() => {
          window.krTestHost?.holdStop()
        })
        await cancel.click()
        await expect(cancel).toHaveAttribute('aria-disabled', 'true')
        const inert = await underPointer(page, cancel)
        expect(inert.hovered, 'a Cancel that waits answers no pointer').toBe(inert.resting)
      })

      test('gives a Done that waits for a stop no hover of its own', async ({ page }) => {
        await page.evaluate(() => {
          window.krTestHost?.setPairing({
            state: {
              state: 'paired',
              host: { name: 'studio', owner: false, authority: 'view sessions', grant_expires_at_ms: null }
            }
          })
        })
        const done = page.getByTestId('pairing-done')
        await expect(done).toBeVisible()
        const enabled = await underPointer(page, done)
        expect(enabled.hovered, 'a Done that can be pressed answers a pointer').not.toBe(enabled.resting)

        await page.evaluate(() => {
          window.krTestHost?.holdStop()
        })
        await done.click()
        await expect(done).toHaveAttribute('aria-disabled', 'true')
        const inert = await underPointer(page, done)
        expect(inert.hovered, 'a Done that waits answers no pointer').toBe(inert.resting)
      })
    })
  }
}

// A pairing that the managed relay could not take says this phone's own wait once, then lists the
// paths the service named as text, each on its own line. In the narrowest column at the largest text
// size a path that is one long word breaks inside the column, and none of it is read as markup.
test('lists the paths of a pairing the managed relay could not take as text, inside the column, at the largest text size', async ({
  page
}) => {
  await withSystemTextScale(page, LARGEST)
  // As tall as the column is at this size, so that the picture shows the whole of it.
  await page.setViewportSize({ width: 320, height: 3600 })
  await page.goto('/harness.html?surface=ios&tab=hosts&scan=both')
  await expect(page.locator('.m-shell')).toBeVisible()
  const paths = [
    '<b>A direct connection</b> between the devices, which needs no managed relay.',
    `https://relay.example.org/${'a'.repeat(120)}`
  ]
  await page.evaluate((named) => {
    window.krTestHost?.setPairing({
      state: {
        state: 'ended',
        failure: { kind: 'relay_capacity', tries_left: null, retry_after_seconds: 90, alternatives: named },
        mode: 'code',
        service: null
      }
    })
  }, paths)
  await expect(page.getByTestId('failure-sentence')).toHaveText(
    "Pairing is busy right now. Try again in about 2 minutes, or put this phone on your computer's network."
  )
  const list = page.getByRole('list', { name: 'Until then:' })
  await expect(list.getByRole('listitem')).toHaveText(paths)
  await expect(list.locator('b, a')).toHaveCount(0)
  // The list is named by "Until then:", and the words are not also a paragraph of their own: a screen
  // reader that follows the tree says them once.
  const tree = await page.getByTestId('failure-alternatives').ariaSnapshot()
  expect(tree.match(/Until then:/g)).toHaveLength(1)
  await page.locator('.pairing-column').screenshot({ path: shot('relay-capacity-largest') })
  expect(await overrunning(page, '.pairing-column'), 'nothing runs past the screen').toEqual([])
})

// A code attempt that the managed relay could not take, after the host locked its invitation, says that
// the invitation can no longer be used and offers to start again; the code that was typed is gone from
// the field, so the spent code is not offered again.
test('says a spent invitation needs a new one, and lets the typed code go', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 })
  await page.goto('/harness.html?surface=ios&tab=hosts&scan=both')
  await expect(page.locator('.m-shell')).toBeVisible()
  const field = page.getByLabel('Pairing code')
  await field.fill('AbCd-EfG-H23')
  await expect(field).toHaveValue('AbCd-EfG-H23')
  await page.evaluate(() => {
    window.krTestHost?.setPairing({
      state: {
        state: 'ended',
        failure: { kind: 'relay_capacity', tries_left: null, retry_after_seconds: 90, invitation_spent: true },
        mode: 'code',
        service: null
      }
    })
  })
  await expect(page.getByTestId('failure-sentence')).toHaveText(
    "Pairing is busy right now. This code can no longer be used. Ask your computer for a new one in about 2 minutes, or put this phone on your computer's network and ask for one now."
  )
  const action = page.getByTestId('failure-action')
  await expect(action).toHaveText('Start again')
  await action.click()
  await expect(field).toHaveValue('')
})

// A request the host asks a phone to confirm keeps the words the whole width of the
// row at the default text size on a phone 390 points wide, and the buttons go under them: beside
// the words they took most of the row, and the title ran a word to a line.
for (const surface of ['ios', 'android'] as const) {
  for (const [ceremony, buttons] of [
    ['face_id', ['Confirm with Face ID', 'Not now']],
    ['none', ['Not now']]
  ] as const) {
    test(`gives the words of a request to confirm the row, with the buttons under them, on ${surface} with ${ceremony === 'none' ? 'no ceremony' : 'a ceremony'}`, async ({
      page
    }) => {
      await page.setViewportSize({ width: 390, height: 844 })
      await page.goto(`/harness.html?surface=${surface}&tab=attention`)
      await expect(page.locator('.m-shell')).toBeVisible()
      await page.evaluate((kind) => {
        window.krTestHost?.setConfirmations({
          ceremony: kind,
          requests: [
            {
              reference: 'request-1',
              host_name: 'studio',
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
      const row = page.getByTestId('confirmation-row')
      await expect(row).toBeVisible()
      for (const name of buttons) {
        await expect(row.getByRole('button', { name, exact: true })).toBeVisible()
      }
      const where = await row.evaluate((element) => {
        const words = element.querySelector('.spacer')?.getBoundingClientRect()
        const actions = element.querySelector('.confirmation-actions')?.getBoundingClientRect()
        const whole = element.getBoundingClientRect()
        if (words === undefined || actions === undefined) throw new Error('the row has no words or no buttons')
        return { row: whole.width, words: words.width, wordsBottom: words.bottom, actionsTop: actions.top }
      })
      expect(where.words, 'the words take most of the row').toBeGreaterThan(where.row * 0.8)
      expect(where.actionsTop, 'the buttons are under the words').toBeGreaterThanOrEqual(where.wordsBottom - 1)
      await page.screenshot({ path: shot(`confirmation-${surface}-${ceremony}`) })
      expect(await overrunning(page, '[data-testid="confirmations"]')).toEqual([])
    })
  }
}

// The words about the camera arrive in a region a screen reader watches. With nothing to say, the
// region takes no room and stays in the accessibility tree, so the first words that arrive are heard.
// The region is drawn with the choices of where a file comes from, in the sheet that the attach control opens.
for (const surface of ['ios', 'android'] as const) {
  test(`keeps the camera's status region in the accessibility tree while it is empty, on ${surface}`, async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 844 })
    await page.goto(`/harness.html?surface=${surface}&session=8a7b6c50-22bb-4c3d-8e4f-000000000101`)
    await page.getByRole('tab', { name: 'Conversation' }).click()
    await page.getByRole('button', { name: 'Attach a photo or file' }).click()
    const region = page.getByTestId('camera-notice')
    await expect(region).toBeEmpty()
    await expect(page.getByRole('status').and(region), 'the empty region is one a screen reader finds').toHaveCount(1)
    const box = await region.boundingBox()
    expect(box?.height ?? 0, 'the empty region takes no room').toBeLessThanOrEqual(2)
  })
}
