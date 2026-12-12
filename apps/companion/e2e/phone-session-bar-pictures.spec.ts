/**
 * Pictures of the session's own bar with its control for the session's actions, for a person to look at:
 * a session with an agent, a session with none (it opens on its conversation), the keyboard up, and the sheet
 * of actions open, each at the two phone sizes in the light and in the dark. Every session draws its switch
 * row. Each picture is taken
 * when no animation or transition runs. The pictures are for a person's eye and prove nothing alone: before
 * each one the case asserts the one visible fact that the picture's name claims.
 */

import { expect, test, type Page } from './page-errors'

import { screenshotPath } from './evidence'
import { keyboard } from './keyboard'
import { SCREENS } from './phone-sizes'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** How much of the screen the keyboard covers, on a phone of each width. */
const COVERED = { 390: 336, 320: 260 } as const

/** Takes the picture once no animation or transition runs and two frames have passed. */
async function picture(page: Page, name: string, width: number, height: number, scheme: string): Promise<void> {
  await expect.poll(() => page.evaluate(() => document.getAnimations().length)).toBe(0)
  await page.evaluate(
    () =>
      new Promise<void>((done) => {
        requestAnimationFrame(() => {
          requestAnimationFrame(() => {
            done()
          })
        })
      })
  )
  await page.screenshot({
    path: screenshotPath(
      `kr-phone-session-bar-${name}-${String(width)}x${String(height)}-${scheme}-${test.info().project.name}`
    )
  })
}

/** Opens the session of the host that serves a conversation, where an agent runs. */
async function openWithAgent(page: Page, width: number, height: number, scheme: 'light' | 'dark'): Promise<void> {
  await page.emulateMedia({ colorScheme: scheme })
  await page.setViewportSize({ width, height })
  await page.goto(`/harness.html?surface=ios&session=${SESSION}`)
  await expect(page.getByRole('tablist', { name: 'Session view' })).toHaveCount(1)
}

/** Opens a session where no agent runs, from the list: it opens on its conversation, with the switch row drawn. */
async function openWithoutAgent(page: Page, width: number, height: number, scheme: 'light' | 'dark'): Promise<void> {
  await page.emulateMedia({ colorScheme: scheme })
  await page.setViewportSize({ width, height })
  await page.goto('/harness.html?surface=ios&tab=attention')
  const working = await page.evaluate(() => {
    const added = window.krTestHost?.addWorkingSession() ?? ''
    document.dispatchEvent(new Event('visibilitychange'))
    return added
  })
  expect(working).not.toBe('')
  await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: /^Sessions/ }).click()
  await page.locator(`.pl-row[data-session="${working}"]`).click()
  await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'semantic')
  await expect(page.getByRole('tablist', { name: 'Session view' })).toHaveCount(1)
}

/** The control for the session's actions, in the session's own bar. */
function actionsOf(page: Page): ReturnType<Page['locator']> {
  return page.locator('.m-sessionbar').getByRole('button', { name: 'Session actions' })
}

for (const scheme of ['light', 'dark'] as const) {
  for (const { width, height } of SCREENS) {
    test(`draws the session's bar with its actions beside a switch row where an agent runs, ${String(width)} by ${String(height)}, ${scheme}`, async ({
      page
    }) => {
      await openWithAgent(page, width, height, scheme)
      await expect(actionsOf(page)).toBeVisible()
      await picture(page, 'with-agent', width, height, scheme)
    })

    test(`draws the session's bar with its actions beside a switch row where no agent runs, ${String(width)} by ${String(height)}, ${scheme}`, async ({
      page
    }) => {
      await openWithoutAgent(page, width, height, scheme)
      await expect(actionsOf(page)).toBeVisible()
      await picture(page, 'no-agent', width, height, scheme)
    })

    test(`draws the session's bar with its actions while the keyboard is up, ${String(width)} by ${String(height)}, ${scheme}`, async ({
      page
    }) => {
      await openWithAgent(page, width, height, scheme)
      await page.getByRole('tab', { name: 'Terminal' }).click()
      await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
      await page.getByRole('switch', { name: 'Take control' }).click()
      await expect(page.getByRole('switch', { name: 'Take control', checked: true })).toBeVisible()
      await page.getByLabel('Type to the program').focus()
      await keyboard(page, COVERED[width])
      await expect(actionsOf(page)).toBeInViewport({ ratio: 1 })
      await picture(page, 'keyboard-up', width, height, scheme)
    })

    test(`draws the sheet of the session's actions open over its bar, ${String(width)} by ${String(height)}, ${scheme}`, async ({
      page
    }) => {
      await openWithAgent(page, width, height, scheme)
      await actionsOf(page).click()
      await expect(page.getByRole('dialog', { name: 'Session actions' })).toBeVisible()
      await expect(page.getByRole('button', { name: 'Close session', exact: true })).toBeVisible()
      await picture(page, 'sheet-open', width, height, scheme)
    })
  }
}
