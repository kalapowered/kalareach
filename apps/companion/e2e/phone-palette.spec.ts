/**
 * The conversation of a session with no agent, on the phone: it holds the palette of the host's agent starts.
 *
 * A session opens on the conversation with the switch drawn. Each start is the row's own control. A press of a
 * start ends in the terminal with one take of control and one launch request for that start. Where no start can be
 * made, the surface's own reason says why, with the switch's `Terminal` where the person can cure it there; a host
 * that offers no agent says the one line. Each scene runs on the phone's two sizes at the ordinary text size and
 * at the largest and keeps a picture of the palette in its state, except the scroll scenes, which run at one size.
 */

import { platform } from 'node:os'

import { expect, test, type Locator, type Page } from './page-errors'

import { SETTLE_MS } from '../src/mobile/session/settle'
import { listed } from '../test/fixtures/png'
import { askForConfirmation, expectNoticeRoom } from './notice-room'
import { screenshotPath } from './evidence'
import { keyboard } from './keyboard'
import { LARGEST, TARGET, withSystemTextScale } from './phone-sizes'

const PHONES = [
  { label: '390x844', width: 390, height: 844 },
  { label: '320x568', width: 320, height: 568 }
] as const

/** The ordinary text size and the largest, set as the system's own text size is (some rules read it). */
const TEXTS = [
  { label: 'text-100', scale: 1 },
  { label: 'text-312', scale: LARGEST }
] as const

/** What the host says of the launch surface and its agents in a scene. */
type Scene = 'lit' | 'resumed' | 'verified' | 'none' | 'held' | 'prompt' | 'unserved'

/** What `touchAtCentre` says where nothing but the start, or what holds it, stands at the centre. */
const NOTHING_ELSE = 'nothing else'

/** What a touch at the centre of one start meets, and the room its words and its box have. */
interface TouchAtCentre {
  /** `NOTHING_ELSE`, or what stands over the centre of the start. */
  readonly met: string
  /** The centre of the start in the screen, where the measure was made. */
  readonly x: number
  readonly y: number
  /** How far the start's words reach past the room they have, in pixels. */
  readonly cut: number
  /** Whether the start's box stands within the screen's width. */
  readonly within: boolean
  /**
   * What of the start's box and of its words lies outside the visible area of the window and of each scroller that
   * holds them, in words; empty where both lie within every one of them.
   */
  readonly cutBy: string
}

/** How many frames the geometry of a start gets to stand still in: about two seconds. */
const STILL_FRAMES = 120

/** The most real time that the geometry of a start gets to stand still in, whatever the frames are (a page that draws none). */
const STILL_MS = 5000

/** The most real time that the end of the animations, or two frames of the page, get. */
const WAIT_MS = 5000

/** On macOS, WebKit needs Option+Tab to reach a button. */
function buttonTab(browserName: string): string {
  return browserName === 'webkit' && platform() === 'darwin' ? 'Alt+Tab' : 'Tab'
}

/** Brings one start to the middle of every scroller that holds it. The only scroll of a measure. */
async function bringToCentre(button: Locator): Promise<void> {
  await button.evaluate((node) => {
    node.scrollIntoView({ block: 'center', inline: 'nearest', behavior: 'instant' })
  })
}

/**
 * Whether the start's box and the scroll of every scroller that holds it stood still for three frames in a row within
 * `STILL_FRAMES` frames and `STILL_MS` of real time: a rule of the page that moves a pane after the scroll (the stream of a
 * conversation that holds no row keeps following its end) has then done so, and a scroll that an engine left half done
 * has ended. Only a frame of the page counts toward standing still: the timer is there to give up, and where no frame
 * comes within the real time that is left the wait ends false.
 */
async function standsStill(button: Locator): Promise<boolean> {
  return button.evaluate(async (node, bound) => {
    const until = performance.now() + bound.ms
    const geometry = (): string => {
      const box = node.getBoundingClientRect()
      const parts = [box.left, box.top, box.width, box.height]
      for (let up = node.parentElement; up !== null; up = up.parentElement) parts.push(up.scrollLeft, up.scrollTop)
      return parts.map((part) => part.toFixed(2)).join(',')
    }
    // A frame of the page, or false where none comes before the bound ends: a timer's tick is never taken for a frame.
    const frameDrawn = (): Promise<boolean> =>
      new Promise<boolean>((resolve) => {
        const giveUp = setTimeout(() => {
          resolve(false)
        }, Math.max(0, until - performance.now()))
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
  }, { frames: STILL_FRAMES, ms: STILL_MS })
}

/**
 * Says what a touch at the centre of one start meets, and what of it lies outside the visible area. It scrolls nothing:
 * the start is brought to the middle first (`bringToCentre`) and its geometry stands still (`standsStill`).
 *
 * A control that is dimmed may give a touch to what holds it, in an engine that gives none to the control: only an
 * element that is neither the start nor what holds it counts as standing over it (the hit check). The start's box and
 * its words are also held, by their true top and bottom, left and right edges, against the visible area of the window
 * and of every scroller that holds them (the area inside its borders): a start or its words cut at an edge of one of
 * them, a part taller than the area included, is reported with the edge and the amount, so that the touch's centre
 * alone cannot pass a start that is half out of sight.
 */
async function touchAtCentre(button: Locator): Promise<TouchAtCentre> {
  return button.evaluate((node, nothingElse) => {
    const box = node.getBoundingClientRect()
    const x = box.left + box.width / 2
    const y = box.top + box.height / 2
    const over = document.elementsFromPoint(x, y)
    const top = over[0] ?? null
    const holds = top !== null && top.contains(node) && node instanceof HTMLButtonElement && node.disabled
    const words = node.querySelector('span')
    const named = (element: Element): string =>
      `${element.tagName.toLowerCase()}${element.className === '' ? '' : `.${String(element.className).split(' ').join('.')}`}`
    // The visible areas that hold the start: the window, and each ancestor that clips or scrolls what it holds.
    const areas = [{ name: 'the window', left: 0, top: 0, right: window.innerWidth, bottom: window.innerHeight }]
    for (let up = node.parentElement; up !== null; up = up.parentElement) {
      const style = getComputedStyle(up)
      if (!/(auto|scroll|hidden|clip)/.test(`${style.overflowX} ${style.overflowY}`)) continue
      const frame = up.getBoundingClientRect()
      const left = frame.left + up.clientLeft
      const top = frame.top + up.clientTop
      areas.push({ name: named(up), left, top, right: left + up.clientWidth, bottom: top + up.clientHeight })
    }
    const cut: string[] = []
    const parts: [string, DOMRect | undefined][] = [
      ['the start', box],
      ['its words', words?.getBoundingClientRect()]
    ]
    for (const [part, rect] of parts) {
      if (rect === undefined) continue
      for (const area of areas) {
        // The true edges: a part that is taller than the area is cut by it, and is reported as that.
        const above = area.top - rect.top
        const below = rect.bottom - area.bottom
        const left = area.left - rect.left
        const right = rect.right - area.right
        if (above > 0.5) cut.push(`${part} reaches ${above.toFixed(1)} px above ${area.name}`)
        if (below > 0.5) cut.push(`${part} reaches ${below.toFixed(1)} px below ${area.name}`)
        if (left > 0.5) cut.push(`${part} reaches ${left.toFixed(1)} px left of ${area.name}`)
        if (right > 0.5) cut.push(`${part} reaches ${right.toFixed(1)} px right of ${area.name}`)
      }
    }
    return {
      cutBy: cut.join('; '),
      met: top === null ? 'nothing at that point' : node.contains(top) || holds ? nothingElse : named(top),
      x,
      y,
      cut: words === null ? 0 : words.scrollWidth - words.clientWidth,
      within: box.left >= -0.5 && box.right <= window.innerWidth + 0.5
    }
  }, NOTHING_ELSE)
}

/**
 * Before a picture of the starts: no start's words are cut, a touch at the centre of each reaches it, and each start
 * and its words lie within the visible area of every scroller that holds them.
 */
async function expectStartsWhole(page: Page): Promise<void> {
  const buttons = page.getByRole('group', { name: 'Terminal shortcuts' }).getByRole('button')
  const count = await buttons.count()
  expect(count, 'the palette draws its starts').toBeGreaterThan(0)
  for (let each = 0; each < count; each += 1) {
    const button = buttons.nth(each)
    // One scroll, then the layout is given a bound of its own to stand still, then one measure that scrolls nothing.
    await bringToCentre(button)
    expect(
      await standsStill(button),
      `the geometry of start ${String(each)} stood still within ${String(STILL_FRAMES)} frames and ${String(STILL_MS)} ms of its scroll`
    ).toBe(true)
    const seen = await touchAtCentre(button)
    expect(seen.met, `what stands over the centre of start ${String(each)}`).toBe(NOTHING_ELSE)
    expect(seen.cutBy, `what of start ${String(each)} and its words lies outside the visible area`).toBe('')
    expect(seen.cut, `the words of start ${String(each)} are not cut`).toBeLessThanOrEqual(1)
    expect(seen.within, `start ${String(each)} stands within the screen's width`).toBe(true)
  }
}

/** The two surfaces of the phone's layout. */
type Surface = 'ios' | 'android'

/** Opens a session that holds no agent, on the phone, with the host saying what the scene says. */
async function openSession(
  page: Page,
  phone: (typeof PHONES)[number],
  text: (typeof TEXTS)[number],
  scene: Scene,
  surface: Surface
): Promise<string> {
  await page.setViewportSize({ width: phone.width, height: phone.height })
  await withSystemTextScale(page, text.scale)
  await page.goto(`/harness.html?surface=${surface}&tab=attention`)
  const id = await page.evaluate((name) => {
    const host = window.krTestHost
    if (host === undefined) return ''
    host.offerAgents(name === 'none' ? 0 : 2)
    if (name === 'resumed') host.pauseShortcut()
    if (name === 'held') host.computerHoldsInput(true)
    if (name === 'verified') host.launchScenario('verified_held_here')
    if (name === 'prompt') host.launchScenario('not_at_prompt')
    if (name === 'unserved') host.launchScenario('not_served')
    // A shell with no agent, and nothing in the listing that says an agent is in front of it or busy.
    const added = host.addShellSession()
    document.dispatchEvent(new Event('visibilitychange'))
    return added
  }, scene)
  expect(id).not.toBe('')
  await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: /^Sessions/ }).click()
  await page.locator(`.pl-row[data-session="${id}"]`).click()
  await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'semantic')
  await expect(page.getByRole('tablist', { name: 'Session view' })).toHaveCount(1)
  return id
}

