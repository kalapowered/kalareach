/**
 * The phone's sessions place and computers place at the size of an ordinary phone, light and dark:
 * a session row says its title, one status and its number and folder; a computer card says its
 * state in plain words and keeps Forget behind its details, where nothing is removed by one press;
 * a session opened from the list opens on the conversation, and the switch to the terminal already stands.
 * Every screenshot goes under the test artefact directory, named for the screen, the scheme and the
 * engine.
 */

import { expect, test, type Page } from './page-errors'

import { SETTLE_MS } from '../src/mobile/session/settle'
import { screenshotPath } from './evidence'
import { keyboard } from './keyboard'
import { overrunning } from './layout'
import { withSystemTextScale } from './phone-sizes'

const TARGET = 44

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const SHARE = '5d0e2a40-77aa-4b2c-9d3e-000000000901'

/**
 * Opens the session, with the host sharing it without its live screen, and shows its terminal: the pane
 * says so in one line and has no dock under it.
 */
async function openWithoutLiveScreen(page: Page): Promise<void> {
  await page.addInitScript(
    ([session, share]) => {
      // The harness builds the host as the page loads, before anything asks it for a session: the
      // host is told what its opens answer the moment it is made.
      let host: unknown
      Object.defineProperty(window, 'krTestHost', {
        configurable: true,
        get: () => host,
        set: (controls: {
          standings: { answerOpens: (session: string, answer: object) => void }
        }) => {
          host = controls
          controls.standings.answerOpens(session, {
            state: 'open',
            via: 'share',
            grant_id: share,
            actions: ['session.view', 'agent.prompt', 'terminal.input'],
            includes_live_screen: false,
            history_from_ms: null,
            ends_at_ms: null
          })
        }
      })
    },
    [SESSION, SHARE] as const
  )
  await page.goto(`/harness.html?surface=ios&session=${SESSION}`)
  // The host serves the session's conversation, so it opens on Chat; the share has no live screen.
  await page.getByRole('tab', { name: 'Terminal' }).click()
  await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
  await expect(page.getByTestId('no-live-screen')).toBeVisible()
}

/**
 * Whether a touch at the centre of each choice of the switch reaches that choice inside the room above
 * any keyboard.
 */
function readTabs(page: Page): Promise<boolean[]> {
  return page.evaluate(() => {
    const room = window.visualViewport?.height ?? window.innerHeight
    return Array.from(document.querySelectorAll<HTMLElement>('[role="tab"]')).map((tab) => {
      const frame = tab.getBoundingClientRect()
      const x = frame.left + frame.width / 2
      const y = frame.top + frame.height / 2
      const inside = frame.width > 0 && frame.height > 0 && x > 0 && x < window.innerWidth && y > 0 && y < room
      const hit = document.elementFromPoint(x, y)
      return inside && hit !== null && tab.contains(hit)
    })
  })
}

function shot(name: string, scheme: string): string {
  return screenshotPath(`kr-phone-sessions-${name}-${scheme}-${test.info().project.name}`)
}

async function openPlace(page: Page, tab: string): Promise<void> {
  await page.goto(`/harness.html?surface=ios&tab=${tab}`)
  await page.waitForSelector('.m-shell')
}

