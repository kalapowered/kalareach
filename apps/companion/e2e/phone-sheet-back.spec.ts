/**
 * The platform's Back on the phone's sheets: it closes the sheet that is on top and nothing else.
 *
 * The page holds no history entry for a sheet. The platform's Back reaches it as an event of the host
 * port, which the scripted host sends here as the native side does on Android, and closes the sheet
 * that is on top and leaves the place or the session where it is; a sheet closed by its own cross
 * leaves nothing behind, so that the next Back is the place's own, and a Back with no sheet and no
 * place to leave asks the host to move the application to the background. While the host is being
 * asked the sheet's own controls are held, but a Back still closes the sheet, and the answer is said
 * in passing.
 *
 * It runs on the Android surface at 390 by 844 and at 320 by 568. The scripted host stands in for
 * native code.
 */

import { PRESENTATION_DEADLINE } from './bounds'
import { expect, test, type Page } from './page-errors'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

const SIZES = [
  { name: '390 by 844', width: 390, height: 844 },
  { name: '320 by 568', width: 320, height: 568 }
] as const

type Size = (typeof SIZES)[number]

/** Sends the platform's Back to the page, as the native side does on Android. */
async function pressBack(page: Page): Promise<void> {
  await page.evaluate(() => {
    window.krTestHost?.pressBack()
  })
}

/** How many times the page asked the host to move the application to the background. */
function leaves(page: Page): Promise<number | undefined> {
  return page.evaluate(() => window.krTestHost?.appLeft.count)
}

test('each Android first launch handles Back once after a page replacement', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 })
  await page.goto('/harness.html?surface=android&first_run=1&scan=both')
  const enter = page.getByRole('button', { name: 'Enter code' })
  const field = page.getByTestId('code-input')
  for (let load = 0; load < 3; load++) {
    if (load > 0) await page.reload()
    await enter.click()
    await expect(field).toBeFocused()
    await pressBack(page)
    await expect(enter, 'Back closes the code page').toBeVisible()
    await expect(field).toHaveCount(0)
    expect(await leaves(page), 'The page consumes one Back').toBe(0)
    await pressBack(page)
    expect(await leaves(page), 'One Back at the root backgrounds the app once').toBe(1)
    expect(await page.evaluate(() => window.krTestHost?.startedCodes)).toEqual([])
  }
})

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
  await page.waitForFunction(() => window.krTestHost !== undefined)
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
      await pressBack(page)
      await expect(page.getByTestId('sheet')).toHaveCount(0, { timeout: PRESENTATION_DEADLINE })
      await expect(page.getByRole('heading', { level: 1 })).toHaveText('Sessions')
      await expect(page.getByTestId('new-session-control')).toBeVisible()
      expect(await leaves(page), 'a Back that closed a sheet leaves nothing').toBe(0)
    })

    test('closes a session’s sheet of actions, and the session stays', async ({ page }) => {
      await openSession(page, size)
      await openActions(page)
      await pressBack(page)
      await expect(page.getByTestId('sheet')).toHaveCount(0, { timeout: PRESENTATION_DEADLINE })
      await expect(page.locator('.m-session')).toBeVisible()
      await expect(page.getByRole('button', { name: 'Session actions' })).toBeVisible()
      expect(await leaves(page), 'a Back that closed a sheet leaves nothing').toBe(0)
    })

    test('leaves nothing behind when the cross closes the sheet that starts a session, and the next Back leaves the application', async ({
      page
    }) => {
      await openPlace(page, size)
      await openNewSession(page)
      await page.getByRole('button', { name: 'Close new session' }).click()
      await expect(page.getByTestId('sheet')).toHaveCount(0, { timeout: PRESENTATION_DEADLINE })
      await pressBack(page)
      await expect.poll(() => leaves(page), { message: 'the Back is the place’s own: it leaves' }).toBe(1)
      await expect(page.getByRole('heading', { level: 1 })).toHaveText('Sessions')
    })

    test('leaves nothing behind when the cross closes the actions, and the next Back is the session’s own', async ({
      page
    }) => {
      await openSession(page, size)
      await openActions(page)
      await page.getByRole('button', { name: 'Dismiss the actions' }).click()
      await expect(page.getByTestId('sheet')).toHaveCount(0, { timeout: PRESENTATION_DEADLINE })
      await pressBack(page)
      await expect(page.getByRole('heading', { level: 1 })).toHaveText('Sessions')
      expect(await leaves(page), 'the session’s own Back is not a leave').toBe(0)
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

      await pressBack(page)
      await expect(page.getByTestId('sheet')).toHaveCount(0, { timeout: PRESENTATION_DEADLINE })
      await expect(page.getByRole('heading', { level: 1 })).toHaveText('Sessions')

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

      await pressBack(page)
      await expect(page.getByTestId('sheet')).toHaveCount(0, { timeout: PRESENTATION_DEADLINE })

      // The answer comes after the person left the sheet: one message says the session closed.
      await page.evaluate(() => {
        window.krTestHost?.answerHeldCloses()
      })
      await expect(page.getByText(/^Session \d+ closed\.$/).first()).toBeVisible()
    })
  })
}
