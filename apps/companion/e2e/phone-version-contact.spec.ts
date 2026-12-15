import { expect, test, type Page, type Locator } from './page-errors'
import { TEXTS, withSystemTextScale } from './phone-sizes'
import { RECORD_VERSION, SUBMISSIONS_KEY } from '../src/mobile/model/store'
import type { Submission } from '../src/model/receipts'
import { screenshotPath } from './evidence'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const OLDER = 'Studio needs a KalaReach update.'
const NEWER = 'Studio has a newer KalaReach than this app.'
const UNREAD = "Could not read Studio's answer."
const PENDING = '1 action has no confirmed outcome. Their processes may still be running.'
const LOST = /Not in contact with this host|Trying to reach your computer|Your computer is out of contact|Check that the computer is on|kr doctor/

async function open(page: Page, surface: 'ios' | 'android', scale: number, pending: boolean, list = false): Promise<void> {
  await withSystemTextScale(page, scale)
  await page.setViewportSize({ width: 320, height: 720 })
  await page.emulateMedia({ reducedMotion: 'reduce' })
  if (pending) {
    const submission: Submission = {
      localId: `local:${SESSION}:1`, actionId: null, label: 'cargo test', text: 'cargo test',
      state: 'unknown', createdAtMs: 1, error: null
    }
    await page.addInitScript(({ key, record }) => {
      localStorage.setItem(key, JSON.stringify(record))
    }, { key: SUBMISSIONS_KEY, record: { version: RECORD_VERSION, value: [submission] } })
  }
  await page.goto(`/harness.html?surface=${surface}&${list ? 'tab=sessions' : 'session=' + SESSION}`)
  await page.waitForSelector('.m-shell')
  await page.evaluate(() => {
    window.krTestHost?.setHostInUse({ kind: 'paired', reference: 'studio-reference', name: 'Studio' })
  })
  if (list) {
    await expect(page.locator('.pl-row[data-session]').first()).toBeVisible()
  } else {
    await page.getByRole('tab', { name: 'Chat' }).click()
    await expect(page.getByLabel('Message this session')).toBeVisible()
  }
}

async function inside(thing: Locator): Promise<void> {
  await expect(thing).toBeVisible()
  await expect.poll(() => thing.evaluate((node) => {
    const r = node.getBoundingClientRect()
    return r.width > 0 && r.left >= -1 && r.right <= window.innerWidth + 1 &&
      document.documentElement.scrollWidth <= document.documentElement.clientWidth + 1
  })).toBe(true)
}