for (const scheme of ['light', 'dark'] as const) {
  test(`draws the sessions place as rows with one status and a second line at 390 by 844, ${scheme}`, async ({
    page
  }) => {
    await page.emulateMedia({ colorScheme: scheme })
    await page.setViewportSize({ width: 390, height: 844 })
    await openPlace(page, 'sessions')
    await expect(page.getByRole('heading', { level: 1 })).toHaveText('Sessions')

    const rows = page.locator('.pl-row[data-session]')
    await expect(rows.first()).toBeVisible()
    const count = await rows.count()
    expect(count).toBeGreaterThan(0)
    for (let index = 0; index < count; index += 1) {
      const row = rows.nth(index)
      // A session that is merely open has no pill; any pill says one plain state.
      const pills = await row.getByTestId('status-pill').allTextContents()
      expect(pills.length).toBeLessThanOrEqual(1)
      for (const words of pills) expect(['Working', 'Needs you', 'Ended']).toContain(words)
      await expect(row.getByTestId('session-second-line')).toContainText(/^Session \d+ · /)
      const box = await row.boundingBox()
      expect(box?.height ?? 0, 'a row is a finger tall').toBeGreaterThanOrEqual(TARGET)
    }
    expect(await overrunning(page, '.pl-place')).toEqual([])
    await page.screenshot({ path: shot('sessions', scheme) })
  })

  test(`draws a computer card in plain words, with Forget behind its details, at 390 by 844, ${scheme}`, async ({
    page
  }) => {
    await page.emulateMedia({ colorScheme: scheme })
    await page.setViewportSize({ width: 390, height: 844 })
    await openPlace(page, 'attention')
    await page.evaluate(() => {
      // The connection is to the computer in use, so its card draws the connection's facts.
      window.krTestHost?.setHostInUse({ kind: 'paired', reference: 'studio-reference', name: 'Studio Mac' })
      window.krTestHost?.setPairing({
        hosts: [
          {
            reference: 'studio-reference',
            in_use: true,
            name: 'Studio Mac',
            mark: '3fa9-1c07-b2e4-77ab',
            owner: true,
            authority: 'view sessions',
            grant_expires_at_ms: null,
            in_contact: true
          },
          {
            reference: 'build-reference',
            in_use: false,
            name: 'Office PC',
            mark: '41b2-9c0d-77e1-02aa',
            owner: true,
            authority: 'view sessions',
            grant_expires_at_ms: null,
            in_contact: false
          }
        ]
      })
    })
    await page.getByRole('button', { name: 'Computers' }).click()
    const cards = page.getByTestId('computer-cards')
    await expect(cards).toContainText('Studio Mac')
    await expect(cards).not.toContainText('Connected')
    await expect(cards).toContainText('Offline')
    await expect(page.getByTestId('pair-another')).toBeVisible()
    expect(await overrunning(page, '.pl-place')).toEqual([])
    await page.screenshot({ path: shot('computers', scheme) })

    // Forget is behind the details of a card, and one press on it only asks.
    await expect(page.getByTestId('forget-host')).toHaveCount(0)
    await page.getByTestId('computer-details-toggle').first().click()
    await page.getByTestId('forget-host').click()
    await expect(page.getByTestId('forget-host-ask')).toBeVisible()
    expect(await page.evaluate(() => window.krTestHost?.forgottenHosts.length)).toBe(0)
    await page.screenshot({ path: shot('computers-forget', scheme) })
    await page.getByTestId('keep-host').click()
    await expect(page.getByTestId('forget-host-ask')).toHaveCount(0)
    expect(await page.evaluate(() => window.krTestHost?.forgottenHosts.length)).toBe(0)
  })

  test(`opens a session of the list on its conversation with the switch and the palette when the host serves none for it, at 390 by 844, ${scheme}`, async ({
    page
  }) => {
    await page.emulateMedia({ colorScheme: scheme })
    await page.setViewportSize({ width: 390, height: 844 })
    await openPlace(page, 'attention')
    // A session in which the host's own signals say that an agent works, and to which no agent is bound.
    const working = await page.evaluate(() => {
      const host = window.krTestHost
      if (host === undefined) throw new Error('No host')
      const added = host.addWorkingSession()
      host.setForeground(added, 'Claude Code')
      host.offerAgents(2)
      host.holdTerminalControl()
      // The page is shown again: what the shell reads of the sessions is read now, not on its next turn.
      document.dispatchEvent(new Event('visibilitychange'))
      return added
    })
    expect(working).not.toBe('')
    await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: /^Sessions/ }).click()
    const row = page.locator(`.pl-row[data-session="${working}"]`)
    await expect(row.getByTestId('status-pill')).toHaveText('Working')

    const requests = await page.evaluateHandle(() => window.krTestHost?.hold('launch'))
    await row.click()
    // Every session opens on its conversation and draws the switch; with no agent bound it holds the palette.
    await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'semantic')
    await expect(page.getByRole('tablist', { name: 'Session view' })).toHaveCount(1)
    await expect(page.getByTestId('palette')).toBeVisible()
    const starts = page.getByRole('group', { name: 'Terminal shortcuts' }).getByRole('button')
    const reason = 'The terminal is not at a prompt: something is running in it.'
    const caption = page.getByTestId('mobile-conversation').locator(':scope > .m-caption').first()
    const status = page.locator('.m-sessionbar-state').getByTestId('status-pill')
    await expect(status).toHaveText('Working')
    await expect(caption).toHaveText('Claude Code · project-1')
    expect(await page.evaluate(() => window.krTestHost?.drafts.all())).toEqual([])
    await expect(starts).toHaveText(['Try Claude Code', 'Try Codex CLI'])
    await expect(page.getByTestId('palette-reason')).toHaveText(reason)
    await expect(page.getByTestId('palette-terminal')).toBeVisible()
    await expect(page.getByLabel('Message this session')).toHaveCount(0)
    for (const start of await starts.all()) {
      await expect(start).toBeDisabled()
      await expect(start).toHaveAccessibleDescription(reason)
    }
    await page.screenshot({ path: shot('session-opened', scheme) })

    const inputs = () =>
      page.evaluate(() => window.krTestHost?.terminalViews.flatMap((view) => view.inputs.map((input) => input.kind)))
    await page.waitForTimeout(SETTLE_MS + 100)
    await starts.first().click({ force: true })
    await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'semantic')
    await page.evaluate((id) => {
      window.krTestHost?.setForeground(id, null)
      document.dispatchEvent(new Event('visibilitychange'))
    }, working)
    await expect(status).toHaveCount(0, { timeout: 10_000 })
    await expect(starts).toHaveText(['Try Claude Code', 'Try Codex CLI'])
    await expect(page.getByTestId('palette-reason')).toHaveCount(0)
    for (const start of await starts.all()) await expect(start).toBeEnabled()
    await page.screenshot({ path: shot('session-returned', scheme) })
    await expect(caption).toHaveText('Terminal · project-1')
    expect(await page.evaluate(() => window.krTestHost?.drafts.all())).toEqual([])
    await page.waitForTimeout(SETTLE_MS + 100)
    expect(await inputs()).toEqual([])
    expect(await requests.evaluate((held) => held?.count)).toBe(0)

    // Codex takes the foreground before the phone receives control for its Claude start.
    await starts.first().click()
    await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
    await expect.poll(inputs).toEqual(['take'])
    const toggle = page.getByRole('switch', { name: 'Take control' })
    const control = () => page.evaluate(() => window.krTestHost?.terminalViews.at(-1)?.control.state)
    await expect(toggle).toHaveAttribute('aria-busy', 'true')
    await expect.poll(control).toBe('taking')
    await page.evaluate((id) => {
      const host = window.krTestHost
      if (host === undefined) throw new Error('No host')
      host.setForeground(id, 'Codex')
      host.records.restartAgent(id)
      host.setConnected(true)
    }, working)
    await expect(page.getByLabel('Message this session')).toBeVisible()
    // The busy terminal cancels the take. A late grant cannot revive it.
    const toast = page.locator('.toast:not([data-leaving]) .toast-text')
    await expect(toast.locator('.spoken-form')).toHaveText(`Start cancelled. ${reason}`, { timeout: 13_000 })
    await expect(toast.locator('[aria-hidden="true"]')).toHaveText('Terminal busy.')
    await expect.poll(control).toBe('watching')
    await page.evaluate(() => window.krTestHost?.terminalViews.at(-1)?.grantControl())
    await expect(toggle).not.toHaveAttribute('aria-busy', 'true')
    await expect(toggle).not.toBeChecked()
    await expect(page.getByLabel('Type to the program')).toHaveCount(0)
    expect(await control()).toBe('watching')
    expect(await inputs()).toEqual(['take'])
    expect(await requests.evaluate((held) => held?.count)).toBe(0)
    expect(await page.evaluate(() => window.krTestHost?.launches)).toEqual([])
    expect(await page.evaluate(() => window.krTestHost?.promptParams)).toEqual([])
    expect(await page.evaluate(() => window.krTestHost?.shortcutPresses)).toEqual([])
    expect(await page.evaluate(() => window.krTestHost?.submissions)).toBe(0)
    await requests.evaluate((held) => held?.release())
    await page.getByRole('tab', { name: 'Chat' }).click()
    await expect(page.getByLabel('Message this session')).toBeVisible()
    await expect(starts).toHaveCount(0)
  })

  // A terminal that is shown is told the room it has, and the switch between the views stays in view at
  // every window size, a short one included. Two checks: a touch at the centre of each choice of the
  // switch reaches it; and the size that the phone told the host last fits the terminal and is not short
  // of the room by two rows or more, and the surface clips what does not fit. The stand-in host makes no
  // frame for a later told size, so the rows drawn in the page are not what these checks read.
  for (const [width, height] of [
    [320, 480],
    [320, 568],
    [390, 844]
  ] as const) {
    test(`shows the terminal of a session inside its room and keeps the switch in view, ${String(width)} by ${String(height)}, ${scheme}`, async ({
      page
    }) => {
      await page.emulateMedia({ colorScheme: scheme })
      await page.setViewportSize({ width, height })
      await page.goto('/harness.html?surface=ios&session=8a7b6c50-22bb-4c3d-8e4f-000000000101')
      // Every session opens on Chat, and the terminal is one press away.
      await page.getByRole('tab', { name: 'Terminal' }).click()
      await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
      await expect(page.getByTestId('mobile-terminal-line').first()).toBeVisible()
      // Each choice of the switch is what a touch at its centre reaches.
      await expect
        .poll(
          () =>
            page.evaluate(() =>
              Array.from(document.querySelectorAll<HTMLElement>('[role="tab"]')).map((tab) => {
                const box = tab.getBoundingClientRect()
                const hit = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2)
                return hit !== null && tab.contains(hit)
              })
            ),
          { message: 'a touch at the centre of each choice reaches that choice' }
        )
        .toEqual([true, true])
      // The size that the phone told the host last fits its terminal, and is not short of the room by two
      // rows or more; and the surface clips what does not fit.
      await expect
        .poll(
          () =>
            page.evaluate(() => {
              const surface = document.querySelector<HTMLElement>('[data-testid="mobile-terminal"]')
              const grid = document.querySelector<HTMLElement>('.m-terminal-grid')
              const lines = Array.from(document.querySelectorAll('[data-testid="mobile-terminal-line"]'))
              const told = window.krTestHost?.terminalViews.at(-1)?.grids.at(-1)
              if (surface === null || grid === null || lines.length < 2 || told === undefined) {
                return 'nothing told or drawn'
              }
              const pitch = (lines[1]?.getBoundingClientRect().top ?? 0) - (lines[0]?.getBoundingClientRect().top ?? 0)
              const style = getComputedStyle(grid)
              const padding = parseFloat(style.paddingTop) + parseFloat(style.paddingBottom)
              const room = surface.clientHeight
              const takes = (rows: number): number => rows * pitch + padding
              if (takes(told.rows) > room + 1) return `${String(told.rows)} told rows do not fit ${String(room)}`
              if (takes(told.rows + 2) <= room) return `${String(told.rows)} told rows leave two rows of ${String(room)} unused`
              if (getComputedStyle(surface).overflowY === 'visible') return 'the surface does not clip'
              return 'fits'
            }),
          { message: 'the size that the phone told the host fits its terminal' }
        )
        .toBe('fits')
      await page.screenshot({ path: shot(`terminal-first-${String(width)}x${String(height)}`, scheme) })
    })
  }

  // A terminal pane with no live screen has no dock, so on a short window, with or without a keyboard,
  // the switch stays and the kept output is one press away, beside the sentence, and one press back.
  for (const [state, covered] of [
    ['', 0],
    [', under a keyboard', 200]
  ] as const) {
    test(`keeps the switch on a terminal pane with no live screen and opens the output beside its sentence, 320 by 480${state}, ${scheme}`, async ({
      page
    }) => {
      await page.emulateMedia({ colorScheme: scheme })
      await page.setViewportSize({ width: 320, height: 480 })
      await openWithoutLiveScreen(page)
      if (covered > 0) {
        // This pane has no field, which is what a software keyboard stands for: a field outside the page's
        // own holds the focus, so the stand-in keyboard covers the bottom of the screen.
        await page.evaluate(() => {
          const field = document.createElement('input')
          field.type = 'text'
          field.setAttribute('aria-hidden', 'true')
          field.tabIndex = -1
          field.style.cssText = 'position:fixed;inset:0 auto auto 0;inline-size:1px;block-size:1px;opacity:0;pointer-events:none'
          document.body.append(field)
          field.focus({ preventScroll: true })
        })
        await keyboard(page, covered)
        await expect(page.locator('.m-session')).toHaveAttribute('data-keyboard', '')
      } else {
        await expect(page.locator('.m-session')).not.toHaveAttribute('data-keyboard')
      }

      const sentence = page.getByTestId('no-live-screen')
      await expect(sentence).toContainText('This share does not include the live screen.')
      await expect(sentence).toBeInViewport()
      // No control of the dock stands.
      await expect(page.locator('.ms-dock')).toHaveCount(0)
      // The switch is drawn, and a touch at the centre of each choice reaches it, inside the window.
      await expect
        .poll(() => readTabs(page), { message: 'a touch at the centre of each choice reaches that choice' })
        .toEqual([true, true])
      // The way into the output stands beside the sentence and takes a touch at its centre.
      const way = page.getByRole('button', { name: 'Open the output' })
      await expect(way).toBeInViewport()
      await page.screenshot({ path: shot(`terminal-no-live-screen-320x480${covered > 0 ? '-keyboard' : ''}`, scheme) })

      await way.click()
      await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'output')
      // The one control over the output goes back to the sentence it came from.
      await page.getByRole('button', { name: 'Close the output' }).click()
      await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
      await expect(sentence).toBeVisible()
    })
  }
}

