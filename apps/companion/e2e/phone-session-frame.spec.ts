/**
 * The frame of a phone's session screen: its own bar, no tab bar, a way back to where the person
 * came from, a bar that survives the screen throwing, and one height whether a state is drawn or not.
 *
 * Every case reads the page as drawn, after the layout has settled, and finds a control by its role
 * and name. None waits on a fixed time or rests on a press giving a control the focus.
 */

import { expect, test, type Page } from './page-errors'

import { SCREENS, TARGET, TEXTS, withSystemTextScale } from './phone-sizes'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** Whether a touch at the centre of `selector`'s element reaches that element, and its size. */
function touched(page: Page, selector: string): Promise<{ reached: boolean; width: number; height: number }> {
  return page.locator(selector).first().evaluate((element) => {
    const box = element.getBoundingClientRect()
    const hit = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2)
    return { reached: hit !== null && element.contains(hit), width: box.width, height: box.height }
  })
}

for (const surface of ['ios', 'android'] as const) {
  for (const screen of SCREENS) {
    for (const text of TEXTS) {
      test(`a session has its own bar and no tab bar on ${surface}, ${screen.name}, ${text.name}`, async ({ page }) => {
        await withSystemTextScale(page, text.scale)
        await page.setViewportSize({ width: screen.width, height: screen.height })
        await page.goto(`/harness.html?surface=${surface}&session=${SESSION}`)
        await expect(page.locator('.m-session')).toBeVisible()

        await expect(page.locator('.m-tabbar'), 'a session has no tab bar').toHaveCount(0)
        await expect(page.locator('.m-topbar'), 'one bar stands over the session').toHaveCount(1)
        await expect(page.getByRole('heading', { level: 1 }), 'one heading of level 1').toHaveCount(1)
        await expect(page.getByRole('heading', { level: 1, name: 'Session' })).toBeVisible()

        // The way back and the settings are the platform's target in both dimensions and take a touch at their centre.
        const back = await touched(page, '.m-topbar .m-back')
        const settings = await touched(page, '.m-topbar button[aria-label="Settings"]')
        for (const [name, control] of [
          ['the way back', back],
          ['the settings', settings]
        ] as const) {
          expect(control.reached, `a touch at the centre of ${name} reaches it`).toBe(true)
          expect(control.width, `${name} is as wide as a target`).toBeGreaterThanOrEqual(TARGET[surface] - 0.5)
          expect(control.height, `${name} is as tall as a target`).toBeGreaterThanOrEqual(TARGET[surface] - 0.5)
        }
        await expect(page.getByRole('button', { name: /^Back to sessions/ })).toBeVisible()
      })
    }
  }
}

test('the way back leads to the list that the session was opened from', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 })
  await page.goto('/harness.html?surface=ios&tab=sessions')
  await page.getByRole('button', { name: /Session 1/ }).click()
  await expect(page.locator('.m-session')).toBeVisible()
  await page.getByRole('button', { name: /^Back to sessions/ }).click()
  await expect(page.getByRole('heading', { level: 1, name: 'Sessions' })).toBeVisible()
  await expect(page.locator('.m-session')).toHaveCount(0)
})

test('the way back leads to Needs you where the session was opened from there, and carries the count', async ({
  page
}) => {
  await page.setViewportSize({ width: 390, height: 844 })
  await page.goto('/harness.html?surface=ios&tab=attention')
  await page.getByRole('button', { name: /^Open terminal/ }).first().click()
  await expect(page.locator('.m-session')).toBeVisible()
  const back = page.getByRole('button', { name: /^Back to Needs you/ })
  await expect(back).toBeVisible()
  // What waits for the person is on the way back: a number on its corner and in its name.
  const mark = page.getByTestId('waiting-mark')
  await expect(mark).toBeVisible()
  const count = (await mark.textContent()) ?? ''
  await expect(back).toHaveAccessibleName(`Back to Needs you, ${count} waiting for you`)
  await back.click()
  await expect(page.getByRole('heading', { level: 1, name: 'Needs you' })).toBeVisible()
})

test('the system’s back on Android leads where the way back leads', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 })
  await page.goto('/harness.html?surface=android&tab=sessions')
  await page.getByRole('button', { name: /Session 1/ }).click()
  await expect(page.locator('.m-session')).toBeVisible()
  await page.goBack()
  await expect(page.getByRole('heading', { level: 1, name: 'Sessions' })).toBeVisible()
})

for (const surface of ['ios', 'android'] as const) {
  test(`the bar stands and its controls work when the screen throws, on ${surface}`, async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 844 })
    await page.goto(`/harness.html?surface=${surface}&session=${SESSION}&break=session`)
    await expect(page.getByTestId('screen-fault')).toBeVisible()
    await expect(page.locator('.m-topbar')).toHaveCount(1)
    await expect(page.getByRole('heading', { level: 1, name: 'Session' })).toBeVisible()
    await page.getByRole('button', { name: 'Settings' }).click()
    await expect(page.getByRole('dialog', { name: 'Settings' })).toBeVisible()
    await page.keyboard.press('Escape')
    await expect(page.getByRole('dialog', { name: 'Settings' })).toHaveCount(0)
    await page.getByRole('button', { name: /^Back to sessions/ }).click()
    await expect(page.getByRole('heading', { level: 1, name: 'Sessions' })).toBeVisible()
  })
}

test('the bar keeps one height whether a state is drawn under its title or not', async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 568 })
  await withSystemTextScale(page, TEXTS[1].scale)
  await page.goto(`/harness.html?surface=ios&session=${SESSION}`)
  const bar = page.locator('.m-topbar')
  await expect(bar).toBeVisible()
  const pill = bar.getByTestId('status-pill')
  await expect(pill, 'the session’s own read gives the bar a state').toBeVisible()
  const drawn = await bar.evaluate((element) => element.getBoundingClientRect().height)
  await pill.evaluate((element) => {
    element.style.display = 'none'
  })
  const left = await bar.evaluate((element) => element.getBoundingClientRect().height)
  expect(left, 'the line under the title is kept where no state is drawn').toBeCloseTo(drawn, 0)
})