/** Keeps a picture of the page in the evidence folder, in its state, for the size and the text. */
async function picture(
  page: Page,
  state: string,
  phone: { readonly label: string },
  text: (typeof TEXTS)[number]
): Promise<void> {
  const file = `palette-${state}-${phone.label}-${text.label}-${test.info().project.name}`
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

for (const phone of PHONES) {
  for (const text of TEXTS) {
    const where = `${phone.label}, ${text.label}`

    test(`a shell opens on the conversation with the palette, and a press of a start ends in the terminal with one take and one launch request, ${where}`, async ({
      page
    }) => {
      await openSession(page, phone, text, 'lit', 'ios')
      const palette = page.getByRole('group', { name: 'Terminal shortcuts' })
      await expect(palette.getByRole('button')).toHaveText(['Try Claude Code', 'Try Codex CLI'])
      await expect(page.getByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
      // No field that cannot send, and not the hint that messages do not reach the session.
      await expect(page.getByLabel('Message this session')).toHaveCount(0)
      await expect(page.locator('body')).not.toContainText('Messages from the phone do not reach this session')
      const start = palette.getByRole('button', { name: 'Try Claude Code' })
      await expect(start).toBeEnabled()
      await expectStartsWhole(page)
      await picture(page, 'lit', phone, text)
      await page.waitForTimeout(SETTLE_MS + 100)
      await start.click()
      await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
      await expect
        .poll(() => page.evaluate(() => window.krTestHost?.launches.length ?? 0), {
          message: 'one launch request reached the host after the press',
          timeout: 10_000
        })
        .toBe(1)
      await page.waitForTimeout(500)
      const launches = await page.evaluate(() => window.krTestHost?.launches.map((launch) => launch.command) ?? [])
      expect(launches).toEqual([{ arguments: ['claude'] }])
      const takes = await page.evaluate(
        () => window.krTestHost?.terminalViews.flatMap((view) => view.inputs).filter((input) => input.kind === 'take').length ?? 0
      )
      expect(takes, 'control was taken once, by the press').toBe(1)
      await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
      // The row of starts left with the conversation: the focus is on the program's keyboard, not lost with the start.
      await expect
        .poll(() => page.evaluate(() => document.activeElement?.hasAttribute('data-program-keyboard') === true), {
          message: "the focus is on the program's keyboard after the launch",
          timeout: 10_000
        })
        .toBe(true)
      await picture(page, 'launch-requested', phone, text)
    })

    test(`a host that offers no agent says the one line, ${where}`, async ({ page }) => {
      await openSession(page, phone, text, 'none', 'ios')
      const line = page.getByText('No terminal shortcuts for this session.')
      await expect(line).toBeVisible()
      await expect(page.getByRole('group', { name: 'Terminal shortcuts' })).toHaveCount(0)
      await line.scrollIntoViewIfNeeded()
      await picture(page, 'no-offer', phone, text)
    })

    test(`a host that does not serve the surface says so and draws no start, ${where}`, async ({ page }) => {
      await openSession(page, phone, text, 'unserved', 'ios')
      await expect(page.getByTestId('palette-reason')).toHaveText('Starting something here is not available on this host.')
      await expect(page.getByRole('group', { name: 'Terminal shortcuts' })).toHaveCount(0)
      await picture(page, 'not-served', phone, text)
    })
  }
}

/** Two frames of the page, so that a layout that a change set off has settled before it is read. They get `WAIT_MS`. */
async function framesDrawn(page: Page): Promise<void> {
  const drawn = await page.evaluate(
    (bound) =>
      new Promise<boolean>((done) => {
        setTimeout(() => {
          done(false)
        }, bound)
        requestAnimationFrame(() => {
          requestAnimationFrame(() => {
            done(true)
          })
        })
      }),
    WAIT_MS
  )
  expect(drawn, `two frames of the page were drawn within ${String(WAIT_MS)} ms`).toBe(true)
}

/**
 * Whether the start is in sight in the view: wholly within its visible area, or, where it is taller than that area,
 * with its centre within it.
 */
async function inSight(start: Locator, view: Locator): Promise<boolean> {
  const area = await view.evaluate((node) => {
    const box = node.getBoundingClientRect()
    return { top: box.top + node.clientTop, bottom: box.top + node.clientTop + node.clientHeight }
  })
  return start.evaluate((node, within) => {
    const box = node.getBoundingClientRect()
    const centre = box.top + box.height / 2
    if (box.height > within.bottom - within.top + 1) return centre >= within.top && centre <= within.bottom
    return box.top >= within.top - 0.5 && box.bottom <= within.bottom + 0.5
  }, area)
}

// The dimmed scenes on both surfaces of the phone's layout, and the scroll that a person makes to reach the upper start.
for (const surface of ['ios', 'android'] as const) {
  const kept = surface === 'ios' ? '' : `-${surface}`
  for (const phone of PHONES) {
    for (const text of TEXTS) {
      // The titles of the iOS scenes are what they were; the Android scenes say their surface.
      const where = surface === 'ios' ? `${phone.label}, ${text.label}` : `${phone.label}, ${text.label}, ${surface}`

      test(`a terminal that another holds dims the starts and names the holder, with the act that shows the terminal, ${where}`, async ({
        page
      }) => {
        await openSession(page, phone, text, 'held', surface)
        const palette = page.getByRole('group', { name: 'Terminal shortcuts' })
        await expect(palette.getByRole('button').first()).toBeDisabled()
        await expect(page.getByTestId('palette-reason')).toHaveText("Another connection holds this terminal's input.")
        await expect(page.getByRole('button', { name: 'Terminal' })).toBeVisible()
        await expectStartsWhole(page)
        await picture(page, `held-elsewhere${kept}`, phone, text)
        // A press on a dimmed start reaches nothing: the holder has the input, so nothing was armed, and no take and no
        // launch were asked, and the view stays where it was.
        // The press is made where the start stands in view, so that it is a press on the start and not on what is there.
        const firstStart = palette.getByRole('button').first()
        await bringToCentre(firstStart)
        expect(await standsStill(firstStart), 'the first start stood still within its bound').toBe(true)
        const first = await touchAtCentre(firstStart)
        expect(first.met, 'the press is made on the first start').toBe(NOTHING_ELSE)
        await page.mouse.click(first.x, first.y)
        await page.waitForTimeout(SETTLE_MS + 300)
        await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'semantic')
        expect(await page.evaluate(() => window.krTestHost?.launches.length ?? 0)).toBe(0)
        const takes = await page.evaluate(
          () => window.krTestHost?.terminalViews.flatMap((view) => view.inputs).filter((input) => input.kind === 'take').length ?? 0
        )
        expect(takes).toBe(0)
      })

      test(`a terminal that is not at a prompt says the surface's reason, with the act that shows the terminal, ${where}`, async ({
        page
      }) => {
        await openSession(page, phone, text, 'prompt', surface)
        const palette = page.getByRole('group', { name: 'Terminal shortcuts' })
        await expect(palette.getByRole('button').first()).toBeDisabled()
        await expect(page.getByTestId('palette-reason')).toHaveText(
          'The terminal is not at a prompt: something is running in it.'
        )
        await expect(page.getByRole('button', { name: 'Terminal' })).toBeVisible()
        await expectStartsWhole(page)
        await picture(page, `not-at-prompt${kept}`, phone, text)
      })
    }
  }

  // At the narrowest screen and the largest text the palette is taller than the view that holds it, and the upper start
  // stands above the end that the view first shows. A person scrolls up to it, and a change of the layout that follows
  // (here a slightly shorter window, as a bar that appears makes it) puts nothing back: the view stays where it was
  // scrolled to, with the start in it.
  for (const scene of ['held', 'prompt'] as const) {
    test(`keeps a scroll that brought the upper start into view when the layout settles, ${scene}, 320x568, text-312, ${surface}`, async ({
      page
    }) => {
      const phone = PHONES[1]
      const text = TEXTS[1]
      await openSession(page, phone, text, scene, surface)
      const view = page.locator('.m-session[data-pane="semantic"] .ms-view')
      const upper = page.getByRole('group', { name: 'Terminal shortcuts' }).getByRole('button').first()
      await expect(upper).toBeDisabled()
      await framesDrawn(page)
      const room = await view.evaluate((node) => ({ client: node.clientHeight, scroll: node.scrollHeight }))
      expect(room.scroll, `the view holds more than it shows: ${JSON.stringify(room)}`).toBeGreaterThan(room.client)
      // The place at the start is the end of the view, and the upper start stands outside the area that the view shows.
      const startedAt = await view.evaluate((node) => node.scrollTop)
      expect(startedAt, `the view starts at its end: ${JSON.stringify(room)}`).toBeGreaterThanOrEqual(
        room.scroll - room.client - 1
      )
      expect(await inSight(upper, view), 'the upper start stands outside the area at the start').toBe(false)

      // A finger's scroll: a wheel over the view, up from its end, until the upper start is in sight.
      const box = await view.boundingBox()
      if (box === null) throw new Error('the view has no box')
      await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2)
      let wheels = 0
      for (let step = 0; step < 24 && !(await inSight(upper, view)); step += 1) {
        // Stop short of the top so that a reset to zero fails the resize check.
        const before = await view.evaluate((node) => node.scrollTop)
        await page.mouse.wheel(0, -Math.min(80, Math.ceil(before / 2)))
        wheels += 1
        await framesDrawn(page)
        // WebKit can keep scrolling after two frames. Observe movement before checking for rest.
        await expect.poll(() => view.evaluate((node) => node.scrollTop)).toBeLessThan(before)
        expect(await standsStill(upper), 'the upper start and its scrollers came to rest after the wheel').toBe(true)
      }
      expect(wheels, 'the scroll was made by at least one wheel event').toBeGreaterThan(0)
      expect(await inSight(upper, view), 'the scroll brought the upper start into sight').toBe(true)
      const scrolledTo = await view.evaluate((node) => node.scrollTop)
      expect(scrolledTo, 'the view is more than the resize tolerance from its top').toBeGreaterThan(2)
      expect(startedAt - scrolledTo, `the wheel moved the view up from ${String(startedAt)} to ${String(scrolledTo)}`).toBeGreaterThan(0)
      expect(scrolledTo, 'the scroll took the view from its end, so that it proves something').toBeLessThan(
        room.scroll - room.client - 1
      )

      // The layout changes, and settles: the view stays where the person put it, with the start in sight.
      await page.setViewportSize({ width: phone.width, height: phone.height - 6 })
      await framesDrawn(page)
      await page.waitForTimeout(300)
      await framesDrawn(page)
      const settledAt = await view.evaluate((node) => node.scrollTop)
      expect(Math.abs(settledAt - scrolledTo), `the view was at ${String(scrolledTo)} and is at ${String(settledAt)}`).toBeLessThanOrEqual(2)
      expect(await inSight(upper, view), 'the upper start is still in sight after the layout settled').toBe(true)
      await picture(page, `scrolled-to-the-upper-start-${scene}${kept}`, phone, text)
    })
  }
}

