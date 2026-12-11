/**
 * A phone's session screen says each fact to a screen reader once: whatever forces the fact, the
 * live regions of the screen hold exactly one paragraph for it, and none before it.
 */

import { expect, test, type Page } from './page-errors'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

const LIVE = '[aria-live]:not([aria-live="off"]), [role="status"], [role="alert"], [role="log"]'

/**
 * The time that a second speaker has, after the first has been counted, to say its words: the announcer puts
 * words into its region in the commit that carries them and holds none back, so this is the margin for words that
 * follow in a later commit or a later answer of the host.
 */
const ANNOUNCER_SETTLE_MS = 300

/**
 * Every paragraph that a live region of the page holds, as the words a screen reader is told, with the region that
 * holds it and its ancestors. What the host streams into the view (`.ms-view`) is the view's own content and is not
 * counted: it is not an announcement of the screen. Every other live region is counted, the terminal dock's status
 * line included: a fact that two speakers say shows here as two paragraphs.
 */
async function liveParagraphs(page: Page): Promise<{ words: string; where: string }[]> {
  return await page.evaluate((live) => {
    const named = (element: Element): string => {
      const classes = element.getAttribute('class')
      const test = element.getAttribute('data-testid')
      return `${element.tagName.toLowerCase()}${classes === null || classes === '' ? '' : `.${classes.split(' ').join('.')}`}${test === null ? '' : `[${test}]`}`
    }
    const regions = Array.from(document.querySelectorAll<HTMLElement>(live)).filter(
      (region) => region.closest('.ms-view') === null && (region.parentElement?.closest(live) ?? null) === null
    )
    const said: { words: string; where: string }[] = []
    for (const region of regions) {
      const chain: string[] = []
      for (let up: Element | null = region; up !== null && chain.length < 4; up = up.parentElement) chain.push(named(up))
      const where = chain.join(' < ')
      const paragraphs = Array.from(region.querySelectorAll('p')).map((each) => each.textContent ?? '')
      for (const words of paragraphs.length > 0 ? paragraphs : [region.textContent ?? '']) {
        if (words.trim() !== '') said.push({ words: words.trim(), where })
      }
    }
    return said
  }, LIVE)
}

/** The words of every paragraph that a live region of the page holds. */
async function paragraphsSaid(page: Page): Promise<string[]> {
  return (await liveParagraphs(page)).map((each) => each.words)
}

/** The paragraphs of `now` that `standing` does not account for: each standing paragraph accounts for one of the same words. */
function newSince(standing: readonly string[], now: readonly string[]): string[] {
  const left = [...standing]
  const fresh: string[] = []
  for (const words of now) {
    const at = left.indexOf(words)
    if (at === -1) fresh.push(words)
    else left.splice(at, 1)
  }
  return fresh
}

/**
 * What the live regions hold before a fact is said. Only the terminal dock's status line may hold words then, its own
 * statement of how the view is shown, which is a fact of its own and one the line says once as the view opens; the
 * announcer's region holds nothing. The words that stand are what the paragraphs said after are counted against.
 */
async function standingAtRest(page: Page): Promise<string[]> {
  const standing = await liveParagraphs(page)
  expect(
    standing.filter((each) => !each.where.startsWith('p.ms-thin')).map((each) => each.words),
    `live paragraphs at rest outside the terminal dock's status line (${JSON.stringify(standing)})`
  ).toEqual([])
  const words = standing.map((each) => each.words)
  await expectSaidStays(page, words, 'live paragraphs at rest, a settled interval on')
  return words
}

/**
 * Waits until the page holds `count` live paragraphs beside those that `standing` holds, and where it does not names
 * every live paragraph with the region that holds it.
 */
async function expectParagraphs(page: Page, standing: readonly string[], count: number, message: string): Promise<void> {
  try {
    await expect.poll(async () => newSince(standing, await paragraphsSaid(page)).length, { message }).toBe(count)
  } catch (failure) {
    throw new Error(`${message}: the live paragraphs were ${JSON.stringify(await liveParagraphs(page))}, of which ${JSON.stringify(standing)} stood before`, {
      cause: failure
    })
  }
}

