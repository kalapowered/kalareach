/**
 * The states of a phone's session screen, drawn at the default text on a phone 390 by 844 and at the
 * largest text on a small one 320 by 568, for a person to look at. Each picture is printed into the
 * run's log between `PNG-BEGIN <name>` and `PNG-END`, as base64 text, since the run is not on the
 * machine that looks at it.
 */

import { expect, test, type Page } from './page-errors'

import { withSystemTextScale } from './phone-sizes'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** The two sizes that every state is drawn at. */
const LOOKS = [
  { name: 'default-390x844', width: 390, height: 844, scale: 1 },
  { name: 'largest-320x568', width: 320, height: 568, scale: 53 / 17 }
] as const

/** Prints the page as a picture into the log, under `name`. */
async function picture(page: Page, name: string): Promise<void> {
  // A picture is of the state after its transitions: a finite one is taken to its end first.
  const bytes = (await page.screenshot({ animations: 'disabled' })) as unknown as {
    toString: (encoding: string) => string
  }
  const text = bytes.toString('base64')
  const lines: string[] = text.match(/.{1,200}/g) ?? []
  console.log(`PNG-BEGIN ${name}\n${lines.join('\n')}\nPNG-END`)
}

for (const look of LOOKS) {
  for (const scheme of ['light', 'dark'] as const) {
    const at = (state: string): string => `p0-${state}-${look.name}-${scheme}`

    test(`draws the chat, the terminal, the output and the way in to it, ${look.name}, ${scheme}`, async ({ page }) => {
      await page.emulateMedia({ colorScheme: scheme })
      await withSystemTextScale(page, look.scale)
      await page.setViewportSize({ width: look.width, height: look.height })
      await page.goto(`/harness.html?surface=ios&session=${SESSION}`)
      await expect(page.getByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
      await expect(page.getByTestId('mobile-conversation')).toBeVisible()
      await picture(page, at('chat'))
      await page.getByRole('tab', { name: 'Terminal' }).click()
      await expect(page.getByTestId('mobile-terminal-line').first()).toBeVisible()
      await picture(page, at('terminal'))
      await page.getByRole('button', { name: 'More keys and options' }).click()
      await expect(page.getByTestId('tray-output')).toBeVisible()
      await picture(page, at('terminal-tray'))
      await page.getByTestId('tray-output').click()
      await expect(page.getByTestId('retained-output')).toBeVisible()
      await picture(page, at('output'))
    })
  }

  test(`draws the conversation while the host's answer is waited for, with both views offered, ${look.name}`, async ({
    page
  }) => {
    await withSystemTextScale(page, look.scale)
    await page.setViewportSize({ width: look.width, height: look.height })
    await page.goto('/harness.html?surface=ios&tab=sessions')
    await page.waitForSelector('.m-shell')
    // A read that never answers keeps the first decision waiting.
    await page.evaluate((session) => {
      window.krTestHost?.records.setConversation(session, 'silent')
    }, SESSION)
    await page.getByRole('button', { name: /Session 1/ }).click()
    // The session opens on its conversation while the answer is waited for: no view of the terminal stands in its place.
    await expect(page.getByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
    await expect(page.getByRole('tab', { name: 'Terminal' })).toBeVisible()
    await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'semantic')
    await expect(page.getByTestId('terminal-unavailable')).toHaveCount(0)
    await picture(page, `p0-waiting-${look.name}-light`)
  })

  test(`draws a terminal that stands alone, ${look.name}`, async ({ page }) => {
    await withSystemTextScale(page, look.scale)
    await page.setViewportSize({ width: look.width, height: look.height })
    await page.goto('/harness.html?surface=ios&tab=attention')
    const working = await page.evaluate(() => {
      const added = window.krTestHost?.addWorkingSession() ?? ''
      document.dispatchEvent(new Event('visibilitychange'))
      return added
    })
    await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: /^Sessions/ }).click()
    await page.locator(`.pl-row[data-session="${working}"]`).click()
    // A session with no agent opens on its conversation, with the switch drawn; the terminal is the person's press.
    await expect(page.getByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
    await page.getByRole('tab', { name: 'Terminal' }).click()
    await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
    await expect(page.getByTestId('mobile-terminal-line').first()).toBeVisible()
    await picture(page, `p0-terminal-alone-${look.name}-light`)
  })

  test(`draws the bar and the switch when the screen throws, ${look.name}`, async ({ page }) => {
    await withSystemTextScale(page, look.scale)
    await page.setViewportSize({ width: look.width, height: look.height })
    await page.goto(`/harness.html?surface=android&session=${SESSION}&break=session`)
    await expect(page.getByTestId('screen-fault')).toBeVisible()
    await picture(page, `p0-fault-android-${look.name}-light`)
  })
}