for (const phone of PHONES) {
  for (const text of TEXTS) {
    for (const colorScheme of ['light', 'dark'] as const) {
      test(`launcher picture disclosure, ${phone.label}, ${text.label}, ${colorScheme}`, async ({ page, browserName }) => {
        const surface = browserName === 'webkit' ? 'ios' : 'android'
        await page.emulateMedia({ colorScheme, reducedMotion: colorScheme === 'dark' ? 'reduce' : 'no-preference' })
        const id = await openSession(page, phone, text, 'lit', surface)
        const env = await page.evaluate(() => window.krTestHost?.connectionHistory().at(-1)?.environment_id)
        if (!env) throw new Error('No host environment')
        await page.evaluate(({ id, image }) => window.krTestHost?.images.set(id, [image]), { id, image: listed(env, id, 1) })
        const pictures = page.getByRole('button', { name: 'Pictures in this session', exact: true })
        const reads = () => page.evaluate(() => window.krTestHost?.images.asked.length)
        const arrow = () => pictures.evaluate((node) => {
          const mark = getComputedStyle(node, '::after')
          return mark.content === 'none' || mark.display === 'none' ? 'none' : mark.transform
        })
        await bringToCentre(pictures)
        expect(await standsStill(pictures)).toBe(true)
        const hit = await touchAtCentre(pictures)
        expect(hit.cutBy).toBe('')
        expect(hit.cut).toBeLessThanOrEqual(1)
        expect(hit.met).toBe(NOTHING_ELSE)
        const size = await pictures.boundingBox()
        expect(size?.height).toBeGreaterThanOrEqual(TARGET[surface])
        expect(size?.width).toBeGreaterThan(phone.width * 0.8)
        await page.mouse.move(hit.x, hit.y)
        await page.mouse.down()
        await page.mouse.move(1, hit.y)
        await page.mouse.up()

        await page.getByRole('button', { name: 'Try Codex CLI' }).focus()
        await page.keyboard.press(buttonTab(browserName))
        await expect(pictures).toBeFocused()
        await expect(pictures).toHaveAttribute('aria-expanded', 'false')
        await expect(pictures).toHaveCSS('outline-style', 'solid')
        expect(await standsStill(pictures)).toBe(true)
        expect((await touchAtCentre(pictures)).cutBy).toBe('')
        expect(await reads()).toBe(0)
        const closed = await arrow()
        expect(closed).not.toBe('none')
        await picture(page, `pictures-closed-${colorScheme}`, phone, text)
        await page.keyboard.press('Enter')
        await expect(pictures).toHaveAttribute('aria-expanded', 'true')
        await expect(pictures).toBeFocused()
        expect(await arrow()).not.toBe('none')
        expect(await arrow()).not.toBe(closed)
        const image = page.getByRole('img', { name: 'shot-1.png' })
        await expect(image).toBeVisible()
        await image.evaluate((node: HTMLImageElement) => node.decode())
        await pictures.evaluate((node) => node.scrollIntoView({ block: 'start', behavior: 'instant' }))
        expect(await standsStill(pictures)).toBe(true)
        await picture(page, `pictures-open-${colorScheme}`, phone, text)
        await page.keyboard.press('Space')
        await expect(pictures).toHaveAttribute('aria-expanded', 'false')
        await expect(pictures).toBeFocused()
        await expect(image).toHaveCount(0)
        expect(await arrow()).toBe(closed)
        expect(await reads()).toBe(1)
      })

      test(`launcher order and keyboard, ${phone.label}, ${text.label}, ${colorScheme}`, async ({ page, browserName }) => {
        const tab = buttonTab(browserName)
        await page.emulateMedia({ colorScheme, reducedMotion: colorScheme === 'dark' ? 'reduce' : 'no-preference' })
        await openSession(page, phone, text, 'lit', test.info().project.name === 'webkit' ? 'ios' : 'android')
        const starts = page.getByRole('group', { name: 'Terminal shortcuts' }).getByRole('button')
        await expect(starts).toHaveText(['Try Claude Code', 'Try Codex CLI'])
        await expect(starts.first()).toBeEnabled()
        const pictures = page.getByRole('button', { name: 'Pictures in this session' })
        expect(await standsStill(starts.first())).toBe(true)
        const conversation = page.getByTestId('mobile-conversation')
        expect(await conversation.evaluate((node) => node.closest('.m-pane')?.scrollTop)).toBe(0)
        await picture(page, `launcher-${colorScheme}`, phone, text)
        for (const button of [starts.first(), starts.last()]) {
          const hit = await touchAtCentre(button)
          expect(hit.cutBy).toBe('')
          expect(hit.met).toBe(NOTHING_ELSE)
          expect(await button.evaluate((node) => node.clientWidth)).toBeGreaterThan(phone.width * 0.8)
        }
        const bottom = await starts.last().evaluate((node) => node.getBoundingClientRect().bottom)
        expect(await pictures.evaluate((node) => node.getBoundingClientRect().top)).toBeGreaterThan(bottom)
        await page.evaluate(() => {
          document.documentElement.style.setProperty('--safe-top', '20px')
          document.documentElement.style.setProperty('--safe-bottom', '34px')
        })
        await starts.first().focus()
        await askForConfirmation(page, 'launcher')
        const toast = page.locator('.m-shell > .toast')
        await toast.hover()
        await expect(starts.first()).toBeFocused()
        await expectNoticeRoom(page)
        await page.keyboard.press(tab)
        await expect(starts.last()).toBeFocused()
        expect(await standsStill(starts.last())).toBe(true)
        await expectNoticeRoom(page)
        await picture(page, `launcher-notice-${colorScheme}`, phone, text)
        await page.keyboard.press(tab)
        await expect(pictures).toBeFocused()
        await page.keyboard.press('Enter')
        await expect(pictures).toHaveAttribute('aria-expanded', 'true')
        expect(await page.evaluate(() => window.krTestHost?.launches.length)).toBe(0)
        expect(await page.evaluate(() => window.krTestHost?.reviewed)).toEqual([])
        expect(await page.evaluate(() => window.krTestHost?.terminalViews.flatMap((view) => view.inputs))).toEqual([])
      })
    }
  }
}

for (const phone of [...PHONES, { label: '568x320', width: 568, height: 320 }]) {
  const landscape = phone.width > phone.height
  for (const text of TEXTS) {
    for (const colorScheme of ['light', 'dark'] as const) {
      test(`setup review and keyboard, ${phone.label}, ${text.label}, ${colorScheme}`, async ({ page, browserName }) => {
        const tab = buttonTab(browserName)
        const surface = test.info().project.name === 'webkit' ? 'ios' : 'android'
        await page.emulateMedia({ colorScheme, reducedMotion: colorScheme === 'dark' ? 'reduce' : 'no-preference' })
        await page.setViewportSize({ width: phone.width, height: phone.height })
        await withSystemTextScale(page, text.scale)
        await page.goto(`/harness.html?surface=${surface}&tab=attention`)
        const session = await page.evaluate((mixed) => {
          const root = document.documentElement.style
          root.setProperty('--safe-top', '20px')
          root.setProperty('--safe-bottom', '34px')
          root.setProperty('--safe-left', mixed ? '28px' : '0px')
          root.setProperty('--safe-right', mixed ? '28px' : '0px')
          const host = window.krTestHost
          if (!host) throw new Error('Missing host')
          host.reachAsPhone({ rights: ['session.view', 'host.manage', 'terminal.input'] })
          host.offerAgents(mixed ? 2 : 0)
          host.setSetup({
            visit: 'visit', host_device_id: 'studio', environment_id: 'local',
            rows: [{ plugin_id: 'agent', attempt: 'offered', previous_attempt: null, earlier_unknown: true, previous: null, label: 'OpenCode', status: 'available', reference: 'offer' }]
          }, {
            hosts_known: false,
            ceremony: 'passcode',
            requests: [{
              reference: 'review', host_name: 'Studio', title: 'Set up OpenCode', detail: null, value: null,
              facts: [
                { label: 'Release', value: '1.2', code: true },
                { label: 'Package digest', value: 'ab'.repeat(32), code: true },
                ...Array.from({ length: 14 }, (_, i) => ({
                  label: `Command ${i + 1}`, value: `opencode --profile workspace-${i + 1}`, code: true
                }))
              ],
              notice: 'This package can start commands on Studio.',
              statement: 'This command starts OpenCode in the current workspace. '.repeat(5),
              placement: null, reading: 'opencode --profile workspace-14',
              checkable: true, expires_at_ms: Date.now() + 60000
            }]
          }, 'completed')
          const id = host.addShellSession()
          document.dispatchEvent(new Event('visibilitychange'))
          return id
        }, landscape)
        await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: /^Sessions/ }).click()
        await page.locator(`.pl-row[data-session="${session}"]`).click()
        const setup = page.getByRole('button', { name: 'Set up OpenCode' })
        const confirm = page.getByRole('button', { name: 'Confirm with your passcode' })
        for (const [button, state] of [[setup, 'setup'], [confirm, 'review']] as const) {
          await expect(button).toBeEnabled()
          if (state === 'setup') {
            await expect(page.getByText('The result of an earlier setup request is unknown.')).toBeVisible()
            const reason = page.getByTestId('attach-reason')
            await expect(reason).toHaveCount(1)
            await expect(reason).toContainText('This device may not send files to this host')
            await expect(page.getByTestId('mobile-conversation').getByTestId('attach-reason')).toBeVisible()
            if (landscape) {
              const starts = page.getByRole('group', { name: 'Terminal shortcuts' }).getByRole('button')
              await expect(starts).toHaveCount(2)
              await starts.last().focus()
              await page.keyboard.press(tab)
            } else {
              await expect(page.getByTestId('palette')).toBeHidden()
              await setup.focus()
            }
            await expect(setup).toBeFocused()
          } else {
            const review = page.getByRole('region', { name: 'Review setup on Studio' })
            await expect(review).toContainText('The result of an earlier setup request is unknown. This is a new request.')
            const heading = review.getByRole('heading')
            await expect(heading).toBeFocused()
            // The sheet moves on animation frames, outside document.getAnimations().
            await expect(page.getByTestId('sheet')).toHaveAttribute('data-presentation', 'here')
            await expect(heading).toBeInViewport()
            await expect(page.locator('body > .sheet-layer .sheet')).toHaveCSS('padding-bottom', '34px')
            const digest = review.getByText('ab'.repeat(32), { exact: true })
            await expect(digest).toBeVisible()
            expect(await digest.evaluate((node) => node.clientWidth)).toBeGreaterThan(120)
            expect(await digest.evaluate((node) => node.scrollWidth - node.clientWidth)).toBeLessThanOrEqual(1)
            await expect(review.locator('time')).toHaveAttribute('datetime', /Z$/)
            await expect(review.getByText('Command 14', { exact: true })).toBeVisible()
            expect(await review.evaluate((node) => node.scrollWidth - node.clientWidth)).toBeLessThanOrEqual(1)
            await picture(page, `terms-${colorScheme}`, phone, text)
            await page.keyboard.press(tab)
            await expect(confirm).toBeFocused()
          }
          await expect(button).toBeFocused()
          await expect(button).toBeInViewport({ ratio: 0.99 })
          const bounds = await button.evaluate((node) => {
            const box = node.getBoundingClientRect()
            return { top: box.top, bottom: box.bottom, height: box.height }
          })
          expect(bounds.top).toBeGreaterThanOrEqual(19.5)
          expect(bounds.bottom).toBeLessThanOrEqual(phone.height - 33.5)
          expect(bounds.height).toBeGreaterThanOrEqual(surface === 'ios' ? 44 : 48)
          expect(await standsStill(button)).toBe(true)
          await page.waitForTimeout(SETTLE_MS + 100)
          const hit = await touchAtCentre(button)
          expect(hit.met).toBe(NOTHING_ELSE)
          expect(hit.cutBy).toBe('')
          await picture(page, `${state}-${colorScheme}`, phone, text)
          await page.mouse.move(hit.x, hit.y)
          const resting = await button.evaluate((node) => getComputedStyle(node).backgroundImage)
          await page.mouse.down()
          await expect(button).toHaveAttribute('data-pressed', 'true')
          expect(await button.evaluate((node) => getComputedStyle(node).backgroundImage)).not.toBe(resting)
          await button.dispatchEvent('pointercancel')
          await page.mouse.up()
          await expect(button).toHaveCSS('background-image', resting)
          await expect(button).toBeEnabled()
          expect(await page.evaluate(() => window.krTestHost?.reviewed)).toEqual([])
          expect(await page.evaluate(() => window.krTestHost?.setupCalls.filter((call) => call.startsWith('ask'))))
            .toEqual(state === 'setup' ? [] : ['ask:offer'])
          if (!(await button.evaluate((node) => node === document.activeElement))) {
            // A mouse press in WebKit can move focus away from the control.
            if (state === 'setup') await setup.focus()
            else {
              await page.getByRole('heading', { name: 'Review setup on Studio' }).focus()
              await page.keyboard.press(tab)
            }
          }
          await expect(button).toBeFocused()
          await page.keyboard.down('Enter')
          await expect(button).toHaveAttribute('data-pressed', 'true')
          expect(await button.evaluate((node) => getComputedStyle(node).backgroundImage)).not.toBe(resting)
          expect(await page.evaluate(() => window.krTestHost?.reviewed)).toEqual([])
          await page.keyboard.up('Enter')
        }
        await expect(page.getByText('OpenCode: Previous request: Setup complete')).toBeVisible()
        expect(await page.evaluate(() => window.krTestHost?.setupCalls.filter((call) => call.startsWith('finish:'))))
          .toEqual(['finish:offer'])
        if (!landscape) await expect(page.getByTestId('palette')).toBeVisible()
        const reason = page.getByTestId('attach-reason')
        await expect(reason).toHaveCount(1)
        await bringToCentre(reason)
        await expect(reason).toBeInViewport()
        await expect(page.getByRole('group', { name: 'Terminal shortcuts' })).toHaveCount(landscape ? 1 : 0)
        expect(await page.evaluate(() => window.krTestHost?.launches.length)).toBe(0)
        expect(await page.evaluate(() => window.krTestHost?.reviewed)).toEqual(['review'])
      })
    }
  }
}

