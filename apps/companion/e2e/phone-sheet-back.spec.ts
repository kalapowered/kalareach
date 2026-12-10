/**
 * The platform's Back on the phone's sheets: it closes the sheet that is on top and nothing else.
 *
 * The sheet that starts a session and a session's sheet of actions each hold one history entry while
 * they are open. A Back closes that sheet and leaves the place or the session where it is; a sheet
 * closed by its own cross takes its entry away, so that the next Back is the place's own; and while
 * the host is being asked its own controls are held, but a Back still closes the sheet, and the answer
 * is said in passing.
 *
 * It runs on the Android surface at 390 by 844 and at 320 by 568. The scripted host stands in for
 * native code.
 */

import { expect, test, type Page } from './page-errors'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

const SIZES = [
  { name: '390 by 844', width: 390, height: 844 },
  { name: '320 by 568', width: 320, height: 568 }
] as const

type Size = (typeof SIZES)[number]

/** What kind of entry the page stands on, as the history holds it. */
function entryKind(page: Page): Promise<string | undefined> {
  return page.evaluate(() => (window.history.state as { kr?: string } | null)?.kr)
}

/** Waits until the sheet has stopped moving: its top has not changed for five frames. */
async function settled(page: Page): Promise<void> {
  await page.evaluate(
    () =>
      new Promise<void>((resolve) => {
        let last = Number.NaN
        let still = 0
        const look = (): void => {
          const top = document.querySelector('[data-testid="sheet"]')?.getBoundingClientRect().top ?? Number.NaN
          still = top === last ? still + 1 : 0
          last = top
          if (still >= 5) resolve()
          else requestAnimationFrame(look)
        }
        requestAnimationFrame(look)
      })
  )
}

/** The sessions place of the phone. */
async function openPlace(page: Page, size: Size): Promise<void> {
  await page.setViewportSize({ width: size.width, height: size.height })
  await page.goto('/harness.html?surface=android&tab=sessions')
  await page.waitForSelector('.m-shell')
}

/** A session, on its terminal with the person in control. */
async function openSession(page: Page, size: Size): Promise<void> {
  await page.setViewportSize({ width: size.width, height: size.height })
  await page.goto(`/harness.html?surface=android&session=${SESSION}`)
  await page.waitForFunction(() => window.krTestHost !== undefined)
  await page.getByRole('tab', { name: 'Terminal' }).click()
  await page.getByRole('switch', { name: 'Take control' }).click()
  await expect(page.getByRole('switch', { name: 'Take control', checked: true })).toBeVisible()
}

/** Opens the sheet that starts a session, and waits until it is at rest. */
async function openNewSession(page: Page): Promise<void> {
  await page.getByTestId('new-session-control').click()
  await expect(page.getByTestId('sheet')).toHaveAttribute('data-open', 'true')
  await settled(page)
}

/** Opens a session's sheet of actions, and waits until it is at rest. */
async function openActions(page: Page): Promise<void> {
  await page.getByRole('button', { name: 'Session actions' }).click()
  await expect(page.getByRole('dialog', { name: 'Session actions' })).toBeVisible()
  await settled(page)
}

for (const size of SIZES) {
  test.describe(`the platform's Back on the phone's sheets, ${size.name}`, () => {
    test('closes the sheet that starts a session, and the place stays', async ({ page }) => {
      await openPlace(page, size)
      await openNewSession(page)
      await page.goBack()
      await expect(page.getByTestId('sheet')).toHaveCount(0, { timeout: 3_000 })
      await expect(page.getByRole('heading', { level: 1 })).toHaveText('Sessions')
      await expect(page.getByTestId('new-session-control')).toBeVisible()
    })

    test('closes a session’s sheet of actions, and the session stays', async ({ page }) => {
      await openSession(page, size)
      await openActions(page)
      await page.goBack()
      await expect(page.getByTestId('sheet')).toHaveCount(0, { timeout: 3_000 })
      await expect(page.locator('.m-session')).toBeVisible()
      await expect(page.getByRole('button', { name: 'Session actions' })).toBeVisible()
    })

    test('takes the entry away when the cross closes the sheet that starts a session', async ({ page }) => {
      await openPlace(page, size)
      await openNewSession(page)
      expect(await entryKind(page), 'the open sheet holds an entry').toBe('sheet')
      await page.getByRole('button', { name: 'Close new session' }).click()
      await expect(page.getByTestId('sheet')).toHaveCount(0, { timeout: 3_000 })
      await expect.poll(() => entryKind(page), { message: 'no stray entry stays' }).not.toBe('sheet')
    })

    test('takes the entry away when the cross closes the actions, and the next Back is the session’s own', async ({
      page
    }) => {
      await openSession(page, size)
      await openActions(page)
      expect(await entryKind(page), 'the open sheet holds an entry').toBe('sheet')
      await page.getByRole('button', { name: 'Dismiss the actions' }).click()
      await expect(page.getByTestId('sheet')).toHaveCount(0, { timeout: 3_000 })
      await expect.poll(() => entryKind(page), { message: 'the session’s own entry stands again' }).toBe('place')
      await page.goBack()
      await expect(page.getByRole('heading', { level: 1 })).toHaveText('Sessions')
    })

    test('closes the sheet that starts a session on a Back while the host is asked, and the place stays, and the answer is said in passing', async ({
      page
    }) => {
      await openPlace(page, size)
      await page.evaluate(() => {
        window.krTestHost?.withDefaultShell('managed', 'default')
        window.krTestHost?.withCreateAnswer('held')
      })
      await openNewSession(page)
      await page.getByTestId('sheet').getByRole('button', { name: 'Start' }).click()
      await expect(page.getByRole('button', { name: 'Starting…' })).toBeVisible()
      await expect(page.getByRole('button', { name: 'Close new session' })).toBeDisabled()

      await page.goBack()
      await expect(page.getByTestId('sheet')).toHaveCount(0, { timeout: 3_000 })
      await expect(page.getByRole('heading', { level: 1 })).toHaveText('Sessions')
      await expect.poll(() => entryKind(page), { message: 'no entry of the sheet is put back' }).not.toBe('sheet')

      // The answer comes after the person left the sheet: one message says it, the place stays, and
      // nothing was sent again.
      await page.evaluate(() => {
        window.krTestHost?.answerHeldCreates()
      })
      await expect(page.getByText(/^Session \d+ started\.$/).first()).toBeVisible()
      await expect(page.getByRole('heading', { level: 1 })).toHaveText('Sessions')
      await expect(page.locator('.m-session')).toHaveCount(0)
      expect(await page.evaluate(() => window.krTestHost?.sessionCreates.length)).toBe(1)
    })

    test('closes a session’s sheet of actions on a Back while a close is on its way, and the answer is said in passing', async ({
      page
    }) => {
      await openSession(page, size)
      await page.evaluate(() => {
        window.krTestHost?.withCloseAnswer('held')
      })
      await openActions(page)
      await page.getByRole('button', { name: 'Close session' }).click()
      await page.getByTestId('close-session-confirm').click()
      await expect(page.getByRole('button', { name: 'Dismiss the question' })).toBeDisabled()

      await page.goBack()
      await expect(page.getByTestId('sheet')).toHaveCount(0, { timeout: 3_000 })
      await expect.poll(() => entryKind(page), { message: 'no entry of the sheet is put back' }).not.toBe('sheet')

      // The answer comes after the person left the sheet: one message says the session closed.
      await page.evaluate(() => {
        window.krTestHost?.answerHeldCloses()
      })
      await expect(page.getByText(/^Session \d+ closed\.$/).first()).toBeVisible()
    })
  })
}
