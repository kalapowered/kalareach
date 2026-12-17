/**
 * The conversation of a session that an agent holds lists the agent's own terminal commands at its foot, on the
 * phone (KR-REQ-12.25).
 *
 * Each entry stands whole where a person can reach it, above whatever bar stands under the conversation, is a
 * touch target, and runs past nothing, on the narrowest phone of each platform and on a short window, at the
 * ordinary text size, at 150 per cent and at the largest. A press on an entry shows the terminal and writes
 * nothing to it: the scripted host records every input that a terminal view takes, and it records none. A version
 * that the package is not qualified for gets one sentence and the act that shows the terminal; a package that
 * declares none draws nothing; where the share holds no live screen the entries stand and no act is offered.
 *
 * Every measure is read from the page as it is drawn: the room is the window cut by each box that clips or scrolls
 * the entry and by the switch row that sticks over the top of the conversation, and the bars under the conversation
 * are found by their own boxes. No height of a bar is counted here.
 */
import { platform } from 'node:os'
import { expect, test, type Locator, type Page } from './page-errors'
import { androidWindow, expectCaretInView } from './keyboard'
import { SETTLE_MS } from '../src/mobile/session/settle'
import { screenshotPath } from './evidence'
import { overrunning } from './layout'
import { LARGEST, TARGET, withSystemTextScale } from './phone-sizes'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const SHARE = '5d0e2a40-77aa-4b2c-9d3e-000000000901'

/** The plugin that recognised the session's agent: the launch surface offers a start for it, which names it. */
const PLUGIN = 'kalareach/claude-code'

/** What the session's history says, which the commands stand beside and never replace. */
const HISTORY = 'Looking into why the reconnect test is flaky.'

/** The words of the screen. */
const HEADING = 'Claude Code commands'
const UNLISTED = 'This version has no command list, so use Terminal.'
const SHOWS_TERMINAL = 'Shows Terminal'

/** The narrowest phone of each platform. */
const PHONES = [
  { surface: 'ios', name: '320x568', label: 'iOS 320 by 568', width: 320, height: 568 },
  { surface: 'android', name: '320x640', label: 'Android 320 by 640', width: 320, height: 640 }
] as const

type Phone = (typeof PHONES)[number]

/** The text sizes of the size specs: the ordinary one, 150 per cent and the largest. */
const SIZES = [
  { id: 'text-100', label: 'the default text', scale: 1 },
  { id: 'text-150', label: '150 per cent text', scale: 1.5 },
  { id: 'text-312', label: 'the largest text', scale: LARGEST }
] as const

type Size = (typeof SIZES)[number]

/** A window too short for much more than the composer and a few lines of the conversation. */
const SHORT_WINDOW = 480

/** The window of a phone at its own height, and the short one. */
function windowsOf(phone: Phone): readonly { readonly id: string; readonly label: string; readonly height: number }[] {
  return [
    { id: 'phone', label: 'on the phone', height: phone.height },
    { id: 'short', label: 'on a short window', height: SHORT_WINDOW }
  ]
}

/** What the scripted host answers to the read of the agent's terminal commands. */
type Answer = 'listed' | 'build_not_qualified' | 'none_declared'

/** What a case opens: the phone, the text size, the window's height, the host's answer, and whether the share lacks the live screen. */
interface Scene {
  readonly phone: Phone
  readonly size: Size
  readonly height: number
  readonly answer: Answer
  readonly share: boolean
}

/** The most that the page may take to read the agent's commands and draw them. */
const READ_MS = 15_000

/** The most that a box may lie outside what it is held to, in pixels. */
const EDGE = 0.5

/** What `stood` says where nothing but the thing, or what it holds, stands over the points that it tries. */
const NOTHING_ELSE = 'nothing else'

/** How many frames the geometry of a thing gets to stand still in: about two seconds. */
const STILL_FRAMES = 120

/** The most real time that the geometry of a thing gets to stand still in, whatever the frames are. */
const STILL_MS = 5000

/** The most real time that the end of the animations gets. */
const WAIT_MS = 5000

/** How long after a press the terminal's record is read for a write that would come late. */
const LATE_WRITE_MS = 500

/**
 * Opens the session of an agent whose plugin is known, with the host's answer to the read of its terminal commands,
 * and waits for the conversation. The host is told what to answer the moment it is made, before the page asks.
 */
async function openSession(page: Page, scene: Scene, absent = false): Promise<void> {
  await withSystemTextScale(page, scene.size.scale)
  await page.addInitScript(
    (host) => {
      let made: unknown
      Object.defineProperty(window, 'krTestHost', {
        configurable: true,
        get: () => made,
        set: (controls: {
          records: {
            setConversation: (session: string, answer: 'absent') => void
            setTerminalCommands: (session: string, answer: string) => void
            bindPlugin: (session: string, plugin: string) => void
          }
          standings: { answerOpens: (session: string, answer: object) => void }
        }) => {
          made = controls
          if (host.absent) controls.records.setConversation(host.session, 'absent')
          controls.records.setTerminalCommands(host.session, host.answer)
          controls.records.bindPlugin(host.session, host.plugin)
          if (host.share !== null) {
            // A share that holds the view and the input and not the live screen.
            controls.standings.answerOpens(host.session, {
              state: 'open',
              via: 'share',
              grant_id: host.share,
              actions: ['session.view', 'agent.prompt', 'terminal.input'],
              includes_live_screen: false,
              history_from_ms: null,
              ends_at_ms: null
            })
          }
        }
      })
    },
    { session: SESSION, plugin: PLUGIN, answer: scene.answer, share: scene.share ? SHARE : null, absent }
  )
  await page.setViewportSize({ width: scene.phone.width, height: scene.height })
  await page.goto(`/harness.html?surface=${scene.phone.surface}&session=${SESSION}`)
  // A session whose conversation the host serves opens on Chat; the press makes sure of it.
  await page.getByRole('tab', { name: 'Chat' }).click()
  await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'semantic')
  if (!absent) await expect(page.getByText(HISTORY)).toBeVisible()
}

/**
 * Brings `thing` to the edge or the middle of the room that a person sees of the scrollers that hold it. The only
 * scroll of a measure. The session's switch row sticks over the top of the body that scrolls and covers what goes by
 * under it, and `scrollIntoView` aims at the body's whole box, so after it the thing is moved by the scrollers that a
 * finger moves, the nearest first, until its edge or its middle stands in the room below that row.
 */
async function bring(thing: Locator, block: 'start' | 'center' | 'end'): Promise<void> {
  await thing.evaluate((node, where) => {
    node.scrollIntoView({ block: where, inline: 'nearest', behavior: 'instant' })
    const fingers: Element[] = []
    for (let up = node.parentElement; up !== null; up = up.parentElement) {
      if (/(auto|scroll)/.test(getComputedStyle(up).overflowY) && up.scrollHeight > up.clientHeight) fingers.push(up)
    }
    // The room that a person sees, as it stands now: the window cut by each box that clips or scrolls the thing, and
    // cut again below each switch row that sticks over the top.
    const room = (): { readonly top: number; readonly bottom: number } => {
      let top = 0
      let bottom = window.innerHeight
      for (let up = node.parentElement; up !== null; up = up.parentElement) {
        const style = getComputedStyle(up)
        if (!/(auto|scroll|hidden|clip)/.test(`${style.overflowX} ${style.overflowY}`)) continue
        const frame = up.getBoundingClientRect()
        top = Math.max(top, frame.top + up.clientTop)
        bottom = Math.min(bottom, frame.top + up.clientTop + up.clientHeight)
      }
      for (const row of document.querySelectorAll('.ms-switch')) {
        if (row.contains(node) || getComputedStyle(row).position !== 'sticky') continue
        top = Math.max(top, row.getBoundingClientRect().bottom)
      }
      return { top, bottom }
    }
    // The outer scroll can change the visible room. Measure it again after the first pass.
    for (let pass = 0; pass < 2; pass += 1) {
      const box = node.getBoundingClientRect()
      const seen = room()
      const goal =
        where === 'start' ? seen.top : where === 'end' ? seen.bottom - box.height : (seen.top + seen.bottom - box.height) / 2
      let owed = box.top - goal
      for (const scroller of fingers) {
        if (Math.abs(owed) < 0.01) break
        const before = scroller.scrollTop
        // WebKit can drop the fractional part of a scroll offset. Aim at the nearest whole CSS pixel.
        scroller.scrollTo({ top: Math.round(before + owed), behavior: 'instant' })
        owed -= scroller.scrollTop - before
      }
    }
  }, block)
}

/**
 * Whether the box of `thing` and the scroll of every scroller that holds it stood still for three frames in a row
 * within `STILL_FRAMES` frames and `STILL_MS` of real time: a rule of the page that moves a pane after a scroll (the
 * stream of a conversation keeps following its end) has then done so. Only a frame of the page counts toward
 * standing still: the timer is there to give up, and where no frame comes within the real time that is left the wait
 * ends false.
 */
