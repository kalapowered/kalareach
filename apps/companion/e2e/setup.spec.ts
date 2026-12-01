/**
 * The setup assistant in a real browser engine.
 *
 * What these cover that a component test cannot is everything that needs layout and a renderer:
 * the single path through the steps at a real window size and at a narrow one, the disclosure that
 * opens with a row transition, the colour modes, and the focus a sheet takes and gives back.
 *
 * Every screenshot goes under the test artefact directory and is named for the requirement row it evidences.
 */

import { platform } from 'node:os'

import { expect, test, type Locator, type Page } from '@playwright/test'

import { PRESENTATION_DEADLINE } from './bounds'
import { screenshotPath } from './evidence'
import { overrunning } from './layout'

/** The largest accessibility size's body text, 53 points, against 17 at the default setting. */
const LARGEST = 53 / 17

/** The windows the layout cases are held in: a desktop's and a phone's. */
const WINDOWS = [
  [1280, 720],
  [390, 844]
] as const

/** The text sizes they are held at. */
const TEXT_SIZES = [
  ['default', 1],
  ['largest', LARGEST]
] as const

/** Where a screenshot for the evidence goes. */
function shot(name: string): string {
  return screenshotPath(`kr-companion-${name}`)
}

/**
 * One screenshot of the whole step, as a person sees it.
 *
 * The window is made tall enough to hold the step rather than the page being stitched together,
 * because the controls are a floating bar over the content and a stitched capture would show it
 * somewhere it never is.
 */
async function capture(page: Page, name: string): Promise<void> {
  const size = page.viewportSize() ?? { width: 1280, height: 720 }
  const needed = await page.evaluate(() => document.documentElement.scrollHeight)
  await page.setViewportSize({ width: size.width, height: Math.min(4000, Math.max(size.height, needed + 40)) })
  await page.screenshot({ path: shot(name) })
  await page.setViewportSize(size)
}

/**
 * Where the harness bundle is served from.
 *
 * The suite's own server is the default. `KR_COMPANION_HARNESS_URL` points a run at a bundle
 * somewhere else, which is what a machine running two checkouts of this package at once needs:
 * the preview port is fixed, and a run that reused the other checkout's server would be testing
 * the other checkout's interface.
 *
 * Pick the port with the fetch standard's blocked list in front of you. A browser refuses to
 * navigate to one of those ports at all, and it refuses before anything reaches the server, so the
 * run looks like a server that is not answering while `curl` fetches the same address happily. The
 * engines do not block the same set: 4190 is on WebKit's list and not on Chromium's, which reads
 * as one engine being broken when it is the one following the standard.
 */
const HARNESS =
  (globalThis as { process?: { env?: Record<string, string | undefined> } }).process?.env
    ?.KR_COMPANION_HARNESS_URL ?? '/harness.html'

async function openSetup(page: Page): Promise<void> {
  await page.goto(HARNESS)
  await page.waitForSelector('.app-shell')
  await page.getByRole('button', { name: 'Set up this Mac' }).click()
  await page.getByTestId('setup').waitFor()
  await page.getByTestId('setup-identity').waitFor()
}

async function step(page: Page, name: string): Promise<void> {
  await page.getByTestId(`setup-step-${name}`).click()
  await page.getByTestId(`setup-panel-${name}`).waitFor()
}

/** What the sheet says while the file the dialog answers with, `notes.txt`, is held. */
const HELD_NOTES = 'File chosen: notes.txt. The next run reads it once.'

/** Opens the sheet that lists the checks, with its run button, from the capabilities step. */
async function openChecksSheet(page: Page): Promise<void> {
  await page.getByTestId('setup-run-checks').click()
  await expect(page.getByTestId('sheet')).toHaveAttribute('data-presentation', 'here', {
    timeout: PRESENTATION_DEADLINE
  })
}

/** Closes the sheet, leaves the setup view for another one and opens it again, at the capabilities step. */
async function leaveSetupAndReturn(page: Page): Promise<void> {
  await page.getByTestId('setup-checks-not-now').click()
  await expect(page.getByTestId('sheet')).toBeHidden({ timeout: PRESENTATION_DEADLINE })
  await page.getByRole('button', { name: 'Sessions' }).click()
  await page.getByRole('button', { name: 'Set up this Mac' }).click()
  await page.getByTestId('setup').waitFor()
  await step(page, 'capabilities')
}

