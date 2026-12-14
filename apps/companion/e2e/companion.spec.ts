/**
 * The interface in a real browser engine, driven the way a person drives it.
 *
 * The bundle under test is the one the desktop shell loads; only the host differs. What these
 * cover that a component test cannot is everything that needs layout and a real renderer: the
 * terminal's cells, the sheet's gesture, the colour modes, and the scroll position that decides
 * whether the view is following.
 *
 * Every screenshot goes under the test artefact directory, and each one is named for the requirement row it closes.
 */

import { Buffer } from 'node:buffer'
import { platform } from 'node:os'

import { expect, test, type Locator, type Page } from './page-errors'

import { RECORD_VERSION, SUBMISSIONS_KEY } from '../src/mobile/model/store'
import type { Submission } from '../src/model/receipts'

import { PRESENTATION_DEADLINE } from './bounds'
import { screenshotPath } from './evidence'
import { bringAboveKeyboard, keyboard } from './keyboard'
import {
  expectBodyFound,
  expectGivingWay,
  expectGroupAccess,
  type GroupPart,
  overrunning,
  pastTheEdge,
  printRoom,
  roomSums,
  stopWrapping
} from './layout'
import { pressAtCentre } from './press-at'

/** Opens the phone's retained output where the live screen stands: from the terminal, by the tray's item. */
async function openPhoneOutput(page: Page): Promise<void> {
  await page.getByRole('tab', { name: 'Terminal' }).click()
  await page.getByRole('button', { name: 'More keys and options' }).click()
  await page.getByTestId('tray-output').click()
}

/**
 * The keys of the platform's own Shift-Tab, which goes back to the control before the focus. WebKit on a Mac passes
 * over a button that has no tab index unless Option is held, so the case holds it there, as the walks of the other
 * specs do.
 */
function shiftTab(browserName: string): string {
  return `${browserName === 'webkit' && platform() === 'darwin' ? 'Alt+' : ''}Shift+Tab`
}

/** Where a screenshot for the evidence goes. */
function shot(name: string): string {
  return screenshotPath(`kr-companion-${name}`)
}

/**
 * Takes a screenshot for this browser once every transition on the page has finished or been
 * cancelled, so none is caught halfway. Each engine keeps its own.
 */
async function still(page: Page, name: string): Promise<void> {
  await page.evaluate(() =>
    Promise.all(document.getAnimations().map((animation) => animation.finished.catch(() => undefined)))
  )
  await page.screenshot({ path: shot(`${name}-${test.info().project.name}`) })
}

async function open(page: Page, hash = ''): Promise<void> {
  await page.goto(`/harness.html${hash}`)
  await page.waitForSelector('.app-shell')
}

async function openSession(page: Page): Promise<void> {
  await open(page)
  await page.getByRole('button', { name: 'Sessions' }).click()
  await page.getByTestId('session-row-1').click()
  await page.getByTestId('conversation').waitFor()
}

/**
 * Takes control of the open raw view, as the person does, and waits until the session has given
 * it: on the desktop the mode button looks around; on the phone the one switch is on. The scripted
 * host holds the view's take.
 */
async function takeControl(page: Page): Promise<void> {
  await page
    .getByRole('switch', { name: 'Take control' })
    .or(page.getByRole('button', { name: 'Take control' }))
    .click()
  await expect(
    page.getByRole('button', { name: 'Look around' }).or(page.getByRole('switch', { name: 'Take control', checked: true }))
  ).toBeVisible()
  await expect
    .poll(async () => page.evaluate(() => window.krTestHost?.terminalViews.at(-1)?.control.state))
    .toBe('controlling')
}

/**
 * Opens the raw view of the first session and takes control of it, as the person does: the launch
 * surface on the view's own link then reads the input as held here.
 */
async function openControlledTerminal(page: Page): Promise<void> {
  await openSession(page)
  await page.getByRole('tab', { name: 'Terminal' }).click()
  await page.getByTestId('raw-terminal').waitFor()
  await takeControl(page)
}

/** Every wheel turn, key, text and paste the newest raw view took for the program, in order. */
async function programInputs(page: Page) {
  return page.evaluate(() =>
    (window.krTestHost?.terminalViews.at(-1)?.inputs ?? []).filter(
      (input) => input.kind !== 'take' && input.kind !== 'release'
    )
  )
}

/**
 * Opens the phone with an action on `sessionId` whose outcome nobody has confirmed, as the device
 * keeps one across a restart. Until a receipt settles it, that session sends nothing more.
 */
async function withUnconfirmedAction(page: Page, sessionId: string): Promise<void> {
  const unconfirmed: Submission = {
    localId: `local:${sessionId}:1`,
    actionId: null,
    label: 'cargo test',
    text: 'cargo test',
    state: 'unknown',
    createdAtMs: 1,
    error: null
  }
  await page.addInitScript(
    ({ key, record }) => {
      localStorage.setItem(key, JSON.stringify(record))
    },
    { key: SUBMISSIONS_KEY, record: { version: RECORD_VERSION, value: [unconfirmed] } }
  )
}

/**
 * Puts one file on the open session's draft, as the person does: the conversation's attach control, the
 * files choice of its sheet and the file the system's picker returns. The draft is one with the terminal
 * view's, so the file stands on it there too.
 */
async function putFileOnDraft(page: Page): Promise<void> {
  await page.getByRole('tab', { name: 'Chat' }).click()
  const chooser = page.waitForEvent('filechooser')
  await page.getByRole('button', { name: 'Attach a photo or file' }).click()
  await page.getByRole('button', { name: 'Files', exact: true }).click()
  await (await chooser).setFiles({
    name: 'notes-for-the-next-run.txt',
    mimeType: 'text/plain',
    buffer: Buffer.from('a picked file')
  })
  await expect(page.getByTestId('draft-attachments')).toBeVisible()
}

/**
 * Sets a person's own text size on the page before it loads, so the page lays itself out at that
 * size from its first frame, as a phone that already had the setting opens it.
 */
async function withTextSize(page: Page, size: string): Promise<void> {
  await page.addInitScript((scale) => {
    // The document may not have its root element yet: the size goes on it the moment it does.
    const apply = (): boolean => {
      const root = document.documentElement as HTMLElement | null
      if (root === null) return false
      root.style.fontSize = scale
      // What the page's own scripts found on the root before any of them ran, for a test to say.
      ;(window as unknown as { krTextSizeAtLoad?: string }).krTextSizeAtLoad = scale
      return true
    }
    if (!apply()) {
      new MutationObserver((_, observer) => {
        if (apply()) observer.disconnect()
      }).observe(document, { childList: true })
    }
  }, size)
}

/**
 * The text sizes at which a claim about room is held: the ordinary size and 150 per cent, where the room
 * exists, and the largest, where it is cut down and the claim is the one the screen can keep.
 */
const ROOM_SIZES = [
  { label: 'the ordinary text size', percent: '100%' },
  { label: '150 per cent text', percent: '150%' },
  { label: 'the largest text', percent: '312%' }
] as const

/** Each of `items` with each of the text sizes, in order. */
function acrossSizes<T>(items: readonly T[]): Array<{ item: T; size: (typeof ROOM_SIZES)[number] }> {
  return items.flatMap((item) => ROOM_SIZES.map((size) => ({ item, size })))
}

/**
 * Sets the ratio the system gives the page, on the root before the page loads, as a phone that
 * already had the setting opens it: the root's text is the platform's, multiplied by it.
 */
async function withSystemTextScale(page: Page, ratio: number): Promise<void> {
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
  }, ratio)
}

/**
 * Sets the page's face to one as wide as the Linux runner draws with, from the page's first frame:
 * DejaVu Sans sets the same text about a tenth wider across a line than a phone's or a Mac's face
 * does, and Verdana is as wide and every Mac has it.
 */
async function withWideFace(page: Page): Promise<void> {
  await page.addInitScript(() => {
    const css = ':root { --font-ui: Verdana, "DejaVu Sans", sans-serif !important; }'
    const apply = (): boolean => {
      const root = document.documentElement as HTMLElement | null
      if (root === null) return false
      const style = document.createElement('style')
      style.textContent = css
      root.append(style)
      return true
    }
    if (!apply()) {
      new MutationObserver((_, observer) => {
        if (apply()) observer.disconnect()
      }).observe(document, { childList: true })
    }
  })
}

/** Where the focus is, as the element's tag and id, or `body` where nothing holds it. */
async function focusedNow(page: Page): Promise<string> {
  return page.evaluate(() =>
    document.activeElement === document.body
      ? 'body'
      : `${document.activeElement?.tagName.toLowerCase()}#${document.activeElement?.id}`
  )
}

/**
 * Where this engine leaves the focus when a button a pointer pressed goes from the page. Engines and
 * their ports differ: some focus a button that a press lands on, so the focus goes with it, and some
 * focus the nearest element that can take it, which stays. What a page leaves alone is therefore
 * found by pressing a stand-in that sits beside `beside`, in the same parent, and taking it away as
 * the page takes a button away.
 */
async function whereAPressedButtonLeavesTheFocus(page: Page, beside: Locator): Promise<string> {
  await beside.evaluate((control) => {
    const standIn = document.createElement('button')
    standIn.type = 'button'
    standIn.id = 'stand-in-for-a-pressed-button'
    standIn.textContent = 'Stand-in'
    control.after(standIn)
  })
  await page.locator('#stand-in-for-a-pressed-button').click()
  await page.evaluate(() => {
    document.getElementById('stand-in-for-a-pressed-button')?.remove()
  })
  return focusedNow(page)
}

/**
 * Holds a test to its text size having been the page's from its first frame: a size set after the
 * page loaded lays the page out once at the base size first, and a layout that only holds after a
 * second pass is not the layout a person with the setting opens.
 */
async function expectTextSizeFromLoad(page: Page, size: string): Promise<void> {
  expect(
    await page.evaluate(() => (window as unknown as { krTextSizeAtLoad?: string }).krTextSizeAtLoad),
    `the text size ${size} is set before the page loads`
  ).toBe(size)
}

/**
 * How far `locator`'s element runs outside what a person sees of it: outside the screen, or
 * outside any box around it that clips what it holds. Zero when it is whole in view.
 */
async function hiddenPart(locator: Locator): Promise<number> {
  return locator.evaluate((element) => {
    const box = element.getBoundingClientRect()
    let top = 0
    let bottom = window.innerHeight
    for (let around = element.parentElement; around !== null; around = around.parentElement) {
      const style = getComputedStyle(around)
      if (style.overflowY === 'visible' && style.overflowX === 'visible') continue
      const clip = around.getBoundingClientRect()
      top = Math.max(top, clip.top)
      bottom = Math.min(bottom, clip.bottom)
    }
    return Math.max(0, top - box.top) + Math.max(0, box.bottom - bottom)
  })
}

/**
 * How far the focus ring around `locator`'s element runs outside what a person sees of it, on its
 * most hidden side: outside the screen, or outside any box around it that clips what it holds.
 * Zero when the whole ring is in view, and endless when the element draws no ring at all.
 */
async function ringHidden(locator: Locator): Promise<number> {
  return locator.evaluate((element) => {
    const style = getComputedStyle(element)
    if (style.outlineStyle === 'none' || !(parseFloat(style.outlineWidth) > 0)) return Infinity
    const ring = Math.max(0, parseFloat(style.outlineWidth) + parseFloat(style.outlineOffset))
    const box = element.getBoundingClientRect()
    const seen = { top: 0, right: window.innerWidth, bottom: window.innerHeight, left: 0 }
    for (let around = element.parentElement; around !== null; around = around.parentElement) {
      const clipping = getComputedStyle(around)
      if (clipping.overflowY === 'visible' && clipping.overflowX === 'visible') continue
      const clip = around.getBoundingClientRect()
      seen.top = Math.max(seen.top, clip.top)
      seen.right = Math.min(seen.right, clip.right)
      seen.bottom = Math.min(seen.bottom, clip.bottom)
      seen.left = Math.max(seen.left, clip.left)
    }
    return Math.max(
      0,
      seen.top - (box.top - ring),
      box.right + ring - seen.right,
      box.bottom + ring - seen.bottom,
      seen.left - (box.left - ring)
    )
  })
}

/** Waits for the page to draw two frames, so that a layout or a scroll that began has been painted. */
async function twoFrames(page: Page): Promise<void> {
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
}

/**
 * Waits until `locator`'s box is the same on two reads with a settle of two frames between them: a control
 * that is still moving (a keyboard that comes up, a scroll that has not ended) is not where a finger meets it.
 */
async function atRest(page: Page, locator: Locator, what: string): Promise<void> {
  await expect
    .poll(
      async () => {
        const first = await locator.boundingBox()
        await twoFrames(page)
        return JSON.stringify(first) === JSON.stringify(await locator.boundingBox())
      },
      { message: `${what} comes to rest` }
    )
    .toBe(true)
}

test.describe('the attention inbox', () => {
  test('shows the four states and never calls a lost connection a failure', async ({ page }) => {
    await open(page)
    await expect(page.getByTestId('attention-pending_decision').first()).toBeVisible()
    await expect(page.getByTestId('attention-failed_action')).toBeVisible()
    await expect(page.getByTestId('attention-awaiting_review')).toBeVisible()
    await expect(page.getByTestId('attention-notice')).toContainText('It is not a request from the host.')
    const disconnected = page.getByTestId('attention-disconnected')
    await expect(disconnected).toBeVisible()
    await expect(disconnected).toContainText('may still be running')
    await expect(disconnected).not.toContainText(/failed|stuck/i)
    await page.screenshot({ path: shot('attention-13.01'), fullPage: true })
  })

  // KR-REQ-13.07: an approval is decided by a completed press. A press that slides off the control
  // decides nothing, including through the click the browser sends after the release, and a
  // completed press decides once.
  test('a press that slides off an approval decides nothing', async ({ page }) => {
    await open(page)
    const allow = page.getByTestId('approval').getByRole('button', { name: 'Allow once' })
    // What the session's worker holds for the request: pending until a decision reaches it.
    const state = (): Promise<string | null> =>
      page.evaluate(
        () =>
          window.krTestHost?.records.agentOf('8a7b6c50-22bb-4c3d-8e4f-000000000101').resources[0]
            ?.state ?? null
      )
    expect(await state()).toBe('pending')

    await pressAtCentre(page, allow, 'Allow once on the approval')
    const box = await allow.boundingBox()
    if (!box) throw new Error('the approval has no control')
    await page.mouse.move(box.x + box.width / 2, box.y + box.height + 160, { steps: 6 })
    await page.mouse.up()
    expect(await state()).toBe('pending')

    await allow.click()
    await expect(page.locator('.toast').getByText('You chose “Allow once”.')).toBeVisible()
    expect(await state()).toBe('resolved')
  })

  test('shows what a decision is about, and what the agent sent, before it is allowed', async ({
    page
  }) => {
    await open(page)
    const approval = page.getByTestId('approval')
    await expect(approval.getByRole('heading')).toContainText('scripts/release.sh --publish')
    await approval.getByText('What the agent sent').click()
    await expect(approval.getByTestId('approval-source')).toContainText('execCommandApproval')
    await still(page, 'approval-11.26')
  })
})

// KR-REQ-13.15: the conversation keeps up with new entries only while the reader is at its live
// end, leaves a reader who scrolled away where they are, and a change of view and back returns them
// to the same place. KR-REQ-13.03: the draft written meanwhile is kept across the same two changes,
// with the reader's place.
test.describe('the conversation keeps its place', () => {
  const MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

  /** Records `count` entries of the main agent, and has the page read them at once. */
  async function written(page: Page, count: number, from: number): Promise<void> {
    await page.evaluate(
      ({ session, count, from }) => {
        for (let index = 0; index < count; index += 1) {
          window.krTestHost?.records.appendEntry(
            session,
            'message',
            `Entry ${from + index}: ${'a line that wraps across the conversation '.repeat(4)}`
          )
        }
        document.dispatchEvent(new Event('visibilitychange'))
      },
      { session: MAIN, count, from }
    )
  }

  /** The node the reader is looking at and how far its top is from the top of the view. */
  const reading = (scroll: Locator) =>
    scroll.evaluate((element) => {
      for (const node of element.querySelectorAll<HTMLElement>('[data-node-id]')) {
        if (node.offsetTop + node.offsetHeight > element.scrollTop) {
          return { id: node.dataset.nodeId ?? '', offset: Math.round(node.offsetTop - element.scrollTop) }
        }
      }
      return null
    })

  const atEnd = (scroll: Locator) =>
    scroll.evaluate((element) => element.scrollHeight - element.scrollTop - element.clientHeight < 4)

  test('follows only at the live end, and returns the reader to their place', async ({ page }) => {
    await openSession(page)
    const scroll = page.getByTestId('conversation-scroll')
    await written(page, 40, 1)
    await expect(scroll.locator('[data-node-id$=":45"]')).toBeAttached()
    await expect.poll(() => atEnd(scroll)).toBe(true)

    // At the live end, a new entry is followed.
    await written(page, 1, 41)
    await expect(scroll.locator('[data-node-id$=":46"]')).toBeAttached()
    await expect.poll(() => atEnd(scroll)).toBe(true)

    // Scrolled away, the reader stays where they are when another arrives.
    await scroll.evaluate((element) => {
      element.scrollTop = element.scrollHeight / 3
    })
    await expect(scroll).toHaveAttribute('data-following', 'false')
    const before = await reading(scroll)
    expect(before).not.toBeNull()
    await written(page, 1, 42)
    await expect(scroll.locator('[data-node-id$=":47"]')).toBeAttached()
    expect(await reading(scroll)).toEqual(before)

    // A draft is being written where the reader is. To the terminal and back: the same node, the
    // same distance from the top, and the same draft.
    await page.getByTestId('composer-input').fill('half a thought, written while reading')
    await page.getByRole('tab', { name: 'Terminal' }).click()
    await page.getByTestId('raw-terminal').waitFor()
    await page.getByRole('tab', { name: 'Conversation' }).click()
    await expect(scroll).toBeVisible()
    await expect.poll(() => reading(scroll)).toEqual(before)
    await expect(page.getByTestId('composer-input')).toHaveValue('half a thought, written while reading')
    await page.screenshot({ path: shot(`conversation-place-13.15-${test.info().project.name}`) })
  })

  // KR-REQ-13.03: the terminal keeps its own place across the same pane change. The scripted host
  // stands for native code, which restores the place the last view showed before it draws anything.
  test('the terminal keeps its place', async ({ page }) => {
    await openSession(page)
    await page.getByRole('tab', { name: 'Terminal' }).click()
    const surface = page.getByTestId('terminal-surface')
    await expect(page.getByTestId('terminal-grid')).toBeVisible()
    const firstRow = () =>
      page
        .getByTestId('terminal-grid')
        .locator('[data-testid="terminal-piece"][data-line="0"]')
        .allTextContents()
        .then((pieces) => pieces.join(''))
    await expect.poll(firstRow).toBe('$ cargo test -p kr-client')
    // Into the history, as far as the wheel goes.
    await surface.hover()
    await page.mouse.wheel(0, -2000)
    await expect.poll(firstRow).toBe('$ echo earlier 1')

    await page.getByRole('tab', { name: 'Conversation' }).click()
    await expect(page.getByTestId('conversation-scroll')).toBeVisible()
    await page.getByRole('tab', { name: 'Terminal' }).click()
    await expect(page.getByTestId('terminal-grid')).toBeVisible()
    await expect.poll(firstRow).toBe('$ echo earlier 1')
    await page.screenshot({ path: shot(`terminal-place-13.03-${test.info().project.name}`) })

    // The live screen is where taking control and a return to the live end go.
    await page.getByRole('button', { name: 'Take control' }).click()
    await expect.poll(firstRow).toBe('$ cargo test -p kr-client')
  })
})

// KR-REQ-13.03: the status line and the restore note in the tray both fit at 360 px.
test.describe('the terminal place note on a phone', () => {
  const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

  const cases = ['ios', 'android'].flatMap((surface) => ['100%', '200%'].map((scale) => ({ surface, scale })))
  for (const { surface, scale } of cases) {
    const suffix = surface === 'ios' ? '' : ' on Android'
    test(`fits 360 px wide with text at ${scale}, collapsed and expanded${suffix}`, async ({ page }) => {
      await withTextSize(page, scale)
      await page.setViewportSize({ width: 360, height: 720 })
      await page.goto(`/harness.html?surface=${surface}&session=${SESSION_MAIN}`)
      await page.getByRole('tab', { name: 'Terminal' }).click()
      await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
      // The status line gives the viewport explanation priority here. The tray shows the restore note.
      const slot = page.locator('.ms-thin')
      await expect(slot).toBeAttached()
      // Empty, the slot is still in the accessibility tree, so its words are announced when they come.
      await expect(page.getByRole('status').and(slot)).toHaveCount(1)
      const fits = async (what: string, drawn: Locator, box: Locator) => {
        const [inner, outer, past] = await Promise.all([
          drawn.boundingBox(),
          box.boundingBox(),
          page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth)
        ])
        expect(inner, `${what}: the note is drawn`).not.toBeNull()
        expect(past, `${what}: the page does not run sideways`).toBeLessThanOrEqual(0)
        expect((inner?.x ?? 0) + (inner?.width ?? 0), `${what}: inside its paragraph`).toBeLessThanOrEqual(
          (outer?.x ?? 0) + (outer?.width ?? 0) + 1
        )
        expect((inner?.x ?? 0) + (inner?.width ?? 0), `${what}: inside the window`).toBeLessThanOrEqual(360)
        expect(inner?.x ?? -1, `${what}: inside the window`).toBeGreaterThanOrEqual(0)
      }
      const eachNote = async (when: string, expanded: boolean) => {
        for (const kind of ['gone', 'unavailable', 'different'] as const) {
          await page.evaluate((note) => {
            window.krTestHost?.terminalViews.at(-1)?.show(undefined, undefined, note)
          }, kind)
          if (expanded) {
            const badge = page.getByTestId('terminal-place-note')
            await expect(badge).toHaveAttribute('data-kind', kind)
            await fits(`${kind}, ${when}`, badge, badge.locator('xpath=ancestor::p[1]'))
          } else {
            await expect(slot).not.toBeEmpty()
            await expect(slot).toHaveAttribute('data-tier', 'presentation')
            const presentation = slot.getByTestId('terminal-presentation')
            await expect(presentation).toHaveAttribute('aria-expanded', 'false')
            await expect(presentation).toHaveText('Compatibility')
            await expect(presentation).toHaveAccessibleName(
              'Compatibility. This view is shown a viewport because the terminal profile its client declared is not one this build has qualified. Show all of it.'
            )
            await fits(`${kind}, ${when}`, slot, slot)
          }
        }
      }
      await eachNote('collapsed', false)
      // The words follow the person's text size: their computed size at this scale is the scale times
      // their size at 100%.
      const wordsSize = () => slot.evaluate((words) => Number.parseFloat(getComputedStyle(words).fontSize))
      const scaled = await wordsSize()
      await page.evaluate(() => {
        document.documentElement.style.fontSize = '100%'
      })
      const plain = await wordsSize()
      await page.evaluate((size) => {
        document.documentElement.style.fontSize = size
      }, scale)
      expect(scaled, 'the words grow with the text size').toBeCloseTo(plain * (Number.parseFloat(scale) / 100), 1)
      const more = page.getByRole('button', { name: 'More keys and options' })
      await expect(more).toBeVisible()
      await more.click()
      await expect(more).toHaveAttribute('aria-expanded', 'true')
      await eachNote('expanded', true)
      await page.screenshot({ path: shot(`terminal-note-13.03-${surface}-${scale}-${test.info().project.name}`) })
    })
  }
})

// KR-REQ-13.15: the retained output is read a page at a time with its cursor and byte bound, the
// window moves towards older and newer output with the reader's page kept where it is, and a change
// of view and back returns the reader to the same place.
test.describe("a session's retained output", () => {
  const MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

  /** The page the reader is looking at and how far its top is from the top of the view. */
  const reading = (scroll: Locator) =>
    scroll.evaluate((element) => {
      for (const block of element.querySelectorAll<HTMLElement>('[data-from]')) {
        if (block.offsetTop + block.offsetHeight > element.scrollTop) {
          return {
            from: block.dataset.from ?? '',
            offset: Math.round(block.offsetTop - element.scrollTop)
          }
        }
      }
      return null
    })

  test('moves both ways with the reader kept in place, and returns them after a change of view', async ({
    page
  }) => {
    // More output than one page carries.
    await page.goto('/harness.html')
    await page.waitForSelector('.app-shell')
    await page.evaluate((session) => {
      const lines: string[] = []
      for (let index = 0; index < 4000; index += 1) {
        lines.push(`line ${String(index).padStart(4, '0')} \u001b[2m${'of retained output '.repeat(2)}\u001b[0m`)
      }
      window.krTestHost?.records.appendOutput(session, `\r\n${lines.join('\r\n')}\r\n`)
    }, MAIN)
    await page.getByRole('button', { name: 'Sessions' }).click()
    await page.getByTestId('session-row-1').click()
    await page.getByRole('tab', { name: 'Output' }).click()
    const scroll = page.getByTestId('output-scroll')
    await expect(scroll).toContainText('line 3999')
    await expect(scroll).toHaveAttribute('data-following', 'true')
    await expect(scroll).not.toContainText('\u001b')

    // Up to the top of the window: the page before is read, and the line the reader is at stays put.
    const pages = () => scroll.locator('[data-from]').count()
    const before = await pages()
    /**
     * The first line whose label is at or under the top of the view, and how far its top is from it:
     * a character is measured, as the pane's own spec does, and not the top of a page, which moves
     * where the text that the page begins with is cut or joined.
     */
    const lineAt = () =>
      scroll.evaluate((element) => {
        const top = element.getBoundingClientRect().top + element.clientTop
        const walker = document.createTreeWalker(element, NodeFilter.SHOW_TEXT)
        for (let node = walker.nextNode(); node !== null; node = walker.nextNode()) {
          const text = node.textContent ?? ''
          for (const match of text.matchAll(/line (\d{4}) /g)) {
            const range = document.createRange()
            range.setStart(node, match.index)
            range.setEnd(node, match.index + 1)
            const box = range.getBoundingClientRect()
            if (box.top >= top) return { line: match[1] ?? '', offset: Math.round(box.top - top) }
          }
        }
        return null
      })
    // The read the scroll asks for is held until the page's place has been measured.
    await page.evaluate(() => {
      const held = window.krTestHost?.hold('historyPage')
      ;(window as unknown as { heldPages?: typeof held }).heldPages = held
    })
    await scroll.evaluate((element) => {
      element.scrollTop = 0
    })
    const top = await lineAt()
    expect(top).not.toBeNull()
    await page.evaluate(() => {
      ;(window as unknown as { heldPages?: { release: () => void } }).heldPages?.release()
    })
    await expect.poll(pages).toBeGreaterThan(before)
    await expect(scroll).toHaveAttribute('data-following', 'false')
    // The line that was at the top is where it was: the older page arrived above it, unseen.
    await expect
      .poll(async () => {
        const now = await lineAt()
        return now !== null && top !== null && now.line === top.line && Math.abs(now.offset - top.offset) <= 1
      })
      .toBe(true)
    const kept = await reading(scroll)

    // To the conversation and back: the same page, the same distance from the top.
    await page.getByRole('tab', { name: 'Conversation' }).click()
    await page.getByTestId('conversation').waitFor()
    await page.getByRole('tab', { name: 'Output' }).click()
    await expect.poll(() => reading(scroll)).toEqual(kept)
    await page.screenshot({ path: shot(`output-13.15-${test.info().project.name}`) })

    // Back down to the live end: newer pages are read and the view keeps up again.
    for (let step = 0; step < 20; step += 1) {
      await scroll.evaluate((element) => {
        element.scrollTop = element.scrollHeight
      })
      if ((await scroll.getAttribute('data-following')) === 'true') break
      await page.waitForTimeout(100)
    }
    await expect(scroll).toHaveAttribute('data-following', 'true')
    await expect(scroll).toContainText('line 3999')
  })
})

// KR-REQ-13.15: over a host this device is paired with, the output starts where the device's grant
// reaches. The reader is told that what comes before is not available to the device, and the read
// back stops there.
test.describe("a paired device's view of a session's retained output", () => {
  const MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

  test('ends at the first output the grant reaches, and says the output before it is not available', async ({
    page
  }) => {
    await page.goto('/harness.html')
    await page.waitForSelector('.app-shell')
    await page.evaluate((session) => {
      const lines: string[] = []
      for (let index = 0; index < 4000; index += 1) {
        lines.push(`line ${String(index).padStart(4, '0')} ${'of retained output '.repeat(2)}`)
      }
      const host = window.krTestHost
      host?.reachAsPairedDevice()
      // The grant reaches the last 100 KB: more than one page, and about half of what was written.
      host?.records.appendOutput(session, `\r\n${lines.join('\r\n')}\r\n`)
      const end = host?.records.outputEnd(session) ?? 0n
      host?.records.reachOutputFrom(session, end - 100_000n)
    }, MAIN)
    await page.getByRole('button', { name: 'Sessions' }).click()
    await page.getByTestId('session-row-1').click()
    await page.getByRole('tab', { name: 'Output' }).click()
    const scroll = page.getByTestId('output-scroll')
    await expect(scroll).toContainText('line 3999')

    // Back to the top, page by page, until the read stops at the grant's reach.
    const gap = page.getByTestId('output-gap')
    await expect(async () => {
      await scroll.evaluate((element) => {
        element.scrollTop = 0
      })
      await expect(gap).toBeVisible({ timeout: 250 })
    }).toPass({ timeout: 20_000 })
    await expect(gap).toHaveText('Output before this is not available to this device.')
    // What the grant does not reach is not on the page, and what it does is.
    await expect(scroll).not.toContainText('line 1000')
    await expect(scroll).toContainText('line 3999')
    await scroll.evaluate((element) => {
      element.scrollTop = 0
    })
    await expect(gap).toBeInViewport()
    await page.screenshot({ path: shot(`output-paired-13.15-${test.info().project.name}`) })
  })
})

test.describe('sessions', () => {
  test('a row carries the number, the directory, the attachments and the state', async ({
    page
  }) => {
    await open(page)
    await page.getByRole('button', { name: 'Sessions' }).click()
    const row = page.getByTestId('session-row-1')
    await expect(row).toContainText('/Users/rs/work/kalareach')
    await expect(row.getByTestId('attachment-count')).toHaveText('2')
    await expect(row).toContainText('Waiting for you')
    await page.screenshot({ path: shot('sessions-13.10'), fullPage: true })
  })
})

test.describe('the semantic view', () => {
  test('renders the document and keeps the draft across a change of view', async ({ page }) => {
    await openSession(page)
    await expect(page.getByText('Looking into why the reconnect test is flaky.')).toBeVisible()

    await page.getByTestId('composer-input').fill('half a thought')
    await page.getByRole('tab', { name: 'Terminal' }).click()
    await page.getByTestId('raw-terminal').waitFor()
    await page.getByRole('tab', { name: 'Conversation' }).click()
    await expect(page.getByTestId('composer-input')).toHaveValue('half a thought')
    await page.screenshot({ path: shot('conversation-13.03'), fullPage: true })
  })

  // A slash that a person writes is ordinary text: the field does not hint at a command, and nothing draws a list of
  // commands under it while the draft starts with one.
  test('draws no list of commands under the field for a draft that starts with a slash', async ({ page }) => {
    await openSession(page)
    const field = page.getByTestId('composer-input')
    await expect(field).toHaveAttribute('placeholder', 'Ask for something')
    const composer = page.getByTestId('composer')
    /** What the composer holds of controls: each button by its test id or its words. */
    const controls = (): Promise<string[]> =>
      composer.evaluate((node) =>
        Array.from(node.querySelectorAll('button')).map(
          (button) => button.getAttribute('data-testid') ?? (button.textContent ?? '').trim()
        )
      )
    const before = await controls()

    await field.pressSequentially('/com')
    await expect(field).toHaveValue('/com')
    // Two frames, so that a list that a change of the draft would draw has been drawn before it is looked for.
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
    await expect(page.getByTestId('slash-commands')).toHaveCount(0)
    await expect(composer.locator('ul, ol, [role="listbox"], [role="menu"]')).toHaveCount(0)
    expect(await controls(), 'the controls of the composer, with a slash typed').toEqual(before)
  })

  test('offers a way past an action nobody knows the end of, and fits a narrow window', async ({ page }) => {
    await openSession(page)
    await page.setViewportSize({ width: 360, height: 720 })
    await page.evaluate(() => {
      window.krTestHost?.leaveNextSendUnconfirmed()
    })
    await page.getByTestId('composer-input').fill('run the migration')
    await page.getByTestId('composer-send').click()
    const release = page.getByTestId('composer-send-anyway')
    await expect(release).toBeVisible()
    await expect(page.getByTestId('composer-send')).toBeDisabled()
    await expect(page.getByTestId('composer-reason')).toContainText('may still run')

    const roots = ['[data-testid="composer-reason"]', '[data-testid="composer-send-anyway"]']
    for (const root of roots) {
      expect(await overrunning(page, root), `lines of ${root} that run past the window or their box`).toEqual([])
    }
    // The passing message that says the host could not confirm lies over the foot of the window.
    await page.locator('.toast').getByRole('button', { name: 'Dismiss' }).click()
    await still(page, 'send-anyway')
    // The control: with the reason kept from wrapping, the same measure sees it run out.
    await stopWrapping(page, [roots[0] ?? ''])
    expect(await overrunning(page, roots[0] ?? ''), 'the measure sees a reason that cannot wrap').not.toEqual([])

    // Pressing it sends the text again, as an action of its own.
    await release.click()
    await expect.poll(() => page.evaluate(() => window.krTestHost?.submissions)).toBe(2)
  })

  test('a markdown link opens through the backend and never navigates the page', async ({
    page
  }) => {
    await openSession(page)
    const link = page.getByRole('button', { name: 'the reconnect notes' })
    await expect(link).toBeVisible()
    await link.click()
    await expect(page.locator('.toast')).toContainText('docs.example.org')
    expect(page.url()).toContain('/harness.html')
  })

  // KR-REQ-13.11: the buttons that start something at a verified prompt name their program. At the
  // largest text size on a window as narrow as a phone's each label wraps inside its button and each
  // button lies inside the window; none is cut off.
  for (const [width, height] of [
    [1280, 720],
    [390, 844]
  ] as const) {
    for (const [size, ratio] of [
      ['default', 1],
      ['largest', 53 / 17]
    ] as const) {
      test(`keeps each launch button whole at the ${size} text size, ${width} px wide`, async ({ page }) => {
        await withSystemTextScale(page, ratio)
        await withWideFace(page)
        // The window is opened at the desktop's own size, which has the navigation the session is
        // reached through, and made the size under test once the session is on it.
        await openControlledTerminal(page)
        await page.setViewportSize({ width, height })
        const surface = page.getByTestId('launch-surface')
        await expect(surface).toBeVisible()
        await expect(surface.getByRole('button', { name: /Claude Code/ })).toBeEnabled()
        await surface.scrollIntoViewIfNeeded()

        const buttons = await surface.getByRole('button').evaluateAll((all) =>
          all.map((button) => {
            const box = button.getBoundingClientRect()
            return {
              name: (button.textContent ?? '').trim(),
              right: box.right,
              left: box.left,
              // A label wider than its button, whether it is drawn past it or cut off by it.
              spill: button.scrollWidth - button.clientWidth
            }
          })
        )
        expect(buttons.map((each) => each.name)).toContain('Gemini CLI')
        for (const each of buttons) {
          expect(each.right, `${each.name} ends inside the window`).toBeLessThanOrEqual(width + 0.5)
          expect(each.left, `${each.name} starts inside the window`).toBeGreaterThanOrEqual(-0.5)
          expect(each.spill, `${each.name} holds its whole label`).toBeLessThanOrEqual(1)
        }
        expect(await overrunning(page, '[data-testid="launch-surface"]')).toEqual([])
        // The window is made tall enough to hold the section rather than the capture being stitched
        // together, which would draw the window's own floating parts where they never are.
        const held = Math.ceil((await surface.boundingBox())?.height ?? 0)
        await page.setViewportSize({ width, height: height + held })
        await surface.screenshot({
          path: shot(`launch-buttons-${size}-${width}-${test.info().project.name}`)
        })
      })
    }
  }

  test('draws the offers, lights them on the terminal view, and disables them when the prompt moves', async ({
    page
  }) => {
    await openControlledTerminal(page)
    const surface = page.getByTestId('launch-surface')
    for (const label of ['Claude Code', 'Codex CLI', 'Gemini CLI']) {
      await expect(surface.getByRole('button', { name: new RegExp(label) })).toBeEnabled()
    }
    await page.screenshot({ path: shot('launch-13.11'), fullPage: true })

    await page.evaluate(() => {
      window.krTestHost?.changePromptGeneration()
      // The page is shown again, which reads the surface at once instead of a cadence later.
      document.dispatchEvent(new Event('visibilitychange'))
    })
    await expect(page.getByTestId('launch-stale')).toBeVisible()
    await expect(surface.getByRole('button', { name: /Claude Code/ })).toBeDisabled()
  })

  test('stops following when the reader scrolls up, and follows again at the end', async ({
    page
  }) => {
    await openSession(page)
    await page.evaluate(() => {
      for (let index = 0; index < 400; index += 1) {
        window.krTestHost?.appendNode({
          id: `bulk-${index}`,
          revision: '1',
          body: { kind: 'message', author: 'agent', text: `line ${index}` }
        } as never)
      }
    })
    const scroller = page.getByTestId('conversation-scroll')
    // The burst is folded in on an animation frame, so the view has the content before the scroll
    // position means anything. These two say the folding is over: the last line of the burst is
    // drawn, and the view is still at the live end. Nothing else arrives after that, and the window
    // only changes when the reader scrolls, so the height the scrolls below are measured against
    // has finished moving. The bound is only there to stop a machine that has stopped drawing.
    await expect(page.getByText('line 399')).toBeVisible({ timeout: PRESENTATION_DEADLINE })
    await expect(scroller).toHaveAttribute('data-following', 'true')

    await scroller.evaluate((element) => {
      element.scrollTop = Math.round(element.scrollHeight / 4)
    })
    await expect(scroller).toHaveAttribute('data-following', 'false')

    // Reading at the top brings more of the document in, and the reader keeps their place rather
    // than being thrown to the end of the new window.
    await scroller.evaluate((element) => {
      element.scrollTop = 0
    })
    await expect
      .poll(async () => scroller.evaluate((element) => element.scrollTop), {
        timeout: PRESENTATION_DEADLINE
      })
      .toBeGreaterThan(0)
    await expect(scroller).toHaveAttribute('data-following', 'false')

    // Scrolling down brings the rest of the document in a window at a time. The view follows
    // again when it reaches the live end, and not at the bottom of every window on the way. Each
    // turn of this brings one more window in, so how many turns it takes and how long each one
    // costs are the document's and the machine's answers; the bound below is only a hang bound.
    await expect
      .poll(
        async () => {
          await scroller.evaluate((element) => {
            element.scrollTop = element.scrollHeight
          })
          return scroller.getAttribute('data-following')
        },
        { timeout: PRESENTATION_DEADLINE }
      )
      .toBe('true')
  })
})

test.describe('reading once it is listening', () => {
  /** Where a screenshot for this browser goes, so each engine keeps its own. */
  const shotFor = (name: string): string => shot(`${name}-${test.info().project.name}`)

  // KR-REQ-13.11: a button drawn at one prompt is pressed after the prompt moved. The session
  // refuses the quote, nothing is shown as started, and the buttons are disabled.
  test('refuses a launch whose prompt moved, and shows no success', async ({ page }) => {
    await openControlledTerminal(page)
    const surface = page.getByTestId('launch-surface')
    await expect(surface.getByRole('button', { name: /Claude Code/ })).toBeEnabled()
    // No read lands between the change and the press, which would disable the button before it is
    // pressed: the press is what the host refuses.
    await page.evaluate(() => {
      window.krTestHost?.hold('launchSurface')
      window.krTestHost?.changePromptGeneration()
    })
    await surface.getByRole('button', { name: /Claude Code/ }).click()

    await expect(page.locator('.toast')).toContainText('The prompt changed before the launch was installed')
    await expect(page.locator('.toast')).not.toContainText('started')
    expect(await page.evaluate(() => window.krTestHost?.launches.length)).toBe(0)
    await expect(surface.getByRole('button', { name: /Claude Code/ })).toBeDisabled()
    await page.screenshot({ path: shotFor('launch-13.11-overtaken'), fullPage: true })
  })

  // KR-REQ-13.02: before its first answer the session view claims nothing: no lost contact and no
  // launch button.
  test('the session view claims nothing before its first answer', async ({ page }) => {
    await open(page)
    const complete = await page.evaluateHandle(() => {
      const host = window.krTestHost
      if (!host) throw new Error('the harness has no scripted host')
      return host.holdRegistrations()
    })
    await page.getByRole('button', { name: 'Sessions' }).click()
    await page.getByTestId('session-row-1').click()
    await page.getByTestId('conversation').waitFor()

    await expect(page.getByText('Not in contact with this host')).toHaveCount(0)
    await expect(page.getByTestId('launch-surface')).toHaveCount(0)
    await page.screenshot({ path: shotFor('session-13.02-before-answer'), fullPage: true })

    await complete.evaluate((done) => {
      done()
    })
    await expect(page.getByText('Session 1 · Waiting for you')).toBeVisible()
    await expect(page.getByTestId('launch-take-control')).toBeVisible()
    await expect(page.getByText('Not in contact with this host')).toHaveCount(0)
  })

  // KR-REQ-13.02: the phone's shell, its inbox and its account, before and after their first
  // answers. The shell registers as the page loads, so the registrations are held from then.
  test('the phone claims nothing before its first answers', async ({ page }) => {
    await page.addInitScript(() => {
      let host: unknown
      Object.defineProperty(window, 'krTestHost', {
        configurable: true,
        get: () => host,
        set: (controls: { holdRegistrations: () => () => void }) => {
          host = controls
          ;(window as unknown as { krRegistered: () => void }).krRegistered =
            controls.holdRegistrations()
        }
      })
    })
    await page.goto('/harness.html?surface=ios')
    const connection = page.locator('.m-connection')

    // Neither contact nor its loss: the bar says it is checking, with no dot to colour.
    await expect(connection).toHaveText('Checking the connection…')
    await expect(connection.locator('.status-dot')).toHaveCount(0)
    await expect(page.getByText('Reading the inbox…')).toBeVisible()
    await page.screenshot({ path: shotFor('phone-13.02-before-answer'), fullPage: true })
    await page.getByRole('button', { name: 'Settings' }).click()
    await page.getByTestId('settings-account').click()
    await expect(page.getByTestId('mobile-account')).toHaveAttribute('aria-busy', 'true')
    await expect(page.getByRole('button', { name: 'Sign in' })).toHaveCount(0)
    await page.screenshot({ path: shotFor('phone-account-before-answer'), fullPage: true })

    await page.evaluate(() => {
      ;(window as unknown as { krRegistered: () => void }).krRegistered()
    })
    await expect(connection).toHaveText('')
    await expect(page.getByRole('button', { name: 'Sign in' })).toBeVisible()
    await page.getByRole('button', { name: /^Needs you/ }).click()
    // A failed action is a note of the place, drawn under its All filter beside the decisions.
    await page.getByRole('button', { name: 'All', exact: true }).click()
    await expect(page.locator('[data-kind="failed_action"]')).toBeVisible()
    await page.screenshot({ path: shotFor('phone-13.02-after-answer'), fullPage: true })
  })
})

test.describe('nothing claimed before the first answer', () => {
  /** Where a screenshot for this browser goes, so each engine keeps its own. */
  const shotFor = (name: string): string => shot(`${name}-${test.info().project.name}`)

  /**
   * Holds the shell's first connection read from the moment the scripted host exists, before the
   * page has asked anything, and keeps the held read where the test can answer it.
   */
  async function holdFirstConnectionRead(page: Page): Promise<void> {
    await page.addInitScript(() => {
      let host: unknown
      Object.defineProperty(window, 'krTestHost', {
        configurable: true,
        get: () => host,
        set: (controls: { hold: (read: string) => unknown }) => {
          host = controls
          ;(window as unknown as { krHeldConnection: unknown }).krHeldConnection =
            controls.hold('connectionState')
        }
      })
    })
  }

  /** Answers the held connection read. */
  async function answerConnection(page: Page): Promise<void> {
    await page.evaluate(() => {
      ;(window as unknown as { krHeldConnection: { release: () => void } }).krHeldConnection.release()
    })
  }

  for (const [label, size] of [
    ['desktop', { width: 1280, height: 800 }],
    ['phone-width', { width: 390, height: 844 }]
  ] as const) {
    // KR-REQ-13.02: the desktop bar says neither "connected" nor "not in contact" before the shell
    // has answered; it says it is checking, with no dot.
    test(`the desktop bar claims nothing before its first answer, at ${label} width`, async ({ page }) => {
      await page.setViewportSize(size)
      await holdFirstConnectionRead(page)
      await open(page)
      const connection = page.locator('.topbar .connection')

      await expect(connection).toHaveText('Checking the connection…')
      await expect(connection.locator('.status-dot')).toHaveCount(0)
      await page.screenshot({ path: shotFor(`desktop-13.02-before-answer-${label}`), fullPage: true })

      await answerConnection(page)
      await expect(connection).toHaveText('Connected to this machine')
      await expect(connection.locator('.status-dot')).toHaveCount(1)
    })
  }

  // KR-REQ-13.02: a phone session opened from a notification claims no loss of contact before the
  // shell has answered. A session has a bar of its own that says nothing of the connection, and the
  // shell's line of connection words is not drawn there, so nothing on the screen claims it either way.
  test('a phone session opened from a notification claims nothing before its first answer', async ({
    page
  }) => {
    await page.setViewportSize({ width: 390, height: 844 })
    await holdFirstConnectionRead(page)
    await page.goto('/harness.html?surface=ios&session=8a7b6c50-22bb-4c3d-8e4f-000000000101')
    const bar = page.locator('.m-sessionbar')
    await expect(bar).toBeVisible()

    await expect(page.locator('.m-connection')).toHaveCount(0)
    await expect(bar).not.toContainText(/connect|contact/i)
    await expect(page.getByText('Not in contact with this host')).toHaveCount(0)
    await page.screenshot({ path: shotFor('phone-session-13.02-before-answer'), fullPage: true })

    await answerConnection(page)
    await expect(page.getByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
    await expect(page.getByLabel('Message this session')).toBeVisible()
    await expect(page.locator('.m-connection')).toHaveCount(0)
    await expect(page.getByText('Not in contact with this host')).toHaveCount(0)
  })
})

test.describe('the words of a live connection in the desktop bar', () => {
  /** Where a screenshot for this browser goes, so each engine keeps its own. */
  const shotFor = (name: string): string => shot(`${name}-${test.info().project.name}`)

  const LONG_NAME =
    'The shared build machine in the second floor lab, rack four, left side, behind the printers and the old plotter'

  test('names a paired host and not this machine, and keeps a long name whole in the words', async ({
    page
  }) => {
    await page.setViewportSize({ width: 1280, height: 800 })
    await open(page)
    const connection = page.locator('.topbar .connection')

    // The host on this computer keeps its words.
    await expect(connection).toHaveText('Connected to this machine')

    await page.evaluate(() => {
      window.krTestHost?.reachAsPairedDevice()
    })
    await expect(connection).toHaveText('Connected to Studio')
    await expect(connection.locator('.status-dot')).toHaveCount(1)
    await page.screenshot({ path: shotFor('desktop-connection-paired-1280'), fullPage: true })

    // A name as long as a sentence, at a narrow window: the words keep the state first and the whole
    // name, and the bar does not widen the page. The bar's height is not measured here.
    await page.setViewportSize({ width: 320, height: 720 })
    await page.evaluate((name) => {
      window.krTestHost?.setHostInUse({ kind: 'paired', reference: 'studio-reference', name })
    }, LONG_NAME)
    await expect(connection).toHaveText(`Connected to ${LONG_NAME}`)
    expect(await connection.locator('.status-words').textContent()).toBe(`Connected to ${LONG_NAME}`)
    expect(
      await page.evaluate(() => document.documentElement.scrollWidth <= document.documentElement.clientWidth)
    ).toBe(true)
    await page.screenshot({ path: shotFor('desktop-connection-paired-long-320'), fullPage: true })

    // The host on this computer again.
    await page.evaluate(() => {
      window.krTestHost?.reachAsOwner()
      window.krTestHost?.setHostInUse({ kind: 'local' })
    })
    await expect(connection).toHaveText('Connected to this machine')
  })
})

test.describe('closing a session', () => {
  // KR-REQ-07.54: the built application shows what closing does before the close is committed.
  test('says what closing does before it is committed', async ({ page }) => {
    await openSession(page)
    await page.getByTestId('close-session').click()
    const consequence = page.getByTestId('close-consequence')
    await expect(consequence).toContainText('Approvals that are waiting are invalidated')
    await expect(consequence).toContainText('Retained history is kept')
    await page.screenshot({ path: shot('close-07.54'), fullPage: true })
  })
})

test.describe('settings over a live session', () => {
  // KR-REQ-13.09: the desktop's navigation has Attention, Sessions and Hosts, and its settings open
  // over a live session without leaving it: the conversation and the composer stay behind the
  // sheet, and are there once it goes.
  test('opens over the session and can be dragged away', async ({ page }) => {
    await openSession(page)
    await expect(
      page.getByRole('complementary', { name: 'Workspace navigation' }).locator('nav').getByRole('button')
    ).toContainText(['Attention', 'Sessions', 'Hosts'])
    await page.getByTestId('open-settings').click()
    const sheet = page.getByTestId('sheet')
    // The surface is still arriving when the engine first calls it visible, and it says which of
    // the three it is doing. Both the picture and the grip's position would otherwise be taken off
    // a surface that is still travelling: where it was, not where the person would grab it.
    await expect(sheet).toHaveAttribute('data-presentation', 'here', {
      timeout: PRESENTATION_DEADLINE
    })
    await expect(page.getByTestId('composer')).toBeVisible()
    await page.screenshot({ path: shot('settings-13.09'), fullPage: true })

    const grip = page.getByTestId('sheet-grip')
    const box = await grip.boundingBox()
    if (!box) throw new Error('the sheet has no grip')
    await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2)
    await page.mouse.down()
    await page.mouse.move(box.x + box.width / 2, box.y + 120, { steps: 6 })
    await page.mouse.move(box.x + box.width / 2, box.y + 420, { steps: 6 })
    await page.mouse.up()
    // The flick is taken at once; the surface then leaves over as many frames as the machine gives
    // it, which is what this waits for.
    await expect(sheet).toBeHidden({ timeout: PRESENTATION_DEADLINE })
    await expect(page.getByTestId('conversation')).toBeVisible()
    await expect(page.getByTestId('composer')).toBeVisible()
  })

  // KR-REQ-25.08: answering a question is explained before a viewer can be given it, and photographed.
  test('explains what answering means before a viewer can be given it', async ({ page }) => {
    await openSession(page)
    await page.getByTestId('open-settings').click()
    await page.getByRole('button', { name: 'Sharing' }).click()
    await expect(page.getByTestId('answering-explanation')).toContainText(
      'input the agent may act on'
    )
    await page.screenshot({ path: shot('sharing-25.08'), fullPage: true })
  })

  // KR-REQ-25.08: an invitation shows what it carries before it exists, and issues exactly that.
  test('shows what an invitation carries before it exists, and issues exactly that', async ({
    page
  }) => {
    await openSession(page)
    await page.getByTestId('open-settings').click()
    await page.getByRole('button', { name: 'Sharing' }).click()
    const carries = page.getByTestId('invitation-carries')
    await expect(carries).toContainText('See what the session shows and does from when you invite, or from the earlier activity you choose')
    await page.getByRole('switch', { name: 'Let a viewer answer questions' }).click()
    await expect(carries.locator('[data-notice="agent_permissions"]')).toBeVisible()
    await page.getByRole('radio', { name: /Sam's iPhone/ }).check()
    // What the selection carries is a consequence, understood before the invitation can be issued.
    await expect(page.getByTestId('invite')).toBeDisabled()
    await page.getByRole('checkbox', { name: /I understand this lets Sam/ }).check()
    await still(page, 'sharing-25.08-invitation')
    await page.getByTestId('invite').click()
    await expect(page.locator('.toast').getByText(/Invitation ready for Sam's iPhone/)).toBeVisible()
    await expect(page.getByTestId('issued-grants')).toContainText('Waiting to be accepted')
  })
})

test.describe('the raw terminal', () => {
  test('draws the projection and says where its palette came from', async ({ page }) => {
    await openSession(page)
    await page.getByRole('tab', { name: 'Terminal' }).click()
    const terminal = page.getByTestId('raw-terminal')
    await expect(terminal).toBeVisible()
    await expect(page.getByTestId('palette-provenance')).toContainText("the creating terminal's colours")
    await expect(page.getByTestId('terminal-grid')).toBeVisible()
    await expect(page.getByTestId('terminal-surface')).toContainText('cargo test -p kr-client')
    await page.screenshot({ path: shot('terminal-04.04'), fullPage: true })
  })

  test("draws the session's cursor where its screen has it", async ({ page }) => {
    await openSession(page)
    await page.getByRole('tab', { name: 'Terminal' }).click()
    const surface = page.getByTestId('terminal-surface')
    await expect(surface).toContainText('cargo test -p kr-client')
    // The scripted screen's cursor is on its sixth line, just after the prompt's "$ ".
    const cursor = page.getByTestId('terminal-cursor')
    await expect(cursor).toHaveAttribute('data-shape', 'block')
    const offsets = await page.evaluate(() => {
      const grid = document.querySelector<HTMLElement>('[data-testid="terminal-grid"]')
      const mark = document.querySelector<HTMLElement>('[data-testid="terminal-cursor"]')
      if (grid === null || mark === null) return null
      const gridBox = grid.getBoundingClientRect()
      const markBox = mark.getBoundingClientRect()
      const cellWidth = gridBox.width / Number(grid.dataset.columns)
      const cellHeight = gridBox.height / Number(grid.dataset.rows)
      return {
        across: Math.abs(markBox.left - gridBox.left - 2 * cellWidth),
        down: Math.abs(markBox.top - gridBox.top - 5 * cellHeight)
      }
    })
    expect(offsets?.across ?? Number.POSITIVE_INFINITY).toBeLessThan(0.5)
    expect(offsets?.down ?? Number.POSITIVE_INFINITY).toBeLessThan(0.5)
  })

  // KR-REQ-04.04: in a real engine, each piece stays in a box of its own at its canonical cells,
  // clipped to them, and no piece shifts the ones after it.
  test('draws every piece in a box of its own at its cells, whatever the browser makes of its text', async ({
    page
  }) => {
    await openSession(page)
    await page.getByRole('tab', { name: 'Terminal' }).click()
    const surface = page.getByTestId('terminal-surface')
    await expect(surface).toContainText('cargo test -p kr-client')
    await page.evaluate(() => {
      const plain = {
        background: 'default',
        blink: 'none',
        bold: false,
        faint: false,
        foreground: 'default',
        invisible: false,
        italic: false,
        overline: false,
        reverse: false,
        strikethrough: false,
        underline: 'none',
        underline_colour: 'default',
        vertical_align: 'baseline'
      } as const
      const at = (column: number, cells: number, text: string, bold = false, invisible = false) => ({
        column,
        cells,
        text,
        rendition: { ...plain, bold, invisible },
        hyperlink: null
      })
      window.krTestHost?.terminalViews[0]?.show({
        dimensions: { columns: '20', rows: '2' },
        window: { columns: 20, rows: 2, column: 0, line: 0, above: 0 },
        lines: [
          {
            row: '1',
            soft_wrapped: false,
            truncated: false,
            // An Arabic symbol an older table calls a mark, a mark with nothing before it, a wide
            // character, an emoji shown as a picture, a man and a joiner then a laptop as native
            // code places a man technologist, an invisible wide character, a Hebrew letter, a
            // heart shown as a picture in one cell, and a bold e.
            pieces: [
              at(0, 1, 'x'),
              at(1, 1, '\u{6de}'),
              at(2, 1, '\u{301}'),
              at(3, 2, '\u{4e2d}'),
              at(5, 2, '\u{1f44d}'),
              at(7, 2, '\u{1f468}\u{200d}'),
              at(9, 2, '\u{1f4bb}'),
              at(11, 2, '\u{4e2d}', false, true),
              at(13, 1, '\u{5e9}'),
              at(14, 1, '\u{2764}\u{fe0f}'),
              at(15, 1, 'e', true),
              at(16, 1, 'y')
            ]
          },
          {
            row: '2',
            soft_wrapped: false,
            truncated: false,
            // Two Arabic semicolons with marks, which a browser lays out right to left when they
            // share a run, then a bold x.
            pieces: [at(0, 1, '\u{61b}\u{64b}'), at(1, 1, '\u{61b}\u{64c}'), at(2, 1, 'x', true)]
          }
        ],
        cursor: null
      })
    })
    await expect(page.locator('[data-testid="terminal-piece"][data-line="0"][data-column="16"]')).toHaveText('y')
    // Every box, measured where the browser put it: at its column and line, exactly its cells wide,
    // and cutting what it holds at its edges.
    const misplaced = await page.evaluate(() => {
      const grid = document.querySelector<HTMLElement>('[data-testid="terminal-grid"]')
      if (grid === null) return ['no grid']
      const gridBox = grid.getBoundingClientRect()
      const cellWidth = gridBox.width / Number(grid.dataset.columns)
      const cellHeight = gridBox.height / Number(grid.dataset.rows)
      const wrong: string[] = []
      for (const box of Array.from(grid.querySelectorAll<HTMLElement>('[data-testid="terminal-piece"]'))) {
        const placed = box.getBoundingClientRect()
        const column = Number(box.dataset.column)
        const line = Number(box.dataset.line)
        const cells = Number(box.dataset.cells)
        const style = getComputedStyle(box)
        if (
          Math.abs(placed.left - gridBox.left - column * cellWidth) > 0.5 ||
          Math.abs(placed.top - gridBox.top - line * cellHeight) > 0.5 ||
          Math.abs(placed.width - cells * cellWidth) > 0.5 ||
          style.overflow !== 'hidden' ||
          style.unicodeBidi !== 'isolate'
        ) {
          wrong.push(`${line}:${column} ${box.textContent ?? ''}`)
        }
      }
      return wrong
    })
    expect(misplaced).toEqual([])
  })

  test('copies a selection of the screen as its lines, laid out by their cells', async ({ page }) => {
    await openSession(page)
    await page.getByRole('tab', { name: 'Terminal' }).click()
    await expect(page.getByTestId('terminal-surface')).toContainText('cargo test -p kr-client')
    // Text is selected in control mode: in view mode a drag moves the window.
    await takeControl(page)
    const copied = await page.evaluate(() => {
      const grid = document.querySelector('[data-testid="terminal-grid"]')
      if (grid === null) return null
      const range = document.createRange()
      range.selectNodeContents(grid)
      const selection = window.getSelection()
      selection?.removeAllRanges()
      selection?.addRange(range)
      const data = new DataTransfer()
      grid.dispatchEvent(new ClipboardEvent('copy', { clipboardData: data, bubbles: true, cancelable: true }))
      return data.getData('text/plain')
    })
    expect(copied?.split('\n')).toEqual([
      '$ cargo test -p kr-client',
      '   Compiling kr-client v0.1.0',
      '    Finished test profile in 12.4s',
      'ok    done',
      'test result: ok. 143 passed',
      '$'
    ])
  })

  // The same copy as a person makes it: a selection made with the pointer, copied with the keyboard.
  // Chromium's clipboard is read back. A page under test cannot read WebKit's, so there the text the
  // copy put on its clipboard data is read as the copy leaves it.
  test('copies a selection made with the pointer when the keyboard copies it', async ({
    page,
    context,
    browserName
  }) => {
    if (browserName === 'chromium') await context.grantPermissions(['clipboard-read', 'clipboard-write'])
    await openSession(page)
    await page.getByRole('tab', { name: 'Terminal' }).click()
    await expect(page.getByTestId('terminal-surface')).toContainText('cargo test -p kr-client')
    // Text is selected in control mode: in view mode a drag moves the window.
    await takeControl(page)
    await page.evaluate(() => {
      window.addEventListener('copy', (event) => {
        Object.assign(window, { krCopied: event.clipboardData?.getData('text/plain') ?? null })
      })
    })
    const piece = (line: number) =>
      page.locator(`[data-testid="terminal-piece"][data-line="${line}"][data-column="0"]`)
    const from = await piece(0).boundingBox()
    const to = await piece(2).boundingBox()
    if (from === null || to === null) throw new Error('the pieces are not laid out')
    await page.mouse.move(from.x + 1, from.y + from.height / 2)
    await page.mouse.down()
    await page.mouse.move(to.x + to.width - 1, to.y + to.height / 2, { steps: 8 })
    await page.mouse.up()
    expect(await page.evaluate(() => getSelection()?.toString() ?? '')).not.toBe('')

    await page.keyboard.press('ControlOrMeta+c')
    const copied = [
      '$ cargo test -p kr-client',
      '   Compiling kr-client v0.1.0',
      '    Finished test profile in 12.4s'
    ].join('\n')
    await expect
      .poll(() => page.evaluate(() => (window as unknown as { krCopied?: string | null }).krCopied))
      .toBe(copied)
    if (browserName === 'chromium') {
      expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(copied)
    }
  })

  test('opens its view at the grid its surface holds, with no size report after', async ({ page }) => {
    await openSession(page)
    await page.getByRole('tab', { name: 'Terminal' }).click()
    await expect(page.getByTestId('terminal-surface')).toContainText('cargo test -p kr-client')
    const grids = await page.evaluate(() => window.krTestHost?.terminalViews[0]?.grids ?? [])
    // The surface here holds far more than the grid a view opens at when nothing can be measured.
    expect(grids[0]).not.toEqual({ columns: 80, rows: 24 })
    expect(grids).toHaveLength(1)
  })

  test('reports the same columns when only the height of its surface changes', async ({ page }) => {
    await openSession(page)
    await page.getByRole('tab', { name: 'Terminal' }).click()
    const surface = page.getByTestId('terminal-surface')
    await expect(surface).toContainText('cargo test -p kr-client')
    const reported = () =>
      page.evaluate(() => window.krTestHost?.terminalViews[0]?.grids.at(-1) ?? null)
    const before = await reported()
    if (before === null) throw new Error('the view reported no grid')
    await surface.evaluate((element) => {
      ;(element as HTMLElement).style.minHeight = '520px'
    })
    await expect.poll(async () => (await reported())?.rows).toBeGreaterThan(before.rows)
    expect((await reported())?.columns).toBe(before.columns)
  })

  // KR-REQ-13.18: in control mode the wheel goes to the program at the cell under the pointer.
  test("gives the wheel to the program at the session's cell under the pointer once the person takes control", async ({
    page
  }) => {
    await openSession(page)
    await page.getByRole('tab', { name: 'Terminal' }).click()
    const surface = page.getByTestId('terminal-surface')
    const raw = page.getByTestId('raw-terminal')
    await expect(surface).toContainText('$ cargo test -p kr-client')
    // A view opens watching, in view mode: the wheel is the view's, and the program gets nothing.
    await expect(raw).toHaveAttribute('data-mode', 'view')
    await expect(page.getByTestId('terminal-mode')).toHaveText('View')

    // The person takes control, and the program gets the wheel at the cell under the pointer.
    await takeControl(page)
    await expect(raw).toHaveAttribute('data-mode', 'control')
    await expect(page.getByTestId('terminal-mode-sentence')).toHaveText(
      'Your keys go to the program; Control-Tab moves on. The program gets the wheel.'
    )
    const cell = await page.getByTestId('terminal-grid').evaluate((element) => {
      const box = element.getBoundingClientRect()
      const style = (element as HTMLElement).style
      return {
        x: box.x,
        y: box.y,
        width: parseFloat(style.width) / Number(element.getAttribute('data-columns')),
        height: parseFloat(style.lineHeight)
      }
    })
    // Over the session's column 4 and line 2, three rows of wheel towards the person.
    await page.mouse.move(cell.x + 4.5 * cell.width, cell.y + 2.5 * cell.height)
    await page.mouse.wheel(0, 3 * cell.height)
    await expect
      .poll(async () =>
        (await programInputs(page)).reduce((sum, input) => sum + (input.kind === 'wheel' ? input.turns : 0), 0)
      )
      .toBe(3)
    const turned = await programInputs(page)
    for (const input of turned) {
      expect(input).toMatchObject({ kind: 'wheel', take: 1, column: 4, line: 2, shift: false })
    }
    await expect(surface).toHaveAttribute('data-wheel-to-application', String(turned.length))

    // Looking around gives control back at once: the wheel moves the window again, and the program
    // gets nothing more.
    await page.getByRole('button', { name: 'Look around' }).click()
    await expect(raw).toHaveAttribute('data-mode', 'view')
    await page.mouse.move(cell.x + 4.5 * cell.width, cell.y + 2.5 * cell.height)
    await page.mouse.wheel(0, -3 * cell.height)
    await expect(page.getByTestId('terminal-position')).toContainText('Showing the history')
    expect(await programInputs(page)).toEqual(turned)
    await page.screenshot({ path: shot('terminal-modes-13.18'), fullPage: true })
  })
})

// KR-REQ-13.18, 13.17, 08.59, 08.56: while a raw view controls the program, the keys typed in it
// reach the program named, never spelled, Tab included, and Control-Tab moves on; text an input method
// commits goes as text, and a paste as a paste. On the phone the program's keyboard takes the field's
// place, and the terminal keys leave the focus in it.
test.describe("the program's keyboard", () => {
  const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

  /** A key's press or release under take 1, named as the page names it, with nothing held unless told. */
  const key = (name: string, event: 'press' | 'release', over: Record<string, unknown> = {}) => ({
    kind: 'key',
    take: 1,
    event,
    key: name,
    base: [...name].length === 1 ? name : null,
    keypad: null,
    shift: false,
    alt: false,
    control: false,
    caps_lock: false,
    num_lock: false,
    ...over
  })

  /** A paste of `text` into the focused control, as the platform's paste command fires it. */
  const paste = (page: Page, text: string) =>
    page.evaluate((pasted) => {
      const data = new DataTransfer()
      data.setData('text/plain', pasted)
      const event = new ClipboardEvent('paste', { clipboardData: data, bubbles: true, cancelable: true })
      document.activeElement?.dispatchEvent(event)
      return event.defaultPrevented
    }, text)

  test("the desktop's keys reach the program named, Tab included, and Control-Tab moves on", async ({ page }) => {
    await openSession(page)
    await page.getByRole('tab', { name: 'Terminal' }).click()
    await expect(page.getByTestId('terminal-surface')).toContainText('$ cargo test -p kr-client')
    await takeControl(page)
    const keyboard = page.getByLabel('Type to the program')
    // A click on the terminal that selects nothing puts the focus in the program's keyboard, and the
    // terminal shows the ring.
    const grid = page.getByTestId('terminal-grid')
    // What the click lands on and what has the focus afterwards are printed, so that a red here says where the focus went.
    const landedOn = await grid.evaluate((node) => {
      const box = node.getBoundingClientRect()
      const found = document.elementFromPoint(box.left + 4, box.top + 4)
      const named = (element: Element | null): string =>
        element === null ? 'nothing' : `${element.tagName.toLowerCase()}[${element.getAttribute('data-testid') ?? ''}].${String(element.className)}`
      return `${named(found)} inside ${named(found?.parentElement ?? null)}`
    })
    await grid.click({ position: { x: 4, y: 4 } })
    const focusedAfter = await page.evaluate(() => {
      const active = document.activeElement
      const selection = window.getSelection()
      const selected = selection?.toString().length ?? 0
      const typing = document.querySelector<HTMLTextAreaElement>('[data-program-keyboard]')
      return `${active === null ? 'nothing' : `${active.tagName.toLowerCase()}[${active.getAttribute('data-testid') ?? ''}].${String(active.className)}`} with ${String(selected)} characters selected, ${String(selection?.rangeCount ?? 0)} ranges, collapsed ${String(selection?.isCollapsed)}; the program's keyboard is ${typing === null ? 'not in the page' : `${typing.disabled ? 'disabled' : 'enabled'}, ${typing.getClientRects().length === 0 ? 'with no box' : 'with a box'}`}`
    })
    console.log(`DESKTOP-CLICK ${test.info().project.name}: the click at the grid's corner landed on ${landedOn}; afterwards the focus is on ${focusedAfter}`)
    await expect(keyboard).toBeFocused()
    const surface = page.getByTestId('terminal-surface')
    expect(await surface.evaluate((element) => getComputedStyle(element).outlineStyle)).toBe('solid')
    await page.keyboard.type('ls')
    await page.keyboard.press('Enter')
    await page.keyboard.press('Tab')
    await page.keyboard.press('Shift+Tab')
    await expect(keyboard).toBeFocused()
    await expect.poll(async () => (await programInputs(page)).length).toBe(10)
    expect(await programInputs(page)).toEqual([
      key('l', 'press'),
      key('l', 'release'),
      key('s', 'press'),
      key('s', 'release'),
      key('Enter', 'press'),
      key('Enter', 'release'),
      key('Tab', 'press'),
      key('Tab', 'release'),
      key('Tab', 'press', { shift: true }),
      key('Tab', 'release', { shift: true })
    ])
    // The keyboard's field shows nothing of what went.
    expect(await keyboard.inputValue()).toBe('​')
    await page.screenshot({ path: shot('terminal-keys-13.18'), fullPage: true })
    // Control-Tab moves on past the controls control mode disables; Control-Shift-Tab goes back.
    await page.keyboard.press('Control+Tab')
    await expect(page.getByRole('button', { name: 'Back to the conversation' })).toBeFocused()
    await keyboard.focus()
    await page.keyboard.press('Control+Shift+Tab')
    await expect(page.getByRole('button', { name: 'Look around' })).toBeFocused()
    await expect(surface).not.toHaveCSS('outline-style', 'solid')
    expect(await programInputs(page)).toHaveLength(10)
  })

  test('the desktop sends committed text as text and a paste as a paste, and inserts neither', async ({ page }) => {
    await openSession(page)
    await page.getByRole('tab', { name: 'Terminal' }).click()
    await expect(page.getByTestId('terminal-surface')).toContainText('$ cargo test -p kr-client')
    await takeControl(page)
    const keyboard = page.getByLabel('Type to the program')
    await keyboard.focus()
    // What an input method or dictation commits arrives as an insertion with no key.
    await page.keyboard.insertText('日本語')
    expect(await paste(page, 'echo one\necho two')).toBe(true)
    await expect.poll(async () => (await programInputs(page)).length).toBe(2)
    expect(await programInputs(page)).toEqual([
      { kind: 'text', take: 1, text: '日本語' },
      { kind: 'paste', take: 1, text: 'echo one\necho two' }
    ])
    expect(await keyboard.inputValue()).toBe('​')
    // A paste longer than one input carries says why, and nothing of it goes.
    expect(await paste(page, 'x'.repeat(64 * 1024))).toBe(true)
    await expect(page.getByTestId('terminal-mode-sentence')).toHaveText(
      'That paste did not reach the program: it is longer than one input can carry.'
    )
    await page.keyboard.press('q')
    await expect(page.getByTestId('terminal-mode-sentence')).toHaveText(
      'Your keys go to the program; Control-Tab moves on. The program gets the wheel.'
    )
    expect((await programInputs(page)).filter((input) => input.kind === 'paste')).toHaveLength(1)
  })

  test("the desktop draws an input method's composition at the cursor and sends what it commits once", async ({
    page,
    browserName
  }) => {
    // Only Chromium lets a test drive a real input method's composition.
    test.skip(browserName !== 'chromium', "composition is driven through Chromium's own input method events")
    await openSession(page)
    await page.getByRole('tab', { name: 'Terminal' }).click()
    await expect(page.getByTestId('terminal-surface')).toContainText('$ cargo test -p kr-client')
    await takeControl(page)
    await page.getByLabel('Type to the program').focus()
    const cdp = await page.context().newCDPSession(page)
    await cdp.send('Input.imeSetComposition', { text: 'にほん', selectionStart: 3, selectionEnd: 3 })
    const composing = page.getByTestId('terminal-composition')
    await expect(composing).toHaveText('にほん')
    const cursor = await page.getByTestId('terminal-cursor').boundingBox()
    const drawn = await composing.boundingBox()
    expect(drawn?.x).toBeCloseTo(cursor?.x ?? -1, 0)
    expect(drawn?.y).toBeCloseTo(cursor?.y ?? -1, 0)
    await page.screenshot({ path: shot('terminal-composition-08.56'), fullPage: true })
    expect(await programInputs(page)).toEqual([])
    await cdp.send('Input.insertText', { text: '日本' })
    await expect(composing).toHaveCount(0)
    await expect.poll(async () => programInputs(page)).toEqual([{ kind: 'text', take: 1, text: '日本' }])
    expect(await page.getByLabel('Type to the program').inputValue()).toBe('​')
  })

  test("the desktop's focus stays where the person left it after the program's keyboard, when control ends", async ({
    page
  }) => {
    await openSession(page)
    await page.getByRole('tab', { name: 'Terminal' }).click()
    await expect(page.getByTestId('terminal-surface')).toContainText('$ cargo test -p kr-client')
    await takeControl(page)
    await page.getByLabel('Type to the program').focus()
    // The person puts the focus on a control outside the view, and lets it go.
    await page.evaluate(() => {
      const elsewhere = document.body.appendChild(document.createElement('button'))
      elsewhere.textContent = 'Elsewhere'
      elsewhere.focus()
      elsewhere.blur()
    })
    await page.evaluate(() => {
      window.krTestHost?.terminalViews.at(-1)?.loseControl()
    })
    await expect(page.getByLabel('Type to the program')).toHaveCount(0)
    await expect(page.getByRole('button', { name: 'Take control' })).toBeEnabled()
    await expect(page.getByRole('button', { name: 'Take control' })).not.toBeFocused()
    expect(await page.evaluate(() => document.activeElement === document.body)).toBe(true)
  })

  for (const by of ['pointer', 'keyboard'] as const) {
    test(`the desktop's focus ${by === 'keyboard' ? 'goes to the mode button' : 'stays where a pointer left it'} when Attach again is pressed from the ${by}`, async ({
      page
    }) => {
      await openSession(page)
      await page.getByRole('tab', { name: 'Terminal' }).click()
      await expect(page.getByTestId('terminal-surface')).toContainText('$ cargo test -p kr-client')
      await page.evaluate(() => {
        window.krTestHost?.terminalViews.at(-1)?.end('The session ended.')
      })
      const again = page.getByRole('button', { name: 'Attach again' })
      let leftByEngine = ''
      if (by === 'keyboard') {
        await again.focus()
        await page.keyboard.press('Enter')
      } else {
        leftByEngine = await whereAPressedButtonLeavesTheFocus(page, again)
        await again.click()
      }
      await expect(page.getByTestId('terminal-ended')).toHaveCount(0)
      await expect(page.getByRole('button', { name: 'Take control' })).toBeEnabled()
      if (by === 'keyboard') {
        await expect(page.getByRole('button', { name: 'Take control' })).toBeFocused()
      } else {
        await expect(page.getByRole('button', { name: 'Take control' })).not.toBeFocused()
        expect(await focusedNow(page), 'the focus is where this engine leaves a pressed button that goes').toBe(
          leftByEngine
        )
      }
    })

    test(`the phone's focus ${by === 'keyboard' ? 'goes to the mode button' : 'stays where a pointer left it'} when Attach again is pressed from the ${by}`, async ({
      page
    }) => {
      await page.setViewportSize({ width: 390, height: 844 })
      await page.goto(`/harness.html?surface=ios&session=${SESSION}`)
      await page.getByRole('tab', { name: 'Terminal' }).click()
      await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
      await page.evaluate(() => {
        window.krTestHost?.terminalViews.at(-1)?.end('The session ended.')
      })
      const again = page.getByRole('button', { name: 'Attach again' })
      let leftByEngine = ''
      if (by === 'keyboard') {
        await again.focus()
        await page.keyboard.press('Enter')
      } else {
        leftByEngine = await whereAPressedButtonLeavesTheFocus(page, again)
        await again.click()
      }
      await expect(page.getByTestId('attach-again')).toHaveCount(0)
      await expect(page.getByRole('switch', { name: 'Take control' })).toBeEnabled()
      if (by === 'keyboard') {
        await expect(page.getByRole('switch', { name: 'Take control' })).toBeFocused()
      } else {
        await expect(page.getByRole('switch', { name: 'Take control' })).not.toBeFocused()
        expect(await focusedNow(page), 'the focus is where this engine leaves a pressed button that goes').toBe(
          leftByEngine
        )
      }
    })
  }

  test("the phone's focus goes to the mode button once a software keyboard has gone, when control ends under it", async ({
    page
  }) => {
    await page.setViewportSize({ width: 390, height: 844 })
    await page.goto(`/harness.html?surface=ios&session=${SESSION}`)
    await page.getByRole('tab', { name: 'Terminal' }).click()
    await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
    await takeControl(page)
    await page.getByLabel('Type to the program').focus()
    // A software keyboard over the page changes nothing of the status line: it says the host's statement, the one fact that holds.
    await keyboard(page, 336)
    await expect(page.locator('.ms-thin-line:visible')).toHaveCount(1)
    await page.evaluate(() => {
      window.krTestHost?.terminalViews.at(-1)?.loseControl()
    })
    await expect(page.getByLabel('Type to the program')).toHaveCount(0)
    // The switch is in view, so the focus the field held goes to it at once, and stays when the keyboard goes.
    await expect(page.getByRole('switch', { name: 'Take control' })).toBeFocused()
    await keyboard(page, 0)
    await expect(page.getByRole('switch', { name: 'Take control' })).toBeFocused()
  })

  test("the phone's focus stays where the person put it while a software keyboard was up, when control ended under it", async ({
    page
  }) => {
    await page.setViewportSize({ width: 390, height: 844 })
    await page.goto(`/harness.html?surface=ios&session=${SESSION}`)
    await page.getByRole('tab', { name: 'Terminal' }).click()
    await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
    await takeControl(page)
    await page.getByLabel('Type to the program').focus()
    await keyboard(page, 336)
    await expect(page.locator('.ms-thin-line:visible')).toHaveCount(1)
    // The person puts the focus on another control of the screen before control ends, and the field
    // goes; what they chose is not taken from them.
    await page.getByRole('tab', { name: 'Chat' }).focus()
    await page.evaluate(() => {
      window.krTestHost?.terminalViews.at(-1)?.loseControl()
    })
    await expect(page.getByLabel('Type to the program')).toHaveCount(0)
    await keyboard(page, 0)
    await expect(page.getByRole('switch', { name: 'Take control' })).toBeVisible()
    await expect(page.getByRole('switch', { name: 'Take control' })).not.toBeFocused()
  })

  test("the phone's draft field moves on with Control-Tab and back with Control-Shift-Tab while the view watches", async ({
    page,
    browserName
  }) => {
    await page.setViewportSize({ width: 390, height: 844 })
    await page.goto(`/harness.html?surface=android&session=${SESSION}`)
    await page.getByRole('tab', { name: 'Chat' }).click()
    // The draft field stands on the conversation; the terminal view has none.
    const field = page.getByLabel('Message this session')
    await field.fill('ls')
    await field.focus()
    // The page's order is the field and then the controls of its row. Control-Tab goes to the first stop
    // after the field, as Tab does.
    await page.keyboard.press('Control+Tab')
    await expect(page.getByRole('button', { name: 'Attach a photo or file' })).toBeFocused()
    // Shift-Tab is the platform's and goes to the stop before the field; Control-Shift-Tab goes there too.
    await field.focus()
    await page.keyboard.press(shiftTab(browserName))
    await page.evaluate(() => {
      document.activeElement?.setAttribute('data-stop-before-the-field', '')
    })
    const before = page.locator('[data-stop-before-the-field]')
    await expect(before).toHaveCount(1)
    await expect(before).toBeFocused()
    const own = await field.elementHandle()
    expect(own, 'the field is drawn').not.toBeNull()
    const stop = await before.evaluate((node, drawn) => {
      const name = node.getAttribute('aria-label') ?? node.textContent?.trim().slice(0, 40) ?? ''
      const box = node.getBoundingClientRect()
      const at = [box.left, box.top, box.width, box.height].map((value) => String(Math.round(value))).join(' ')
      return {
        where: `${node.tagName.toLowerCase()}, role ${node.getAttribute('role') ?? 'none'}, named '${name}', box (left, top, width, height) ${at}`,
        earlier: drawn !== null && node !== drawn && (node.compareDocumentPosition(drawn) & Node.DOCUMENT_POSITION_FOLLOWING) !== 0
      }
    }, own)
    expect(stop.earlier, `the stop before the field (${stop.where}) is not the field and stands earlier in the page`).toBe(true)
    for (const name of ['Attach a photo or file', 'Send']) {
      await expect(page.getByRole('button', { name, exact: true }), `${name} stands after the field`).not.toBeFocused()
    }
    await field.focus()
    await page.keyboard.press('Control+Shift+Tab')
    await expect(before, 'Control-Shift-Tab goes to the stop that Shift-Tab goes to').toBeFocused()
    await expect(field).toHaveValue('ls')
  })

  for (const surface of ['ios', 'android'] as const) {
    test(`the phone's field is the program's keyboard while the view controls it, on ${surface}`, async ({
      page
    }) => {
      await page.setViewportSize({ width: 390, height: 844 })
      await page.goto(`/harness.html?surface=${surface}&session=${SESSION}`)
      await page.getByRole('tab', { name: 'Chat' }).click()
      // The draft is written on the conversation; the terminal view's short form of the composer holds the same draft.
      await page.getByLabel('Message this session').fill('a draft')
      await page.getByRole('tab', { name: 'Terminal' }).click()
      await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
      await expect(page.getByLabel('Message this session')).toHaveValue('a draft')
      await takeControl(page)
      const keyboard = page.getByLabel('Type to the program')
      await expect(keyboard).toBeVisible()
      // Taking control leaves the composer's field and its draft where they were, and the program's field is another field.
      await expect(page.getByLabel('Message this session')).toHaveValue('a draft')
      await expect(page.getByRole('button', { name: 'Send', exact: true })).toBeVisible()
      // The program's field takes keys and shows nothing: it is a place of one pixel, named for a screen reader.
      expect((await keyboard.boundingBox())?.height ?? 0).toBeLessThanOrEqual(1.5)
      await keyboard.focus()
      await page.keyboard.type('l')
      await page.keyboard.press('Tab')
      // A tap on a terminal key leaves the focus in the field, so a software keyboard stays up.
      await page.getByRole('button', { name: 'Escape' }).click()
      await expect(keyboard).toBeFocused()
      await page.getByRole('button', { name: 'Control, off' }).click()
      await page.keyboard.press('c')
      await expect.poll(async () => (await programInputs(page)).length).toBe(8)
      expect(await programInputs(page)).toEqual([
        key('l', 'press'),
        key('l', 'release'),
        key('Tab', 'press'),
        key('Tab', 'release'),
        key('Escape', 'press'),
        key('Escape', 'release'),
        key('c', 'press', { control: true }),
        key('c', 'release', { control: true })
      ])
      await page.screenshot({ path: shot(`terminal-field-${surface}-13.17`), fullPage: true })
      // Control-Shift-Tab moves back to the last control of the row, the switch, sending nothing.
      await page.keyboard.press('Control+Shift+Tab')
      // The switch is a button named by its caption (aria-labelledby): the role and name find it, its text is empty.
      await expect(page.getByRole('switch', { name: 'Take control' })).toBeFocused()
      // Control ends: the draft is on the conversation as it was.
      await page.getByRole('switch', { name: 'Take control' }).click()
      await expect(page.getByLabel('Type to the program')).toHaveCount(0)
      await page.getByRole('tab', { name: 'Chat' }).click()
      await expect(page.getByLabel('Message this session')).toHaveValue('a draft')
      expect(await programInputs(page)).toHaveLength(8)
    })
  }
})

test.describe('how the host presents a raw view', () => {
  const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

  /** Where a screenshot for this browser goes, so each engine keeps its own. */
  const shotFor = (name: string): string => shot(`${name}-${test.info().project.name}`)

  /** Opens the harness in one colour mode, whatever the system's. */
  async function inTheme(page: Page, theme: 'light' | 'dark'): Promise<void> {
    await page.addInitScript((mode) => {
      window.kalareachSettings = { colour_mode: mode }
    }, theme)
  }

  for (const theme of ['light', 'dark'] as const) {
    // KR-REQ-08.02: the desktop raw view says it is a viewport, and why, in the host's words.
    test(`the desktop raw view says how it is presented and why, ${theme}, at 320 px`, async ({
      page
    }) => {
      await inTheme(page, theme)
      await openSession(page)
      await page.evaluate(() => {
        window.krTestHost?.presentTerminal('viewport', 'size_mismatch')
      })
      await page.getByRole('tab', { name: 'Terminal' }).click()
      await page.setViewportSize({ width: 320, height: 720 })

      await expect(page.getByTestId('terminal-presentation')).toHaveText(
        "This view is shown a viewport because its size is not the session's."
      )
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
      await page.screenshot({
        path: shotFor(`terminal-presentation-08.02-desktop-320-${theme}`),
        fullPage: true
      })
    })

    // KR-REQ-08.02: the desktop raw view in a wide window: the screen drawn in the session's own
    // palette, the badges, and the host's words for the viewport.
    test(`the desktop raw view draws its screen and says how it is presented, ${theme}, wide`, async ({
      page
    }) => {
      await inTheme(page, theme)
      await openSession(page)
      await page.getByRole('tab', { name: 'Terminal' }).click()
      await expect(page.getByTestId('terminal-surface')).toContainText('$ cargo test -p kr-client')
      await expect(page.getByTestId('terminal-presentation')).toContainText(
        'the terminal profile its client declared is not one this build has qualified'
      )
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
      await page.screenshot({
        path: shotFor(`terminal-08.02-desktop-wide-${theme}`),
        fullPage: true
      })
    })

    // KR-REQ-08.02: the short label and the full accessible explanation are present before the tray opens.
    test(`the phone's raw view says how it is presented and why, ${theme}, at 320 px`, async ({
      page
    }) => {
      await inTheme(page, theme)
      await page.setViewportSize({ width: 320, height: 720 })
      await page.goto(`/harness.html?surface=ios&session=${SESSION_MAIN}`)
      // The harness's setting applies to views opened after it: the conversation is taken first, so that the
      // terminal's view opens, when the person shows it, under the setting.
      await page.getByRole('tab', { name: 'Chat' }).click()
      await page.evaluate(() => {
        window.krTestHost?.presentTerminal('viewport', 'no_terminal_profile')
      })
      await page.getByRole('tab', { name: 'Terminal' }).click()

      const more = page.getByRole('button', { name: 'More keys and options' })
      await expect(more).toHaveAttribute('aria-expanded', 'false')
      const notice = page.getByTestId('terminal-presentation')
      await expect(notice).toHaveText('No profile')
      await expect(notice).toHaveAccessibleName(
        "No profile. This view is shown a viewport because its client declared no terminal profile, so what the session's output would do on its terminal is not known. Show all of it."
      )
      // What a person sees as well as what the page holds: the statement is drawn inside the phone's width, and the
      // control that it is names the reason and what a press on it does.
      const statementBox = await page.getByTestId('terminal-presentation').boundingBox()
      expect(statementBox === null ? null : [statementBox.x >= 0, statementBox.x + statementBox.width <= 320]).toEqual([
        true,
        true
      ])
      await expect(
        page.getByRole('button', { name: /^No profile\. This view is shown a viewport because .* Show all of it\.$/ })
      ).toHaveCount(1)
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
      await page.screenshot({
        path: shotFor(`terminal-presentation-08.02-phone-320-${theme}`),
        fullPage: true
      })
    })

    // KR-REQ-08.02: on a phone with room for the terminal, the session's screen is in view in the
    // terminal pane, with the host's words and the cells left blank counted.
    test(`the phone's raw view draws the session's screen in its pane, ${theme}, at 390 px`, async ({
      page
    }) => {
      await inTheme(page, theme)
      await page.setViewportSize({ width: 390, height: 844 })
      await page.goto(`/harness.html?surface=ios&session=${SESSION_MAIN}`)
      await page.getByRole('tab', { name: 'Terminal' }).click()

      const first = page.getByTestId('mobile-terminal-line').first()
      await expect(first).toContainText('$ cargo test -p kr-client')
      const line = await first.boundingBox()
      const pane = await page.locator('.m-pane').boundingBox()
      if (line === null || pane === null) throw new Error('the terminal pane is not laid out')
      expect(line.height).toBeGreaterThan(0)
      expect(line.y).toBeGreaterThanOrEqual(pane.y)
      expect(line.y + line.height).toBeLessThanOrEqual(pane.y + pane.height)
      await expect(page.getByTestId('terminal-presentation')).toHaveText('Compatibility')
      await page.getByRole('button', { name: 'More keys and options' }).click()
      await expect(page.getByTestId('terminal-presentation-whole')).toContainText(
        'the terminal profile its client declared is not one this build has qualified'
      )
      await expect(page.getByTestId('substituted-count')).toHaveText('1 left blank')
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
      await page.screenshot({
        path: shotFor(`terminal-08.02-phone-390-${theme}`),
        fullPage: true
      })
    })
  }

  // KR-REQ-08.02: the host's reason for a viewport is read by a sighted person. The thin line is one line and cuts a
  // sentence of up to 150 characters; the control that it is opens the tray with ONE press, and the tray holds the
  // whole sentence, wrapped: no ellipsis rule applies to it and every line of its text is brought inside the tray and the
  // window by the tray's own scroll (the tray is capped in height).
  for (const [width, height, size] of [
    [320, 720, { label: 'the ordinary text', percent: '100%' }],
    [320, 720, { label: 'the largest text', percent: '312%' }],
    [390, 844, { label: 'the ordinary text', percent: '100%' }],
    [390, 844, { label: 'the largest text', percent: '312%' }]
  ] as const) {
    test(`the tray holds the whole reason of a viewport, wrapped, at ${String(width)} px at ${size.label}`, async ({
      page
    }) => {
      await withTextSize(page, size.percent)
      await page.setViewportSize({ width, height })
      await page.goto(`/harness.html?surface=ios&session=${SESSION_MAIN}`)
      // The setting applies to views opened after it: take the conversation, set it, take the terminal.
      await page.getByRole('tab', { name: 'Chat' }).click()
      await page.evaluate(() => {
        window.krTestHost?.presentTerminal('viewport', 'no_terminal_profile')
      })
      await page.getByRole('tab', { name: 'Terminal' }).click()
      const sentence =
        "This view is shown a viewport because its client declared no terminal profile, so what the session's output would do on its terminal is not known."
      const opener = page.getByRole('button', { name: `No profile. ${sentence} Show all of it.` })
      // The terminal view draws its statement after the tab changes, and the tray after the press: each is waited for
      // (a wait that fails says nothing; the count that follows is the assertion, so that it is the one that fails).
      await opener.waitFor({ state: 'attached', timeout: 5_000 }).catch(() => undefined)
      expect(await opener.count(), 'the thin line holds one control that opens the tray, named by the reason').toBe(1)
      await opener.scrollIntoViewIfNeeded()
      await opener.click()
      await expect(page.getByRole('button', { name: 'More keys and options' }), 'the tray after one press').toHaveAttribute(
        'aria-expanded',
        'true'
      )
      const whole = page.getByTestId('terminal-presentation-whole')
      await whole.waitFor({ state: 'attached', timeout: 5_000 }).catch(() => undefined)
      expect(await whole.count(), 'the sentence in the tray').toBe(1)
      expect((await whole.textContent()) ?? '', 'the tray holds the whole sentence').toBe(sentence)
      // The press opens the tray at the sentence: the first line is whole in the tray right after it, and where the whole
      // sentence is not taller than the tray, all its lines are. The tray is capped in height and scrolls, and the
      // sentence is the last thing in it: each line is then brought to the top of the tray in turn by the tray's own
      // scroll, as a finger scrolls it (the scroll stops at the tray's end), and must lie whole inside the tray and the
      // window. The tray itself lies in the window.
      const held = await whole.evaluate(async (node) => {
        const tray = node.closest<HTMLElement>('.ms-tray')
        if (tray === null) throw new Error('the sentence is not inside the tray')
        await Promise.all(tray.getAnimations().map((animation) => animation.finished))
        const grip = tray.querySelector('.ms-tray-grab')
        if (grip === null) throw new Error('missing tray grip')
        const top = () => grip.getBoundingClientRect().bottom
        const cut: string[] = []
        for (let around: Element | null = node; around !== null && around !== tray.parentElement; around = around.parentElement) {
          const style = getComputedStyle(around)
          if (style.textOverflow === 'ellipsis' || style.whiteSpace === 'nowrap') cut.push(around.tagName.toLowerCase())
        }
        const range = document.createRange()
        range.selectNodeContents(node)
        const lines = (): DOMRect[] => Array.from(range.getClientRects()).filter((box) => box.width > 0)
        const inside = (line: DOMRect | undefined): boolean => {
          if (line === undefined) return false
          const box = tray.getBoundingClientRect()
          return (
            line.left >= Math.max(0, box.left) - 0.5 &&
            line.right <= Math.min(window.innerWidth, box.right) + 0.5 &&
            line.top >= Math.max(0, top()) - 0.5 &&
            line.bottom <= Math.min(window.innerHeight, box.bottom) + 0.5
          )
        }
        const toTop = (line: DOMRect | undefined): void => {
          if (line !== undefined) tray.scrollTop += line.top - top()
        }
        const count = lines().length
        const rect = (box: DOMRect | undefined): string =>
          box === undefined
            ? 'none'
            : `y${String(Math.round(box.top))}-${String(Math.round(box.bottom))} x${String(Math.round(box.left))}-${String(Math.round(box.right))}`
        const start = tray.scrollTop
        const startBox = tray.getBoundingClientRect()
        const first = rect(lines()[0])
        const last = rect(lines()[count - 1])
        // Right after the press, before this case scrolls anything: the first line is whole in the tray, and where the
        // whole sentence is not taller than the tray's box, all of its lines are whole in view at once.
        const firstWhole = inside(lines()[0])
        const taller = (lines()[count - 1]?.bottom ?? 0) - (lines()[0]?.top ?? 0) > startBox.bottom - tray.clientTop - top()
        const together = taller ? null : lines().every((line) => inside(line))
        const unreached: number[] = []
        for (let index = 0; index < count; index += 1) {
          toTop(lines()[index])
          if (!inside(lines()[index])) unreached.push(index)
        }
        tray.scrollTop = start
        // The tray's row of keys: each key is whole inside the tray, or the row scrolls sideways by itself and a scroll
        // brings each key whole into view. A key that the tray cuts and that no scroll reaches is the worse fault.
        const strip = tray.querySelector<HTMLElement>('.ms-keys')
        const keys = Array.from(tray.querySelectorAll<HTMLElement>('.ms-keys [data-key]'))
        const wholeKey = (key: HTMLElement): boolean => {
          const clip = strip?.getBoundingClientRect()
          const box = key.getBoundingClientRect()
          return (
            clip !== undefined &&
            box.width > 0 &&
            box.left >= Math.max(0, clip.left) - 0.5 &&
            box.right <= Math.min(window.innerWidth, clip.right) + 0.5
          )
        }
        const wholeAtRest = keys.filter((key) => wholeKey(key)).length
        const stripBox = strip?.getBoundingClientRect()
        const stripScrolls = strip !== null && strip.scrollWidth > strip.clientWidth + 1
        const lost: string[] = []
        if (strip !== null) {
          for (const key of keys) {
            strip.scrollLeft += key.getBoundingClientRect().left - strip.getBoundingClientRect().left
            if (!wholeKey(key)) lost.push(key.dataset.key ?? 'unnamed')
          }
          strip.scrollLeft = 0
        }
        const keyHolds = keys.length > 0 && wholeAtRest === keys.length ? 'whole' : stripScrolls ? 'scrolls' : 'cut'
        return {
          keys: {
            holds: keyHolds,
            lost,
            inTray: stripBox !== undefined && stripBox.left >= startBox.left - 0.5 && stripBox.right <= startBox.right + 0.5,
            numbers: `${String(keys.length)} keys, ${String(wholeAtRest)} whole at rest, ${keyHolds}; row x${String(Math.round(stripBox?.left ?? 0))}-${String(Math.round(stripBox?.right ?? 0))} across ${String(strip?.scrollWidth ?? 0)} in ${String(strip?.clientWidth ?? 0)}; lost ${JSON.stringify(lost)}`
          },
          start,
          cut,
          lines: count,
          unreached,
          firstWhole,
          together,
          trayInWindow: startBox.top >= -0.5 && startBox.bottom <= window.innerHeight + 0.5,
          // No part of the tray runs sideways: its text is whole, and the tray has no sideways scroll to reach it.
          noSideways: tray.scrollWidth <= tray.clientWidth + 1,
          // Short, with the rectangles first: the step that runs this case prints each message cut at 190 characters.
          numbers: `tray y${String(Math.round(startBox.top))}-${String(Math.round(startBox.bottom))} x${String(Math.round(startBox.left))}-${String(Math.round(startBox.right))} in ${String(window.innerWidth)}x${String(window.innerHeight)}; first ${first}; last ${last}; at ${String(Math.round(start))} of ${String(tray.scrollHeight)} in ${String(tray.clientHeight)}; across ${String(tray.scrollWidth)} in ${String(tray.clientWidth)}`
        }
      })
      console.log(`TRAY ${test.info().project.name}, ${String(width)}x${String(height)}, ${size.percent}: ${held.numbers}, first line whole after the press ${String(held.firstWhole)}, all lines whole after the press ${String(held.together)}, unreached ${JSON.stringify(held.unreached)}`)
      expect(held.cut, 'elements of the tray that cut or hold the sentence on one line').toEqual([])
      expect(held.trayInWindow, `${held.numbers}: the tray lies whole in the window`).toBe(true)
      expect(held.noSideways, `${held.numbers}: nothing of the tray runs sideways`).toBe(true)
      // The row of keys: inside the tray, and every key reachable (whole at rest, or by the row's own sideways scroll).
      console.log(`TRAY-KEYS ${test.info().project.name}, ${String(width)}x${String(height)}, ${size.percent}: ${held.keys.numbers}`)
      expect(held.keys.inTray, `${held.keys.numbers}: the row of keys lies inside the tray`).toBe(true)
      expect(held.keys.holds, `${held.keys.numbers}: the keys are whole or the row scrolls`).not.toBe('cut')
      expect(held.keys.lost, `${held.keys.numbers}: keys that no scroll of the row brings whole into view`).toEqual([])
      // A wheel over the row brings the last key whole into view, as a scroll of the row by a person does. Where the
      // sentence is taller than the tray, the press has left the tray scrolled to the sentence and the row stands above
      // what the tray shows: the tray's own scroll brings the row to its top first (as a finger does), the wheel turns
      // over the row (a point on the row itself is proved by a hit test), and the tray goes back to the sentence below.
      const strip = page.getByRole('group', { name: 'More terminal keys' }).locator('.ms-keys')
      if (held.keys.holds === 'scrolls') {
        const placed = await strip.evaluate((row) => {
          const tray = row.closest<HTMLElement>('.ms-tray')
          if (tray === null) throw new Error('the row of keys is not inside the tray')
          // The grab strip stands at the tray's top edge over what scrolls under it: the row is brought to its lower edge.
          const grip = tray.querySelector('.ms-tray-grab')
          const edge = grip === null ? tray.getBoundingClientRect().top + tray.clientTop : grip.getBoundingClientRect().bottom
          tray.scrollTop += row.getBoundingClientRect().top - edge
          const box = row.getBoundingClientRect()
          const x = box.left + box.width / 2
          const y = box.top + box.height / 2
          const hit = document.elementFromPoint(x, y)
          return { x, y, onRow: hit !== null && row.contains(hit), across: row.scrollWidth, within: row.clientWidth }
        })
        console.log(`ROW-WHEEL ${test.info().project.name}, ${String(width)}x${String(height)}, ${size.percent}: ${JSON.stringify(placed)}`)
        expect(placed.onRow, `a point of the wheel lies on the row of keys: ${JSON.stringify(placed)}`).toBe(true)
        await page.mouse.move(placed.x, placed.y)
        await page.mouse.wheel(2000, 0)
        await expect
          .poll(
            () =>
              strip.evaluate((row) => {
                const last = Array.from(row.querySelectorAll<HTMLElement>('[data-key]')).at(-1)
                if (last === undefined) return 'no key'
                const box = last.getBoundingClientRect()
                const clip = row.getBoundingClientRect()
                return box.right <= Math.min(window.innerWidth, clip.right) + 0.5 && box.left >= clip.left - 0.5 ? 'whole' : 'cut'
              }),
            { message: `a wheel over the row brings the last key whole: ${held.keys.numbers}` }
          )
          .toBe('whole')
        await strip.evaluate((row) => {
          row.scrollLeft = 0
        })
        await whole.evaluate((node, start) => {
          const tray = node.closest<HTMLElement>('.ms-tray')
          if (tray !== null) tray.scrollTop = start
        }, held.start)
      }
      expect(held.unreached, `${held.numbers}: lines of ${String(held.lines)} that the tray's scroll does not bring into view`).toEqual([])
      expect(held.firstWhole, `${held.numbers}: right after the press the first line is whole in the tray`).toBe(true)
      expect(held.together, `${held.numbers}: a sentence that is not taller than the tray lies whole in it right after the press`).not.toBe(false)
      // The ordinary text at 390 points holds the sentence in the tray whole, in one view, with no scroll of a finger.
      if (width === 390 && size.percent === '100%') {
        expect(held.together, `${held.numbers}: the sentence fits the tray at this size`).toBe(true)
      }
      if (width === 320 && size.percent === '312%') {
        await page.screenshot({ path: shotFor(`terminal-presentation-tray-08.02-phone-${String(width)}-largest`) })
      }
    })
  }

  // KR-REQ-08.02: the control that is the host's statement takes the room of one caption line, so the terminal above
  // it keeps its rows, and its touch area (the platform's target) takes no room. Where that area reaches a control of
  // the rows under it, the control takes the tap: a hit test at each control's top edge finds the control, and one at
  // the statement's words and at its own area above and below the line finds the statement. Its focus ring is drawn
  // around the line that a person sees, not around the touch area. The area reaches the row under it only where the
  // layout leaves less room between them than the area needs (the gap is printed): where it does, the controls win;
  // where it does not, the area ends above the row. The statement stands in the group above the field's line, which
  // is a scroll box and clips the area at its own edge; only while the program's field has the keyboard does the group
  // let the area reach, so the area reaches the controls under it there alone. One context with the keyboard up sets
  // the rows against each other (the gaps between the group, the foot and its rows taken to nothing by the case), so
  // that the controls win over an area that certainly reaches them.
  for (const surface of ['ios', 'android'] as const) {
    for (const [width, height, up, tight] of [
      [390, 844, false, false],
      [320, 720, false, false],
      [320, 720, true, false],
      [390, 844, true, true]
    ] as const) {
      test(`the host's statement takes one line of room and gives way to the controls under it, ${surface} at ${String(width)} by ${String(height)}${up ? ' with the keyboard up' : ''}${tight ? ' and the rows set against it' : ''}`, async ({
        page,
        browserName
      }) => {
        await page.setViewportSize({ width, height })
        await page.goto(`/harness.html?surface=${surface}&session=${SESSION_MAIN}`)
        await page.getByRole('tab', { name: 'Terminal' }).click()
        await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
        if (up) {
          await takeControl(page)
          await page.getByLabel('Type to the program').focus()
          await keyboard(page, 260)
        }
        const opener = page.getByTestId('terminal-presentation')
        if (tight) {
          await page.evaluate(() => {
            const session = document.querySelector<HTMLElement>('.m-session')
            const foot = document.querySelector<HTMLElement>('.m-session > .m-composer')
            const dock = document.querySelector<HTMLElement>('.m-session > .m-composer > .m-composer-body')
            if (session === null || foot === null || dock === null) throw new Error('no foot in the page')
            // No gap between the group, the foot and its rows: the row of controls then lies directly under the statement.
            session.style.rowGap = '0px'
            foot.style.paddingBlockStart = '0px'
            dock.style.rowGap = '0px'
          })
        }
        await opener.scrollIntoViewIfNeeded()
        const seen = await opener.evaluate((node) => {
          // The statement stands in the group above the field's line; the rows under it stand in the foot.
          const dock = document.querySelector('.m-session > .m-composer > .m-composer-body')
          // The row under the statement: the composer's short form where it stands, the keys otherwise.
          const compose = dock?.querySelector('.ms-compose')
          const row =
            compose !== null && compose !== undefined && getComputedStyle(compose).display !== 'none'
              ? compose
              : dock?.querySelector('.ms-keyrow')
          if (dock === null || dock === undefined || row === null || row === undefined) {
            throw new Error('the statement stands in no foot')
          }
          const target = Number.parseFloat(getComputedStyle(node).getPropertyValue('--target'))
          const box = node.getBoundingClientRect()
          const reach = Math.max(0, (target - box.height) / 2)
          const x = box.left + box.width / 2
          const takenBy = (px: number, py: number, control: Element): boolean =>
            document.elementFromPoint(px, py)?.closest('button, [role="switch"]') === control
          const rowTop = row.getBoundingClientRect().top
          const controls: { name: string; found: boolean }[] = []
          for (const control of Array.from(dock.querySelectorAll<HTMLElement>('.ms-compose button, .ms-keyrow button'))) {
            const rect = control.getBoundingClientRect()
            const clip = control.closest('.ms-keys')?.getBoundingClientRect()
            const whole =
              rect.width > 0 &&
              rect.height > 0 &&
              rect.top >= 0 &&
              rect.top + 1 < window.innerHeight &&
              rect.left >= (clip?.left ?? 0) &&
              rect.right <= (clip?.right ?? window.innerWidth)
            if (!whole) continue
            controls.push({
              name: control.getAttribute('aria-label') ?? control.textContent ?? control.tagName,
              found: takenBy(rect.left + rect.width / 2, rect.top + 1, control)
            })
          }
          const gap = rowTop - box.bottom
          return {
            target,
            height: box.height,
            reach,
            gap,
            meetsRow: reach > gap,
            words: takenBy(x, box.top + box.height / 2, node),
            above: reach >= 2 ? takenBy(x, box.top - 1, node) : null,
            // What a hit test finds there, so that a red says what lies over the area.
            aboveFound:
              reach >= 2
                ? ((hit) => (hit === null ? 'nothing' : `${hit.tagName.toLowerCase()}.${String(hit.className)}`))(document.elementFromPoint(x, box.top - 1))
                : null,
            // Just inside the area below the line, where no control stands (the gap is wider than a pixel).
            below: reach >= 2 && gap > 1 ? takenBy(x, box.bottom + 1, node) : null,
            // Just past the ends of the area: the statement does not take a tap there.
            aboveEnds: !takenBy(x, box.top - reach - 1, node),
            belowEnds: !takenBy(x, box.bottom + reach + 1, node),
            controls
          }
        })
        const said = JSON.stringify(seen)
        console.log(`STATEMENT-OPENER ${test.info().project.name}, ${surface}, ${String(width)}x${String(height)}${up ? ' keyboard up' : ''}${tight ? ' rows set against it' : ''}: ${said}`)
        expect(seen.height, `the statement takes the room of one caption line, not of the target: ${said}`).toBeLessThan(seen.target)
        // The area reaches the row under it where the room between them is less than the area needs. With the program's
        // keyboard up the group holds the statement alone and lets its area out, and the row is a gap or two under it, so
        // the area reaches it; with none, the group is a scroll box that cuts the area at its own edge and the foot
        // stands a gap further down, so the area ends above the row. The case that sets the rows against each other holds
        // the proof for every size.
        if (up) expect(seen.meetsRow, `the area reaches the row under the statement, so the proof below is not empty: ${said}`).toBe(true)
        if (!seen.meetsRow) expect(seen.gap, `the area ends above the row under it by the gap's number: ${said}`).toBeGreaterThanOrEqual(seen.reach)
        expect(seen.words, `a hit test at the statement's words finds the statement: ${said}`).toBe(true)
        expect(seen.above, `a hit test in the statement's area above its line finds the statement: ${said}`).toBe(true)
        expect(seen.below, `a hit test in the statement's area below its line finds the statement: ${said}`).not.toBe(false)
        expect(seen.aboveEnds, `the area ends where the target ends, above the line: ${said}`).toBe(true)
        expect(seen.belowEnds, `the area ends where the target ends, below the line: ${said}`).toBe(true)
        expect(seen.controls.length, `the controls of the rows under it that a hit test reached: ${said}`).toBeGreaterThanOrEqual(3)
        expect(
          seen.controls.filter((control) => !control.found).map((control) => control.name),
          `controls whose top edge is taken by the statement's area: ${said}`
        ).toEqual([])

        // The ring of a key's focus follows the line a person sees.
        // Backwards from the switch, past the keys and the composer's controls that stand between (a bound of its own).
        await page.getByRole('switch', { name: 'Take control' }).focus()
        for (let press = 0; press < 40; press += 1) {
          await page.keyboard.press(shiftTab(browserName))
          if (await opener.evaluate((node) => node === document.activeElement)) break
        }
        const ring = await opener.evaluate((node) => {
          const words = node.querySelector<HTMLElement>('.ms-thin-opener-words')
          if (words === null) throw new Error('the statement holds no words')
          const own = getComputedStyle(node)
          const line = getComputedStyle(words)
          return {
            focused: node === document.activeElement && node.matches(':focus-visible'),
            ownRing: own.outlineStyle,
            lineRing: line.outlineStyle,
            lineRingWidth: Number.parseFloat(line.outlineWidth),
            lineHeight: words.getBoundingClientRect().height,
            openerHeight: node.getBoundingClientRect().height
          }
        })
        const ringSaid = JSON.stringify(ring)
        expect(ring.focused, `the statement takes the focus from the keys: ${ringSaid}`).toBe(true)
        expect(ring.ownRing, `no ring around the touch area: ${ringSaid}`).toBe('none')
        expect(ring.lineRing, `the ring is drawn around the line: ${ringSaid}`).toBe('solid')
        expect(ring.lineRingWidth, `the ring is seen: ${ringSaid}`).toBeGreaterThan(0)
        expect(Math.abs(ring.lineHeight - ring.openerHeight), `the ring is as high as the line, not the touch area: ${ringSaid}`).toBeLessThanOrEqual(0.5)
        expect(ring.openerHeight, `the line is lower than the target: ${ringSaid}`).toBeLessThan(seen.target)
      })
    }
  }

  // KR-REQ-08.02: a screen can open with control taken and the keyboard up, and the person then
  // types into a viewport. The host's statement of what the view is stays in view on its one line,
  // on the narrowest phone at the ordinary size, at 150 per cent and at the largest text, and a hit test
  // at its place finds its own element.
  for (const { item: surface, size } of acrossSizes(['ios', 'android'] as const)) {
    test(`the host's statement stays in view with the keyboard up on ${surface} at 320 px at ${size.label}`, async ({
      page
    }) => {
      await withTextSize(page, size.percent)
      await page.setViewportSize({ width: 320, height: 720 })
      await page.goto(`/harness.html?surface=${surface}&session=${SESSION_MAIN}`)
      await page.getByRole('tab', { name: 'Terminal' }).click()
      await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
      await takeControl(page)
      await page.getByLabel('Type to the program').focus()
      await keyboard(page, 260)
      const statement = page.getByTestId('terminal-presentation')
      // Where the page holds more than the visible room, the statement is brought whole into view by a
      // scroll of the page, with the keyboard still up.
      const seen = await bringAboveKeyboard(statement, 260)
      expect(seen.centre, 'the statement lies above the keyboard').toBeLessThan(720 - 260)
      expect(seen.lacking, `what of the statement a person does not see: ${JSON.stringify(seen)}`).toBeLessThanOrEqual(1)
      expect(seen.found, `what a hit test at the statement finds: ${JSON.stringify(seen)}`).toBe(true)
      // The accessible name includes the explanation as well as the visible label.
      await expect(statement).toHaveText('Compatibility')
      await expect(statement).toHaveAccessibleName(/^Compatibility\. This view is shown a viewport because/)
      await expect(page.locator('.ms-thin-line:visible')).toHaveCount(1)
    })
  }

  // KR-REQ-08.02, KR-REQ-13.12: the named limit of this screen with control taken. At 320 points wide
  // with the largest text and a keyboard up, 308 points (a screen of 568) or 460 (a screen of 720) are
  // left to see, which hold neither the statement, the keys and the field together nor more than part
  // of them. What holds there: the foot rests on the keyboard whole (the key row with the control that
  // opens the tray and the switch, and the program's field), the page does not scroll, the body keeps
  // its end in view, the statement is said to a screen reader as before and the reason beside the
  // switch gives its line up and stays in the switch's description. What lies above the foot is out of
  // view until the keyboard goes down.
  for (const screen of [
    { surface: 'ios', height: 568 },
    { surface: 'android', height: 720 }
  ] as const) {
    test(`at 320 wide, the largest text and a keyboard up with control taken, the foot rests on the keyboard whole and the body keeps its end, ${screen.surface} ${String(screen.height)} high`, async ({
      page
    }) => {
      const covered = 260
      await withTextSize(page, '312%')
      await page.setViewportSize({ width: 320, height: screen.height })
      await page.goto(`/harness.html?surface=${screen.surface}&session=${SESSION_MAIN}`)
      await page.getByRole('tab', { name: 'Terminal' }).click()
      await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
      await takeControl(page)
      const field = page.getByLabel('Type to the program')
      await field.focus()
      await expect(field).toBeFocused()
      await keyboard(page, covered)

      // The statement is said to a screen reader whole, in the line that was mounted before it had words.
      const statement = page.getByTestId('terminal-presentation')
      await expect(page.getByRole('status').filter({ has: statement })).toHaveCount(1)
      await expect(statement).toHaveText('Compatibility')
      await expect(statement).toHaveAccessibleName(/^Compatibility\. This view is shown a viewport because/)
      // The reason beside the switch gives its line up and stays in the switch's description.
      const control = page.getByRole('switch', { name: 'Take control' })
      await expect(page.locator('.ms-control-reason')).toBeHidden()
      const described = await control.evaluate((node) => {
        const id = node.getAttribute('aria-describedby')
        return id === null ? '' : (document.getElementById(id)?.textContent ?? '')
      })
      expect(described, "the words that the switch's description holds").not.toBe('')

      // What the places are, printed beside the checks below: the keyboard's top, the foot's parts and what a touch at the field finds.
      const places = await page.evaluate((room) => {
        const edges = (selector: string): { top: number; bottom: number } | null => {
          const box = document.querySelector(selector)?.getBoundingClientRect()
          return box === undefined ? null : { top: Math.round(box.top * 10) / 10, bottom: Math.round(box.bottom * 10) / 10 }
        }
        const fieldBox = document.querySelector('.ms-program textarea')?.getBoundingClientRect()
        const hit = fieldBox === undefined ? null : document.elementFromPoint(fieldBox.left + fieldBox.width / 2, fieldBox.top + fieldBox.height / 2)
        return {
          keyboardTop: window.innerHeight - room,
          innerHeight: window.innerHeight,
          visualHeight: window.visualViewport?.height ?? null,
          main: edges('.m-main'),
          session: edges('.m-session'),
          body: edges('.ms-body'),
          foot: edges('.m-composer'),
          statement: edges('.ms-thin-opener'),
          keyrow: edges('.ms-keyrow'),
          program: edges('.ms-program'),
          field: edges('.ms-program textarea'),
          hit: hit === null ? null : `${hit.tagName}.${String(hit.className)}`
        }
      }, covered)
      console.log(`FOOT-PLACES ${test.info().project.name} ${screen.surface} ${String(screen.height)}: ${JSON.stringify(places)}`)

      // The foot lies whole above the keyboard, and a touch at the centre of each part finds it.
      const parts: Array<[string, Locator]> = [
        ['the switch', control],
        ['the keys', page.getByRole('group', { name: 'Terminal keys' })],
        ['the opener of the tray', page.getByRole('button', { name: 'More keys and options' })],
        ['the program’s field', field]
      ]
      for (const [name, part] of parts) {
        await expect
          .poll(
            () =>
              part.evaluate((node, room) => {
                const box = node.getBoundingClientRect()
                const hit = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2)
                return {
                  above: box.bottom <= window.innerHeight - room + 1,
                  inside: box.top >= 0 && box.left >= 0 && box.right <= window.innerWidth + 0.5,
                  found: hit !== null && node.contains(hit)
                }
              }, covered),
            { message: `${name} lies whole above the keyboard and a touch at its centre finds it` }
          )
          .toEqual({ above: true, inside: true, found: true })
      }
      // How the parts gave way: the foot whole above the keyboard at either size; the body at its floor (the switch
      // row and one row) where the floors fit the room, and under it where they cannot. At 320 by 568 the places
      // printed above gave a sum of floors of about 279 px over a room of 195 px before the air was trimmed, and the
      // trims take back about 80 px of the 84 that lacked: the branch is the one the measured sum names. At 320 by 720
      // the room is about 347 px and the sum fits.
      await expectGivingWay(
        page,
        await roomSums(page),
        `at 320 wide, the largest text and a keyboard of ${String(covered)}, ${screen.surface} ${String(screen.height)} high`
      )
      // The page does not scroll; the body is the one thing that does, and it rests at its end.
      const rests = await page.evaluate(() => {
        const body = document.querySelector<HTMLElement>('.ms-body')
        return {
          page: document.querySelector<HTMLElement>('.m-main')?.scrollTop ?? -1,
          body: body === null ? -1 : body.scrollHeight - body.clientHeight - body.scrollTop
        }
      })
      expect(rests.page, 'the page does not scroll in the terminal view').toBe(0)
      expect(rests.body, 'the body rests at its end').toBeLessThanOrEqual(1)
    })
  }

  // KR-REQ-13.12: at 320 points wide with the largest text the keys, the control that opens the tray and
  // the switch with its caption stand in one row: no part of the row lies over another and each part is
  // whole inside the row, with the keyboard down and up.
  test('at 320 wide with the largest text no part of the key row lies over another, with the keyboard down and up', async ({
    page
  }) => {
    const covered = 260
    await withTextSize(page, '312%')
    await page.setViewportSize({ width: 320, height: 568 })
    await page.goto(`/harness.html?surface=ios&session=${SESSION_MAIN}`)
    await page.getByRole('tab', { name: 'Terminal' }).click()
    await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
    await takeControl(page)
    const field = page.getByLabel('Type to the program')
    /** The parts of the row that are drawn, and where a part is out of the row or the screen or over another. */
    const look = (): Promise<{ seen: string[]; problems: string[] }> =>
      page.evaluate(() => {
        const row = document.querySelector('.ms-keyrow')
        if (row === null) return { seen: [], problems: ['there is no key row'] }
        const parts = [
          ['the keys', '.ms-keys'],
          ['the opener of the tray', '.ms-key-more'],
          ['the switch', '.ms-take-switch'],
          ['the caption', '.ms-take-label']
        ] as const
        const drawn = parts.flatMap(([name, selector]) => {
          const node = row.querySelector(selector)
          if (node === null || getComputedStyle(node).display === 'none') return []
          return [{ name, box: node.getBoundingClientRect() }]
        })
        const frame = row.getBoundingClientRect()
        const problems: string[] = []
        if (frame.left < -1 || frame.right > window.innerWidth + 1) problems.push('the row runs out of the screen')
        for (const [at, one] of drawn.entries()) {
          const { box } = one
          if (box.left < frame.left - 1 || box.right > frame.right + 1 || box.top < frame.top - 1 || box.bottom > frame.bottom + 1) {
            problems.push(`${one.name} runs out of the row`)
          }
          for (const other of drawn.slice(at + 1)) {
            const across = Math.min(box.right, other.box.right) - Math.max(box.left, other.box.left)
            const down = Math.min(box.bottom, other.box.bottom) - Math.max(box.top, other.box.top)
            if (across > 1 && down > 1) problems.push(`${one.name} lies over ${other.name}`)
          }
        }
        return { seen: drawn.map((each) => each.name), problems }
      })
    for (const keyboardUp of [false, true]) {
      if (keyboardUp) {
        await field.focus()
        await expect(field).toBeFocused()
        await keyboard(page, covered)
      }
      const form = `with the keyboard ${keyboardUp ? 'up' : 'down'}`
      const read = await look()
      expect(read.seen, `the parts of the row that are drawn ${form}`).toEqual(
        expect.arrayContaining(['the keys', 'the opener of the tray', 'the switch', 'the caption'])
      )
      expect(read.problems, `where a part of the row lies over another or out of the row ${form}`).toEqual([])
      if (keyboardUp) await still(page, 'key-row-13.12-ios-568-312')
    }
  })

  // KR-REQ-13.02: the notice that the phone is out of contact stands first and whole in the
  // conversation and in the terminal, at the narrowest phone at the ordinary size, at 150 per cent and
  // at the largest text: its words are not cut at the end of a line, it lies inside the window, and a
  // hit test at its title finds it.
  for (const { item: view, size } of acrossSizes(['Chat', 'Terminal'] as const)) {
    test(`the notice of lost contact stands first and whole in the ${view} view at 320 px at ${size.label}`, async ({
      page
    }) => {
      await withTextSize(page, size.percent)
      await page.setViewportSize({ width: 320, height: 720 })
      await page.goto(`/harness.html?surface=ios&session=${SESSION_MAIN}`)
      await page.getByRole('tab', { name: view }).click()
      await page.evaluate(() => {
        window.krTestHost?.setConnected(false)
      })
      if (view === 'Terminal') {
        // In the terminal the banner stack leaves the loss to the status line above the keys, which says it on one
        // line with the time of this phone's own clock; the tray holds the banner's whole text.
        const line = page.locator('.ms-thin[data-tier="lost"] [data-testid="terminal-status"]')
        await expect(line).toBeVisible()
        await expect(page.locator('.ms-banners-lead')).toHaveCount(0)
        const said = await line.evaluate((node) => {
          const box = node.getBoundingClientRect()
          const hit = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2)
          return {
            text: node.textContent ?? '',
            cutDown: node.scrollHeight - node.clientHeight,
            left: box.left,
            right: box.right,
            hit: hit !== null && node.contains(hit)
          }
        })
        expect(said.text).toContain('Trying to reach your computer since')
        expect(said.cutDown, 'no line of it is cut down').toBeLessThanOrEqual(1)
        expect(said.left, 'it lies inside the window').toBeGreaterThanOrEqual(0)
        expect(said.right, 'it lies inside the window').toBeLessThanOrEqual(320)
        expect(said.hit, 'a hit test at its middle finds it').toBe(true)
        await page.getByRole('button', { name: 'More keys and options' }).click()
        await expect(page.getByTestId('terminal-contact')).toContainText('Not in contact with this host')
        return
      }
      // The notice's own title: the same words stand in its sentence and in the composer's hint. The notice of lost
      // contact stands alone, so the stack is whole: the notice in the open form, with no control of the stack to press.
      const title = page.locator('.ms-banners-lead .banner strong')
      await expect(title).toHaveText('Not in contact with this host')
      await expect(title).toBeVisible()
      await expect(page.locator('.ms-banners')).toHaveAttribute('data-open', '')
      const read = await page.evaluate(() => {
        const notice = document.querySelector<HTMLElement>('.ms-banners-lead .banner')
        const words = notice?.querySelector<HTMLElement>('.spacer') ?? null
        const strong = words?.querySelector<HTMLElement>('strong') ?? null
        if (notice === null || words === null || strong === null) return null
        const box = strong.getBoundingClientRect()
        const around = notice.getBoundingClientRect()
        const first = Array.from(document.querySelectorAll('.ms-banners .banner')).at(0)
        return {
          cutAcross: words.scrollWidth - words.clientWidth,
          cutDown: words.scrollHeight - words.clientHeight,
          ellipsis: getComputedStyle(words).textOverflow,
          right: around.right,
          left: around.left,
          first: first === notice,
          // A hit test that finds no element finds nothing: the missing element is not a notice.
          hit:
            (document
              .elementFromPoint(box.left + box.width / 2, box.top + box.height / 2)
              ?.closest('.ms-banners-lead') ?? null) !== null
        }
      })
      expect(read, 'the notice stands in its own place at the head of the stack').not.toBeNull()
      expect(read?.first, 'it comes before every other notice').toBe(true)
      expect(read?.cutAcross ?? 1, 'no word of it is cut across').toBeLessThanOrEqual(1)
      expect(read?.cutDown ?? 1, 'no line of it is cut down').toBeLessThanOrEqual(1)
      expect(read?.ellipsis, 'its words end in no ellipsis').toBe('clip')
      expect(read?.left ?? -1, 'it lies inside the window').toBeGreaterThanOrEqual(0)
      expect(read?.right ?? 1000, 'it lies inside the window').toBeLessThanOrEqual(320)
      expect(read?.hit, 'a hit test at its title finds it').toBe(true)
    })
  }

  /**
   * Checks that the Chat tab of the terminal view stands in the window above `above` px from its top,
   * is a touch target, is what a hit test at its centre finds, and changes the view when that point is
   * tapped. Nothing scrolls the page first, as a finger cannot scroll the terminal view's body; the tap
   * goes to the point, so that no scroll to bring the tab into view stands in for the layout's own.
   *
   * That holds where the floors of the session's parts fit the room: the body keeps its floor and the tab stands
   * in reach as it is. Where the sum cannot fit (the figures are measured and said in each message) the body is
   * given less than its floor and the order of giving way holds instead: the foot whole above the keyboard, the
   * tab reached by one scroll of the session, or by closing the keyboard, after which `above` is the window's foot.
   */
  async function expectChatInReach(page: Page, target: number, above: number): Promise<void> {
    const control = page.getByRole('tab', { name: 'Chat' })
    const sums = await roomSums(page)
    const { keyboardClosed } = await expectGivingWay(page, sums, 'the Chat tab')
    const edge = keyboardClosed ? await page.evaluate(() => window.innerHeight) : above
    const box = await control.boundingBox()
    expect(box, 'the control is drawn').not.toBeNull()
    expect(box?.width ?? 0, 'its width is a touch target').toBeGreaterThanOrEqual(target - 0.5)
    expect(box?.height ?? 0, 'its height is a touch target').toBeGreaterThanOrEqual(target - 0.5)
    const x = (box?.x ?? 0) + (box?.width ?? 0) / 2
    const y = (box?.y ?? 0) + (box?.height ?? 0) / 2
    expect(y, `its centre lies above the keyboard; ${sums.said}`).toBeLessThan(edge)
    expect(y, 'its centre lies inside the window').toBeGreaterThan(0)
    const found = await page.evaluate(
      ([px, py]) => {
        const hit = document.elementFromPoint(px, py)
        return {
          control: (hit?.closest('[role="tab"]')?.textContent ?? '').trim() === 'Chat',
          at: hit === null ? 'nothing' : `${hit.tagName.toLowerCase()}.${hit.className.toString()}`
        }
      },
      [x, y] as const
    )
    expect(found.control, `what a hit test at its centre finds: ${found.at}, the centre at ${String(Math.round(y))}`).toBe(true)
    await page.mouse.click(x, y)
    await expect(control).toHaveAttribute('aria-selected', 'true')
    await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'semantic')
  }

  // KR-REQ-13.12: in every state of the terminal view one control that changes the view is in view and
  // takes a finger: with the keyboard up, and on a window 320 by 480 with no keyboard, at the ordinary
  // size, at 150 per cent and at the largest text, a hit test at the Chat tab's centre finds it, and a
  // tap changes the view.
  for (const { item: surface, size } of acrossSizes(['ios', 'android'] as const)) {
    for (const where of [
      { name: 'with the keyboard up', width: 320, height: 720, covered: 260 },
      { name: 'on 320 by 480 with no keyboard', width: 320, height: 480, covered: 0 }
    ]) {
      test(`a finger can change the view ${where.name} on ${surface} at ${size.label}`, async ({ page }) => {
        const target = surface === 'ios' ? 44 : 48
        await withTextSize(page, size.percent)
        await page.setViewportSize({ width: where.width, height: where.height })
        await page.goto(`/harness.html?surface=${surface}&session=${SESSION_MAIN}`)
        await page.getByRole('tab', { name: 'Terminal' }).click()
        await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
        await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
        if (where.covered > 0) {
          // A keyboard stands only for a text field: here the program's own, once the person has taken control.
          await takeControl(page)
          await page.getByLabel('Type to the program').focus()
          await keyboard(page, where.covered)
        }
        // The layout has settled where the tab's box is the same on two reads, two frames apart: a hit test at the
        // centre of a box that is still moving finds what stood there a moment before. A box that rests and is
        // covered stays a fault of the page, which the hit test finds.
        await atRest(page, page.getByRole('tab', { name: 'Chat' }), 'the Chat tab')
        await expectChatInReach(page, target, where.height - where.covered)
        // And back: the chat draws its switch at every height, and a click on the Terminal tab chooses it.
        await page.getByRole('tab', { name: 'Terminal' }).click()
        await expect(page.getByRole('tab', { name: 'Terminal' })).toHaveAttribute('aria-selected', 'true')
        await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
      })
    }
  }

  // KR-REQ-13.12: a press of the Chat tab never scrolls the page from under its own press. With the keyboard up,
  // the tab takes the focus when it is pressed, and the page stays where it was until the finger lifts, so the
  // press ends on the tab and changes the view.
  for (const surface of ['ios', 'android'] as const) {
    test(`a press of the Chat tab leaves the page where it was, with the keyboard up on ${surface}`, async ({ page }) => {
      await withTextSize(page, '312%')
      await page.setViewportSize({ width: 320, height: 720 })
      await page.goto(`/harness.html?surface=${surface}&session=${SESSION_MAIN}`)
      await page.getByRole('tab', { name: 'Terminal' }).click()
      await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
      // A keyboard stands only for a text field: here the program's own, once the person has taken control.
      await takeControl(page)
      await page.getByLabel('Type to the program').focus()
      await keyboard(page, 260)
      const tab = page.getByRole('tab', { name: 'Chat' })
      await atRest(page, tab, 'the Chat tab')
      const box = await tab.boundingBox()
      expect(box, 'the tab is drawn').not.toBeNull()
      const x = (box?.x ?? 0) + (box?.width ?? 0) / 2
      const y = (box?.y ?? 0) + (box?.height ?? 0) / 2
      const found = await page.evaluate(
        ([px, py]) => (document.elementFromPoint(px, py)?.closest('[role="tab"]')?.textContent ?? '').trim() === 'Chat',
        [x, y] as const
      )
      expect(found, 'a hit test at the centre of the tab finds it').toBe(true)
      const placeOfPage = () =>
        page.evaluate(() => ({
          main: document.querySelector('.m-main')?.scrollTop ?? null,
          document: document.scrollingElement?.scrollTop ?? null
        }))
      const before = await placeOfPage()
      await page.mouse.move(x, y)
      await page.mouse.down()
      expect(await placeOfPage(), 'where the page is scrolled to while the tab is held down').toEqual(before)
      await page.mouse.up()
      await expect(tab).toHaveAttribute('aria-selected', 'true')
      await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'semantic')
    })
  }

  test.describe('session tab clicks', () => {
    test.use({ hasTouch: true, viewport: { width: 390, height: 844 }, reducedMotion: 'reduce' })

    for (const first of ['mouse', 'touch'] as const) {
      test(`a separate click still chooses after a ${first} press loses its click`, async ({ page }) => {
        await page.goto(`/harness.html?surface=android&session=${SESSION_MAIN}`)
        const terminal = page.getByRole('tab', { name: 'Terminal' })
        const chat = page.getByRole('tab', { name: 'Chat' })
        await expect(chat).toHaveAttribute('aria-selected', 'true')
        // Let the first lift through but keep its click from the document. For the second
        // activation, deliver only the engine's click, with its native identity and position.
        await page.evaluate(() => {
          const stop = (event: Event) => event.stopPropagation()
          const once = { capture: true, once: true }
          window.addEventListener('click', (event) => {
            stop(event)
            window.addEventListener('pointerdown', stop, once)
            window.addEventListener('pointerup', stop, once)
          }, once)
        })
        if (first === 'mouse') await terminal.click()
        else await terminal.tap()
        await expect(terminal).toHaveAttribute('aria-selected', 'true')
        if (first === 'mouse') await chat.tap()
        else await chat.click()
        await expect(chat).toHaveAttribute('aria-selected', 'true')
        await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'semantic')
      })
    }

    test('the click of a tap leaves an intervening activation in place', async ({ page }) => {
      await page.goto(`/harness.html?surface=ios&session=${SESSION_MAIN}`)
      const terminal = page.getByRole('tab', { name: 'Terminal' })
      const chat = page.getByRole('tab', { name: 'Chat' })
      // Activate a different tab just before the native click reaches the document.
      await expect(chat).toHaveAttribute('aria-selected', 'true')
      const selection = await chat.evaluateHandle((tab) => {
        const state = { beforeClick: null as string | null }
        window.addEventListener('click', () => {
          state.beforeClick = tab.getAttribute('aria-selected')
          ;(tab as HTMLButtonElement).click()
        }, { capture: true, once: true })
        return state
      })
      await terminal.tap()
      expect(await selection.jsonValue(), 'the lift first chose Terminal').toEqual({ beforeClick: 'false' })
      await expect(chat).toHaveAttribute('aria-selected', 'true')
      await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'semantic')
      await terminal.press('Enter')
      await expect(terminal).toHaveAttribute('aria-selected', 'true')
      await chat.press('Space')
      await expect(chat).toHaveAttribute('aria-selected', 'true')
    })
  })

  // KR-REQ-13.12: a press on a tab that moves between the press and the lift (a mouse's, which a click
  // always chose the tab for) chooses the tab where the press began: the pane takes that tab's value and
  // no other. A second choice of the same tab changes nothing that a page shows, so this case cannot count
  // the choices; the unit cases of the tab row hold the count.
  test('a press on a tab that moves past the slop before it is lifted on the tab chooses that tab', async ({
    page
  }) => {
    await page.setViewportSize({ width: 360, height: 720 })
    await page.goto(`/harness.html?surface=android&session=${SESSION_MAIN}`)
    await page.getByRole('tab', { name: 'Terminal' }).click()
    await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
    const tab = page.getByRole('tab', { name: 'Chat' })
    await expect(tab).toBeVisible()
    const box = await tab.boundingBox()
    expect(box, 'the tab is drawn').not.toBeNull()
    const x = (box?.x ?? 0) + (box?.width ?? 0) / 2
    const y = (box?.y ?? 0) + (box?.height ?? 0) / 2
    // Every value that the pane takes from here on, to show that it takes no other than the tab's.
    await page.evaluate(() => {
      const changes: string[] = []
      ;(window as unknown as { paneChanges: string[] }).paneChanges = changes
      const session = document.querySelector('.m-session')
      if (session === null) return
      new MutationObserver(() => {
        changes.push(session.getAttribute('data-pane') ?? '')
      }).observe(session, { attributes: true, attributeFilter: ['data-pane'] })
    })
    await page.mouse.move(x, y)
    await page.mouse.down()
    // Past the slop of the press (10 px) and still inside the tab, which is half of the row.
    await page.mouse.move(x + 16, y + 2, { steps: 4 })
    await page.mouse.up()
    await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'semantic')
    await expect(tab).toHaveAttribute('aria-selected', 'true')
    const changes = await page.evaluate(() => (window as unknown as { paneChanges: string[] }).paneChanges)
    expect(changes, 'the pane took the value of the tab where the press began, and no other').toEqual(['semantic'])
  })

  // KR-REQ-13.12: where the foot leaves little room (a window 320 by 568 or 320 by 720 at the largest
  // text, with the keyboard up, with sending held back, and with both) the Chat tab still stands in the
  // window above the keyboard with no scroll at all: a finger cannot scroll the terminal view's body,
  // so a hit test at the tab's centre finds it and a tap at that point changes the view.
  for (const surface of ['ios', 'android'] as const) {
    for (const height of [568, 720]) {
      for (const state of [
        { name: 'with the keyboard up', held: false, covered: 260 },
        { name: 'with sending held back', held: true, covered: 0 },
        { name: 'with sending held back and the keyboard up', held: true, covered: 260 }
      ]) {
        test(`the Chat tab is in reach with no scroll on 320 by ${String(height)} ${state.name} on ${surface} at the largest text`, async ({
          page
        }) => {
          if (state.held) await withUnconfirmedAction(page, SESSION_MAIN)
          await withTextSize(page, '312%')
          await page.setViewportSize({ width: 320, height })
          await page.goto(`/harness.html?surface=${surface}&session=${SESSION_MAIN}`)
          await page.getByRole('tab', { name: 'Terminal' }).click()
          await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
          await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
          if (state.covered > 0) {
            await takeControl(page)
            await page.getByLabel('Type to the program').focus()
            await keyboard(page, state.covered)
          }
          await expectChatInReach(page, surface === 'ios' ? 44 : 48, height - state.covered)
        })
      }
    }
  }

  // KR-REQ-13.12: the control that opens the tray stands outside the keys that scroll, so it is whole
  // in view at the narrowest phone at the ordinary size, at 150 per cent and at the largest text; the
  // first and the last key are reached by scrolling the row, and a hit test at each one's centre finds
  // that key (a control that is scrolled out of its row still passes `toBeVisible`, so the test is the
  // hit).
  for (const { item: surface, size } of acrossSizes(['ios', 'android'] as const)) {
    for (const width of [320, 360, 390]) {
      test(`the opener and the first and last key are reached at ${String(width)} px on ${surface} at ${size.label}`, async ({
        page
      }) => {
        await withTextSize(page, size.percent)
        await page.setViewportSize({ width, height: 720 })
        await page.goto(`/harness.html?surface=${surface}&session=${SESSION_MAIN}`)
        await page.getByRole('tab', { name: 'Terminal' }).click()
        await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
        const row = page.getByRole('group', { name: 'Terminal keys' })
        const opener = page.getByRole('button', { name: 'More keys and options' })
        const foundAtCentre = async (control: Locator): Promise<boolean> => {
          await control.scrollIntoViewIfNeeded()
          const box = await control.boundingBox()
          if (box === null) return false
          const at = [box.x + box.width / 2, box.y + box.height / 2] as const
          return control.evaluate(
            (node, [px, py]) => document.elementFromPoint(px, py)?.closest('button') === node,
            at
          )
        }
        const first = row.locator('[data-key]').first()
        const last = row.locator('[data-key]').last()
        expect(await foundAtCentre(opener), 'a hit test at the opener finds it').toBe(true)
        const openerBox = await opener.boundingBox()
        expect((openerBox?.x ?? -1) + (openerBox?.width ?? 0), 'the opener lies inside the window').toBeLessThanOrEqual(
          width
        )
        // The opener is not in the part that scrolls.
        expect(await opener.evaluate((node) => node.closest('.ms-keys') === null), 'outside the scrolling keys').toBe(
          true
        )
        expect(await foundAtCentre(first), 'a hit test at the first key finds it').toBe(true)
        expect(await foundAtCentre(last), 'a hit test at the last key finds it').toBe(true)
        // At the end of the row no fade says that keys follow, and the opener has not moved.
        await expect(page.locator('.ms-keys-reach').first()).not.toHaveAttribute('data-more-after', '')
        expect(await foundAtCentre(opener), 'a hit test at the opener still finds it').toBe(true)
      })
    }
  }

  // KR-REQ-13.12: in the terminal view, an action whose outcome nobody confirmed is said on the thin
  // line, and a tap on it shows the conversation, where its controls are.
  test('the terminal view says an action nobody confirmed, and a tap on it shows the conversation', async ({
    page
  }) => {
    await withUnconfirmedAction(page, SESSION_MAIN)
    await page.setViewportSize({ width: 390, height: 844 })
    await page.goto(`/harness.html?surface=ios&session=${SESSION_MAIN}`)
    await page.getByRole('tab', { name: 'Terminal' }).click()
    const line = page.getByTestId('terminal-waiting')
    await expect(line).toHaveText('Your computer did not confirm your message. Show the conversation.')
    await line.click()
    await expect(page.getByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
  })

  // KR-REQ-13.12: with a keyboard up (a person types to the program), the thin line's link to a send that nobody
  // confirmed stays in view and in the accessibility tree, and the line of the field still stands above the keyboard.
  for (const [width, height, covered, size] of [
    [390, 844, 336, { label: 'the ordinary text', percent: '100%' }],
    [320, 568, 260, { label: 'the largest text', percent: '312%' }]
  ] as const) {
    test(`the link to a send that nobody confirmed stays with the keyboard up, at ${String(width)} by ${String(height)} at ${size.label}`, async ({
      page
    }) => {
      await withTextSize(page, size.percent)
      await withUnconfirmedAction(page, SESSION_MAIN)
      await page.setViewportSize({ width, height })
      await page.goto(`/harness.html?surface=ios&session=${SESSION_MAIN}`)
      await page.getByRole('tab', { name: 'Terminal' }).click()
      await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
      await takeControl(page)
      const field = page.getByLabel('Type to the program')
      await field.focus()
      await keyboard(page, covered)
      const link = page.getByTestId('terminal-waiting')
      // The page lays itself out again once the keyboard is up: each count is waited for first.
      const named = page.getByRole('button', { name: 'Your computer did not confirm your message. Show the conversation.' })
      await link.waitFor({ state: 'attached', timeout: 5_000 }).catch(() => undefined)
      expect(await link.count(), 'the link in the page with the keyboard up').toBe(1)
      await named.waitFor({ state: 'attached', timeout: 5_000 }).catch(() => undefined)
      expect(await named.count(), 'the link in the accessibility tree with the keyboard up').toBe(1)
      // The program's field is a place of one pixel that shows nothing, so no line of it holds a caret to see: its place
      // is read where the page leaves it with the keyboard up, before this case moves the page (a scroll that brings
      // the link to the middle of the room above the keyboard carries the field away from it), and it rests on the
      // keyboard's top edge.
      const placed = await field.boundingBox()
      expect(Math.abs((placed === null ? 0 : placed.y + placed.height) - (height - covered)), "the program's field rests on the keyboard's top edge").toBeLessThanOrEqual(1)
      // How the parts gave way, read before the page is scrolled: the link is the status line, one line of the foot at
      // its floor, and the key row and the field's place lie whole above the keyboard where the sum fits and where
      // it cannot (at 320 by 568 at the largest text the room above the keyboard is the short one).
      const { keyboardClosed } = await expectGivingWay(
        page,
        await roomSums(page),
        `the link to a send nobody confirmed at ${String(width)} by ${String(height)} with ${size.label}`
      )
      const seen = await bringAboveKeyboard(link, keyboardClosed ? 0 : covered)
      const moved = await field.boundingBox()
      console.log(
        `LINK-KEYBOARD ${test.info().project.name}, ${String(width)}x${String(height)}, ${size.percent}: field where the page leaves it ${JSON.stringify(placed)}, after the scroll to the link ${JSON.stringify(moved)}, the link ${JSON.stringify(seen)}`
      )
      expect(seen.lacking, `what of the link a person does not see: ${JSON.stringify(seen)}`).toBeLessThanOrEqual(1)
      expect(seen.found, `what a hit test at the link finds: ${JSON.stringify(seen)}`).toBe(true)
      await page.screenshot({
        path: shot(`terminal-waiting-link-keyboard-${String(width)}x${String(height)}-${size.percent.replace('%', '')}-${test.info().project.name}`)
      })
    })
  }

  // KR-REQ-13.18: a zoom step answers at once. The last frame is drawn again at the new cell size
  // from its top-left corner, where the host anchors the smaller window, and the view reports the
  // grid its surface now holds; the host's next screen says how much of the session it shows.
  test('a zoom step redraws the last frame at once and reports the new grid', async ({ page }) => {
    await openSession(page)
    await page.getByRole('tab', { name: 'Terminal' }).click()
    const surface = page.getByTestId('terminal-surface')
    await expect(surface).toContainText('$ cargo test -p kr-client')
    const before = await page.evaluate(() => window.krTestHost?.terminalViews[0]?.grids.at(-1))
    expect(before?.columns ?? 0).toBeGreaterThan(20)

    // A view opens in view mode, where the sizes can be pressed.
    for (let step = 0; step < 5; step += 1) await page.getByTestId('zoom-in').click()
    await expect(surface).toContainText('$ cargo test')
    await expect
      .poll(async () => page.evaluate(() => window.krTestHost?.terminalViews[0]?.grids.at(-1)?.columns))
      .toBeLessThan(before?.columns ?? 0)
    // The top-left cell is still the first cell of the session's first line.
    const first = page.locator('[data-testid="terminal-piece"][data-line="0"][data-column="0"]')
    expect((await first.textContent())?.startsWith('$ cargo')).toBe(true)

    // The host's next screen for the smaller grid says how much of the session it shows.
    await page.evaluate(() => {
      window.krTestHost?.terminalViews[0]?.show()
    })
    await expect(page.getByTestId('terminal-position')).toContainText('Showing columns 1–')
    await page.screenshot({ path: shotFor('terminal-zoom-13.18'), fullPage: true })
  })
})

// KR-REQ-13.08: the phone's grid and the desktop's colour a selection in the session's own selection
// colours, as the terminal the session came from shows one, and the rest of the page keeps the
// application's.
test.describe("a raw view's selection", () => {
  const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

  /** The scripted session's selection colours: #315e4a behind #ffffff. */
  const SESSION = { background: 'rgb(49, 94, 74)', colour: 'rgb(255, 255, 255)' }

  /** Where a screenshot for this browser goes, so each engine keeps its own. */
  const shotFor = (name: string): string => shot(`${name}-${test.info().project.name}`)

  /** Opens the harness in one colour mode, whatever the system's. */
  async function inTheme(page: Page, theme: 'light' | 'dark'): Promise<void> {
    await page.addInitScript((mode) => {
      window.kalareachSettings = { colour_mode: mode }
    }, theme)
  }

  /** The colours a selection takes on `locator`'s element, as the browser resolves them. */
  const selected = (locator: Locator) =>
    locator.evaluate((element) => {
      const style = getComputedStyle(element, '::selection')
      return { background: style.backgroundColor, colour: style.color }
    })

  for (const theme of ['light', 'dark'] as const) {
    test(`the phone's grid selects in the session's colours and the page in its own, ${theme}, at 320 px`, async ({
      page
    }) => {
      await inTheme(page, theme)
      await page.setViewportSize({ width: 320, height: 720 })
      await page.goto(`/harness.html?surface=ios&session=${SESSION_MAIN}`)
      const heading = page.locator('.m-topbar h1')
      await expect(heading).toBeVisible()
      // The application's own selection colours, before a terminal is drawn.
      const own = await selected(heading)
      expect(own).not.toEqual(SESSION)

      await page.getByRole('tab', { name: 'Terminal' }).click()
      const piece = page.getByTestId('mobile-terminal-line').first().locator('[data-cells]').first()
      await expect(piece).toHaveText('$ cargo test -p kr-client')
      await piece.evaluate((element) => {
        getSelection()?.selectAllChildren(element)
      })
      expect(await selected(piece)).toEqual(SESSION)
      // Everything outside the grid keeps the application's colours.
      expect(await selected(heading)).toEqual(own)
      expect(await selected(page.getByRole('tab', { name: 'Terminal' }))).toEqual(own)
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
      await page.screenshot({ path: shotFor(`terminal-selection-13.08-phone-320-${theme}`), fullPage: true })
    })
  }

  test("the desktop's grid selects in the same colours and the page in its own", async ({ page }) => {
    await openSession(page)
    const own = await selected(page.getByRole('tab', { name: 'Terminal' }))
    expect(own).not.toEqual(SESSION)
    await page.getByRole('tab', { name: 'Terminal' }).click()
    const piece = page.locator('[data-testid="terminal-piece"][data-line="0"][data-column="0"]')
    await expect(piece).toHaveText('$ cargo test -p kr-client')
    await piece.evaluate((element) => {
      getSelection()?.selectAllChildren(element)
    })
    expect(await selected(piece)).toEqual(SESSION)
    expect(await selected(page.getByRole('tab', { name: 'Terminal' }))).toEqual(own)
  })
})

// KR-REQ-13.18, KR-REQ-13.19: the phone keeps room for its terminal. On a small phone and a larger
// one, on both platforms, in both modes, with the keyboard down and up, the grid the host is told is
// the grid the terminal's surface shows, never the one a view opens at when nothing can be
// measured, and the surface holds at least the rows the layout keeps for it.
test.describe("the phone's room for its terminal", () => {
  const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

  /** The rows the terminal keeps at the least, however much of the screen the keyboard covers. */
  const FLOOR = 4

  /**
   * What lies under the terminal and must not run past the screen's edge: the controls and the field
   * of the composer, the thin line, and the row of agent controls itself. The controls inside a row
   * that scrolls sideways are reached by the row's own scroll, and `pastTheEdge` does not count them.
   */
  const UNDER_THE_TERMINAL =
    '.m-composer button, .m-composer textarea, .ms-thin, .launch-chips-row'

  /**
   * Two phones: how much of the screen a software keyboard covers on a phone that size, and the rows
   * the terminal keeps with the keyboard down and, on each platform, with it up. Android's larger
   * targets (its bar, its switch row and its foot) take it a row or more under the iPhone's figure.
   */
  const PHONES = [
    { width: 320, height: 720, keyboard: 260, rows: 8, typing: { ios: 7, android: 5 } },
    { width: 390, height: 844, keyboard: 336, rows: 14, typing: { ios: 10, android: 9 } }
  ] as const

  /** Where a screenshot for this browser goes, so each engine keeps its own. */
  const shotFor = (name: string): string => shot(`${name}-${test.info().project.name}`)

  /** Opens the harness in one colour mode, whatever the system's. */
  async function inTheme(page: Page, theme: 'light' | 'dark'): Promise<void> {
    await page.addInitScript((mode) => {
      window.kalareachSettings = { colour_mode: mode }
    }, theme)
  }

  /**
   * The grid the terminal's surface shows, measured from what it draws: the line pitch between two
   * drawn lines, a cell from a drawn piece, and the part of the surface a person sees, inside its
   * border and the grid's padding, above the keyboard and inside the pane, the session's scroll
   * area and the body (and under its switch row), which each clip it. A row counts only where its
   * box lies inside that frame. `loose` is the count before the body's clip. With every grid the
   * page has told the host.
   */
  async function shownAndTold(page: Page) {
    return page.evaluate(() => {
      const surface = document.querySelector<HTMLElement>('[data-testid="mobile-terminal"]')
      const grid = surface?.querySelector<HTMLElement>('.m-terminal-grid')
      const lines = Array.from(
        surface?.querySelectorAll<HTMLElement>('[data-testid="mobile-terminal-line"]') ?? []
      )
      const firstLine = lines[0]
      const secondLine = lines[1]
      const piece = firstLine?.querySelector<HTMLElement>('[data-cells]')
      const pane = document.querySelector<HTMLElement>('.m-pane')
      const main = document.querySelector<HTMLElement>('.m-main')
      const body = document.querySelector<HTMLElement>('.ms-body')
      if (!surface || !grid || !firstLine || !piece || !pane || !main || !body) return null
      // The terminal may go down to one row: one drawn line is enough. Two drawn lines give the pitch between them. A line
      // is an inline box, as tall as the font's ascent and descent and shorter than the row, so with one line the pitch is
      // the height of a drawn piece, an inline block that is as tall as the row.
      const pitch =
        secondLine === undefined
          ? piece.getBoundingClientRect().height
          : secondLine.getBoundingClientRect().top - firstLine.getBoundingClientRect().top
      const cell = piece.getBoundingClientRect().width / Number(piece.dataset.cells)
      const style = getComputedStyle(grid)
      const covered =
        parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--keyboard')) || 0
      const top = surface.getBoundingClientRect().top + surface.clientTop
      const clips = [pane.getBoundingClientRect(), main.getBoundingClientRect()]
      // The rows that the pane and the session's scroll area leave, before the body's own clip.
      const seen =
        Math.min(top + surface.clientHeight, window.innerHeight - covered, ...clips.map((box) => box.bottom)) -
        Math.max(top, ...clips.map((box) => box.top))
      const loose = Math.floor((seen - parseFloat(style.paddingTop) - parseFloat(style.paddingBottom)) / pitch)
      // The frame a row must lie inside: what the surface shows above the keyboard and inside the pane and the
      // session's scroll area, and inside the visible box of `.ms-body`, which clips what it holds and keeps its
      // switch row over the rows that scrolled up under it. The rows are laid from the grid's first row, which
      // the body may have scrolled up out of view.
      const bodyBox = body.getBoundingClientRect()
      const switchRow = body.querySelector<HTMLElement>(':scope > .ms-switch')
      const cover =
        switchRow !== null && getComputedStyle(switchRow).display !== 'none'
          ? switchRow.getBoundingClientRect().bottom
          : bodyBox.top
      const frameTop = Math.max(top, bodyBox.top, cover, ...clips.map((box) => box.top))
      const frameBottom =
        Math.min(top + surface.clientHeight, window.innerHeight - covered, bodyBox.bottom, ...clips.map((box) => box.bottom)) -
        parseFloat(style.paddingBottom)
      const first = grid.getBoundingClientRect().top + parseFloat(style.paddingTop)
      const from = Math.max(0, Math.ceil((frameTop - first - 0.01) / pitch))
      const to = Math.floor((frameBottom - first + 0.01) / pitch) - 1
      const rows = Math.max(0, to - from + 1)
      const room = frameBottom - (first + from * pitch)
      const columns = Math.floor(
        (surface.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight)) / cell
      )
      return {
        shown: { columns, rows },
        told: window.krTestHost?.terminalViews.at(-1)?.grids ?? [],
        room,
        pitch,
        loose
      }
    })
  }

  /**
   * What a finger meets at each of `controls`: the control whole in the window and above `above` px from its top
   * (where a keyboard begins), and the control itself, or a part of it, under the centre of its box.
   */
  async function expectWholeAndFound(controls: ReadonlyArray<readonly [string, Locator]>, above: number): Promise<void> {
    for (const [name, control] of controls) {
      await expect(control, `${name} is drawn`).toBeVisible()
      expect(await hiddenPart(control), `${name} is whole in view`).toBeLessThanOrEqual(1)
      const read = await control.evaluate((node) => {
        const box = node.getBoundingClientRect()
        const hit = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2)
        return {
          bottom: box.bottom,
          found: hit !== null && node.contains(hit),
          at: hit === null ? 'nothing' : `${hit.tagName.toLowerCase()}.${hit.className.toString()}`
        }
      })
      expect(read.bottom, `${name} lies above the keyboard`).toBeLessThanOrEqual(above + 1)
      expect(read.found, `${name}: a hit test at the centre of its box finds ${read.at}`).toBe(true)
    }
  }

  /** Which part of what `shownAndTold` reads is not in the page, in words, for where it reads nothing. */
  async function missingPart(page: Page): Promise<string> {
    return page.evaluate(() => {
      const parts: Array<readonly [string, boolean]> = [
        ['the terminal surface', document.querySelector('[data-testid="mobile-terminal"]') !== null],
        ['the grid', document.querySelector('[data-testid="mobile-terminal"] .m-terminal-grid') !== null],
        ['a drawn line', document.querySelector('[data-testid="mobile-terminal-line"]') !== null],
        ['a piece with cells', document.querySelector('[data-testid="mobile-terminal-line"] [data-cells]') !== null],
        ['the pane', document.querySelector('.m-pane') !== null],
        ["the session's scrolling area", document.querySelector('.m-main') !== null],
        ['the body', document.querySelector('.ms-body') !== null]
      ]
      const missing = parts.filter(([, there]) => !there).map(([name]) => name)
      return missing.length === 0 ? 'every part is there' : `not in the page: ${missing.join(', ')}`
    })
  }

  /** Waits for the page to tell the host the grid its surface shows, and checks the rows it holds. */
  async function expectRoom(page: Page, rows: number, what: string): Promise<void> {
    await expect
      .poll(async () => {
        const seen = await shownAndTold(page)
        const told = seen?.told.at(-1)
        return seen === null
          ? `nothing drawn (${await missingPart(page)})`
          : `shown ${seen.shown.columns}×${seen.shown.rows}, told ${told?.columns}×${told?.rows}`
      }, { message: what })
      .toMatch(/^shown (\d+)×(\d+), told \1×\2$/)
    const seen = await shownAndTold(page)
    const sized = page.viewportSize()
    // The margin: how many pixels the rows that are shown hold beyond the rows that were asked (negative where short).
    const margin = seen === null ? 'none' : `${(seen.room - rows * seen.pitch).toFixed(1)} px`
    console.log(
      `SHOWN-TOLD ${test.info().project.name}, ${String(sized?.width)}x${String(sized?.height)}, ${what}: shown ${JSON.stringify(seen?.shown)}, told ${JSON.stringify(seen?.told.at(-1))}, rows asked ${String(rows)}, margin ${margin}, rows before the body's clip ${String(seen?.loose)}`
    )
    // With a keyboard up the host's statement keeps its one line, and the terminal gives that line up:
    // one row fewer where the statement stands.
    const statement = what.includes('keyboard up') && (await page.locator('.ms-thin-statement:visible').count()) > 0
    expect(seen?.shown.rows ?? 0, what).toBeGreaterThanOrEqual(statement ? rows - 1 : rows)
    expect(seen?.told, what).not.toContainEqual({ columns: 80, rows: 24 })
  }

  for (const surface of ['ios', 'android'] as const) {
    for (const phone of PHONES) {
      for (const mode of ['control', 'view'] as const) {
        test(`keeps room on ${surface} at ${phone.width}×${phone.height} in ${mode} mode, with the keyboard down and up`, async ({
          page
        }) => {
          await page.setViewportSize({ width: phone.width, height: phone.height })
          await page.goto(`/harness.html?surface=${surface}&session=${SESSION_MAIN}`)
          await page.getByRole('tab', { name: 'Terminal' }).click()
          await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
          if (mode === 'control') await takeControl(page)
          await expectRoom(page, phone.rows, 'with the keyboard down')
          // Nothing under the terminal runs past the screen's edge; only the rows of controls scroll sideways.
          expect(await pastTheEdge(page, UNDER_THE_TERMINAL)).toEqual([])
          // A keyboard over the page, as a phone's browser measures it: the status line says the host's statement
          // as before, and the switch and the keys keep their place above the keyboard. In control mode the program's
          // keyboard is a field that sits on the keyboard's top edge. A keyboard stands only while a text field has
          // the focus: in view mode there is none, so the stand-in leaves the keyboard down and the room is the same.
          if (mode === 'control') await page.getByLabel('Type to the program').focus()
          await keyboard(page, phone.keyboard)
          if (mode === 'control') await expect(page.locator('.ms-thin-line:visible')).toHaveCount(1)
          await expectRoom(
            page,
            phone.typing[surface],
            mode === 'control' ? 'with the keyboard up' : 'with no field to type in'
          )
          const edge = phone.height - phone.keyboard
          if (mode === 'control') {
            const field = page.getByLabel('Type to the program')
            await expect(field).toBeInViewport({ ratio: 1 })
            const box = await field.boundingBox()
            expect(Math.abs((box === null ? 0 : box.y + box.height) - edge)).toBeLessThanOrEqual(1)
            // The field shows nothing, so the focus ring is the screen's that it types into: whole in view.
            await field.focus()
            expect(await ringHidden(page.locator('.m-terminal')), 'the focus ring is whole in view').toBeLessThanOrEqual(1)
          }
          const keys = page.getByRole('group', { name: 'Terminal keys' })
          await expect(keys).toBeInViewport({ ratio: 1 })
          await expect(page.getByRole('switch', { name: 'Take control' })).toBeInViewport({ ratio: 1 })
          // The keyboard gone, the room is back.
          await keyboard(page, 0)
          await expect(page.getByRole('switch', { name: 'Take control' })).toBeVisible()
          await expectRoom(page, phone.rows, 'with the keyboard gone')
        })

        // A keyboard that makes the page shorter, as a system that resizes the window for it does:
        // the terminal keeps its four rows and the field stays whole in view.
        test(`keeps room on ${surface} at ${phone.width}×${phone.height} in ${mode} mode, with a keyboard that makes the page shorter`, async ({
          page
        }) => {
          await page.setViewportSize({ width: phone.width, height: phone.height })
          await page.goto(`/harness.html?surface=${surface}&session=${SESSION_MAIN}`)
          await page.getByRole('tab', { name: 'Terminal' }).click()
          await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
          if (mode === 'control') await takeControl(page)
          await page.setViewportSize({ width: phone.width, height: phone.height - phone.keyboard })
          await expectRoom(page, FLOOR, 'on a page the keyboard made shorter')
          // Whole to the pixel: WebKit can leave a scrolled box's last fraction of a pixel out.
          const lowest = mode === 'control' ? page.getByLabel('Type to the program') : page.getByRole('group', { name: 'Terminal keys' })
          // Where the statement stands, the lowest control follows by the statement's own height.
          const taken = await page.evaluate(() => {
            const thin = document.querySelector('.ms-thin')
            if (thin === null || thin.querySelector('.ms-thin-statement') === null) return 0
            const gap = parseFloat(getComputedStyle((thin.closest('.ms-thin-row') as Element).parentElement as Element).rowGap) || 0
            return thin.getBoundingClientRect().height + gap
          })
          expect(await hiddenPart(lowest)).toBeLessThanOrEqual(1 + taken)
        })
      }
    }
  }

  // Why a paste did not reach the program stays in view above the program's keyboard with a software
  // keyboard up, and the terminal keeps its floor while it does.
  for (const surface of ['ios', 'android'] as const) {
    test(`keeps room on ${surface} at 320×720 while it says why a paste did not go, with the keyboard up`, async ({
      page
    }) => {
      const phone = PHONES[0]
      await page.setViewportSize({ width: phone.width, height: phone.height })
      await page.goto(`/harness.html?surface=${surface}&session=${SESSION_MAIN}`)
      await page.getByRole('tab', { name: 'Terminal' }).click()
      await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
      await takeControl(page)
      const field = page.getByLabel('Type to the program')
      await field.focus()
      await keyboard(page, phone.keyboard)
      await expect(page.locator('.ms-thin-line:visible')).toHaveCount(1)
      await page.evaluate((text) => {
        const data = new DataTransfer()
        data.setData('text/plain', text)
        document.activeElement?.dispatchEvent(
          new ClipboardEvent('paste', { clipboardData: data, bubbles: true, cancelable: true })
        )
      }, 'x'.repeat(64 * 1024))
      // While the program's field has the focus, input that did not reach the program stands above the host's statement.
      const words = page.locator('.ms-thin[data-tier="unsent"] [data-testid="terminal-status"]')
      await expect(words).toHaveText('That paste did not reach the program: it is longer than one input can carry.')
      await expect(words).toBeInViewport({ ratio: 1 })
      await expect(field).toBeInViewport({ ratio: 1 })
      await expectRoom(page, FLOOR, 'while it says why')
      await page.screenshot({ path: shotFor(`terminal-unsent-13.17-${surface}-320x720`) })
    })
  }

  // The measure of what runs past the screen's edge, both ways: the controls of a named row that scrolls
  // sideways are reached by the row's own scroll and are not counted; a control that reaches past the
  // edge outside such a row is, in flow or out of it, and so is the row itself.
  test('the measure of the screen’s edge spares the controls of a row that scrolls sideways and nothing else', async ({
    page
  }) => {
    await page.setViewportSize({ width: 320, height: 720 })
    await page.goto(`/harness.html?surface=ios&session=${SESSION_MAIN}`)
    await page.getByRole('tab', { name: 'Terminal' }).click()
    await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
    await takeControl(page)
    const row = page.getByRole('group', { name: 'Terminal shortcuts' })
    await expect(row).toBeVisible()
    // The row's own box lies inside the screen, and its last control lies past the edge, where the row's scroll reaches it.
    const placed = await row.evaluate((node) => ({
      left: node.getBoundingClientRect().left,
      right: node.getBoundingClientRect().right,
      scrolls: node.scrollWidth > node.clientWidth + 1,
      lastRight: node.lastElementChild?.getBoundingClientRect().right ?? 0,
      screen: window.innerWidth
    }))
    expect(placed.left, 'the row’s left edge').toBeGreaterThanOrEqual(-0.5)
    expect(placed.right, 'the row’s right edge').toBeLessThanOrEqual(placed.screen + 0.5)
    expect(placed.scrolls, 'the row scrolls sideways').toBe(true)
    expect(placed.lastRight, 'the row’s last control lies past the screen’s edge').toBeGreaterThan(placed.screen + 0.5)
    expect(await pastTheEdge(page, UNDER_THE_TERMINAL), 'the row and its controls').toEqual([])
    // A control moved past the edge by a style is found where it is out of the row's scroll width, in the row or beside it.
    // The measure names a control by its first 24 characters, so each name here is whole inside that cut.
    await page.evaluate(() => {
      const probes = [
        ['.launch-chips-row', 'In the row, moved'],
        ['.m-composer', 'Beside the row, moved']
      ] as const
      for (const [parent, words] of probes) {
        const probe = document.createElement('button')
        probe.textContent = words
        probe.style.cssText = 'position: fixed; left: 400px; top: 0'
        document.querySelector(parent)?.append(probe)
      }
    })
    expect(await pastTheEdge(page, UNDER_THE_TERMINAL), 'the controls moved past the edge').toEqual(
      expect.arrayContaining(['In the row, moved', 'Beside the row, moved'])
    )
    // A control in flow, with a start margin that runs it past the edge, makes the box that holds it
    // (the composer, the page) scroll sideways. Neither is a named row: the control is found though
    // the scroll of the box could reach it.
    await page.evaluate(() => {
      const probe = document.createElement('button')
      probe.textContent = 'In flow, past the edge'
      probe.style.cssText = 'margin-inline-start: 400px'
      document.querySelector('.m-composer')?.append(probe)
    })
    expect(await pastTheEdge(page, UNDER_THE_TERMINAL), 'the control in flow past the edge').toEqual(
      expect.arrayContaining(['In flow, past the edge'])
    )
    // The row itself moved past the edge is found too.
    await page.evaluate(() => {
      document.querySelector<HTMLElement>('.launch-chips-row')?.style.setProperty('position', 'fixed')
      document.querySelector<HTMLElement>('.launch-chips-row')?.style.setProperty('left', '400px')
    })
    expect(await pastTheEdge(page, '.launch-chips-row'), 'the row moved past the edge').toEqual(['Terminal shortcuts'])
  })

  // Where the row of agent controls holds more than it shows, its edge cuts one control part way, so
  // that a part of the next one is in sight and a part is out of it: never a clean cut at a control's end.
  for (const [width, height, scale] of [
    [320, 720, '100%'],
    [390, 844, '100%']
  ] as const) {
    test(`the row of agent controls shows that more follow at ${width}×${height} with text at ${scale}`, async ({
      page
    }) => {
      await withTextSize(page, scale)
      await page.setViewportSize({ width, height })
      await page.goto(`/harness.html?surface=ios&session=${SESSION_MAIN}`)
      await page.getByRole('tab', { name: 'Terminal' }).click()
      await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
      await takeControl(page)
      const row = page.getByRole('group', { name: 'Terminal shortcuts' })
      await expect(row).toBeVisible()
      const read = await row.evaluate((node) => ({
        scrolls: node.scrollWidth > node.clientWidth + 1,
        scrolled: node.scrollLeft,
        edge: node.getBoundingClientRect().right,
        controls: Array.from(node.children).map((child) => {
          const box = child.getBoundingClientRect()
          return { left: Math.round(box.left), right: Math.round(box.right) }
        })
      }))
      console.log(
        `AGENT-ROW ${test.info().project.name}, ${width}x${height}, text ${scale}: edge ${Math.round(read.edge)}, controls ${JSON.stringify(read.controls)}`
      )
      expect(read.scrolls, 'the controls are wider than the row').toBe(true)
      expect(read.scrolled, 'the row is at its start').toBe(0)
      // At least 12 px of the control in sight and 12 px of it out of sight, either side of the edge.
      const cut = read.controls.filter((box) => box.left <= read.edge - 12 && box.right >= read.edge + 12)
      expect(cut, 'the controls the row’s edge cuts part way').toHaveLength(1)
    })
  }

  // At the larger text on 320×720 the session is in its low-room state: the row of agent controls is the
  // first part of the foot to go, before any control of the composer, and it is not in the page.
  test('the row of agent controls is not drawn at 320×720 with text at 200%, the low-room state', async ({ page }) => {
    await withTextSize(page, '200%')
    await page.setViewportSize({ width: 320, height: 720 })
    await page.goto(`/harness.html?surface=ios&session=${SESSION_MAIN}`)
    await page.getByRole('tab', { name: 'Terminal' }).click()
    await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
    await takeControl(page)
    // The row leaves IN the low-room state, so the case says first that the session is in it: the session's own measure
    // (its room in lines of the composer field's text), not the size.
    await expect(page.locator('.m-session'), 'the session is in its low-room state').toHaveAttribute('data-low-room', '')
    await expect(page.getByRole('group', { name: 'Terminal shortcuts' })).toHaveCount(0)
  })

  // The terminal's room comes first. While a software keyboard stands the row of agent starts is not
  // drawn (it is not in the page at all), on every phone: a person who types has the keyboard. It is
  // back when the keyboard goes.
  for (const phone of PHONES) {
    test(`the row of agent starts gives way to the terminal with a keyboard up at ${phone.width}×${phone.height}`, async ({
      page
    }) => {
      await page.setViewportSize({ width: phone.width, height: phone.height })
      await page.goto(`/harness.html?surface=ios&session=${SESSION_MAIN}`)
      await page.getByRole('tab', { name: 'Terminal' }).click()
      await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
      await takeControl(page)
      const row = page.getByRole('group', { name: 'Terminal shortcuts' })
      await expect(row).toBeVisible()
      await expectRoom(page, phone.rows, 'with the keyboard down and the row standing')
      await page.getByLabel('Type to the program').focus()
      await keyboard(page, phone.keyboard)
      await expect(page.locator('.ms-thin-line:visible')).toHaveCount(1)
      await expectRoom(page, phone.typing.ios, 'with the keyboard up')
      await expect(row).toHaveCount(0)
      await keyboard(page, 0)
      await expect(row).toBeVisible()
      await expectRoom(page, phone.rows, 'with the keyboard down again and the row back')
      // The row's coming and going sent the host no launch request.
      expect(await page.evaluate(() => window.krTestHost?.launches.length)).toBe(0)
    })
  }

  // With no keyboard a window that is a phone's made short weighs the terminal's room against the row of
  // agent starts, and the answer is one for one layout, whether the row is drawn or not. At 480 by 520
  // the row is there or it is not, and the same on twenty readings in a row, with no coming and going
  // between them.
  test('the row of agent starts is there on every one of twenty readings or on none, in a window 480 wide and 520 high with no keyboard', async ({
    page
  }) => {
    await page.setViewportSize({ width: 480, height: 520 })
    await page.goto(`/harness.html?surface=ios&session=${SESSION_MAIN}`)
    // The conversation is the first view of every session: the person presses the Terminal tab, as in every other
    // case of this group.
    await page.getByRole('tab', { name: 'Terminal' }).click()
    await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
    await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
    await takeControl(page)
    // The page has told the host the grid its surface shows: its layout has come to rest.
    await expectRoom(page, 1, 'with no keyboard in a short window')
    const read = await page.evaluate(async () => {
      const there = (): boolean => document.querySelector('[data-testid="launch-chips"]') !== null
      const frames = (): Promise<void> =>
        new Promise<void>((resolve) => {
          requestAnimationFrame(() => {
            requestAnimationFrame(() => {
              resolve()
            })
          })
        })
      let comings = 0
      const watching = new MutationObserver((records) => {
        for (const record of records) {
          for (const node of [...record.addedNodes, ...record.removedNodes]) {
            if (node instanceof HTMLElement && node.matches('[data-testid="launch-chips"]')) comings += 1
          }
        }
      })
      watching.observe(document.body, { childList: true, subtree: true })
      const seen: boolean[] = []
      for (let reading = 0; reading < 20; reading += 1) {
        await frames()
        seen.push(there())
        await new Promise<void>((resolve) => {
          setTimeout(resolve, 25)
        })
      }
      watching.disconnect()
      return { seen, comings }
    })
    expect(read.comings, 'the row came or went between the readings').toBe(0)
    expect(new Set(read.seen).size, `the row's presence on twenty readings: ${read.seen.join(' ')}`).toBe(1)
  })

  // A person's own larger text size: every size given in rem grows with it. The field still shows
  // its whole line at no less than the platform's target, it and its focus ring are whole in view,
  // nothing runs past the screen's edge, and the terminal keeps its four rows of its own, larger,
  // type.
  for (const surface of ['ios', 'android'] as const) {
    for (const phone of PHONES) {
      for (const scale of ['150%', '200%']) {
        test(`keeps the field whole and room for the terminal on ${surface} at ${phone.width}×${phone.height} with text at ${scale}`, async ({
          page
        }) => {
          await withTextSize(page, scale)
          await page.setViewportSize({ width: phone.width, height: phone.height })
          await page.goto(`/harness.html?surface=${surface}&session=${SESSION_MAIN}`)
          await expectTextSizeFromLoad(page, scale)
          await page.getByRole('tab', { name: 'Chat' }).click()
          // The field stands on the conversation; the terminal view has none.
          const field = page.getByLabel('Message this session')
          await field.fill('ls -la')
          const fits = await field.evaluate((element) => ({
            clipped: element.scrollHeight - element.clientHeight,
            height: element.getBoundingClientRect().height
          }))
          expect(fits.clipped, 'the field shows its whole line').toBeLessThanOrEqual(1)
          expect(fits.height).toBeGreaterThanOrEqual(surface === 'ios' ? 44 : 48)
          // Whole to the pixel: WebKit can leave a scrolled box's last fraction of a pixel out.
          expect(await hiddenPart(field), 'the field is whole in view').toBeLessThanOrEqual(1)
          expect(await ringHidden(field), 'the focus ring is whole in view').toBeLessThanOrEqual(1)
          // On each view of the session, the conversation and then the terminal.
          for (const view of ['Chat', 'Terminal'] as const) {
            if (view === 'Terminal') {
              await page.getByRole('tab', { name: 'Terminal' }).click()
              await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
            }
            expect(await pastTheEdge(page, UNDER_THE_TERMINAL), `${view}: what runs past the screen's edge`).toEqual([])
            // Nor past the session's own box, whatever the fonts measure: with larger text the view
            // switch gives each choice a line of its own, and no row widens the session's column.
            expect(
              await pastTheEdge(
                page,
                '.m-session > *, .m-session .segmented, .m-composer button, .m-composer textarea, .ms-thin',
                '.m-session'
              ),
              `${view}: what reaches past the session's box`
            ).toEqual([])
          }
          await expectRoom(page, FLOOR, `text at ${scale}`)
        })
      }
    }
  }

  /**
   * What the terminal view's group holds while sending is held back, and the state requires: the reason, and the way
   * past it where the page offers one. A part with no box fails the case.
   */
  function heldParts(page: Page): GroupPart[] {
    return [
      [
        'the reason sending is held back',
        page.locator('.m-session > .ms-above .m-hint').filter({ hasText: 'no confirmed outcome yet' }).filter({ visible: true }),
        'fact'
      ],
      ['the way past the reason', page.getByRole('button', { name: 'I checked; send anyway' }), 'control']
    ]
  }

  /** The most wheel turns a person is given to bring a control under a finger. */
  const WHEEL_TURNS = 40

  /**
   * Brings `control` under a finger as a person does: by the wheel, a turn at a time, over a place on the box that
   * scrolls around it where no other scroller would take the turn, and by no turn at all where the control already
   * stands whole in view with a hit test at the centre of its box finding it. A scroll that a script sets
   * (`scrollIntoView`, a `scrollTop` set from the page) reaches what no finger can. With `toEnd` the turns go on to
   * the end of the box, as a person scrolls to the foot of a page. It ends with the control whole in view and found
   * at its centre, or fails and names what stands over it, or what had no way to be scrolled.
   */
  async function reachWithWheel(page: Page, control: Locator, name: string, toEnd = false): Promise<void> {
    const look = () =>
      control.evaluate((node, carryOn) => {
        type Edges = { top: number; bottom: number; left: number; right: number }
        const box = node.getBoundingClientRect()
        const hit = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2)
        const found = hit !== null && node.contains(hit)
        const at = hit === null ? 'nothing' : `${hit.tagName.toLowerCase()}.${hit.className.toString()}`
        const cut = (edges: Edges, around: Element): Edges => {
          const clip = around.getBoundingClientRect()
          return {
            top: Math.max(edges.top, clip.top),
            bottom: Math.min(edges.bottom, clip.bottom),
            left: Math.max(edges.left, clip.left),
            right: Math.min(edges.right, clip.right)
          }
        }
        const clips = (element: Element): boolean => {
          const style = getComputedStyle(element)
          return style.overflowY !== 'visible' || style.overflowX !== 'visible'
        }
        // Whether a wheel turn over `element` moves it toward the end (`down`) or the start.
        const moves = (element: Element, down: boolean): boolean => {
          const style = getComputedStyle(element)
          if (style.overflowY !== 'auto' && style.overflowY !== 'scroll') return false
          return down ? element.scrollTop + element.clientHeight < element.scrollHeight - 1 : element.scrollTop > 1
        }
        const whole: Edges = { top: 0, bottom: window.innerHeight, left: 0, right: window.innerWidth }
        // What a person sees of the control: the window, cut by each box around it that clips.
        let seen = whole
        const around: HTMLElement[] = []
        for (let up = node.parentElement; up !== null; up = up.parentElement) {
          if (!clips(up)) continue
          seen = cut(seen, up)
          around.push(up)
        }
        const below = Math.max(0, box.bottom - seen.bottom)
        const above = Math.max(0, seen.top - box.top)
        const toward: 'down' | 'up' | 'none' = below > 1 ? 'down' : above > 1 ? 'up' : carryOn ? 'down' : 'none'
        const further = carryOn && around.some((element) => moves(element, true))
        const reached = found && below + above <= 1 && !further
        // A place where a wheel turn scrolls `scroller`: inside what a person sees of it, with nothing between
        // the place and the scroller that would take the turn first.
        const placeOn = (scroller: HTMLElement): { x: number; y: number; step: number } | null => {
          let room = whole
          for (let up: Element | null = scroller; up !== null; up = up.parentElement) {
            if (up === scroller || clips(up)) room = cut(room, up)
          }
          for (const along of [0.5, 0.15, 0.85, 0.3, 0.7]) {
            // Include the page margins beside a pane that spans the content width.
            for (const across of [0.5, 0.15, 0.85, 0.05, 0.95]) {
              const x = room.left + (room.right - room.left) * across
              const y = room.top + (room.bottom - room.top) * along
              const met = document.elementFromPoint(x, y)
              if (met === null || !scroller.contains(met)) continue
              let free = true
              for (let each: Element | null = met; each !== null && each !== scroller; each = each.parentElement) {
                // A pane at its limit can still stop the turn from reaching the page.
                const overscroll = getComputedStyle(each).overscrollBehaviorY
                if (moves(each, toward === 'down') || overscroll === 'contain' || overscroll === 'none') free = false
              }
              if (free) return { x, y, step: Math.max(24, Math.round((room.bottom - room.top) / 3)) }
            }
          }
          return null
        }
        const scroller = toward === 'none' ? undefined : around.find((element) => moves(element, toward === 'down'))
        return {
          reached,
          found,
          at,
          hidden: below + above,
          toward,
          scrolls: scroller === undefined ? null : `${scroller.tagName.toLowerCase()}.${scroller.className}`,
          place: scroller === undefined ? null : placeOn(scroller)
        }
      }, toEnd)
    let read = await look()
    let turns = 0
    while (!read.reached && read.place !== null && turns < WHEEL_TURNS) {
      await page.mouse.move(read.place.x, read.place.y)
      await page.mouse.wheel(0, read.toward === 'up' ? -read.place.step : read.place.step)
      turns += 1
      await atRest(page, control, `${name} after a turn of the wheel`)
      read = await look()
    }
    const why =
      read.toward === 'none'
        ? 'it stands in view, and what stands over its centre cannot be scrolled away'
        : read.scrolls === null
          ? `no box around it scrolls ${read.toward}`
          : read.place === null
            ? `no place on ${read.scrolls} takes a wheel turn`
            : 'the turns ran out'
    expect(
      read.reached,
      `${name}: after ${String(turns)} turns of the wheel a hit test at the centre finds ${read.at}, ${String(Math.round(read.hidden))} px of it is out of view; ${why}`
    ).toBe(true)
  }

  // While an action has no confirmed outcome, sending is held back and a sentence says why. The
  // sentence sits above the field's line, so however long it runs the line keeps the composer's
  // floor: once the page is scrolled to the composer, the field and Send are whole in view, with the
  // sentence and the terminal's four rows above them.
  for (const surface of ['ios', 'android'] as const) {
    for (const [phone, scale] of [
      [PHONES[0], '200%'],
      [PHONES[1], '100%']
    ] as const) {
      test(`keeps the field whole under the reason sending is held back on ${surface} at ${phone.width}×${phone.height} with text at ${scale}`, async ({
        page
      }) => {
        await withUnconfirmedAction(page, SESSION_MAIN)
        await withTextSize(page, scale)
        await page.setViewportSize({ width: phone.width, height: phone.height })
        await page.goto(`/harness.html?surface=${surface}&session=${SESSION_MAIN}`)
        await page.getByRole('tab', { name: 'Chat' }).click()
        const field = page.getByLabel('Message this session')
        const send = page.getByRole('button', { name: 'Send', exact: true })
        const reason = page.locator('.m-composer .m-hint', { hasText: 'no confirmed outcome yet' })
        // With the field empty and a turn running, Stop takes Send's place: a word brings Send back.
        await field.fill('keep going')
        await expect(send).toBeDisabled()
        await expect(field).toHaveAttribute('aria-describedby', (await reason.getAttribute('id')) ?? 'no reason')
        await expect(page.locator('.m-stream .m-own-bubble > .visually-hidden').first()).toHaveText('You:')
        await expect(page.locator('.m-stream .m-node[data-row="message"] > .visually-hidden').first()).toHaveText('Agent:')
        await atRest(page, field, 'the filled field')
        // Only the conversation can scroll through its messages. The page ends with the composer and its bottom padding.
        const extra = await page.locator('.m-main').evaluate((main) => {
          const foot = main.querySelector('.m-session > .m-composer')
          if (foot === null) throw new Error('the session has no composer')
          const bottom = foot.getBoundingClientRect().bottom - main.getBoundingClientRect().top + main.scrollTop
          return main.scrollHeight - bottom - parseFloat(getComputedStyle(main).paddingBottom)
        })
        expect(extra, 'the page ends at the composer').toBeLessThanOrEqual(1)
        await reachWithWheel(page, field, 'the field')
        await reachWithWheel(page, send, 'Send')
        // Down to the composer, as a person scrolls: the wheel over the page, to its foot; the composer's own scroll
        // stays where it starts.
        await reachWithWheel(page, field, 'the field', true)
        await reachWithWheel(page, send, 'Send', true)
        expect(await hiddenPart(field), 'the field is whole in view').toBeLessThanOrEqual(1)
        expect(await hiddenPart(send), 'Send is whole in view').toBeLessThanOrEqual(1)
        const reasonBox = await reason.boundingBox()
        const fieldBox = await field.boundingBox()
        // Where the window is short the reasons stand in a box above the field's line with a bound of its own, which
        // scrolls inside itself: the reason's own box then runs on past the box's lower edge, out of sight, and what a
        // person sees of it ends where the box ends. The box has no box of its own where the composer is whole.
        const reasonsBox = await page.locator('.m-composer .ms-compose-above').boundingBox()
        const reasonEnd = (reasonBox?.y ?? Infinity) + (reasonBox?.height ?? 0)
        const reasonSeenEnd = Math.min(reasonEnd, reasonsBox === null ? Infinity : reasonsBox.y + reasonsBox.height)
        expect(
          reasonSeenEnd,
          `the reason, as the box that holds it shows it, ends above the field (its own box ends at ${reasonEnd.toFixed(1)}, the reasons box at ${reasonsBox === null ? 'no box' : (reasonsBox.y + reasonsBox.height).toFixed(1)})`
        ).toBeLessThanOrEqual((fieldBox?.y ?? -Infinity) + 0.5)
        await field.focus()
        expect(await ringHidden(field), 'the focus ring is whole in view').toBeLessThanOrEqual(1)
        // The terminal keeps its rows on its own view.
        await page.getByRole('tab', { name: 'Terminal' }).click()
        await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
        // The order of giving way: the terminal's rows go down to one BEFORE the group above the field's line gives way
        // (the group is given what it holds first, and the rows share what is left). So the rows that the room holds are
        // asked, up to the floor's, where the floors of the parts fit it (the one row beside the switch row, the status
        // line at one line, the group at its floor, the foot as drawn, the air), less what the group holds beyond its
        // floor; where they cannot, the order is asked and no row is. Both branches assert, and the message of each
        // carries the figures.
        const sums = await roomSums(page)
        const drawn = await shownAndTold(page)
        const spare = sums.room - sums.floors - (sums.groupHolds - sums.groupFloor)
        const holds = !sums.fits ? 0 : drawn === null ? 1 : Math.max(1, Math.min(FLOOR, 1 + Math.floor((spare + 0.5) / drawn.pitch)))
        await expectGivingWay(page, sums, `sending held back, text at ${scale}`)
        await expectBodyFound(page, sums, `sending held back, text at ${scale}`)
        if (holds > 0) await expectRoom(page, holds, `sending held back, text at ${scale}`)
        await still(page, `blocked-13.19-${surface}-${phone.width}x${phone.height}-${scale.replace('%', '')}`)
        // The reasons stand in the group above the field's line, which is the one scroll: it has no bound of its own
        // inside it. The way past them is reached by that one scroll, and the group rests at its start before it.
        const box = await page.locator('.m-session > .ms-above').evaluate((node) => ({
          shown: node.clientHeight,
          held: node.scrollHeight,
          at: node.scrollTop
        }))
        console.log(
          `REASONS-BOX ${test.info().project.name}, ${surface}, ${String(phone.width)}x${String(phone.height)}, text at ${scale}: the group shows ${String(box.shown)} px of ${String(box.held)} px, at ${String(box.at)}`
        )
        await expectGroupAccess(page, `sending held back, text at ${scale}`, heldParts(page))
        // In that same state the field's line and the key row stand whole in the window, and neither lies under the other.
        const foot = await page.evaluate(() => {
          const named = [
            ['the field line', '.ms-composer-line'],
            ['the key row', '.ms-keyrow']
          ] as const
          const drawn = named.flatMap(([part, selector]) => {
            const node = document.querySelector<HTMLElement>(selector)
            return node === null || getComputedStyle(node).display === 'none'
              ? []
              : [{ part, box: node.getBoundingClientRect() }]
          })
          const [line, keys] = drawn
          const across = line && keys ? Math.min(line.box.right, keys.box.right) - Math.max(line.box.left, keys.box.left) : 0
          const down = line && keys ? Math.min(line.box.bottom, keys.box.bottom) - Math.max(line.box.top, keys.box.top) : 0
          return { seen: drawn.map((one) => one.part), over: across > 1 && down > 1 }
        })
        expect(foot.seen, 'the parts of the foot that are drawn').toEqual(['the field line', 'the key row'])
        expect(foot.over, 'the field line and the key row do not lie over each other').toBe(false)
        for (const [part, selector] of [
          ['the field line', '.ms-composer-line'],
          ['the key row', '.ms-keyrow']
        ] as const) {
          expect(await hiddenPart(page.locator(selector).first()), `${part} is whole in view`).toBeLessThanOrEqual(1)
        }
      })
    }
  }

  // On a tall window room is not short, so the group above the field's line does not cut the way past: at 390 by 844 at
  // the ordinary text size a reason and 'I checked; send anyway' stand whole in the group with no scroll of it.
  for (const surface of ['ios', 'android'] as const) {
    test(`shows a reason and the way past it whole with no scroll at 390×844 with text at 100% on ${surface}`, async ({
      page
    }) => {
      await withUnconfirmedAction(page, SESSION_MAIN)
      await withTextSize(page, '100%')
      await page.setViewportSize({ width: 390, height: 844 })
      await page.goto(`/harness.html?surface=${surface}&session=${SESSION_MAIN}`)
      await page.getByRole('tab', { name: 'Terminal' }).click()
      await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
      const release = page.getByRole('button', { name: 'I checked; send anyway' })
      await expect(release).toBeVisible()
      expect(await hiddenPart(release), 'the way past the reason is whole in view with no scroll of the group').toBeLessThanOrEqual(1)
      const box = await page.locator('.m-session > .ms-above').evaluate((node) => ({
        shown: node.clientHeight,
        held: node.scrollHeight,
        scrolled: node.scrollTop
      }))
      console.log(
        `REASONS-BOX ${test.info().project.name}, ${surface}, 390x844, text at 100%: the group shows ${String(box.shown)} px of ${String(box.held)} px`
      )
      expect(box.held - box.shown, 'the group shows all that it holds').toBeLessThanOrEqual(1)
      expect(box.scrolled, 'nothing has scrolled the group').toBe(0)
      await expectGroupAccess(page, 'sending held back, text at 100% at 390×844', heldParts(page))
    })
  }

  // The parts of the session give way in an order: the terminal's rows down to one, then the group above the field's line
  // down to one target, then the body's floor. The field's line and the key row keep the height of their content and lie
  // whole inside the foot and the window; the status line and the state line stand in the group, which is one scroll that a
  // finger can take, and what it holds is reached by that scroll. Both without an action held back and with one (the
  // reasons and the way past them then stand in the group), and without and with a file on the draft.
  for (const surface of ['ios', 'android'] as const) {
    for (const [held, withFile] of [
      [false, false],
      [true, false],
      [false, true],
      [true, true]
    ] as const) {
      test(`keeps the field's line, the key row and the state line whole and apart at 320×568 with the largest text on ${surface}${held ? ', sending held back' : ''}${withFile ? ', with a file on the draft' : ''}`, async ({
        page
      }) => {
        if (held) await withUnconfirmedAction(page, SESSION_MAIN)
        await withTextSize(page, '312%')
        await page.setViewportSize({ width: 320, height: 568 })
        await page.goto(`/harness.html?surface=${surface}&session=${SESSION_MAIN}`)
        // The draft is one with the conversation's: the file goes on it there, and the terminal view's short form
        // shows no card of it.
        if (withFile) await putFileOnDraft(page)
        await page.getByRole('tab', { name: 'Terminal' }).click()
        await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
        await takeControl(page)
        // The status line and the state line stand in the group above the field's line, which scrolls: what a person sees of
        // each is its box cut by the group's, and a part that is scrolled out of the window lies over nothing. The field's
        // line and the key row stand in the foot, which does not scroll: each lies whole inside it.
        const parts = await page.evaluate(() => {
          const foot = document.querySelector('.m-composer')?.getBoundingClientRect()
          const group = document.querySelector<HTMLElement>('.m-session > .ms-above')
          const groupBox =
            group !== null && getComputedStyle(group).position !== 'absolute' && group.getClientRects().length > 0
              ? group.getBoundingClientRect()
              : null
          const clipsToGroup = group !== null && getComputedStyle(group).overflowY !== 'visible'
          const named = [
            ['the status line', '.ms-thin', 'group'],
            ['the field line', '.ms-composer-line', 'foot'],
            ['the state line', '.ms-state', 'group'],
            ['the key row', '.ms-keyrow', 'foot']
          ] as const
          const drawn = named.flatMap(([name, selector, home]) => {
            const node = document.querySelector<HTMLElement>(selector)
            if (node === null || getComputedStyle(node).display === 'none' || node.getClientRects().length === 0) return []
            const whole = node.getBoundingClientRect()
            // What a person sees: a part of the group is cut by the group's box where the group scrolls.
            const seen =
              home === 'group' && groupBox !== null && clipsToGroup
                ? {
                    top: Math.max(whole.top, groupBox.top),
                    bottom: Math.min(whole.bottom, groupBox.bottom),
                    left: Math.max(whole.left, groupBox.left),
                    right: Math.min(whole.right, groupBox.right)
                  }
                : { top: whole.top, bottom: whole.bottom, left: whole.left, right: whole.right }
            return [{ name, home, whole, seen, height: whole.height, content: node.scrollHeight }]
          })
          const problems: string[] = []
          if (foot === undefined) problems.push('there is no foot')
          for (const [at, one] of drawn.entries()) {
            if (one.home === 'foot') {
              if (foot !== undefined && (one.whole.top < foot.top - 1 || one.whole.bottom > foot.bottom + 1)) {
                problems.push(`${one.name} lies outside the foot`)
              }
              if (one.height + 1 < one.content) problems.push(`${one.name} is ${String(one.height)} px tall for content of ${String(one.content)} px`)
            }
            if (one.seen.bottom > window.innerHeight + 1) problems.push(`${one.name} lies below the window`)
            for (const other of drawn.slice(at + 1)) {
              const across = Math.min(one.seen.right, other.seen.right) - Math.max(one.seen.left, other.seen.left)
              const down = Math.min(one.seen.bottom, other.seen.bottom) - Math.max(one.seen.top, other.seen.top)
              if (across > 1 && down > 1) problems.push(`${one.name} lies over ${other.name}`)
            }
          }
          return { seen: drawn.map((each) => each.name), problems }
        })
        expect(parts.seen, 'the parts of the foot that are drawn').toEqual(
          expect.arrayContaining(['the field line', 'the key row'])
        )
        expect(parts.problems, 'where a part of the foot lies over another, out of the foot or short of its content').toEqual([])
        // The terminal shows one row or more, with an action held back or not: a row counts only inside the frame and
        // inside what the body shows of it. The rows it keeps are printed with the margin. That is asked where the
        // floors of the parts (the switch row and one row, the status line at one line, the key row, the field's
        // line with its state, the air) fit the room, which is measured; where they cannot, the foot stays whole and
        // the body is given less than its floor, and the one row is not asked. Both branches assert, and each
        // message carries the figures and says which branch it took.
        const sums = await roomSums(page)
        const said = `text at 312% at 320×568 on ${surface}${held ? ', sending held back' : ''}${withFile ? ', with a file on the draft' : ''}`
        await expectGivingWay(page, sums, said)
        // Without a keyboard a finger finds each tab of the switch row and, where the floors fit, the terminal's one row.
        await expectBodyFound(page, sums, said)
        // The group above the field's line is one scroll that a finger can take; its parts are reached by it. While
        // sending is held back the reason and the way past it are required.
        await expectGroupAccess(page, said, held ? heldParts(page) : [])
        if (sums.fits) {
          await expectRoom(page, 1, `text at 312% at 320×568 on ${surface}${held ? ', sending held back' : ''}`)
        }
        await still(page, `foot-13.19-${surface}-320x568-312${held ? '-held' : ''}${withFile ? '-file' : ''}`)
      })
    }
  }

  // KR-REQ-13.12, KR-REQ-13.19: a file on the draft, sending held back and a keyboard up, at 320 by 568 at the
  // largest text. The file's card stands in the composer's whole form, in the group above the field's line, so the short
  // form takes no more of the foot than it did without the file: every control of the foot is whole above the
  // keyboard, a hit test at the centre of each finds it, the room above the field's line is at least one target, and
  // the terminal keeps the row that it is held to. The opener says that the draft holds a file. What the group holds is
  // reached by its one scroll, which a finger can take.
  for (const surface of ['ios', 'android'] as const) {
    for (const typing of ['program', 'composer'] as const) {
      test(`keeps the foot's controls whole and reached with a file on the draft, sending held back and the keyboard up for the ${typing} on ${surface}`, async ({
        page
      }) => {
        const covered = 260
        await withUnconfirmedAction(page, SESSION_MAIN)
        await withTextSize(page, '312%')
        await page.setViewportSize({ width: 320, height: 568 })
        await page.goto(`/harness.html?surface=${surface}&session=${SESSION_MAIN}`)
        await putFileOnDraft(page)
        await page.getByRole('tab', { name: 'Terminal' }).click()
        await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
        await takeControl(page)
        await expect(page.getByTestId('draft-attachments'), 'the short form holds no card').toHaveCount(0)
        await expect(page.getByTestId('composer-form'), 'the opener counts the file').toHaveAttribute('data-files', '1')
        await page.getByLabel(typing === 'program' ? 'Type to the program' : 'Message this session').focus()
        await keyboard(page, covered)
        await expect(page.locator('.m-session')).toHaveAttribute('data-typing', typing)
        const controls: Array<readonly [string, Locator]> = [
          ['the Chat tab', page.getByRole('tab', { name: 'Chat' })],
          ...(typing === 'program'
            ? ([
                ['the key row', page.getByRole('group', { name: 'Terminal keys' })],
                ['the control that opens the tray', page.getByRole('button', { name: 'More keys and options' })],
                ['the switch that takes control', page.getByRole('switch', { name: 'Take control' })]
              ] as const)
            : ([
                ['the field', page.getByLabel('Message this session')],
                ['the opener of the whole form', page.getByTestId('composer-form')],
                ['the attach control', page.getByRole('button', { name: 'Attach a photo or file' })],
                ['Send', page.getByRole('button', { name: 'Send', exact: true })]
              ] as const))
        ]
        // The file's passing message ("is uploaded and kept with this draft", a card of its own over the top of the
        // session) stands for its time and lies over the Chat tab and over the group's link while it stands: a hit test
        // at either finds the card. The giving-way check waits for it only where the floors cannot fit, so every read
        // below, the sums, the hit tests and the group's reach, is made once no passing message stands.
        await expect(page.locator('.toast'), 'no passing message stands over the session').toHaveCount(0, { timeout: 20_000 })
        // At 320 by 568 with the largest text and a keyboard of 260 the room above the keyboard is the short one (195 px
        // for the program's field, against floors of about 279 px before the air was trimmed): the branch is the one
        // the measured sum names. Where the floors fit, every control, the Chat tab
        // with them, is whole in view with no scroll and the terminal keeps one row. Where they cannot, the foot's
        // controls are whole above the keyboard, the body is given less than its floor, and the Chat tab is reached
        // by one scroll of the session or by closing the keyboard (which the order's check does, and then the
        // keyboard's edge is the window's foot).
        const sums = await roomSums(page)
        const { keyboardClosed } = await expectGivingWay(
          page,
          sums,
          `a file on the draft, sending held back, the keyboard up for the ${typing}, text at 312% on ${surface}`
        )
        await expectWholeAndFound(sums.fits ? controls : controls.slice(1), keyboardClosed ? 568 : 568 - covered)
        // While the program's field has the keyboard the group holds the status row alone; while the composer has it the
        // reason and the way past it stand in the group, and they are required.
        await expectGroupAccess(
          page,
          `a file on the draft, sending held back, the keyboard up for the ${typing}, text at 312% on ${surface}`,
          typing === 'composer' ? heldParts(page) : []
        )
        if (sums.fits) {
          await expectRoom(page, 1, `a file on the draft, sending held back, the keyboard up, text at 312% on ${surface}`)
        }
        await still(page, `foot-13.19-${surface}-320x568-312-held-file-${typing}`)
      })
    }
  }

  // KR-REQ-13.19: the keyboard up for the program's field at 320 by 720 with the text at 200 per cent. The foot is the
  // status line and the keys; the helper prints its rows and the body's figures (the row that holds the view's control
  // and what shows of the terminal's one row), and the foot's controls are whole above the keyboard.
  for (const surface of ['ios', 'android'] as const) {
    test(`keeps the foot whole with the keyboard up for the program at 200 per cent on ${surface}`, async ({ page }) => {
      const covered = 260
      await withTextSize(page, '200%')
      await page.setViewportSize({ width: 320, height: 720 })
      await page.goto(`/harness.html?surface=${surface}&session=${SESSION_MAIN}`)
      await page.getByRole('tab', { name: 'Terminal' }).click()
      await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
      await takeControl(page)
      await page.getByLabel('Type to the program').focus()
      await keyboard(page, covered)
      await expect(page.locator('.m-session')).toHaveAttribute('data-typing', 'program')
      const sums = await roomSums(page)
      await expectGivingWay(page, sums, `the keyboard up for the program, text at 200% on ${surface}`)
    })
  }

  // KR-REQ-13.19: the conversation view's foot, printed and not asserted. At 320 by 568 and by 720, at 200 per cent and at
  // the largest text, with sending held back and held back with a file on the draft, without a keyboard and with one:
  // the foot's rows, the reasons box's height against the height of its own control, and the room, for the decision
  // of how the conversation's composer gives way. It asserts only that the page is there to be read.
  for (const surface of ['ios', 'android'] as const) {
    for (const height of [568, 720] as const) {
      for (const scale of ['200%', '312%'] as const) {
        for (const withFile of [false, true] as const) {
          test(`prints the conversation's foot at 320×${String(height)} with text at ${scale}, sending held back${withFile ? ', with a file on the draft' : ''}, on ${surface}`, async ({
            page
          }) => {
            await withUnconfirmedAction(page, SESSION_MAIN)
            await withTextSize(page, scale)
            await page.setViewportSize({ width: 320, height })
            await page.goto(`/harness.html?surface=${surface}&session=${SESSION_MAIN}`)
            if (withFile) await putFileOnDraft(page)
            else await page.getByRole('tab', { name: 'Chat' }).click()
            const field = page.getByLabel('Message this session')
            await field.fill('keep going')
            await expect(page.locator('.m-composer .m-hint', { hasText: 'no confirmed outcome yet' })).toBeVisible()
            const said = `the conversation, sending held back${withFile ? ', with a file on the draft' : ''}, text at ${scale} on ${surface}`
            /** The reasons box's height against the height of its own control, in words. */
            const printReasons = async (state: string): Promise<void> => {
              const read = await page.evaluate(() => {
                const above = document.querySelector<HTMLElement>('.m-composer .ms-compose-above')
                const release = Array.from(document.querySelectorAll<HTMLElement>('.m-composer button')).find((button) =>
                  (button.textContent ?? '').includes('I checked; send anyway')
                )
                if (above === null) return 'the reasons box is not in the page'
                const inside = above.getBoundingClientRect()
                const style = getComputedStyle(above)
                const control = release?.getBoundingClientRect()
                const shown =
                  control === undefined ? 0 : Math.max(0, Math.min(control.bottom, inside.bottom) - Math.max(control.top, inside.top))
                return (
                  `the reasons box is ${inside.height.toFixed(1)} px tall, shows ${String(above.clientHeight)} of ${String(above.scrollHeight)} px, ` +
                  `scrolled to ${String(above.scrollTop)}, bound ${style.maxBlockSize}, overflow-y ${style.overflowY}; ` +
                  `its control is ${control === undefined ? 'not drawn' : `${control.height.toFixed(1)} px tall, ${shown.toFixed(1)} px of it inside the box`}`
                )
              })
              console.log(`REASONS-BOX-CONVERSATION 320x${String(height)}, ${said}, ${state}: ${read}`)
            }
            printRoom(page, await roomSums(page), `${said}, no keyboard`)
            await printReasons('no keyboard')
            await field.focus()
            await keyboard(page, 260)
            printRoom(page, await roomSums(page), `${said}, keyboard 260`)
            await printReasons('keyboard 260')
          })
        }
      }
    }
  }

  for (const theme of ['light', 'dark'] as const) {
    for (const phone of PHONES) {
      test(`the terminal and its bar at ${phone.width}×${phone.height}, ${theme}`, async ({ page }) => {
        await inTheme(page, theme)
        await page.setViewportSize({ width: phone.width, height: phone.height })
        await page.goto(`/harness.html?surface=ios&session=${SESSION_MAIN}`)
        await page.getByRole('tab', { name: 'Terminal' }).click()
        await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
        await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
        const size = `${phone.width}x${phone.height}`
        // A view opens in view mode.
        await expectRoom(page, phone.rows, 'view mode')
        await still(page, `terminal-room-13.19-phone-${size}-view-${theme}`)
        const more = page.getByRole('button', { name: 'More keys and options' })
        await more.click()
        await expect(more).toHaveAttribute('aria-expanded', 'true')
        await still(page, `terminal-room-13.19-phone-${size}-view-more-${theme}`)
        await more.click()
        await expect(more).toHaveAttribute('aria-expanded', 'false')
        await takeControl(page)
        await expectRoom(page, phone.rows, 'control mode')
        await still(page, `terminal-room-13.19-phone-${size}-control-${theme}`)
        await page.getByLabel('Type to the program').focus()
        await keyboard(page, phone.keyboard)
        await expectRoom(page, phone.typing.ios, 'the keyboard up')
        await still(page, `terminal-room-13.19-phone-${size}-keyboard-${theme}`)
      })
    }
  }
})

/** A phone's screen and a person's own text size. */
interface Seen {
  readonly width: number
  readonly height: number
  readonly scale: string
}

/** Opens the phone's harness on `surface` at `seen`, at `address`'s place. */
async function onPhone(page: Page, surface: 'ios' | 'android', seen: Seen, address = ''): Promise<void> {
  await withTextSize(page, seen.scale)
  await page.setViewportSize({ width: seen.width, height: seen.height })
  await page.goto(`/harness.html?surface=${surface}${address}`)
}

// KR-REQ-13.19: the tab bar names each destination whole at a person's own text size. It is one row
// at every size (its labels stop growing at a cap, and the content above it takes the larger text),
// and no label runs into another or out of its own tab. Each tab stays the platform's target, and the tabs read in their order.
// KR-REQ-13.09: the phone's destinations are Needs you, Sessions and Computers, in that order.
test.describe("the phone's tab bar", () => {

  /** A box in the page, as the four lines that bound it. */
  interface Rect {
    readonly left: number
    readonly right: number
    readonly top: number
    readonly bottom: number
  }

  /** What the bar holds and where, as it is laid out at the size the page is at now. */
  interface BarLayout {
    /** The room a word keeps from the word beside it: the style's `--gap-2`. */
    readonly gap: number
    /** The room a word keeps from the screen's edges: the style's value for the text size the case set (`edgeRoom`). */
    readonly edge: number
    readonly bar: Rect
    /** Each tab's word, as typeset, and its glyph. */
    readonly tabs: readonly { readonly name: string; readonly word: Rect; readonly glyph: Rect | null }[]
    /** The count, which sits on the first tab, when there is one. */
    readonly badge:
      | (Rect & { readonly holdsDigits: boolean; readonly position: string; readonly tab: number })
      | null
  }

  /**
   * The style's named room at the screen's edge for the text size a case set: the gap below 200 per
   * cent, and the room measured at 200 per cent (the gap on screens wider than 20rem) from there on.
   * The scale is the case's own, as it wrote it ('100%', '200%'), never read back from the page.
   */
  const edgeRoom = (scale: string): string => (parseFloat(scale) >= 200 ? '--tab-edge-room-large-text' : '--tab-edge-room')

  /** Reads where the bar's words, glyphs and count are, with the room at the edge that the case's text size asks. */
  const readBar = (page: Page, scale: string): Promise<BarLayout> =>
    page.evaluate((edgeProperty) => {
      const bar = document.querySelector('.m-tabbar') as HTMLElement
      // The rooms are the style's own, read where the page is: they grow with the text size. The one at
      // the screen's edge is declared on the bar, so it is read from a probe inside the bar.
      const room = (property: string, holder: HTMLElement): number => {
        const probe = document.createElement('div')
        probe.style.paddingLeft = `var(${property})`
        holder.append(probe)
        const size = parseFloat(getComputedStyle(probe).paddingLeft)
        probe.remove()
        return size
      }
      const gap = room('--gap-2', document.body)
      const edge = room(edgeProperty, bar)
      const edges = (box: DOMRect): Rect => ({ left: box.left, right: box.right, top: box.top, bottom: box.bottom })
      const tabs = Array.from(bar.querySelectorAll<HTMLElement>('.m-tab'))
      const badge = bar.querySelector<HTMLElement>('.m-tab-badge')
      return {
        gap,
        edge,
        bar: edges(bar.getBoundingClientRect()),
        tabs: tabs.map((tab) => {
          const label = tab.querySelector('.m-tab-label') as HTMLElement
          const range = document.createRange()
          range.selectNodeContents(label)
          const glyph = tab.querySelector('.m-tab-glyph svg')
          return {
            name: label.textContent ?? '',
            word: edges(range.getBoundingClientRect()),
            glyph: glyph === null ? null : edges(glyph.getBoundingClientRect())
          }
        }),
        badge:
          badge === null
            ? null
            : {
                ...edges(badge.getBoundingClientRect()),
                holdsDigits: badge.scrollWidth <= badge.clientWidth + 0.5 && badge.scrollHeight <= badge.clientHeight + 0.5,
                position: getComputedStyle(badge).position,
                tab: tabs.findIndex((tab) => tab.contains(badge))
              }
      }
    }, edgeRoom(scale))

  /** Whether two boxes share any area, to within half a pixel. */
  const overlap = (a: Rect, b: Rect): boolean =>
    a.left < b.right - 0.5 && b.left < a.right - 0.5 && a.top < b.bottom - 0.5 && b.top < a.bottom - 0.5

  /**
   * What is too close at `width`, in words. A word keeps the style's edge room from the screen's
   * edges and a gap from the word beside it, and a glyph keeps clear of its own word. The count holds its digits, stays inside
   * the bar and the screen, and keeps clear of its own word; where `beside` says it has a place of
   * its own beside the glyph, it is also clear of the glyph and starts where the glyph ends.
   */
  const crowding = (seen: BarLayout, width: number, at: string, beside: boolean): string[] => {
    const problems: string[] = []
    // A bar read as empty, or with the count on another tab, would pass every check below.
    if (seen.tabs.length !== 3) problems.push(`${at}: the bar was read with ${seen.tabs.length} tabs`)
    if (seen.badge?.tab !== 0) problems.push(`${at}: the count is on tab ${(seen.badge?.tab ?? -1) + 1}, not the first`)
    for (const [index, tab] of seen.tabs.entries()) {
      const { word, name, glyph } = tab
      if (word.left < seen.edge - 0.5) problems.push(`${at}: ${name} is ${word.left.toFixed(1)} px from the left edge`)
      if (width - word.right < seen.edge - 0.5) problems.push(`${at}: ${name} is ${(width - word.right).toFixed(1)} px from the right edge`)
      for (const other of seen.tabs.slice(index + 1)) {
        const sameRow = word.top < other.word.bottom - 0.5 && other.word.top < word.bottom - 0.5
        if (!sameRow) continue
        // Whichever starts first is the one on the left; two that start together are as close as can be.
        const [left, right] = word.left <= other.word.left ? [tab, other] : [other, tab]
        if (right.word.left - left.word.right < seen.gap - 0.5) {
          problems.push(`${at}: ${left.name} and ${right.name} are ${(right.word.left - left.word.right).toFixed(1)} px apart`)
        }
      }
      if (glyph !== null && overlap(glyph, word)) problems.push(`${at}: the glyph of ${name} runs into its word`)
      if (seen.badge !== null && seen.badge.tab === index) {
        const count = seen.badge
        if (overlap(count, word)) problems.push(`${at}: the badge runs into the word ${name}`)
        if (beside && glyph !== null) {
          if (overlap(count, glyph)) problems.push(`${at}: the badge is over the glyph`)
          if (count.left < glyph.right - 0.5) problems.push(`${at}: the badge starts ${(glyph.right - count.left).toFixed(1)} px before the glyph ends`)
          if (count.position !== 'static') problems.push(`${at}: the badge is ${count.position}, not in the row beside the glyph`)
        }
      }
    }
    if (seen.badge !== null) {
      const count = seen.badge
      if (!count.holdsDigits) problems.push(`${at}: the badge does not hold its digits`)
      if (count.top < seen.bar.top - 0.5 || count.bottom > seen.bar.bottom + 0.5) problems.push(`${at}: the badge is outside the bar`)
      if (count.left < -0.5 || count.right > width + 0.5) problems.push(`${at}: the badge is outside the screen`)
    }
    return problems
  }

  /** Lets the page lay out and draw twice, so that what a change set going has had its turn. */
  const laidOut = (page: Page): Promise<void> =>
    page.evaluate(
      () =>
        new Promise<void>((done) => {
          requestAnimationFrame(() => {
            requestAnimationFrame(() => {
              done()
            })
          })
        })
    )

  /** The root's text is the scale's size, 16 px at 100%: a sweep at some other size would prove nothing. */
  const expectRootSize = async (page: Page, scale: string): Promise<void> => {
    const root = await page.evaluate(() => parseFloat(getComputedStyle(document.documentElement).fontSize))
    expect(root, `the root's text at ${scale}`).toBeCloseTo((16 * parseFloat(scale)) / 100, 1)
  }

  // The bar is one row at every text size, so a screen and a text size are the whole of a case: the
  // base size, and the largest, on the wide and the narrow screen. The bar's size follows the chrome
  // unit, which stops growing at a text size of 150%, and the labels stop at their cap, so 200% is the
  // largest size here (the places spec at the system's largest, 53 points, is the other end).
  const SEENS: readonly Seen[] = [
    { width: 390, height: 844, scale: '100%' },
    { width: 390, height: 844, scale: '200%' },
    { width: 320, height: 720, scale: '100%' },
    { width: 320, height: 720, scale: '200%' }
  ]

  for (const surface of ['ios', 'android'] as const) {
    for (const seen of SEENS) {
      test(`names every destination whole in one row and none over another on ${surface} at ${seen.width}×${seen.height} with text at ${seen.scale}`, async ({
        page
      }) => {
        await page.addInitScript(() => {
          const padding: string[] = []
          Object.assign(window, { phonePaddingChanges: padding })
          document.addEventListener('transitionrun', (event) => {
            if (event.target instanceof HTMLElement && event.target.matches('.m-main') &&
              event.propertyName.startsWith('padding')) padding.push(event.propertyName)
          }, true)
        })
        await onPhone(page, surface, seen)
        const tabs = page.getByRole('navigation', { name: 'Sections' }).getByRole('button')
        await expect(tabs).toHaveCount(3)
        await expect(page.locator('html')).toHaveAttribute('data-surface', surface)
        await page.evaluate(async () => { await document.fonts.ready })
        // Setting the phone spacing at mount must not start the toast's padding transition.
        const initial = await page.locator('.m-main').evaluate((list) =>
          list.getAnimations().filter((animation) =>
            animation instanceof CSSTransition && animation.transitionProperty.startsWith('padding')
          ).length
        )
        expect(initial).toBe(0)
        const changes = await page.evaluate(() =>
          (window as Window & { phonePaddingChanges?: string[] }).phonePaddingChanges
        )
        expect(changes).toEqual([])
        const placed = await tabs.evaluateAll((buttons) =>
          buttons.map((button) => {
            const label = Array.from(button.children).find(
              (child): child is HTMLElement =>
                child instanceof HTMLElement && !child.matches('.m-tab-glyph, .visually-hidden')
            )
            const tab = button.getBoundingClientRect()
            const text = label?.getBoundingClientRect()
            return {
              name: label?.textContent ?? '',
              tab: { left: tab.left, right: tab.right, top: tab.top, bottom: tab.bottom },
              label: {
                left: text?.left ?? 0,
                right: text?.right ?? 0,
                top: text?.top ?? 0,
                bottom: text?.bottom ?? 0
              },
              cut: label === undefined ? Infinity : label.scrollWidth - label.clientWidth,
              // The word as typeset, which the label's box holds whole or ends in an ellipsis.
              word: (() => {
                if (label === undefined) return Infinity
                const range = document.createRange()
                range.selectNodeContents(label)
                return range.getBoundingClientRect().width
              })()
            }
          })
        )
        expect(placed.map((each) => each.name)).toEqual(['Needs you', 'Sessions', 'Computers'])
        // The bar is one row at every text size: every tab's top is the same, the labels stop growing at
        // the cap (14 px, a little over 1.15 times the 12 px of the default size), and the bar is no taller than a tab.
        expect(new Set(placed.map((each) => Math.round(each.tab.top))).size, 'the tabs share one row').toBe(1)
        const labelSize = await tabs.first().locator('.m-tab-label').evaluate((label) => parseFloat(getComputedStyle(label).fontSize))
        expect(labelSize, 'the labels stop growing at the cap').toBeLessThanOrEqual(14.01)
        const barBox = await page.locator('.m-tabbar').boundingBox()
        for (const each of placed) {
          expect.soft(each.tab.top, `${each.name} lies whole inside the bar (top)`).toBeGreaterThanOrEqual((barBox?.y ?? 0) - 0.5)
          expect
            .soft(each.tab.bottom, `${each.name} lies whole inside the bar (bottom)`)
            .toBeLessThanOrEqual((barBox?.y ?? 0) + (barBox?.height ?? 0) + 0.5)
        }
        // The room a label keeps for its bold form is not read out: a tab is named once.
        for (const [index, each] of placed.entries()) {
          await expect(tabs.nth(index)).toHaveAccessibleName(new RegExp(`^${each.name}(\\s*, \\d+ waiting for you)?$`))
        }
        const target = surface === 'ios' ? 44 : 48
        for (const [index, each] of placed.entries()) {
          expect.soft(each.cut, `${each.name} is whole`).toBeLessThanOrEqual(1)
          expect
            .soft(each.word, `${each.name} shows its whole word`)
            .toBeLessThanOrEqual(each.label.right - each.label.left + 0.05)
          expect.soft(each.tab.left, `${each.name} is inside the screen on the left`).toBeGreaterThanOrEqual(-0.5)
          expect.soft(each.tab.right, `${each.name} is inside the screen on the right`).toBeLessThanOrEqual(seen.width + 0.5)
          expect.soft(each.label.left, `${each.name} starts inside its tab`).toBeGreaterThanOrEqual(each.tab.left - 0.5)
          expect.soft(each.label.right, `${each.name} ends inside its tab`).toBeLessThanOrEqual(each.tab.right + 0.5)
          expect.soft(each.tab.right - each.tab.left, `${each.name}'s width`).toBeGreaterThanOrEqual(target - 0.5)
          expect.soft(each.tab.bottom - each.tab.top, `${each.name}'s height`).toBeGreaterThanOrEqual(target - 0.5)
          expect.soft(each.tab.bottom, `${each.name} is on the screen`).toBeLessThanOrEqual(seen.height + 0.5)
          for (const other of placed.slice(index + 1)) {
            const apart =
              each.label.right <= other.label.left + 0.5 ||
              other.label.right <= each.label.left + 0.5 ||
              each.label.bottom <= other.label.top + 0.5 ||
              other.label.bottom <= each.label.top + 0.5
            expect.soft(apart, `${each.name} and ${other.name} do not overlap`).toBe(true)
          }
          // Each tab follows the one before it: to its right on its row, or on a row below.
          const before = placed[index - 1]
          if (before !== undefined) {
            const sameRow = each.tab.top < before.tab.bottom - 0.5 && before.tab.top < each.tab.bottom - 0.5
            expect
              .soft(sameRow ? each.tab.left >= before.tab.right - 0.5 : each.tab.top >= before.tab.bottom - 0.5, `${each.name} follows ${before.name}`)
              .toBe(true)
          }
        }
        // The bar keeps its tabs where they are, and every label whole, wherever the person is: a label
        // is bolder on the tab the person is on, and which tab that is must not change what the bar holds.
        const shape = async () =>
          page.evaluate(() => {
            const bar = document.querySelector('.m-tabbar') as HTMLElement
            return Array.from(bar.querySelectorAll('.m-tab')).map((tab) => {
              const box = tab.getBoundingClientRect()
              const label = tab.querySelector('.m-tab-label') as HTMLElement
              const word = document.createRange()
              word.selectNodeContents(label)
              return {
                left: box.left,
                top: box.top,
                width: box.width,
                height: box.height,
                cut: label.scrollWidth - label.clientWidth,
                short: word.getBoundingClientRect().width - label.getBoundingClientRect().width
              }
            })
          })
        const resting = await shape()
        for (const [index, name] of ['Needs you', 'Sessions', 'Computers', 'Needs you'].entries()) {
          const at = index % 3
          await tabs.nth(at).click()
          await expect(tabs.nth(at)).toHaveAttribute('aria-current', 'page')
          for (const [place, each] of (await shape()).entries()) {
            expect.soft(each.cut, `on ${name}: tab ${place + 1} is whole`).toBeLessThanOrEqual(1)
            expect.soft(each.short, `on ${name}: tab ${place + 1} shows its whole word`).toBeLessThanOrEqual(0.05)
            for (const key of ['left', 'top', 'width', 'height'] as const) {
              expect.soft(each[key], `on ${name}: tab ${place + 1}'s ${key}`).toBeCloseTo(resting[place]?.[key] ?? -1, 0)
            }
          }
          // Every word keeps clear of the screen's edges and of the word beside it, and the count of
          // its own word.
          const now = await readBar(page, seen.scale)
          expect.soft(crowding(now, seen.width, `${name} chosen`, false), 'where a label or the count is too close').toEqual([])
          // A person at the end of a list stays there when the bar's own width changes by a pixel and
          // back, which lays the bar out again and leaves the page above it alone; then the screen's
          // width changes by a pixel and back. At each step the bar keeps its tabs where they are.
          const holds = async (where: string) => {
            for (const [place, each] of (await shape()).entries()) {
              expect.soft(each.cut, `${where}: tab ${place + 1} is whole`).toBeLessThanOrEqual(1)
              for (const key of ['left', 'top', 'width', 'height'] as const) {
                expect.soft(each[key], `${where}: tab ${place + 1}'s ${key}`).toBeCloseTo(resting[place]?.[key] ?? -1, 0)
              }
            }
          }
          const list = page.locator('.m-main')
          const end = await list.evaluate((element) => {
            element.scrollTop = element.scrollHeight
            return element.scrollTop
          })
          if (seen.scale === '200%' && at === 0) expect.soft(end, 'the list has an end to scroll to').toBeGreaterThan(0)
          await page.evaluate(() => {
            ;(document.querySelector('.m-tabbar') as HTMLElement).style.paddingLeft = '1px'
          })
          await laidOut(page)
          await page.evaluate(() => {
            ;(document.querySelector('.m-tabbar') as HTMLElement).style.removeProperty('padding-left')
          })
          await laidOut(page)
          await holds(`on ${name} after the bar's width changed`)
          expect
            .soft(Math.abs((await list.evaluate((element) => element.scrollTop)) - end), `${name}: the list stays at its end`)
            .toBeLessThanOrEqual(1.5)
          await page.setViewportSize({ width: seen.width + 1, height: seen.height })
          await laidOut(page)
          await page.setViewportSize({ width: seen.width, height: seen.height })
          await laidOut(page)
          await holds(`on ${name} after the screen changed width`)
        }
        // The widest count a badge shows, 99+, stays clear of its own label.
        const badge = page.locator('.m-tab-badge')
        await expect(badge).toBeVisible()
        const clear = await badge.evaluate((element) => {
          element.textContent = '99+'
          const label = element.closest('.m-tab')?.querySelector('.m-tab-label')
          if (!label) return false
          const count = element.getBoundingClientRect()
          const text = label.getBoundingClientRect()
          return (
            count.right <= text.left + 0.5 ||
            text.right <= count.left + 0.5 ||
            count.bottom <= text.top + 0.5 ||
            text.bottom <= count.top + 0.5
          )
        })
        expect.soft(clear, 'the widest badge stays clear of its label').toBe(true)
        await still(
          page,
          `tabs-13.19-${surface}-${seen.width}x${seen.height}-${seen.scale.replace('%', '')}`
        )
      })
    }
  }

  // The label of the tab the person is on is set in bold, and in some faces the bold's letters are
  // spaced much wider than the regular's. The bar keeps the room of the bold word in every tab, so a
  // face with a wide bold neither cuts a label nor moves a tab when the person changes tab.
  const WIDE_BOLD_RULE = ":root .m-tab[aria-current='page'] .m-tab-label, :root .m-tab-label::after { letter-spacing: 0.2em; }"
  for (const surface of ['ios', 'android'] as const) {
    for (const seen of [
      { width: 390, height: 844, scale: '100%' },
      { width: 320, height: 720, scale: '200%' }
    ] as const) {
      test(`keeps every label whole and every tab still in a face with a wide bold on ${surface} at ${seen.width}×${seen.height} with text at ${seen.scale}`, async ({
        page
      }) => {
        await onPhone(page, surface, seen)
        await page.addStyleTag({ content: WIDE_BOLD_RULE })
        const tabs = page.getByRole('navigation', { name: 'Sections' }).getByRole('button')
        await expect(tabs).toHaveCount(3)
        const shape = () =>
          page.evaluate(() =>
            Array.from(document.querySelectorAll<HTMLElement>('.m-tab')).map((tab) => {
              const box = tab.getBoundingClientRect()
              const label = tab.querySelector('.m-tab-label') as HTMLElement
              const word = document.createRange()
              word.selectNodeContents(label)
              return {
                left: box.left,
                top: box.top,
                width: box.width,
                height: box.height,
                right: box.right,
                cut: label.scrollWidth - label.clientWidth,
                short: word.getBoundingClientRect().width - label.getBoundingClientRect().width
              }
            })
          )
        const resting = await shape()
        for (const at of [0, 1, 2, 0]) {
          await tabs.nth(at).click()
          await expect(tabs.nth(at)).toHaveAttribute('aria-current', 'page')
          // The face is in force on the tab the person is on: a rule that did not take would prove nothing.
          const set = await tabs.nth(at).locator('.m-tab-label').evaluate((label) => {
            const style = getComputedStyle(label)
            return { spacing: Number.parseFloat(style.letterSpacing), size: Number.parseFloat(style.fontSize) }
          })
          expect(set.spacing, 'the face is in force').toBeCloseTo(0.2 * set.size, 1)
          // Every word keeps the style's room from the screen's edges and from the word beside it, the
          // current tab's word in its bold included, and the count clear of its own word.
          expect
            .soft(crowding(await readBar(page, seen.scale), seen.width, `tab ${at + 1} chosen, in the wide bold`, false), 'where a label or the count is too close')
            .toEqual([])
          // The smaller room at the edge of the narrowest screen never hides a cut word: each word's box
          // lies whole inside the screen and inside its own tab, and no word runs into the next.
          const boxes = await page.evaluate(() =>
            Array.from(document.querySelectorAll<HTMLElement>('.m-tab')).map((tab) => {
              const label = tab.querySelector('.m-tab-label') as HTMLElement
              const word = document.createRange()
              word.selectNodeContents(label)
              const own = tab.getBoundingClientRect()
              const typeset = word.getBoundingClientRect()
              return { name: label.textContent ?? '', tab: { left: own.left, right: own.right }, word: { left: typeset.left, right: typeset.right } }
            })
          )
          for (const [place, each] of boxes.entries()) {
            expect.soft(each.word.left, `${each.name} starts inside the screen, with tab ${at + 1} current`).toBeGreaterThanOrEqual(-0.5)
            expect.soft(each.word.right, `${each.name} ends inside the screen, with tab ${at + 1} current`).toBeLessThanOrEqual(seen.width + 0.5)
            expect.soft(each.word.left, `${each.name} starts inside its tab, with tab ${at + 1} current`).toBeGreaterThanOrEqual(each.tab.left - 0.5)
            expect.soft(each.word.right, `${each.name} ends inside its tab, with tab ${at + 1} current`).toBeLessThanOrEqual(each.tab.right + 0.5)
            const next = boxes[place + 1]
            if (next !== undefined) {
              expect.soft(next.word.left, `${each.name} does not run into ${next.name}, with tab ${at + 1} current`).toBeGreaterThanOrEqual(each.word.right - 0.5)
            }
          }
          for (const [place, each] of (await shape()).entries()) {
            expect.soft(each.cut, `tab ${place + 1} is whole when tab ${at + 1} is current`).toBeLessThanOrEqual(1)
            expect.soft(each.short, `tab ${place + 1} shows its whole word when tab ${at + 1} is current`).toBeLessThanOrEqual(0.05)
            expect.soft(each.right, `tab ${place + 1} ends inside the screen`).toBeLessThanOrEqual(seen.width + 0.5)
            for (const key of ['left', 'top', 'width', 'height'] as const) {
              expect.soft(each[key], `tab ${place + 1}'s ${key} when tab ${at + 1} is current`).toBeCloseTo(resting[place]?.[key] ?? -1, 0)
            }
          }
        }
      })
    }
  }

  // A face so wide that a word does not fit its tab at the cap: the label ends in an ellipsis inside its
  // own tab and runs into no other tab and out of no edge of the screen, the bar stays one row of
  // tabs that are the platform's target, and each tab is still named whole to a screen reader.
  const WIDEST_RULE = ':root .m-tab-label { letter-spacing: 0.4em; }'
  for (const surface of ['ios', 'android'] as const) {
    test(`ends a label in an ellipsis inside its tab in a face wider than a tab holds on ${surface} at 320×720 with text at 200%`, async ({
      page
    }) => {
      const seen = { width: 320, height: 720, scale: '200%' } as const
      await onPhone(page, surface, seen)
      await page.addStyleTag({ content: WIDEST_RULE })
      const tabs = page.getByRole('navigation', { name: 'Sections' }).getByRole('button')
      await expect(tabs).toHaveCount(3)
      const names = ['Needs you', 'Sessions', 'Computers']
      const target = surface === 'ios' ? 44 : 48
      for (const [index, name] of names.entries()) {
        await expect(tabs.nth(index)).toHaveAccessibleName(new RegExp(`^${name}(\\s*, \\d+ waiting for you)?$`))
      }
      const placed = await tabs.evaluateAll((buttons) =>
        buttons.map((button) => {
          const label = button.querySelector('.m-tab-label') as HTMLElement
          const tab = button.getBoundingClientRect()
          const box = label.getBoundingClientRect()
          return {
            text: label.textContent ?? '',
            tab: { left: tab.left, right: tab.right, top: tab.top, bottom: tab.bottom },
            label: { left: box.left, right: box.right },
            ellipsis: getComputedStyle(label).textOverflow,
            cut: label.scrollWidth - label.clientWidth
          }
        })
      )
      expect(
        placed.some((each) => each.cut > 1),
        'the face is wide enough that a word does not fit its tab'
      ).toBe(true)
      expect(new Set(placed.map((each) => Math.round(each.tab.top))).size, 'the tabs share one row').toBe(1)
      for (const [index, each] of placed.entries()) {
        expect.soft(each.ellipsis, `${each.text} ends in an ellipsis where it does not fit`).toBe('ellipsis')
        expect.soft(each.label.left, `${each.text} starts inside its tab`).toBeGreaterThanOrEqual(each.tab.left - 0.5)
        expect.soft(each.label.right, `${each.text} ends inside its tab`).toBeLessThanOrEqual(each.tab.right + 0.5)
        expect.soft(each.tab.left, `${each.text}'s tab is inside the screen on the left`).toBeGreaterThanOrEqual(-0.5)
        expect.soft(each.tab.right, `${each.text}'s tab is inside the screen on the right`).toBeLessThanOrEqual(seen.width + 0.5)
        expect.soft(each.tab.bottom - each.tab.top, `${each.text}'s height`).toBeGreaterThanOrEqual(target - 0.5)
        expect.soft(each.tab.right - each.tab.left, `${each.text}'s width`).toBeGreaterThanOrEqual(target - 0.5)
        const next = placed[index + 1]
        if (next !== undefined) expect.soft(next.label.left, `${each.text} does not run into ${next.text}`).toBeGreaterThanOrEqual(each.label.right - 0.5)
      }
    })
  }

  for (const surface of ['ios', 'android'] as const) {
    test('keeps phone spacing and keyboard focus with reduced motion on ' + surface, async ({ page }) => {
      await page.emulateMedia({ reducedMotion: 'reduce' })
      await onPhone(page, surface, { width: 320, height: 720, scale: '200%' })
      const nav = page.getByRole('navigation', { name: 'Sections' })
      const needs = nav.getByRole('button', { name: /^Needs you/ })
      await expect(needs).toBeVisible()
      await expect(page.locator('html')).toHaveAttribute('data-surface', surface)
      await expectRootSize(page, '200%')
      const list = page.locator('.m-main')
      await expect(list).toHaveCSS('padding-block-end', '36px')
      const sessions = nav.getByRole('button', { name: /^Sessions/ })
      await sessions.focus()
      await page.keyboard.press('Enter')
      await expect(sessions).toHaveAttribute('aria-current', 'page')
      await expect(needs).not.toHaveAttribute('aria-current', 'page')
      await needs.focus()
      await expect(needs).toBeFocused()
      await page.keyboard.press('Enter')
      await expect(needs).toHaveAttribute('aria-current', 'page')
      await expect(needs).toBeFocused()
      expect(await list.evaluate((element) => element.getAnimations().length)).toBe(0)
    })
  }

  // A label that fills its tab touches the edge of the screen or the word beside it, and a count that
  // is larger than its circle runs over the glyph: neither shows at one width, so every width from a
  // narrow phone to a wide one is looked at. A word keeps clear of the screen's edges and of the word
  // beside it, and the badge holds its digits and stays on its own glyph's corner.
  test('keeps every label and the badge clear at each width and at the largest text, on android', async ({ page }) => {
    const failures: string[] = []
    for (let width = 320; width <= 480; width += 10) {
      await onPhone(page, 'android', { width, height: 844, scale: '200%' })
      await expectRootSize(page, '200%')
      await expect(page.getByRole('navigation', { name: 'Sections' })).toBeVisible()
      // The first tab has a count to show, which is what the badge's checks are about.
      await expect(page.locator('.m-tab-badge')).toBeVisible()
      const seen = await readBar(page, '200%')
      // The count has the glyph's corner, which it is meant to cover.
      failures.push(...crowding(seen, width, `${width} px wide`, false))
    }
    expect(failures, 'where a label or the badge is too close').toEqual([])
  })

  // A short landscape screen has no room for a label under every tab, so each glyph sits beside its
  // label, and its count beside the glyph, in one row. The screens are the short ones a phone turns
  // to (the narrowest and the widest, and a step of 26 px between), at the text sizes a person sets:
  // the count is beside its glyph and clear of its word, and no word touches the edge of the screen or
  // the word beside it. Each text size and height is a case of its own, walking the widths, so that
  // the page loads one case makes fit the time a case has.
  const SHORT_WIDTHS: readonly number[] = Array.from({ length: (932 - 568) / 26 + 1 }, (_, step) => 568 + 26 * step)
  for (const surface of ['ios', 'android'] as const) {
    for (const scale of ['100%', '150%', '200%']) {
      for (const height of [320, 412]) {
        test(`keeps every label, glyph and the badge clear at each width of a ${height} px high landscape screen with text at ${scale}, on ${surface}`, async ({
          page
        }) => {
          const failures: string[] = []
          // Once for the case: each page load below opens at this text size.
          await withTextSize(page, scale)
          for (const width of SHORT_WIDTHS) {
            await page.setViewportSize({ width, height })
            await page.goto(`/harness.html?surface=${surface}`)
            await expectRootSize(page, scale)
            await expect(page.getByRole('navigation', { name: 'Sections' })).toBeVisible()
            await expect(page.locator('.m-tab-badge')).toBeVisible()
            const seen = await readBar(page, scale)
            failures.push(...crowding(seen, width, `${width}×${height} at ${scale}`, true))
          }
          expect(failures, 'where a label, a glyph or the badge is too close').toEqual([])
        })
      }
    }
  }
})

// KR-REQ-13.19: the conversation keeps a height it scrolls within at a person's own text size: at
// least three lines of its own type, whatever the composer under it holds. The last of it can be
// scrolled to, and the field and Send are whole on the screen as it opens, without scrolling the
// page.
test.describe("the phone's conversation", () => {
  const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

  /** The lines of its own type the conversation keeps at the least. */
  const FLOOR = 3

  const SIZES: readonly Seen[] = [
    { width: 320, height: 720, scale: '200%' },
    { width: 320, height: 720, scale: '150%' },
    { width: 390, height: 844, scale: '100%' }
  ]

  for (const surface of ['ios', 'android'] as const) {
    for (const seen of SIZES) {
      test(`keeps a height it scrolls within and the composer on screen on ${surface} at ${seen.width}×${seen.height} with text at ${seen.scale}`, async ({
        page
      }) => {
        await onPhone(page, surface, seen, `&session=${SESSION_MAIN}`)
        await page.getByRole('tab', { name: 'Chat' }).click()
        const stream = page.getByTestId('mobile-conversation')
        // The main session's agent has said five things so far.
        await expect(stream.locator('.m-node')).toHaveCount(5)
        const pane = page.locator('.m-pane')
        const room = await pane.evaluate((element) => {
          const text = element.querySelector<HTMLElement>('.m-node[data-row="message"] p:last-child')
          return {
            height: element.getBoundingClientRect().height,
            line: text === null ? Infinity : parseFloat(getComputedStyle(text).lineHeight)
          }
        })
        expect(room.height, 'the conversation keeps its lines').toBeGreaterThanOrEqual(FLOOR * room.line - 0.5)
        // The last thing said can be scrolled to: with the conversation at its end, the end of the
        // last node is in view.
        const end = await pane.evaluate((element) => {
          element.scrollTop = element.scrollHeight
          const last = Array.from(element.querySelectorAll<HTMLElement>('.m-node')).at(-1)
          if (last === undefined) return null
          let top = 0
          let bottom = window.innerHeight
          for (let around = last.parentElement; around !== null; around = around.parentElement) {
            const style = getComputedStyle(around)
            if (style.overflowY === 'visible' && style.overflowX === 'visible') continue
            const clip = around.getBoundingClientRect()
            top = Math.max(top, clip.top)
            bottom = Math.min(bottom, clip.bottom)
          }
          const box = last.getBoundingClientRect()
          return { endShown: box.bottom <= bottom + 1 && box.bottom > top, shown: Math.min(box.bottom, bottom) - Math.max(box.top, top) }
        })
        expect(end?.endShown, 'the end of the last node is in view').toBe(true)
        expect(end?.shown ?? 0, 'some of the last node is in view').toBeGreaterThan(0)
        const field = page.getByLabel('Message this session')
        // As a person first sees it: the field is empty and a turn is running, so Stop holds Send's
        // place. Both are whole in view before anything is typed.
        expect(await hiddenPart(field), 'the empty field is whole in view').toBeLessThanOrEqual(1)
        expect(
          await hiddenPart(page.getByRole('button', { name: 'Stop', exact: true })),
          'Stop, in the slot of the empty field, is whole in view'
        ).toBeLessThanOrEqual(1)
        // A word brings Send back.
        await field.fill('keep going')
        expect(await hiddenPart(field), 'the field is whole in view').toBeLessThanOrEqual(1)
        expect(await hiddenPart(page.getByRole('button', { name: 'Send', exact: true })), 'Send is whole in view').toBeLessThanOrEqual(1)
        await still(page, `conversation-13.19-${surface}-${seen.width}x${seen.height}-${seen.scale.replace('%', '')}`)
      })
    }
  }

  // An empty field is one line high at every text size: its height follows its value, and its hint, which
  // would wrap to several lines at the largest text, is cut at the field's edge.
  for (const surface of ['ios', 'android'] as const) {
    test(`keeps an empty field one line high, whatever its hint, on ${surface} at 320×720 with text at 200%`, async ({
      page
    }) => {
      await onPhone(page, surface, { width: 320, height: 720, scale: '200%' }, `&session=${SESSION_MAIN}`)
      await page.getByRole('tab', { name: 'Chat' }).click()
      const field = page.getByLabel('Message this session')
      await expect(field).toHaveValue('')
      await expect
        .poll(
          () =>
            field.evaluate((node) => {
              const style = getComputedStyle(node)
              const own = ['paddingTop', 'paddingBottom', 'borderTopWidth', 'borderBottomWidth'] as const
              const line = parseFloat(style.lineHeight) + own.reduce((sum, name) => sum + (parseFloat(style[name]) || 0), 0)
              return node.getBoundingClientRect().height - Math.max(line, parseFloat(style.minHeight) || 0)
            }),
          { message: 'what the empty field is higher than one line of its text, or than the least height of a control', timeout: PRESENTATION_DEADLINE }
        )
        .toBeLessThanOrEqual(1)
    })
  }
})

// KR-REQ-08.75, KR-REQ-13.18: in view mode the wheel and a drag move the window across the session
// and into its history, the phone's one-finger drag the same; control mode's wheel and drag are the
// program's and move nothing while the program reads the mouse (the scene here; a program that reports
// no mouse has a case of its own), and taking control brings a window in the history back.
test.describe("moving a raw view's window", () => {
  const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

  /** Where a screenshot for this browser goes, so each engine keeps its own. */
  const shotFor = (name: string): string => shot(`${name}-${test.info().project.name}`)

  /** Opens the harness in one colour mode, whatever the system's. */
  async function inTheme(page: Page, theme: 'light' | 'dark'): Promise<void> {
    await page.addInitScript((mode) => {
      window.kalareachSettings = { colour_mode: mode }
    }, theme)
  }

  /** How many moves the page has made with its view. */
  const moves = (page: Page): Promise<number> =>
    page.evaluate(() => window.krTestHost?.terminalViews[0]?.moves.length ?? -1)

  /** Drags the pointer from the middle of `locator` by `down` pixels. */
  async function drag(page: Page, locator: Locator, down: number): Promise<void> {
    const box = await locator.boundingBox()
    if (box === null) throw new Error('nothing to drag on')
    const x = box.x + box.width / 2
    const y = box.y + Math.min(box.height / 2, 40)
    await page.mouse.move(x, y)
    await page.mouse.down()
    await page.mouse.move(x, y + down, { steps: 8 })
    await page.mouse.up()
  }

  test("view mode's wheel and drag move the window, and control mode's do not while the program reads the mouse", async ({ page }) => {
    await openSession(page)
    await page.getByRole('tab', { name: 'Terminal' }).click()
    const surface = page.getByTestId('terminal-surface')
    const position = page.getByTestId('terminal-position')
    await expect(surface).toContainText('$ cargo test -p kr-client')

    // View mode, where a view opens: the wheel turned up takes the window into the history, and down
    // brings it back. The program gets nothing.
    await surface.hover()
    await page.mouse.wheel(0, -120)
    await expect(position).toContainText('Showing the history')
    await expect(surface).toContainText('$ echo earlier')
    await expect(surface).toHaveAttribute('data-wheel-to-application', '0')
    await page.mouse.wheel(0, 600)
    await expect(position).toHaveText('')
    await expect(surface).toContainText('$ cargo test -p kr-client')

    // A drag down moves the window up, as the pointer carries the screen.
    const before = await moves(page)
    await drag(page, surface, 90)
    await expect.poll(async () => moves(page)).toBeGreaterThan(before)
    await expect(position).toContainText('Showing the history')

    // Taking control brings it back to the live screen. Then the wheel is the program's, and a drag
    // moves nothing.
    await takeControl(page)
    await expect(position).toHaveText('')
    await expect(surface).toContainText('$ cargo test -p kr-client')
    const moved = await moves(page)
    // Over a cell of the session's live screen, which the program is told the wheel turned at.
    await page.getByTestId('terminal-grid').hover({ position: { x: 20, y: 10 } })
    await page.mouse.wheel(0, -120)
    await expect(surface).not.toHaveAttribute('data-wheel-to-application', '0')
    await drag(page, surface, 90)
    expect(await moves(page)).toBe(moved)
    await expect(position).toHaveText('')
    expect((await programInputs(page)).every((input) => input.kind === 'wheel')).toBe(true)
  })

  // A zoom step during a drag begins the drag again from where the pointer is: the part of a row it
  // had not sent is dropped, and the release sends nothing for it. A step back to the size the drag
  // began at is a step too.
  for (const back of [false, true]) {
    test(`a zoom step${back ? ' and one back' : ''} during a drag drops the part it had not sent`, async ({
      page
    }) => {
      await openSession(page)
      await page.getByRole('tab', { name: 'Terminal' }).click()
      const surface = page.getByTestId('terminal-surface')
      await expect(surface).toContainText('$ cargo test -p kr-client')
      const grid = page.getByTestId('terminal-grid')
      const rowHeight = await grid.evaluate(
        (element) => element.getBoundingClientRect().height / Number(element.getAttribute('data-rows'))
      )
      const lineHeight = () => grid.evaluate((element) => (element as HTMLElement).style.lineHeight)
      const first = await lineHeight()
      const box = await surface.boundingBox()
      if (box === null) throw new Error('the terminal is not laid out')
      const x = box.x + box.width / 2
      const y = box.y + 40
      await page.mouse.move(x, y)
      await page.mouse.down()
      // A row and a half down: one row goes, and half a row is drawn.
      await page.mouse.move(x, y + rowHeight * 1.5, { steps: 6 })
      await expect.poll(async () => moves(page)).toBe(1)
      await page.keyboard.down('Control')
      await page.mouse.wheel(0, -100)
      await expect.poll(lineHeight).not.toBe(first)
      if (back) {
        await page.mouse.wheel(0, 100)
        await expect.poll(lineHeight).toBe(first)
      }
      await page.keyboard.up('Control')
      await page.mouse.up()
      // Without the zoom step the half row would have rounded to a second row.
      await page.waitForTimeout(100)
      expect(await moves(page)).toBe(1)
    })
  }

  // The same on the desktop: whatever the page has selected, a drag in view mode moves the window
  // and the browser starts no selection and no native drag of its own.
  test("the desktop's view-mode drag moves the window whatever is selected, and starts no selection or native drag", async ({
    page
  }) => {
    await openSession(page)
    await page.getByRole('tab', { name: 'Terminal' }).click()
    const surface = page.getByTestId('terminal-surface')
    await expect(surface).toContainText('$ cargo test -p kr-client')
    await page.evaluate(() => {
      const started = { selections: 0, drags: 0 }
      Object.assign(window, { started })
      window.addEventListener('selectstart', () => {
        started.selections += 1
      })
      window.addEventListener('dragstart', (event) => {
        if (!event.defaultPrevented) started.drags += 1
      })
      const element = document.querySelector('[data-testid="terminal-grid"]')
      if (element !== null) getSelection()?.selectAllChildren(element)
    })
    await drag(page, surface, 90)
    await expect(page.getByTestId('terminal-position')).toContainText('Showing the history')
    expect(await page.evaluate(() => (window as unknown as { started: unknown }).started)).toEqual({
      selections: 0,
      drags: 0
    })
  })

  // A press in view mode is the view's alone. Whatever the page has selected, the phone's drag
  // moves the window and the browser starts no selection and no native drag of its own.
  test("the phone's view-mode drag moves the window whatever is selected, and starts no selection or native drag", async ({
    page
  }) => {
    await page.setViewportSize({ width: 320, height: 1000 })
    await page.goto(`/harness.html?surface=ios&session=${SESSION_MAIN}`)
    await page.getByRole('tab', { name: 'Terminal' }).click()
    const terminal = page.getByTestId('mobile-terminal')
    await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
    // View mode's text, where a view opens, is not selectable, so neither a press nor a long press
    // starts a selection there; control mode leaves the browser its own way with the text.
    const selectable = () =>
      terminal.evaluate((element) => {
        const style = getComputedStyle(element)
        return (style.getPropertyValue('user-select') || style.getPropertyValue('-webkit-user-select')) !== 'none'
      })
    expect(await selectable()).toBe(false)
    await takeControl(page)
    expect(await selectable()).toBe(true)
    await page.getByRole('switch', { name: 'Take control' }).click()
    await expect(page.getByRole('switch', { name: 'Take control', checked: false })).toBeVisible()
    expect(await selectable()).toBe(false)
    // The terminal's text selected, as a drag in control mode leaves it, and from here on every
    // selection and every native drag the browser starts counted.
    await page.evaluate(() => {
      const started = { selections: 0, drags: 0 }
      Object.assign(window, { started })
      window.addEventListener('selectstart', () => {
        started.selections += 1
      })
      window.addEventListener('dragstart', (event) => {
        if (!event.defaultPrevented) started.drags += 1
      })
      const element = document.querySelector('[data-testid="mobile-terminal"]')
      if (element !== null) getSelection()?.selectAllChildren(element)
    })
    await drag(page, terminal, 60)
    // Where the window lies is told in the tray, behind the key row's last control.
    await page.getByRole('button', { name: 'More keys and options' }).click()
    await expect(page.getByTestId('terminal-position')).toContainText('Showing the history')
    expect(await page.evaluate(() => (window as unknown as { started: unknown }).started)).toEqual({
      selections: 0,
      drags: 0
    })
  })

  for (const theme of ['light', 'dark'] as const) {
    test(`the desktop view moves across the session and into its history, ${theme}, at 320 px`, async ({
      page
    }) => {
      await inTheme(page, theme)
      await openSession(page)
      await page.getByRole('tab', { name: 'Terminal' }).click()
      // Narrowed once open, as a person narrows a window: the sessions list is behind a button there.
      await page.setViewportSize({ width: 320, height: 720 })
      const surface = page.getByTestId('terminal-surface')
      const position = page.getByTestId('terminal-position')
      await expect(surface).toContainText('$ cargo')
      // The view reports its narrower grid, and the host's next screen is drawn for it.
      await expect
        .poll(async () => page.evaluate(() => window.krTestHost?.terminalViews[0]?.grids.at(-1)?.columns))
        .toBeLessThan(80)
      await page.evaluate(() => {
        window.krTestHost?.terminalViews[0]?.show()
      })
      await expect(position).toContainText('Showing columns 1–')

      await surface.hover()
      // Sideways across a session wider than the view, then up into its history.
      await page.mouse.wheel(120, 0)
      await expect(position).not.toContainText('Showing columns 1–')
      await expect(position).toContainText('Showing columns ')
      await page.mouse.wheel(0, -64)
      await expect(position).toContainText('Showing the history')
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
      await page.screenshot({ path: shotFor(`terminal-pan-08.75-desktop-320-${theme}`), fullPage: true })
    })

    test(`the desktop view moves into the history, ${theme}, in a wide window`, async ({ page }) => {
      await inTheme(page, theme)
      await openSession(page)
      await page.getByRole('tab', { name: 'Terminal' }).click()
      const surface = page.getByTestId('terminal-surface')
      await expect(surface).toContainText('$ cargo')
      await drag(page, surface, 60)
      await expect(page.getByTestId('terminal-position')).toContainText('Showing the history')
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
      await page.screenshot({ path: shotFor(`terminal-pan-08.75-desktop-wide-${theme}`), fullPage: true })
    })

    test(`the phone's view moves with a one-finger drag, ${theme}, at 320 px`, async ({ page }) => {
      await inTheme(page, theme)
      await page.setViewportSize({ width: 320, height: 1000 })
      await page.goto(`/harness.html?surface=ios&session=${SESSION_MAIN}`)
      await page.getByRole('tab', { name: 'Terminal' }).click()
      const terminal = page.getByTestId('mobile-terminal')
      await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
      // View mode, where a view opens: the tray says that the drag moves the window, and the drag does.
      const more = page.getByRole('button', { name: 'More keys and options' })
      await more.click()
      await expect(
        page.getByText('View: drag to move around the session, pinch to make the text larger or smaller.')
      ).toBeVisible()
      await page.keyboard.press('Escape')
      await drag(page, terminal, 60)
      await more.click()
      await expect(page.getByTestId('terminal-position')).toContainText('Showing the history')
      await page.keyboard.press('Escape')
      await expect(terminal).toContainText('$ echo earlier')
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
      await page.screenshot({ path: shotFor(`terminal-pan-08.75-phone-320-${theme}`), fullPage: true })
      // Taking control brings the window back to the live screen, and a drag then moves nothing.
      await takeControl(page)
      await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
      const moved = await moves(page)
      await drag(page, terminal, 60)
      expect(await moves(page)).toBe(moved)
    })
  }

  // KR-REQ-08.76, KR-REQ-13.18: in control mode the phone's one-finger drag turns the program's
  // wheel, a turn for each row the finger crosses, at the session's cell under the finger, and never
  // becomes arrow keys.
  test("the phone's control-mode drag turns the program's wheel at the cell under the finger", async ({ page }) => {
    await page.setViewportSize({ width: 320, height: 1000 })
    await page.goto(`/harness.html?surface=ios&session=${SESSION_MAIN}`)
    await page.getByRole('tab', { name: 'Terminal' }).click()
    await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
    await takeControl(page)
    const cell = await page.locator('.m-terminal-grid').evaluate((element) => {
      const box = element.getBoundingClientRect()
      const style = getComputedStyle(element)
      const probe = element.querySelector('[aria-hidden="true"]')?.getBoundingClientRect()
      return {
        x: box.x + parseFloat(style.paddingLeft),
        y: box.y + parseFloat(style.paddingTop),
        width: (probe?.width ?? 0) / 10,
        height: parseFloat(style.lineHeight) || (probe?.height ?? 0)
      }
    })
    // Down on the session's column 3 and line 6, then up three and a half rows, with the finger.
    const x = cell.x + 3.5 * cell.width
    const y = cell.y + 6.5 * cell.height
    await page.mouse.move(x, y)
    await page.mouse.down()
    await page.mouse.move(x, y - 3.5 * cell.height, { steps: 7 })
    await page.mouse.up()
    await expect
      .poll(async () =>
        (await programInputs(page)).reduce((sum, input) => sum + (input.kind === 'wheel' ? input.turns : 0), 0)
      )
      .toBe(3)
    const turned = await programInputs(page)
    for (const input of turned) {
      expect(input).toMatchObject({ kind: 'wheel', take: 1, column: 3 })
      if (input.kind === 'wheel') {
        expect(input.line).toBeGreaterThanOrEqual(3)
        expect(input.line).toBeLessThanOrEqual(5)
      }
    }
    // The finger crossed each row it turned the wheel for: the lines go up with it.
    const lines = turned.map((input) => (input.kind === 'wheel' ? input.line : -1))
    expect([...lines].sort((one, other) => other - one)).toEqual(lines)
    expect(turned.some((input) => input.kind === 'key')).toBe(false)
    expect(await moves(page)).toBe(1)
  })
})

// The wheel of a raw view in control mode, with a modifier held, with a pointer button held, and over
// a program that does not read the wheel. Each case runs a scripted host in a real browser engine:
// the events come from the engine's own input path, with no device, no native code and no touchpad.
// One wheel does not: in the held-pointer case, a single wheel is dispatched from the page with the
// held button set, because the test tool's wheel function does not send the held buttons.
test.describe('the wheel of a raw view in control mode', () => {
  /** How many moves the page has made with its view. */
  const moves = (page: Page): Promise<number> =>
    page.evaluate(() => window.krTestHost?.terminalViews.at(-1)?.moves.length ?? -1)

  /** The turns of every wheel the program has been given, in all. */
  async function turned(page: Page): Promise<number> {
    return (await programInputs(page)).reduce((sum, input) => sum + (input.kind === 'wheel' ? input.turns : 0), 0)
  }

  /** Where the session's cells are, and how big one is. */
  const cellsOf = (page: Page) =>
    page.getByTestId('terminal-grid').evaluate((element) => {
      const box = element.getBoundingClientRect()
      const style = (element as HTMLElement).style
      return {
        x: box.x,
        y: box.y,
        width: parseFloat(style.width) / Number(element.getAttribute('data-columns')),
        height: parseFloat(style.lineHeight)
      }
    })

  /** The text size the view draws, which a zoom step changes. */
  const lineHeight = (page: Page) =>
    page.getByTestId('terminal-grid').evaluate((element) => (element as HTMLElement).style.lineHeight)

  /**
   * From here on, every wheel event the page sees once the view has handled it: whether a pointer
   * button was down by the pointer events the page saw (the test tool's wheel function takes the held
   * buttons and does not send them, in either engine, so the wheel event it sends carries none; a
   * mouse's own wheel event with a button down does), and whether the view cancelled the event.
   */
  async function recordWheels(page: Page): Promise<void> {
    await page.evaluate(() => {
      const seen: { held: boolean; cancelled: boolean }[] = []
      let held = false
      Object.assign(window, { wheelsSeen: seen })
      window.addEventListener(
        'pointerdown',
        () => {
          held = true
        },
        true
      )
      for (const ended of ['pointerup', 'pointercancel']) {
        window.addEventListener(
          ended,
          () => {
            held = false
          },
          true
        )
      }
      window.addEventListener('wheel', (event) => {
        seen.push({ held, cancelled: event.defaultPrevented })
      })
    })
  }

  const wheelsSeen = (page: Page) =>
    page.evaluate(
      () => (window as unknown as { wheelsSeen: { held: boolean; cancelled: boolean }[] }).wheelsSeen
    )

  for (const modifier of ['Control', 'Shift'] as const) {
    // KR-REQ-13.18: a wheel turned with Control held, and one with Shift held, goes to the program at
    // the session's cell under the pointer with that modifier set and every turn counted; the text size
    // stays and the window does not move. It shows the view's own handling in a scripted host, not a
    // mouse or a touchpad of a person's, and not what a program does with the modifier. The Shift wheel
    // is a vertical delta with Shift set, as the test tool sends it; a wheel whose delta is sideways
    // only is not covered (the view takes the program's turns from the vertical delta). The turns show
    // that the pan did not take the wheel: the window holds the whole live screen and has no room to
    // move down or sideways, so the move count cannot show it.
    test(`a wheel with ${modifier} held goes to the program with it, and the view neither zooms nor moves`, async ({
      page
    }) => {
      await openControlledTerminal(page)
      const surface = page.getByTestId('terminal-surface')
      await expect(surface).toContainText('$ cargo test -p kr-client')
      await recordWheels(page)
      const cell = await cellsOf(page)
      const size = await lineHeight(page)
      const moved = await moves(page)

      // Over the session's column 4 and line 2, three rows of wheel towards the person.
      await page.mouse.move(cell.x + 4.5 * cell.width, cell.y + 2.5 * cell.height)
      await page.keyboard.down(modifier)
      await page.mouse.wheel(0, 3 * cell.height)
      await page.keyboard.up(modifier)
      await expect.poll(() => turned(page)).toBe(3)
      const wheels = (await programInputs(page)).filter((input) => input.kind === 'wheel')
      expect(wheels.length).toBeGreaterThan(0)
      for (const input of wheels) {
        expect(input).toMatchObject({
          kind: 'wheel',
          take: 1,
          column: 4,
          line: 2,
          control: modifier === 'Control',
          shift: modifier === 'Shift',
          alt: false
        })
      }
      await expect(surface).toHaveAttribute('data-wheel-to-application', String(wheels.length))
      // The view took the event for the program: the page's own zoom or scroll is not left to act.
      expect(await wheelsSeen(page)).toEqual([{ held: false, cancelled: true }])
      expect(await lineHeight(page)).toBe(size)
      expect(await moves(page)).toBe(moved)
      await expect(page.getByTestId('terminal-position')).toHaveText('')
    })
  }

  // KR-REQ-13.18: while a pointer button is held and moving over the surface in control mode, a wheel
  // turn goes to the program at the cell under the pointer and the window does not move, and the same
  // wheel after the release goes to it again. It shows a pointer held in a scripted host in a real
  // engine, not a touchpad's own wheel events, which no browser test of ours can send. One of its three
  // wheels does not come from the engine's input: the one turned while the button is down is followed
  // by a wheel that the page dispatches with the held button set (buttons 1), because the test tool's
  // wheel function does not send the held buttons. Only that wheel shows a view that reads the held
  // button from the wheel event. The other two come from the engine: the first occurs with the button
  // down and the third after the release, and both omit the button state.
  test('a wheel turned while a pointer button is held and moving goes to the program, and again after the release', async ({
    page
  }) => {
    await openControlledTerminal(page)
    const surface = page.getByTestId('terminal-surface')
    await expect(surface).toContainText('$ cargo test -p kr-client')
    await recordWheels(page)
    const cell = await cellsOf(page)
    const size = await lineHeight(page)
    const moved = await moves(page)

    // Down on the session's column 4 and line 1, and three rows down with the button held: the drag
    // that moves the window in view mode.
    const x = cell.x + 4.5 * cell.width
    await page.mouse.move(x, cell.y + 1.5 * cell.height)
    await page.mouse.down()
    await page.mouse.move(x, cell.y + 4.5 * cell.height, { steps: 6 })
    // Two rows of wheel, with the button still down, over column 4 and line 4.
    await page.mouse.wheel(0, 2 * cell.height)
    await expect.poll(() => turned(page)).toBe(2)
    expect(await moves(page)).toBe(moved)
    // One more row, still with the button down, and this one comes from the page, not from the engine's
    // input: a wheel event with buttons 1, as a mouse's own wheel has with a button held.
    await page.getByTestId('terminal-grid').dispatchEvent('wheel', {
      deltaY: cell.height,
      clientX: x,
      clientY: cell.y + 4.5 * cell.height,
      buttons: 1,
      bubbles: true,
      cancelable: true
    })
    await expect.poll(() => turned(page)).toBe(3)
    await page.mouse.up()

    // The same two rows after the release.
    await page.mouse.wheel(0, 2 * cell.height)
    await expect.poll(() => turned(page)).toBe(5)
    const wheels = (await programInputs(page)).filter((input) => input.kind === 'wheel')
    for (const input of wheels) {
      expect(input).toMatchObject({ kind: 'wheel', take: 1, column: 4, line: 4, shift: false, control: false })
    }
    await expect(surface).toHaveAttribute('data-wheel-to-application', String(wheels.length))
    // The first two were turned with the button down, the third with none, and the view took all three.
    expect(await wheelsSeen(page)).toEqual([
      { held: true, cancelled: true },
      { held: true, cancelled: true },
      { held: false, cancelled: true }
    ])
    expect(await moves(page)).toBe(moved)
    expect(await lineHeight(page)).toBe(size)
    await expect(page.getByTestId('terminal-position')).toHaveText('')
  })

  // KR-REQ-13.18: over a program that asks for the wheel in a form this view cannot write, a wheel turned
  // in control mode sends the program nothing, and the view neither takes the event nor moves its window
  // with it: it leaves the event to the page. The wheel turns towards the history the window could move
  // into, so a view that handed it to the pan would move. It shows the view in a scripted host, not what
  // a real program does. The text size is read too, but a wheel without Control has no way to change it,
  // so that read cannot fail here.
  test('a wheel over a program whose wheel this view cannot write sends nothing and moves nothing', async ({ page }) => {
    await openSession(page)
    await page.evaluate(() => {
      window.krTestHost?.terminalWheel('unwritable')
    })
    await page.getByRole('tab', { name: 'Terminal' }).click()
    await page.getByTestId('raw-terminal').waitFor()
    await takeControl(page)
    const surface = page.getByTestId('terminal-surface')
    await expect(surface).toContainText('$ cargo test -p kr-client')
    await expect(page.getByTestId('terminal-mode-sentence')).toContainText('in a form this view cannot send')
    await recordWheels(page)
    const cell = await cellsOf(page)
    const size = await lineHeight(page)
    const moved = await moves(page)

    // Three rows of wheel away from the person, towards the history above the live screen.
    await page.mouse.move(cell.x + 4.5 * cell.width, cell.y + 2.5 * cell.height)
    await page.mouse.wheel(0, -3 * cell.height)
    // The page has the event once the view has had it: nothing is waited for by time.
    await expect.poll(async () => (await wheelsSeen(page)).length).toBe(1)
    expect(await turned(page)).toBe(0)
    expect((await programInputs(page)).filter((input) => input.kind === 'wheel')).toEqual([])
    await expect(surface).toHaveAttribute('data-wheel-to-application', '0')
    expect(await moves(page)).toBe(moved)
    // The view left the event to the page.
    expect(await wheelsSeen(page)).toEqual([{ held: false, cancelled: false }])
    expect(await lineHeight(page)).toBe(size)
    await expect(page.getByTestId('terminal-position')).toHaveText('')
  })

  // KR-REQ-13.18: over a program that reports no mouse there is no wheel to take a turn from, so a wheel
  // turned in control mode moves the window, and the window's place is not who holds the input: control
  // stays, no wheel reaches the program, and Live brings the window back with nothing else.
  test('a wheel over a program that reports no mouse moves the window and leaves control alone', async ({ page }) => {
    await openSession(page)
    await page.evaluate(() => {
      window.krTestHost?.terminalWheel('unreported')
    })
    await page.getByRole('tab', { name: 'Terminal' }).click()
    await page.getByTestId('raw-terminal').waitFor()
    await takeControl(page)
    await expect(page.getByTestId('terminal-surface')).toContainText('$ cargo test -p kr-client')
    await expect(page.getByTestId('terminal-mode-sentence')).toHaveText('Your keys go to the program; Control-Tab moves on.')
    const cell = await cellsOf(page)
    await page.mouse.move(cell.x + 4.5 * cell.width, cell.y + 2.5 * cell.height)
    await page.mouse.wheel(0, -3 * cell.height)
    await expect(page.getByTestId('terminal-position')).toHaveText('Showing the history, 3 rows above the live screen.')
    const live = page.getByRole('button', { name: 'Back to the live screen' })
    await expect(live).toHaveText('Live')
    expect((await programInputs(page)).filter((input) => input.kind === 'wheel')).toEqual([])
    await expect(page.getByTestId('terminal-mode')).toHaveText('Control')
    // The view took the control once and sent nothing else: no release, no take again, no wheel.
    const kinds = () =>
      page.evaluate(() => (window.krTestHost?.terminalViews[0]?.inputs ?? []).map((input) => input.kind))
    expect(await kinds()).toEqual(['take'])
    await live.click()
    await expect(page.getByTestId('terminal-position')).toHaveText('')
    await expect(live).toHaveCount(0)
    await expect(page.getByTestId('terminal-mode')).toHaveText('Control')
    expect(await kinds()).toEqual(['take'])
  })
})

// KR-REQ-13.19: a window as narrow as a phone. Nothing runs past the window's edge or the
// terminal's, the controls keep the size they have in a wide window, and they read in the order the
// keyboard reaches them: along a row, then down to the next.
test.describe('a session in a window 320 px wide', () => {
  /** Where a screenshot for this browser goes, so each engine keeps its own. */
  const shotFor = (name: string): string => shot(`${name}-${test.info().project.name}`)

  /** How far the page runs past the window's width. */
  const pageOverflow = (page: Page): Promise<number> =>
    page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth)

  /** How far what `locator` holds runs past its own box, whether it is shown or clipped. */
  const spill = (locator: Locator): Promise<number> =>
    locator.evaluate((element) => element.scrollWidth - element.clientWidth)

  interface Placed {
    readonly name: string
    /** Whether it is a tab, which is drawn inside its switch's frame and pressed across the target. */
    readonly tab: boolean
    readonly left: number
    readonly right: number
    readonly top: number
    readonly bottom: number
    readonly width: number
    readonly height: number
  }

  /** Each control inside `locator`, in the order the keyboard reaches them, with its box. */
  const placed = (locator: Locator): Promise<Placed[]> =>
    locator.locator('button').evaluateAll((buttons) =>
      buttons.map((button) => {
        const box = button.getBoundingClientRect()
        return {
          name: button.textContent ?? '',
          tab: button.getAttribute('role') === 'tab',
          left: box.left,
          right: box.right,
          top: box.top,
          bottom: box.bottom,
          width: box.width,
          height: box.height
        }
      })
    )

  /** Checks that each control follows the one before it: to its right on its row, or below it. */
  function inReadingOrder(controls: readonly Placed[]): void {
    for (let index = 1; index < controls.length; index += 1) {
      const before = controls[index - 1]
      const after = controls[index]
      const sameRow = after.top < before.bottom && before.top < after.bottom
      expect
        .soft(sameRow ? after.left >= before.right - 1 : after.top >= before.bottom - 1, `${after.name} follows ${before.name}`)
        .toBe(true)
    }
  }

  /** Checks that the narrow controls are the wide ones, each the same size and inside `edge`. */
  function wholeAndUnshrunk(
    narrow: readonly Placed[],
    wide: readonly Placed[],
    edge: { readonly left: number; readonly right: number }
  ): void {
    expect(narrow.map((each) => each.name)).toEqual(wide.map((each) => each.name))
    narrow.forEach((control, index) => {
      expect.soft(Math.abs(control.width - wide[index].width), `${control.name}'s width`).toBeLessThanOrEqual(1)
      expect.soft(Math.abs(control.height - wide[index].height), `${control.name}'s height`).toBeLessThanOrEqual(1)
      expect.soft(control.left, `${control.name}'s left edge`).toBeGreaterThanOrEqual(edge.left - 1)
      expect.soft(control.right, `${control.name}'s right edge`).toBeLessThanOrEqual(edge.right + 1)
    })
  }

  /**
   * What in `root` runs past its own box, shown or clipped. Left out: a code block or a diff, which
   * scroll sideways by design, text kept for a screen reader alone, and the terminal's screen with
   * the frame that holds it, because the screen is the host's columns, panned and zoomed, never
   * wrapped. What else the frame holds is checked against the frame by `pastTheTerminal`.
   */
  const runningPast = (root: Locator): Promise<string[]> =>
    root.evaluate((element) => {
      const found: string[] = []
      for (const each of [element, ...Array.from(element.querySelectorAll('*'))]) {
        if (!(each instanceof HTMLElement)) continue
        if (each.closest('.terminal-surface, .visually-hidden, .code-block, .diff-code')) continue
        if (each.querySelector('.terminal-surface')) continue
        if (each.scrollWidth - each.clientWidth > 1) {
          found.push(`${each.tagName.toLowerCase()}.${each.className} "${(each.textContent ?? '').slice(0, 40)}"`)
        }
      }
      return found
    })

  /** What the terminal holds, its screen aside, that reaches past the frame's inner edges. */
  const pastTheTerminal = (page: Page): Promise<string[]> =>
    page.getByTestId('raw-terminal').evaluate((frame) => {
      const left = frame.getBoundingClientRect().left + frame.clientLeft
      const right = left + frame.clientWidth
      const found: string[] = []
      for (const each of Array.from(frame.querySelectorAll('*'))) {
        if (!(each instanceof HTMLElement) || each.closest('.terminal-surface, .visually-hidden')) continue
        const box = each.getBoundingClientRect()
        if (box.width > 0 && (box.left < left - 1 || box.right > right + 1)) {
          found.push(`${each.tagName.toLowerCase()}.${each.className} "${(each.textContent ?? '').slice(0, 40)}"`)
        }
      }
      return found
    })

  /**
   * The tabs in `root` that a press does not reach across `target` px of height, centred on the
   * tab: each tab is the target, whatever its drawn height.
   */
  const tabsShortOf = (root: Locator, target: number): Promise<string[]> =>
    root.getByRole('tab').evaluateAll((tabs, size) => {
      const short: string[] = []
      for (const tab of tabs) {
        tab.scrollIntoView({ block: 'center' })
        const box = tab.getBoundingClientRect()
        const middle = box.top + box.height / 2
        for (const y of [middle - size / 2 + 0.5, middle + size / 2 - 0.5]) {
          const hit = document.elementFromPoint(box.left + box.width / 2, y)
          if (!hit || !tab.contains(hit)) short.push(`${tab.textContent ?? ''} at ${Math.round(y - middle)} px`)
        }
      }
      return short
    }, target)

  /** Opens a session's terminal and waits for the screen, whose badges come with it. */
  async function openTerminal(page: Page): Promise<void> {
    await page.getByRole('tab', { name: 'Terminal' }).click()
    await page.getByTestId('palette-provenance').waitFor()
  }

  test('the header and the conversation fit, with the header whole and in order', async ({ page }) => {
    await openSession(page)
    const header = page.locator('.session-header')
    const wide = await placed(header)
    await page.setViewportSize({ width: 320, height: 720 })

    expect.soft(await pageOverflow(page), 'the page').toBeLessThanOrEqual(1)
    expect.soft(await spill(header), 'the header').toBeLessThanOrEqual(1)
    const narrow = await placed(header)
    wholeAndUnshrunk(narrow, wide, { left: 0, right: 320 })
    inReadingOrder(narrow)
    expect.soft(await runningPast(page.locator('main')), 'what runs past its own box').toEqual([])

    // The working directory and the name are the host's. Long ones wrap inside the window, whole,
    // rather than widening the page or being cut off.
    await page.evaluate(() => {
      const name = document.querySelector('.session-header h1')
      const directory = document.querySelector('.session-header .session-meta')
      if (name) name.textContent = 'a-folder-whose-name-is-longer-than-the-window-is-wide'
      if (directory) {
        directory.textContent = '/Users/someone/work/clients/a-long-client-name/repositories/the-service'
      }
    })
    expect.soft(await pageOverflow(page), 'the page with a long directory').toBeLessThanOrEqual(1)
    expect.soft(await spill(header.locator('h1')), 'the name').toBeLessThanOrEqual(1)
    expect.soft(await spill(header.locator('.session-meta')), 'the directory').toBeLessThanOrEqual(1)
  })

  test('the terminal, its badges and its footer fit, with every control whole and in order', async ({
    page
  }) => {
    await openSession(page)
    await openTerminal(page)
    const footer = page.locator('.terminal-footer')
    const wide = await placed(footer)
    await page.setViewportSize({ width: 320, height: 720 })

    expect.soft(await pageOverflow(page), 'the page').toBeLessThanOrEqual(1)
    const terminal = await page.getByTestId('raw-terminal').evaluate((element) => {
      const box = element.getBoundingClientRect()
      return { left: box.left, right: box.right }
    })
    expect.soft(await spill(page.locator('.terminal-heading')), 'the heading').toBeLessThanOrEqual(1)
    expect.soft(await spill(footer), 'the footer').toBeLessThanOrEqual(1)
    for (const badge of await page.locator('.terminal-heading .badge').all()) {
      const box = await badge.boundingBox()
      expect.soft(box?.x ?? -1, 'a badge starts inside the terminal').toBeGreaterThanOrEqual(terminal.left - 1)
      expect
        .soft((box?.x ?? 0) + (box?.width ?? Number.POSITIVE_INFINITY), 'a badge ends inside the terminal')
        .toBeLessThanOrEqual(terminal.right + 1)
    }
    const narrow = await placed(footer)
    wholeAndUnshrunk(narrow, wide, terminal)
    inReadingOrder(narrow)
    expect.soft(await runningPast(page.locator('main')), 'what runs past its own box').toEqual([])
    expect.soft(await pastTheTerminal(page), 'what reaches past the terminal').toEqual([])

    // In control mode the heading says something else and the moves and sizes cannot be pressed; it
    // all still fits.
    await takeControl(page)
    await expect(page.getByTestId('raw-terminal')).toHaveAttribute('data-mode', 'control')
    expect.soft(await pageOverflow(page), 'the page in control mode').toBeLessThanOrEqual(1)
    expect
      .soft(await runningPast(page.locator('main')), 'what runs past its own box in control mode')
      .toEqual([])
    expect.soft(await pastTheTerminal(page), 'what reaches past the terminal in control mode').toEqual([])
    inReadingOrder(await placed(footer))
  })

  test("the header fits and reads in order at widths from a phone's to a desktop's, and with larger text", async ({
    page
  }) => {
    await openSession(page)
    const header = page.locator('.session-header')
    const wide = await placed(header)
    // Either side of the width where the sidebar goes, and the widths between a phone and a desktop.
    for (const width of [360, 390, 480, 600, 719, 721, 800, 1024]) {
      await page.setViewportSize({ width, height: 720 })
      expect.soft(await pageOverflow(page), `the page at ${width} px`).toBeLessThanOrEqual(1)
      expect.soft(await spill(header), `the header at ${width} px`).toBeLessThanOrEqual(1)
      const placedNow = await placed(header)
      wholeAndUnshrunk(placedNow, wide, { left: 0, right: width })
      inReadingOrder(placedNow)
    }

    // A person's own larger text size: every size given in rem grows with it, controls included.
    await page.setViewportSize({ width: 320, height: 720 })
    for (const scale of ['125%', '150%']) {
      await page.evaluate((size) => {
        document.documentElement.style.fontSize = size
      }, scale)
      expect.soft(await pageOverflow(page), `the page with text at ${scale}`).toBeLessThanOrEqual(1)
      expect.soft(await spill(header), `the header with text at ${scale}`).toBeLessThanOrEqual(1)
      const grown = await placed(header)
      for (const control of grown) {
        expect.soft(control.right, `${control.name} inside the window with text at ${scale}`).toBeLessThanOrEqual(321)
      }
      inReadingOrder(grown)
    }
  })

  test('the header and the footer still fit with touch targets of 44 and 48 px', async ({ page }) => {
    await openSession(page)
    await openTerminal(page)
    await page.setViewportSize({ width: 320, height: 720 })
    const own = await page.evaluate(() =>
      Number.parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--target'))
    )
    expect.soft(await tabsShortOf(page.locator('main'), own), `the tabs at ${own} px`).toEqual([])
    for (const target of [44, 48]) {
      // The token every control takes its minimum from, as a coarse pointer or a phone sets it.
      await page.evaluate((size) => {
        document.documentElement.style.setProperty('--target', `${size}px`)
      }, target)
      expect.soft(await pageOverflow(page), `the page at ${target} px`).toBeLessThanOrEqual(1)
      expect.soft(await spill(page.locator('.terminal-footer')), `the footer at ${target} px`).toBeLessThanOrEqual(1)
      expect.soft(await pastTheTerminal(page), `what reaches past the terminal at ${target} px`).toEqual([])
      const controls = [
        ...(await placed(page.locator('.session-header'))),
        ...(await placed(page.locator('.terminal-footer')))
      ]
      for (const control of controls.filter((each) => !each.tab)) {
        expect.soft(control.height, `${control.name}'s height at ${target} px`).toBeGreaterThanOrEqual(target - 0.1)
        expect.soft(control.width, `${control.name}'s width at ${target} px`).toBeGreaterThanOrEqual(target - 0.1)
        expect.soft(control.right, `${control.name} inside the window at ${target} px`).toBeLessThanOrEqual(321)
      }
      // A tab is drawn inside its switch's frame; a press anywhere across the target still lands on it.
      expect.soft(await tabsShortOf(page.locator('main'), target), `the tabs at ${target} px`).toEqual([])
    }
  })

  for (const theme of ['light', 'dark'] as const) {
    test(`the session in a wide window and at 320 px, ${theme}`, async ({ page }) => {
      await page.addInitScript((mode) => {
        window.kalareachSettings = { colour_mode: mode }
      }, theme)
      await openSession(page)
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
      const size = page.viewportSize() ?? { width: 1280, height: 720 }
      for (const pane of ['conversation', 'terminal'] as const) {
        if (pane === 'terminal') await openTerminal(page)
        await page.setViewportSize(size)
        await page.screenshot({ path: shotFor(`session-13.19-${pane}-desktop-${theme}`), fullPage: true })
        await page.setViewportSize({ width: 320, height: 720 })
        expect.soft(await pageOverflow(page), `the ${pane} at 320 px`).toBeLessThanOrEqual(1)
        await page.screenshot({ path: shotFor(`session-13.19-${pane}-320-${theme}`), fullPage: true })
      }
    })
  }
})

test.describe('packages', () => {
  // KR-REQ-11.03: the Installed, Catalogue and Repositories views, with offline search, photographed.
  test('searches the catalogue with no network and says so', async ({ page }) => {
    await open(page)
    await page.getByRole('button', { name: 'Plugins' }).click()
    await expect(page.getByTestId('offline-search-note')).toBeVisible()
    await expect(page.getByTestId('installed-list')).toContainText('openai.codex')
    await page.getByTestId('catalogue-search').fill('tmux')
    await expect(page.getByTestId('installed-list')).toContainText('community.tmux-status')
    await expect(page.getByTestId('installed-list')).not.toContainText('openai.codex')
    await still(page, 'packages-11.03-installed')
    await page.getByRole('tab', { name: 'Catalogue' }).click()
    await page.getByTestId('catalogue-search').fill('mirror')
    await expect(page.getByTestId('catalogue-list')).toContainText('community-mirror')
    await expect(page.getByTestId('catalogue-list')).not.toContainText('packages.kala.to')
    await still(page, 'packages-11.03')
    await page.getByRole('tab', { name: 'Repositories' }).click()
    await page.getByTestId('catalogue-search').fill('')
    await expect(page.getByTestId('repository-list')).toContainText('https://packages.kala.to/metadata')
    await still(page, 'packages-11.03-repositories')
  })
})

test.describe('pairing', () => {
  // KR-REQ-10.18: the code entry names the rendezvous origin, the default one included, with its
  // change action, before an attempt starts.
  test('pairs from a typed code, shows the value, and names the service first', async ({
    page
  }) => {
    await open(page)
    await page.getByRole('button', { name: 'Pair with a host' }).click()
    await expect(page.getByRole('heading', { name: 'Pair another computer' })).toBeVisible()
    await expect(page.getByTestId('pairing-service')).toHaveText('reach.kala.to')
    await expect(page.getByTestId('change-service')).toBeVisible()
    await page.screenshot({ path: shot('pairing-10.18'), fullPage: true })

    await page.getByLabel('Pairing code').fill('aB3x-Yz7-9Qw')
    await page.getByTestId('pair').click()
    await expect(page.getByTestId('pairing-status')).toHaveText('Connecting')
    await page.evaluate(() => {
      window.krTestHost?.setPairing({
        state: {
          state: 'awaiting_approval',
          value: 'f3c1 46fd',
          expires_at_ms: Date.now() + 5 * 60_000,
          rights: ['session.view'],
          authority: 'view sessions',
          grant_expires_at_ms: null
        }
      })
    })
    await expect(page.getByRole('heading', { name: 'Type this value on your computer' })).toBeFocused()
    await expect(page.getByTestId('verification-value')).toContainText('f3c1')
    await page.screenshot({ path: shot('pairing-value-10.37'), fullPage: true })
  })

  test('says a pasted text that is not an invitation is not one', async ({ page }) => {
    await open(page)
    await page.getByRole('button', { name: 'Pair with a host' }).click()
    await page.evaluate(() => {
      window.krTestHost?.setIntake('pasteboard', {
        invitation: null,
        failure: 'not_an_invitation',
        cleared: false,
        declined: false,
        cancelled: false
      })
    })
    await page.getByTestId('paste-invitation').click()
    await expect(page.getByTestId('paste-failure')).toHaveText('That is not a KalaReach code.')
    await page.screenshot({ path: shot('pairing-10.17'), fullPage: true })
  })

  test('an owner confirmation heads Attention and is left to this computer to review', async ({
    page
  }) => {
    await open(page)
    await page.evaluate(() => {
      window.krTestHost?.setConfirmations({
        ceremony: 'touch_id',
        requests: [
          {
            reference: 'request-1',
            host_name: 'studio',
            title: 'Pair a new device',
            detail: 'studio will let pixel-8 view sessions, for 1 hour.',
            value: 'f3c1 46fd',
            facts: [],
            notice: null,
            statement: null,
            placement: null,
            reading: null,
            expires_at_ms: Date.now() + 120_000,
            checkable: true
          },
          {
            reference: 'request-2',
            host_name: 'build-box',
            title: 'Confirm a request from build-box',
            detail: null,
            value: null,
            facts: [],
            notice: null,
            statement: null,
            placement: null,
            reading: null,
            expires_at_ms: Date.now() + 90_000,
            checkable: false
          }
        ]
      })
    })
    const rows = page.getByTestId('confirmation-row')
    await expect(rows).toHaveCount(2)
    await expect(page.getByRole('heading', { name: 'Your hosts need your confirmation' })).toBeVisible()
    await expect(rows.nth(0).getByTestId('confirm-request')).toHaveText('Confirm with Touch ID')
    await expect(rows.nth(1).getByTestId('cannot-check')).toBeVisible()
    await expect(rows.nth(1).getByTestId('confirm-request')).toHaveCount(0)
    await page.screenshot({
      path: shot('owner-confirmations-10.06'),
      fullPage: true,
      animations: 'disabled'
    })

    await rows.nth(0).getByTestId('confirm-request').click()
    await expect(page.locator('.toast')).toContainText('Confirmed. studio can go ahead.')
    await expect(rows).toHaveCount(1)
    expect(await page.evaluate(() => window.krTestHost?.reviewed ?? [])).toEqual(['request-1'])

    await rows.nth(0).getByTestId('not-now').click()
    await expect(page.getByTestId('confirmations')).toHaveCount(0)
  })

  // KR-REQ-11.42: a repository's root and an installation with a native bridge are listed with
  // everything the confirmation covers, the host's own notice first and the publisher's words
  // after it, quoted and named; a 64-character hash breaks inside its row, and nothing makes the
  // page scroll sideways at the narrowest screen the application supports.
  test('an enrolment and a native bridge installation are listed whole and fit a narrow screen', async ({
    page
  }) => {
    await open(page)
    const hash = ['1a2b3c4d', '5e6f7081', '92a3b4c5', 'd6e7f809', '1a2b3c4d', '5e6f7081', '92a3b4c5', 'd6e7f809']
    await page.evaluate((groups) => {
      window.krTestHost?.setConfirmations({
        ceremony: 'touch_id',
        requests: [
          {
            reference: 'request-1',
            host_name: 'studio',
            title: 'Trust a plugin repository',
            detail:
              'Trust the plugin repository community on studio, served from repo.example: its root starts 1a2b 3c4d, and its packages may hold 1 capability beyond the default.',
            value: null,
            facts: [
              { label: 'Name', value: 'community', code: false },
              { label: 'Kind', value: 'A community repository', code: false },
              { label: 'Metadata at', value: 'https://repo.example/plugins/community/metadata/', code: true },
              { label: 'Targets at', value: 'https://repo.example/plugins/community/targets/', code: true },
              { label: 'Root', value: groups.join(' '), code: true },
              { label: 'Root keys', value: 'f14e4ac91420a6515eb9ae321fcba909420d2cd09cf8c5fd42244af8f0e5fdf2', code: true },
              { label: 'Beyond the default', value: 'terminal.stream', code: true },
              { label: 'Offline copy', value: 'Not kept', code: false }
            ],
            notice: null,
            statement: null,
            placement: null,
            reading: null,
            expires_at_ms: Date.now() + 120_000,
            checkable: true
          },
          {
            reference: 'request-2',
            host_name: 'studio',
            title: 'Install a plugin',
            detail:
              'Install kalareach/claude-code 0.3.0 from community on studio, granting 2 capabilities, among them a native bridge that runs outside the plugin sandbox; package starts 1a2b 3c4d.',
            value: null,
            facts: [
              { label: 'Plugin', value: 'kalareach/claude-code 0.3.0', code: true },
              { label: 'From', value: 'community', code: false },
              { label: 'Package hash', value: groups.join(' '), code: true },
              { label: 'Granted', value: 'approval.respond, native_bridge.install', code: true }
            ],
            notice:
              "This package installs a native bridge: code in the application's own directory that runs with the application's permissions, outside the plugin sandbox. The publisher's own statement of what it does follows.",
            statement:
              'Installs three registration files under /Users/someone/.claude/skills/kalareach-channels/hooks/hooks-with-a-long-name-and-no-break.json, where they apply  to every project  and every later session.',
            placement: null,
            reading: null,
            expires_at_ms: Date.now() + 120_000,
            checkable: true
          }
        ]
      })
    }, hash)
    const rows = page.getByTestId('confirmation-row')
    await expect(rows).toHaveCount(2)
    await expect(rows.nth(0).getByTestId('confirmation-facts')).toContainText('Metadata at')
    await expect(rows.nth(1).getByTestId('confirmation-notice')).toContainText('outside the plugin sandbox')
    await expect(rows.nth(1).getByTestId('confirmation-statement')).toContainText('The publisher says')
    // The publisher's words keep every space they were written with.
    const written = await rows.nth(1).locator('blockquote').evaluate((element) => ({
      shown: (element as HTMLElement).innerText,
      kept: element.textContent
    }))
    expect(written.shown).toBe(written.kept)
    expect(written.shown).toContain('apply  to every project  and')
    await still(page, 'owner-confirmations-11.42-wide')
    await rows.nth(1).screenshot({
      path: shot(`owner-install-11.42-wide-${test.info().project.name}`),
      animations: 'disabled'
    })

    for (const width of [320, 390]) {
      await page.setViewportSize({ width, height: 900 })
      expect
        .soft(
          await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth),
          `the page at ${width}px`
        )
        .toBeLessThanOrEqual(1)
      for (const index of [0, 1]) {
        const row = rows.nth(index)
        const spill = await row.evaluate((element) => {
          const box = element.getBoundingClientRect()
          return Math.max(
            0,
            ...[...element.querySelectorAll<HTMLElement>('dd, blockquote, p')].map(
              (child) => child.getBoundingClientRect().right - box.right
            )
          )
        })
        expect.soft(spill, `row ${index} at ${width}px`).toBeLessThanOrEqual(1)
      }
      await still(page, `owner-confirmations-11.42-${width}`)
      await rows.nth(1).screenshot({
        path: shot(`owner-install-11.42-${width}-${test.info().project.name}`),
        animations: 'disabled'
      })
    }
  })
})

test.describe('a control that commits on a completed action', () => {
  // KR-REQ-13.07: in the engine, a key commits an owner's confirmation on its release and no click
  // follows it, so nothing is left waiting for one; a click that counts no press, as WebKit's
  // accessibility activation and a script's `click()` send, then commits it; and the click the
  // engine sends after a pointer's release counts that press. Every commit asks native code for a
  // review, which this host answers "not confirmed" with a toast of its own and the request left
  // in place, so a new toast is a commit.
  test('a key commit leaves nothing behind that a click without a press meets', async ({ page }) => {
    for (const key of ['Enter', 'Space']) {
      await open(page)
      await page.evaluate(() => {
        window.krTestHost?.setReviewOutcome('not_confirmed')
        window.krTestHost?.setConfirmations({
          ceremony: 'touch_id',
          requests: [
            {
              reference: 'request-1',
              host_name: 'studio',
              title: 'Pair a new device',
              detail: null,
              value: 'f3c1 46fd',
              facts: [],
              notice: null,
              statement: null,
              placement: null,
              reading: null,
              expires_at_ms: Date.now() + 120_000,
              checkable: true
            }
          ]
        })
      })
      const confirm = page.getByTestId('confirm-request')
      await expect(confirm).toHaveText('Confirm with Touch ID')
      await confirm.evaluate((element) => {
        const counts: number[] = []
        element.addEventListener('click', (event) => {
          counts.push((event as MouseEvent).detail)
        })
        ;(window as unknown as { krClickCounts: number[] }).krClickCounts = counts
      })
      const counts = (): Promise<number[]> =>
        page.evaluate(() => (window as unknown as { krClickCounts: number[] }).krClickCounts)
      const fresh = page.locator('.toast:not([data-kr-seen])')
      const committed = async (): Promise<void> => {
        await expect(fresh).toContainText('Not confirmed. Nothing changed.')
        await fresh.evaluate((toast) => {
          toast.setAttribute('data-kr-seen', '')
        })
        await expect(confirm).toBeEnabled()
      }

      await confirm.focus()
      await page.keyboard.press(key)
      await committed()
      expect(await counts(), `${key} is followed by no click`).toEqual([])

      await confirm.evaluate((element) => {
        ;(element as HTMLElement).click()
      })
      await committed()
      expect(await counts(), 'the activation counts no press').toEqual([0])

      await confirm.click()
      await committed()
      expect(await counts(), 'the click after a release counts the press').toEqual([0, 1])

      const reviewed = await page.evaluate(() => window.krTestHost?.reviewed ?? [])
      expect(reviewed, 'each commit asked for one review of the request').toEqual([
        'request-1',
        'request-1',
        'request-1'
      ])
    }
  })
})

test.describe('the settings saved with the recovery bundle, among what has left the host', () => {
  test('are removed by the person answering a dialog, and the reference is not shown', async ({
    page
  }) => {
    await open(page)
    await page.evaluate(() => {
      window.krTestHost?.retained.keepSavedSettings('1700000000000')
    })
    await page.getByRole('button', { name: 'Change sets' }).click()
    const retained = page.getByTestId('retained-artefacts')
    const row = retained.getByTestId('left-copy').filter({ hasText: 'Settings saved with your recovery bundle' })
    await expect(row).toBeVisible()
    await expect(row).not.toContainText('settings-saved')
    await expect(row.getByTestId('removal')).toContainText('This removes the settings from your recovery bundle.')
    await row.getByRole('button', { name: 'Remove from the bundle' }).click()
    await expect(row.getByTestId('removal')).toHaveText('Waiting for your answer in the dialog.')
    await page.screenshot({
      path: shot(`recovery-settings-waiting-${test.info().project.name}`),
      fullPage: true
    })
    await page.evaluate(() => {
      window.krTestHost?.retained.answerDialog(true)
    })
    await expect(row).toHaveCount(0)
    await expect(page.locator('.toast-text', { hasText: 'Removed. The service confirmed it.' })).toBeVisible()
  })
})

test.describe('what has left the host', () => {
  test('each copy is listed with whether it can be deleted', async ({ page }) => {
    await open(page)
    await page.getByRole('button', { name: 'Change sets' }).click()
    const retained = page.getByTestId('retained-artefacts')
    await expect(retained).toBeVisible()
    await expect(retained.getByTestId('removal')).toHaveCount(4)
    // Two copies can be deleted from here, and the other two say nobody here can remove them.
    await expect(retained.getByRole('button')).toHaveCount(2)
    await expect(retained.getByTestId('unlisted')).toBeVisible()
    await page.screenshot({
      path: shot(`privacy-24.29-${test.info().project.name}`),
      fullPage: true
    })
  })

  test('a deletion waits for the person and is shown at each step', async ({ page }) => {
    await open(page)
    await page.getByRole('button', { name: 'Change sets' }).click()
    const retained = page.getByTestId('retained-artefacts')
    const archive = retained.getByTestId('left-copy').filter({ hasText: 'archive 4c1f0b5e' })
    await archive.getByRole('button', { name: /Delete backup archive/ }).click()

    // The dialog is native code's. Until the person answers it the page can only wait, and nothing
    // has been sent.
    await expect(archive.getByTestId('removal')).toHaveText('Waiting for your answer in the dialog.')
    await expect(archive.getByRole('button')).toBeDisabled()
    expect(await page.evaluate(() => window.krTestHost?.retained.finished.length)).toBe(0)
    await page.screenshot({
      path: shot(`privacy-24.29-waiting-${test.info().project.name}`),
      fullPage: true
    })

    // The service does not confirm: the copy stays listed and can be asked about again.
    await page.evaluate(() => {
      window.krTestHost?.retained.serviceDoesNotConfirm(true)
      window.krTestHost?.retained.answerDialog(true)
    })
    await expect(archive.getByTestId('removal')).toContainText('the service has not confirmed it')
    await expect(archive.getByRole('button')).toHaveText('Ask again…')
    await page.screenshot({
      path: shot(`privacy-24.29-unconfirmed-${test.info().project.name}`),
      fullPage: true
    })

    await page.evaluate(() => {
      window.krTestHost?.retained.serviceDoesNotConfirm(false)
    })
    await archive.getByRole('button').click()
    await page.evaluate(() => {
      window.krTestHost?.retained.answerDialog(true)
    })
    await expect(retained.getByTestId('left-copy').filter({ hasText: 'archive 4c1f0b5e' })).toHaveCount(0)
    await expect(page.locator('.toast-text', { hasText: 'Deleted. The service confirmed it.' })).toBeVisible()
    await page.screenshot({
      path: shot(`privacy-24.29-deleted-${test.info().project.name}`),
      fullPage: true
    })
  })
})

test.describe('appearance', () => {
  test('light, dark and system are all the same interface', async ({ page }) => {
    await openSession(page)
    await page.getByTestId('open-settings').click()
    await page.getByRole('radio', { name: 'Dark' }).check()
    await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark')
    await page.screenshot({ path: shot('appearance-dark-13.04'), fullPage: true })

    await page.getByRole('radio', { name: 'Light' }).check()
    await expect(page.locator('html')).toHaveAttribute('data-theme', 'light')
    await page.screenshot({ path: shot('appearance-light-13.04'), fullPage: true })
  })
})

test.describe('reduced motion', () => {
  test.use({ reducedMotion: 'reduce' })

  test('the sheet still opens, closes and dismisses without travelling', async ({ page }) => {
    await openSession(page)
    await page.getByTestId('open-settings').click()
    const sheet = page.getByTestId('sheet')
    // Read once the surface says it has arrived. Reading it the instant the engine calls the
    // element visible would read the transform before the surface has been placed at all, and an
    // element that has not been placed reports no transform, which passes this for the wrong
    // reason.
    await expect(sheet).toHaveAttribute('data-presentation', 'here', {
      timeout: PRESENTATION_DEADLINE
    })
    const transform = await sheet.evaluate((element) => getComputedStyle(element).transform)
    expect(transform === 'none' || transform.includes('matrix(1, 0, 0, 1, 0, 0)')).toBe(true)
    await page.keyboard.press('Escape')
    await expect(sheet).toBeHidden({ timeout: PRESENTATION_DEADLINE })
  })
})

test.describe('the keyboard', () => {
  test('reaches the navigation and the composer without a pointer', async ({ page }) => {
    await open(page)
    // The skip link is the first thing in the document and becomes visible when it has focus.
    // Which key reaches it is the platform's policy, not this application's.
    const skip = page.getByRole('link', { name: 'Skip to content' })
    await skip.focus()
    await expect(skip).toBeInViewport()

    await page.getByRole('button', { name: 'Sessions' }).focus()
    await page.keyboard.press('Enter')
    await expect(page.getByTestId('session-row-1')).toBeVisible()

    await page.getByTestId('session-row-1').focus()
    await page.keyboard.press('Enter')
    const composer = page.getByTestId('composer-input')
    await composer.focus()
    await page.keyboard.type('typed with the keyboard')
    await expect(composer).toHaveValue('typed with the keyboard')
  })

  // The skip link is there for a keyboard. Until it has focus it is out of sight, at every text size
  // (it was parked a fixed 60 px above the window, which a link that grows with the text outgrows, so
  // at the two largest sizes a strip of it lay over the first lines of the page); with focus it is
  // wholly inside the window.
  const SKIP_SIZES = [
    ['default', 1],
    ['one and a half times', 1.5],
    ['twice', 2],
    ['the second largest', 47 / 17],
    ['the largest', 53 / 17]
  ] as const
  for (const [width, height] of [
    [1280, 720],
    [390, 844]
  ] as const) {
    for (const [size, ratio] of SKIP_SIZES) {
      test(`keeps the skip link out of sight until it has focus, ${size} text, ${width} px wide`, async ({
        page
      }) => {
        await withSystemTextScale(page, ratio)
        await page.setViewportSize({ width, height })
        await open(page)
        const skip = page.getByRole('link', { name: 'Skip to content' })
        const place = () =>
          skip.evaluate((link) => {
            const box = link.getBoundingClientRect()
            return {
              top: box.top,
              bottom: box.bottom,
              left: box.left,
              right: box.right,
              window: { width: window.innerWidth, height: window.innerHeight }
            }
          })
        const before = await place()
        expect(before.bottom, 'no part of the link lies in the window while it has no focus').toBeLessThanOrEqual(0)

        await skip.focus()
        const after = await place()
        expect(after.top, 'the focused link starts inside the window').toBeGreaterThanOrEqual(0)
        expect(after.left).toBeGreaterThanOrEqual(0)
        expect(after.right, 'and ends inside it').toBeLessThanOrEqual(after.window.width)
        await expect(skip).toBeInViewport({ ratio: 1 })
        await page.screenshot({ path: shot(`skip-link-${ratio.toFixed(2)}-${width}-${test.info().project.name}`) })

        await page.locator('#main').focus()
        expect((await place()).bottom, 'it goes out of sight again when the focus leaves').toBeLessThanOrEqual(0)
      })
    }
  }

  // KR-REQ-13.20: text streaming into a conversation carries no animation and no transition, of
  // any property, on the text or on anything that contains it, from the moment it is inserted and
  // through every update that follows, so nothing stands between the text and the person reading
  // it.
  test('streamed text is not animated', async ({ page }) => {
    await openSession(page)
    // From here on, every transition and animation the engine starts is recorded with whether it
    // runs on the streamed node, inside it, or on something that contains it; so is every one
    // still running each time the page changes.
    await page.evaluate(() => {
      const streamed = '[data-node-id="streamed-1"]'
      const motion: string[] = []
      const record = (what: string, target: EventTarget | null) => {
        if (!(target instanceof Element)) return
        if (target.closest(streamed) === null && target.querySelector(streamed) === null) return
        motion.push(`${what} on ${target.tagName.toLowerCase()}.${target.className}`)
      }
      for (const type of ['transitionrun', 'animationstart']) {
        document.addEventListener(
          type,
          (event) => {
            const name =
              event instanceof TransitionEvent
                ? event.propertyName
                : (event as AnimationEvent).animationName
            record(`${type} ${name}`, event.target)
          },
          true
        )
      }
      const running = () => {
        for (const animation of document.getAnimations()) {
          const effect = animation.effect
          record(
            `running ${animation.constructor.name}`,
            effect instanceof KeyframeEffect ? effect.target : null
          )
        }
      }
      new MutationObserver(running).observe(document.body, {
        subtree: true,
        childList: true,
        characterData: true,
        attributes: true
      })
      ;(window as unknown as { krMotion: () => string[] }).krMotion = () => {
        running()
        return motion
      }
    })

    // The node arrives, and then its text grows the way a streamed answer does, one revision at a
    // time, each one drawn before the next arrives.
    const words = ['kr-streamed', 'text', 'that', 'keeps', 'arriving']
    for (let revision = 1; revision <= words.length; revision += 1) {
      const text = words.slice(0, revision).join(' ')
      await page.evaluate(
        ({ revision, text }) => {
          window.krTestHost?.appendNode({
            id: 'streamed-1',
            revision: String(revision),
            body: { kind: 'message', author: 'agent', text }
          } as never)
        },
        { revision, text }
      )
      await expect(page.getByText(text, { exact: true })).toBeVisible({
        timeout: PRESENTATION_DEADLINE
      })
    }
    const motion = await page.evaluate(
      () =>
        new Promise<string[]>((resolve) => {
          // Two frames, so anything the last change started has been started and reported.
          requestAnimationFrame(() => {
            requestAnimationFrame(() => {
              resolve((window as unknown as { krMotion: () => string[] }).krMotion())
            })
          })
        })
    )
    expect(motion).toEqual([])

    // The same record sees motion where there is some: a transform eased on the node itself.
    const moved = await page.evaluate(
      () =>
        new Promise<string[]>((resolve) => {
          const node = document.querySelector<HTMLElement>('[data-node-id="streamed-1"]')
          if (!node) {
            resolve([])
            return
          }
          node.style.transition = 'transform 150ms'
          requestAnimationFrame(() => {
            node.style.transform = 'translateY(4px)'
            requestAnimationFrame(() => {
              requestAnimationFrame(() => {
                resolve((window as unknown as { krMotion: () => string[] }).krMotion())
              })
            })
          })
        })
    )
    expect(moved.some((entry) => entry.includes('transform'))).toBe(true)
  })

  // KR-REQ-13.20: a change the keyboard made is not animated.
  test('a keyboard change is not animated', async ({ page }) => {
    await open(page)
    await page.keyboard.press('Tab')
    await expect(page.locator('html')).toHaveAttribute('data-input', 'keyboard')
    const duration = await page
      .getByRole('button', { name: 'Sessions' })
      .evaluate((element) => getComputedStyle(element).transitionDuration)
    expect(duration.split(',').every((value) => value.trim() === '0s')).toBe(true)
  })
})

/**
 * Starts recording every transition and animation the engine runs on an element matching
 * `selector`, inside one, or on anything that contains one. `krFeedbackMotion` returns the record.
 */
async function recordMotion(page: Page, selector: string): Promise<void> {
  await page.evaluate((selector) => {
    const motion: string[] = []
    const record = (what: string, target: EventTarget | null) => {
      if (!(target instanceof Element)) return
      if (target.closest(selector) === null && target.querySelector(selector) === null) return
      motion.push(`${what} on ${target.tagName.toLowerCase()}.${String(target.className)}`)
    }
    for (const type of ['transitionrun', 'animationstart']) {
      document.addEventListener(
        type,
        (event) => {
          const name =
            event instanceof TransitionEvent ? event.propertyName : (event as AnimationEvent).animationName
          record(`${type} ${name}`, event.target)
        },
        true
      )
    }
    ;(window as unknown as { krFeedbackMotion: () => string[] }).krFeedbackMotion = () => {
      for (const animation of document.getAnimations()) {
        const effect = animation.effect
        record('running', effect instanceof KeyframeEffect ? effect.target : null)
      }
      return motion
    }
  }, selector)
}

/** What `recordMotion` saw, two frames on, so anything the last change started has started. */
async function recordedMotion(page: Page): Promise<string[]> {
  return page.evaluate(
    () =>
      new Promise<string[]>((resolve) => {
        requestAnimationFrame(() => {
          requestAnimationFrame(() => {
            resolve((window as unknown as { krFeedbackMotion: () => string[] }).krFeedbackMotion())
          })
        })
      })
  )
}

/** How far down a surface is drawn from where it sits, as the engine placed it. */
async function drawnOffset(locator: Locator): Promise<number> {
  return locator.evaluate((element) => new DOMMatrixReadOnly(getComputedStyle(element).transform).m42)
}

/** Takes hold of the open sheet's grip, and answers where the pointer is. */
async function holdSheet(page: Page): Promise<{ x: number; y: number }> {
  await page.getByTestId('open-settings').click()
  await expect(page.getByTestId('sheet')).toHaveAttribute('data-presentation', 'here', {
    timeout: PRESENTATION_DEADLINE
  })
  const box = await page.getByTestId('sheet-grip').boundingBox()
  if (!box) throw new Error('the sheet has no grip')
  const at = { x: box.x + box.width / 2, y: box.y + box.height / 2 }
  await page.mouse.move(at.x, at.y)
  await page.mouse.down()
  return at
}

/**
 * Lets go of the sheet still: a release velocity comes from the last 100 ms of the pointer, so a
 * pointer held where it is for longer than that carries none.
 */
async function releaseStill(page: Page): Promise<void> {
  await page.waitForTimeout(150)
  await page.mouse.up()
}

// KR-REQ-13.06: section 13's feedback paragraph. Input feedback is immediate, repeated keyboard
// actions and streamed text take no decorative delay, and gesture motion tracks the finger, can
// reverse during the movement and respects the preference for reduced motion.
test.describe('input feedback', () => {
  test('each key of a repeated burst has changed the text before the next arrives, and nothing moves', async ({
    page
  }) => {
    await openSession(page)
    const composer = page.getByTestId('composer-input')
    await composer.click()
    // The length of the text as each key arrives: a key the page had not yet applied when the
    // next one came would show as a length that did not move on.
    await page.evaluate(() => {
      const field = document.querySelector<HTMLTextAreaElement>('[data-testid="composer-input"]')
      const lengths: number[] = []
      field?.addEventListener('keydown', () => lengths.push(field.value.length), true)
      ;(window as unknown as { krLengths: () => number[] }).krLengths = () => [
        ...lengths,
        field?.value.length ?? -1
      ]
    })
    await recordMotion(page, '[data-testid="composer"]')

    // Typed, then one key held so it repeats, then deleted a key at a time.
    await page.keyboard.type('x'.repeat(30))
    for (let repeat = 0; repeat < 20; repeat += 1) await page.keyboard.down('y')
    await page.keyboard.up('y')
    for (let press = 0; press < 25; press += 1) await page.keyboard.press('Backspace')
    await expect(composer).toHaveValue(`${'x'.repeat(25)}`)

    const lengths = await page.evaluate(() =>
      (window as unknown as { krLengths: () => number[] }).krLengths()
    )
    const typed = Array.from({ length: 30 }, (_, index) => index)
    const held = Array.from({ length: 20 }, (_, index) => 30 + index)
    const deleted = Array.from({ length: 25 }, (_, index) => 50 - index)
    expect(lengths).toEqual([...typed, ...held, ...deleted, 25])
    expect(await recordedMotion(page)).toEqual([])
    await page.screenshot({ path: shot(`feedback-keys-13.06-${test.info().project.name}`) })
  })

  test('a held arrow key moves through the views one press at a time, with nothing animated', async ({
    page
  }) => {
    await openSession(page)
    const views = page.getByRole('tablist', { name: 'View' })
    await views.getByRole('tab', { name: 'Conversation' }).focus()
    // The view selected as each press arrives.
    await page.evaluate(() => {
      const selected: string[] = []
      document.addEventListener(
        'keydown',
        () => {
          const tab = document.querySelector('[role="tablist"][aria-label="View"] [aria-selected="true"]')
          selected.push(tab?.textContent ?? '')
        },
        true
      )
      ;(window as unknown as { krSelected: () => string[] }).krSelected = () => selected
    })
    await recordMotion(page, '[role="tablist"][aria-label="View"]')

    for (let repeat = 0; repeat < 4; repeat += 1) await page.keyboard.down('ArrowRight')
    await page.keyboard.up('ArrowRight')

    expect(await page.evaluate(() => (window as unknown as { krSelected: () => string[] }).krSelected())).toEqual(
      ['Conversation', 'Terminal', 'Output', 'Conversation']
    )
    await expect(views.getByRole('tab', { name: 'Terminal' })).toHaveAttribute('aria-selected', 'true')
    expect(await recordedMotion(page)).toEqual([])
  })

  test('streamed text is drawn whole as it arrives, never revealed or faded in', async ({ page }) => {
    await openSession(page)
    // Every state the streamed node is drawn in: its text and its opacity, from the moment it is
    // inserted.
    await page.evaluate(() => {
      const drawn: string[] = []
      const look = () => {
        const node = document.querySelector<HTMLElement>('[data-node-id="streamed-2"]')
        if (!node) return
        let opacity = 1
        for (let around: Element | null = node; around; around = around.parentElement) {
          opacity *= Number(getComputedStyle(around).opacity)
        }
        drawn.push(`${opacity} ${node.querySelector('.message-content > p')?.textContent ?? ''}`)
      }
      new MutationObserver(look).observe(document.body, {
        subtree: true,
        childList: true,
        characterData: true
      })
      ;(window as unknown as { krDrawn: () => string[] }).krDrawn = () => drawn
    })
    const words = ['kr-arriving', 'text', 'drawn', 'as', 'it', 'comes']
    const revisions = words.map((_, index) => words.slice(0, index + 1).join(' '))
    for (const [index, text] of revisions.entries()) {
      await page.evaluate(
        ({ revision, text }) => {
          window.krTestHost?.appendNode({
            id: 'streamed-2',
            revision: String(revision),
            body: { kind: 'message', author: 'agent', text }
          } as never)
        },
        { revision: index + 1, text }
      )
      await expect(page.getByText(text, { exact: true })).toBeVisible({
        timeout: PRESENTATION_DEADLINE
      })
    }
    const drawn = await page.evaluate(() => (window as unknown as { krDrawn: () => string[] }).krDrawn())
    expect(drawn.length).toBeGreaterThan(0)
    for (const state of drawn) {
      const [opacity, ...text] = state.split(' ')
      expect(opacity).toBe('1')
      // Each state is a whole revision the host sent, never part of one.
      expect(revisions).toContain(text.join(' '))
    }
  })

  test('the sheet follows the pointer as it is dragged and back, before it is let go', async ({ page }) => {
    await openSession(page)
    const sheet = page.getByTestId('sheet')
    const at = await holdSheet(page)

    await page.mouse.move(at.x, at.y + 90, { steps: 6 })
    expect(await drawnOffset(sheet)).toBeCloseTo(90, 0)
    await page.screenshot({ path: shot(`feedback-drag-13.06-${test.info().project.name}`) })
    // Back up during the same movement, and past where it sits, where it resists.
    await page.mouse.move(at.x, at.y + 30, { steps: 6 })
    expect(await drawnOffset(sheet)).toBeCloseTo(30, 0)
    await page.mouse.move(at.x, at.y - 60, { steps: 6 })
    const past = await drawnOffset(sheet)
    expect(past).toBeLessThan(0)
    expect(past).toBeGreaterThan(-60)

    // Let go short of a dismissal, and it settles back where it sits.
    await page.mouse.move(at.x, at.y + 20, { steps: 6 })
    await releaseStill(page)
    await expect(sheet).toHaveAttribute('data-presentation', 'here', { timeout: PRESENTATION_DEADLINE })
    expect(await drawnOffset(sheet)).toBeCloseTo(0, 0)
  })
})

test.describe('input feedback with reduced motion', () => {
  test.use({ reducedMotion: 'reduce' })

  // KR-REQ-13.06: nothing moves by itself, and a drag is still the person's own motion.
  test('the sheet follows the pointer and back, stops at its edge, and nothing springs', async ({ page }) => {
    await openSession(page)
    const sheet = page.getByTestId('sheet')
    const at = await holdSheet(page)
    await recordMotion(page, '[data-testid="sheet"]')

    await page.mouse.move(at.x, at.y + 90, { steps: 6 })
    expect(await drawnOffset(sheet)).toBeCloseTo(90, 0)
    await page.screenshot({ path: shot(`feedback-drag-reduced-13.06-${test.info().project.name}`) })
    await page.mouse.move(at.x, at.y + 30, { steps: 6 })
    expect(await drawnOffset(sheet)).toBeCloseTo(30, 0)
    // Past where it sits it stops dead: stretching past the edge is motion of its own.
    await page.mouse.move(at.x, at.y - 60, { steps: 6 })
    expect(await drawnOffset(sheet)).toBeCloseTo(0, 0)

    // Let go short of a dismissal, and it is back where it sits at once.
    await page.mouse.move(at.x, at.y + 40, { steps: 6 })
    await releaseStill(page)
    expect(await drawnOffset(sheet)).toBeCloseTo(0, 0)
    await expect(sheet).toHaveAttribute('data-presentation', 'here', { timeout: PRESENTATION_DEADLINE })
    // Nothing travelled by itself: the only motion the surface had was the pointer's.
    const motion = await recordedMotion(page)
    expect(motion.filter((entry) => entry.includes('transform'))).toEqual([])

    // A drag far enough still dismisses it, by a fade.
    await page.mouse.move(at.x, at.y)
    await page.mouse.down()
    await page.mouse.move(at.x, at.y + 420, { steps: 6 })
    await page.mouse.up()
    await expect(sheet).toBeHidden({ timeout: PRESENTATION_DEADLINE })
  })
})

// KR-REQ-07.21: a stock shell is an explicit choice, and what it does not do is shown before the
// session exists and in the session's status, wherever the session is shown.
test.describe('a new session and its shell', () => {
  test('shows the difference before creation, and a stock shell in the status once it exists', async ({
    page
  }) => {
    const engine = test.info().project.name
    await open(page)
    await page.getByRole('button', { name: 'Sessions' }).click()
    await page.getByRole('button', { name: 'New session' }).click()
    const sheet = page.getByTestId('sheet')
    await expect(sheet).toHaveAttribute('data-presentation', 'here', { timeout: PRESENTATION_DEADLINE })
    const difference = sheet.getByTestId('shell-difference')
    await expect(difference).toHaveAttribute('data-chosen', 'managed')

    await sheet.getByRole('radio', { name: /Stock shell/ }).check()
    await expect(difference).toHaveAttribute('data-chosen', 'native_compat')
    await sheet.getByRole('textbox', { name: 'Directory' }).fill('/Users/rs/work/notes')
    await expect(difference).toContainText('Does what the shell does, and can close the session')
    await still(page, 'shell-difference-before-creation-07.21')

    await sheet.getByRole('button', { name: 'Create session' }).click()
    // The view that opens is the created session's: the host read it by the identifier the
    // creation gave, and its directory is the one that was typed.
    await expect(page.locator('.session-meta')).toHaveText('/Users/rs/work/notes')
    const status = page.getByTestId('shell-mode')
    await expect(status).toContainText('Stock shell')
    await expect(status).toContainText('Ctrl-D can close this session')
    await expect(page.getByTestId('sheet')).toBeHidden({ timeout: PRESENTATION_DEADLINE })
    await still(page, 'shell-status-session-07.21')

    // The message that says the session started is still due to go, and it goes from the sheet the
    // settings open in: the sheet shrinks by the room the message had and everything in it moves
    // down. A press aimed at a control while that happens is released on what the move left there.
    await expect(page.locator('.toast')).toHaveCount(0, { timeout: PRESENTATION_DEADLINE })
    await page.getByTestId('open-settings').click()
    await page.getByRole('button', { name: 'This session' }).click()
    await expect(page.getByTestId('session-shell')).toContainText('Stock shell, /bin/zsh')
    await expect(page.getByTestId('sheet')).toHaveAttribute('data-presentation', 'here', {
      timeout: PRESENTATION_DEADLINE
    })
    await still(page, 'shell-status-settings-07.21')
    await page.keyboard.press('Escape')

    await page.getByRole('button', { name: 'Sessions' }).click()
    await expect(page.getByTestId('session-row-4')).toContainText('Stock shell')
    await expect(page.getByTestId('session-row-1')).not.toContainText('Stock shell')
    await still(page, 'shell-status-list-07.21')
    expect(engine).not.toBe('')
  })
})

// KR-REQ-26.13: the shell a new session starts on is the host's answer, and the sheet says which
// rung of the host's order gave it, at every width the window has.
test.describe('a new session on the shell the host defaults to', () => {
  test('starts on the host’s configured shell and says where that came from', async ({ page }) => {
    await open(page)
    await page.evaluate(() => {
      window.krTestHost?.withDefaultShell('native_compat', 'host_configuration')
    })
    await page.getByRole('button', { name: 'Sessions' }).click()
    await page.getByRole('button', { name: 'New session' }).click()
    const sheet = page.getByTestId('sheet')
    await expect(sheet).toHaveAttribute('data-presentation', 'here', { timeout: PRESENTATION_DEADLINE })
    await expect(sheet.getByRole('radio', { name: /Stock shell/ })).toBeChecked()
    const said = sheet.getByTestId('shell-default')
    await expect(said).toContainText('This host starts a stock shell unless a session asks for another')
    await expect(said).toContainText('chosen in its configuration')
    await still(page, 'shell-default-from-configuration-26.13')

    await sheet.getByRole('radio', { name: /Managed shell/ }).check()
    await expect(said).toContainText('Your choice here is for this session only')
    // Nothing the sheet says spills past its own width.
    const overflow = await sheet.evaluate((element) => element.scrollWidth - element.clientWidth)
    expect(overflow).toBeLessThanOrEqual(0)
  })
})

// KR-REQ-13.17: a pinch on the phone's terminal scales the text around the point between the
// fingers, as far as they go and back, and settles on a zoom step only when they lift. Two fingers
// are sent through Chromium's own input pipeline, which WebKit's driver has no way to do.
test.describe('the phone terminal under two fingers', () => {
  test.use({ hasTouch: true, viewport: { width: 412, height: 915 } })

  test('scales around the point between the fingers as they spread and come back, and settles on lifting', async ({
    page,
    browserName
  }) => {
    test.skip(browserName !== 'chromium', 'two touches at once are sent through the Chromium protocol')
    await page.goto(`/harness.html?surface=android&session=8a7b6c50-22bb-4c3d-8e4f-000000000101`)
    await page.getByRole('tab', { name: 'Terminal' }).click()
    const line = page.getByTestId('mobile-terminal-line').nth(4)
    await expect(line).toContainText('test result')
    const surface = page.getByTestId('mobile-terminal')
    const box = await surface.boundingBox()
    if (!box) throw new Error('the terminal has no box')
    const between = { x: box.x + box.width / 2, y: box.y + box.height / 2 }
    const session = await page.context().newCDPSession(page)
    const fingers = (spread: number) =>
      [-1, 1].map((side, id) => ({ x: between.x + (side * spread) / 2, y: between.y, id }))
    // Where the line's corner is drawn, once the frame that takes in the last movement is drawn:
    // the engine hands a page its touch movements a frame at a time.
    const glyph = () =>
      line.evaluate(
        (element) =>
          new Promise<{ x: number; y: number }>((resolve) => {
            requestAnimationFrame(() => {
              requestAnimationFrame(() => {
                const first = element.getBoundingClientRect()
                resolve({ x: first.left, y: first.top })
              })
            })
          })
      )

    const at = await glyph()
    await session.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: fingers(100) })
    for (const spread of [120, 140, 160, 180, 160, 140]) {
      await session.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: fingers(spread) })
      const factor = spread / 100
      // What was under a point stays under it as the text grows: the line's corner is scaled
      // away from the point between the fingers by exactly the factor they reached.
      const now = await glyph()
      expect(now.x, `across at ${factor}`).toBeCloseTo(between.x + (at.x - between.x) * factor, 0)
      expect(now.y, `down at ${factor}`).toBeCloseTo(between.y + (at.y - between.y) * factor, 0)
    }
    await page.screenshot({ path: shot(`phone-pinch-13.17-${test.info().project.name}`) })
    await session.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] })
    // Lifted at 1.4: the step nearest is 150%, and the text is drawn at it with no scale left over.
    // The step is told in the tray under the terminal.
    await page.getByRole('button', { name: 'More keys and options' }).click()
    await expect(page.getByText('Zoom 150%')).toBeVisible()
    expect(
      await surface.evaluate((element) => (element.firstElementChild as HTMLElement).style.transform)
    ).toBe('')
  })
})

// KR-REQ-13.17: where the platform pans the page to keep a focused field in sight, the shell goes
// with the visual viewport, so what it holds is where the person sees it and nothing is above the
// screen; the page gains nothing to scroll by it.
test.describe("the phone's shell and a page the platform panned", () => {
  for (const surface of ['ios', 'android'] as const) {
    test(`follows the visual viewport by as much as it was panned, on ${surface}`, async ({ page }) => {
      await page.setViewportSize({ width: 390, height: 844 })
      await page.goto(`/harness.html?surface=${surface}`)
      await page.locator('.m-shell').waitFor()
      const shell = () =>
        page.locator('.m-shell').evaluate((element) => {
          const box = element.getBoundingClientRect()
          return { top: box.top, height: box.height, scroll: document.documentElement.scrollHeight }
        })
      const at = await shell()
      expect(at.top).toBe(0)
      await page.evaluate(() => {
        document.documentElement.style.setProperty('--pan', '200px')
      })
      const panned = await shell()
      expect(panned.top, 'the shell goes down with the visual viewport').toBe(200)
      expect(panned.height, 'and keeps its height').toBe(at.height)
      expect(panned.scroll, 'the page gains nothing to scroll').toBeLessThanOrEqual(Math.max(at.scroll, 844))
    })
  }
})

// KR-REQ-13.17: a session that cannot be shown whole above a software keyboard scrolls, and the
// field being typed into is always above the keyboard and wholly in view, where the platform
// panned the page to it and the shell went with the visual viewport. Each case is a keyboard and a
// pan as a platform reported them, through the visual viewport the page reads them from: the first
// focus and a later one at a person's own text size on a phone's width, a phone on its side, and
// the sizes where the session fits whole.
test.describe("the phone's field above a keyboard the platform panned the page for", () => {
  const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
  /** The draft field of the conversation, and the field that is the program's keyboard once control is taken. */
  const DRAFT_FIELD = 'textarea[id^="composer-"]'
  const PROGRAM_FIELD = 'textarea[data-program-keyboard]'
  const CASES: readonly { readonly seen: Seen; readonly keyboard: number; readonly pan: number; readonly fits: boolean }[] = [
    { seen: { width: 320, height: 658, scale: '200%' }, keyboard: 399, pan: 297, fits: false },
    { seen: { width: 320, height: 658, scale: '200%' }, keyboard: 259, pan: 227, fits: false },
    { seen: { width: 844, height: 390, scale: '100%' }, keyboard: 210, pan: 90, fits: false },
    { seen: { width: 390, height: 844, scale: '100%' }, keyboard: 336, pan: 0, fits: true },
    { seen: { width: 390, height: 844, scale: '100%' }, keyboard: 312, pan: 241, fits: true }
  ]

  /**
   * Where the shell's scrolling area is once nothing moves it any more: the platform may scroll it a
   * frame or two after a field takes the focus, and what the session does is measured from there.
   */
  async function settledScroll(page: Page): Promise<number> {
    let last = -1
    let steady = 0
    for (let tries = 0; tries < 40 && steady < 3; tries += 1) {
      await page.waitForTimeout(60)
      const now = await page.evaluate(() => document.querySelector('.m-main')?.scrollTop ?? -1)
      steady = now === last ? steady + 1 : 0
      last = now
    }
    return last
  }

  /**
   * How many animation frames in a row nothing about the field's layout may change before the page
   * has finished answering a keyboard. It counts frames and not time: what a frame costs is the
   * machine's answer, and a page that answers in steps needs frames to take them.
   */
  const STEADY_FRAMES = 10

  /**
   * What the person sees of the field once the page has finished answering the keyboard, and what is
   * wrong with it while it has not.
   *
   * The page answers a keyboard in steps. It places the field at once, and what that moves is worked
   * out again in the frames after, until nothing has changed for a moment: the field can rest on the
   * keyboard's edge, whole, in the first reading, then be above the edge and cut by the box around
   * it in the next frame, and under the keyboard in the one after. A reading taken between steps
   * says which step it caught, and two readings taken one after the other can each catch another. So
   * the rest and the view of the field are read from one frame, and only once the layout has not
   * moved through `STEADY_FRAMES` frames in a row; a field that is not whole or does not rest by
   * then is said in words, and the wait for it is bounded as the other layout waits are.
   */
  async function settledField(
    page: Page,
    onTheEdge: boolean,
    state = 'the keyboard',
    fieldSelector = DRAFT_FIELD
  ): Promise<void> {
    await expect
      .poll(
        () =>
          page.evaluate(
            ([steadyFrames, mustRestOnTheEdge, selector]) =>
              new Promise<string>((resolve) => {
                let key = ''
                let steady = 0
                let frames = 0
                const look = () => {
                  const field = document.querySelector(selector)
                  const shell = document.querySelector('.m-shell')
                  if (field === null || shell === null) return { said: 'no field', key: 'none' }
                  const box = field.getBoundingClientRect()
                  const shellBox = shell.getBoundingClientRect()
                  const covered =
                    parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--keyboard')) || 0
                  // How far the field runs outside what a person sees of it: outside any box around
                  // it that clips what it holds, as `hiddenPart` reads it.
                  let top = 0
                  let bottom = window.innerHeight
                  const areas: number[] = []
                  for (let around = field.parentElement; around !== null; around = around.parentElement) {
                    const style = getComputedStyle(around)
                    if (style.overflowY === 'visible' && style.overflowX === 'visible') continue
                    const clip = around.getBoundingClientRect()
                    top = Math.max(top, clip.top)
                    bottom = Math.min(bottom, clip.bottom)
                    areas.push(clip.top, clip.bottom, around.scrollTop)
                  }
                  const hidden = Math.max(0, top - box.top) + Math.max(0, box.bottom - bottom)
                  // Under the conversation the foot of the session is the composer's line: the field and
                  // its controls. Where the controls stand under the field they are the line's foot and
                  // the field stands whole above them; otherwise the field is the foot.
                  const line = field.matches('textarea:not([data-program-keyboard])') ? field.closest('.ms-composer-line') : null
                  const foot = line === null ? box.bottom : line.getBoundingClientRect().bottom
                  const controls = line?.querySelector('.ms-composer-actions') ?? null
                  const controlsTop = controls === null ? null : controls.getBoundingClientRect().top
                  const runsInto = controlsTop !== null && controlsTop > box.top + 1 && box.bottom > controlsTop + 1
                  const off = Math.round(foot - (shellBox.bottom - covered))
                  // Under the terminal the field is the foot of the session and rests on the
                  // keyboard's edge. Under the conversation, in a session that fits whole, the line
                  // is above the edge or on it; in one that does not, the session is scrolled until
                  // the line's foot is on the edge.
                  const rests = mustRestOnTheEdge ? Math.abs(off) <= 1 : off <= 1
                  const said = !rests
                    ? off > 0
                      ? `${off} px under the keyboard`
                      : `${-off} px above the keyboard`
                    : hidden > 1
                      ? `${Math.round(hidden * 10) / 10} px of the field is clipped`
                      : runsInto
                        ? 'the field runs into the controls under it'
                        : box.bottom <= shellBox.top
                          ? 'the field is above the top of what the person sees'
                          : 'where it rests'
                  const moved = [box.top, box.bottom, foot, shellBox.top, shellBox.bottom, covered, ...areas]
                  return { said, key: moved.map((value) => Math.round(value * 10) / 10).join(',') }
                }
                const step = () => {
                  const now = look()
                  steady = now.key === key ? steady + 1 : 1
                  key = now.key
                  if (steady >= steadyFrames) return resolve(now.said === 'where it rests' ? 'settled' : now.said)
                  frames += 1
                  // A page still moving after a good many frames is looked at again by the wait.
                  if (frames >= 600) return resolve(`still moving: ${now.said}`)
                  requestAnimationFrame(step)
                }
                requestAnimationFrame(step)
              }),
            [STEADY_FRAMES, onTheEdge, fieldSelector] as const
          ),
        {
          timeout: PRESENTATION_DEADLINE,
          message: `the field rests where it should, whole in view, once the layout is steady under ${state}`
        }
      )
      .toBe('settled')
  }

  /**
   * Replaces the visual viewport with one the test moves, as a platform does: a keyboard takes
   * `covered` pixels of the height and the page is panned `panned` pixels, and the page measures
   * both from it, as it does from a real one.
   */
  async function withViewport(page: Page): Promise<(covered: number, panned: number) => Promise<void>> {
    await page.addInitScript(() => {
      class Moved extends EventTarget {
        covered = 0
        offsetTop = 0
        readonly scale = 1
        get height(): number {
          return window.innerHeight - this.covered
        }
      }
      const fake = new Moved()
      Object.defineProperty(window, 'visualViewport', { configurable: true, value: fake })
      ;(window as unknown as { krMoveViewport: (covered: number, panned: number) => void }).krMoveViewport = (
        covered,
        panned
      ) => {
        fake.covered = covered
        fake.offsetTop = panned
        fake.dispatchEvent(new Event('resize'))
        fake.dispatchEvent(new Event('scroll'))
      }
    })
    return (covered, panned) =>
      page.evaluate(
        ([k, p]) =>
          (window as unknown as { krMoveViewport: (covered: number, panned: number) => void }).krMoveViewport(
            k,
            p
          ),
        [covered, panned]
      )
  }

  for (const surface of ['ios', 'android'] as const) {
    for (const pane of ['conversation', 'terminal'] as const) {
      for (const each of CASES) {
        const { seen, keyboard, pan } = each
        test(`${surface}, ${pane}, ${seen.width}×${seen.height} at ${seen.scale} text, keyboard ${keyboard}px, panned ${pan}px`, async ({
          page
        }) => {
          const move = await withViewport(page)
          await onPhone(page, surface, seen, `&session=${SESSION}`)
          if (pane === 'conversation') await page.getByRole('tab', { name: 'Chat' }).click()
          if (pane === 'terminal') {
            await page.getByRole('tab', { name: 'Terminal' }).click()
            await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
            // The terminal view has no draft field: what a person types into is the program's keyboard.
            await takeControl(page)
          }
          const fieldAt = pane === 'terminal' ? PROGRAM_FIELD : DRAFT_FIELD
          const field = page.locator(fieldAt)
          await field.focus()
          await move(keyboard, pan)
          // What the person sees: from the top of the visual viewport, which the shell goes with, to
          // where the keyboard begins at the shell's foot. Under the terminal the field is the foot of
          // the session and rests on the keyboard's edge; under the conversation the foot is the
          // composer's line, the field with its controls (under the field where it has a row of its
          // own): in a session that fits whole the line is above the edge or on it; in one that does
          // not, the session is scrolled until the line's foot is on the edge, with the field whole
          // above its controls. Whole in view means no box around it (the composer's own scrolling
          // area, the session's, the shell) clips any of it, which its rectangle alone does not say.
          await settledField(page, pane === 'terminal' || !each.fits, 'the keyboard', fieldAt)
          // Under the terminal the foot is laid on the keyboard whatever the room: the order in which the parts gave way is
          // read at this size. The floors fit the room at 390 by 844 (the body keeps its floor); at 320 by 658 with the
          // largest text under a keyboard of 399 or 259 and on a phone on its side (844 by 390, a keyboard of 210) the
          // room above the keyboard is short, and the branch is the one the measured sum names.
          if (pane === 'terminal') {
            await expectGivingWay(
              page,
              await roomSums(page),
              `${surface}, ${String(seen.width)}×${String(seen.height)} at ${seen.scale} text, keyboard ${String(keyboard)}px, panned ${String(pan)}px`
            )
          }
        })
      }
    }
  }

  for (const surface of ['ios', 'android'] as const) {
    test(`follows a keyboard that changes its height and goes, on ${surface}, and leaves the session where it was`, async ({
      page
    }) => {
      const move = await withViewport(page)
      await onPhone(page, surface, { width: 320, height: 658, scale: '200%' }, `&session=${SESSION}`)
      await page.getByRole('tab', { name: 'Terminal' }).click()
      await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
      await takeControl(page)
      const field = page.locator(PROGRAM_FIELD)
      await field.focus()
      const scrolled = () => page.evaluate(() => document.querySelector('.m-main')?.scrollTop ?? -1)
      const before = await settledScroll(page)
      // A keyboard first as tall as it is while it announces itself, with the page panned, and then
      // as tall as it stays, with the pan gone: the field is on its edge each time, never short of
      // it by what the first state needed.
      for (const [covered, panned] of [[399, 297], [259, 0], [312, 241], [259, 227]] as const) {
        await move(covered, panned)
        await settledField(page, true, `a keyboard of ${covered}px, panned ${panned}px`, PROGRAM_FIELD)
      }
      // The last keyboard stands: the foot lies whole above it, and the body has what the sums say (at 320 by 658 at 200
      // per cent with a keyboard of 259 the branch is the one the measured sum names).
      await expectGivingWay(page, await roomSums(page), `a keyboard of 259px, panned 227px on ${surface}`)
      await field.blur()
      await move(0, 0)
      await expect.poll(scrolled, { message: 'the session is where it was before the keyboard' }).toBe(before)
    })

    test(`keeps the field whole in view when the keyboard becomes shorter than the bar under the session, on ${surface}`, async ({
      page
    }) => {
      const move = await withViewport(page)
      await onPhone(page, surface, { width: 320, height: 658, scale: '200%' }, `&session=${SESSION}`)
      await page.getByRole('tab', { name: 'Terminal' }).click()
      await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
      await takeControl(page)
      const field = page.locator(PROGRAM_FIELD)
      await field.focus()
      // A tall keyboard leaves the field whole on its edge: the terminal view lays its foot on the keyboard
      // itself and the shell's scrolling area is not turned. Then only a suggestion bar is left, which
      // is shorter than the tab bar under the session: the field is then above the keyboard where it
      // lies, and is not moved to a place below the room the session has.
      await move(399, 297)
      await settledField(page, true, 'a keyboard of 399px, panned 297px', PROGRAM_FIELD)
      await expectGivingWay(page, await roomSums(page), `a keyboard of 399px, panned 297px on ${surface}`)
      await move(48, 0)
      await settledField(page, false, 'a keyboard of 48px', PROGRAM_FIELD)
    })

    test(`leaves the shell's scrolling area where it was when the person leaves the session with the keyboard up, on ${surface}`, async ({
      page
    }) => {
      const move = await withViewport(page)
      await onPhone(page, surface, { width: 320, height: 658, scale: '200%' }, `&session=${SESSION}`)
      await page.getByRole('tab', { name: 'Terminal' }).click()
      await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
      await takeControl(page)
      await page.locator(PROGRAM_FIELD).focus()
      const scrolled = () => page.evaluate(() => document.querySelector('.m-main')?.scrollTop ?? -1)
      // The platform's own scroll to the field that took the focus is set aside: the area is put at its
      // top, and the session's own scrolling is measured from there. What stands above the field is not
      // the same with a keyboard and without (the control beside the view switch and the row of agent
      // starts stand while none is up and give way to one), so a place measured with them would not be
      // one that the session's scroll must pass.
      await page.evaluate(() => {
        const main = document.querySelector('.m-main')
        if (main !== null) main.scrollTop = 0
      })
      const before = await settledScroll(page)
      await move(399, 297)
      // Let the session settle on its field, so what is put back is the whole of what it did. The terminal view
      // lays its foot on the keyboard itself: the shell's scrolling area is not turned for the field.
      await settledField(page, true, 'a keyboard of 399px, panned 297px', PROGRAM_FIELD)
      await expectGivingWay(page, await roomSums(page), `a keyboard of 399px, panned 297px on ${surface}`)
      // Away from the session while the keyboard is still up: what the destination opens on is not
      // scrolled by what the session did. A session has no tab bar: its own bar's way back is the way
      // out, and the platform has panned the page past it, so it is pressed as a pointer would press it,
      // not scrolled to.
      await page.getByRole('button', { name: /^Back to / }).dispatchEvent('click')
      await expect(page.locator('.m-session')).toHaveCount(0)
      // The way back opened the list of sessions: its own heading stands where the session's bar stood.
      await expect(page.getByRole('heading', { level: 1, name: 'Sessions' })).toBeVisible()
      expect(
        await page.evaluate(() => {
          const main = document.querySelector('.m-main')
          return main ? main.scrollHeight - main.clientHeight : -1
        }),
        'the destination holds more than it shows, so it can keep a position'
      ).toBeGreaterThan(before)
      // No further down than the session was before it scrolled to its field: its own scrolling is
      // not carried into the next view.
      await expect.poll(scrolled, { message: 'the destination opens where it would have' }).toBeLessThanOrEqual(before)
    })
  }
})

// KR-REQ-13.09: the phone's settings open over a live session and leave it behind them, whole at a
// person's own text size: the bar's controls, the sheet's edges and each appearance choice.
test.describe("the phone's settings over a live session", () => {
  const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
  const SIZES: readonly Seen[] = [
    { width: 390, height: 844, scale: '100%' },
    { width: 320, height: 720, scale: '200%' }
  ]

  for (const surface of ['ios', 'android'] as const) {
    for (const seen of SIZES) {
      test(`open over the session, whole, on ${surface} at ${seen.width}×${seen.height} with text at ${seen.scale}`, async ({
        page
      }) => {
        await onPhone(page, surface, seen, `&session=${SESSION}`)
        await page.getByRole('tab', { name: 'Chat' }).click()
        const field = page.getByLabel('Message this session')
        await field.fill('a draft the sheet leaves alone')
        const settings = page.getByRole('button', { name: 'Settings' })
        const target = surface === 'ios' ? 44 : 48
        const bar = await page.locator('.m-topbar').evaluate((header) => {
          const box = (element: Element | null) => {
            const rect = element?.getBoundingClientRect()
            return rect ? { left: rect.left, right: rect.right, top: rect.top, bottom: rect.bottom } : null
          }
          return {
            title: box(header.querySelector('h1')),
            settings: box(header.querySelector('[aria-label="Settings"]')),
            back: box(header.querySelector('[aria-label="Back to sessions"]')),
            headerRight: header.getBoundingClientRect().right
          }
        })
        expect(bar.settings, 'the bar has settings').not.toBeNull()
        if (bar.settings === null || bar.title === null) return
        expect(bar.settings.right - bar.settings.left, 'settings target width').toBeGreaterThanOrEqual(target - 0.5)
        expect(bar.settings.bottom - bar.settings.top, 'settings target height').toBeGreaterThanOrEqual(target - 0.5)
        expect(bar.settings.right, 'settings stays on the screen').toBeLessThanOrEqual(seen.width + 0.5)
        expect(bar.title.right, 'the title is clear of settings').toBeLessThanOrEqual(bar.settings.left + 0.5)
        if (bar.back !== null) expect(bar.back.right, 'the title is clear of back').toBeLessThanOrEqual(bar.title.left + 0.5)

        await settings.click()
        const sheet = page.getByTestId('sheet')
        await expect(sheet).toHaveAttribute('data-presentation', 'here', { timeout: PRESENTATION_DEADLINE })
        const shown = await sheet.evaluate((element) => {
          const rect = element.getBoundingClientRect()
          const body = element.querySelector<HTMLElement>('.dialog-body')
          const cards = Array.from(element.querySelectorAll<HTMLElement>('.theme-option')).map((card) => {
            const box = card.getBoundingClientRect()
            const caption = card.querySelector<HTMLElement>('.theme-caption')
            return {
              left: box.left,
              right: box.right,
              cut: caption === null ? Infinity : caption.scrollWidth - caption.clientWidth
            }
          })
          return {
            left: rect.left,
            right: rect.right,
            bottom: rect.bottom,
            sideways: body === null ? Infinity : body.scrollWidth - body.clientWidth,
            bodyLeft: body?.getBoundingClientRect().left ?? 0,
            bodyRight: body?.getBoundingClientRect().right ?? 0,
            cards
          }
        })
        expect(shown.left, 'the sheet starts on the screen').toBeGreaterThanOrEqual(-0.5)
        expect(shown.right, 'the sheet ends on the screen').toBeLessThanOrEqual(seen.width + 0.5)
        expect(shown.bottom, 'the sheet rests on the bottom edge').toBeCloseTo(seen.height, 0)
        expect(shown.sideways, 'nothing in the sheet runs sideways').toBeLessThanOrEqual(1)
        expect(shown.cards).toHaveLength(3)
        for (const card of shown.cards) {
          expect(card.left, 'each choice starts inside the sheet').toBeGreaterThanOrEqual(shown.bodyLeft - 0.5)
          expect(card.right, 'each choice ends inside the sheet').toBeLessThanOrEqual(shown.bodyRight + 0.5)
          expect(card.cut, 'each choice names itself whole').toBeLessThanOrEqual(1)
        }
        // The session is behind the sheet, with its draft.
        await expect(field).toHaveValue('a draft the sheet leaves alone')
        await still(page, `settings-13.09-${surface}-${seen.width}x${seen.height}-${seen.scale.replace('%', '')}`)
      })
    }

    test(`rest clear of the bottom safe area on ${surface}`, async ({ page }) => {
      await onPhone(page, surface, { width: 390, height: 844, scale: '100%' }, `&session=${SESSION}`)
      // A home indicator or a gesture bar 34 px high, as the platform reports it.
      await page.evaluate(() => {
        document.documentElement.style.setProperty('--safe-bottom', '34px')
      })
      await page.getByRole('button', { name: 'Settings' }).click()
      await expect(page.getByTestId('sheet')).toHaveAttribute('data-presentation', 'here', {
        timeout: PRESENTATION_DEADLINE
      })
      const clear = await page.getByTestId('sheet').evaluate((sheet) => {
        const last = Array.from(sheet.querySelectorAll<HTMLElement>('.theme-caption')).at(-1)
        return last === undefined ? null : sheet.getBoundingClientRect().bottom - last.getBoundingClientRect().bottom
      })
      expect(clear, 'the last choice is above the indicator').not.toBeNull()
      expect(clear ?? 0).toBeGreaterThanOrEqual(34)
    })

    // Only Android has a Back key: the scripted host sends its event as the native side does.
    if (surface === 'android') {
      test(`close by the system's back first, and leave the session by the next, on ${surface}`, async ({
        page
      }) => {
        await onPhone(page, surface, { width: 390, height: 844, scale: '100%' }, `&session=${SESSION}`)
        await page.getByRole('tab', { name: 'Chat' }).click()
        await page.getByRole('button', { name: 'Settings' }).click()
        await expect(page.getByTestId('sheet')).toHaveAttribute('data-presentation', 'here', {
          timeout: PRESENTATION_DEADLINE
        })
        await page.evaluate(() => {
          window.krTestHost?.pressBack()
        })
        await expect(page.getByTestId('sheet')).toBeHidden({ timeout: PRESENTATION_DEADLINE })
        await expect(page.getByLabel('Message this session')).toBeVisible()
        await page.evaluate(() => {
          window.krTestHost?.pressBack()
        })
        await expect(page.getByLabel('Message this session')).toHaveCount(0)
        await expect(page.getByRole('heading', { level: 1 })).toHaveText('Sessions')
      })
    }
  }
})

// KR-REQ-13.15: the phone's session reads the session's retained output in a view of its own. It
// fills the room under the view switch, scrolls within it, draws no composer under it, and stays
// whole at a person's own text size.
test.describe("the phone's retained output", () => {
  const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
  const SIZES: readonly Seen[] = [
    { width: 390, height: 844, scale: '100%' },
    { width: 320, height: 720, scale: '200%' }
  ]

  for (const surface of ['ios', 'android'] as const) {
    for (const seen of SIZES) {
      test(`fills the pane under the view switch on ${surface} at ${seen.width}×${seen.height} with text at ${seen.scale}`, async ({
        page
      }) => {
        await onPhone(page, surface, seen, `&session=${SESSION}`)
        await page.getByRole('tab', { name: 'Chat' }).click()
        await page.getByLabel('Message this session').fill('a draft the output leaves alone')
        await openPhoneOutput(page)
        const output = page.getByTestId('output-scroll')
        await expect(output).toContainText('finished 900 tests')

        const placed = await page.evaluate(() => {
          const rect = (selector: string) => {
            const element = document.querySelector(selector)
            const box = element?.getBoundingClientRect()
            return box ? { left: box.left, right: box.right, top: box.top, bottom: box.bottom } : null
          }
          return {
            output: rect('[data-testid="output-scroll"]'),
            tabs: rect('.m-session [role="tablist"]'),
            sideways: document.documentElement.scrollWidth - document.documentElement.clientWidth
          }
        })
        expect(placed.output, 'the output is drawn').not.toBeNull()
        expect(placed.tabs, 'the view switch is drawn').not.toBeNull()
        if (placed.output === null || placed.tabs === null) return
        expect(placed.output.top, 'the output is under the view switch').toBeGreaterThanOrEqual(placed.tabs.bottom - 0.5)
        expect(placed.output.left, 'the output starts on the screen').toBeGreaterThanOrEqual(-0.5)
        expect(placed.output.right, 'the output ends on the screen').toBeLessThanOrEqual(seen.width + 0.5)
        expect(placed.output.bottom, 'the output ends on the screen').toBeLessThanOrEqual(seen.height + 0.5)
        expect(placed.sideways, 'the page does not run past the window').toBeLessThanOrEqual(0)
        // The composer is not drawn under it, so the output has the room the composer would take.
        await expect(page.getByLabel('Message this session')).toBeHidden()

        // The conversation has its composer back, with what was typed in it.
        await page.getByRole('tab', { name: 'Chat' }).click()
        await expect(page.getByLabel('Message this session')).toHaveValue('a draft the output leaves alone')
        await still(page, `phone-output-13.15-${surface}-${seen.width}`)
      })
    }
  }
})

// KR-REQ-13.19: the inbox's rows stay inside the screen at a person's own text size, and the count
// on the Attention tab is a circle that holds its digits at any size. At the base text size neither
// moves.
test.describe("the phone's inbox and tab count at a person's own text size", () => {
  const SIZES: readonly Seen[] = [
    { width: 320, height: 720, scale: '200%' },
    { width: 320, height: 720, scale: '150%' },
    { width: 320, height: 720, scale: '100%' },
    { width: 390, height: 844, scale: '200%' },
    { width: 390, height: 844, scale: '100%' }
  ]

  for (const surface of ['ios', 'android'] as const) {
    for (const seen of SIZES) {
      test(`keeps every row inside the screen on ${surface} at ${seen.width}×${seen.height} with text at ${seen.scale}`, async ({
        page
      }) => {
        await onPhone(page, surface, seen)
        // The inbox opens on what waits; "All" adds every other kind, so every kind is measured.
        await page.getByRole('button', { name: 'All', exact: true }).click()
        await page.locator('.m-row').first().waitFor()
        await page.locator('.nu-card, .nu-line').first().waitFor()
        const placed = await page.evaluate(() => {
          const main = document.querySelector<HTMLElement>('.m-main')
          if (main === null) throw new Error('the shell has no main area')
          const style = getComputedStyle(main)
          const frame = main.getBoundingClientRect()
          const left = frame.left + parseFloat(style.paddingLeft)
          const right = frame.right - parseFloat(style.paddingRight)
          const rows = Array.from(document.querySelectorAll<HTMLElement>('.m-row, .nu-card, .nu-line')).map((row) => {
            const box = row.getBoundingClientRect()
            return { left: box.left, right: box.right }
          })
          // Anything else in the main area that ends past the screen, but the filters, which scroll
          // along their own strip.
          const outside = Array.from(main.querySelectorAll<HTMLElement>('*'))
            .filter((element) => element.closest('.m-filters') === null)
            .filter((element) => element.getBoundingClientRect().right > window.innerWidth + 0.5)
            .map((element) => `${element.tagName.toLowerCase()}.${String(element.className)}`)
          return { left, right, rows, outside, sideways: main.scrollWidth - main.clientWidth }
        })
        expect(placed.rows.length).toBeGreaterThan(0)
        expect(placed.sideways, 'nothing makes the main area scroll sideways').toBeLessThanOrEqual(1)
        expect(placed.outside, 'nothing ends past the screen').toEqual([])
        for (const [index, row] of placed.rows.entries()) {
          expect(row.left, `row ${index} starts inside the gutter`).toBeGreaterThanOrEqual(placed.left - 0.5)
          expect(row.right, `row ${index} ends inside the gutter`).toBeLessThanOrEqual(placed.right + 0.5)
          // A row takes the whole width there is.
          expect(row.right - row.left, `row ${index} takes the whole width`).toBeCloseTo(placed.right - placed.left, 0)
        }
        await still(page, `inbox-13.19-${surface}-${seen.width}x${seen.height}-${seen.scale.replace('%', '')}`)
      })

      test(`holds the count's digits in its circle on ${surface} at ${seen.width}×${seen.height} with text at ${seen.scale}`, async ({
        page
      }) => {
        await onPhone(page, surface, seen)
        const badge = page.locator('.m-tab-badge')
        await expect(badge).toBeVisible()
        for (const count of [null, '99+']) {
          const measured = await badge.evaluate((element, text) => {
            if (text !== null) element.textContent = text
            const box = element.getBoundingClientRect()
            const range = document.createRange()
            range.selectNodeContents(element)
            const digits = range.getBoundingClientRect()
            const style = getComputedStyle(element)
            return {
              width: box.width,
              height: box.height,
              digitsWidth: digits.width,
              digitsHeight: digits.height,
              padding: parseFloat(style.paddingLeft),
              root: parseFloat(getComputedStyle(document.documentElement).fontSize)
            }
          }, count)
          const label = `${count ?? 'the count'}`
          expect(measured.height, `${label}: the circle is as tall as its digits`).toBeGreaterThanOrEqual(measured.digitsHeight - 0.5)
          expect(measured.width, `${label}: the circle is as wide as its digits and their room`).toBeGreaterThanOrEqual(
            measured.digitsWidth + 2 * measured.padding - 0.5
          )
          expect(measured.width, `${label}: it is a circle or a pill, never narrower than tall`).toBeGreaterThanOrEqual(measured.height - 0.5)
          if (count === null && seen.scale === '100%') {
            // At the base text size the circle is what it was.
            expect(measured.width).toBeCloseTo(17, 0)
            expect(measured.height).toBeCloseTo(17, 0)
          }
        }
      })
    }
  }
})

test.describe('the harness control strip', () => {
  const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

  test("the harness strip's reset leaves no draft behind once the page has been reloaded", async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 844 })
    await page.goto(`/harness.html?surface=ios&session=${SESSION}`)
    await page.getByRole('tab', { name: 'Chat' }).click()
    const field = page.getByLabel('Message this session')
    await field.fill('a draft the reset must remove')
    await expect(field).toHaveValue('a draft the reset must remove')
    // The page writes what it holds as it goes, so a reset that only cleared the store would be undone.
    await page.locator('#kr-strip-toggle').click()
    await Promise.all([page.waitForEvent('load'), page.locator('#kr-strip-reset').click()])
    await page.getByRole('tab', { name: 'Chat' }).click()
    await expect(page.getByLabel('Message this session')).toHaveValue('')
    // The reset is done once: what is typed after it is kept across another reload.
    await page.getByLabel('Message this session').fill('a draft written after')
    await page.reload()
    await page.getByRole('tab', { name: 'Chat' }).click()
    await expect(page.getByLabel('Message this session')).toHaveValue('a draft written after')
  })
})

// A vacant Back position can give a long word room without moving a shorter title.
for (const surface of ['ios', 'android'] as const) {
  for (const scale of ['100%', '150%', '200%', '312%']) {
    test(`keeps the phone title whole and its controls clear on ${surface} at ${scale}`, async ({ page }) => {
      await page.emulateMedia({ reducedMotion: scale === '312%' ? 'reduce' : 'no-preference' })
      await onPhone(page, surface, { width: 320, height: 720, scale }, '&tab=hosts')
      const bar = page.locator('header.m-topbar')
      const back = bar.getByRole('button', { name: 'Back' })
      const unit = Math.min(16 * parseFloat(scale) / 100, 24)
      const target = surface === 'ios' ? 44 : 48

      for (const [tab, title] of [['hosts', 'Computers'], ['sessions', 'Sessions'], ['account', 'Account']] as const) {
        if (tab !== 'hosts') await page.goto(`/harness.html?surface=${surface}&tab=${tab}`)
        const hasBack = tab === 'account' && surface === 'ios'
        await expect(bar.getByRole('heading', { name: title, exact: true })).toBeVisible()
        await expect(back).toHaveCount(hasBack ? 1 : 0)
        await expect(bar.getByRole('button', { name: 'Settings' })).toBeVisible()
        await page.evaluate(async () => { await document.fonts.ready })
        for (const width of [320, 328, 336, 360, 390]) {
          await page.setViewportSize({ width, height: 720 })
          const seen = await bar.evaluate((header) => {
            const heading = header.querySelector('h1')!
            const range = document.createRange()
            range.selectNodeContents(heading)
            const word = range.getBoundingClientRect()
            const buttons = Array.from(header.querySelectorAll('button'), (button) => {
              const box = button.getBoundingClientRect()
              return { left: box.left, right: box.right, width: box.width, height: box.height }
            })
            return {
              size: parseFloat(getComputedStyle(heading).fontSize),
              text: parseFloat(getComputedStyle(document.documentElement).fontSize),
              lines: range.getClientRects().length,
              left: word.left, right: word.right, buttons,
              overflow: heading.scrollWidth - heading.clientWidth
            }
          })
          if (width === 320) await still(page, `phone-title-${surface}-${String(parseFloat(scale))}-${tab}`)
          expect(seen.text).toBeCloseTo(16 * parseFloat(scale) / 100, 1)
          expect(seen.size).toBeCloseTo(unit * 1.3125, 1)
          expect(seen.lines, `${title} at ${String(width)}px`).toBe(1)
          expect(seen.overflow).toBeLessThanOrEqual(1)
          for (const button of seen.buttons) {
            expect(button.width).toBeGreaterThanOrEqual(target)
            expect(button.height).toBeGreaterThanOrEqual(target)
          }
          const edge = seen.buttons.at(-1)!.left - unit / 2
          expect(seen.right).toBeLessThanOrEqual(edge + 0.5)
          expect(seen.left).toBeGreaterThanOrEqual((hasBack ? seen.buttons[0].right + unit / 2 : unit) - 0.5)
          const centred = (width + seen.right - seen.left) / 2
          expect(Math.abs(seen.right - Math.min(centred, edge))).toBeLessThanOrEqual(1)
        }
      }
      if (surface === 'ios') {
        await page.setViewportSize({ width: 320, height: 720 })
        await back.click()
        await expect(bar.locator('h1')).toHaveText('Needs you')
      }
    })
  }
}
