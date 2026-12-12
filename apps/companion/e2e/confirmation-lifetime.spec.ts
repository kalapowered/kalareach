import { expect, test, type Page } from './page-errors'

const session = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const draft = 'Keep this draft あ'
const field = (page: Page) => page.getByLabel('Message this session')
const review = (page: Page) => page.locator('.toast').getByRole('button', { name: /^Review( request)?$/ })

async function openSession(page: Page): Promise<void> {
  await page.setViewportSize({ width: 390, height: 844 })
  await page.goto(`/harness.html?surface=ios&session=${session}`)
  await page.getByRole('tab', { name: 'Chat' }).click()
  await field(page).fill(draft)
}

async function publish(page: Page, reference: string | null, deadline?: number): Promise<void> {
  await page.evaluate(({ key, expires }) => {
    window.krTestHost!.setConfirmations({
      ceremony: 'touch_id',
      requests: key === null ? [] : [{
        reference: key, host_name: 'studio', title: 'Pair a new device', detail: null,
        value: 'f3c1 46fd', facts: [], notice: null, statement: null, placement: null,
        reading: null, expires_at_ms: expires ?? Date.now() + 600_000, checkable: true
      }]
    })
  }, { key: reference, expires: deadline })
}

function effects(page: Page) {
  return page.evaluate(() => {
    const host = window.krTestHost!
    return {
      creates: host.sessionCreates.length,
      closes: host.standings.carried.filter((call) => call.command === 'sessionClose').length,
      submissions: host.submissions,
      prompts: host.promptParams.length,
      queued: host.queuedParams.length,
      interrupts: host.interrupts,
      answers: host.reviewed,
      inputs: host.terminalViews.flatMap((view) => view.inputs.map((input) => input.kind))
    }
  })
}

const idle = {
  creates: 0, closes: 0, submissions: 0, prompts: 0, queued: 0, interrupts: 0, answers: [], inputs: []
}

async function stillHere(page: Page): Promise<void> {
  await expect(field(page)).toHaveValue(draft)
  await expect(page.getByTestId('confirmation-row')).toHaveCount(0)
  expect(await effects(page)).toEqual(idle)
}

for (const change of ['withdrawal', 'reconnection', 'expiry'] as const) {
  test(`Review ignores ${change} while the session stays open`, async ({ page }) => {
    await openSession(page)
    const now = Date.now()
    await page.clock.setFixedTime(now)
    await publish(page, 'first', now + 5000)
    await review(page).hover()
    if (change === 'expiry') await page.clock.setFixedTime(now + 5000)
    else await publish(page, null)
    if (change === 'reconnection') await publish(page, 'first', now + 5000)
    await review(page).click()
    await expect(review(page)).toHaveCount(0)
    await stillHere(page)
    await publish(page, 'next')
    await expect(review(page)).toBeVisible()
    await stillHere(page)
  })
}

test('Review requires a new press when its target changes', async ({ page }) => {
  await openSession(page)
  await publish(page, 'first')
  await review(page).hover()
  await page.mouse.down()
  await publish(page, 'second')
  await page.evaluate(() => new Promise<void>((resolve) => requestAnimationFrame(() => resolve())))
  await page.mouse.up()
  await expect(review(page)).toBeVisible()
  await stillHere(page)
  await review(page).click()
  await expect(page.getByTestId('confirmation-row')).toHaveAttribute('aria-labelledby', 'confirmation-second')
  await expect(page.getByTestId('confirmation-row')).toBeFocused()
  expect(await effects(page)).toEqual(idle)
})

test('assistive Review leaves the terminal without input or confirmation and keeps the draft', async ({ page }) => {
  await openSession(page)
  await page.getByRole('tab', { name: 'Terminal' }).click()
  await expect(page.getByTestId('mobile-terminal-line').first()).toBeVisible()
  await page.getByRole('switch', { name: 'Take control' }).click()
  await expect(page.getByRole('switch', { name: 'Take control', checked: true })).toBeVisible()
  const taken = { ...idle, inputs: ['take'] }
  expect(await effects(page)).toEqual(taken)
  await publish(page, 'first')
  await review(page).evaluate((node) => (node as HTMLButtonElement).click())
  await expect(page.getByTestId('confirmation-row')).toBeFocused()
  await expect(page.getByTestId('confirm-request')).toBeEnabled()
  await expect.poll(() => page.evaluate(() => window.krTestHost!.terminalViews.at(-1)?.closed)).toBe(true)
  expect(await effects(page)).toEqual(taken)
  await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: /^Sessions/ }).click()
  await page.locator(`[data-session="${session}"]`).click()
  await page.getByRole('tab', { name: 'Chat' }).click()
  await expect(field(page)).toHaveValue(draft)
  expect(await effects(page)).toEqual(taken)
})