async function standsStill(thing: Locator): Promise<boolean> {
  return thing.evaluate(
    async (node, bound) => {
      const until = performance.now() + bound.ms
      const geometry = (): string => {
        const box = node.getBoundingClientRect()
        const parts = [box.left, box.top, box.width, box.height]
        for (let up = node.parentElement; up !== null; up = up.parentElement) parts.push(up.scrollLeft, up.scrollTop)
        return parts.map((part) => part.toFixed(2)).join(',')
      }
      const frameDrawn = (): Promise<boolean> =>
        new Promise<boolean>((resolve) => {
          const giveUp = setTimeout(
            () => {
              resolve(false)
            },
            Math.max(0, until - performance.now())
          )
          requestAnimationFrame(() => {
            clearTimeout(giveUp)
            resolve(true)
          })
        })
      let last = geometry()
      let still = 0
      for (let frame = 0; frame < bound.frames && performance.now() < until; frame += 1) {
        if (!(await frameDrawn())) return false
        const now = geometry()
        still = now === last ? still + 1 : 0
        last = now
        if (still >= 3) return true
      }
      return false
    },
    { frames: STILL_FRAMES, ms: STILL_MS }
  )
}

/** What the page says of one thing where it stands now. */
interface Stood {
  /** `NOTHING_ELSE`, or what stands over the thing where a touch would meet it, with the place. */
  readonly met: string
  /** The middle of what a person sees of the thing, in the window: where a press lands. */
  readonly x: number
  readonly y: number
  readonly width: number
  readonly height: number
  /** The height of the room that the window and each scroller that holds the thing leave to it. */
  readonly room: number
  /** How far the thing's box reaches past that room at each edge: the greatest over the window and every scroller. */
  readonly past: { readonly above: number; readonly below: number; readonly left: number; readonly right: number }
  /** How far its words reach past its own box. */
  readonly wordsOut: number
  /** The bottom of its box. */
  readonly bottom: number
  /** The top of the highest bar that stands under the conversation, or null where none stands. */
  readonly barTop: number | null
}

/**
 * Reads where `thing` stands: what lies over the middle of what a person sees of it and over the middle of each of
 * its four sides (not its corners, which a rounded box does not draw); how far its box lies outside the window,
 * outside each box that clips or scrolls it, and above the lower edge of the switch row that sticks over the top of
 * the conversation; and the top of the bars under the conversation, by their own boxes.
 * It scrolls nothing.
 */
async function stood(thing: Locator): Promise<Stood> {
  return thing.evaluate((node, nothingElse) => {
    const box = node.getBoundingClientRect()
    const named = (element: Element): string =>
      `${element.tagName.toLowerCase()}${element.className === '' ? '' : `.${String(element.className).split(' ').join('.')}`}`
    // The areas a person sees: the window, and the inside of each ancestor that clips or scrolls what it holds.
    const areas = [{ left: 0, top: 0, right: window.innerWidth, bottom: window.innerHeight }]
    for (let up = node.parentElement; up !== null; up = up.parentElement) {
      const style = getComputedStyle(up)
      if (!/(auto|scroll|hidden|clip)/.test(`${style.overflowX} ${style.overflowY}`)) continue
      const frame = up.getBoundingClientRect()
      const left = frame.left + up.clientLeft
      const top = frame.top + up.clientTop
      areas.push({ left, top, right: left + up.clientWidth, bottom: top + up.clientHeight })
    }
    // The session's switch row sticks over the top of the body that scrolls and covers what goes by under it: what a
    // person sees starts at its lower edge.
    for (const row of document.querySelectorAll('.ms-switch')) {
      if (row.contains(node) || getComputedStyle(row).position !== 'sticky') continue
      areas.push({ left: 0, top: row.getBoundingClientRect().bottom, right: window.innerWidth, bottom: window.innerHeight })
    }
    const past ={ above: 0, below: 0, left: 0, right: 0 }
    for (const area of areas) {
      past.above = Math.max(past.above, area.top - box.top)
      past.below = Math.max(past.below, box.bottom - area.bottom)
      past.left = Math.max(past.left, area.left - box.left)
      past.right = Math.max(past.right, box.right - area.right)
    }
    const shown = {
      left: Math.max(...areas.map((area) => area.left)),
      top: Math.max(...areas.map((area) => area.top)),
      right: Math.min(...areas.map((area) => area.right)),
      bottom: Math.min(...areas.map((area) => area.bottom))
    }
    const part = {
      left: Math.max(box.left, shown.left),
      top: Math.max(box.top, shown.top),
      right: Math.min(box.right, shown.right),
      bottom: Math.min(box.bottom, shown.bottom)
    }
    const seenWidth = part.right - part.left
    const seenHeight = part.bottom - part.top
    const x = part.left + seenWidth / 2
    const y = part.top + seenHeight / 2
    let met = nothingElse
    if (seenWidth < 1 || seenHeight < 1) {
      met = 'nothing of it in sight'
    } else {
      const inset = Math.min(2, seenWidth / 2, seenHeight / 2)
      const points: readonly (readonly [string, number, number])[] = [
        ['its middle', x, y],
        ['its top', x, part.top + inset],
        ['its foot', x, part.bottom - inset],
        ['its left side', part.left + inset, y],
        ['its right side', part.right - inset, y]
      ]
      for (const [where, px, py] of points) {
        const over = document.elementsFromPoint(px, py)[0] ?? null
        if (over === null) {
          met = `nothing at ${where}`
          break
        }
        if (!node.contains(over)) {
          met = `${named(over)} at ${where}`
          break
        }
      }
    }
    // The lines of its words, as the eye reads them, held to its own box. Text kept for a screen reader, shrunk to a
    // point and clipped, is drawn nowhere and lies outside nothing.
    const clippedAway = (from: Element | null): boolean => {
      for (let each = from; each !== null; each = each === node ? null : each.parentElement) {
        const frame = each.getBoundingClientRect()
        if (frame.width <= 2 && frame.height <= 2 && getComputedStyle(each).overflow !== 'visible') return true
      }
      return false
    }
    let wordsOut = 0
    const walk = document.createTreeWalker(node, NodeFilter.SHOW_TEXT)
    for (let text = walk.nextNode(); text !== null; text = walk.nextNode()) {
      if (clippedAway(text.parentElement)) continue
      const range = document.createRange()
      range.selectNodeContents(text)
      for (const line of Array.from(range.getClientRects())) {
        if (line.width === 0) continue
        wordsOut = Math.max(wordsOut, box.top - line.top, line.bottom - box.bottom, box.left - line.left, line.right - box.right)
      }
    }
    let barTop: number | null = null
    for (const bar of document.querySelectorAll('.m-tabbar, .m-composer, .ms-above')) {
      if (bar.contains(node)) continue
      const frame = bar.getBoundingClientRect()
      if (frame.width === 0 || frame.height === 0) continue
      barTop = barTop === null ? frame.top : Math.min(barTop, frame.top)
    }
    return { met, x, y, width: box.width, height: box.height, room: shown.bottom - shown.top, past, wordsOut, bottom: box.bottom, barTop }
  }, NOTHING_ELSE)
}

/**
 * Holds one thing of the list to what the screen promises of it: a touch at the middle of what a person sees of it and
 * at the middle of its sides meets it and nothing else; no edge of it lies past the window or past a box that holds
 * it, sideways at any scroll and up and down once it stands in the middle of the room (or, where it is taller than
 * the room, once each edge is brought into it by a scroll); its words lie within it; its foot stands above the bars
 * that stand under the conversation; and, where `target` is given, it is as wide and as tall as a finger's target.
 */
async function expectStands(thing: Locator, what: string, target: number | null): Promise<void> {
  await bring(thing, 'center')
  expect(await standsStill(thing), `${what} stood still within ${String(STILL_FRAMES)} frames and ${String(STILL_MS)} ms of its scroll`).toBe(true)
  const middle = await stood(thing)
  expect(middle.met, `what stands over ${what}`).toBe(NOTHING_ELSE)
  expect(middle.past.left, `pixels of ${what} past the left of the window or of what holds it`).toBeLessThanOrEqual(EDGE)
  expect(middle.past.right, `pixels of ${what} past the right of the window or of what holds it`).toBeLessThanOrEqual(EDGE)
  expect(middle.wordsOut, `pixels of the words of ${what} past its own box`).toBeLessThanOrEqual(EDGE)
  if (target !== null) {
    expect(middle.width, `the width of ${what}`).toBeGreaterThanOrEqual(target - EDGE)
    expect(middle.height, `the height of ${what}`).toBeGreaterThanOrEqual(target - EDGE)
  }
  if (middle.height <= middle.room + 1) {
    expect(middle.past.above, `pixels of ${what} above its room`).toBeLessThanOrEqual(EDGE)
    expect(middle.past.below, `pixels of ${what} below its room`).toBeLessThanOrEqual(EDGE)
  }
  // Each edge is brought into the room by a scroll: the top, then the foot, which stands above the bars.
  await bring(thing, 'start')
  expect(await standsStill(thing), `${what} stood still after its scroll to its top`).toBe(true)
  const top = await stood(thing)
  expect(top.met, `what stands over the top of ${what}`).toBe(NOTHING_ELSE)
  expect(top.past.above, `pixels of ${what} above its room, at its top`).toBeLessThanOrEqual(EDGE)
  await bring(thing, 'end')
  expect(await standsStill(thing), `${what} stood still after its scroll to its foot`).toBe(true)
  const foot = await stood(thing)
  expect(foot.met, `what stands over the foot of ${what}`).toBe(NOTHING_ELSE)
  expect(foot.past.below, `pixels of ${what} below its room, at its foot`).toBeLessThanOrEqual(EDGE)
  if (foot.barTop !== null) {
    expect(foot.bottom, `the foot of ${what} against the top of the bar under the conversation, ${String(foot.barTop)}`).toBeLessThanOrEqual(
      foot.barTop + EDGE
    )
  }
}