// The largest text size on the narrowest screen: two computers, a card's open details and the
// question of Forget stay inside the screen, the words of a card keep more than half of it, and
// every control keeps its touch size in both directions.
const LARGEST = 53 / 17
const TARGETS = { ios: 44, android: 48 } as const

// A share with no live screen at the largest text: its sentence takes most of the narrowest screen and the
// way into the output stands under it, below the fold. A person reaches it by scrolling the view, which a
// finger can do there because no screen owns the touch, and a screen reader reaches it after the sentence,
// in the order of the page.
test('reaches the way into the output under the sentence of a share with no live screen at the largest text, by a scroll and in order', async ({
  page
}) => {
  await withSystemTextScale(page, LARGEST)
  await page.setViewportSize({ width: 320, height: 568 })
  await openWithoutLiveScreen(page)

  const view = page.locator('.m-session[data-pane="terminal"] .ms-view')
  const way = page.getByRole('button', { name: 'Open the output' })
  const seen = await view.evaluate((node) => {
    const sentence = node.querySelector('[data-testid="no-live-screen"]')
    const button = Array.from(node.querySelectorAll('button')).find((one) => one.textContent?.trim() === 'Open the output')
    const style = getComputedStyle(node)
    return {
      overflowY: style.overflowY,
      touchAction: style.touchAction,
      client: node.clientHeight,
      scroll: node.scrollHeight,
      follows:
        sentence !== null && button !== undefined && (sentence.compareDocumentPosition(button) & Node.DOCUMENT_POSITION_FOLLOWING) !== 0
    }
  })
  const said = JSON.stringify(seen)
  // Before the scroll the way is not in view: its centre lies below the view's bottom edge, so the scroll below proves
  // something. Less than half of the way above the fold is no fault.
  expect(seen.scroll, `the view holds more than it shows: ${said}`).toBeGreaterThan(seen.client)
  const viewBox = await view.boundingBox()
  const wayBox = await way.boundingBox()
  if (viewBox === null || wayBox === null) throw new Error('the view or the way has no box')
  expect(
    wayBox.y + wayBox.height / 2,
    `before the scroll the way's centre lies below the view's bottom edge (${String(viewBox.y + viewBox.height)}): ${said}`
  ).toBeGreaterThan(viewBox.y + viewBox.height)
  // A finger scrolls the view (a touch there is the view's own to take), and the way follows the sentence.
  expect(seen.overflowY, `the view scrolls: ${said}`).toBe('auto')
  expect(seen.touchAction, `a finger may pan the view up and down: ${said}`).toBe('pan-y')
  expect(seen.follows, `in the order of the page the way follows the sentence: ${said}`).toBe(true)
  // The way is in the accessibility tree: a role query finds only what a screen reader reaches.
  await expect(way).toHaveCount(1)

  const box = await view.boundingBox()
  if (box === null) throw new Error('the view has no box')
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2)
  await page.mouse.wheel(0, 600)
  // After the scroll the way stands whole inside the view, and a hit at its centre finds it.
  await expect
    .poll(
      () =>
        view.evaluate((node) => {
          const one = Array.from(node.querySelectorAll('button')).find((each) => each.textContent?.trim() === 'Open the output')
          if (one === undefined) return 'the way is not in the view'
          const frame = node.getBoundingClientRect()
          const top = frame.top + node.clientTop
          const left = frame.left + node.clientLeft
          const rect = one.getBoundingClientRect()
          const whole =
            rect.top >= top - 0.5 &&
            rect.bottom <= top + node.clientHeight + 0.5 &&
            rect.left >= left - 0.5 &&
            rect.right <= left + node.clientWidth + 0.5
          if (!whole) return 'the way is not whole inside the view'
          const hit = document.elementFromPoint(rect.left + rect.width / 2, rect.top + rect.height / 2)
          return hit !== null && one.contains(hit) ? 'reached' : `a hit at the way's centre finds ${hit?.tagName.toLowerCase() ?? 'nothing'}`
        }),
      { message: 'after the scroll the way stands whole inside the view and a hit at its centre finds it' }
    )
    .toBe('reached')

  await way.click()
  await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'output')
})

