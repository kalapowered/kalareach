/**
 * The phone's sessions place and computers place at the size of an ordinary phone, light and dark:
 * a session row says its title, one status and its number and folder; a computer card says its
 * state in plain words and keeps Forget behind its details, where nothing is removed by one press;
 * a session opened from the list shows its terminal first, where no conversation is read from its agent.
 * Every screenshot goes under the test artefact directory, named for the screen, the scheme and the
 * engine.
 */

import { expect, test, type Page } from './page-errors'

import { screenshotPath } from './evidence'
import { keyboard } from './keyboard'
import { overrunning } from './layout'

const TARGET = 44

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const SHARE = '5d0e2a40-77aa-4b2c-9d3e-000000000901'

/**
 * Opens the session on its terminal, with the host sharing it without its live screen: the pane says
 * so in one line and has no dock under it.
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
  await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
  await expect(page.getByTestId('no-live-screen')).toBeVisible()
}

/**
 * Whether the tab row is collapsed, by the measure of the case at three window sizes (a box that is its
 * frame alone, which a touch at its centre goes through), and whether a touch at the centre of each tab
 * reaches that tab inside the room above any keyboard.
 */
function readTabRow(page: Page): Promise<{ collapsed: boolean; tabs: boolean[] }> {
  return page.evaluate(() => {
    const row = document.querySelector('.m-session .segmented')
    if (row === null) return { collapsed: true, tabs: [] }
    const box = row.getBoundingClientRect()
    const through = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2)
    const collapsed = box.width <= 12 && box.height <= 12 && (through === null || !row.contains(through))
    const room = window.visualViewport?.height ?? window.innerHeight
    const tabs = Array.from(document.querySelectorAll<HTMLElement>('[role="tab"]')).map((tab) => {
      const frame = tab.getBoundingClientRect()
      const x = frame.left + frame.width / 2
      const y = frame.top + frame.height / 2
      const inside = frame.width > 0 && frame.height > 0 && x > 0 && x < window.innerWidth && y > 0 && y < room
      const hit = document.elementFromPoint(x, y)
      return inside && hit !== null && tab.contains(hit)
    })
    return { collapsed, tabs }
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

  test(`opens a session of the list on its terminal when no conversation is read from its agent, at 390 by 844, ${scheme}`, async ({
    page
  }) => {
    await page.emulateMedia({ colorScheme: scheme })
    await page.setViewportSize({ width: 390, height: 844 })
    await openPlace(page, 'attention')
    // A session in which the host's own signals say that an agent works, and to which no agent is bound.
    const working = await page.evaluate(() => {
      const added = window.krTestHost?.addWorkingSession() ?? ''
      // The page is shown again: what the shell reads of the sessions is read now, not on its next turn.
      document.dispatchEvent(new Event('visibilitychange'))
      return added
    })
    expect(working).not.toBe('')
    await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: /^Sessions/ }).click()
    const row = page.locator(`.pl-row[data-session="${working}"]`)
    await expect(row.getByTestId('status-pill')).toHaveText('Working')

    await row.click()
    await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
    await expect(page.getByRole('tab', { name: 'Terminal' })).toHaveAttribute('aria-selected', 'true')
    await expect(page.getByTestId('mobile-terminal-line').first()).toBeVisible()
    await page.screenshot({ path: shot('session-opened', scheme) })

    // The pane stays where it opened. The conversation is one tap away and says why nothing is sent.
    await page.getByRole('tab', { name: 'Conversation' }).click()
    await expect(page.getByText('No conversation to show for this session. Use the Terminal tab.')).toBeVisible()
    await expect(
      page.getByText('Messages from the phone do not reach this session. Use the Terminal tab.')
    ).toBeVisible()
    await page.screenshot({ path: shot('session-conversation', scheme) })
  })

  // A terminal that is the first pane is told the room it has, and a way to change the view stays in
  // view. Three checks: the tab row where the window has room for it, and on a short window (530 high or
  // less, 480 wide or less) the dock's control, since the terminal's pane collapses the tab row there;
  // the size that the phone told the host last fits the terminal and is not short of the room by two
  // rows or more; and the surface clips what does not fit. The stand-in host makes no frame for a later
  // told size, so the rows drawn in the page are not what these checks read.
  for (const [width, height] of [
    [320, 480],
    [320, 568],
    [390, 844]
  ] as const) {
    test(`opens a session on its terminal inside its room and keeps a way to change the view in view, ${String(width)} by ${String(height)}, ${scheme}`, async ({
      page
    }) => {
      await page.emulateMedia({ colorScheme: scheme })
      await page.setViewportSize({ width, height })
      await page.goto('/harness.html?surface=ios&session=8a7b6c50-22bb-4c3d-8e4f-000000000101')
      await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
      await expect(page.getByTestId('mobile-terminal-line').first()).toBeVisible()
      if (height <= 530 && width <= 480) {
        // The tab row is clipped and out of the flow: its box is its own frame (the padding and the border,
        // which the collapse leaves) and a touch at the centre of that box reaches nothing of it. The dock's
        // control stands inside the window and takes a touch.
        await expect
          .poll(
            () =>
              page.evaluate(() => {
                const row = document.querySelector('.m-session .segmented')
                if (row === null) return 'no tab row'
                const box = row.getBoundingClientRect()
                const hit = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2)
                const framed = box.width <= 12 && box.height <= 12
                return framed && (hit === null || !row.contains(hit)) ? 'collapsed' : 'drawn'
              }),
            { message: 'the tab row is collapsed on a short window' }
          )
          .toBe('collapsed')
        await expect
          .poll(
            () =>
              page.evaluate(() => {
                const control = document.querySelector<HTMLElement>('[data-testid="show-conversation"]')
                if (control === null) return 'no control'
                const box = control.getBoundingClientRect()
                const x = box.left + box.width / 2
                const y = box.top + box.height / 2
                const inside = box.width > 0 && box.height > 0 && x > 0 && x < window.innerWidth && y > 0 && y < window.innerHeight
                const hit = document.elementFromPoint(x, y)
                return inside && hit !== null && control.contains(hit) ? 'reached' : 'not reached'
              }),
            { message: 'a touch at the centre of the dock’s control reaches it, inside the window' }
          )
          .toBe('reached')
      } else {
        // Every tab is what a touch at its centre reaches.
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
            { message: 'a touch at the centre of each tab reaches that tab' }
          )
          .toEqual([true, true, true])
      }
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

  // The dock's control is the way back only where the dock stands. A terminal pane with no live screen
  // has none, so on a short window, with or without a keyboard, the tab row stays and the tab that the
  // pane's sentence names is one press away.
  for (const [state, covered] of [
    ['', 0],
    [', under a keyboard', 200]
  ] as const) {
    test(`keeps the tab row on a terminal pane with no live screen and changes the pane on a press of the tab it names, 320 by 480${state}, ${scheme}`, async ({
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
      await expect(sentence).toContainText('Use the Output tab')
      await expect(sentence).toBeInViewport()
      // No control of the dock stands.
      await expect(page.locator('.ms-dock')).toHaveCount(0)
      await expect(page.getByTestId('show-conversation')).toHaveCount(0)
      // The tab row is drawn, and a touch at the centre of each tab reaches it, inside the window.
      await expect
        .poll(() => readTabRow(page), { message: 'the tab row is drawn and each tab is reached by a touch at its centre' })
        .toEqual({ collapsed: false, tabs: [true, true, true] })
      await page.screenshot({ path: shot(`terminal-no-live-screen-320x480${covered > 0 ? '-keyboard' : ''}`, scheme) })

      await page.getByRole('tab', { name: 'Output', exact: true }).click()
      await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'output')
      await expect(page.getByRole('tab', { name: 'Output', exact: true })).toHaveAttribute('aria-selected', 'true')
    })
  }
}

// The largest text size on the narrowest screen: two computers, a card's open details and the
// question of Forget stay inside the screen, the words of a card keep more than half of it, and
// every control keeps its touch size in both directions.
const LARGEST = 53 / 17
const TARGETS = { ios: 44, android: 48 } as const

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
