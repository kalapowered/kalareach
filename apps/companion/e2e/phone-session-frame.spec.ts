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

        // The count on the way back stands clear of the arrow's strokes, whatever the text size.
        await expect(page.getByTestId('waiting-mark')).toBeVisible()
        const clear = await page.evaluate(() => {
          const mark = document.querySelector('[data-testid="waiting-mark"]')
          const stroke = document.querySelector('.m-topbar .m-back svg path')
          if (mark === null || stroke === null) return null
          const a = mark.getBoundingClientRect()
          const b = stroke.getBoundingClientRect()
          return a.right <= b.left || a.left >= b.right || a.bottom <= b.top || a.top >= b.bottom
        })
        expect(clear, 'the count on the way back stands clear of the arrow').toBe(true)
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
  await expect(page.getByRole('button', { name: /^Back to sessions/ })).toBeVisible()
  await page.evaluate(() => {
    window.krTestHost?.pressBack()
  })
  await expect(page.getByRole('heading', { level: 1, name: 'Sessions' })).toBeVisible()
  await expect(page.locator('.m-session')).toHaveCount(0)
  expect(await page.evaluate(() => window.krTestHost?.appLeft.count)).toBe(0)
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

type Box = readonly [number, number, number, number]

/** The rectangle of the first element that matches `selector`: left, top, width, height. */
function rectangleOf(page: Page, selector: string): Promise<Box> {
  return page.locator(selector).first().evaluate((element): Box => {
    const box = element.getBoundingClientRect()
    return [box.left, box.top, box.width, box.height]
  })
}

/**
 * Resolves once the face that the words of the switch row use is loaded and drawn. The page's font is swapped in where it has
 * loaded, and a row that is as wide as its words changes width by a fraction of a pixel when it is: a rectangle read before
 * that is the fallback font's, and no later rectangle of the same row equals it.
 */
async function rowFontDrawn(page: Page): Promise<void> {
  const loaded = await page.evaluate(async () => {
    await document.fonts.load('400 14px Lexend')
    return document.fonts.check('400 14px Lexend')
  })
  expect(loaded, 'the font of the switch row’s words is loaded').toBe(true)
  await framesDrawn(page, 2)
}

for (const surface of ['ios', 'android'] as const) {
  test(`the switch is one node with one rectangle in both views, on ${surface}`, async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 844 })
    await page.goto(`/harness.html?surface=${surface}&session=${SESSION}`)
    await expect(page.getByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
    await rowFontDrawn(page)
    await page.locator('.ms-body > .ms-switch').evaluate((slot) => {
      ;(window as unknown as { krSwitch?: Element }).krSwitch = slot.firstElementChild ?? undefined
    })
    // The slot carries the space under the row as its own padding in the terminal view, so that nothing shows through it
    // where the row stays at the top: the slot's height is the row's and that space. Where it lies and how wide it is, and
    // the whole rectangle of the row, are the same in both views.
    const where = async (): Promise<number[][]> => {
      const [left, top, width] = await rectangleOf(page, '.ms-body > .ms-switch')
      return [[left, top, width], [...(await rectangleOf(page, '.ms-body > .ms-switch > :first-child'))]]
    }
    const inChat = await where()
    await page.getByRole('tab', { name: 'Terminal' }).click()
    await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
    await expect.poll(where, { message: 'the row stands where it stood in Chat' }).toEqual(inChat)
    const same = await page.evaluate(
      () => document.querySelector('.ms-body > .ms-switch')?.firstElementChild === (window as unknown as { krSwitch?: Element }).krSwitch
    )
    expect(same, 'the row is not made again at a change of view').toBe(true)
  })

  test(`an arrow key changes the view and the focus stays on the switch, on ${surface}`, async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 844 })
    await page.goto(`/harness.html?surface=${surface}&session=${SESSION}`)
    const chat = page.getByRole('tab', { name: 'Chat' })
    const terminal = page.getByRole('tab', { name: 'Terminal' })
    await expect(chat).toHaveAttribute('aria-selected', 'true')
    await chat.focus()
    await expect(chat).toBeFocused()
    await page.keyboard.press('ArrowRight')
    await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
    await expect(terminal, 'the focus is on the choice that the arrow key chose').toBeFocused()
    await page.keyboard.press('ArrowLeft')
    await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'semantic')
    await expect(chat).toBeFocused()
  })
}

test('a slot with nothing in it takes no room of its own: the view starts where the switch row ends, which every session draws', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 })
  await page.goto('/harness.html?surface=ios&tab=attention')
  // A session in which no conversation is served: it still draws the switch, and with no notice the notices slot is empty.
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
  // The empty slot (the notices) takes no room of its own, so the switch row is the first thing in the body and the
  // view starts where the row and the space under it end: one row under the body's top and no more.
  const body = await rectangleOf(page, '.ms-body')
  const row = await rectangleOf(page, '.ms-body > .ms-switch')
  const view = await rectangleOf(page, '.ms-body > .ms-view')
  expect(row[1] - body[1], 'the switch row starts at the top of the body').toBeCloseTo(0, 0)
  // The view starts where the row and its margin end, within two pixels.
  const margin = await page
    .locator('.ms-body > .ms-switch')
    .evaluate((slot) => Number.parseFloat(getComputedStyle(slot).marginBottom) || 0)
  expect(Math.abs(view[1] - body[1] - (row[3] + margin)), 'the view starts where the switch row and its margin end').toBeLessThanOrEqual(2)
})