async function expectCancelled(page: Page, reason: string, name: string): Promise<void> {
  const toast = page.locator('.toast:not([data-leaving]) .toast-text')
  const visible = toast.locator('[aria-hidden="true"]')
  await expect(visible).toHaveText(name.startsWith('departure') ? 'Terminal busy.' : 'Prompt changed.')
  await expect(visible).toBeVisible()
  const spoken = `Start cancelled. ${reason}`
  await expect(toast.locator('.spoken-form')).toHaveText(spoken)
  const announcement = page.locator('[data-announcements][aria-live="polite"] p', { hasText: spoken })
  await expect(announcement).toHaveCount(1)
  await expect(announcement).toHaveText(spoken)
  await expect.poll(() => toast.evaluate((node) =>
    node.scrollWidth <= node.clientWidth + 1 && node.scrollHeight <= node.clientHeight + 1
  )).toBe(true)
  if (name.endsWith('text-312')) {
    await expectNoticeRoom(page)
    const dismiss = page.locator('.toast:not([data-leaving])').getByRole('button', { name: 'Dismiss' })
    const hit = await touchAtCentre(dismiss)
    expect(hit.cutBy).toBe('')
    expect(hit.within).toBe(true)
    expect(hit.met).toBe(NOTHING_ELSE)
    const bounds = await dismiss.boundingBox()
    expect(bounds?.width).toBeGreaterThanOrEqual(TARGET.ios)
    expect(bounds?.height).toBeGreaterThanOrEqual(TARGET.ios)
  }
  await page.screenshot({ path: screenshotPath(`cancelled-${name}-${test.info().project.name}`) })
}

for (const [change, size] of [
  ['departure', 0], ['generation', 0], ['same', 0], ['departure', 1], ['generation', 1]
] as const) {
  const name = size === 0 ? change : `${change}-320x568-text-312`
  test(`an armed Chat start follows only the confirmed prompt: ${name}`, async ({ page }) => {
    const phone = PHONES[size]
    const text = TEXTS[size]
    await page.emulateMedia({ reducedMotion: change === 'departure' ? 'no-preference' : 'reduce' })
    await openSession(page, phone, text, change === 'departure' ? 'lit' : 'verified', 'ios')
    const start = page.getByRole('button', { name: 'Try Claude Code' })
    await expect(start).toBeEnabled()
    await page.evaluate(() => window.krTestHost?.holdTerminalControl())
    await page.waitForTimeout(SETTLE_MS + 100)
    await start.press('Enter')
    await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
    const reads = () => page.evaluate(() => window.krTestHost?.terminalViews.at(-1)?.launchReads ?? 0)
    const takes = () => page.evaluate(() =>
      window.krTestHost?.terminalViews.flatMap((view) => view.inputs).filter((input) => input.kind === 'take').length
    )
    await page.evaluate(() => window.krTestHost?.launchScenario('follow'))
    await expect.poll(takes, { timeout: 4000 }).toBe(1)
    if (change === 'departure') {
      const before = await reads()
      await page.evaluate(() => window.krTestHost?.launchScenario('not_at_prompt'))
      await expect.poll(reads, { timeout: 4000 }).toBeGreaterThan(before)
      await expectCancelled(page, 'The terminal is not at a prompt: something is running in it.', name)
    }
    const beforeGrant = await reads()
    await page.evaluate((move) => {
      const host = window.krTestHost
      host?.launchScenario('follow')
      if (move) host?.changePromptGeneration()
      host?.terminalViews.at(-1)?.grantControl()
    }, change !== 'same')
    if (change === 'same') {
      await expect.poll(() => page.evaluate(() => window.krTestHost?.launches.length), { timeout: 6000 }).toBe(1)
    } else {
      if (change === 'departure') {
        await expect.poll(() => page.evaluate(() => window.krTestHost?.terminalViews.at(-1)?.control.state)).toBe('watching')
        await expect(page.getByRole('switch', { name: 'Take control' })).not.toBeChecked()
        await expect.poll(reads, { timeout: 6000 }).toBeGreaterThan(beforeGrant)
      } else if (size === 0) {
        await expect(page.getByTestId('launch-chips').getByRole('button', { name: 'Try Claude Code' })).toBeEnabled({
          timeout: 6000
        })
      } else {
        // The smallest terminal can hide its row. Confirm both the initial and verified reads.
        await expect.poll(reads, { timeout: 6000 }).toBeGreaterThan(beforeGrant + 1)
      }
      if (change === 'generation') {
        await expectCancelled(page, 'The prompt changed since it was last checked.', name)
      }
      await page.waitForTimeout(300)
      expect(await page.evaluate(() => window.krTestHost?.launches)).toEqual([])
      await picture(page, `prompt-${change}`, phone, text)
    }
    expect(await takes()).toBe(1)
  })
}

test('an empty setup read leaves the shortcuts usable until the owner asks again, 320x568, text-312', async ({ page, browserName }) => {
  const phone = PHONES[1]
  const text = TEXTS[1]
  const surface = browserName === 'webkit' ? 'ios' : 'android'
  await page.setViewportSize({ width: phone.width, height: phone.height })
  await withSystemTextScale(page, text.scale)
  await page.goto(`/harness.html?surface=${surface}&tab=attention`)
  const session = await page.evaluate(() => {
    const host = window.krTestHost
    if (!host) throw new Error('Missing host')
    host.reachAsPhone({ rights: ['session.view', 'terminal.input', 'host.manage'] })
    host.offerAgents(2)
    host.setSetup({ visit: 'empty', host_device_id: 'studio', environment_id: 'local', rows: [] },
      { hosts_known: false, ceremony: 'none', requests: [] }, 'refused')
    const id = host.addShellSession()
    document.dispatchEvent(new Event('visibilitychange'))
    return id
  })
  await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: /^Sessions/ }).click()
  await page.locator(`.pl-row[data-session="${session}"]`).click()
  const refresh = page.getByRole('button', { name: 'Refresh setup' })
  const shortcut = page.getByRole('button', { name: 'Try Codex CLI' })
  await expect(refresh).toBeVisible()
  await expect(shortcut).toBeEnabled()
  await expect(shortcut).toHaveAccessibleDescription('Run in Terminal')
  await expectStartsWhole(page)
  await page.evaluate(() => {
    window.krTestHost?.setSetup({
      visit: 'found', host_device_id: 'studio', environment_id: 'local',
      rows: [{ plugin_id: 'kalareach/codex', label: 'Codex CLI', attempt: 'one', status: 'available',
        reference: 'offer', previous_attempt: null, earlier_unknown: false, previous: null }]
    }, { hosts_known: false, ceremony: 'none', requests: [] }, 'refused')
  })
  const setup = page.getByRole('button', { name: 'Set up Codex CLI' })
  await expect(setup).toHaveCount(0)
  await bringToCentre(refresh)
  expect(await standsStill(refresh)).toBe(true)
  expect((await touchAtCentre(refresh)).cutBy).toBe('')
  await picture(page, 'refresh', phone, text)
  await refresh.focus()
  await page.keyboard.press('Enter')
  await expect(setup).toBeEnabled()
  await expect(shortcut).toBeEnabled()
  await bringToCentre(setup)
  expect(await standsStill(setup)).toBe(true)
  expect((await touchAtCentre(setup)).cutBy).toBe('')
  await picture(page, 'setup-found', phone, text)
  expect(await page.evaluate(() => window.krTestHost?.setupCalls)).toEqual([
    expect.stringMatching(/^list:/), 'cancel:empty', expect.stringMatching(/^list:/)
  ])
  expect(await page.evaluate(() => window.krTestHost?.launches)).toEqual([])
})