/** Keeps a picture of the page in the evidence folder, in its state, once the animations have ended. */
async function picture(page: Page, state: string, scene: Scene, where: string): Promise<void> {
  const file = `agent-commands-${state}-${scene.phone.name}-${where}-${scene.size.id}-${test.info().project.name}`
  const ended = await page.evaluate(
    (bound) =>
      Promise.race([
        Promise.all(document.getAnimations().map((each) => each.finished.catch(() => undefined))).then(() => true),
        new Promise<boolean>((resolve) => {
          setTimeout(() => {
            resolve(false)
          }, bound)
        })
      ]),
    WAIT_MS
  )
  expect(ended, `the animations ended within ${String(WAIT_MS)} ms before the picture ${file}`).toBe(true)
  await page.screenshot({ path: screenshotPath(file) })
}

/** Presses the middle of what a person sees of `thing`, once it has stood longer than the settle time. */
async function press(page: Page, thing: Locator): Promise<void> {
  await bring(thing, 'center')
  expect(await standsStill(thing), 'the thing to press stood still after its scroll').toBe(true)
  const seen = await stood(thing)
  expect(seen.met, 'what stands over the press').toBe(NOTHING_ELSE)
  await page.waitForTimeout(SETTLE_MS + 100)
  await page.mouse.click(seen.x, seen.y)
}

/** The press ended in the terminal, and the scripted host recorded no input, no launch request and no message. */
async function expectTerminalShownAndNothingWritten(page: Page): Promise<void> {
  await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
  // The record proves nothing before a view is open to take an input.
  await expect
    .poll(() => page.evaluate(() => window.krTestHost?.terminalViews.length ?? 0), {
      message: 'a terminal view was opened by the press',
      timeout: 10_000
    })
    .toBeGreaterThan(0)
  await page.waitForTimeout(LATE_WRITE_MS)
  const inputs = await page.evaluate(
    () => window.krTestHost?.terminalViews.flatMap((view) => view.inputs.map((input) => input.kind)) ?? []
  )
  expect(inputs, 'what the terminal took (a take, a key, text, a paste or a wheel turn)').toEqual([])
  expect(await page.evaluate(() => window.krTestHost?.launches.length ?? 0), 'launch requests').toBe(0)
  expect(await page.evaluate(() => window.krTestHost?.submissions ?? 0), 'messages sent').toBe(0)
}

for (const size of [SIZES[0], SIZES[2]]) {
  test(`keeps keyboard focus in the composer after moving a draft, ${size.label}`, async ({ page, browserName }) => {
    const phone = browserName === 'webkit' ? PHONES[0] : PHONES[1]
    const scene: Scene = { phone, size, height: phone.height, answer: 'listed', share: false }
    await page.emulateMedia({ reducedMotion: 'reduce' })
    await openSession(page, scene)
    const field = page.getByRole('textbox', { name: 'Message this session' })
    const move = page.getByRole('button', { name: 'Move draft here', exact: true })
    const send = page.getByRole('button', { name: 'Send', exact: true })
    await expect(page.getByTestId('palette-commands')).toBeVisible({ timeout: READ_MS })
    await field.fill('check the draft')
    const saved = () => page.evaluate(() => window.krTestHost?.drafts.all().some((draft) => draft.text === 'check the draft'))
    await expect.poll(saved).toBe(true)
    await page.evaluate((session) => {
      window.krTestHost?.records.restartAgent(session)
      window.krTestHost?.setConnected(true)
    }, SESSION)
    await expect(move).toBeVisible({ timeout: READ_MS })
    await expect(send).toBeDisabled()
    await field.focus()
    await page.keyboard.press('Control+Shift+Tab')
    await expect(move).toBeFocused()
    await page.keyboard.press('Enter')
    await expect(move).toHaveCount(0)
    // A browser can remember the next Tab stop even when the page has lost focus.
    const line = page.locator('.ms-composer-line')
    const focus = await line.evaluate((node) => (node === document.activeElement ? 'composer' : document.activeElement?.tagName))
    expect.soft(focus, 'focus immediately after moving the draft').toBe('composer')
    await expect(line).toBeInViewport()
    await expect(send).toBeEnabled()
    await picture(page, 'draft-moved', scene, 'phone')
    await page.keyboard.press('Tab')
    await expect(field).toBeFocused()
    await expect(field).toHaveValue('check the draft')
    expect(await page.evaluate(() => window.krTestHost?.drafts.calls.filter((call) => call.kind === 'retarget'))).toHaveLength(1)
    expect(await page.evaluate(() => window.krTestHost?.submissions)).toBe(0)
  })
}

for (const phone of PHONES) {
  test(`keeps the draft choice whole when the live agent changes, ${phone.surface}`, async ({ page }) => {
    await openSession(page, { phone, size: SIZES[2], height: 568, answer: 'listed', share: false })
    const field = page.getByLabel('Message this session')
    await expect(page.getByTestId('palette-commands')).toBeVisible({ timeout: READ_MS })
    await field.fill('check the draft')
    await page.evaluate((session) => {
      window.krTestHost?.records.restartAgent(session)
      window.krTestHost?.setConnected(true)
    }, SESSION)
    const move = page.getByRole('button', { name: 'Move draft here', exact: true })
    const send = page.getByRole('button', { name: 'Send', exact: true })
    await expect(move).toBeVisible({ timeout: READ_MS })
    await expect(send).toBeDisabled()
    await expect(send).toHaveAccessibleDescription(/The conversation changed since this was written/)
    await bring(move, 'center')
    await expect.poll(() => standsStill(move)).toBe(true)
    const seen = await stood(move)
    expect(Math.max(...Object.values(seen.past), seen.wordsOut)).toBeLessThanOrEqual(EDGE)
    expect(seen.met).toBe(NOTHING_ELSE)
    await press(page, move)
    await expect(send).toBeEnabled()
    await expect(field).toHaveValue('check the draft')
    expect(await page.evaluate(() => window.krTestHost?.submissions)).toBe(0)
  })
}

// A bound agent with a listed build: every entry stands whole, each a touch target, on the narrowest phone of each
// platform and on a short window, at the three text sizes.
for (const phone of PHONES) {
  for (const size of SIZES) {
    for (const where of windowsOf(phone)) {
      test(`lists the agent's commands whole, each a touch target, ${where.label}, ${size.label}, ${phone.label}`, async ({
        page
      }) => {
        const scene: Scene = { phone, size, height: where.height, answer: 'listed', share: false }
        await openSession(page, scene)
        const list = page.getByTestId('palette-commands')
        await expect(list).toBeVisible({ timeout: READ_MS })
        await expect(page.getByTestId('palette-commands-heading')).toHaveText(HEADING)
        // The history stands, and the list is no message of it.
        await expect(page.getByTestId('palette')).toHaveAttribute('data-state', 'commands')
        await expect(page.getByText(HISTORY)).toBeVisible()
        const entries = list.getByRole('button')
        const count = await entries.count()
        expect(count, 'the list holds the commands of the listed build').toBeGreaterThan(0)
        // What a person sees first, before any scroll of the case.
        await picture(page, 'list', scene, where.id)
        for (let each = 0; each < count; each += 1) {
          const entry = entries.nth(each)
          await expect(entry, `entry ${String(each)} names its command with the marker`).toHaveText(/^\/\S/)
          await expectStands(entry, `entry ${String(each)}`, TARGET[phone.surface])
        }
        expect(await overrunning(page, '[data-testid="palette"]'), 'what runs past the window or its box').toEqual([])
      })
    }
  }
}