/**
 * Counts the live paragraphs AGAIN once the page has drawn two frames and the announcer's margin has passed, and wants the
 * same ones: a fact said twice, by a second speaker or by a repeat of the first, shows as a second paragraph by then.
 */
async function expectSaidStays(page: Page, said: readonly string[], message: string): Promise<void> {
  await page.evaluate(
    () =>
      new Promise<void>((resolve) => {
        requestAnimationFrame(() => {
          requestAnimationFrame(() => {
            resolve()
          })
        })
      })
  )
  await page.waitForTimeout(ANNOUNCER_SETTLE_MS)
  const later = await liveParagraphs(page)
  expect(
    later.map((each) => each.words),
    `${message} (the live paragraphs were ${JSON.stringify(later)})`
  ).toEqual(said)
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
  await expectParagraphs(page, [], 1, 'live paragraphs after contact was lost')
  await expectSaidStays(page, await paragraphsSaid(page), 'live paragraphs a settled interval after contact was lost')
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
  // The refusal is said once: a settled interval later the page holds the same paragraphs, none of them a second one about it.
  await expectSaidStays(page, await paragraphsSaid(page), 'live paragraphs a settled interval after the refusal')
  expect(await refusals(), 'live paragraphs about the refusal, a settled interval after it').toHaveLength(1)

  // What was written is still in the field: it is sent again and refused again, and the same words
  // are a new fact, a paragraph of their own that replaces the first and is still the only one.
  await expect(field).toHaveValue('Go on.')
  await expect(send).toBeEnabled()
  await send.click()
  await expect
    .poll(async () => await first.evaluate((element) => element.isConnected), { message: 'the first paragraph is replaced' })
    .toBe(false)
  await expect.poll(refusals, { message: 'live paragraphs about the refusal, the second time' }).toEqual([words])
  await expectSaidStays(page, await paragraphsSaid(page), 'live paragraphs a settled interval after the second refusal')
  expect(await refusals(), 'live paragraphs about the refusal, a settled interval after the second time').toEqual([words])
})

test('control revoked by the host is said once by every live region, the status line’s included', async ({ page }) => {
  await openSession(page)
  await page.getByRole('tab', { name: 'Terminal' }).click()
  await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
  const standing = await standingAtRest(page)
  await page.getByRole('switch', { name: 'Take control' }).click()
  await expect(page.getByRole('switch', { name: 'Take control', checked: true })).toBeVisible()
  await expectParagraphs(page, standing, 1, 'live paragraphs once control is taken')
  const reason = 'Another person has taken the control.'
  await page.evaluate((words) => {
    window.krTestHost?.terminalViews.at(-1)?.loseControl(words)
  }, reason)
  await expect(page.getByRole('switch', { name: 'Take control', checked: false })).toBeVisible()
  // The reason is on the screen for the eye.
  await expect(page.getByTestId('terminal-status')).toHaveText(reason)
  await expect
    .poll(async () => newSince(standing, await paragraphsSaid(page)), { message: 'every live paragraph after control was revoked, beside those that stood before' })
    .toEqual(['Control of the terminal ended.'])
  await expectSaidStays(page, await paragraphsSaid(page), 'every live paragraph a settled interval after control was revoked')
})

test('control taken is said once and control ended is said once, in the same one paragraph', async ({ page }) => {
  await openSession(page)
  await page.getByRole('tab', { name: 'Terminal' }).click()
  await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
  const standing = await standingAtRest(page)

  await page.getByRole('switch', { name: 'Take control' }).click()
  await expect(page.getByRole('switch', { name: 'Take control', checked: true })).toBeVisible()
  await expectParagraphs(page, standing, 1, 'live paragraphs after control was taken')
  const taken = await paragraphsSaid(page)
  await expectSaidStays(page, taken, 'live paragraphs a settled interval after control was taken')

  await page.getByRole('switch', { name: 'Take control', checked: true }).click()
  await expect(page.getByRole('switch', { name: 'Take control', checked: false })).toBeVisible()
  await expectParagraphs(page, standing, 1, 'live paragraphs after control ended')
  const ended = await paragraphsSaid(page)
  expect(ended, 'what is said once control has ended replaces what was said when it was taken').not.toEqual(taken)
  await expectSaidStays(page, ended, 'live paragraphs a settled interval after control ended')
})