test('a host whose look reads one agent not found draws no start for it in the palette and none in the terminal view row', async ({ page, browserName }) => {
  const surface = browserName === 'webkit' ? 'ios' : 'android'
  await page.setViewportSize({ width: 390, height: 844 })
  await page.goto(`/harness.html?surface=${surface}&tab=attention`)
  const session = await page.evaluate(() => {
    const host = window.krTestHost
    if (!host) throw new Error('Missing host')
    host.reachAsPhone({ rights: ['session.view', 'terminal.input', 'host.manage'] })
    host.offerAgents(2)
    host.setSetup({ visit: 'empty', host_device_id: 'studio', environment_id: 'local', rows: [], not_found: ['kalareach/codex'] },
      { hosts_known: false, ceremony: 'none', requests: [] }, 'refused')
    const id = host.addShellSession()
    document.dispatchEvent(new Event('visibilitychange'))
    return id
  })
  await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: /^Sessions/ }).click()
  await page.locator(`.pl-row[data-session="${session}"]`).click()
  const starts = page.getByRole('group', { name: 'Terminal shortcuts' }).getByRole('button')
  // The conversation's palette: the setup's look has been made, and the start of the agent it did not find is not drawn.
  await expect(page.getByRole('button', { name: 'Refresh setup' })).toBeVisible()
  await expect(starts).toHaveText(['Try Claude Code'])
  await expect(page.getByRole('button', { name: 'Try Codex CLI' })).toHaveCount(0)
  // One start is left, so the palette says nothing of the one that is not.
  await expect(page.getByTestId('palette-missing')).toHaveCount(0)
  // The terminal view's row draws the same offers: the same look hides the same agent.
  await page.getByRole('tab', { name: 'Terminal', exact: true }).click()
  await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
  await expect(starts).toHaveText(['Try Claude Code'])
  await expect(page.getByRole('button', { name: 'Try Codex CLI' })).toHaveCount(0)
  expect(await page.evaluate(() => window.krTestHost?.launches)).toEqual([])
})

test('a session that opens on the terminal draws no start for an agent the host did not find, with no conversation shown first', async ({ page, browserName }) => {
  const surface = browserName === 'webkit' ? 'ios' : 'android'
  await page.setViewportSize({ width: 390, height: 844 })
  await page.goto(`/harness.html?surface=${surface}&tab=attention`)
  await page.evaluate(() => {
    const host = window.krTestHost
    if (!host) throw new Error('Missing host')
    host.reachAsPhone({ rights: ['session.view', 'terminal.input', 'host.manage'] })
    host.offerAgents(2)
    host.setSetup({ visit: 'empty', host_device_id: 'studio', environment_id: 'local', rows: [], not_found: ['kalareach/codex'] },
      { hosts_known: false, ceremony: 'none', requests: [] }, 'refused')
    host.records.raiseAgentWaiting(host.addShellSession(), 'look', 'Claude Code needs you')
    document.dispatchEvent(new Event('visibilitychange'))
  })
  // The route into the session names the terminal: the conversation is never shown.
  await page.getByRole('button', { name: /^Open terminal/ }).first().click()
  await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
  const starts = page.getByRole('group', { name: 'Terminal shortcuts' }).getByRole('button')
  await expect(starts).toHaveText(['Try Claude Code'])
  await expect(page.getByRole('button', { name: 'Try Codex CLI' })).toHaveCount(0)
  // The terminal view made the visit's one look and let the visit go.
  expect(await page.evaluate(() => window.krTestHost?.setupCalls.filter((call) => call.startsWith('list:')).length)).toBe(1)
  expect(await page.evaluate(() => window.krTestHost?.launches)).toEqual([])
})

test.describe('focus after a Chat shortcut tap', () => {
  test.use({ hasTouch: true })

  for (const surface of ['android', 'ios'] as const) {
    for (const destination of ['program', 'Chat'] as const) {
      test(`keeps focus on the intended target, ${destination}, ${surface}`, async ({ page }) => {
        await page.emulateMedia({ reducedMotion: surface === 'ios' ? 'no-preference' : 'reduce' })
        const id = await openSession(page, PHONES[0], TEXTS[0], 'lit', surface)
        const start = page.getByTestId('palette').getByRole('button', { name: 'Try Claude Code' })
        await expect(start).toBeEnabled()
        await page.evaluate(() => window.krTestHost?.holdTerminalControl())
        const ready = await page.evaluate((delay) => performance.now() + delay, SETTLE_MS)
        await page.waitForFunction((time) => performance.now() >= time, ready)
        await start.tap()
        const terminal = page.getByRole('tab', { name: 'Terminal' })
        const chat = page.getByRole('tab', { name: 'Chat' })
        const toggle = page.getByRole('switch', { name: 'Take control' })
        await expect(terminal).toHaveAttribute('aria-selected', 'true')
        await expect(toggle).toHaveAttribute('aria-busy', 'true')
        await expect(toggle).not.toBeChecked()
        if (destination === 'Chat') await chat.focus()
        await page.evaluate(() => window.krTestHost?.terminalViews[0]?.grantControl())
        await expect.poll(() => page.evaluate(() => window.krTestHost?.launches)).toEqual([
          expect.objectContaining({ sessionId: id, command: { arguments: ['claude'] } })
        ])
        await expect(page.getByTestId('launch-chips')).toHaveCount(0)
        await expect(toggle).toBeChecked()
        const program = page.getByRole('textbox', { name: 'Type to the program' })
        await expect(destination === 'Chat' ? chat : program).toBeFocused()
        if (destination === 'program') await page.keyboard.insertText('x')
        await toggle.tap()
        await expect(toggle).not.toBeChecked()
        await expect(program).toHaveCount(0)
        const expected = destination === 'program' ? ['take', 'text', 'release'] : ['take', 'release']
        await expect.poll(() => page.evaluate(() =>
          window.krTestHost?.terminalViews.flatMap((view) => view.inputs.map((input) => input.kind))
        )).toEqual(expected)
        expect(await page.evaluate(() => window.krTestHost?.shortcutPresses)).toEqual([0])
      })
    }
  }
})

for (const result of ['lost', 'busy', 'reacquired'] as const) {
  test(`a held launch answer leaves input and focus with the current take: ${result}`, async ({ page, browserName }) => {
    const surface = browserName === 'webkit' ? 'ios' : 'android'
    await openSession(page, PHONES[0], TEXTS[0], 'lit', surface)
    const held = await page.evaluateHandle((code) => {
      const host = window.krTestHost
      if (!host) throw new Error('No host')
      host.refuseLaunches(code, 'Launch refused')
      return host.hold('launch')
    }, result === 'busy' ? 'EDITOR_BUSY' : 'LEASE_LOST')
    const start = page.getByTestId('palette').getByRole('button', { name: 'Try Claude Code' })
    await expect(start).toBeEnabled()
    await page.waitForTimeout(SETTLE_MS + 100)
    await start.press('Enter')
    const toggle = page.getByRole('switch', { name: 'Take control' })
    const field = page.getByLabel('Type to the program')
    const inputs = () => page.evaluate(() => window.krTestHost?.terminalViews.flatMap((view) => view.inputs))
    const take: unknown = expect.objectContaining({ kind: 'take', number: 1, only_if_free: true })
    await expect.poll(() => held.evaluate((gate) => gate.count)).toBe(1)
    await expect(toggle).toBeChecked()
    await expect(field).toBeFocused()
    expect(await inputs()).toEqual([take])

    if (result === 'reacquired') {
      await toggle.press('Space')
      await expect(field).toHaveCount(0)
      await toggle.press('Space')
      await expect(toggle).toBeChecked()
      await field.focus()
    }
    await keyboard(page, 260)
    await expect(field).toBeFocused()
    // Only loss of the current take sends a control change alongside the launch refusal.
    if (result === 'lost') await page.evaluate(() => window.krTestHost?.terminalViews[0]?.loseControl())
    await held.evaluate((gate) => { gate.release() })
    const toast = page.locator('.toast:not([data-leaving]) .toast-text')
    const words = result === 'busy'
      ? 'The terminal was busy, so the launch was not installed. Nothing was typed.'
      : 'Launch failed. This command could not use the terminal. Nothing was typed.'
    const brief = result === 'busy' ? 'Terminal busy. Nothing was typed.' : 'Launch failed. Nothing was typed.'
    await expect(toast.locator('.spoken-form')).toHaveText(words)
    await expect(toast.locator('[aria-hidden="true"]')).toHaveText(brief)
    await expect(page.locator('[data-announcements][aria-live="polite"] p', { hasText: words })).toHaveCount(1)
    await expect.poll(() => toast.evaluate(node =>
      node.scrollWidth <= node.clientWidth + 1 && node.scrollHeight <= node.clientHeight + 1
    )).toBe(true)
    await expect(toggle).not.toHaveAttribute('aria-busy', 'true')
    const control = () => page.evaluate(() => window.krTestHost?.terminalViews[0]?.control)
    if (result === 'lost') {
      await expect(toggle).not.toBeChecked()
      await expect(toggle).toBeFocused()
      await expect(field).toHaveCount(0)
      await expect(page.getByTestId('terminal-status')).toContainText('Control ended')
      expect(await control()).toMatchObject({ state: 'watching', number: 1 })
      await page.keyboard.press('q')
      expect(await inputs()).toEqual([take])
    } else {
      await expect(toggle).toBeChecked()
      await expect(field).toBeFocused()
      const number = result === 'busy' ? 1 : 3
      expect(await control()).toMatchObject({ state: 'controlling', number })
      const prior = result === 'busy' ? [take] : [take, { kind: 'release', number: 2 }, { kind: 'take', number: 3 }]
      expect(await inputs()).toEqual(prior)
      await page.keyboard.insertText('q')
      await expect.poll(inputs).toEqual([...prior, { kind: 'text', take: number, text: 'q' }])
    }
    await page.screenshot({ path: screenshotPath(`phone-launch-answer-${result}-${browserName}`) })
    expect(await page.evaluate(() => window.krTestHost?.launches)).toEqual([])
    expect(await page.evaluate(() => window.krTestHost?.shortcutPresses)).toEqual([0])
    expect(await page.evaluate(() => window.krTestHost?.submissions)).toBe(0)
  })
}