test.describe('reading the active command list', () => {
  test.use({ hasTouch: true, reducedMotion: 'reduce' })

  for (const change of ['reordered', 'withdrawn'] as const) {
    for (const [route, size] of [['Chat', SIZES[0]], ['Chat', SIZES[2]], ['Back', SIZES[2]]] as const) {
      test(`new reply after a command is ${change} in Terminal, ${route}, ${size.label}`, async ({ page, browserName }) => {
        const phone = browserName === 'webkit' ? PHONES[0] : PHONES[1]
        await openSession(page, { phone, size, height: 844, answer: 'listed', share: false })
        const scene = `reply-${browserName}-${change}-${route}-${size.id}`
        const list = page.getByTestId('palette-commands')
        const entries = list.locator('button[data-command]')
        const selected = list.locator('button[data-command="report4"]')
        const commands = Array.from({ length: 18 }, (_, index) => ({
          name: `report${String(index + 1)}`, summary: 'Show the results of the previous run and the time each check took.'
        }))
        const revision = await page.evaluate(({ session, commands }) => {
          const { records } = window.krTestHost!
          const { binding } = records.agentOf(session)
          records.setTerminalCommands(session, { raw: { binding, state: 'listed', commands } })
          return binding.binding_revision
        }, { session: SESSION, commands })
        await expect(entries).toHaveCount(commands.length, { timeout: READ_MS })
        await expect(list).toHaveAccessibleName(HEADING)
        await expect(selected).toHaveAccessibleDescription(SHOWS_TERMINAL)
        await page.evaluate(async () => { await document.fonts.ready })
        expect(await standsStill(list)).toBe(true)
        await selected.evaluate((node) => {
          const pane = node.closest<HTMLElement>('.m-pane')!
          pane.scrollTop += node.getBoundingClientRect().top - pane.getBoundingClientRect().top - pane.clientTop - 2
        })
        const position = async () => {
          expect(await standsStill(list)).toBe(true)
          return list.evaluate((commands) => {
            const pane = commands.closest<HTMLElement>('.m-pane')!
            const top = pane.getBoundingClientRect().top + pane.clientTop
            const first = Array.from(pane.querySelectorAll('[data-row][data-id], button[data-command]')).find((node) => {
              const rect = node.getBoundingClientRect()
              return rect.bottom > top && rect.top < top + pane.clientHeight
            })
            return {
              first: first?.getAttribute('data-command') ?? first?.getAttribute('data-id') ?? null,
              offset: first ? first.getBoundingClientRect().top - top : null,
              scroll: pane.scrollTop, fromEnd: pane.scrollHeight - pane.clientHeight - pane.scrollTop,
              height: pane.clientHeight, commands: commands.getBoundingClientRect().height
            }
          })
        }
        const held = await position()
        expect(held.first).toBe('report4')
        expect(Math.abs((held.offset ?? Infinity) - 2)).toBeLessThanOrEqual(1)
        expect(held.fromEnd).toBeGreaterThan(8)
        const notice = page.locator('[data-announcements] p').filter({ hasText: /^New message from the agent\.$/ })
        await expect(notice).toHaveCount(0)
        const tapVisible = async (control: Locator) => {
          const point = await stood(control)
          expect(point.met).toBe(NOTHING_ELSE)
          await page.touchscreen.tap(point.x, point.y)
        }
        await tapVisible(selected)
        await expectTerminalShownAndNothingWritten(page)
        await expect(list).toHaveCount(0)

        // Keep the binding. The announcement proves the reply arrived while Terminal was visible.
        const [picked] = commands.splice(3, 1)
        if (change === 'reordered') commands.splice(8, 0, picked)
        await page.evaluate(({ session, commands, revision }) => {
          const { records } = window.krTestHost!
          const { binding } = records.agentOf(session)
          if (binding.binding_revision !== revision) throw new Error('Unexpected binding change')
          records.setTerminalCommands(session, { raw: { binding, state: 'listed', commands } })
          records.appendEntry(session, 'message', 'Latest.')
        }, { session: SESSION, commands, revision })
        await expect(notice).toHaveCount(1, { timeout: READ_MS })
        await expect(page.getByRole('tab', { name: 'Terminal' })).toHaveAttribute('aria-selected', 'true')
        const chat = page.getByRole('tab', { name: 'Chat' })
        if (route === 'Chat') {
          await chat.tap()
        } else {
          // Back leaves the session. Reopening has a new keeper and no old selection to replay.
          if (phone.surface === 'android') await page.evaluate(() => window.krTestHost!.pressBack())
          else await page.getByRole('button', { name: /^Back to sessions/ }).tap()
          await expect(page.getByRole('heading', { name: 'Sessions', level: 1 })).toBeVisible()
          await page.locator(`.pl-row[data-session="${SESSION}"]`).tap()
        }
        await expect(chat).toHaveAttribute('aria-selected', 'true')
        await expect(list).toHaveAccessibleName(HEADING, { timeout: READ_MS })
        const latest = page.locator('[data-row="message"]').last().locator('.m-text')
        await expect(latest).toHaveText('Latest.')
        expect(await entries.evaluateAll((rows) => rows.map((row) => row.getAttribute('data-command'))))
          .toEqual(commands.map(({ name }) => name))
        const returned = await position()
        const initial = await stood(latest)
        console.log('CHAT-RETURN', scene, JSON.stringify({ held, returned, initial }))
        expect(returned.commands).toBeGreaterThan(returned.height)
        if (change === 'withdrawn') {
          await expect(page.locator('[data-command="report4"]')).toHaveCount(0)
        } else if (route === 'Chat') {
          expect(returned.first).toBe(held.first)
          expect(Math.abs((returned.offset ?? Infinity) - held.offset!)).toBeLessThanOrEqual(1)
          await expect(selected.locator('code')).toBeInViewport()
        }
        const idle = async () => {
          await expect(page.locator('[data-command]:focus, [data-command][data-pressed]')).toHaveCount(0)
          expect(await page.evaluate(() => {
            const host = window.krTestHost!
            return {
              opens: host.standings.opens.map((request) => request.sessionId),
              views: host.terminalViews.map(({ sessionId, closed, inputs }) => ({ sessionId, closed, inputs })),
              launches: host.launches.length, submissions: host.submissions
            }
          })).toEqual({
            opens: route === 'Chat' ? [SESSION] : [SESSION, SESSION],
            views: [{ sessionId: SESSION, closed: true, inputs: [] }], launches: 0, submissions: 0
          })
        }
        await idle()
        await page.screenshot({ path: screenshotPath(`${scene}-return`) })
        const fresh = page.getByRole('button', { name: 'New messages' })
        const offered = await fresh.count()
        if (offered) {
          await tapVisible(fresh)
          await expect(fresh).toHaveCount(0)
        }
        const landing = await position()
        const seen = await stood(latest)
        const visible = seen.met === NOTHING_ELSE && Math.max(...Object.values(seen.past)) <= 1
        console.log('CHAT-REPLY', scene, JSON.stringify({ offered, landing, seen, visible }))
        await page.screenshot({ path: screenshotPath(`${scene}-landing`) })
        await idle()
        if (route === 'Back') {
          expect(offered).toBe(0)
          expect(initial.met === NOTHING_ELSE && Math.max(...Object.values(initial.past)) <= 1,
            'fresh reopen shows the latest reply before scrolling').toBe(true)
          expect(visible).toBe(true)
          await expect(latest).toBeInViewport({ ratio: 0.99 })
        }

        // Measure the landing first. Then try a real scroll over the pane without focusing the reply.
        if (!visible) {
          const pane = page.locator('.m-pane')
          for (let step = 0; step < 6; step++) {
            const wheel = await latest.evaluate((row) => {
              const pane = row.closest<HTMLElement>('.m-pane')!
              const box = pane.getBoundingClientRect()
              const target = row.getBoundingClientRect()
              const y = box.top + pane.clientTop + pane.clientHeight / 2
              return {
                x: box.left + box.width / 2, y, start: pane.scrollTop,
                delta: Math.round(target.top + target.height / 2 - y)
              }
            })
            if (Math.abs(wheel.delta) <= 1) break
            await page.mouse.move(wheel.x, wheel.y)
            await page.mouse.wheel(0, wheel.delta)
            await expect.poll(() => pane.evaluate((box) => box.scrollTop), { timeout: 2000 }).not.toBe(wheel.start)
            expect(await standsStill(latest)).toBe(true)
            const now = await stood(latest)
            if (now.met === NOTHING_ELSE && Math.max(...Object.values(now.past)) <= 1) break
          }
          await expect(latest).toBeInViewport({ ratio: 0.99 })
          expect((await stood(latest)).met, 'the reply can be reached by scrolling').toBe(NOTHING_ELSE)
          await page.screenshot({ path: screenshotPath(`${scene}-manual`) })
          await idle()
        }
        console.log('CHAT-REACHABLE', scene, visible ? 'direct' : 'wheel')
        if (offered) {
          expect(visible, 'New messages must reveal the reply above the command list').toBe(true)
        } else if (route === 'Chat') {
          expect(visible, 'the reply is hidden and New messages is absent').toBe(true)
        }
      })
    }
  }

  async function freshChat(page: Page, surface: Phone['surface'], size: Size, count: number, reply: string | null) {
    const commands = Array.from({ length: count }, (_, index) => ({
      name: `report${String(index + 1)}`, summary: count === 1 ? 'Show results.' : 'Show the results of the previous run and the time each check took.'
    }))
    await withSystemTextScale(page, size.scale)
    await page.addInitScript(({ session, plugin, commands, reply }) => {
      let made: typeof window.krTestHost
      Object.defineProperty(window, 'krTestHost', {
        configurable: true,
        get: () => made,
        set: (host: NonNullable<typeof window.krTestHost>) => {
          made = host
          const { records } = host
          records.bindPlugin(session, plugin)
          records.beginWith(session, 'thread.started', '')
          if (reply !== null) {
            records.appendEntry(session, 'message', 'First report.')
            records.appendEntry(session, 'message', reply)
          }
          records.appendEntry(session, 'turn.ended', '')
          const { binding } = records.agentOf(session)
          records.setTerminalCommands(session, { raw: { binding, state: 'listed', commands } })
        }
      })
    }, { session: SESSION, plugin: PLUGIN, commands, reply })
    await page.setViewportSize({ width: 320, height: 844 })
    await page.goto(`/harness.html?surface=${surface}&session=${SESSION}`)
    await expect(page.getByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
    const pane = page.locator('.m-pane')
    const list = page.getByTestId('palette-commands')
    const entries = list.locator('button[data-command]')
    const fresh = page.getByRole('button', { name: 'New messages' })
    await expect(list).toHaveAccessibleName(HEADING, { timeout: READ_MS })
    await expect(pane.locator('[data-row="done"]')).toHaveCount(1)
    await expect(fresh).toHaveCount(0)
    expect(await entries.evaluateAll((rows) => rows.map((row) => row.getAttribute('data-command'))))
      .toEqual(commands.map(({ name }) => name))
    await page.evaluate(async () => { await document.fonts.ready })
    expect(await standsStill(list)).toBe(true)
    const height = await pane.evaluate((box) => box.clientHeight)
    const length = await list.evaluate((node) => node.getBoundingClientRect().height)
    return { pane, entries, fresh, height, length }
  }

  for (const scenario of ['a short list', 'no reply'] as const) {
    test(`opens at the end with ${scenario} in Chat`, async ({ page, browserName }) => {
      const surface = browserName === 'webkit' ? 'ios' : 'android'
      const short = scenario === 'a short list'
      const { pane, entries, height, length } = await freshChat(
        page, surface, SIZES[2], short ? 1 : 18, short ? 'The last check finished. '.repeat(10) : null
      )
      expect(length < height).toBe(short)
      const rows = pane.locator('[data-row="message"]')
      if (short) expect(await rows.last().evaluate((row) => row.getBoundingClientRect().height)).toBeGreaterThan(height)
      else await expect(rows).toHaveCount(0)
      expect(await pane.evaluate((box) => box.scrollHeight - box.scrollTop - box.clientHeight)).toBeLessThanOrEqual(1)
      expect((await stood(entries.last())).met).toBe(NOTHING_ELSE)
      if (short) {
        expect(Math.max(...Object.values((await stood(entries.last())).past))).toBeLessThanOrEqual(1)
        await expect(entries.last()).toBeInViewport({ ratio: 0.99 })
      }
    })
  }

  for (const size of [SIZES[0], SIZES[2]]) {
    test(`opens fresh Chat at the latest reply above long commands, ${size.label}`, async ({ page, browserName }) => {
      const scene = `fresh-${browserName}-${size.id}`
      const surface = browserName === 'webkit' ? 'ios' : 'android'
      const { pane, entries, fresh, height, length } = await freshChat(page, surface, size, 18, 'Latest.')
      const latest = pane.locator('[data-row="message"]').last().locator('.m-text')
      await expect(latest).toHaveText('Latest.')
      expect(length).toBeGreaterThan(height)
      const initial = await stood(latest)
      console.log('CHAT-FRESH', scene, JSON.stringify({ height, length, initial }))
      await page.screenshot({ path: screenshotPath(scene) })
      expect(initial.met === NOTHING_ELSE && Math.max(...Object.values(initial.past)) <= 1,
        'fresh Chat shows the latest reply before scrolling').toBe(true)
      await expect(latest).toBeInViewport({ ratio: 0.99 })

      // Read down the list without activating anything. A later reply must leave that scroll alone.
      for (const entry of await entries.all()) {
        await bring(entry, 'center')
        expect(await standsStill(entry)).toBe(true)
        expect((await stood(entry)).met).toBe(NOTHING_ELSE)
      }
      await page.screenshot({ path: screenshotPath(`${scene}-last`) })
      const middle = entries.nth(8)
      await bring(middle, 'start')
      const offset = async () => {
        expect(await standsStill(middle)).toBe(true)
        return middle.evaluate((node) => {
          const pane = node.closest<HTMLElement>('.m-pane')!
          return node.getBoundingClientRect().top - pane.getBoundingClientRect().top - pane.clientTop
        })
      }
      const held = await offset()
      expect(Math.abs(held)).toBeLessThanOrEqual(1)
      await page.evaluate((session) => window.krTestHost!.records.appendEntry(session, 'message', 'Next.'), SESSION)
      await expect(fresh).toBeInViewport({ timeout: READ_MS })
      expect(Math.abs(await offset() - held)).toBeLessThanOrEqual(1)
      await expect(middle.locator('code')).toBeInViewport()
      await expect(page.locator('[data-command]:focus, [data-command][data-pressed]')).toHaveCount(0)
      expect(await page.evaluate(() => {
        const host = window.krTestHost!
        return [host.terminalViews.length, host.submissions, host.launches.length]
      })).toEqual([0, 0, 0])
    })
  }

  test('keeps a manual scroll while the command heading and a later reply arrive', async ({ page, browserName }) => {
    const surface = browserName === 'webkit' ? 'ios' : 'android'
    await withSystemTextScale(page, LARGEST)
    await page.setViewportSize({ width: 320, height: 844 })
    await page.goto(`/harness.html?surface=${surface}&tab=sessions`)
    const session = page.locator(`.pl-row[data-session="${SESSION}"]`)
    await expect(session).toBeVisible()
    const heading = await page.evaluateHandle(({ id, plugin }) => {
      const host = window.krTestHost!
      const { records } = host
      records.bindPlugin(id, plugin)
      records.beginWith(id, 'message', 'First report.')
      records.appendEntry(id, 'message', 'The last check finished. '.repeat(10))
      records.appendEntry(id, 'turn.ended', '')
      const { binding } = records.agentOf(id)
      const commands = [{ name: 'report1', summary: 'Show results.' }]
      records.setTerminalCommands(id, { raw: { binding, state: 'listed', commands } })
      return host.hold('launchSurface')
    }, { id: SESSION, plugin: PLUGIN })
    await session.tap()
    const pane = page.locator('.m-pane')
    const list = page.getByTestId('palette-commands')
    const title = page.getByTestId('palette-commands-heading')
    const reply = pane.locator('[data-row="message"]', { hasText: 'The last check finished.' })
    await expect(list).toHaveAccessibleName('Commands', { timeout: READ_MS })
    await expect(list.locator('button[data-command="report1"]')).toBeInViewport()
    await expect.poll(() => heading.evaluate((reads) => reads.count)).toBeGreaterThan(0)
    await page.evaluate(async () => { await document.fonts.ready })
    expect(await standsStill(list)).toBe(true)
    const before = await title.evaluate((node) => node.getBoundingClientRect().height)
    const wheel = await reply.evaluate((node) => {
      const box = node.closest<HTMLElement>('.m-pane')!
      const room = box.getBoundingClientRect()
      return {
        x: room.left + room.width / 2, y: room.top + box.clientHeight / 2, start: box.scrollTop,
        delta: Math.round(node.getBoundingClientRect().top - room.top - box.clientTop + box.clientHeight / 3)
      }
    })
    expect(wheel.delta).toBeLessThan(0)
    await page.mouse.move(wheel.x, wheel.y)
    await page.mouse.wheel(0, wheel.delta)
    await expect.poll(() => pane.evaluate((box) => box.scrollTop)).toBeLessThan(wheel.start)
    const position = async () => {
      expect(await standsStill(reply)).toBe(true)
      return pane.evaluate((box) => {
        const top = box.getBoundingClientRect().top + box.clientTop
        const first = Array.from(box.querySelectorAll('[data-row][data-id]')).find((row) => row.getBoundingClientRect().bottom > top)
        return { id: first?.getAttribute('data-id'), offset: first ? first.getBoundingClientRect().top - top : null }
      })
    }
    const held = await position()
    expect(held.id).toBe(await reply.getAttribute('data-id'))
    expect(held.offset).toBeLessThan(0)
    const movement = await reply.evaluateHandle((row) => {
      const box = row.closest<HTMLElement>('.m-pane')!
      const offset = () => row.getBoundingClientRect().top - box.getBoundingClientRect().top
      const start = offset()
      let peak = 0
      const track = () => { peak = Math.max(peak, Math.abs(offset() - start)) }
      box.addEventListener('scroll', track)
      box.addEventListener('readerplacechange', track)
      return () => {
        box.removeEventListener('scroll', track)
        box.removeEventListener('readerplacechange', track)
        return peak
      }
    })
    await heading.evaluate((reads) => reads.release())
    await expect(list).toHaveAccessibleName(HEADING, { timeout: READ_MS })
    expect(await title.evaluate((node) => node.getBoundingClientRect().height)).toBeGreaterThan(before)
    const named = await position()
    expect(named.id).toBe(held.id)
    expect(Math.abs((named.offset ?? Infinity) - held.offset!)).toBeLessThanOrEqual(1)
    await page.evaluate((id) => window.krTestHost!.records.appendEntry(id, 'message', 'Next.'), SESSION)
    await expect(page.getByRole('button', { name: 'New messages' })).toBeInViewport({ timeout: READ_MS })
    const after = await position()
    const peak = await movement.evaluate((finish) => finish())
    console.log('CHAT-MANUAL', browserName, JSON.stringify({ held, named, after, peak }))
    expect(peak).toBeLessThanOrEqual(1)
    expect(after.id).toBe(held.id)
    expect(Math.abs((after.offset ?? Infinity) - held.offset!)).toBeLessThanOrEqual(1)
    await expect(reply.locator('.m-text')).toBeInViewport()
    await expect(pane.locator('button[data-command]:focus')).toHaveCount(0)
    expect(await page.evaluate(() => {
      const host = window.krTestHost!
      return [host.terminalViews.length, host.submissions, host.launches.length]
    })).toEqual([0, 0, 0])
  })

  test('keeps the previous message on the first Chat visit without following another agent’s /help', async ({ page, browserName }) => {
    const surface = browserName === 'webkit' ? 'ios' : 'android'
    await withSystemTextScale(page, LARGEST)
    await page.addInitScript(({ session, plugin, history }) => {
      let made: typeof window.krTestHost
      Object.defineProperty(window, 'krTestHost', {
        configurable: true,
        get: () => made,
        set: (host: NonNullable<typeof window.krTestHost>) => {
          made = host
          const { records } = host
          records.bindPlugin(session, plugin)
          records.beginWith(session, 'message', 'First report.')
          records.appendEntry(session, 'message', history + ' The reply arrived before the next check.'.repeat(4))
          records.setTerminalCommands(session, 'listed')
        }
      })
    }, { session: SESSION, plugin: PLUGIN, history: HISTORY })
    await page.setViewportSize({ width: 568, height: 480 })
    await page.goto(`/harness.html?surface=${surface}&session=${SESSION}`)
    const chat = page.getByRole('tab', { name: 'Chat' })
    const pane = page.locator('.m-pane')
    const message = pane.locator('[data-row="message"]', { hasText: HISTORY })
    const commands = page.getByTestId('palette-commands')
    const help = commands.locator('button[data-command="help"]')
    await expect(chat).toHaveAttribute('aria-selected', 'true')
    await expect(commands).toHaveAccessibleName(HEADING, { timeout: READ_MS })
    await page.evaluate(async () => { await document.fonts.ready })
    await chat.focus()
    const place = async (item: Locator, offset: number) => {
      expect(await standsStill(item)).toBe(true)
      await item.evaluate((node, gap) => {
        const box = node.closest<HTMLElement>('.m-pane')!
        box.scrollTop += node.getBoundingClientRect().top - box.getBoundingClientRect().top - box.clientTop - gap
      }, offset)
    }
    // Read the first row in the pane without scrolling the expected item into view.
    const position = async () => {
      expect(await standsStill(commands)).toBe(true)
      return pane.evaluate((box) => {
        const top = box.getBoundingClientRect().top + box.clientTop
        const rows = Array.from(box.querySelectorAll('[data-row][data-id], button[data-command]'))
        const first = rows.find((row) => row.getBoundingClientRect().bottom > top)
        if (!first || first.getBoundingClientRect().top >= top + box.clientHeight) throw new Error('No visible row')
        return {
          id: first.getAttribute('data-id'), command: first.getAttribute('data-command'),
          offset: first.getBoundingClientRect().top - top, scroll: box.scrollTop,
          fromEnd: box.scrollHeight - box.clientHeight - box.scrollTop
        }
      })
    }
    const replace = (plugin: string, summary: string, reports: number, helpIndex: number) =>
      page.evaluate(({ session, plugin, summary, reports, helpIndex }) => {
        const { records } = window.krTestHost!
        const instance = records.restartAgent(session)
        records.bindPlugin(session, plugin)
        const { binding } = records.agentOf(session)
        for (let i = 0; i < reports; i++) records.appendEntry(session, 'message', `Report ${String(i + 1)}.`)
        const entries = Array.from({ length: 6 }, (_, i) => ({
          name: 'report' + String(i + 1), summary: 'Show the results of the last check. '.repeat(3).trim()
        }))
        entries.splice(helpIndex, 0, { name: 'help', summary })
        records.setTerminalCommands(session, { raw: { binding, state: 'listed', commands: entries } })
        return { instance, revision: binding.binding_revision }
      }, { session: SESSION, plugin, summary, reports, helpIndex })

    await place(message, -18)
    const previous = await position()
    expect(previous.id).toBe(await message.getAttribute('data-id'))
    expect(Math.abs(previous.offset + 18)).toBeLessThanOrEqual(1)
    const codex = await replace('kalareach/codex', 'Show the Codex shortcuts.', 1, 1)
    await expect(commands).toHaveAccessibleName('Codex CLI commands', { timeout: READ_MS })
    await expect(help.locator('.m-palette-summary')).toHaveText('Show the Codex shortcuts.')
    await expect(page.getByTestId('history-notes')).toBeAttached()
    const kept = await position()
    expect(kept.scroll, 'the history note added space above the message').toBeGreaterThan(previous.scroll)
    expect(kept.id).toBe(previous.id)
    expect(Math.abs(kept.offset - previous.offset)).toBeLessThanOrEqual(1)
    await expect(message.locator('.m-text')).toBeInViewport()
    await expect(chat).toBeFocused()
    await page.screenshot({ path: screenshotPath(`reader-switch-message-${browserName}`) })

    // Prove /help really holds the place before changing its owner.
    await place(help, 2)
    const wide = await position()
    expect(wide.command).toBe('help')
    expect(Math.abs(wide.offset - 2)).toBeLessThanOrEqual(1)
    expect(wide.fromEnd).toBeGreaterThan(8)
    await page.setViewportSize({ width: 390, height: 844 })
    const narrow = await position()
    expect(narrow.command).toBe('help')
    expect(narrow.scroll).toBeGreaterThan(wide.scroll + 20)
    expect(Math.abs(narrow.offset - wide.offset)).toBeLessThanOrEqual(1)
    await expect(help.locator('code')).toBeInViewport()
    await page.screenshot({ path: screenshotPath(`reader-switch-held-${browserName}`) })

    // Same name and binding revision, different instance. New reports now fill the old scroll position.
    const movement = await pane.evaluateHandle((box) => {
      const start = box.scrollTop
      let peak = 0
      const track = () => {
        peak = Math.max(peak, Math.abs(box.scrollTop - start))
      }
      box.addEventListener('scroll', track, { passive: true })
      return () => {
        box.removeEventListener('scroll', track)
        track()
        return peak
      }
    })
    const next = await replace(PLUGIN, 'Show the Claude Code shortcuts.', 24, 6)
    expect(next.revision).toBe(codex.revision)
    expect(next.instance).not.toBe(codex.instance)
    await expect(commands).toHaveAccessibleName(HEADING, { timeout: READ_MS })
    await expect(help.locator('.m-palette-summary')).toHaveText('Show the Claude Code shortcuts.')
    await expect(commands.getByRole('button').last()).toHaveAttribute('data-command', 'help')
    const replaced = await position()
    const peak = await movement.evaluate((stop) => stop())
    await movement.dispose()
    console.log('CHAT-SWITCH', browserName, JSON.stringify({ previous, kept, wide, narrow, replaced, peak }))
    await page.screenshot({ path: screenshotPath(`reader-switch-replaced-${browserName}`) })
    expect(peak, 'no jump to the replacement command').toBeLessThanOrEqual(1)
    expect(Math.abs(replaced.scroll - narrow.scroll)).toBeLessThanOrEqual(1)
    expect(replaced.id?.startsWith(next.instance + ':')).toBe(true)
    await expect(commands).not.toBeInViewport()
    await expect(chat).toBeFocused()
    expect(await page.evaluate(() => window.krTestHost!.terminalViews.length)).toBe(0)

    await place(message, -18)
    await expect(page.getByRole('button', { name: 'New messages' })).toBeInViewport()
    const reading = await position()
    expect(reading.id).toBe(previous.id)
    await page.keyboard.press('ArrowRight')
    await expectTerminalShownAndNothingWritten(page)
    await page.keyboard.press('ArrowLeft')
    await expect(chat).toBeFocused()
    await expect(commands).toHaveAccessibleName(HEADING)
    const back = await position()
    expect(back.id).toBe(previous.id)
    expect(Math.abs(back.offset - reading.offset)).toBeLessThanOrEqual(1)
    await expect(help).not.toBeInViewport()
    await expect(message.locator('.m-text')).toBeInViewport()
    expect(await page.evaluate(() => window.krTestHost!.standings.opens.map((open) => open.sessionId))).toEqual([SESSION])
    await page.screenshot({ path: screenshotPath(`reader-switch-return-${browserName}`) })
  })

  test('keeps the last long command in view across rotation and a visit to Terminal', async ({ page, browserName }) => {
    const phone = browserName === 'webkit' ? PHONES[0] : PHONES[1]
    await openSession(page, { phone, size: SIZES[2], height: SHORT_WINDOW, answer: 'listed', share: false })
    const brief = 'Shows the shortcuts the agent takes. Shortens the conversation so far.'
    // The last command stays taller than the pane in the wide and the narrow window at the largest text. A summary of
    // more than 1000 characters makes the page drop the whole list, so the sentences stay within that.
    const summary = Array.from({ length: 12 }, () => brief).join(' ')
    expect(Array.from(summary).length, 'a summary the page accepts').toBeLessThanOrEqual(1000)
    const commands = Array.from({ length: 6 }, (_, i) => ({
      name: 'compact'.repeat(9) + String(i + 1),
      summary: i === 5 ? summary : brief
    }))
    await page.evaluate(({ session, commands }) => {
      const records = window.krTestHost!.records
      const binding = records.agentOf(session).binding
      records.setTerminalCommands(session, { raw: { binding, state: 'listed', commands } })
    }, { session: SESSION, commands })
    const list = page.getByTestId('palette-commands')
    const entries = list.getByRole('button')
    await expect(entries).toHaveCount(commands.length, { timeout: READ_MS })
    await expect(list).toHaveAccessibleName(HEADING)
    const last = entries.last()
    const name = `/${commands[commands.length - 1].name}`
    await expect(last).toHaveAccessibleDescription(SHOWS_TERMINAL)
    await expect(last.locator('code')).toHaveText(name)
    await expect(last.locator('.m-palette-summary')).toHaveText(summary)

    // Hold the start of the final entry, well above the end of its description.
    await page.setViewportSize({ width: 568, height: 390 })
    await page.evaluate(async () => { await document.fonts.ready })
    expect(await standsStill(last)).toBe(true)
    await last.evaluate((entry) => {
      const pane = entry.closest<HTMLElement>('.m-pane')!
      pane.scrollTop += entry.getBoundingClientRect().top - pane.getBoundingClientRect().top - pane.clientTop - 2
    })
    const position = async () => {
      expect(await standsStill(last)).toBe(true)
      return last.evaluate((entry) => {
        const pane = entry.closest<HTMLElement>('.m-pane')!
        const box = entry.getBoundingClientRect()
        return {
          offset: box.top - pane.getBoundingClientRect().top - pane.clientTop,
          height: box.height, room: pane.clientHeight,
          fromEnd: pane.scrollHeight - pane.clientHeight - pane.scrollTop
        }
      })
    }
    const before = await position()
    expect(Math.abs(before.offset - 2)).toBeLessThanOrEqual(1)
    expect(before.fromEnd).toBeGreaterThan(8)
    await expect(last.locator('code')).toBeInViewport()
    await page.screenshot({ path: screenshotPath(`commands-wide-${browserName}`) })
    await page.setViewportSize({ width: 390, height: 568 })
    // Measure before any helper scrolls the item back into view.
    const after = await position()
    expect(after.height).toBeGreaterThan(before.height)
    await page.screenshot({ path: screenshotPath(`commands-rotated-${browserName}`) })
    expect(Math.abs(after.offset - before.offset), `last command after rotation ${JSON.stringify({ before, after })}`)
      .toBeLessThanOrEqual(1)
    for (const text of [last.locator('code'), last.locator('.m-palette-summary')]) {
      expect(await text.evaluate((node) => node.getBoundingClientRect().height / parseFloat(getComputedStyle(node).lineHeight)))
        .toBeGreaterThan(1.5)
    }
    await expect(last).toHaveAccessibleName(`${name} ${summary}`)
    await page.waitForTimeout(SETTLE_MS + 100)
    const hit = await stood(last)
    expect(hit.met).toBe(NOTHING_ELSE)
    await page.touchscreen.tap(hit.x, hit.y)
    await expectTerminalShownAndNothingWritten(page)
    await page.getByRole('tab', { name: 'Chat' }).tap()
    await expect(list).toHaveAccessibleName(HEADING)
    await expect(last).toHaveAccessibleName(`${name} ${summary}`)
    await expect(last).toHaveAccessibleDescription(SHOWS_TERMINAL)
    expect(Math.abs((await position()).offset - after.offset), 'last command on return to Chat').toBeLessThanOrEqual(1)
    await page.setViewportSize({ width: phone.width, height: SHORT_WINDOW })
    expect(Math.abs((await position()).offset - after.offset), 'last command in the narrow pane').toBeLessThanOrEqual(1)
    await expectStands(last, 'last command after return', TARGET[phone.surface])
    expect(await overrunning(page, '[data-testid="palette"]')).toEqual([])
    await page.screenshot({ path: screenshotPath(`commands-end-${browserName}`) })
  })

  test('New messages reaches a reply beyond the window and keeps it above a replacement list', async ({ page, browserName }) => {
    const phone = browserName === 'webkit' ? PHONES[0] : PHONES[1]
    await openSession(page, { phone, size: SIZES[0], height: 844, answer: 'listed', share: false })
    const pane = page.locator('.m-pane')
    const list = page.getByTestId('palette-commands')
    const commands = Array.from({ length: 18 }, (_, i) => ({
      name: 'report' + String(i + 1), summary: 'Show the results of the last check.'
    }))
    await page.evaluate(({ session, commands }) => {
      const { records } = window.krTestHost!
      const { binding } = records.agentOf(session)
      records.setTerminalCommands(session, { raw: { binding, state: 'listed', commands } })
    }, { session: SESSION, commands })
    const buttons = list.getByRole('button')
    await expect(buttons).toHaveCount(commands.length, { timeout: READ_MS })
    await pane.evaluate((box) => { box.scrollTop = 0 })
    expect(await standsStill(list)).toBe(true)
    await page.evaluate((session) => {
      const { records } = window.krTestHost!
      for (let i = 0; i < 420; i++) records.appendEntry(session, 'message', 'Update ' + String(i))
      records.appendEntry(session, 'message', 'Final reply.')
      records.appendEntry(session, 'turn.ended', '')
    }, SESSION)
    await expect(pane.locator('[data-row]')).toHaveCount(400, { timeout: READ_MS })
    const reply = pane.locator('[data-row="message"]', { hasText: 'Final reply.' })
    await expect(reply).toHaveCount(0)
    const fresh = page.getByRole('button', { name: 'New messages' })
    await fresh.focus()
    await page.keyboard.press('Enter')
    await expect(fresh).toHaveCount(0)
    await expect(pane).toBeFocused()
    await expect(reply).toBeInViewport({ ratio: 0.99 })
    await expect(buttons).toHaveCount(commands.length)
    const offset = () => reply.evaluate((row) => {
      const box = row.closest<HTMLElement>('.m-pane')!
      return row.getBoundingClientRect().top - box.getBoundingClientRect().top - box.clientTop
    })
    const before = await offset()
    await page.evaluate(({ session, commands }) => {
      const { records } = window.krTestHost!
      records.restartAgent(session)
      records.bindPlugin(session, 'kalareach/codex')
      const { binding } = records.agentOf(session)
      records.setTerminalCommands(session, { raw: { binding, state: 'listed', commands: commands.reverse() } })
    }, { session: SESSION, commands })
    await expect(list).toHaveAccessibleName('Codex CLI commands', { timeout: READ_MS })
    expect(await standsStill(list)).toBe(true)
    expect(Math.abs((await offset()) - before)).toBeLessThanOrEqual(1)
    await expect(reply).toBeInViewport({ ratio: 0.99 })
    await expect(pane).toBeFocused()
    const last = buttons.last()
    await expect(last).toHaveAttribute('data-command', 'report1')
    await expect(last).not.toBeInViewport()
    await bring(last, 'end')
    expect(await standsStill(last)).toBe(true)
    expect((await stood(last)).met).toBe(NOTHING_ELSE)
    expect(await page.evaluate(() => {
      const host = window.krTestHost!
      return [host.terminalViews.length, host.submissions, host.launches.length]
    })).toEqual([0, 0, 0])
  })
})

// A version that is not listed: the one sentence and the act that shows the terminal, on the narrowest iOS phone.
for (const size of SIZES) {
  for (const where of windowsOf(PHONES[0])) {
    test(`says the one line for a version that is not listed, with the act that shows the terminal, ${where.label}, ${size.label}, ${PHONES[0].label}`, async ({
      page
    }) => {
      const scene: Scene = { phone: PHONES[0], size, height: where.height, answer: 'build_not_qualified', share: false }
      await openSession(page, scene)
      const sentence = page.getByTestId('palette-reason')
      await expect(sentence).toHaveText(UNLISTED, { timeout: READ_MS })
      await expect(page.getByTestId('palette')).toHaveAttribute('data-state', 'unlisted')
      await expect(page.getByTestId('palette-commands')).toHaveCount(0)
      await expect(page.getByText(HISTORY)).toBeVisible()
      await picture(page, 'unlisted', scene, where.id)
      await expectStands(sentence, 'the sentence', null)
      await expectStands(page.getByTestId('palette-terminal'), 'the act that shows the terminal', TARGET[PHONES[0].surface])
      expect(await overrunning(page, '[data-testid="palette"]'), 'what runs past the window or its box').toEqual([])
    })
  }
}

// A package that declares none: nothing new is drawn, at the ordinary text size and at the largest.
for (const size of [SIZES[0], SIZES[2]]) {
  test(`draws nothing for a package that declares no commands, ${size.label}, ${PHONES[0].label}`, async ({ page }) => {
    await openSession(page, { phone: PHONES[0], size, height: PHONES[0].height, answer: 'none_declared', share: false })
    await expect(page.getByText(HISTORY)).toBeVisible()
    // The read of the agent answers before the history is drawn: a moment past it, nothing of the commands stands.
    await page.waitForTimeout(SETTLE_MS + 700)
    await expect(page.getByTestId('palette')).toHaveCount(0)
    await expect(page.getByTestId('palette-commands')).toHaveCount(0)
    await expect(page.getByTestId('palette-commands-heading')).toHaveCount(0)
    await expect(page.getByTestId('palette-terminal')).toHaveCount(0)
  })
}

// A share that holds no live screen: the entries stand as words and no act is offered.
for (const size of [SIZES[0], SIZES[2]]) {
  test(`lists the commands with no act where the share holds no live screen, ${size.label}, ${PHONES[0].label}`, async ({ page }) => {
    const scene: Scene = { phone: PHONES[0], size, height: PHONES[0].height, answer: 'listed', share: true }
    await openSession(page, scene)
    await expect.poll(() => page.evaluate((session) => {
      const host = window.krTestHost
      const token = host?.standings.opens.find((item) => item.sessionId === session)?.opening
      const reads = host?.standings.carried.filter((item) => item.command === 'launchSurface' && item.sessionId === session) ?? []
      return Boolean(token && reads.length && reads.every((item) => item.opening === token))
    }, SESSION)).toBe(true)
    const list = page.getByTestId('palette-commands')
    await expect(list).toBeVisible({ timeout: READ_MS })
    // The name comes from the launch surface, which a share may not read: the line says commands, with a name or without.
    await expect(page.getByTestId('palette-commands-heading')).toHaveText(/commands$/i)
    await expect(list.getByRole('button')).toHaveCount(0)
    await expect(page.getByTestId('palette-terminal')).toHaveCount(0)
    const entries = list.locator('.m-palette-entry')
    const count = await entries.count()
    expect(count, 'the list holds the commands of the listed build').toBeGreaterThan(0)
    for (let each = 0; each < count; each += 1) {
      const entry = entries.nth(each)
      await expect(entry, `entry ${String(each)} names its command with the marker`).toHaveText(/^\/\S/)
      await expectStands(entry, `entry ${String(each)}`, null)
    }
    expect(await overrunning(page, '[data-testid="palette"]'), 'what runs past the window or its box').toEqual([])
    await picture(page, 'list-no-act', scene, 'phone')
  })

  test(`says the one line with no act for a version that is not listed where the share holds no live screen, ${size.label}, ${PHONES[0].label}`, async ({
    page
  }) => {
    const scene: Scene = { phone: PHONES[0], size, height: PHONES[0].height, answer: 'build_not_qualified', share: true }
    await openSession(page, scene)
    const sentence = page.getByTestId('palette-reason')
    await expect(sentence).toHaveText(UNLISTED, { timeout: READ_MS })
    await expect(page.getByTestId('palette-terminal')).toHaveCount(0)
    await expect(page.getByTestId('palette-commands')).toHaveCount(0)
    await expectStands(sentence, 'the sentence', null)
    expect(await overrunning(page, '[data-testid="palette"]'), 'what runs past the window or its box').toEqual([])
  })
}

// A press on an entry shows the terminal and writes nothing to it: no take, no key, no text, no paste, no wheel turn,
// no launch request and no message reach the scripted host.
for (const [which, size, pick] of [
  ['the first entry', SIZES[0], 0],
  ['the last entry', SIZES[2], -1]
] as const) {
  test(`a press on ${which} shows the terminal and writes nothing to it, ${size.label}, ${PHONES[0].label}`, async ({ page }) => {
    await openSession(page, { phone: PHONES[0], size, height: PHONES[0].height, answer: 'listed', share: false })
    const list = page.getByTestId('palette-commands')
    await expect(list).toBeVisible({ timeout: READ_MS })
    const entry = list.getByRole('button').nth(pick)
    await expect(entry).toHaveAccessibleDescription(SHOWS_TERMINAL)
    await press(page, entry)
    await expectTerminalShownAndNothingWritten(page)
  })
}

test(`a press on the act of the line for a version that is not listed shows the terminal and writes nothing to it, ${PHONES[0].label}`, async ({
  page
}) => {
  await openSession(page, { phone: PHONES[0], size: SIZES[0], height: PHONES[0].height, answer: 'build_not_qualified', share: false })
  await expect(page.getByTestId('palette-reason')).toHaveText(UNLISTED, { timeout: READ_MS })
  await press(page, page.getByTestId('palette-terminal'))
  await expectTerminalShownAndNothingWritten(page)
})

for (const answer of ['listed', 'build_not_qualified', 'none_declared'] as const) {
  for (const share of [false, true]) {
    test(`without conversation service: ${answer}, ${share ? 'no live screen' : 'keyboard'}`, async ({ page }) => {
      const phone = PHONES[0]
      const scene: Scene = { phone, size: SIZES[0], height: phone.height, answer, share }
      await page.emulateMedia({ reducedMotion: 'reduce' })
      await openSession(page, scene, true)
      const palette = page.getByTestId('palette')
      const kind = answer === 'listed' ? 'commands' : answer === 'build_not_qualified' ? 'unlisted' : share ? 'reason' : 'in-terminal'
      await expect(palette).toHaveAttribute('data-state', kind, { timeout: READ_MS })
      if (answer === 'listed') await expect(palette).toContainText('/help')
      if (answer === 'build_not_qualified') await expect(palette).toContainText(UNLISTED)
      if (answer === 'none_declared') {
        await expect(palette).toContainText(share ? 'This share does not include the live screen.' : 'This agent shows in Terminal.')
      }
      await picture(page, `absent-${answer}`, scene, share ? 'restricted' : 'keyboard')
      if (share) {
        await expect(palette.getByRole('button')).toHaveCount(0)
        expect(await page.evaluate(() => window.krTestHost?.terminalViews.flatMap((view) => view.inputs))).toEqual([])
        expect(await page.evaluate(() => window.krTestHost?.submissions)).toBe(0)
        expect(await page.evaluate(() => window.krTestHost?.launches)).toEqual([])
      } else {
        const action = palette.getByRole('button').first()
        await action.focus()
        await page.waitForTimeout(SETTLE_MS + 100)
        await page.keyboard.press('Enter')
        await expectTerminalShownAndNothingWritten(page)
      }
    })
  }
}

test.describe('agent change in Chat', () => {
  test.use({ hasTouch: true, reducedMotion: 'reduce' })

  test('releases a held /help key in Chat when the agent changes', async ({ page, browserName }) => {
    const phone = browserName === 'webkit' ? PHONES[0] : PHONES[1]
    await openSession(page, { phone, size: SIZES[1], height: phone.height, answer: 'listed', share: false })
    const list = page.getByTestId('palette-commands')
    const help = list.locator('button[data-command="help"]')
    const readyAt = () => page.evaluate((delay) => performance.now() + delay, SETTLE_MS)
    await expect(list).toHaveAccessibleName(HEADING, { timeout: READ_MS })
    const first = await readyAt()
    await help.focus()
    await page.waitForFunction((time) => performance.now() >= time, first)
    await page.keyboard.down('Enter')
    await expect(help).toHaveAttribute('data-pressed', 'true')

    await page.evaluate((session) => {
      const { records } = window.krTestHost!
      records.restartAgent(session)
      records.bindPlugin(session, 'kalareach/codex')
      records.setTerminalCommands(session, 'listed')
    }, SESSION)
    await expect(list).toHaveAccessibleName('Codex CLI commands', { timeout: READ_MS })
    const next = await readyAt()
    await page.keyboard.up('Enter')
    await expect(page.getByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
    await expect(page.locator('.m-pane')).toBeFocused()
    await expect(help).not.toHaveAttribute('data-pressed')
    expect(await page.evaluate(() => window.krTestHost!.terminalViews.length)).toBe(0)

    await bring(help, 'center')
    expect(await standsStill(help)).toBe(true)
    await expect(help).toHaveAccessibleDescription(SHOWS_TERMINAL)
    await page.screenshot({ path: screenshotPath(`command-key-release-${browserName}`) })
    await page.waitForFunction((time) => performance.now() >= time, next)
    const hit = await stood(help)
    expect(hit.met).toBe(NOTHING_ELSE)
    await page.touchscreen.tap(hit.x, hit.y)
    await expectTerminalShownAndNothingWritten(page)
    await expect(page.getByRole('tab', { name: 'Terminal' })).toBeFocused()
    await page.keyboard.press('ArrowLeft')
    await expect(page.getByRole('tab', { name: 'Chat' })).toBeFocused()
    await expect(list).toHaveAccessibleName('Codex CLI commands')
    await expect(help).not.toHaveAttribute('data-pressed')
  })
})

test.describe('Android Chat above the keyboard', () => {
  test.use({ hasTouch: true, reducedMotion: 'reduce' })

  test('keeps /help reachable above a long draft at 320 by 300', async ({ page, browserName }) => {
    await openSession(page, { phone: PHONES[1], size: SIZES[1], height: 568, answer: 'listed', share: false })
    const field = page.getByRole('textbox', { name: 'Message this session' })
    const list = page.getByTestId('palette-commands')
    const help = list.getByRole('button', { name: /\/help/ })
    const draft = Array.from({ length: 20 }, (_, i) => 'Line ' + String(i + 1)).join('\n')
    const saved = () => page.evaluate(() => window.krTestHost!.drafts.all())
    await expect(list).toHaveAccessibleName(HEADING, { timeout: READ_MS })
    await expect(help).toHaveAccessibleDescription(SHOWS_TERMINAL)
    await field.tap()
    await androidWindow(page, 300, true)
    await expect(field).toBeFocused()
    await page.keyboard.insertText(draft)
    await expect.poll(saved).toMatchObject([{ sessionId: SESSION, text: draft }])
    const [{ id, applicationInstanceId, agentBindingRevision }] = await saved()
    await expectCaretInView(field, 0)
    await expect(field).toBeFocused()
    await expect(page.locator('.m-session')).toHaveAttribute('data-keyboard', '')

    // Measure the exposed part of Chat before an action can scroll it into view.
    expect((await stood(help)).room, 'Chat must expose one Android target').toBeGreaterThanOrEqual(TARGET.android)
    for (const control of [
      page.getByRole('button', { name: 'Send', exact: true }),
      page.getByRole('button', { name: 'More ways to send' }),
      page.getByRole('button', { name: /lines\. Show more of the draft$/ })
    ]) {
      const hit = await stood(control)
      expect(hit.met).toBe(NOTHING_ELSE)
      expect(Math.min(hit.width, hit.height)).toBeGreaterThanOrEqual(TARGET.android)
      expect(Math.max(...Object.values(hit.past))).toBeLessThanOrEqual(EDGE)
    }

    const back = browserName === 'webkit' && platform() === 'darwin' ? 'Alt+Shift+Tab' : 'Shift+Tab'
    await page.keyboard.press(back)
    await expect(list.getByRole('button', { name: /\/compact/ })).toBeFocused()
    await page.keyboard.press(back)
    await expect(help).toBeFocused()
    await expect(page.locator('.m-session')).toHaveAttribute('data-keyboard', '')
    expect(await standsStill(help)).toBe(true)
    const hit = await stood(help)
    expect(hit.met).toBe(NOTHING_ELSE)
    expect(hit.height - hit.past.above - hit.past.below).toBeGreaterThanOrEqual(TARGET.android)
    await page.keyboard.press('Enter')
    await expectTerminalShownAndNothingWritten(page)
    await expect(page.getByRole('tab', { name: 'Terminal' })).toBeFocused()
    await androidWindow(page, 568, false)
    await page.keyboard.press('ArrowLeft')
    await expect(page.getByRole('tab', { name: 'Chat' })).toBeFocused()
    await expect(field).toHaveValue(draft)
    await expect.poll(saved).toMatchObject([{ id, sessionId: SESSION, applicationInstanceId, agentBindingRevision, text: draft }])
  })
})