/** The most that the page gets to draw `count` frames in, in milliseconds. */
const FRAMES_BOUND_MS = 5000

/** Resolves once the page has drawn `count` frames, and fails with the count drawn where it has not within its bound. */
function framesDrawn(page: Page, count: number): Promise<void> {
  return page.evaluate(
    ([wanted, bound]) =>
      new Promise<void>((resolve, reject) => {
        let drawn = 0
        const timer = setTimeout(() => {
          reject(new Error(`the page drew ${String(drawn)} of ${String(wanted)} frames within ${String(bound)} ms`))
        }, bound)
        const next = (left: number): void => {
          if (left === 0) {
            clearTimeout(timer)
            resolve()
          } else
            requestAnimationFrame(() => {
              drawn += 1
              next(left - 1)
            })
        }
        next(wanted)
      }),
    [count, FRAMES_BOUND_MS] as const
  )
}

interface Seen {
  readonly top: number | null
  readonly grid: { columns: number; rows: number } | null
  readonly told: number
}

/** The terminal's top edge, and the grid that the host was last told with how many grids it has been told. */
function terminalSeen(page: Page): Promise<Seen> {
  return page.evaluate(() => {
    const surface = document.querySelector('[data-testid="mobile-terminal"]')
    const grids = window.krTestHost?.terminalViews.at(-1)?.grids ?? []
    const last = grids.at(-1)
    return {
      top: surface === null ? null : surface.getBoundingClientRect().top,
      grid: last === undefined ? null : { columns: last.columns, rows: last.rows },
      told: grids.length
    }
  })
}

/** Records in `window.krSwitchMotion` every transition and animation that starts on the switch row. */
function watchSwitchMotion(page: Page): Promise<void> {
  return page.evaluate(() => {
    const moved: string[] = []
    ;(window as unknown as { krSwitchMotion?: string[] }).krSwitchMotion = moved
    for (const kind of ['transitionrun', 'animationstart'] as const) {
      document.addEventListener(
        kind,
        (event) => {
          if (event.target instanceof Element && event.target.closest('.ms-switch') !== null) moved.push(kind)
        },
        true
      )
    }
  })
}

/** The controls of the terminal view's foot, by their names. */
function footOf(page: Page) {
  return [
    ['the switch to take control', page.getByRole('switch', { name: 'Take control' })],
    ['the Escape key', page.getByRole('button', { name: 'Escape' })],
    ['the button of more keys and options', page.getByRole('button', { name: 'More keys and options' })]
  ] as const
}

/** Waits until the terminal and the grid told to the host are at rest: two reads, two frames apart, are the same. */
async function terminalAtRest(page: Page, message: string): Promise<Seen> {
  await expect
    .poll(
      async () => {
        const first = await terminalSeen(page)
        await framesDrawn(page, 2)
        return JSON.stringify(first) === JSON.stringify(await terminalSeen(page))
      },
      { message }
    )
    .toBe(true)
  return await terminalSeen(page)
}

/**
 * After the host's answer: a settled interval (two frames, and two more) in which the terminal's top edge, the grid that
 * the host was told and the count of grids it was told are as they were, the foot's controls stand, and no transition or
 * animation started or runs on the switch row.
 */
async function expectNothingMoved(page: Page, before: Seen, what: string): Promise<void> {
  await framesDrawn(page, 2)
  const after = await terminalSeen(page)
  await framesDrawn(page, 2)
  const settled = await terminalSeen(page)
  expect(after.top, 'the terminal has a top edge').not.toBeNull()
  expect(after.top ?? 0, `the terminal’s top edge is where it was before ${what}`).toBeCloseTo(before.top ?? 0, 1)
  expect(after.grid, `the grid told to the host is the grid it was told before ${what}`).toEqual(before.grid)
  expect(after.told, `the host was told no further grid after ${what}`).toBe(before.told)
  expect(settled, 'the terminal and the told grid stay as they are after the interval').toEqual(after)
  for (const [name, control] of footOf(page)) await expect(control, `${name} stands after ${what}`).toBeVisible()
  const motion = await page.evaluate(() => (window as unknown as { krSwitchMotion?: string[] }).krSwitchMotion ?? [])
  expect(motion, 'no transition or animation starts on the switch row').toEqual([])
  const running = await page.evaluate(() => document.querySelector('.ms-switch')?.getAnimations({ subtree: true }).length ?? 0)
  expect(running, 'no animation or transition runs on the switch row after it settled').toBe(0)
}