// A terminal that has ended, at the largest text: its words and the two ways on take more than the room above the
// foot, so the ways on are reached by scrolling the view, with at least four rows of the last screen below.
test('reaches both ways on under the words of an ended terminal at the largest text, by a scroll, with its last screen below', async ({
  page
}) => {
  await withSystemTextScale(page, LARGEST)
  await page.setViewportSize({ width: 320, height: 568 })
  await page.goto(`/harness.html?surface=ios&session=${SESSION}`)
  await page.getByRole('tab', { name: 'Terminal' }).click()
  await expect(page.getByTestId('mobile-terminal-line').first()).toBeVisible()
  await page.evaluate(() => {
    window.krTestHost?.terminalViews.at(-1)?.end('The session ended.')
  })
  await expect(page.getByText('This terminal has ended', { exact: true })).toBeVisible()

  const view = page.locator('.m-session[data-pane="terminal"] .ms-view')
  const seen = await view.evaluate((node) => {
    const style = getComputedStyle(node)
    // The rows' own pitch is the grid's line height, not the distance between the tops of two drawn lines: at this size
    // the host is told one row, so the last screen holds one line and the second is not there.
    const grid = node.querySelector('.m-terminal-grid')
    const pitch = grid === null ? Number.NaN : parseFloat(getComputedStyle(grid).lineHeight)
    // Each way on can be brought whole into the view by some place of the scroll: it is no taller than the view and
    // ends within what the view holds.
    const ways = [
      node.querySelector('[data-testid="attach-again"]'),
      Array.from(node.querySelectorAll('button')).find((one) => one.textContent?.trim() === 'Open the output')
    ]
    const top = node.getBoundingClientRect().top
    return {
      overflowY: style.overflowY,
      touchAction: style.touchAction,
      client: node.clientHeight,
      scroll: node.scrollHeight,
      pitch,
      screenRoom: (node.querySelector('.m-terminal')?.getBoundingClientRect().height ?? 0) - 4 * pitch,
      reached: ways.map((way) => {
        if (way === null || way === undefined) return false
        const frame = way.getBoundingClientRect()
        return frame.height <= node.clientHeight && frame.top - top + node.scrollTop + frame.height <= node.scrollHeight
      })
    }
  })
  const said = JSON.stringify(seen)
  // The words and the screen do not fit the room, so the scroll below proves something.
  expect(seen.scroll, `the view holds more than it shows: ${said}`).toBeGreaterThan(seen.client)
  expect(seen.overflowY, `the view scrolls: ${said}`).toBe('auto')
  expect(seen.touchAction, `a finger may pan the view up and down: ${said}`).toBe('pan-y')
  // A pitch of no size would leave the four rows no size, and the check below would pass for any box.
  expect(seen.pitch, `the pitch of the rows: ${said}`).toBeGreaterThan(0)
  expect(seen.screenRoom, `the last screen keeps at least its four rows: ${said}`).toBeGreaterThanOrEqual(0)
  expect(seen.reached, `both ways on can be brought whole into the view: ${said}`).toEqual([true, true])

  // A wheel over the words moves the view down and back.
  const words = await page.getByText('This terminal has ended', { exact: true }).boundingBox()
  if (words === null) throw new Error('the words of the ended terminal have no box')
  await page.mouse.move(words.x + words.width / 2, words.y + words.height / 2)
  await page.mouse.wheel(0, 60)
  await expect
    .poll(() => view.evaluate((node) => node.scrollTop), { message: 'a wheel over the words moves the view down' })
    .toBeGreaterThan(0)
  await page.mouse.wheel(0, -600)
  await expect.poll(() => view.evaluate((node) => node.scrollTop), { message: 'a wheel back moves it to its top' }).toBe(0)
})