for (const cause of ['hidden', 'pagehide', 'pause', 'native', 'rights', 'connection', 'focus', 'stale'] as const) {
  test(`Chat shortcut interrupted during acquisition: ${cause}`, async ({ page }) => {
    await page.emulateMedia({ reducedMotion: cause === 'hidden' ? 'no-preference' : 'reduce' })
    await openSession(page, PHONES[0], TEXTS[0], cause === 'stale' ? 'resumed' : 'lit',
      test.info().project.name === 'webkit' ? 'ios' : 'android')
    const shortcut = page.getByRole('button', { name: 'Try Claude Code' })
    await expect(shortcut).toBeEnabled()
    await page.evaluate(() => window.krTestHost?.holdTerminalControl())
    await page.waitForTimeout(SETTLE_MS + 100)
    const began = Date.now()
    await shortcut.press('Enter')
    const takes = () => page.evaluate(() =>
      window.krTestHost?.terminalViews.flatMap((view) => view.inputs).filter((input) => input.kind === 'take').length
    )
    await expect.poll(takes, { timeout: 4000 }).toBe(1)
    await page.evaluate((how) => {
      const host = window.krTestHost
      if (host === undefined) throw new Error('missing host')
      if (how === 'hidden') {
        for (const state of ['hidden', 'visible']) {
          Object.defineProperty(document, 'visibilityState', { configurable: true, value: state })
          document.dispatchEvent(new Event('visibilitychange'))
        }
        Reflect.deleteProperty(document, 'visibilityState')
      } else if (how === 'native' || how === 'stale') {
        if (host.pauseShortcut(1) !== 1) throw new Error('expected one active pause listener')
      } else if (how === 'rights') {
        const rights = host.connectionHistory().at(-1)?.rights
        if (!rights?.includes('terminal.input')) throw new Error('no input right')
        host.setRights(rights.filter((right) => right !== 'terminal.input'))
        host.setRights(rights)
      } else if (how === 'connection') {
        host.setConnected(false)
        host.setConnected(true)
      } else {
        window.dispatchEvent(new Event(how === 'focus' ? 'blur' : how))
        window.dispatchEvent(new Event(how === 'focus' ? 'focus' : 'pageshow'))
      }
    }, cause)
    await page.evaluate(() => {
      window.krTestHost?.changePromptGeneration()
      window.krTestHost?.terminalViews.at(-1)?.grantControl()
    })
    const launches = () => page.evaluate(() => window.krTestHost?.launches.length)
    if (cause === 'focus' || cause === 'stale') {
      await expect.poll(launches, { timeout: 6000 }).toBe(1)
    } else {
      const chip = page.getByTestId('launch-chips').getByRole('button', { name: 'Try Claude Code' })
      await expect.poll(() => page.evaluate(() => window.krTestHost?.terminalViews.at(-1)?.control.state)).toBe('watching')
      await expect(page.getByRole('switch', { name: 'Take control' })).not.toBeChecked()
      await expect(chip).toBeDisabled({ timeout: 6000 })
      expect(Date.now() - began).toBeLessThan(10_000)
      await page.waitForTimeout(350)
      expect(await launches()).toBe(0)
      expect(await page.evaluate(() => window.krTestHost?.submissions)).toBe(0)
      await page.screenshot({ path: screenshotPath(`interrupted-${cause}-${test.info().project.name}`) })
    }
    const submitted = await page.evaluate(() => window.krTestHost?.shortcutPresses)
    expect(submitted).toEqual(cause === 'stale' ? [1] : cause === 'focus' ? [0] : [])
    expect(await takes()).toBe(1)
  })
}