for (const surface of ['ios', 'android'] as const) {
  for (const size of TEXTS) {
    const label = `${surface}, ${size.name}`
    for (const pending of [false, true]) {
      test(`keeps unread contact accurate in Chat, the terminal and tray, ${pending ? 'pending' : 'clear'}, ${label}`, async ({ page }) => {
        await open(page, surface, size.scale, pending)
        const field = page.getByLabel('Message this session')
        const send = page.getByRole('button', { name: 'Send', exact: true })
        await field.fill('kept draft')
        if (pending) await expect(send).toBeDisabled()
        else await expect(send).toBeEnabled()
        await page.evaluate(() => window.krTestHost?.setOpenUnread({ versionFit: 'older' }))
        const lead = page.locator('.ms-banners-lead')
        await expect(lead.locator('strong')).toHaveText(OLDER)
        await inside(lead)
        await expect(lead).toHaveText(pending ? `${OLDER} ${PENDING}` : OLDER)
        await expect(page.locator('.m-session')).not.toContainText(LOST)
        await expect(send).toBeDisabled()
        await expect(field).toHaveValue('kept draft')
        await page.getByRole('tab', { name: 'Terminal' }).click()
        const line = page.locator('.ms-thin[data-tier="unread"] [data-testid="terminal-status"]')
        await expect(line).toHaveText(OLDER)
        await inside(line)
        await expect(lead).toHaveCount(0)
        await page.getByRole('button', { name: 'More keys and options' }).click()
        const tray = page.getByTestId('terminal-contact')
        await expect(tray).toHaveText(pending ? `${OLDER} ${PENDING}` : OLDER)
        await tray.scrollIntoViewIfNeeded()
        await inside(tray)
        await expect(page.locator('.m-session')).not.toContainText(LOST)
        await page.screenshot({ path: screenshotPath(`kr-contact-${surface}-${size.scale}-${pending ? 'pending' : 'clear'}-${test.info().project.name}`) })
        await page.keyboard.press('Escape')
        await expect(page.locator('.ms-tray')).toHaveCount(0)
        await page.evaluate(() => window.krTestHost?.setOpenUnread({ versionFit: 'newer' }))
        await expect(line).toHaveText(NEWER)
        await page.evaluate(() => window.krTestHost?.setOpenUnread(null))
        await expect(line).toHaveCount(0)
        await page.getByRole('tab', { name: 'Chat' }).click()
        await expect(field).toHaveValue('kept draft')
        if (pending) {
          await expect(lead).toContainText('1 action is still waiting for a receipt.')
          await expect(send).toBeDisabled()
        } else {
          await expect(lead).toHaveCount(0)
          await expect(send).toBeEnabled()
        }
        expect(await page.evaluate(() => window.krTestHost?.submissions)).toBe(0)
      })
    }

    test(`starts a new loss clock after an unread answer, ${label}`, async ({ page }) => {
      await open(page, surface, size.scale, false)
      await page.getByRole('tab', { name: 'Terminal' }).click()
      const time = Date.UTC(2026, 11, 15, 8, 15)
      const next = time + 180_000
      const words = (at: number) => page.evaluate((ms) => new Date(ms).toLocaleTimeString(undefined, {
        hour: '2-digit', minute: '2-digit'
      }), at)
      const line = page.getByTestId('terminal-status')
      await page.clock.setFixedTime(time)
      await page.evaluate(() => window.krTestHost?.setConnected(false))
      await expect(line).toHaveText(`Trying to reach your computer since ${await words(time)}.`)
      await page.evaluate(() => window.krTestHost?.setOpenUnread({}))
      await expect(line).toHaveText(UNREAD)
      await page.clock.setFixedTime(next)
      await page.evaluate(() => {
        window.krTestHost?.setContact(null)
        window.krTestHost?.setConnected(false)
      })
      await expect(line).toHaveText(`Trying to reach your computer since ${await words(next)}.`)
      await page.getByRole('button', { name: 'More keys and options' }).click()
      await expect(page.getByTestId('terminal-contact')).toContainText('Check that the computer is on and online.')
    })

    test(`names the unread host on Sessions and the bar only while disconnected, ${label}`, async ({ page }) => {
      await open(page, surface, size.scale, false, true)
      const line = page.getByTestId('version-fit-line')
      const bar = page.locator('.m-connection')
      await page.evaluate(() => window.krTestHost?.setOpenUnread({ versionFit: 'newer' }))
      await expect(bar).toHaveText(NEWER)
      await expect(line).toContainText(NEWER)
      await expect(line).toContainText('Update this app when its update is out.')
      await inside(line)
      await inside(bar)
      await expect(bar).not.toContainText(LOST)
      await page.evaluate(() => window.krTestHost?.setOpenUnread(null))
      await expect(line).toHaveCount(0)
      await page.evaluate(() => window.krTestHost?.setUnreadContact('newer'))
      await expect(line).toContainText(NEWER)
      await expect(bar).not.toContainText(NEWER)
      await expect(bar).not.toContainText(LOST)
    })
  }
}