// The same terminal at zoom 2, the last step of the terminal's zoom: its last screen keeps four rows of its own pitch.
test('keeps four rows of the last screen under the words of an ended terminal at zoom 2, measured from the rows own pitch', async ({
  page
}) => {
  await withSystemTextScale(page, LARGEST)
  await page.setViewportSize({ width: 320, height: 568 })
  await page.goto(`/harness.html?surface=ios&session=${SESSION}`)
  await page.getByRole('tab', { name: 'Terminal' }).click()
  await expect(page.getByTestId('mobile-terminal-line').first()).toBeVisible()
  // The rows' own pitch is the grid's line height. It is not read from the tops of two drawn lines: the terminal's room
  // here is one row, so the host is told one row and the last screen holds one line, whose second line is not there.
  const pitch = () =>
    page.evaluate(() => {
      const grid = document.querySelector('.m-terminal-grid')
      return grid === null ? Number.NaN : parseFloat(getComputedStyle(grid).lineHeight)
    })
  const first = await pitch()
  expect(first, 'the pitch of the rows at the ordinary zoom').toBeGreaterThan(0)
  // Only a pinch changes the step, and a pinch cannot be sent in every engine: the scene sets the property that the step
  // sets, on the surface that holds it, and the rows then take twice the pitch.
  await page.getByTestId('mobile-terminal').evaluate((node) => {
    node.style.setProperty('--zoom', '2')
  })
  await page.evaluate(() => {
    window.krTestHost?.terminalViews.at(-1)?.end('The session ended.')
  })
  await expect(page.getByText('This terminal has ended', { exact: true })).toBeVisible()
  await expect
    .poll(async () => (await pitch()) / first, { message: 'the rows take twice their pitch at zoom 2', timeout: 10_000 })
    .toBeCloseTo(2, 1)
  const seen = await page.getByTestId('mobile-terminal').evaluate((node) => ({
    height: node.getBoundingClientRect().height,
    zoom: node.style.getPropertyValue('--zoom')
  }))
  const room = seen.height - 4 * (await pitch())
  expect(room, `the last screen keeps at least four rows of its own pitch: ${JSON.stringify(seen)}`).toBeGreaterThanOrEqual(0)
})