for (const operation of ['create', 'close'] as const) {
  test(`Review cannot interrupt a held ${operation}`, async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 844 })
    const create = operation === 'create'
    if (create) {
      await page.goto('/harness.html?surface=ios&tab=sessions')
      await page.waitForSelector('.m-shell')
      await page.evaluate(() => {
        window.krTestHost!.withDefaultShell('managed', 'default')
        window.krTestHost!.withCreateAnswer('held')
      })
      await page.getByTestId('new-session-control').click()
      await page.getByRole('button', { name: 'Start', exact: true }).click()
      await expect(page.getByRole('button', { name: 'Starting…' })).toBeDisabled()
    } else {
      await openSession(page)
      await page.evaluate(() => window.krTestHost!.withCloseAnswer('held'))
      await page.getByRole('button', { name: 'Session actions' }).click()
      await page.getByRole('button', { name: 'Close session', exact: true }).click()
      await page.getByRole('dialog', { name: 'Close this session?' })
        .getByRole('button', { name: 'Close session', exact: true }).click()
    }
    const pending = { ...idle, creates: Number(create), closes: Number(!create) }
    await expect.poll(() => effects(page)).toEqual(pending)
    await publish(page, 'first')
    await review(page).click()
    await expect(review(page)).toHaveCount(0)
    await expect(page.getByTestId('sheet')).toHaveAttribute('data-open', 'true')
    await expect(page.getByTestId('confirmation-row')).toHaveCount(0)
    expect(await effects(page)).toEqual(pending)
    if (create) {
      await page.evaluate(() => window.krTestHost!.answerHeldCreates())
      await expect(page.locator('.m-session')).toBeVisible()
    } else {
      await page.evaluate(() => window.krTestHost!.answerHeldCloses())
      await expect(page.getByRole('heading', { level: 1 })).toHaveText('Sessions')
    }
  })
}

test('one announcement per arrival and one count per waiting request', async ({ page }) => {
  await page.goto('/harness.html?surface=ios&tab=sessions')
  await expect(page.locator('.pl-row[data-session]').first()).toBeVisible()
  const badge = page.getByRole('button', { name: /^Needs you/ }).locator('.m-tab-badge')
  const initial = Number((await badge.allTextContents())[0] ?? 0)
  const speech = await page.evaluateHandle(() => {
    const lines: string[] = []
    const observer = new MutationObserver((records) => {
      for (const record of records) {
        if (lines.length >= 10) return
        const nodes = record.type === 'characterData' ? [record.target] : Array.from(record.addedNodes)
        for (const node of nodes) {
          const words = node.textContent ?? ''
          if (/needs your confirmation|requests need your confirmation|Something new needs you/.test(words)) {
            lines.push(words)
          }
        }
      }
    })
    for (const region of document.querySelectorAll('[data-announcements]')) {
      observer.observe(region, { childList: true, subtree: true, characterData: true })
    }
    return lines
  })
  await publish(page, 'first')
  await expect(badge).toHaveText(String(initial + 1))
  await expect(review(page)).toBeVisible()
  await publish(page, 'second')
  await expect(page.locator('.toast')).toContainText('studio needs your confirmation')
  await expect.poll(() => speech.jsonValue()).toEqual(['studio needs your confirmation', 'studio needs your confirmation'])
  await publish(page, null)
  if (initial === 0) await expect(badge).toHaveCount(0)
  else await expect(badge).toHaveText(String(initial))
  expect(await speech.jsonValue()).toEqual(['studio needs your confirmation', 'studio needs your confirmation'])
})