test('leaving a pending manual take keeps the next shell and the return visit independent', async ({ page, browserName }) => {
  await page.emulateMedia({ reducedMotion: 'reduce' })
  const first = await openSession(page, PHONES[0], TEXTS[0], 'lit', browserName === 'webkit' ? 'ios' : 'android')
  const second = await page.evaluate(() => {
    const host = window.krTestHost
    if (!host) throw new Error('Missing host')
    host.holdTerminalControl()
    const id = host.addShellSession()
    document.dispatchEvent(new Event('visibilitychange'))
    return id
  })
  expect(second).not.toBe('')
  expect(second).not.toBe(first)

  const toggle = page.getByRole('switch', { name: 'Take control' })
  const views = () => page.evaluate(() =>
    window.krTestHost?.terminalViews.map(({ sessionId, closed, inputs }) => ({ sessionId, closed, inputs }))
  )
  const showTerminal = async () => {
    await expect(page.getByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
    await expect(page.getByTestId('palette')).toBeVisible()
    await page.getByRole('tab', { name: 'Terminal' }).click()
    await expect(page.getByTestId('mobile-terminal-line').first()).toBeVisible()
    await expect(toggle).toBeEnabled()
    await expect(toggle).not.toBeChecked()
    await expect(toggle).not.toHaveAttribute('aria-busy', 'true')
  }
  const back = page.getByRole('button', { name: /^Back to sessions/ })
  const openRow = async (id: string) => {
    await page.locator(`.pl-row[data-session="${id}"]`).click()
    await showTerminal()
  }
  const ask = async () => {
    await toggle.click()
    await expect(toggle).toHaveAttribute('aria-busy', 'true')
    await expect(toggle).not.toBeChecked()
  }

  await showTerminal()
  await ask()
  const take = { kind: 'take', number: 1 }
  const original = { sessionId: first, closed: false, inputs: [take] }
  await expect.poll(views).toEqual([original])
  await back.click()
  const left = { ...original, closed: true }
  await expect.poll(views).toEqual([left])

  await openRow(second)
  await expect.poll(views).toEqual([left, { sessionId: second, closed: false, inputs: [] }])
  await ask()
  await expect.poll(views).toEqual([left, { sessionId: second, closed: false, inputs: [take] }])
  await page.evaluate(() => window.krTestHost?.terminalViews[1]?.grantControl())
  await expect(toggle).toBeChecked()
  await toggle.click()
  await expect(toggle).not.toBeChecked()
  const released = { sessionId: second, closed: false, inputs: [take, { kind: 'release', number: 2 }] }
  await expect.poll(views).toEqual([left, released])

  await back.click()
  const previous = [left, { ...released, closed: true }]
  await expect.poll(views).toEqual(previous)

  await openRow(first)
  await expect.poll(views).toEqual([...previous, { sessionId: first, closed: false, inputs: [] }])
  await ask()
  await expect.poll(views).toEqual([...previous, original])
  await page.evaluate(() => window.krTestHost?.terminalViews[2]?.grantControl())
  await expect(toggle).toBeChecked()
  expect(await page.evaluate(() => window.krTestHost?.shortcutPresses)).toEqual([])
  expect(await page.evaluate(() => window.krTestHost?.sessionCreates)).toEqual([])
  expect(await page.evaluate(() => window.krTestHost?.launches)).toEqual([])
  expect(await page.evaluate(() => window.krTestHost?.submissions)).toBe(0)
  await page.screenshot({ path: screenshotPath('manual-return-' + browserName) })
})

for (const action of ['cancel', 'manual', 'reopen', 'resume'] as const) {
  test('a Chat shortcut stays with its first terminal: ' + action, async ({ page, browserName }) => {
    const surface = browserName === 'webkit' ? 'ios' : 'android'
    await page.emulateMedia({ reducedMotion: action === 'cancel' ? 'no-preference' : 'reduce' })
    await openSession(page, PHONES[0], TEXTS[0], 'lit', surface)
    const start = page.getByTestId('palette').getByRole('button', { name: 'Try Claude Code' })
    await expect(start).toBeEnabled()
    await page.waitForTimeout(SETTLE_MS + 100)
    const held = await page.evaluateHandle((holdTake) => {
      const host = window.krTestHost
      if (!host) throw new Error('Missing host')
      if (holdTake) host.holdTerminalControl()
      return host.hold('launchSurface')
    }, action !== 'resume')
    const inputs = () => page.evaluate(() => window.krTestHost?.terminalViews.flatMap((view) => view.inputs))
    const reads = () => page.evaluate(() => window.krTestHost?.terminalViews.at(-1)?.launchReads ?? 0)
    const shots = async () => {
      await page.screenshot({ path: screenshotPath('first-terminal-' + action + '-' + test.info().project.name) })
    }
    const began = Date.now()
    if (action === 'resume') {
      await page.evaluate(() => window.krTestHost?.pauseShortcut())
      await expect(start).toBeDisabled()
      await expect(start).toHaveAccessibleDescription('Checking the terminal.')
      await expect.poll(() => held.evaluate((wait) => wait.count)).toBeGreaterThan(0)
      await shots()
      expect(await inputs()).toEqual([])
      await held.evaluate((wait) => wait.release())
      await expect(start).toBeEnabled()
      await page.waitForTimeout(SETTLE_MS + 100)
      await start.press('Enter')
      await expect.poll(() => page.evaluate(() => window.krTestHost?.launches.length), { timeout: 6500 }).toBe(1)
      expect(await inputs()).toEqual([{ kind: 'take', number: 1, only_if_free: true, expected_foreground: 1, shortcut: expect.any(Number), expected_contact: expect.any(String) }])
      expect(await page.evaluate(() => window.krTestHost?.shortcutPresses)).toEqual([1])
      return
    }
    await start.press('Enter')
    await expect.poll(reads).toBeGreaterThan(0)
    const toggle = page.getByRole('switch', { name: 'Take control' })
    if (action === 'reopen') {
      await page.evaluate(() => {
        const host = window.krTestHost
        host?.terminalViews[0]?.end('Closed')
        host?.replaceConnection()
      })
      await expect.poll(() => page.evaluate(() => window.krTestHost?.terminalViews.length)).toBe(2)
      await expect.poll(reads).toBeGreaterThan(0)
    } else {
      await toggle.click()
      await expect(toggle).toHaveAttribute('aria-busy', 'true')
      if (action === 'cancel') {
        await toggle.click()
        await expect(toggle).not.toHaveAttribute('aria-busy', 'true')
      } else {
        await page.evaluate(() => window.krTestHost?.terminalViews[0]?.grantControl())
        await expect(toggle).toBeChecked()
      }
    }
    const before = await reads()
    await held.evaluate((wait) => wait.release())
    await expect.poll(reads, { timeout: 6000 }).toBeGreaterThan(before + (action === 'manual' ? 1 : 0))
    await page.waitForTimeout(300)
    const take = { kind: 'take', number: 1 }
    const expected = action === 'reopen' ? [] : action === 'manual' ? [take] : [take, { kind: 'release', number: 2 }]
    expect(await inputs()).toEqual(expected)
    expect(await page.evaluate(() => window.krTestHost?.shortcutPresses)).toEqual([])
    expect(await page.evaluate(() => window.krTestHost?.launches)).toEqual([])
    expect(await page.evaluate(() => window.krTestHost?.submissions)).toBe(0)
    expect(Date.now() - began).toBeLessThan(10_000)
    await expect(toggle).toBeEnabled()
    await shots()
  })
}

test.describe('a setup offer found on return', () => {
  test.use({ hasTouch: true, reducedMotion: 'reduce', viewport: { width: 412, height: 915 } })

  for (const [phone, text] of [[PHONES[0], TEXTS[0]], [PHONES[1], TEXTS[1]]] as const) {
    test(`offers setup on return while the Codex shortcut stays in Chat, ${text.label}`, async ({ page, browserName }) => {
      const surface = browserName === 'webkit' ? 'ios' : 'android'
      await page.setViewportSize({ width: phone.width, height: phone.height })
      await withSystemTextScale(page, text.scale)
      await page.goto(`/harness.html?surface=${surface}&tab=attention`)
      const shell = await page.evaluate(() => {
        const host = window.krTestHost!
        host.reachAsPhone({ rights: ['session.view', 'terminal.input', 'host.manage'] })
        host.offerAgents(2)
        const id = host.addShellSession()
        document.dispatchEvent(new Event('visibilitychange'))
        return id
      })
      await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: /^Sessions/ }).tap()
      await page.locator(`.pl-row[data-session="${shell}"]`).tap()
      const shortcut = page.getByRole('group', { name: 'Terminal shortcuts' }).getByRole('button', { name: 'Try Codex CLI' })
      const setup = page.getByRole('group', { name: 'Agent setup' })
      const offer = setup.getByRole('button', { name: 'Set up Codex CLI' })
      await expect(setup.getByRole('button')).toHaveText(['Refresh setup'])
      await expect(shortcut).toBeEnabled()
      const original = await shortcut.evaluateHandle((button) => () => button.isConnected)

      // The seeded package already supplies the command. The host now finds the program.
      await page.evaluate(() => {
        Object.defineProperty(document, 'visibilityState', { configurable: true, value: 'hidden' })
        document.dispatchEvent(new Event('visibilitychange'))
      })
      await expect(setup).toHaveCount(0)
      await page.evaluate(() => {
        window.krTestHost!.setSetup({
          visit: 'found', host_device_id: 'studio', environment_id: 'local',
          rows: [{ plugin_id: 'kalareach/codex', label: 'Codex CLI', status: 'available',
            reference: 'offer', attempt: 'one', previous_attempt: null, earlier_unknown: false, previous: null }]
        }, { hosts_known: true, ceremony: 'none', requests: [] }, 'refused')
        Reflect.deleteProperty(document, 'visibilityState')
        document.dispatchEvent(new Event('visibilitychange'))
      })
      await expect(offer).toBeEnabled()
      await expect(setup.getByRole('button')).toHaveText(['Set up Codex CLI', 'Not now'])
      await expect(shortcut).toBeEnabled()
      await expect(shortcut).toHaveAccessibleDescription('Run in Terminal')
      expect(await original.evaluate((mounted) => mounted())).toBe(true)
      await picture(page, 'setup-return', phone, text)
      if (text.scale > 1) {
        await bringToCentre(offer)
        await picture(page, 'setup-return-reached', phone, text)
      }
      expect(await standsStill(offer)).toBe(true)
      expect(await touchAtCentre(offer)).toMatchObject({ met: NOTHING_ELSE, cutBy: '' })
      expect(await page.evaluate((id) => {
        const host = window.krTestHost!
        const { opens, leaves } = host.standings
        const read = `list:${id}:${opens[0]?.opening}`
        const calls = host.setupCalls.map((call) => call === read ? 'current' : call.split(':')[0])
        return {
          opens: opens.length, leaves: leaves.length, calls,
          reviews: host.reviewed.length, launches: host.launches.length, views: host.terminalViews.length, sends: host.submissions
        }
      }, shell)).toEqual({ opens: 1, leaves: 0, calls: ['current', 'cancel', 'current'], reviews: 0, launches: 0, views: 0, sends: 0 })
    })
  }

  test('reopening a shell offers newly installed Codex and keeps Claude Code dismissed', async ({ page, browserName }) => {
    const surface = browserName === 'webkit' ? 'ios' : 'android'
    await page.goto(`/harness.html?surface=${surface}&tab=attention`)
    const id = await page.evaluate(() => {
      const host = window.krTestHost!
      host.reachAsPhone({ rights: ['session.view', 'terminal.input', 'host.manage'] })
      host.offerAgents(0)
      const session = host.addShellSession()
      document.dispatchEvent(new Event('visibilitychange'))
      return session
    })
    const offers = (stage: 'before' | 'after') => page.evaluate((visit) => {
      const claude = { plugin_id: 'kalareach/claude-code', label: 'Claude Code' }
      const codex = { plugin_id: 'kalareach/codex', label: 'Codex CLI' }
      const agents = visit === 'before' ? [claude] : [codex, claude]
      window.krTestHost!.setSetup({
        visit, host_device_id: 'studio', environment_id: 'local',
        rows: agents.map((agent) => ({
          ...agent, status: 'available' as const,
          reference: `offer-${visit}-${agent.plugin_id}`, attempt: `${visit}-${agent.plugin_id}`,
          previous_attempt: null, earlier_unknown: false, previous: null
        }))
      }, { hosts_known: true, ceremony: 'none', requests: [] }, 'refused')
    }, stage)
    await offers('before')
    await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: /^Sessions/ }).tap()
    const row = page.locator(`.pl-row[data-session="${id}"]`)
    const setup = page.getByRole('group', { name: 'Agent setup' })
    await row.tap()
    await setup.getByRole('button', { name: 'Not now: Claude Code' }).tap()
    await expect(setup.getByRole('button')).toHaveText(['Show hidden agents'])
    await page.getByRole('button', { name: /^Back to sessions/ }).tap()
    await offers('after')
    await row.tap()
    await expect(page.getByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
    await expect(setup.getByRole('button')).toHaveText(['Set up Codex CLI', 'Not now', 'Show hidden agents'])
    await expect(setup.getByRole('button', { name: 'Set up Codex CLI' })).toBeEnabled()
    await expect(page.getByRole('group', { name: 'Terminal shortcuts' })).toHaveCount(0)
    expect(await page.evaluate(() => window.krTestHost!.setupCalls)).toEqual([
      expect.stringMatching(/^list:/), 'cancel:before', expect.stringMatching(/^list:/)
    ])
    expect(await page.evaluate(() => window.krTestHost!.launches)).toEqual([])
  })

  for (const dismiss of ['Cancel', 'backdrop'] as const) {
    test(`one tap opens the review until a separate tap on ${dismiss}`, async ({ page, browserName }) => {
      const surface = browserName === 'webkit' ? 'ios' : 'android'
      await page.goto(`/harness.html?surface=${surface}&tab=attention`)
      const id = await page.evaluate(() => {
        const host = window.krTestHost!
        host.reachAsPhone({ rights: ['session.view', 'terminal.input', 'host.manage'] })
        host.offerAgents(1)
        host.setSetup({ visit: 'empty', host_device_id: 'studio', environment_id: 'local', rows: [] },
          { hosts_known: true, ceremony: 'none', requests: [] }, 'refused')
        const session = host.addShellSession()
        document.dispatchEvent(new Event('visibilitychange'))
        return session
      })
      await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: /^Sessions/ }).tap()
      await page.locator(`.pl-row[data-session="${id}"]`).tap()
      await expect(page.getByRole('button', { name: 'Refresh setup' })).toBeVisible()
      await page.evaluate(() => {
        Object.defineProperty(document, 'visibilityState', { configurable: true, value: 'hidden' })
        document.dispatchEvent(new Event('visibilitychange'))
        window.krTestHost!.setSetup({
          visit: 'found', host_device_id: 'studio', environment_id: 'local',
          rows: [{ plugin_id: 'kalareach/codex', label: 'Codex CLI', attempt: 'fresh', status: 'available',
            reference: 'offer', previous_attempt: null, earlier_unknown: false, previous: null }]
        }, { hosts_known: true, ceremony: 'passcode', requests: [{
          reference: 'review', host_name: 'Studio', title: 'Set up Codex CLI', detail: null, value: null,
          facts: [{ label: 'Package', value: 'kalareach/codex', code: true }], notice: 'Access requested',
          statement: null, placement: null, reading: null, checkable: true, expires_at_ms: Date.now() + 60_000
        }] }, 'completed')
        Reflect.deleteProperty(document, 'visibilityState')
        document.dispatchEvent(new Event('visibilitychange'))
      })
      const offer = page.getByRole('button', { name: 'Set up Codex CLI' })
      await expect(offer).toBeEnabled()
      await bringToCentre(offer)
      await page.waitForTimeout(SETTLE_MS + 100)
      // A compatibility click can land on the new sheet after the offer leaves on pointerup.
      const clicks = await page.evaluateHandle(() => {
        const targets: string[] = []
        document.addEventListener('click', (event) => {
          const target = event.target
          if (target instanceof Element && target.closest('.sheet-layer')) targets.push(target.tagName)
        }, true)
        return targets
      })
      // The button can leave the document before touchend. Read the event after all listeners ran.
      const release = await offer.evaluateHandle((button) => {
        if (!(button instanceof HTMLButtonElement)) throw new Error('Missing setup offer')
        let finger: number | undefined
        const ends: TouchEvent[] = []
        button.addEventListener('touchstart', (event) => {
          if (event.isTrusted && event.touches.length === 1) finger = event.touches[0].identifier
        }, { once: true, passive: true })
        button.addEventListener('touchend', (event) => {
          if (event.isTrusted && event.changedTouches.length === 1 && event.changedTouches[0].identifier === finger) ends.push(event)
        }, { once: true, passive: true })
        return () => ends.map((event) => event.defaultPrevented)
      })
      await offer.tap()
      expect(await release.evaluate((read) => read())).toEqual([true])
      const review = page.getByRole('region', { name: 'Review setup on Studio' })
      await expect(review).toContainText('kalareach/codex')
      await expect(review.getByRole('button', { name: 'Confirm with your passcode' })).toBeEnabled()
      if (dismiss === 'Cancel') await page.waitForTimeout(SETTLE_MS + 100)
      expect(await clicks.jsonValue()).toEqual([])
      const effects = () => page.evaluate(() => {
        const host = window.krTestHost!
        return { calls: host.setupCalls.filter((c) => !c.startsWith('list:')), reviewed: host.reviewed, launches: host.launches }
      })
      expect(await effects()).toEqual({ calls: ['cancel:empty', 'ask:offer'], reviewed: [], launches: [] })
      if (dismiss === 'Cancel') await review.getByRole('button', { name: 'Cancel', exact: true }).tap()
      else await tapSetupBackdrop(page)
      await expect(review).toHaveCount(0)
      await expect(page.getByText('Codex CLI: Setup cancelled')).toBeVisible()
      expect(await effects()).toEqual({ calls: ['cancel:empty', 'ask:offer', 'cancel:found'], reviewed: [], launches: [] })
    })
  }
})