for (const surface of ['ios', 'android'] as const) {
  test(`keeps two computers, open details and the Forget question inside 320 points at the largest text, ${surface}`, async ({
    page
  }) => {
    await page.addInitScript((value) => {
      const apply = (): boolean => {
        const root = document.documentElement as HTMLElement | null
        if (root === null) return false
        root.style.setProperty('--text-scale', String(value))
        return true
      }
      if (!apply()) {
        new MutationObserver((_, observer) => {
          if (apply()) observer.disconnect()
        }).observe(document, { childList: true })
      }
    }, LARGEST)
    await page.setViewportSize({ width: 320, height: 720 })
    await page.goto(`/harness.html?surface=${surface}&tab=attention`)
    await page.waitForSelector('.m-shell')
    await page.evaluate(() => {
      const host = (reference: string, name: string, inUse: boolean, mark: string) => ({
        reference,
        in_use: inUse,
        name,
        mark,
        owner: true,
        authority: 'view sessions',
        grant_expires_at_ms: null,
        in_contact: inUse
      })
      window.krTestHost?.setHostInUse({ kind: 'paired', reference: 'studio-reference', name: 'Studio Mac' })
      window.krTestHost?.setPairing({
        hosts: [
          host('studio-reference', 'Studio Mac', true, '3fa9-1c07-b2e4-77ab'),
          host('build-reference', 'Office PC', false, '41b2-9c0d-77e1-02aa')
        ]
      })
    })
    await page.getByRole('button', { name: 'Computers' }).click()
    const cards = page.locator('.pl-card')
    await expect(cards).toHaveCount(2)

    // The words of each card keep more than half of the screen, not counting the icon and its gap.
    for (let index = 0; index < 2; index += 1) {
      const body = await cards.nth(index).locator('.pl-body').first().boundingBox()
      expect((body?.width ?? 0) / 320, 'the share of the screen the card keeps for its words').toBeGreaterThan(0.5)
    }

    // The details and the question of Forget stand open on the second card.
    await page.getByTestId('computer-details-toggle').nth(1).click()
    await page.getByTestId('forget-host').click()
    await expect(page.getByTestId('forget-host-ask')).toBeVisible()
    expect(await overrunning(page, '.pl-place')).toEqual([])

    const target = TARGETS[surface]
    for (const id of ['computer-details-toggle', 'keep-host', 'forget-host-confirm', 'use-host']) {
      const found = page.getByTestId(id)
      const count = await found.count()
      for (let index = 0; index < count; index += 1) {
        const box = await found.nth(index).boundingBox()
        expect(box?.width ?? 0, `${id} is a finger wide`).toBeGreaterThanOrEqual(target)
        expect(box?.height ?? 0, `${id} is a finger tall`).toBeGreaterThanOrEqual(target)
      }
    }
    await page.screenshot({ path: screenshotPath(`kr-phone-sessions-largest-${surface}-${test.info().project.name}`) })
  })
}