test.describe('the first-start assistant', () => {
  test('checks the application identity before it guides a single permission', async ({ page }) => {
    await openSetup(page)
    const identity = page.getByTestId('setup-identity')
    await expect(identity.getByRole('heading', { name: 'to.kala.reach', exact: true })).toBeVisible()
    await expect(identity).toContainText('Stable identity')
    await expect(page.getByTestId('setup-ceiling-identity')).toContainText(
      'perform the operation the permission guards'
    )
    // The identity is the first step, and the flow starts on it.
    await expect(page.getByTestId('setup-step-identity')).toHaveAttribute('aria-current', 'step')
    await capture(page, 'setup-identity-03.28')
  })

  test('names the file the host starts as its worker, with who signed it', async ({ page }) => {
    await openSetup(page)
    const host = page.getByTestId('setup-helper')
    await expect(host.getByTestId('setup-helper-program')).toContainText('kr-worker')
    await expect(host.getByTestId('setup-helper-signature')).toContainText(
      'Developer ID Application: Kala (ABCDE12345)'
    )
    await expect(host.getByTestId('setup-helper-stable')).toHaveText('stable')
    await expect(host.getByTestId('setup-ceiling-helper')).toContainText('next time')
  })

  test('guides each macOS category separately, with the route and the ceiling', async ({
    page
  }) => {
    await openSetup(page)
    await step(page, 'permissions')
    for (const pane of ['accessibility', 'screen_recording', 'full_disk_access', 'automation']) {
      await expect(page.getByTestId(`setup-permission-${pane}`)).toBeVisible()
      await expect(page.getByTestId(`setup-route-${pane}`)).toContainText('System Settings')
      await expect(page.getByTestId(`setup-route-${pane}`)).toContainText(
        'this switch cannot be set from here'
      )
    }
    await expect(page.getByTestId('setup-caveat-full_disk_access')).toContainText(
      'does not stand in for the others'
    )
    await expect(page.getByTestId('setup-permission-microphone')).toContainText('for voice')
    await expect(page.getByTestId('setup-permission-remote_desktop')).toContainText(
      'System Settings → Privacy & Security → Remote Desktop'
    )
    await capture(page, 'setup-permissions-03.28')
  })

  test('shows a state per capability with what produced it', async ({ page }) => {
    await openSetup(page)
    await step(page, 'capabilities')
    await expect(page.getByTestId('setup-state-desktop.screen_capture')).toHaveText(
      'Permission required'
    )
    await expect(page.getByTestId('setup-state-desktop.application_launch')).toHaveText('Passed')
    await expect(page.getByTestId('setup-state-desktop.input_injection')).toHaveText('Not checked')
    await page.getByTestId('setup-evidence-toggle-desktop.screen_capture').click()
    const evidence = page
      .getByTestId('setup-capability-desktop.screen_capture')
      .locator('.setup-evidence')
    await expect(evidence).toHaveAttribute('data-open', 'true')
    // And while it was closed, nothing in it was in the accessibility tree.
    const hidden = page
      .getByTestId('setup-capability-desktop.accessibility')
      .locator('.setup-evidence')
    await expect(hidden).toHaveAttribute('aria-hidden', 'true')
    await expect(evidence).toContainText('a check run in this execution context')
    await expect(evidence).toContainText('/usr/sbin/screencapture')
    await expect(evidence).toContainText('the tool is replaced')
    // The disclosure is a transition, so the screenshot waits for it to settle rather than
    // catching it halfway and calling that the design.
    await expect
      .poll(async () => evidence.evaluate((node) => getComputedStyle(node).opacity), {
        timeout: PRESENTATION_DEADLINE
      })
      .toBe('1')
    await capture(page, 'setup-capabilities-03.29')
  })

  // KR-REQ-11.17: a retained result is never listed without the time its check ran, on a permission
  // card and on the last step, and an answer no check produced is listed without one.
  test('dates each retained result beside its state on the permission cards and the last step', async ({
    page
  }) => {
    const dated = /^Checked at (\d{1,2} \w{3} )?\d\d:\d\d$/
    await openSetup(page)
    await step(page, 'permissions')
    const refused = page.getByTestId('setup-permission-accessibility')
    await expect(refused.getByTestId('setup-checked-desktop.accessibility')).toHaveText(dated)
    await expect(page.getByTestId('setup-checked-desktop.input_injection')).toHaveCount(0)
    await capture(page, 'setup-permissions-dated-11.17')
    await step(page, 'ready')
    const summary = page.getByTestId('setup-summary')
    await expect(summary.getByTestId('setup-checked-desktop.application_launch')).toHaveText(dated)
    await expect(summary.getByTestId('setup-checked-desktop.screen_capture')).toHaveText(dated)
    await expect(summary.getByTestId('setup-checked-desktop.input_injection')).toHaveCount(0)
    await capture(page, 'setup-ready-dated-11.17')
  })

  test('never reports a grant the host cannot see', async ({ page }) => {
    await openSetup(page)
    const tally = page.getByTestId('setup-tally')
    await expect(tally).toContainText('3 of 6 ready or passed')
    await expect(tally).toContainText('1 not checked')
    // Granting one does not move any of the others.
    await page.evaluate(() => {
      window.krTestHost?.grantPermission('desktop.screen_capture')
    })
    await step(page, 'capabilities')
    await page.getByTestId('setup-recheck').click()
    await expect(page.getByTestId('setup-state-desktop.screen_capture')).toHaveText('Passed')
    await expect(page.getByTestId('setup-state-desktop.accessibility')).toHaveText(
      'Permission required'
    )
    await expect(page.getByTestId('setup-state-desktop.input_injection')).toHaveText('Not checked')
  })

  test('declares what each check does, and gives the focus back when the sheet closes', async ({
    page
  }) => {
    await openSetup(page)
    await step(page, 'permissions')
    const opener = page.getByTestId('setup-explain-checks')
    // Opened from the keyboard, because that is the path where giving the focus back matters and
    // because one of these engines deliberately does not focus a button that was clicked.
    await opener.focus()
    await page.keyboard.press('Enter')
    const sheet = page.getByTestId('sheet')
    // Arrived, rather than merely present. The engine calls the surface visible from the instant it
    // mounts, while it is still the whole of its own height below the fold, so everything below
    // would otherwise be read off a surface that is still travelling — including the picture.
    await expect(sheet).toHaveAttribute('data-presentation', 'here', {
      timeout: PRESENTATION_DEADLINE
    })
    await expect(page.getByTestId('setup-effects')).toContainText('removes it before answering')
    await expect(page.getByTestId('setup-effects')).toContainText(
      'only inside a test context of its own'
    )
    await expect(sheet).toHaveAttribute('aria-modal', 'true')
    // The focus is inside the sheet while it is open. The surface takes it once it is on the
    // screen, which is a moment of the application's choosing, so this asks until it is true.
    await expect
      .poll(async () => sheet.evaluate((node) => node.contains(document.activeElement)))
      .toBe(true)
    await capture(page, 'setup-effects-03.30')

    await page.keyboard.press('Escape')
    // Escape is taken at once and the surface then leaves over as many frames as the machine gives
    // it, so both of these wait for the state that follows rather than for a length of time. A run
    // that reaches the deadline prints the sheet it is still looking at, and its `data-open` and
    // `data-presentation` say whether the dismissal was taken and the surface merely had not
    // finished leaving.
    await expect(sheet).toBeHidden({ timeout: PRESENTATION_DEADLINE })
    await expect(opener).toBeFocused({ timeout: PRESENTATION_DEADLINE })
  })

  test('asks for no account anywhere on the path', async ({ page }) => {
    await openSetup(page)
    for (const name of ['permissions', 'capabilities', 'host', 'ready']) {
      await step(page, name)
      const text = (await page.getByTestId(`setup-panel-${name}`).textContent()) ?? ''
      expect(text).not.toMatch(/sign in|sign up|create an account|card|subscription/i)
    }
    await expect(page.getByTestId('setup-panel-ready')).toContainText(
      'no Cloudflare, Stripe, Firebase or Apple developer account'
    )
    await capture(page, 'setup-accounts-26.42')
  })

  test('offers the two hosts, the shell startup entry and the terminal profile separately, all off', async ({
    page
  }) => {
    await openSetup(page)
    await step(page, 'host')
    for (const id of ['gui_host', 'headless_host', 'shell_startup', 'terminal_profile']) {
      const card = page.getByTestId(`setup-install-${id}`)
      await expect(card.getByRole('switch')).toHaveAttribute('aria-checked', 'false')
    }
    await expect(page.getByTestId('setup-sleep-now')).toContainText('It is off.')
    await expect(page.getByTestId('setup-sleep-off')).toContainText('set now')
    await expect(page.getByTestId('setup-sleep')).toContainText(
      'Setting up KalaReach does not change it'
    )
    await expect(page.getByTestId('setup-model-size')).toContainText('1.6 GB')
    await expect(page.getByTestId('setup-model')).toContainText('Nothing is fetched until you ask')
    await capture(page, 'setup-host-03.28')
  })

  // KR-REQ-22.01, KR-REQ-13.19: the session descriptions card names each control, and a person on
  // the keyboard stays on the control they are on: while the host answers a press, while the card
  // follows a fetch that is running, and when the fetch's button changes what it does.
  test('names the descriptions card’s controls and keeps focus where the person is while the host answers', async ({
    page
  }) => {
    await openSetup(page)
    await step(page, 'host')
    const card = page.getByTestId('setup-model')
    const enable = card.getByRole('switch', { name: 'Describe my sessions' })
    await expect(enable).toBeVisible()
    await expect(card.getByRole('switch', { name: 'Keep going on battery power' })).toBeVisible()

    // The host's answers are held, as a slow host's are, and counted by the page's own reads.
    type Held = { readonly count: number; release(): void }
    const held = (): Promise<number> =>
      page.evaluate(() => (window as unknown as { held?: Held }).held?.count ?? 0)
    const hold = (): Promise<void> =>
      page.evaluate(() => {
        ;(window as unknown as { held?: Held }).held = window.krTestHost?.hold('descriptionSetup')
      })
    const release = (): Promise<void> =>
      page.evaluate(() => {
        ;(window as unknown as { held?: Held }).held?.release()
      })

    // A switch pressed from the keyboard is still the focused control while the host has not yet
    // answered the read that follows the change, and after it has.
    await enable.focus()
    await hold()
    await page.keyboard.press('Space')
    await expect.poll(held).toBeGreaterThan(0)
    await expect(enable).toBeFocused()
    await expect(enable).toBeEnabled()
    await expect(enable).not.toHaveAttribute('aria-disabled', 'true')
    await release()
    await expect(enable).toHaveAttribute('aria-checked', 'true')
    await expect(enable).toBeFocused()

    // The fetch's one button becomes the one that stops it, with the person still on it.
    const fetch = card.getByTestId('setup-model-download')
    await fetch.focus()
    await page.keyboard.press('Enter')
    await expect(card.getByRole('progressbar', { name: 'Download progress' })).toBeVisible()
    const cancel = card.getByRole('button', { name: 'Cancel the download' })
    await expect(cancel).toBeFocused()

    // While the card follows the fetch, each read of its progress leaves the button usable.
    await hold()
    await expect.poll(held).toBeGreaterThan(0)
    await expect(cancel).toBeEnabled()
    await expect(cancel).not.toHaveAttribute('aria-disabled', 'true')
    await expect(cancel).toBeFocused()
    await release()

    await page.keyboard.press('Enter')
    await expect(card.getByRole('button', { name: 'Download it' })).toBeFocused()
  })

  // KR-REQ-13.19: where an answer removes the control a person is on, focus goes to a control the
  // card still has, and not to the page: a fetch that ends, a read that fails, and a retry that
  // succeeds.
  test('moves focus to a control the descriptions card still has when an answer removes the one the person is on', async ({
    page
  }) => {
    await openSetup(page)
    await step(page, 'host')
    const card = page.getByTestId('setup-model')
    const enable = card.getByRole('switch', { name: 'Describe my sessions' })

    // A fetch that ends while the person is on the button that stops it.
    await card.getByTestId('setup-model-download').focus()
    await page.keyboard.press('Enter')
    const cancel = card.getByRole('button', { name: 'Cancel the download' })
    await expect(cancel).toBeFocused()

    // A read that fails while the fetch runs removes nothing: the person is still on the control
    // that stops it, and still is once the host answers again.
    await page.evaluate(() => {
      window.krTestHost?.setConnected(false)
    })
    await expect(card.getByTestId('setup-model-lost')).toBeVisible()
    await expect(cancel).toBeFocused()
    await page.evaluate(() => {
      window.krTestHost?.setConnected(true)
    })
    await expect(card.getByTestId('setup-model-lost')).toHaveCount(0)
    await expect(cancel).toBeFocused()

    await page.evaluate(() => {
      window.krTestHost?.changeDescriptionSetup({
        download: 'verified',
        can_cancel: false,
        fetched_bytes: '1561318368'
      })
    })
    await expect(cancel).toHaveCount(0)
    await expect(enable).toBeFocused()

    // A read that fails while the person is on a switch they pressed.
    await page.evaluate(() => {
      window.krTestHost?.setConnected(false)
    })
    await page.keyboard.press('Space')
    const again = card.getByRole('button', { name: 'Ask again' })
    await expect(again).toBeFocused()

    // A retry that succeeds, pressed with the pointer on the button that already has focus: the
    // press moves no focus, and the repair still knows where the person is.
    await page.evaluate(() => {
      window.krTestHost?.setConnected(true)
    })
    await again.click()
    await expect(again).toHaveCount(0)
    await expect(enable).toBeFocused()

    // A retry from the keyboard that finds the host offers nothing: the card has no control left,
    // and focus goes to the card's heading, not to the page.
    await page.evaluate(() => {
      window.krTestHost?.setConnected(false)
    })
    await page.keyboard.press('Space')
    await expect(again).toBeFocused()
    await page.evaluate(() => {
      window.krTestHost?.setConnected(true)
      window.krTestHost?.changeDescriptionSetup({
        offered: false,
        unavailable: 'this processor lacks AVX2 and BMI2'
      })
    })
    await page.keyboard.press('Enter')
    await expect(card.getByTestId('setup-model-unavailable')).toBeVisible()
    await expect(card.getByRole('heading', { name: 'Session descriptions' })).toBeFocused()
  })

  // KR-REQ-13.19: a switch is drawn smaller than a finger, and a press anywhere across a target of
  // the platform's size around it still lands on it, at the desktop's token and at 44 and 48 px.
  test('takes a press across the full target around each switch', async ({ page }) => {
    await openSetup(page)
    await step(page, 'host')
    const switches = page.getByRole('switch')
    await expect(switches.first()).toBeVisible()
    const shortOf = (size: number): Promise<string[]> =>
      switches.evaluateAll((controls, target) => {
        const short: string[] = []
        for (const control of controls) {
          control.scrollIntoView({ block: 'center', inline: 'center' })
          const box = control.getBoundingClientRect()
          const x = box.left + box.width / 2
          const y = box.top + box.height / 2
          const edge = target / 2 - 0.5
          const points: readonly (readonly [number, number, string])[] = [
            [x, y - edge, 'top'],
            [x, y + edge, 'bottom'],
            [x - edge, y, 'left'],
            [x + edge, y, 'right']
          ]
          for (const [px, py, side] of points) {
            const hit = document.elementFromPoint(px, py)
            if (!hit || !control.contains(hit)) {
              short.push(`${control.getAttribute('aria-label') ?? ''} at its ${side} edge`)
            }
          }
        }
        return short
      }, size)
    const own = await page.evaluate(() =>
      parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--target'))
    )
    expect.soft(await shortOf(own), `the switches at ${own} px`).toEqual([])
    for (const target of [44, 48]) {
      await page.evaluate((size) => {
        document.documentElement.style.setProperty('--target', `${size}px`)
      }, target)
      expect.soft(await shortOf(target), `the switches at ${target} px`).toEqual([])
    }
  })

  test('keeps the path readable on a narrow window', async ({ page }) => {
    await openSetup(page)
    await step(page, 'permissions')
    await page.setViewportSize({ width: 390, height: 900 })
    const card = page.getByTestId('setup-permission-accessibility')
    await expect(card).toBeVisible()
    const overflow = await page.evaluate(
      () => document.documentElement.scrollWidth - document.documentElement.clientWidth
    )
    expect(overflow).toBeLessThanOrEqual(1)
    // Every control is still a target in both directions. The bound is the token's own 36px, read
    // back with a fraction of a pixel of slack because one of these engines reports a 36px minimum
    // as 35.9999 after its own rounding.
    for (const button of await page.getByTestId('setup-open-accessibility').all()) {
      const box = await button.boundingBox()
      expect(box?.height ?? 0).toBeGreaterThan(35.9)
      expect(box?.width ?? 0).toBeGreaterThan(35.9)
    }
    await capture(page, 'setup-narrow-03.28')
  })

  // KR-REQ-03.29: the checks are asked for from the sheet that lists what each one does and from
  // nowhere else, and the card says where they stand until the host says the run ended.
  test('asks for the checks only from the sheet that lists them, and shows the run until it ends', async ({
    page
  }) => {
    await openSetup(page)
    await step(page, 'capabilities')
    const state = page.getByTestId('setup-checks-state')
    await expect(state).toHaveAttribute('data-state', 'current')
    const runs = (): Promise<number> =>
      page.evaluate(() => window.krTestHost?.checkRuns.length ?? -1)

    // The card's control opens the list and starts nothing.
    const opener = page.getByTestId('setup-run-checks')
    await opener.click()
    const sheet = page.getByTestId('sheet')
    await expect(sheet).toHaveAttribute('data-presentation', 'here', {
      timeout: PRESENTATION_DEADLINE
    })
    expect(await runs()).toBe(0)
    await page.getByTestId('setup-checks-not-now').click()
    await expect(sheet).toBeHidden({ timeout: PRESENTATION_DEADLINE })
    expect(await runs()).toBe(0)

    // The run starts from the sheet's own button, and the card behind it says it is running. From
    // the keyboard, because that is the path where the focus has to come back, and because one of
    // these engines deliberately does not focus a button that was clicked.
    await opener.focus()
    await page.keyboard.press('Enter')
    await expect(sheet).toHaveAttribute('data-presentation', 'here', {
      timeout: PRESENTATION_DEADLINE
    })
    await page.getByTestId('setup-checks-run').focus()
    await page.keyboard.press('Enter')
    await expect(state).toHaveAttribute('data-state', 'running')
    expect(await runs()).toBe(1)
    // The list leaves and the focus goes back to the control that opened it, which is still there
    // to be reached from the keyboard; asking again from the list is what is not offered.
    await expect(sheet).toBeHidden({ timeout: PRESENTATION_DEADLINE })
    await expect(opener).toBeFocused({ timeout: PRESENTATION_DEADLINE })
    await page.keyboard.press('Enter')
    await expect(sheet).toHaveAttribute('data-presentation', 'here', {
      timeout: PRESENTATION_DEADLINE
    })
    await expect(page.getByTestId('setup-checks-run')).toBeDisabled()
    expect(await runs()).toBe(1)
    await page.getByTestId('setup-checks-not-now').click()
    await expect(sheet).toBeHidden({ timeout: PRESENTATION_DEADLINE })

    // The host ends the run, and the page finds out by asking, not by being told.
    await page.evaluate(() => {
      window.krTestHost?.setChecks({ state: 'current', finished_at_ms: String(Date.now()) })
    })
    await expect(state).toHaveAttribute('data-state', 'current', {
      timeout: PRESENTATION_DEADLINE
    })
    await expect(opener).toBeEnabled()
  })

  // KR-REQ-03.29 and KR-REQ-03.02: the read check reads a file the person chose in the platform's
  // file dialog. The sheet offers the dialog and shows the file's name and no path, a dialog closed
  // with no choice changes nothing, and the run that reads the file uses the choice up.
  test('offers the file dialog for the read check, and one run uses the choice up', async ({
    page
  }) => {
    await openSetup(page)
    await step(page, 'capabilities')
    const sheet = page.getByTestId('sheet')
    const line = page.getByTestId('setup-checks-file')
    const none = 'No file chosen. The read check will read nothing and say so.'
    const files = (): Promise<(string | null)[]> =>
      page.evaluate(() => [...(window.krTestHost?.checkFiles ?? [])])
    const answer = (name: string | null): Promise<void> =>
      page.evaluate((chosen) => {
        window.krTestHost?.answerFileDialog(chosen)
      }, name)

    await page.getByTestId('setup-run-checks').click()
    await expect(sheet).toHaveAttribute('data-presentation', 'here', {
      timeout: PRESENTATION_DEADLINE
    })
    await expect(line).toHaveText(none)

    // A dialog closed with no choice leaves the sheet as it was.
    await answer(null)
    await page.getByTestId('setup-checks-choose').click()
    await expect(line).toHaveText(none)

    // A file is shown by its name, and a later dialog closed with no choice leaves it chosen.
    await answer('notes.txt')
    await page.getByTestId('setup-checks-choose').click()
    await expect(line).toHaveText('File chosen: notes.txt. The next run reads it once.')
    await answer(null)
    await page.getByTestId('setup-checks-choose').click()
    await expect(line).toHaveText('File chosen: notes.txt. The next run reads it once.')

    // The run reads the chosen file.
    await page.getByTestId('setup-checks-run').click()
    await expect.poll(files).toEqual(['notes.txt'])
    await expect(sheet).toBeHidden({ timeout: PRESENTATION_DEADLINE })
    await page.evaluate(() => {
      window.krTestHost?.setChecks({ state: 'current', finished_at_ms: String(Date.now()) })
    })
    await expect(page.getByTestId('setup-checks-state')).toHaveAttribute('data-state', 'current', {
      timeout: PRESENTATION_DEADLINE
    })

    // The choice was used up: the next run is sent no file until one is chosen again.
    await page.getByTestId('setup-run-checks').click()
    await expect(sheet).toHaveAttribute('data-presentation', 'here', {
      timeout: PRESENTATION_DEADLINE
    })
    await expect(line).toHaveText(none)
    await page.getByTestId('setup-checks-run').click()
    await expect.poll(files).toEqual(['notes.txt', null])
  })

  // KR-REQ-03.29: what the sheet says of the chosen file is what the application holds, so the
  // page never says no file is chosen while one is held. The application holds the choice, not the
  // page, so it outlasts the page's own state: the setup view is left and opened again.
  test('names the chosen file again when the setup view is opened again', async ({ page }) => {
    await openSetup(page)
    await step(page, 'capabilities')
    const line = page.getByTestId('setup-checks-file')
    await openChecksSheet(page)
    await page.getByTestId('setup-checks-choose').click()
    await expect(line).toHaveText(HELD_NOTES)

    await leaveSetupAndReturn(page)
    await openChecksSheet(page)
    await expect(line).toHaveText(HELD_NOTES)
    // The line changes while the person is at the button, so it is announced.
    await expect(line).toHaveAttribute('aria-live', 'polite')
  })

  test('keeps the chosen file named when the dialog is closed with no choice, and when the view is opened again', async ({
    page
  }) => {
    await openSetup(page)
    await step(page, 'capabilities')
    const line = page.getByTestId('setup-checks-file')
    await openChecksSheet(page)
    await page.getByTestId('setup-checks-choose').click()
    await expect(line).toHaveText(HELD_NOTES)
    await page.evaluate(() => {
      window.krTestHost?.answerFileDialog(null)
    })
    await page.getByTestId('setup-checks-choose').click()
    await expect(line).toHaveText(HELD_NOTES)

    await leaveSetupAndReturn(page)
    await openChecksSheet(page)
    await expect(line).toHaveText(HELD_NOTES)
  })

  // A request the application refuses before it takes the choice leaves the choice held, and the
  // sheet says so: the page cleared its own record at the press, and that made the line false.
  test('keeps the chosen file named when the request is refused before it takes the file', async ({
    page
  }) => {
    await openSetup(page)
    await step(page, 'capabilities')
    const line = page.getByTestId('setup-checks-file')
    await openChecksSheet(page)
    await page.getByTestId('setup-checks-choose').click()
    await expect(line).toHaveText(HELD_NOTES)

    // The device is paired with another host after the choice: the application refuses the checks
    // for a host that is not this computer, before it takes the file.
    await page.evaluate(() => {
      window.krTestHost?.reachAsPairedDevice()
    })
    await page.getByTestId('setup-checks-run').click()
    await expect(page.locator('.toast')).toContainText('paired device')
    await openChecksSheet(page)
    await expect(line).toHaveText(HELD_NOTES)
  })

  // KR-REQ-03.29: at the largest text size, on a wide window and on a narrow one, the controls that
  // run the checks, what the page says about them and the sheet that lists them stay inside the
  // window, and every control is still a target of the token's size.
  for (const [width, height] of [
    [1280, 720],
    [390, 844]
  ] as const) {
    for (const [size, ratio] of [
      ['default', 1],
      ['largest', LARGEST]
    ] as const) {
      test(`keeps the checks card and its sheet inside the window at the ${size} text size, ${width} wide`, async ({
        page
      }) => {
        await openSetup(page)
        await step(page, 'capabilities')
        await page.setViewportSize({ width, height })
        await page.evaluate((value) => {
          document.documentElement.style.setProperty('--text-scale', String(value))
        }, ratio)
        expect(
          await page.evaluate(() => parseFloat(getComputedStyle(document.documentElement).fontSize))
        ).toBeCloseTo(16 * ratio, 1)

        // The run that found nothing says the most: a line and a banner with the longest reason.
        await page.evaluate(() => {
          window.krTestHost?.setChecks({ state: 'failed', failure: 'no_session' })
        })
        await page.getByTestId('setup-recheck').click()
        await expect(page.getByTestId('setup-checks-state')).toHaveAttribute('data-state', 'failed')
        // The banner's words are also in the region the page keeps for a screen reader, so the
        // banner is asked for by its own box.
        const banner = page.locator('.banner').getByText('The checks did not run')
        await expect(banner).toBeVisible()

        // What this change put on the page ends inside the window. The step list above it scrolls
        // on its own and is not the checks'.
        const inside = async (name: string, target: Locator, fixed = false): Promise<void> => {
          const box = await target.boundingBox()
          expect(box, `${name} is on the page`).not.toBeNull()
          // Read from the page's own left edge, wherever a press has scrolled it to, except for a
          // surface the window itself holds.
          const scrolled = fixed ? 0 : await page.evaluate(() => window.scrollX)
          const left = (box?.x ?? 0) + scrolled
          expect(left, `${name} left edge`).toBeGreaterThanOrEqual(-1)
          expect(left + (box?.width ?? 0), `${name} right edge`).toBeLessThanOrEqual(width + 1)
        }
        const footer = page.getByTestId('setup-run-checks').locator('xpath=..')
        await inside('the card footer', footer)
        await inside('the line that says where the checks stand', page.getByTestId('setup-checks-state'))
        await inside('the banner', banner)
        const footerBox = await footer.boundingBox()
        for (const control of ['setup-recheck', 'setup-run-checks']) {
          const box = await page.getByTestId(control).boundingBox()
          expect(box?.height ?? 0, `${control} height`).toBeGreaterThan(35.9)
          expect(box?.x ?? -1, `${control} left edge`).toBeGreaterThanOrEqual((footerBox?.x ?? 0) - 1)
          expect((box?.x ?? 0) + (box?.width ?? 0), `${control} right edge`).toBeLessThanOrEqual(
            (footerBox?.x ?? 0) + (footerBox?.width ?? 0) + 1
          )
        }
        await capture(page, `setup-checks-failed-${size}-${width}-03.29`)

        await page.getByTestId('setup-run-checks').click()
        const sheet = page.getByTestId('sheet')
        await expect(sheet).toHaveAttribute('data-presentation', 'here', {
          timeout: PRESENTATION_DEADLINE
        })
        // The two buttons that decide are on the screen without scrolling, and the sheet is not
        // wider than the window.
        await expect(page.getByTestId('setup-checks-run')).toBeInViewport()
        await expect(page.getByTestId('setup-checks-not-now')).toBeInViewport()
        await inside('the sheet', sheet, true)
        for (const control of ['setup-checks-run', 'setup-checks-not-now']) {
          const box = await page.getByTestId(control).boundingBox()
          expect(box?.height ?? 0, `${control} height`).toBeGreaterThan(35.9)
          await inside(control, page.getByTestId(control), true)
        }
        await capture(page, `setup-checks-sheet-${size}-${width}-03.29`)
      })
    }
  }

  /**
   * Puts the window and the text size where a layout case holds a surface, in the face the Linux
   * runner draws with. DejaVu Sans, which the runner draws the page in, sets the same text about a
   * tenth wider than a Mac's face does, and a label that fits in the Mac's face is cut off in it.
   * Verdana is as wide and every Mac has it, with DejaVu Sans after it for the machine that has
   * none, so the case measures the runner's widths wherever it runs.
   */
  async function sizeTo(page: Page, width: number, height: number, ratio: number): Promise<void> {
    await page.addStyleTag({
      content: ':root { --font-ui: Verdana, "DejaVu Sans", sans-serif !important; }'
    })
    await page.setViewportSize({ width, height })
    await page.evaluate((value) => {
      document.documentElement.style.setProperty('--text-scale', String(value))
    }, ratio)
    expect(
      await page.evaluate(() => parseFloat(getComputedStyle(document.documentElement).fontSize))
    ).toBeCloseTo(16 * ratio, 1)
  }

  /**
   * A card's footer and every control in it lie inside the window, the card does not draw anything
   * past its edge, every control is a target of the token's size with its label inside it, and on a
   * narrow window each control is as wide as the footer's room, so that a long label wraps in its
   * button instead of being cut off at the card's edge.
   */
  async function footerHolds(
    page: Page,
    name: string,
    card: Locator,
    footer: Locator,
    width: number
  ): Promise<void> {
    const box = await footer.boundingBox()
    expect(box, `${name} footer is on the page`).not.toBeNull()
    const scrolled = await page.evaluate(() => window.scrollX)
    const left = (box?.x ?? 0) + scrolled
    expect(left, `${name} footer left edge`).toBeGreaterThanOrEqual(-1)
    expect(left + (box?.width ?? 0), `${name} footer right edge`).toBeLessThanOrEqual(width + 1)
    const room = await footer.evaluate((node) => {
      const style = getComputedStyle(node)
      return node.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight)
    })
    const controls = await footer.getByRole('button').all()
    expect(controls.length, `${name} footer has a control`).toBeGreaterThan(0)
    for (const control of controls) {
      const at = await control.boundingBox()
      const label = ((await control.textContent()) ?? '').trim()
      expect(at?.height ?? 0, `${name}: ${label} height`).toBeGreaterThan(35.9)
      expect(at?.x ?? -1, `${name}: ${label} left edge`).toBeGreaterThanOrEqual((box?.x ?? 0) - 1)
      expect((at?.x ?? 0) + (at?.width ?? 0), `${name}: ${label} right edge`).toBeLessThanOrEqual(
        (box?.x ?? 0) + (box?.width ?? 0) + 1
      )
      expect(
        await control.evaluate((node) => node.scrollWidth - node.clientWidth),
        `${name}: ${label} label past its button`
      ).toBeLessThanOrEqual(1)
      if (width < 640) {
        expect(at?.width ?? 0, `${name}: ${label} width against the footer's room`).toBeGreaterThan(
          room - 2
        )
      }
    }
    // Measured from the page's left edge, wherever a press has scrolled it to.
    await page.evaluate(() => {
      window.scrollTo(0, window.scrollY)
    })
    const id = await card.getAttribute('data-testid')
    expect(
      await overrunning(page, `[data-testid="${id ?? ''}"] > footer`),
      `${name} footer draws past its edge`
    ).toEqual([])
  }

  /** Opens the evidence of every capability on the capabilities step and waits for it to draw. */
  async function openEveryEvidence(page: Page): Promise<void> {
    for (const toggle of await page.locator('[data-testid^="setup-evidence-toggle-"]').all()) {
      await toggle.click()
    }
    await expect(page.locator('.setup-evidence[data-open="true"]').last()).toBeVisible()
    await expect
      .poll(
        async () =>
          page
            .locator('.setup-evidence[data-open="true"]')
            .last()
            .evaluate((node) => getComputedStyle(node).opacity),
        { timeout: PRESENTATION_DEADLINE }
      )
      .toBe('1')
  }

  /**
   * The words of the text directly inside each element that `selector` finds that are drawn across
   * two lines. A word is a run of letters, so a break at a hyphen or a slash is a break between
   * words and not a broken one.
   */
  function brokenWords(page: Page, selector: string): Promise<string[]> {
    return page.evaluate((found) => {
      const broken: string[] = []
      for (const element of document.querySelectorAll(found)) {
        if (element.getBoundingClientRect().width === 0) continue
        for (const text of Array.from(element.childNodes)) {
          if (!(text instanceof Text)) continue
          for (const word of text.data.matchAll(/\p{L}+/gu)) {
            const start = word.index ?? 0
            const range = document.createRange()
            range.setStart(text, start)
            range.setEnd(text, start + word[0].length)
            const boxes = Array.from(range.getClientRects()).filter((box) => box.width > 0)
            if (boxes.length === 0) continue
            const top = Math.min(...boxes.map((box) => box.top))
            const line = Math.min(...boxes.map((box) => box.height))
            if (boxes.some((box) => box.top - top > line / 2)) broken.push(word[0])
          }
        }
      }
      return broken
    }, selector)
  }

  // KR-REQ-03.28: the permission cards' footers say where the switch is and open its pane, and at
  // the largest text size, on a wide window and a narrow one, in the runner's face, the footer and
  // its controls stay inside the card and the window.
  for (const [width, height] of WINDOWS) {
    for (const [size, ratio] of TEXT_SIZES) {
      test(`keeps each permission card's footer inside the window at the ${size} text size, ${width} wide`, async ({
        page
      }) => {
        await openSetup(page)
        await step(page, 'permissions')
        await sizeTo(page, width, height, ratio)
        const opens = page.locator('[data-testid^="setup-open-"]')
        const count = await opens.count()
        expect(count, 'the permission cards that open a pane').toBeGreaterThanOrEqual(4)
        for (let each = 0; each < count; each += 1) {
          const open = opens.nth(each)
          const pane = ((await open.getAttribute('data-testid')) ?? '').replace('setup-open-', '')
          const card = page.getByTestId(`setup-permission-${pane}`)
          await footerHolds(page, `the ${pane} card`, card, open.locator('xpath=..'), width)
        }
        await capture(page, `setup-permissions-footers-${size}-${width}-03.28`)
      })
    }
  }

  // KR-REQ-22.01: the descriptions card's footer holds one control whichever way the fetch stands
  // (the fetch's, or the one that asks the host again, or the fetch's while the host does not
  // answer), and each of them stays inside the card and the window at the largest text size, on a
  // wide window and a narrow one, in the runner's face.
  for (const [width, height] of WINDOWS) {
    for (const [size, ratio] of TEXT_SIZES) {
      test(`keeps the descriptions card's footer inside the window at the ${size} text size, ${width} wide`, async ({
        page
      }) => {
        await openSetup(page)
        await step(page, 'host')
        await sizeTo(page, width, height, ratio)
        const card = page.getByTestId('setup-model')
        const footer = card.locator('footer')
        const battery = card.getByRole('switch', { name: 'Keep going on battery power' })

        // Before the fetch: the control that starts it.
        await expect(card.getByTestId('setup-model-download')).toHaveText('Download it')
        await footerHolds(page, 'the card before a fetch', card, footer, width)

        // After one that failed: the longest words the control that starts it has.
        await page.evaluate(() => {
          window.krTestHost?.changeDescriptionSetup({
            download: 'failed',
            failure: 'The connection was cut before the files were whole.'
          })
        })
        await battery.click()
        await expect(card.getByTestId('setup-model-download')).toHaveText('Try the download again')
        await footerHolds(page, 'the card after a failed fetch', card, footer, width)

        // While one runs: the control that stops it.
        await card.getByTestId('setup-model-download').click()
        await expect(card.getByTestId('setup-model-cancel')).toHaveText('Cancel the download')
        await footerHolds(page, 'the card during a fetch', card, footer, width)
        // The progress of the fetch is drawn in the card's body, inside the window.
        await expect(card.getByRole('progressbar', { name: 'Download progress' })).toBeVisible()
        expect(
          await overrunning(page, '[data-testid="setup-model"]'),
          'the card during a fetch draws past its box'
        ).toEqual([])

        // While the host does not answer: the card reads the setup every second while a fetch runs,
        // and a read the host refuses leaves the last read on the card, with the words that the
        // fetch may still run and the control that stops it. The case waits for those words, which
        // only a refused read puts there. A press made before that read has a case of its own below.
        await page.evaluate(() => {
          window.krTestHost?.setConnected(false)
        })
        await expect(card.getByTestId('setup-model-lost')).toContainText('may still be running')
        await expect(card.getByTestId('setup-model-cancel')).toHaveText('Cancel the download')
        await expect(card.getByTestId('setup-model-retry')).toHaveCount(0)
        await footerHolds(page, 'the card while the host does not answer', card, footer, width)
        expect(
          await overrunning(page, '[data-testid="setup-model"]'),
          'the card while the host does not answer draws past its box'
        ).toEqual([])
        await capture(page, `setup-descriptions-footer-${size}-${width}-22.01`)
      })
    }
  }

  // KR-REQ-22.01: a press on the control that stops a fetch, made after the host stopped answering
  // and before the card read that, is sent and refused with the words that the host cannot be
  // contacted. The read that follows leaves the control where it is, with the words that the fetch
  // may still run, and once the host answers again the same control stops the fetch. The card's
  // reads are held, and held at the moment the host is lost, so that the press comes before any
  // read of the card.
  test('keeps the control that stops the fetch and refuses a press on it when the host stopped answering first, then stops the fetch once the host answers, at the largest text size, 390 wide', async ({
    page
  }) => {
    await openSetup(page)
    await step(page, 'host')
    await sizeTo(page, 390, 844, LARGEST)
    const card = page.getByTestId('setup-model')
    const footer = card.locator('footer')

    await card.getByTestId('setup-model-download').click()
    await expect(card.getByTestId('setup-model-cancel')).toHaveText('Cancel the download')

    const reads = await page.evaluateHandle(() => {
      const host = window.krTestHost
      if (!host) throw new Error('the harness has no scripted host')
      const held = host.hold('descriptionSetup')
      host.setConnected(false)
      return held
    })
    await card.getByTestId('setup-model-cancel').click()
    await expect(card.getByTestId('setup-model-refused')).toContainText('cannot be contacted')

    await reads.evaluate((held) => {
      held.release()
    })
    await expect(card.getByTestId('setup-model-lost')).toContainText('may still be running')
    await expect(card.getByTestId('setup-model-cancel')).toHaveText('Cancel the download')
    await expect(card.getByTestId('setup-model-retry')).toHaveCount(0)
    // The press came first, so the refusal of the press is still on the card beside the read's.
    await expect(card.getByTestId('setup-model-refused')).toContainText('cannot be contacted')
    await footerHolds(page, 'the card after a refused press', card, footer, 390)

    // The host answers again: the card asks by itself, and the same control stops the fetch.
    await page.evaluate(() => {
      window.krTestHost?.setConnected(true)
    })
    await expect(card.getByTestId('setup-model-lost')).toHaveCount(0)
    await card.getByTestId('setup-model-cancel').click()
    await expect(card.getByTestId('setup-model-download')).toHaveText('Download it')
  })

  // KR-REQ-26.04: the four offers and the commands that carry them out stay inside the window at
  // the largest text size, on a wide window and a narrow one, in the runner's face: the terminal
  // profile's command is the longest of them.
  for (const [width, height] of WINDOWS) {
    for (const [size, ratio] of TEXT_SIZES) {
      test(`keeps the four offers and their commands inside the window at the ${size} text size, ${width} wide`, async ({
        page
      }) => {
        await openSetup(page)
        await step(page, 'host')
        await sizeTo(page, width, height, ratio)
        expect(
          await overrunning(page, '[data-testid^="setup-install-"]'),
          'the offers draw past their boxes'
        ).toEqual([])
        for (const id of ['gui_host', 'headless_host', 'shell_startup', 'terminal_profile']) {
          await page.getByTestId(`setup-install-${id}`).getByRole('switch').click()
        }
        await capture(page, `setup-offers-${size}-${width}-26.04`)
        await step(page, 'ready')
        await expect(page.getByTestId('setup-commands')).toContainText(
          'kr host terminal-profile install <terminal>'
        )
        expect(
          await overrunning(page, '[data-testid="setup-chosen"]'),
          'the summary of what was chosen draws past its box'
        ).toEqual([])
      })
    }
  }

  // KR-REQ-03.28, KR-REQ-03.29: a detail list keeps a value a readable measure. Beside its label
  // it has the room for all of it on one line, and otherwise it goes under the label and has the
  // list's width, so that no value is wrapped to a few characters a line, at the largest text size
  // on a narrow window and in the runner's face.
  for (const [width, height] of WINDOWS) {
    for (const [size, ratio] of TEXT_SIZES) {
      test(`gives the detail lists' values a readable measure at the ${size} text size, ${width} wide`, async ({
        page
      }) => {
        await openSetup(page)
        await sizeTo(page, width, height, ratio)
        const squeezed = (): Promise<string[]> =>
          page.evaluate(() => {
            const found: string[] = []
            for (const list of document.querySelectorAll('.setup-body .detail-list')) {
              const room = list.getBoundingClientRect().width
              if (room === 0) continue
              for (const part of list.querySelectorAll('dt, dd')) {
                const box = part.getBoundingClientRect()
                if (box.width === 0 || box.height === 0) continue
                const style = getComputedStyle(part)
                const line = parseFloat(style.lineHeight) || parseFloat(style.fontSize) * 1.4
                const lines = Math.round(box.height / line)
                const words = (part.textContent ?? '').replace(/\s+/g, ' ').trim().slice(0, 40)
                // A part that takes more than a line has most of the list's width.
                if (lines > 1 && box.width < room * 0.8) {
                  found.push(
                    `${words}: ${String(lines)} lines in ${String(Math.round(box.width))} of ${String(Math.round(room))} px`
                  )
                }
                // And a value that takes more than a line does not share one with its label.
                const label = part.tagName === 'DD' ? part.previousElementSibling : null
                if (lines > 1 && label !== null && label.getBoundingClientRect().bottom > box.top + 1) {
                  found.push(`${words}: shares a line with its label`)
                }
              }
            }
            return found
          })
        // The identity step's two lists.
        expect(await squeezed(), 'the identity step').toEqual([])
        await capture(page, `setup-detail-identity-${size}-${width}-03.28`)
        // The desktop's list, and the evidence each capability opens.
        await step(page, 'capabilities')
        await openEveryEvidence(page)
        expect(await squeezed(), 'the capabilities step').toEqual([])
        await capture(page, `setup-detail-capabilities-${size}-${width}-03.29`)
      })
    }
  }

  // KR-REQ-03.28: the page's title shows each of its words whole, at each text size and at every
  // width from a phone's to a desktop's, in the runner's face, and is never smaller than the
  // headings of the cards under it. A word broken in the middle of a name reads as a mistake. The
  // widths include the ones just above the point where the sidebar returns and takes 300 px from the
  // title's box, which a size taken from the window's width does not see.
  for (const [size, ratio] of TEXT_SIZES) {
    test(`keeps each word of the page's title whole at every width at the ${size} text size`, async ({
      page
    }) => {
      await openSetup(page)
      await sizeTo(page, 1280, 720, ratio)
      const broken: string[] = []
      for (const width of [390, 480, 720, 721, 768, 800, 1280]) {
        await page.setViewportSize({ width, height: 844 })
        expect(await page.locator('.setup-heading h1').count()).toBe(1)
        for (const word of await brokenWords(page, '.setup-heading h1')) {
          broken.push(`"${word}" at ${String(width)} px`)
        }
        // And the title is never set smaller than the headings of the cards under it.
        const [title, card] = await page.evaluate(() =>
          ['.setup-heading h1', '.setup .card-header h2'].map((each) =>
            parseFloat(getComputedStyle(document.querySelector(each) as Element).fontSize)
          )
        )
        if (title < card) {
          broken.push(`the title is ${String(title)} px, a card's heading ${String(card)} px, at ${String(width)} px`)
        }
      }
      expect(broken, 'words of the title that are broken across two lines').toEqual([])
    })
  }

  // KR-REQ-03.28, KR-REQ-03.29: on every step of the path, at each text size and on a wide window
  // and a narrow one, in the runner's face, nothing is drawn past the window or past the box that
  // holds it, the page does not scroll sideways, and no badge or capability name is broken in the
  // middle of a word.
  for (const [width, height] of WINDOWS) {
    for (const [size, ratio] of TEXT_SIZES) {
      test(`draws nothing on any step past the window at the ${size} text size, ${width} wide`, async ({
        page
      }) => {
        await openSetup(page)
        await sizeTo(page, width, height, ratio)
        // Every step is measured before the case says what it found, so that one run names each
        // thing that runs out of the window and not the first.
        const found: string[] = []
        for (const name of ['identity', 'permissions', 'capabilities', 'host', 'ready']) {
          await step(page, name)
          if (name === 'capabilities') await openEveryEvidence(page)
          await page.evaluate(() => {
            window.scrollTo(0, window.scrollY)
          })
          const sideways = await page.evaluate(
            () => document.documentElement.scrollWidth - document.documentElement.clientWidth
          )
          if (sideways > 1) found.push(`the ${name} step scrolls sideways by ${String(sideways)} px`)
          for (const each of new Set(await overrunning(page, '.setup'))) {
            found.push(`the ${name} step: ${each}`)
          }
          // A badge and the name of a capability are short and say one thing: a word of either that
          // is broken across two lines reads as a mistake, and is the way a row that squeezes its
          // badge shows.
          const short = '.setup .badge, .setup-governs > li > span:first-child'
          expect(await page.locator(short).count(), `the ${name} step has badges`).toBeGreaterThan(0)
          for (const word of new Set(await brokenWords(page, short))) {
            found.push(`the ${name} step: "${word}" is broken across two lines`)
          }
          await capture(page, `setup-${name}-fits-${size}-${width}-03.28`)
        }
        expect(found, 'what runs out of the window').toEqual([])
      })
    }
  }

  // ---- The bar under Back and Continue ------------------------------------------------------------
  //
  // KR-REQ-03.29: the bar at the foot of a card is one material over the content. Whatever lies
  // behind a control of it stands on a solid ground, so the page's text never shows through behind
  // Back or Continue, at any window and any text size. The soft edge belongs where the content
  // meets the bar, above the controls.

  /**
   * The windows the bar is held in. A desktop window is not made narrower than 480 points, so 320
   * and 390 are the harness's own sizes: the narrowest and a common phone's width, where the two
   * controls stack and where the page is longest. 1280 is a desktop's.
   */
  const BAR_WINDOWS = [
    [320, 568],
    [390, 844],
    [1280, 720]
  ] as const

  /** The largest size first: it is where the two controls stack, and where the fault shows most. */
  const BAR_SIZES = [
    ['largest', LARGEST],
    ['default', 1]
  ] as const

  /** The steps the bar is read on: the first, where Back is off, and a later one, where it is on. */
  const BAR_STEPS = ['identity', 'capabilities'] as const

  /** A box that a probe hides keeps its room, so nothing moves when the page's content is hidden. */
  const PROBE_HIDDEN = '[data-probe-hidden] { visibility: hidden !important; }'

  /**
   * States that the window is not in reduced transparency, whatever the machine's own setting says.
   * Chromium on a Mac reads that preference from the system when none is given, and a hosted runner
   * can have it on: the page then draws a line along the bar's top in place of the soft edge, and the
   * room that the edge covers is not there. The cases that measure the soft edge and the room above
   * it ask for the window they measure. The other engines have no such feature and draw the soft
   * edge. Chromium takes the setting through its protocol: the call replaces only the list of its own
   * session, which lists the other preferences too, at the values Playwright gives them. The session
   * stays attached until the page closes, because a session that detaches takes its values with it.
   * `openForBar` reads the setting back on the page under test, in every engine.
   */
  async function keepTransparency(page: Page): Promise<void> {
    if (page.context().browser()?.browserType().name() !== 'chromium') return
    const session = await page.context().newCDPSession(page)
    await session.send('Emulation.setEmulatedMedia', {
      features: [
        { name: 'prefers-color-scheme', value: 'light' },
        { name: 'prefers-reduced-motion', value: 'no-preference' },
        { name: 'forced-colors', value: 'none' },
        { name: 'prefers-contrast', value: 'no-preference' },
        { name: 'prefers-reduced-transparency', value: 'no-preference' }
      ]
    })
  }

  /** Opens a step of the setup view at a window and a text size, with the pointer out of the way. */
  async function openForBar(
    page: Page,
    name: string,
    width: number,
    height: number,
    ratio: number
  ): Promise<void> {
    await keepTransparency(page)
    // The setup view is opened from the desktop layout, whatever window an earlier read left.
    await page.setViewportSize({ width: 1280, height: 720 })
    await openSetup(page)
    expect(
      await page.evaluate(() => window.matchMedia('(prefers-reduced-transparency: reduce)').matches),
      'the window is not in reduced transparency'
    ).toBe(false)
    await page.addStyleTag({ content: PROBE_HIDDEN })
    if (name !== 'identity') await step(page, name)
    await sizeTo(page, width, height, ratio)
    await page.mouse.move(0, 0)
    await settled(page)
  }

  /** Waits for every motion that has an end (a step's arrival, a colour that changes) to end. */
  async function settled(page: Page): Promise<void> {
    await page.evaluate(() =>
      Promise.all(
        document
          .getAnimations()
          .filter((each) => Number.isFinite(Number(each.effect?.getComputedTiming().endTime)))
          .map((each) => each.finished.catch(() => undefined))
      )
    )
  }

  /** Hides the page's content, the bar, both or neither, without moving anything. */
  async function hideForProbe(page: Page, what: { content: boolean; bar: boolean }): Promise<void> {
    await page.evaluate((hide) => {
      const bar = document.querySelector('.setup-controls')
      if (!bar) throw new Error('the setup bar is not on the page')
      for (const marked of Array.from(document.querySelectorAll('[data-probe-hidden]'))) {
        marked.removeAttribute('data-probe-hidden')
      }
      if (hide.bar) bar.setAttribute('data-probe-hidden', '')
      if (!hide.content) return
      // Everything that is neither the bar nor holds it is the page's content.
      const holders = new Set<Element>()
      for (let each: Element | null = bar; each !== null; each = each.parentElement) holders.add(each)
      for (const holder of holders) {
        for (const sibling of Array.from(holder.parentElement?.children ?? [])) {
          if (!holders.has(sibling)) sibling.setAttribute('data-probe-hidden', '')
        }
      }
    }, what)
  }

  /**
   * What the window shows inside a box, as the bytes of a picture of it. The picture holds only the
   * pixels that lie wholly inside the box, so a pixel that the box shares with what lies beside it
   * is not read as the box's.
   */
  async function pictureOf(
    page: Page,
    box: { x: number; y: number; width: number; height: number }
  ): Promise<Uint8Array> {
    const left = Math.ceil(box.x)
    const top = Math.ceil(box.y)
    const picture: unknown = await page.screenshot({
      clip: {
        x: left,
        y: top,
        width: Math.floor(box.x + box.width) - left,
        height: Math.floor(box.y + box.height) - top
      }
    })
    if (!(picture instanceof Uint8Array)) throw new Error('the screenshot is not a picture')
    return picture
  }

  function sameBytes(a: Uint8Array, b: Uint8Array): boolean {
    return a.length === b.length && a.every((byte, at) => byte === b[at])
  }

  /** Scrolls the page to a share of its length, waits for the frame that draws it and says where it stands. */
  async function scrollShare(page: Page, share: number): Promise<number> {
    return page.evaluate(async (at) => {
      const top = Math.round((document.documentElement.scrollHeight - window.innerHeight) * at)
      window.scrollTo({ top, behavior: 'instant' })
      await new Promise<void>((resolve) => {
        requestAnimationFrame(() => {
          requestAnimationFrame(() => {
            resolve()
          })
        })
      })
      return Math.round(window.scrollY)
    }, share)
  }

  /**
   * Where the page shows through behind a box of the bar. The box is drawn twice, over the content
   * and with the content hidden; a solid ground reads the same both ways, to the byte. It is read at
   * four places in the page so that text lies under the bar somewhere, and a read of the same box
   * with the bar hidden proves that some did, for each box on its own: a comparison that never had
   * content beneath a box would pass for the wrong reason.
   */
  async function showingThrough(
    page: Page,
    where: string,
    targets: [string, () => Locator][]
  ): Promise<string[]> {
    const found: string[] = []
    const beneathSome = new Set<string>()
    for (const share of [0.05, 0.25, 0.5, 0.75]) {
      const scrolled = await scrollShare(page, share)
      for (const [label, target] of targets) {
        const box = await target().boundingBox()
        if (!box) {
          found.push(`${where}: ${label} is not on the page`)
          continue
        }
        await hideForProbe(page, { content: false, bar: false })
        const shown = await pictureOf(page, box)
        await hideForProbe(page, { content: true, bar: false })
        const hidden = await pictureOf(page, box)
        await hideForProbe(page, { content: false, bar: true })
        const beneath = await pictureOf(page, box)
        await hideForProbe(page, { content: true, bar: true })
        const nothing = await pictureOf(page, box)
        await hideForProbe(page, { content: false, bar: false })
        if (!sameBytes(beneath, nothing)) beneathSome.add(label)
        if (!sameBytes(shown, hidden)) {
          found.push(`${where}: the page shows through behind ${label}, at scroll ${scrolled}`)
        }
      }
    }
    for (const [label] of targets) {
      if (!beneathSome.has(label)) {
        found.push(`${where}: no content lay under ${label} at any place, so the read proved nothing`)
      }
    }
    return found
  }

  /** The bar's controls, each asked for again when it is read. */
  const barControls = (page: Page): [string, () => Locator][] => [
    ['Back', () => page.locator('.setup-controls').getByRole('button').first()],
    ['Continue', () => page.locator('.setup-controls').getByRole('button').last()]
  ]

  // The ground behind each control is solid, in both colour modes, on the first step (Back off) and
  // on a later one (Back on): the box of each control reads the same with the page's content over
  // it and with the content hidden.
  for (const [width, height] of BAR_WINDOWS) {
    for (const [size, ratio] of BAR_SIZES) {
      test(`keeps a solid ground behind every control of the setup bar at the ${size} text size, ${width} wide`, async ({
        page
      }) => {
        // Two steps, two colour modes, four places and two controls, each read as four pictures: on
        // a loaded machine this ran for up to 14 s of the 30 that a case is given.
        test.slow()
        const found: string[] = []
        for (const name of BAR_STEPS) {
          await openForBar(page, name, width, height, ratio)
          for (const mode of ['light', 'dark'] as const) {
            await page.evaluate((next) => {
              document.documentElement.dataset.theme = next
            }, mode)
            await settled(page)
            found.push(
              ...(await showingThrough(page, `the ${name} step, ${mode}`, barControls(page)))
            )
          }
        }
        expect(found, 'where the page shows through behind a control').toEqual([])
      })

      test(`keeps both controls of the setup bar inside the window and a target's size at the ${size} text size, ${width} wide`, async ({
        page
      }) => {
        for (const name of BAR_STEPS) {
          await openForBar(page, name, width, height, ratio)
          for (const share of [0, 0.5]) {
            await scrollShare(page, share)
            // The size of a target, from the token itself and not from what a control says of it.
            const token = await page.evaluate(() => {
              const probe = document.createElement('div')
              probe.style.cssText = 'position:absolute;visibility:hidden;height:var(--target)'
              document.body.append(probe)
              const size = probe.getBoundingClientRect().height
              probe.remove()
              return size
            })
            expect(token, 'the token that sizes a target').toBeGreaterThan(0)
            expect(await page.evaluate(() => window.scrollX), 'the page scrolled sideways').toBe(0)
            for (const [label, target] of barControls(page)) {
              const where = `the ${name} step, ${label}, scroll ${String(share)}`
              const box = await target().boundingBox()
              expect(box, `${where}: on the page`).not.toBeNull()
              expect(box?.x ?? -1, `${where}: left edge`).toBeGreaterThanOrEqual(-0.5)
              expect((box?.x ?? 0) + (box?.width ?? 0), `${where}: right edge`).toBeLessThanOrEqual(width + 0.5)
              expect(box?.y ?? -1, `${where}: top edge`).toBeGreaterThanOrEqual(-0.5)
              expect((box?.y ?? 0) + (box?.height ?? 0), `${where}: bottom edge`).toBeLessThanOrEqual(height + 0.5)
              expect(box?.height ?? 0, `${where}: height`).toBeGreaterThanOrEqual(token - 0.1)
              expect(box?.width ?? 0, `${where}: width`).toBeGreaterThanOrEqual(token - 0.1)
            }
          }
        }
      })
    }
  }

  /** The bar's own material and its soft edge, as the page's style gives them. */
  function barMaterial(page: Page): Promise<{
    ownImage: string
    ownAlpha: number
    ownColor: string
    top: string
    lineColor: string
    edgeShown: boolean
    edgeImage: string
    edgeHeight: number
    edgeBottom: number
    edgeEvents: string
    edgePoint: string
    barHeight: number
    gap: number
  }> {
    return page.evaluate(() => {
      const bar = document.querySelector('.setup-controls')
      if (!bar?.parentElement) throw new Error('the setup bar is not on the page')
      const own = getComputedStyle(bar)
      const edge = getComputedStyle(bar, '::before')
      const box = bar.getBoundingClientRect()
      // What a press in the middle of the soft edge reaches: the content beneath it, never the bar.
      const hit = document.elementFromPoint(box.left + box.width / 2, box.top - parseFloat(edge.height) / 2)
      const edgePoint = hit === null ? 'nothing' : bar.contains(hit) ? 'the bar' : hit.closest('#main') ? 'the content' : 'something else'
      const color = /rgba?\(([^)]*)\)/.exec(own.backgroundColor)?.[1]?.split(',') ?? []
      return {
        ownImage: own.backgroundImage,
        ownAlpha: color.length === 4 ? Number(color[3]) : color.length === 3 ? 1 : 0,
        ownColor: own.backgroundColor,
        top: `${own.borderTopWidth} ${own.borderTopStyle}`,
        lineColor: own.borderTopColor,
        edgeShown: edge.content !== 'none' && edge.display !== 'none',
        edgeImage: edge.backgroundImage,
        edgeHeight: parseFloat(edge.height),
        edgeBottom: parseFloat(edge.bottom),
        edgeEvents: edge.pointerEvents,
        edgePoint,
        barHeight: box.height,
        // The gap that ends the page's content, which is the room the soft edge lies over.
        gap: parseFloat(getComputedStyle(bar.parentElement).rowGap)
      }
    })
  }

  /** The ring that what takes focus in the setup view keeps above and below itself as a scroll margin. */
  const FOCUS_RING_ROOM = 6

  /**
   * Reads the room that a control of the step keeps below itself for focus, by its value, once the
   * form is set: the bar's height and the ring where no soft edge shows, and the gap that the edge
   * covers as well where it does. The measure follows the bar's change of height (the line that
   * replaces the edge adds one pixel) a frame after it, so the read waits two.
   */
  async function expectFocusRoom(page: Page, form: string, edgeShown: boolean): Promise<void> {
    await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))))
    const material = await barMaterial(page)
    expect(material.edgeShown, `${form}: the soft edge ${edgeShown ? 'shows' : 'does not show'}`).toBe(edgeShown)
    const margin = await page.evaluate(() => {
      const control = document.querySelector('.setup .setup-step')
      return control === null ? null : getComputedStyle(control).scrollMarginBottom
    })
    expect(margin, `${form}: a control of the step is on the page`).not.toBeNull()
    expect(
      parseFloat(margin ?? ''),
      `${form}: the room below a control that takes focus (the bar ${material.barHeight.toFixed(1)} px, the gap ${material.gap.toFixed(1)} px, the ring ${String(FOCUS_RING_ROOM)} px)`
    ).toBeCloseTo(material.barHeight + (edgeShown ? material.gap : 0) + FOCUS_RING_ROOM, 1)
  }

  // The soft edge lies wholly above the bar's box: the box itself is a flat, opaque material, and a
  // gradient that takes no pointer events ends where the box begins. It is as tall as the gap that
  // ends the content (one property sets both), so the content's last line stands clear of it, and
  // it does not grow with the bar when the two controls stack.
  for (const [width, height, size, ratio] of [
    [320, 568, 'largest', LARGEST],
    [1280, 720, 'default', 1]
  ] as const) {
    test(`puts the soft edge of the setup bar above its box at the ${size} text size, ${width} wide`, async ({
      page
    }) => {
      await openForBar(page, 'capabilities', width, height, ratio)
      const material = await barMaterial(page)
      expect(material.ownImage, "the bar's own box has no gradient").toBe('none')
      expect(material.ownAlpha, "the bar's own box is opaque").toBe(1)
      expect(material.edgeShown, 'the bar has a soft edge').toBe(true)
      expect(material.edgeImage, 'the soft edge is a gradient').toContain('linear-gradient')
      expect(material.edgeEvents, 'the soft edge takes no pointer events').toBe('none')
      expect(material.edgePoint, 'a press in the middle of the soft edge reaches').toBe('the content')
      expect(material.edgeHeight, 'the soft edge is as tall as the gap that ends the content').toBeCloseTo(material.gap, 1)
      expect(material.edgeBottom, 'the soft edge ends where the bar begins').toBeCloseTo(material.barHeight, 0)
      await expectFocusRoom(page, 'the soft edge', true)
    })
  }

  /**
   * Puts the window in reduced transparency. Chromium takes the setting through its protocol, and
   * the media query then matches. The other engines have no switch for it, so the rule the page
   * ships for it is applied as written, which shows what that form draws and not that the query
   * matches.
   */
  async function reduceTransparency(page: Page, browserName: string): Promise<void> {
    if (browserName === 'chromium') {
      const session = await page.context().newCDPSession(page)
      await session.send('Emulation.setEmulatedMedia', {
        features: [{ name: 'prefers-reduced-transparency', value: 'reduce' }]
      })
      expect(
        await page.evaluate(() => window.matchMedia('(prefers-reduced-transparency: reduce)').matches),
        'the window is in reduced transparency'
      ).toBe(true)
      return
    }
    const applied = await page.evaluate(() => {
      const style = document.createElement('style')
      let rules = 0
      for (const sheet of Array.from(document.styleSheets)) {
        for (const rule of Array.from(sheet.cssRules)) {
          if (
            rule instanceof CSSMediaRule &&
            /prefers-reduced-transparency/.test(rule.conditionText || rule.media.mediaText)
          ) {
            for (const inner of Array.from(rule.cssRules)) {
              style.append(`${inner.cssText}\n`)
              rules += 1
            }
          }
        }
      }
      document.head.append(style)
      return rules
    })
    expect(applied, "the page's reduced-transparency rules").toBeGreaterThan(0)
  }

  /** What the bar must be where its soft edge gives way to a line: solid, with a top line, and no fade. */
  async function solidWithALine(page: Page, form: string): Promise<void> {
    const material = await barMaterial(page)
    expect(material.ownImage, `${form}: the bar's own box has no gradient`).toBe('none')
    expect(material.ownAlpha, `${form}: the bar's own box is opaque`).toBe(1)
    expect(material.edgeShown, `${form}: no soft edge`).toBe(false)
    expect(material.top, `${form}: the bar keeps its top line`).toBe('1px solid')
    expect(material.lineColor, `${form}: the line is drawn in a colour that the ground is not`).not.toBe(
      material.ownColor
    )
  }

  // In reduced transparency the bar is solid, with a line along its top, and there is no soft edge:
  // the whole bar and each control read the same over the content and with it hidden.
  for (const [width, height, size, ratio] of [
    [320, 568, 'largest', LARGEST],
    [1280, 720, 'default', 1]
  ] as const) {
    test(`keeps the setup bar solid in reduced transparency at the ${size} text size, ${width} wide`, async ({
      page,
      browserName
    }) => {
      await openForBar(page, 'capabilities', width, height, ratio)
      await reduceTransparency(page, browserName)
      await settled(page)
      await solidWithALine(page, 'reduced transparency')
      // Only where the query matches: the other engines are given the page's rules as written.
      if (browserName === 'chromium') await expectFocusRoom(page, 'reduced transparency', false)
      expect(
        await showingThrough(page, 'reduced transparency', [
          ['the bar', () => page.locator('.setup-controls')],
          ...barControls(page)
        ]),
        'where the page shows through'
      ).toEqual([])
    })

    // Forced colours: the page's colours are replaced, and a gradient is dropped in some engines, so
    // the bar stays a solid ground with its line and the soft edge is not drawn.
    test(`keeps the setup bar solid in forced colours at the ${size} text size, ${width} wide`, async ({ page }) => {
      await openForBar(page, 'capabilities', width, height, ratio)
      await page.emulateMedia({ forcedColors: 'active' })
      expect(
        await page.evaluate(() => window.matchMedia('(forced-colors: active)').matches),
        'the window is in forced colours'
      ).toBe(true)
      await settled(page)
      await solidWithALine(page, 'forced colours')
      await expectFocusRoom(page, 'forced colours', false)
      expect(
        await showingThrough(page, 'forced colours', [
          ['the bar', () => page.locator('.setup-controls')],
          ...barControls(page)
        ]),
        'where the page shows through'
      ).toEqual([])
    })

    // More contrast: a fade over content is a transparency effect, and a person who asks for more
    // contrast gets a hard edge, a line, in its place. Both engines take this preference from the test
    // tool, so the media query itself matches in each.
    test(`keeps the setup bar solid when more contrast is asked for at the ${size} text size, ${width} wide`, async ({
      page
    }) => {
      await openForBar(page, 'capabilities', width, height, ratio)
      await page.emulateMedia({ contrast: 'more' })
      expect(
        await page.evaluate(() => window.matchMedia('(prefers-contrast: more)').matches),
        'the window asks for more contrast'
      ).toBe(true)
      await settled(page)
      await solidWithALine(page, 'more contrast')
      await expectFocusRoom(page, 'more contrast', false)
      expect(
        await showingThrough(page, 'more contrast', [
          ['the bar', () => page.locator('.setup-controls')],
          ...barControls(page)
        ]),
        'where the page shows through'
      ).toEqual([])
    })
  }

  // At the end of the scroll the last line of a step's content lies wholly above the soft edge and
  // the bar, so a person can always bring it clear of both.
  for (const [width, height, size, ratio] of [
    [320, 568, 'largest', LARGEST],
    [390, 844, 'default', 1],
    [1280, 720, 'default', 1]
  ] as const) {
    test(`leaves the last line of every step clear of the setup bar at the ${size} text size, ${width} wide`, async ({
      page
    }) => {
      const found: string[] = []
      for (const name of ['identity', 'permissions', 'capabilities', 'host', 'ready'] as const) {
        await openForBar(page, name, width, height, ratio)
        await scrollShare(page, 1)
        const end = await page.evaluate(() => {
          const bar = document.querySelector('.setup-controls')
          if (!(bar instanceof HTMLElement) || !bar.parentElement) throw new Error('the setup bar is not on the page')
          const scope = bar.parentElement
          let bottom = Number.NEGATIVE_INFINITY
          let words = ''
          const walker = document.createTreeWalker(scope, NodeFilter.SHOW_TEXT)
          for (let node = walker.nextNode(); node; node = walker.nextNode()) {
            if (bar.contains(node) || !(node.textContent ?? '').trim()) continue
            if (!(bar.compareDocumentPosition(node) & Node.DOCUMENT_POSITION_PRECEDING)) continue
            const range = document.createRange()
            range.selectNodeContents(node)
            for (const rect of Array.from(range.getClientRects())) {
              if (rect.width < 2 || rect.height < 2) continue
              // A line that is not drawn (hidden, or cut off by a box that holds it) is not the last line.
              let drawn = true
              for (let each = node.parentElement; each && drawn; each = each === scope ? null : each.parentElement) {
                const style = getComputedStyle(each)
                if (style.display === 'none' || style.visibility === 'hidden') drawn = false
                else if (style.overflow !== 'visible') {
                  const box = each.getBoundingClientRect()
                  drawn = rect.bottom > box.top && rect.top < box.bottom && rect.right > box.left && rect.left < box.right
                }
              }
              if (drawn && rect.bottom > bottom) {
                bottom = rect.bottom
                words = (node.textContent ?? '').trim().slice(0, 30)
              }
            }
          }
          const edge = parseFloat(getComputedStyle(bar, '::before').height)
          // The step's whole box, which holds what a line of text does not: a card's border and a
          // control that lies lower than its label.
          const content = scope.querySelector('.setup-body')
          return {
            bottom: bottom + window.scrollY,
            words,
            contentBottom: (content?.getBoundingClientRect().bottom ?? Number.NEGATIVE_INFINITY) + window.scrollY,
            barTop: bar.getBoundingClientRect().top + window.scrollY,
            edge: Number.isFinite(edge) ? edge : 0
          }
        })
        if (!Number.isFinite(end.bottom) || !Number.isFinite(end.contentBottom)) {
          found.push(`the ${name} step has no last line to read`)
          continue
        }
        const roomUnderBox = end.barTop - end.contentBottom
        if (roomUnderBox < end.edge - 0.5) {
          found.push(
            `the ${name} step's box ends ${roomUnderBox.toFixed(1)} above the bar, under a soft edge ${end.edge.toFixed(1)} tall`
          )
        }
        const room = end.barTop - end.bottom
        if (room < end.edge - 0.5) {
          found.push(
            `the ${name} step: "${end.words}" ends ${room.toFixed(1)} above the bar, under a soft edge ${end.edge.toFixed(1)} tall`
          )
        }
      }
      expect(found, 'last lines that the soft edge or the bar covers').toEqual([])
    })
  }

  // ---- Keyboard focus and the bar -----------------------------------------------------------------
  //
  // A control that takes focus from the keyboard is shown whole where one fits: its box and its ring
  // lie between the top bar's lower edge (the window's top where the top bar scrolls away with the
  // page, above 720 points) and the bar's soft edge, inside the window. An engine brings a focused
  // control into view without knowing that either bar lies over the page, so the page gives that
  // scroll its room. Below: the bar's own height and its soft edge (`--setup-bar-room` on the setup
  // view, measured from the bar), where the edge shows, and the ring, which what takes focus there
  // keeps below itself as a scroll margin; where no edge shows (reduced transparency, more contrast
  // or forced colours), the room is the bar's height alone. Above: the top bar's height
  // (`--workspace-bar-room` on the workspace, measured by the shell from the bar, which is sticky at
  // 720 points and below) and the ring. A control taller than what lies between the two cannot be
  // shown whole by any scroll, and a list says which, and what each still shows.

  /** Where the focused control lies, with its ring, in the window's coordinates. */
  interface FocusedBox {
    label: string
    inBar: boolean
    inMain: boolean
    inRail: boolean
    last: boolean
    left: number
    right: number
    top: number
    bottom: number
    fadeTop: number
    barTop: number
    lineTop: number
    ring: number
    width: number
    scrollY: number
  }

  /** A stop of the walk: the control where it stood when the walk was done reading it, and what that took. */
  interface AnsweredBox extends FocusedBox {
    /**
     * Set when the stop had not settled at `ANSWER_WITHIN_MS`: the milliseconds since the key press
     * returned, the readings taken, and, where the control was in the room and still moving, how it
     * moved between its last two readings. The box is the last reading.
     */
    unsettled: { after: number; readings: number; moved: string | null } | null
    /**
     * Set when the first reading was not clean and the stop settled: that reading's first finding
     * and the milliseconds from the key press's return to the first clean reading.
     */
    late: { found: string; after: number } | null
  }

  /**
   * Reads where the focused control lies and the lines that bound the room it is shown in: above, the
   * lower edge of the top bar where that bar lies over the page (it is sticky in a narrow window), and
   * the window's top where none does; below, the top of the soft edge, or of the bar where none shows.
   */
  function focusedBox(page: Page): Promise<FocusedBox | null> {
    return page.evaluate(() => {
      const bar = document.querySelector('.setup-controls')
      const main = document.getElementById('main')
      const active = document.activeElement
      if (!bar || !main || !active || active === document.body) return null
      const topBar = document.querySelector('.topbar')
      const lineTop =
        topBar !== null && getComputedStyle(topBar).position === 'sticky' ? topBar.getBoundingClientRect().bottom : 0
      const box = active.getBoundingClientRect()
      const style = getComputedStyle(active)
      // The ring is drawn outside the box, by its offset and its width, where the page draws one.
      const ring =
        style.outlineStyle === 'none' ? 0 : parseFloat(style.outlineOffset) + parseFloat(style.outlineWidth)
      const edge = getComputedStyle(bar, '::before')
      const fade = edge.content !== 'none' && edge.display !== 'none' ? parseFloat(edge.height) : 0
      const enabled = Array.from(bar.querySelectorAll('button')).filter((each) => !each.disabled)
      return {
        label: (
          active.getAttribute('data-testid') ||
          active.getAttribute('aria-label') ||
          active.textContent?.trim() ||
          ''
        ).slice(0, 40),
        inBar: bar.contains(active),
        inMain: main.contains(active),
        inRail: active.closest('.setup-rail') !== null,
        last: enabled.at(-1) === active,
        left: box.left - ring,
        right: box.right + ring,
        top: box.top - ring,
        bottom: box.bottom + ring,
        fadeTop: bar.getBoundingClientRect().top - fade,
        barTop: bar.getBoundingClientRect().top,
        lineTop,
        ring,
        width: window.innerWidth,
        scrollY: window.scrollY
      }
    })
  }

  /**
   * One move of the keyboard through the page's controls, forward or back. WebKit on a Mac moves
   * through buttons only with Option held, as Safari does; no other engine or platform does, and
   * there Option and Tab together move nothing.
   */
  async function moveFocus(page: Page, back: boolean, option: boolean): Promise<void> {
    await page.keyboard.press(`${option ? 'Alt+' : ''}${back ? 'Shift+Tab' : 'Tab'}`)
  }

  /** One frame of the page: what the engine applies at its next update has been applied. */
  function nextFrame(page: Page): Promise<void> {
    return page.evaluate(
      () =>
        new Promise<void>((resolve) => {
          requestAnimationFrame(() => {
            resolve()
          })
        })
    )
  }

  /**
   * An engine can bring a focused control into view after the key press that moved focus has
   * returned: WebKit on Linux did, about 15 ms after the key and 6 ms after a reading taken at once,
   * which then read the place that the control had before the scroll. So a stop is read until it
   * has settled, which is the state the cases name: `CLEAN_READINGS` readings in a row, a frame
   * apart, that are clean and the same (`sameReading`). A control that stands right for one frame
   * and then leaves the room, or is still moving through it, has not settled. Readings that are the
   * same show the control in its place for the frames that were read and no more: a control that
   * leaves its place after them is not seen by the walk.
   */
  const CLEAN_READINGS = 3

  /** How far, in pixels, two readings of a control may differ and still be the same reading. */
  const SAME_WITHIN = 0.5
  const SAME_READING = ['scrollY', 'left', 'right', 'top', 'bottom', 'fadeTop', 'lineTop'] as const

  /** Whether two readings are of the same control in the same place, between the same room lines. */
  function sameReading(before: FocusedBox, now: FocusedBox): boolean {
    return before.label === now.label && SAME_READING.every((key) => Math.abs(before[key] - now[key]) <= SAME_WITHIN)
  }

  /**
   * How long after the key press returned the walk waits for a stop to answer. At that time a stop
   * whose last reading is not clean, or is clean but moved since the reading before it, is a finding,
   * with the readings taken and the time. A stop that has been clean and the same is read on to its
   * third reading whatever the time, so that a stall of the runner is not a finding. The late scroll
   * came within 15 ms of the key and the slowest round trip of the hosted walk took 25 ms: 250 ms is
   * about sixteen times the lateness, for a loaded runner, and a page that never answers costs a
   * quarter of a second a stop.
   */
  const ANSWER_WITHIN_MS = 250

  /**
   * Reads where the focused control lies once the page has answered the key. `findingsOf` says what
   * is wrong with a reading, or is null where the cases do not check the stop (the reading is then
   * returned at once). A reading that is not settled is taken again a frame later: see
   * `CLEAN_READINGS` and `ANSWER_WITHIN_MS`. The clock starts when the key press has returned.
   */
  async function focusedBoxAnswered(
    page: Page,
    findingsOf: (stop: FocusedBox) => string[] | null
  ): Promise<AnsweredBox | null> {
    const began = performance.now()
    let before: FocusedBox | null = null
    let same = 0
    let readings = 0
    let first: string | null = null
    let cleanAt: number | null = null
    for (;;) {
      const box = await focusedBox(page)
      if (box === null) return null
      const found = findingsOf(box)
      if (found === null) return { ...box, unsettled: null, late: null }
      readings += 1
      const after = performance.now() - began
      if (readings === 1 && found.length > 0) first = found.join('; ')
      let moved: string | null = null
      if (found.length === 0) {
        cleanAt ??= after
        if (before !== null && !sameReading(before, box)) {
          moved = `scroll ${String(Math.round(before.scrollY))} to ${String(Math.round(box.scrollY))}, box top ${before.top.toFixed(1)} to ${box.top.toFixed(1)}`
        }
        same = before !== null && moved === null ? same + 1 : 1
        before = box
        if (same >= CLEAN_READINGS) {
          return { ...box, unsettled: null, late: first === null ? null : { found: first, after: cleanAt } }
        }
      } else {
        same = 0
        before = null
      }
      if (after >= ANSWER_WITHIN_MS && (found.length > 0 || moved !== null)) {
        return { ...box, unsettled: { after, readings, moved }, late: null }
      }
      await nextFrame(page)
    }
  }

  /**
   * The controls of the step that a keyboard can reach, by what the page holds: every enabled control
   * in the main region that is shown and not taken out of the tab order, except the bar's own. Read
   * from the page and not from a list here, so that a walk that stops early or skips a control
   * differs from it.
   */
  function reachableInMain(page: Page): Promise<string[]> {
    return page.evaluate(() => {
      const main = document.getElementById('main')
      const bar = document.querySelector('.setup-controls')
      if (!main || !bar) throw new Error('the setup view is not on the page')
      return Array.from(
        main.querySelectorAll<HTMLElement>('a[href], button, input, select, textarea, summary, [tabindex]')
      )
        .filter(
          (each) =>
            !bar.contains(each) &&
            !each.matches(':disabled') &&
            each.getAttribute('tabindex') !== '-1' &&
            each.checkVisibility({ visibilityProperty: true })
        )
        .map((each) =>
          (
            each.getAttribute('data-testid') ||
            each.getAttribute('aria-label') ||
            each.textContent?.trim() ||
            ''
          ).slice(0, 40)
        )
    })
  }

  /**
   * Moves focus through the whole step with the keyboard and reads every stop: forward from the top
   * of the page to the bar's last control, or back from the bar to the top of the page. Each stop is
   * read once the page has answered the key (`focusedBoxAnswered`), by what `findingsOf` says of it.
   */
  async function walkFocus(
    page: Page,
    back: boolean,
    option: boolean,
    findingsOf: (stop: FocusedBox) => string[] | null
  ): Promise<AnsweredBox[]> {
    await page.evaluate((towardsTheEnd) => {
      window.scrollTo({ top: towardsTheEnd ? document.documentElement.scrollHeight : 0, behavior: 'instant' })
      if (towardsTheEnd) {
        const enabled = Array.from(document.querySelectorAll<HTMLButtonElement>('.setup-controls button')).filter(
          (each) => !each.disabled
        )
        enabled.at(-1)?.focus({ preventScroll: true })
      } else {
        // Forward from the page's first control: WebKit moves on from the step that was clicked to
        // open this one, whatever else a script gives focus to, and would skip the steps before it.
        document.querySelector<HTMLElement>('.skip-link')?.focus({ preventScroll: true })
      }
    }, back)
    const stops: AnsweredBox[] = []
    for (let move = 0; move < 80; move += 1) {
      await moveFocus(page, back, option)
      const stop = await focusedBoxAnswered(page, findingsOf)
      // Going back, the first control of the page is passed and focus leaves the page.
      if (stop === null && back) return stops
      if (stop === null) throw new Error('focus was lost from the page')
      stops.push(stop)
      if (back ? !stop.inMain : stop.last) return stops
    }
    throw new Error(`focus did not ${back ? 'leave the page' : "reach the bar's last control"} in 80 moves`)
  }

  /**
   * The controls whose box with its ring is taller than the room between the top line (the top bar's
   * lower edge, the window's top where no top bar lies over the page) and the bottom line (the soft
   * edge, or the bar where none shows), by window width and text size, with what each must still show
   * after the keyboard moves to it. No scroll can show one of these whole. These are buttons of the
   * step rail, whose steps grow taller than the room at the largest text on a narrow window.
   *
   * - `ring`: the box's top edge and the ring's top lie in the room, so that a person sees where the
   *   control starts and scrolls on.
   * - `fills`: the room is smaller than the control and its margins together are taller than the
   *   window, so that an engine centres it or keeps one end. The control with its ring must fill the
   *   room, so that neither bar hides it. This is a phone's window, 320 points wide, at the largest
   *   text: its top bar and its setup bar leave 33 px (107 px where no edge shows) in a window 568 px
   *   high. The switches of the host step, 32 px with their rings, fit it and take the strict rule;
   *   `ANY_CONTROL` gives `fills` to every control that does not fit.
   *
   * The named entries are exact, per control and per direction: a control that does not fit and has
   * neither an entry nor `ANY_CONTROL` fails the case, a named control that now fits fails it, and a
   * `ring` entry that falls short of the top line fails it. A control that `ANY_CONTROL` covers and
   * that now fits gets no such finding: it is held to the strict rule. The list shrinks when the rail
   * is cured.
   */
  type StartRule = 'ring' | 'fills'
  const ANY_CONTROL = '*'
  type TallerList = Readonly<Record<string, Readonly<Record<'forward' | 'back', StartRule>>>>
  const THE_CAPABILITIES_STEP: TallerList = { 'setup-step-capabilities': { forward: 'ring', back: 'ring' } }
  const UNFITTING_CONTROLS_FILL: TallerList = { [ANY_CONTROL]: { forward: 'fills', back: 'fills' } }
  const TALLER_THAN_THE_ROOM: Readonly<Record<string, TallerList>> = {
    '320 largest': UNFITTING_CONTROLS_FILL,
    '390 largest': THE_CAPABILITIES_STEP,
    '480 largest': THE_CAPABILITIES_STEP,
    '600 largest': THE_CAPABILITIES_STEP,
    '720 largest': THE_CAPABILITIES_STEP,
    '1280 largest': THE_CAPABILITIES_STEP
  }

  /** The steps whose focus the cases walk: the same five, in every window. */
  const FOCUS_STEPS = ['identity', 'permissions', 'capabilities', 'host', 'ready'] as const

  /**
   * The width at and below which the sidebar is a drawer and the top bar lies over the page (the
   * shell's narrow query), and the height of the windows that the cases between 480 and 720 points
   * are held in, which `narrow-window.spec.ts` uses as well.
   */
  const SHELL_NARROW = 720
  const SHELL_HEIGHT = 800

  /**
   * Moves the keyboard through the open step, forward and back, and checks every control that takes
   * focus: it is shown whole between the top bar's lower edge and the soft edge (the setup bar where
   * no edge shows), or it is on the list of controls that cannot be. Returns where one is not.
   */
  async function focusFindings(
    page: Page,
    browserName: string,
    tallerThanTheRoom: TallerList,
    topBarLies: boolean
  ): Promise<string[]> {
    const option = browserName === 'webkit' && platform() === 'darwin'
    const found: string[] = []
    const expected = (await reachableInMain(page)).sort()
    expect(expected.length, 'the controls of the step that the page holds').toBeGreaterThan(2)
    // A finding names its control by its test id, its aria-label or its words (the tag is no name): a
    // control with none of them is named by an empty string and could not be found again.
    expect(expected, 'a control of the step with no test id, no aria-label and no words').not.toContain('')
    for (const direction of ['forward', 'back'] as const) {
      // A stop of the walk that the cases do not check (the sidebar, the bar) is not waited for.
      const findingsOf = (stop: FocusedBox): string[] | null =>
        !stop.inMain || stop.inBar ? null : readStop(stop, direction, tallerThanTheRoom, topBarLies).found
      const stops = (await walkFocus(page, direction === 'back', option, findingsOf)).filter(
        (each) => each.inMain && !each.inBar
      )
      expect(
        stops.map((each) => each.label).sort(),
        `the controls that focus reached going ${direction}, against the enabled controls of the step`
      ).toEqual(expected)
      for (const stop of stops) {
        const reading = readStop(stop, direction, tallerThanTheRoom, topBarLies)
        if (stop.unsettled !== null) {
          // The stop had not settled at the bound: its last reading is the finding, with the readings
          // taken and the time. A last reading that is clean is a control still moving in the room.
          const { after, readings, moved } = stop.unsettled
          const taken = `read ${String(readings)} times in ${after.toFixed(0)} ms after the key, a frame apart`
          if (reading.found.length === 0) {
            reading.found.push(`${reading.where}: still moving in the room, ${moved ?? 'not the same as the reading before'} (${taken})`)
          } else {
            reading.found = reading.found.map((each) => `${each} (${taken})`)
          }
        }
        if (stop.late !== null) {
          test.info().annotations.push({
            type: 'a control that answered the key late',
            description: `${reading.where}: not clean at the first reading (${stop.late.found}), clean ${stop.late.after.toFixed(0)} ms after the key press returned`
          })
        }
        found.push(...reading.found)
        test.info().annotations.push(...reading.notes)
      }
    }
    for (const label of Object.keys(tallerThanTheRoom).filter((each) => each !== ANY_CONTROL)) {
      expect(expected, `${label}, on the list of controls that cannot fit, is a control of the step`).toContain(label)
    }
    return found
  }

  /**
   * What is wrong with one stop of the walk, and what the run's report keeps of it. A function of the
   * stop alone, so that the walk can ask it again of the same control after the page has answered.
   */
  function readStop(
    stop: FocusedBox,
    direction: 'forward' | 'back',
    tallerThanTheRoom: TallerList,
    topBarLies: boolean
  ): { where: string; found: string[]; notes: { type: string; description: string }[] } {
    const found: string[] = []
    const notes: { type: string; description: string }[] = []
    const where = `${direction}, ${stop.label}, scroll ${String(Math.round(stop.scrollY))}`
    // The walk is measured against the top bar only where that bar lies over the page: the window
    // says which it is, and the walk must have read it so, or it would measure against the window.
    if ((stop.lineTop > 0) !== topBarLies) {
      found.push(`${where}: the top bar ${topBarLies ? 'does not lie' : 'lies'} over the page (its lower edge ${stop.lineTop.toFixed(1)})`)
    }
    if (stop.left < -0.5 || stop.right > stop.width + 0.5) {
      const reach = `${stop.left.toFixed(1)} to ${stop.right.toFixed(1)} of ${String(stop.width)}`
      if (stop.inRail) {
        // The rail of steps scrolls sideways inside itself, and a step is as wide as its
        // text asks, so the engine's own scroll of the rail decides how much of one shows.
        // That is the rail's and not the bar's: it is named in the run's report.
        notes.push({
          type: 'a step of the rail, partly out sideways',
          description: `${where}: ${reach}, ${(stop.right - stop.left).toFixed(1)} px wide with its ring`
        })
      } else {
        found.push(`${where}: outside the window sideways (${reach})`)
      }
    }
    // The room is what lies between the top line (the top bar's lower edge where that bar lies
    // over the page, else the window's top) and the bottom line (the soft edge's top, or the
    // bar's where no edge shows). A control whose box with its ring fits the room is shown whole:
    // the box and the ring both lie in it. One that does not fit cannot be shown whole by any
    // scroll, and is exempt only where it is measured to be taller than the room and is on
    // `TALLER_THAN_THE_ROOM` for this direction, with the start rule that the list gives it.
    const room = stop.fadeTop - stop.lineTop
    const topLine = stop.lineTop > 0 ? "the top bar's lower edge" : 'the window'
    const withRing = stop.bottom - stop.top
    const boxTop = stop.top + stop.ring
    const boxBottom = stop.bottom - stop.ring
    const sizes = `box ${(boxBottom - boxTop).toFixed(1)} px, with its ring ${withRing.toFixed(1)} px, room ${room.toFixed(1)} px from ${stop.lineTop.toFixed(1)} to ${stop.fadeTop.toFixed(1)}; box ${boxTop.toFixed(1)} to ${boxBottom.toFixed(1)}`
    // Where the two bars meet or overlap there is no room, and `fills` would pass whatever the
    // control does (it asks for the least of the room and the control, which is not above zero).
    if (!(room > 0.5)) {
      found.push(`${where}: no room is left between ${topLine} and the soft edge or the bar (${sizes})`)
      return { where, found, notes }
    }
    const named = tallerThanTheRoom[stop.label]?.[direction]
    const rule = named ?? tallerThanTheRoom[ANY_CONTROL]?.[direction]
    if (withRing <= room + 0.5) {
      if (named !== undefined) found.push(`${where}: now fits the room, so it is off the list of controls that cannot (${sizes})`)
      if (stop.top < stop.lineTop - 0.5) {
        found.push(`${where}: its ring starts ${(stop.lineTop - stop.top).toFixed(1)} above ${topLine} (${sizes})`)
      }
      if (stop.bottom > stop.fadeTop + 0.5) {
        found.push(`${where}: ends ${(stop.bottom - stop.fadeTop).toFixed(1)} under the soft edge or the bar (${sizes})`)
      }
    } else {
      notes.push({ type: 'taller than the room, with its ring', description: `${where}: ${sizes}` })
      const topInRoom = boxTop < stop.fadeTop - 0.5
      const ringTopInRoom = stop.top >= stop.lineTop - 0.5
      // What of the box with its ring lies in the room, against what could: all of the room, or all of it.
      const shown = Math.min(stop.bottom, stop.fadeTop) - Math.max(stop.top, stop.lineTop)
      if (rule === undefined) {
        found.push(`${where}: does not fit the room and is not on the list of controls that cannot (${sizes})`)
      } else if (rule === 'fills') {
        if (shown < Math.min(room, withRing) - 0.5) {
          found.push(`${where}: only ${Math.max(0, shown).toFixed(1)} px of it with its ring lies in the room, which it should fill (${sizes})`)
        }
      } else if (!topInRoom) {
        found.push(`${where}: its top edge is not in the room above the soft edge (${sizes})`)
      } else if (!ringTopInRoom) {
        found.push(`${where}: the top of its ring is ${(stop.lineTop - stop.top).toFixed(1)} above ${topLine}, and the list says the ring's top is below it (${sizes})`)
      }
    }
    return { where, found, notes }
  }

  async function expectFocusWhole(
    page: Page,
    browserName: string,
    tallerThanTheRoom: TallerList,
    topBarLies: boolean
  ): Promise<void> {
    expect(
      await focusFindings(page, browserName, tallerThanTheRoom, topBarLies),
      'where a control that took focus is not whole between the top bar and the setup bar'
    ).toEqual([])
  }

  for (const [width, height] of BAR_WINDOWS) {
    for (const [size, ratio] of BAR_SIZES) {
      const tallerThanTheRoom = TALLER_THAN_THE_ROOM[`${String(width)} ${size}`] ?? {}
      for (const name of FOCUS_STEPS) {
        test(`shows a control that takes focus whole below any top bar and above the setup bar on the ${name} step at the ${size} text size, ${width} wide`, async ({
          page,
          browserName
        }) => {
          await openForBar(page, name, width, height, ratio)
          await expectFocusWhole(page, browserName, tallerThanTheRoom, width <= SHELL_NARROW)
        })
      }
    }
  }

  // The shell's windows between its smallest width and the width where the sidebar stands beside the
  // page again, at the largest text: the top bar lies over the page there too, as it does in a phone's
  // window, and a control that takes focus is shown whole below its lower edge, with its ring.
  for (const width of [480, 600, 720] as const) {
    for (const name of FOCUS_STEPS) {
      test(`shows a control that takes focus whole below the top bar and above the setup bar on the ${name} step at the largest text size, ${width} wide`, async ({
        page,
        browserName
      }) => {
        await openForBar(page, name, width, SHELL_HEIGHT, LARGEST)
        await expectFocusWhole(page, browserName, TALLER_THAN_THE_ROOM[`${String(width)} largest`] ?? {}, true)
      })
    }
  }

  // In reduced transparency the bar has a line in place of the soft edge, so the room that the edge
  // covers above the bar is not kept for focus: the room ends at the bar's top line, and is the window
  // less the two bars, 107.0 px at 320 points and the largest text. A control and its ring that fit it
  // are shown whole below the top bar; none of the rail's steps and no wrapped button does, and
  // `UNFITTING_CONTROLS_FILL` holds for them as it does with the soft edge.
  for (const name of FOCUS_STEPS) {
    test(`shows a control that takes focus whole below the top bar and above the setup bar in reduced transparency on the ${name} step at the largest text size, 320 wide`, async ({
      page,
      browserName
    }) => {
      test.skip(browserName !== 'chromium', 'only Chromium takes reduced transparency through its protocol')
      await openForBar(page, name, 320, 568, LARGEST)
      await reduceTransparency(page, browserName)
      await settled(page)
      expect((await barMaterial(page)).edgeShown, 'no soft edge').toBe(false)
      await expectFocusWhole(page, browserName, UNFITTING_CONTROLS_FILL, true)
    })
  }

  // More contrast takes the same room as reduced transparency (one media rule), and both engines take
  // the preference from the test tool, so the identity step's walk shows it in each: a control must
  // still not lie under the top bar, where the room below no longer holds the gap.
  test('shows a control that takes focus whole below the top bar and above the setup bar when more contrast is asked for on the identity step at the largest text size, 320 wide', async ({
    page,
    browserName
  }) => {
    await openForBar(page, 'identity', 320, 568, LARGEST)
    await page.emulateMedia({ contrast: 'more' })
    expect(
      await page.evaluate(() => window.matchMedia('(prefers-contrast: more)').matches),
      'the window asks for more contrast'
    ).toBe(true)
    await settled(page)
    await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))))
    expect((await barMaterial(page)).edgeShown, 'no soft edge').toBe(false)
    await expectFocusWhole(page, browserName, UNFITTING_CONTROLS_FILL, true)
  })

  // Where the top bar and the setup bar meet or lie over each other, no room is left between them,
  // and a control under either bar still "fills" the room that is not there, so the `fills` rule
  // cannot refuse it: the walk must refuse the room itself, at every stop. Two windows are walked: 400
  // points high, where the bars overlap, and the first height below 568 at which the room is no
  // more than half a point, where they meet (the top bar's height follows the window's, so that
  // height is found by steps).
  test('refuses a window that leaves no room between the top bar and the setup bar', async ({ page, browserName }) => {
    await openForBar(page, 'identity', 320, 568, LARGEST)
    const room = (): Promise<number> =>
      page.evaluate(() => {
        const topBar = document.querySelector('.topbar')
        const bar = document.querySelector('.setup-controls')
        if (!topBar || !bar) throw new Error('the setup view is not on the page')
        const edge = getComputedStyle(bar, '::before')
        const fade = edge.content !== 'none' && edge.display !== 'none' ? parseFloat(edge.height) : 0
        return bar.getBoundingClientRect().top - fade - topBar.getBoundingClientRect().bottom
      })
    let meets = 568
    while ((await room()) > 0.5) {
      meets -= 1
      expect(meets, 'the height of a window at which the two bars meet').toBeGreaterThan(400)
      await page.setViewportSize({ width: 320, height: meets })
    }
    for (const height of [400, meets]) {
      await openForBar(page, 'identity', 320, height, LARGEST)
      const found = await focusFindings(page, browserName, UNFITTING_CONTROLS_FILL, true)
      expect(found.length, `${String(height)} high: the stops that the walk refused`).toBeGreaterThan(0)
      expect(
        found.filter((each) => !each.includes('no room is left')),
        `${String(height)} high: findings that are not the refusal of the room`
      ).toEqual([])
    }
  })

  test('measures the room under the setup bar, writes it only when the bar changes and removes it with the view', async ({
    page
  }) => {
    await openForBar(page, 'capabilities', 390, 844, 1)
    const room = (): Promise<{ held: number; bar: number; gap: number }> =>
      page.evaluate(() => {
        const bar = document.querySelector('.setup-controls')
        const setup = document.querySelector('.setup')
        if (!bar || !setup) throw new Error('the setup view is not on the page')
        return {
          held: parseFloat(getComputedStyle(setup).getPropertyValue('--setup-bar-room')),
          bar: bar.getBoundingClientRect().height,
          gap: parseFloat(getComputedStyle(setup).rowGap)
        }
      })
    // The room is the bar's height and the gap above it, which the soft edge covers, at each text size.
    for (const ratio of [1, LARGEST, 1]) {
      await page.evaluate((value) => {
        document.documentElement.style.setProperty('--text-scale', String(value))
      }, ratio)
      await settled(page)
      await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))))
      const read = await room()
      expect(read.held, `the room at ${String(ratio)}`).toBeCloseTo(read.bar + read.gap, 0)
    }
    // Scrolling and moving focus change nothing about the bar, so nothing is written.
    const writes = await page.evaluate(async () => {
      const setup = document.querySelector('.setup')
      if (!setup) throw new Error('the setup view is not on the page')
      let count = 0
      const watching = new MutationObserver((records) => {
        count += records.length
      })
      watching.observe(setup, { attributes: true, attributeFilter: ['style'] })
      for (const top of [300, 900, 0]) {
        window.scrollTo({ top, behavior: 'instant' })
        await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)))
      }
      // Focus on a control of the view itself (the page's main region holds the view, so focus on it
      // would not reach a listener on the view), the control that the page scrolls to.
      const control = setup.querySelector<HTMLElement>('.setup-step')
      if (!control) throw new Error('the setup view holds no step to focus')
      control.focus()
      // A write that the focus made is queued: a frame later it has been delivered or is still held.
      await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)))
      count += watching.takeRecords().length
      watching.disconnect()
      return count
    })
    expect(writes, 'writes of the room while the bar keeps its height').toBe(0)
    // Leaving the view takes the room with it: the view that left no longer holds it (a view that
    // left the page keeps its inline style, so the read is made on the view itself), no element holds
    // it, and the page's own scroll is as it was.
    const view = await page.evaluateHandle(() => document.querySelector('.setup'))
    // The sidebar that holds the way out is the desktop layout's.
    await page.setViewportSize({ width: 1280, height: 720 })
    await page.getByRole('button', { name: 'Sessions' }).click()
    await expect(page.getByTestId('setup')).toBeHidden()
    const gone = await view.evaluate((element) => ({
      connected: element?.isConnected,
      room: element instanceof HTMLElement ? element.style.getPropertyValue('--setup-bar-room') : null
    }))
    expect(gone.connected, 'the view that was left is out of the page').toBe(false)
    expect(gone.room, 'the room that the view that left still holds').toBe('')
    const left = await page.evaluate(() => ({
      holders: document.querySelectorAll('[style*="--setup-bar-room"]').length,
      padding: getComputedStyle(document.documentElement).scrollPaddingBottom,
      margin: getComputedStyle(document.querySelector('main') ?? document.body).scrollMarginBottom
    }))
    expect(left.holders, 'elements that still hold the room').toBe(0)
    expect(left.padding, 'the scroll padding after the view is left').toBe('auto')
    // The page keeps the 6 px for the focus ring at the foot of every view (`components.css`), and
    // nothing of the setup bar's room: the bar's height and the gap would read far more.
    expect(left.margin, 'the scroll margin after the view is left').toBe('6px')
  })

  test('measures the room under the setup bar again after a small change of the text size that leaves the bar content box as it was', async ({
    page
  }) => {
    // The room is the bar's whole box and the gap above it, and a small change of the text size moves
    // the bar's padding and the gap while both controls stay at their least height: the bar's content
    // box, which the page's observer would report, is the same before and after.
    await openForBar(page, 'capabilities', 390, 844, 1)
    const read = (): Promise<{ held: number; bar: number; content: number; gap: number }> =>
      page.evaluate(() => {
        const bar = document.querySelector('.setup-controls')
        const setup = document.querySelector('.setup')
        if (!bar || !setup) throw new Error('the setup view is not on the page')
        const style = getComputedStyle(bar)
        const inside = ['paddingTop', 'paddingBottom', 'borderTopWidth', 'borderBottomWidth'].reduce(
          (sum, name) => sum + parseFloat(style[name as 'paddingTop']),
          0
        )
        const bounds = bar.getBoundingClientRect().height
        return {
          held: parseFloat(getComputedStyle(setup).getPropertyValue('--setup-bar-room')),
          bar: bounds,
          content: bounds - inside,
          gap: parseFloat(getComputedStyle(setup).rowGap)
        }
      })
    const wait = async (ratio: number): Promise<void> => {
      await page.evaluate((value) => {
        document.documentElement.style.setProperty('--text-scale', String(value))
      }, ratio)
      await settled(page)
      await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))))
    }
    const before = await read()
    expect(before.held, 'the room at the ordinary size').toBeCloseTo(before.bar + before.gap, 0)
    for (const ratio of [1.05, 1]) {
      await wait(ratio)
      const after = await read()
      if (ratio === 1) {
        expect(after.held, 'the room back at the ordinary size').toBeCloseTo(before.bar + before.gap, 0)
        continue
      }
      expect(after.content, `the bar's content box at ${String(ratio)} times the text size`).toBeCloseTo(before.content, 1)
      expect(after.bar + after.gap, `the bar and the gap at ${String(ratio)} times the text size`).toBeGreaterThan(
        before.bar + before.gap + 0.5
      )
      expect(after.held, `the room at ${String(ratio)} times the text size`).toBeCloseTo(after.bar + after.gap, 0)
    }
  })

  // The room above a control that takes focus, read by its value: the top bar's own height and the
  // ring where that bar lies over the page, which it does at 720 points and below, measured again
  // when the bar's height changes with the text size; the ring alone where the bar scrolls away with
  // the page and the shell holds no room at all.
  test('keeps the room under the top bar above a control that takes focus, measured from the bar, in a narrow window and in no wide one', async ({
    page
  }) => {
    const read = (): Promise<{ margin: number; bar: number; sticky: boolean; held: string }> =>
      page.evaluate(() => {
        const control = document.querySelector('.setup .setup-step')
        const topBar = document.querySelector('.topbar')
        const workspace = document.querySelector('.workspace')
        if (!control || !topBar || !(workspace instanceof HTMLElement)) throw new Error('the setup view is not on the page')
        return {
          margin: parseFloat(getComputedStyle(control).scrollMarginTop),
          bar: topBar.getBoundingClientRect().height,
          sticky: getComputedStyle(topBar).position === 'sticky',
          held: workspace.style.getPropertyValue('--workspace-bar-room')
        }
      })
    const frames = (): Promise<unknown> =>
      page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))))
    for (const width of [480, 600, 720] as const) {
      await openForBar(page, 'capabilities', width, SHELL_HEIGHT, 1)
      await frames()
      const before = await read()
      expect(before.sticky, `${String(width)} wide: the top bar lies over the page`).toBe(true)
      expect(
        before.margin,
        `${String(width)} wide: the room above a control that takes focus (the bar ${before.bar.toFixed(1)} px, the ring ${String(FOCUS_RING_ROOM)} px)`
      ).toBeCloseTo(before.bar + FOCUS_RING_ROOM, 1)
      // The bar's height follows the text size, and the room follows the bar, in both directions.
      for (const ratio of [LARGEST, 1]) {
        await page.evaluate((value) => {
          document.documentElement.style.setProperty('--text-scale', String(value))
        }, ratio)
        await settled(page)
        await frames()
        const after = await read()
        if (ratio !== 1) {
          expect(after.bar, `${String(width)} wide: the top bar's height at the largest text size`).toBeGreaterThan(before.bar + 0.5)
        }
        expect(
          after.margin,
          `${String(width)} wide, text at ${String(ratio)} times: the room above a control that takes focus (the bar ${after.bar.toFixed(1)} px, the ring ${String(FOCUS_RING_ROOM)} px)`
        ).toBeCloseTo(after.bar + FOCUS_RING_ROOM, 1)
      }
    }
    // The sidebar stands beside the page from 721 points: the bar scrolls away with the page and
    // keeps nothing of it, so the shell holds no room and a control keeps its ring alone.
    await page.setViewportSize({ width: SHELL_NARROW + 1, height: SHELL_HEIGHT })
    await frames()
    const wide = await read()
    expect(wide.sticky, 'the top bar scrolls away with the page at 721 wide').toBe(false)
    expect(wide.held, 'the room that the shell holds at 721 wide').toBe('')
    expect(wide.margin, 'the room above a control that takes focus at 721 wide').toBeCloseTo(FOCUS_RING_ROOM, 1)
  })

  test('draws in both colour modes from the same tokens', async ({ page }) => {
    await openSetup(page)
    await step(page, 'capabilities')
    for (const mode of ['light', 'dark'] as const) {
      await page.evaluate((next) => {
        document.documentElement.dataset.theme = next
      }, mode)
      const background = await page.evaluate(
        () => getComputedStyle(document.body).backgroundColor
      )
      expect(background).not.toBe('rgba(0, 0, 0, 0)')
      await capture(page, `setup-${mode}-03.29`)
    }
  })

  test('does not animate a step the keyboard moved to', async ({ page }) => {
    await openSetup(page)
    // The step is reached from the keyboard, so nothing about this change came from a pointer.
    await page.getByTestId('setup-step-permissions').focus()
    await page.keyboard.press('Enter')
    await page.getByTestId('setup-panel-permissions').waitFor()
    await expect(page.locator('html')).toHaveAttribute('data-input', 'keyboard')
    const duration = await page
      .getByTestId('setup-panel-permissions')
      .evaluate((node) => getComputedStyle(node).animationDuration)
    expect(duration).toBe('0s')

    // And a pointer-driven step gets its arrival back.
    await page.getByTestId('setup-step-host').click()
    await page.getByTestId('setup-panel-host').waitFor()
    await expect(page.locator('html')).toHaveAttribute('data-input', 'pointer')
  })
})