for (const event of ['foreground', 'background'] as const) {
  test('an Android setup review interrupted by ' + event, async ({ page }) => {
    await page.emulateMedia({ reducedMotion: event === 'foreground' ? 'no-preference' : 'reduce' })
    await page.setViewportSize({ width: 390, height: 844 })
    await page.goto('/harness.html?surface=android&tab=attention')
    const id = await page.evaluate(() => {
      const host = window.krTestHost
      if (!host) throw new Error('Missing host')
      host.reachAsPhone({ rights: ['session.view', 'terminal.input', 'host.manage'] })
      host.offerAgents(2)
      host.setSetup({
        visit: 'same', host_device_id: 'studio', environment_id: 'local',
        rows: [{ plugin_id: 'agent', attempt: 'offered', previous_attempt: null, earlier_unknown: false, previous: null,
          label: 'OpenCode', status: 'available', reference: 'offer' }]
      }, { hosts_known: true, ceremony: 'screen_lock', requests: [{
        reference: 'review', host_name: 'Studio', title: 'Set up OpenCode', detail: null, value: null,
        facts: [{ label: 'Release', value: '1.2', code: true }], notice: 'Access requested',
        placement: null, statement: null, reading: null, checkable: true, expires_at_ms: Date.now() + 60000
      }] }, 'completed')
      const session = host.addShellSession()
      document.dispatchEvent(new Event('visibilitychange'))
      return session
    })
    await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: /^Sessions/ }).click()
    await page.locator('.pl-row[data-session="' + id + '"]').click()
    const offer = page.getByRole('button', { name: 'Set up OpenCode' })
    await expect(offer).toBeEnabled()
    await page.waitForTimeout(SETTLE_MS + 100)
    await offer.click()
    const confirm = page.getByRole('button', { name: 'Confirm with your screen lock' })
    await expect(confirm).toBeEnabled()
    const held = await page.evaluateHandle((away) => {
      const host = window.krTestHost
      if (!host) throw new Error('Missing host')
      const reads = host.hold('launchSurface')
      host.pauseShortcut()
      if (away) {
        Object.defineProperty(document, 'visibilityState', { configurable: true, value: 'hidden' })
        document.dispatchEvent(new Event('visibilitychange'))
        Reflect.deleteProperty(document, 'visibilityState')
        document.dispatchEvent(new Event('visibilitychange'))
      }
      return reads
    }, event === 'background')
    const calls = () => page.evaluate(() => window.krTestHost?.setupCalls ?? [])
    await expect.poll(() => held.evaluate((read) => read.count)).toBeGreaterThan(0)
    if (event === 'foreground') {
      await expect(confirm).toBeEnabled()
      await page.waitForTimeout(SETTLE_MS + 100)
      const pending = await page.evaluateHandle(() => {
        const host = window.krTestHost
        if (!host) throw new Error('Missing host')
        return host.hold('ownerConfirmationReview')
      })
      await confirm.click()
      await expect.poll(() => pending.evaluate((review) => review.count)).toBe(1)
      await pending.evaluate((review) => {
        window.krTestHost?.pauseShortcut()
        review.release()
      })
      await expect.poll(calls).toContain('finish:offer')
      expect((await calls()).slice((await calls()).indexOf('ask:offer'))).not.toContain('cancel:same')
    } else {
      await expect(confirm).toHaveCount(0)
      await expect.poll(calls).toContain('cancel:same')
    }
    await held.evaluate((read) => read.release())
    await expect(page.getByRole('button', { name: 'Try Claude Code' })).toBeEnabled()
    expect((await calls()).filter((op) => op === 'finish:offer')).toHaveLength(event === 'foreground' ? 1 : 0)
    expect(await page.evaluate(() => window.krTestHost?.reviewed)).toEqual(event === 'foreground' ? ['review'] : [])
    expect(await page.evaluate(() => window.krTestHost?.launches)).toEqual([])
    await page.screenshot({ path: screenshotPath('owner-' + event + '-' + test.info().project.name) })
  })
}

// The backdrop accepts a separate tap as soon as the review is open, even during the fade.
async function tapSetupBackdrop(page: Page): Promise<void> {
  const point = { x: 10, y: 10 }
  const ready = await page.getByTestId('sheet-scrim').evaluate((node, { x, y }) => {
    const sheet = node.parentElement?.querySelector('.sheet[data-open="true"]')
    return !!sheet?.querySelector('.m-setup-review') && sheet.getAttribute('aria-modal') === 'true' &&
      !sheet.hasAttribute('inert') && document.elementFromPoint(x, y) === node
  }, point)
  expect(ready).toBe(true)
  await page.touchscreen.tap(point.x, point.y)
}

test('Android Back returns keyboard focus to Chat after the setup offer disappears', async ({ page, browserName }) => {
  test.setTimeout(40_000)
  await page.setViewportSize({ width: 320, height: 568 })
  await page.emulateMedia({ reducedMotion: 'reduce' })
  await withSystemTextScale(page, LARGEST)
  await page.goto('/harness.html?surface=android&tab=attention')
  await expect(page.locator('.m-shell')).toBeVisible()
  const id = await page.evaluate(() => {
    const host = window.krTestHost
    if (!host || '__TAURI_INTERNALS__' in window) throw new Error('Expected the scripted phone')
    host.reachAsPhone({ rights: ['session.view', 'terminal.input', 'host.manage'] })
    host.offerAgents(1)
    host.setSetup({
      visit: 'found', host_device_id: 'studio', environment_id: 'local',
      rows: [{ plugin_id: 'kalareach/codex', label: 'Codex CLI', attempt: 'fresh', status: 'available',
        reference: 'offer', previous_attempt: null, earlier_unknown: false, previous: null }]
    }, { hosts_known: true, ceremony: 'screen_lock', requests: [{
      reference: 'review', host_name: 'Studio', title: 'Set up Codex CLI', detail: null, value: null,
      facts: [{ label: 'Package', value: 'kalareach/codex', code: true }], notice: 'Access requested',
      statement: null, placement: null, reading: null, checkable: true, expires_at_ms: Date.now() + 60_000
    }] }, 'refused')
    const session = host.addShellSession()
    document.dispatchEvent(new Event('visibilitychange'))
    return session
  })
  await page.getByRole('navigation', { name: 'Sections' }).getByRole('button', { name: /^Sessions/ }).click()
  const row = page.locator('.pl-row[data-session="' + id + '"]')
  await row.click()
  const setup = page.getByRole('group', { name: 'Agent setup' })
  const offer = setup.getByRole('button', { name: 'Set up Codex CLI' })
  await expect(offer).toBeEnabled()
  const opening = await page.evaluate(session => window.krTestHost!.standings.tokenOf(session), id)
  if (!opening) throw new Error('Missing session opening')
  await offer.focus()
  await page.waitForTimeout(SETTLE_MS + 100)
  await page.keyboard.press('Enter')
  const review = page.getByRole('region', { name: 'Review setup on Studio' })
  await expect(page.getByTestId('sheet')).toHaveAttribute('data-presentation', 'here')
  await expect(review.getByRole('heading')).toBeFocused()
  const tab = buttonTab(browserName)
  await page.keyboard.press(tab)
  await expect(review.getByRole('button', { name: 'Confirm with your screen lock' })).toBeFocused()

  // The original button no longer exists. Let the page return focus and scroll on its own.
  const back = () => page.evaluate(() => window.krTestHost!.pressBack())
  await back()
  await expect(page.getByTestId('sheet')).toHaveCount(0)
  await expect(page.getByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
  await expect(offer).toHaveCount(0)
  await expect(setup.getByRole('status')).toHaveText('Codex CLI: Setup cancelled')
  await expect(setup).toBeFocused()
  await page.keyboard.press(tab)
  const refresh = setup.getByRole('button', { name: 'Refresh setup' })
  await expect(refresh).toBeFocused()
  await expect(refresh).toBeInViewport({ ratio: 0.99 })
  expect(await standsStill(refresh)).toBe(true)
  const hit = await touchAtCentre(refresh)
  expect(hit.cutBy).toBe('')
  expect(hit.met).toBe(NOTHING_ELSE)
  expect(await refresh.evaluate(node => node.scrollWidth - node.clientWidth)).toBeLessThanOrEqual(1)
  expect(await refresh.evaluate(node => node.getBoundingClientRect().height)).toBeGreaterThanOrEqual(TARGET.android)

  const effects = () => page.evaluate(() => {
    const host = window.krTestHost!
    return {
      opens: host.standings.opens.map(item => [item.sessionId, item.opening]),
      leaves: host.standings.leaves.map(item => [item.sessionId, item.opening]),
      setup: host.setupCalls, reviews: host.reviewed, launches: host.launches,
      inputs: host.terminalViews.flatMap(view => view.inputs), exits: host.appLeft.count
    }
  })
  const expected = {
    opens: [[id, opening]], leaves: [], setup: ['list:' + id + ':' + opening, 'ask:offer', 'cancel:found'],
    reviews: [], launches: [], inputs: [], exits: 0
  }
  expect(await effects()).toEqual(expected)
  await back()
  await expect(page.locator('.m-session')).toHaveCount(0)
  await expect(row).toBeVisible()
  await expect.poll(effects).toEqual({ ...expected, leaves: [[id, opening]] })
})