async function workingSession(page: Page, scheme: 'light' | 'dark') {
  await page.emulateMedia({ colorScheme: scheme, reducedMotion: 'reduce' })
  await page.setViewportSize({ width: 390, height: 844 })
  await openPlace(page, 'attention')
  const session = await page.evaluate(() => {
    const host = window.krTestHost
    if (!host) throw new Error('No host')
    const id = host.addWorkingSession()
    host.setForeground(id, 'Claude Code')
    document.dispatchEvent(new Event('visibilitychange'))
    return id
  })
  await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: /^Sessions/ }).click()
  const row = page.locator(`.pl-row[data-session="${session}"]`)
  await expect(row.getByTestId('status-pill')).toHaveText('Working')
  const caption = page.getByTestId('mobile-conversation').locator(':scope > .m-caption').first()
  return { row, caption, session }
}

async function askToClose(page: Page): Promise<void> {
  await page.getByRole('button', { name: 'Session actions' }).click()
  await page.getByTestId('close-session-action').click()
  await expect(page.getByRole('dialog', { name: 'Close this session?' })).toBeVisible()
}

for (const scheme of ['light', 'dark'] as const) {
  test(`the close sheet drops a cleared foreground name, ${scheme}`, async ({ page }) => {
    const { row, caption, session } = await workingSession(page, scheme)
    await row.click()
    await expect(caption).toHaveText('Claude Code · project-1')
    await expect(page.locator('.m-sessionbar-state')).toHaveText('Working')
    const title = page.locator('.m-sessionbar-title h1')
    const original = await title.innerText()
    await askToClose(page)
    const words = page.getByTestId('close-session-words')
    await expect(words).toContainText('Claude Code stops')
    await page.screenshot({ path: shot('close-named', scheme) })
    await page.getByRole('button', { name: 'Cancel', exact: true }).click()
    await expect(words).toHaveCount(0)
    await page.evaluate((id) => {
      window.krTestHost?.setForeground(id, null)
      document.dispatchEvent(new Event('visibilitychange'))
    }, session)
    await expect(caption).toHaveText('Terminal · project-1')
    const held = await page.evaluateHandle(() => window.krTestHost?.hold('sessionRead'))
    await askToClose(page)
    await expect(words, 'cleared foreground must not return').toContainText('A program that runs in it stops.', { timeout: 2000 })
    await expect(title).toHaveText(original)
    await page.screenshot({ path: shot('close-cleared', scheme) })
    await held.evaluate((gate) => gate?.release())
    await page.keyboard.press('Escape')
    await expect(words).toHaveCount(0)
  })

  test(`the initial foreground name expires from the original list request, ${scheme}`, async ({ page }) => {
    await page.clock.install()
    const { row, caption } = await workingSession(page, scheme)
    const list = await page.evaluateHandle(() => window.krTestHost?.hold('sessionList'))
    const reads = await page.evaluateHandle(() => window.krTestHost?.hold('sessionRead'))
    await page.clock.fastForward(10_000)
    await row.click()
    await expect(caption).toHaveText('Claude Code · project-1')
    await page.clock.fastForward(6000)
    await expect(caption, 'the list request has expired').toHaveText('project-1', { timeout: 2000 })
    await askToClose(page)
    await expect(page.getByTestId('close-session-words')).toContainText('A program that runs in it stops.')
    await page.screenshot({ path: shot('close-expired', scheme) })
    await reads.evaluate((gate) => gate?.release())
    await list.evaluate((gate) => gate?.release())
    await expect(caption).toHaveText('Claude Code · project-1')
  })
}
