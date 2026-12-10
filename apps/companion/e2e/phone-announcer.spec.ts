/**
 * A phone's session screen says each fact to a screen reader once: whatever forces the fact, the
 * live regions of the screen hold exactly one paragraph for it, and none before it.
 */

import { expect, test, type Page } from './page-errors'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

const LIVE = '[aria-live]:not([aria-live="off"]), [role="status"], [role="alert"], [role="log"]'

/**
 * Every paragraph that a live region of the page holds, as the words a screen reader is told. What
 * the host streams into the view is the view's own content and is not counted: it is not an
 * announcement of the screen. Nor is the terminal dock's status line, which states what the
 * terminal view shows and belongs to the dock.
 */
async function paragraphsSaid(page: Page): Promise<string[]> {
  return await page.evaluate((live) => {
    const regions = Array.from(document.querySelectorAll<HTMLElement>(live)).filter(
      (region) =>
        region.closest('.ms-view, .ms-thin') === null && (region.parentElement?.closest(live) ?? null) === null
    )
    const said: string[] = []
    for (const region of regions) {
      const paragraphs = Array.from(region.querySelectorAll('p')).map((each) => each.textContent ?? '')
      for (const words of paragraphs.length > 0 ? paragraphs : [region.textContent ?? '']) {
        if (words.trim() !== '') said.push(words.trim())
      }
    }
    return said
  }, LIVE)
}

async function openSession(page: Page): Promise<void> {
  await page.setViewportSize({ width: 390, height: 844 })
  await page.goto(`/harness.html?surface=ios&session=${SESSION}`)
  await expect(page.getByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
  await expect(page.getByTestId('mobile-conversation')).toBeVisible()
}

test('a loss of contact is said once, and nothing was said before it', async ({ page }) => {
  await openSession(page)
  expect(await paragraphsSaid(page), 'live paragraphs at rest').toEqual([])
  await page.evaluate(() => {
    window.krTestHost?.setConnected(false)
  })
  await expect
    .poll(async () => (await paragraphsSaid(page)).length, { message: 'live paragraphs after contact was lost' })
    .toBe(1)
})

// The host's words for a refusal of the send: the reason that it gives for suspending the agent's messages.
const REFUSAL = 'The agent is waiting for a decision.'

test('a refused send is said in one live paragraph, and said again when it is refused again', async ({ page }) => {
  await openSession(page)
  const field = page.getByLabel('Message this session')
  // The name is matched whole: the control beside it, 'More ways to send', holds the word too.
  const send = page.getByRole('button', { name: 'Send', exact: true })
  await field.fill('Go on.')
  await expect(send).toBeEnabled()
  // The screen offers Send from what it last read of the agent. Its next reads are held, so it still
  // offers Send when the host has suspended the agent's messages, and the host refuses the send.
  await page.evaluate(
    ({ session, reason }) => {
      window.krTestHost?.hold('agentSnapshot')
      window.krTestHost?.records.suspend(session, reason)
    },
    { session: SESSION, reason: REFUSAL }
  )
  const refusals = async (): Promise<string[]> =>
    (await paragraphsSaid(page)).filter((words) => words.includes(REFUSAL))
  expect(await refusals(), 'live paragraphs about a refusal before the send').toEqual([])

  await send.click()
  try {
    await expect.poll(async () => (await refusals()).length, { message: 'live paragraphs about the refusal' }).toBe(1)
  } catch (failure) {
    // Name everything that the screen said, so a refusal said in other words is seen.
    throw new Error(`the refusal was not said once; the live paragraphs were ${JSON.stringify(await paragraphsSaid(page))}`, {
      cause: failure
    })
  }
  const [words] = await refusals()
  const first = await page.locator('[data-announcements] p', { hasText: words }).first().elementHandle()

  // What was written is still in the field: it is sent again and refused again, and the same words
  // are a new fact, a paragraph of their own that replaces the first and is still the only one.
  await expect(field).toHaveValue('Go on.')
  await expect(send).toBeEnabled()
  await send.click()
  await expect
    .poll(async () => await first.evaluate((element) => element.isConnected), { message: 'the first paragraph is replaced' })
    .toBe(false)
  await expect.poll(refusals, { message: 'live paragraphs about the refusal, the second time' }).toEqual([words])
})

/**
 * Every paragraph that any live region of the page holds, the terminal dock's status line included (`paragraphsSaid`
 * leaves it out): a fact that two speakers say shows here as two paragraphs.
 */
async function everyParagraphSaid(page: Page): Promise<string[]> {
  return await page.evaluate((live) => {
    const regions = Array.from(document.querySelectorAll<HTMLElement>(live)).filter(
      (region) => region.closest('.ms-view') === null && (region.parentElement?.closest(live) ?? null) === null
    )
    const said: string[] = []
    for (const region of regions) {
      const paragraphs = Array.from(region.querySelectorAll('p')).map((each) => each.textContent ?? '')
      for (const words of paragraphs.length > 0 ? paragraphs : [region.textContent ?? '']) {
        if (words.trim() !== '') said.push(words.trim())
      }
    }
    return said
  }, LIVE)
}

test('control revoked by the host is said once by every live region, the status line’s included', async ({ page }) => {
  await openSession(page)
  await page.getByRole('tab', { name: 'Terminal' }).click()
  await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
  await page.getByRole('switch', { name: 'Take control' }).click()
  await expect(page.getByRole('switch', { name: 'Take control', checked: true })).toBeVisible()
  await expect.poll(async () => (await everyParagraphSaid(page)).length, { message: 'live paragraphs once control is taken' }).toBe(1)
  const reason = 'Another person has taken the control.'
  await page.evaluate((words) => {
    window.krTestHost?.terminalViews.at(-1)?.loseControl(words)
  }, reason)
  await expect(page.getByRole('switch', { name: 'Take control', checked: false })).toBeVisible()
  // The reason is on the screen for the eye.
  await expect(page.getByTestId('terminal-status')).toHaveText(reason)
  await expect
    .poll(async () => await everyParagraphSaid(page), { message: 'every live paragraph after control was revoked' })
    .toEqual(['Control of the terminal ended.'])
})

test('control taken is said once and control ended is said once, in the same one paragraph', async ({ page }) => {
  await openSession(page)
  await page.getByRole('tab', { name: 'Terminal' }).click()
  await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
  expect(await paragraphsSaid(page), 'live paragraphs at rest').toEqual([])

  await page.getByRole('switch', { name: 'Take control' }).click()
  await expect(page.getByRole('switch', { name: 'Take control', checked: true })).toBeVisible()
  await expect
    .poll(async () => (await paragraphsSaid(page)).length, { message: 'live paragraphs after control was taken' })
    .toBe(1)
  const taken = await paragraphsSaid(page)

  await page.getByRole('switch', { name: 'Take control', checked: true }).click()
  await expect(page.getByRole('switch', { name: 'Take control', checked: false })).toBeVisible()
  await expect
    .poll(async () => (await paragraphsSaid(page)).length, { message: 'live paragraphs after control ended' })
    .toBe(1)
  expect(await paragraphsSaid(page), 'what is said once control has ended replaces what was said when it was taken').not.toEqual(taken)
})