test('the switch row stands from the first drawing and nothing moves when the host serves a conversation late', async ({
  page
}) => {
  await page.setViewportSize({ width: 390, height: 844 })
  await page.goto('/harness.html?surface=ios&tab=attention')
  // The motion on the switch row is watched from before the session is entered, so that its first drawing is watched too,
  // and the host's answer to the read of the conversation is held until the assertions of the first state have ended.
  await watchSwitchMotion(page)
  await page.evaluate(() => {
    ;(window as unknown as { krHeld?: { readonly count: number; release(): void } }).krHeld = window.krTestHost?.hold('sessionConversation')
  })
  // A session in which no agent is bound: it opens on its conversation with the switch row drawn. The stand-in computes a
  // held answer when the read is made, so the conversation that the host will say it serves is set before the read is.
  const working = await page.evaluate(() => {
    const added = window.krTestHost?.addWorkingSession() ?? ''
    if (added !== '') window.krTestHost?.records.setConversation(added, 'served')
    document.dispatchEvent(new Event('visibilitychange'))
    return added
  })
  expect(working).not.toBe('')
  await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: /^Sessions/ }).click()
  await page.locator(`.pl-row[data-session="${working}"]`).click()
  const row = page.getByRole('tablist', { name: 'Session view' })
  await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'semantic')
  // The read was made and the host has not answered it: the first state is the one of a host that is late.
  await expect
    .poll(() => page.evaluate(() => (window as unknown as { krHeld?: { readonly count: number } }).krHeld?.count ?? 0), {
      message: 'reads of the conversation that the host holds'
    })
    .toBeGreaterThan(0)
  await expect(row, 'the switch row stands before the host serves a conversation').toHaveCount(1)
  await expect(page.locator('.ms-switch > *'), 'the switch slot holds the row from the first drawing').toHaveCount(1)
  // Nothing on the row moved from before the session was entered to the end of the first state.
  const movedAtEntry = await page.evaluate(
    () => (window as unknown as { krSwitchMotion?: string[] }).krSwitchMotion ?? ['not watched']
  )
  expect(movedAtEntry, 'no transition or animation starts on the switch row as the session is entered').toEqual([])
  // The person chooses the terminal; it stays where it was while the host's answers come.
  await page.getByRole('tab', { name: 'Terminal' }).click()
  await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
  await expect(page.getByTestId('mobile-terminal')).toBeVisible()
  await expect.poll(async () => (await terminalSeen(page)).grid, { message: 'the grid told to the host' }).not.toBeNull()
  await framesDrawn(page, 2)
  for (const [name, control] of footOf(page)) await expect(control, `${name} stands before the answer`).toBeVisible()
  // Let the person's tab selection finish while the host still holds its answer.
  await expect.poll(() => page.locator('.ms-switch').evaluate((node) =>
    node.getAnimations({ subtree: true }).length
  ), { message: 'the tab selection has settled before the host answers' }).toBe(0)
  const before = await terminalAtRest(page, 'the terminal and the grid told to the host are at rest before the answer')
  // From here the watch counts what the page does when the host answers, and not the person's own press of the tab.
  await page.evaluate(() => {
    ;(window as unknown as { krSwitchMotion?: string[] }).krSwitchMotion?.splice(0)
  })

  // The host's answer to the read of the conversation, let go now, says it serves one (it was computed when the read was
  // made, with the conversation served): the row stays, and the terminal stays chosen.
  await page.evaluate(() => {
    ;(window as unknown as { krHeld?: { release(): void } }).krHeld?.release()
  })
  await expect(row, 'the switch row stays once the host serves a conversation').toHaveCount(1)
  await expect(page.getByRole('tab', { name: 'Terminal' })).toHaveAttribute('aria-selected', 'true')
  await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
  await expectNothingMoved(page, before, 'the host served a conversation')
})

test('the view that the route named stays when the host answers late, and nothing moves', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 })
  await page.goto('/harness.html?surface=ios&tab=attention')
  await watchSwitchMotion(page)
  // The host's answer to the read of the conversation is held until the case lets it go, as a slow host holds it.
  await page.evaluate(() => {
    ;(window as unknown as { krHeld?: { readonly count: number; release(): void } }).krHeld = window.krTestHost?.hold('sessionConversation')
  })
  await page.getByRole('button', { name: /^Open terminal/ }).first().click()
  await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
  await expect(page.getByTestId('mobile-terminal')).toBeVisible()
  // The read was made and the host has not answered it: what follows is the answer of a host that was late, not a read that had not begun.
  await expect
    .poll(() => page.evaluate(() => (window as unknown as { krHeld?: { readonly count: number } }).krHeld?.count ?? 0), {
      message: 'reads of the conversation that the host holds'
    })
    .toBeGreaterThan(0)
  await expect.poll(async () => (await terminalSeen(page)).grid, { message: 'the grid told to the host before its answer' }).not.toBeNull()
  for (const [name, control] of footOf(page)) await expect(control, `${name} stands before the host answers`).toBeVisible()
  const before = await terminalAtRest(page, 'the terminal and the grid told to the host are at rest before the host answers')

  await page.evaluate(() => {
    ;(window as unknown as { krHeld?: { release(): void } }).krHeld?.release()
  })
  await expect(page.getByRole('tab', { name: 'Terminal' }), 'the view that the route named stays chosen').toHaveAttribute('aria-selected', 'true')
  await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
  await expectNothingMoved(page, before, 'the host answered')
})