for (const surface of ['ios', 'android'] as const) {
  test(`opening a terminal after an unread reply keeps the session and recovers automatically, ${surface}`, async ({ page }) => {
    await open(page, surface, TEXTS[1].scale, true)
    const token = await page.evaluate((id) => window.krTestHost?.standings.tokenOf(id), SESSION)
    expect(token).toBeTruthy()
    await page.evaluate(() => window.krTestHost?.setOpenUnread({ versionFit: 'older' }))
    await expect(page.locator('.ms-banners-lead strong')).toHaveText(OLDER)
    await page.getByRole('tab', { name: 'Terminal' }).click()
    const banner = page.locator('.ms-view .banner').filter({ has: page.getByTestId('attach-again') })
    await expect(banner.locator('strong')).toHaveText('Terminal not attached')
    await expect(banner).toContainText("The host's answer could not be read for this view: the host's answer holds something that this application does not know")
    await expect(banner).not.toContainText('could not be reached')
    await expect(banner.getByRole('button', { name: 'Attach again' })).toBeEnabled()
    await expect(banner.getByRole('button', { name: 'Open the output' })).toBeEnabled()
    await expect(page.getByTestId('standing-banner')).toHaveCount(0)
    await page.evaluate(() => window.krTestHost?.setOpenUnread(null))
    await expect(banner).toHaveCount(0)
    await expect(page.getByTestId('mobile-terminal-line').first()).toBeVisible()
    await expect(page.getByTestId('mobile-terminal')).toHaveAttribute('aria-busy', 'false')
    expect(await page.evaluate((id) => window.krTestHost?.standings.tokenOf(id), SESSION)).toBe(token)
    expect(await page.evaluate(() => window.krTestHost?.terminalViews.map((view) => view.ended))).toEqual([true, false])
    expect(await page.evaluate(() => window.krTestHost?.submissions)).toBe(0)
  })

  test(`an attached terminal survives an unread reply and a manual retry keeps the session, ${surface}`, async ({ page }) => {
    await open(page, surface, 1, false)
    const token = await page.evaluate((id) => window.krTestHost?.standings.tokenOf(id), SESSION)
    expect(token).toBeTruthy()
    await page.getByRole('tab', { name: 'Terminal' }).click()
    await expect(page.getByTestId('mobile-terminal-line').first()).toBeVisible()
    await page.evaluate(() => window.krTestHost?.setOpenUnread({}))
    const line = page.getByTestId('terminal-status')
    await expect(line).toHaveText(UNREAD)
    const again = page.getByTestId('attach-again')
    await expect(again).toHaveCount(0)
    await page.evaluate(() => window.krTestHost?.setOpenUnread(null))
    await expect(page.locator('.ms-thin[data-tier="unread"]')).toHaveCount(0)
    await expect(page.getByText(UNREAD, { exact: true })).toHaveCount(0)
    await expect(page.getByTestId('mobile-terminal-line').first()).toBeVisible()
    await expect(page.getByTestId('mobile-terminal')).toHaveAttribute('aria-busy', 'false')
    expect(await page.evaluate((id) => window.krTestHost?.standings.tokenOf(id), SESSION)).toBe(token)
    expect(await page.evaluate(() => window.krTestHost?.terminalViews.map((view) => view.ended))).toEqual([false])
    const reason = 'The connection to this session ended.'
    await page.evaluate((text) => window.krTestHost?.terminalViews.at(-1)?.end(text), reason)
    await expect(page.getByText('Terminal not attached', { exact: true })).toBeVisible()
    await expect(page.locator('.ms-view .banner')).toContainText(reason)
    await again.click()
    await expect(again).toHaveCount(0)
    await expect(page.getByTestId('mobile-terminal')).toHaveAttribute('aria-busy', 'false')
    expect(await page.evaluate(() => window.krTestHost?.terminalViews.map((view) => view.ended))).toEqual([true, false])
    expect(await page.evaluate((id) => window.krTestHost?.standings.tokenOf(id), SESSION)).toBe(token)
    await page.evaluate((id) => window.krTestHost?.standings.say(id, { state: 'closed' }), SESSION)
    await expect(page.getByTestId('standing-banner')).toContainText('This session has closed')
    await expect(page.getByTestId('terminal-unavailable')).toContainText('no longer open here')
    await expect(page.getByText('Terminal not attached', { exact: true })).toHaveCount(0)
    await expect(again).toHaveCount(0)
    expect(await page.evaluate(() => window.krTestHost?.submissions)).toBe(0)
  })

  test(`a host loss keeps the view reason and the way to Output, ${surface}`, async ({ page }) => {
    await open(page, surface, 1, false)
    await page.evaluate(() => window.krTestHost?.setConnected(false, 'the host went away.'))
    await expect(page.locator('.ms-banners-lead strong')).toHaveText('Not in contact with this host')
    await page.getByRole('tab', { name: 'Terminal' }).click()
    const banner = page.locator('.ms-view .banner').filter({ has: page.getByTestId('attach-again') })
    await expect(banner.locator('strong')).toHaveText('Terminal not attached')
    await expect(banner).toContainText('This session could not be reached: the host went away.')
    await expect(page.getByTestId('terminal-status')).toContainText('Trying to reach your computer since')
    await banner.getByRole('button', { name: 'Open the output' }).click()
    await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'output')
    expect(await page.evaluate(() => window.krTestHost?.submissions)).toBe(0)
  })
}
