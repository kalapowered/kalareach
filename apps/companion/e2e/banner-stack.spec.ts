/**
 * The notices above a session on the phone (KR-REQ-13.02): a notice's title and its detail read as two
 * words, a control in a notice keeps its word whole, and the stack leaves the pane to the person, on
 * the phone's two smallest screens, at the ordinary text size and at the largest.
 *
 * Every case opens the session with an action that nobody has confirmed, as a device keeps one across
 * a restart: the first notice says the connection is back, and the notice of the restart, with its
 * Dismiss control, stands in the list under it.
 */

import { env } from 'node:process'

import { expect, test, type Locator, type Page } from './page-errors'

import { RECORD_VERSION, SUBMISSIONS_KEY } from '../src/mobile/model/store'
import type { Submission } from '../src/model/receipts'
import { screenshotPath } from './evidence'
import { bringAboveKeyboard, keyboard } from './keyboard'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const SHARE = '5d0e2a40-77aa-4b2c-9d3e-000000000901'

const PHONES = [
  { label: '390 by 844', width: 390, height: 844 },
  { label: '320 by 568', width: 320, height: 568 }
] as const

interface Phone {
  readonly label: string
  readonly width: number
  readonly height: number
}

/** The text sizes of the round's cases: the ordinary one, 150 per cent and the largest. */
const SIZES = [
  ['the ordinary text size', '100%'],
  ['150 per cent text', '150%'],
  ['the largest text', '312%']
] as const

/** The words of the notice of the restart, as the phone writes them. */
const TITLE = 'Started'
const DETAIL = '1 action with no confirmed outcome. Nothing was sent again.'

/** Has the page start with an action that has no confirmed outcome, kept as a device keeps one across a restart, at the text size. */
async function seedNotices(page: Page, size: string): Promise<void> {
  const unconfirmed: Submission = {
    localId: `local:${SESSION}:1`,
    actionId: null,
    label: 'cargo test',
    text: 'cargo test',
    state: 'unknown',
    createdAtMs: 1,
    error: null
  }
  await page.addInitScript(
    ({ key, record, scale }) => {
      localStorage.setItem(key, JSON.stringify(record))
      // The document may not have its root element yet: the size goes on it the moment it does.
      const apply = (): boolean => {
        const root = document.documentElement as HTMLElement | null
        if (root === null) return false
        root.style.fontSize = scale
        return true
      }
      if (!apply()) {
        new MutationObserver((_, observer) => {
          if (apply()) observer.disconnect()
        }).observe(document, { childList: true })
      }
    },
    { key: SUBMISSIONS_KEY, record: { version: RECORD_VERSION, value: [unconfirmed] }, scale: size }
  )
}

/** Opens the session on the phone, at the text size, with the notices of an action that has no outcome. */
async function openWithNotices(page: Page, phone: Phone, size: string): Promise<void> {
  await seedNotices(page, size)
  await page.setViewportSize({ width: phone.width, height: phone.height })
  await page.goto(`/harness.html?surface=ios&session=${SESSION}`)
  await page.getByRole('tab', { name: 'Chat' }).click()
  await expect(page.locator('.ms-banners-list > .banner', { hasText: DETAIL })).toHaveCount(1)
}

/**
 * Opens the session as `openWithNotices` does, then loses contact with the host and gets it back: the phone says
 * that the connection is back only of a send that was out while contact was lost, so the notice that says so
 * stands first in the stack, whole and outside its fold, as it does after a real loss.
 */
async function openAfterContactLost(page: Page, phone: Phone, size: string): Promise<void> {
  await openWithNotices(page, phone, size)
  await page.evaluate(() => {
    window.krTestHost?.setConnected(false)
  })
  await expect(page.locator('.ms-banners-lead strong')).toHaveText('Not in contact with this host')
  await page.evaluate(() => {
    window.krTestHost?.setConnected(true)
  })
  await expect(page.locator('.ms-banners-lead strong')).toHaveText('Connected again')
}

/**
 * Opens the session on the phone with a share that the host then says has ended: the notice that says
 * the opening is over stands first in the stack's list.
 */
async function openWithEndedShare(page: Page, phone: Phone): Promise<void> {
  await page.addInitScript(
    ([session, scripted]) => {
      // The harness builds the host as the page loads, before anything asks it for a session: the host is
      // told what its opens answer the moment it is made.
      let host: unknown
      Object.defineProperty(window, 'krTestHost', {
        configurable: true,
        get: () => host,
        set: (controls: { standings: { answerOpens: (session: string, answer: object) => void } }) => {
          host = controls
          controls.standings.answerOpens(session, scripted)
        }
      })
    },
    [
      SESSION,
      {
        state: 'open',
        via: 'share',
        grant_id: SHARE,
        actions: ['session.view', 'agent.prompt', 'terminal.input'],
        includes_live_screen: true,
        history_from_ms: null,
        ends_at_ms: null
      }
    ] as const
  )
  await page.setViewportSize({ width: phone.width, height: phone.height })
  await page.goto(`/harness.html?surface=ios&session=${SESSION}`)
  await page.getByRole('tab', { name: 'Chat' }).click()
  await page.evaluate((session) => {
    window.krTestHost?.standings.say(session, { state: 'ended', reason: 'revoked' })
  }, SESSION)
  await expect(page.getByTestId('standing-banner')).toBeVisible()
}

/** The notice of the restart, in the stack's list. */
function restartNotice(page: Page): Locator {
  return page.locator('.ms-banners-list > .banner', { hasText: DETAIL })
}

/** Shows the notices of the list in full, as the control beside them does. */
async function openStack(page: Page): Promise<void> {
  await page.getByRole('button', { name: 'Details, notices' }).click()
  await expect(page.locator('.ms-banners')).toHaveAttribute('data-open', '')
}

/** Where the notice's detail starts, against its title: read from what is drawn. */
async function titleAndDetail(notice: Locator) {
  return notice.evaluate((node) => {
    const words = node.querySelector<HTMLElement>('.spacer')
    const title = words?.querySelector<HTMLElement>('strong') ?? null
    if (words === null || title === null) return null
    const walker = document.createTreeWalker(words, NodeFilter.SHOW_TEXT)
    let detail: Text | null = null
    for (let at = walker.nextNode(); at !== null; at = walker.nextNode()) {
      // The first words that are not the title's: the detail.
      if ((at.textContent ?? '').trim() !== '' && at.parentElement !== title) {
        detail = at as Text
        break
      }
    }
    if (detail === null) return null
    const first = detail.data.search(/\S/)
    const range = document.createRange()
    range.setStart(detail, first)
    range.setEnd(detail, first + 1)
    const letter = range.getBoundingClientRect()
    const head = title.getBoundingClientRect()
    return {
      drawn: words.innerText,
      gap: letter.left - head.right,
      below: letter.top - head.bottom,
      indent: letter.left - head.left
    }
  })
}

/** How a control's word is drawn: in how many lines, how wide it is against the room the control leaves it, and whether the control lies inside its notice. */
async function wordOf(control: Locator) {
  return control.evaluate((node) => {
    const range = document.createRange()
    range.selectNodeContents(node)
    const word = range.getBoundingClientRect()
    const box = node.getBoundingClientRect()
    const notice = node.closest('.banner')?.getBoundingClientRect() ?? box
    const style = getComputedStyle(node)
    const room = node.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight)
    return {
      lines: range.getClientRects().length,
      short: word.width - room,
      outside: Math.max(notice.left - box.left, box.right - notice.right)
    }
  })
}

for (const phone of PHONES) {
  // A title and its detail are two words: in the one-line form the text that a copy takes and the line
  // that is drawn hold a space between them, and the form with the title on a line of its own is as it was.
  test(`a notice's title and its detail are two words apart, in the one-line form and in the open form, on ${phone.label}`, async ({
    page
  }) => {
    await openWithNotices(page, phone, '100%')
    const notice = restartNotice(page)
    await expect(notice.locator('.spacer')).toHaveText(`${TITLE} ${DETAIL}`)
    const line = await titleAndDetail(notice)
    expect(line?.drawn, 'the line as it is drawn').toBe(`${TITLE} ${DETAIL}`)
    expect(line?.gap ?? 0, 'the room between the title and the first letter of the detail').toBeGreaterThan(1.5)
    expect(line?.below ?? 99, "the detail stands on the title's line").toBeLessThan(0)

    await openStack(page)
    const block = await titleAndDetail(notice)
    expect(block?.below ?? -99, 'the detail stands under the title').toBeGreaterThanOrEqual(-1)
    expect(Math.abs(block?.indent ?? 99), 'the detail starts where the title starts: no space is drawn before it').toBeLessThanOrEqual(1)
  })

  // The notice that says a session's opening is over is the first of the list when it stands: its title and
  // its detail are two words apart in the same way, in the text that a copy takes and in the line as drawn.
  test(`the notice of an opening that is over keeps its title and its detail two words apart, in the one-line form and in the open form, on ${phone.label}`, async ({
    page
  }) => {
    await openWithEndedShare(page, phone)
    const notice = page.getByTestId('standing-banner')
    const sentence = /^This share ended The person who shared it stopped sharing it\. What you read is still here, and nothing more can be sent\. Heard at .+\.$/
    await expect(notice.locator('.spacer')).toHaveText(sentence)
    const line = await titleAndDetail(notice)
    expect(line?.drawn, 'the line as it is drawn').toMatch(sentence)
    expect(line?.gap ?? 0, 'the room between the title and the first letter of the detail').toBeGreaterThan(1.5)
    expect(line?.below ?? 99, "the detail stands on the title's line").toBeLessThan(0)
    // Said to a screen reader as it was: the title as a sentence, then the detail.
    await expect(page.getByTestId('standing-status')).toHaveText(
      /^This share ended\. The person who shared it stopped sharing it\. What you read is still here, and nothing more can be sent\. Heard at .+\.$/
    )

    await openStack(page)
    const block = await titleAndDetail(notice)
    expect(block?.below ?? -99, 'the detail stands under the title').toBeGreaterThanOrEqual(-1)
    expect(Math.abs(block?.indent ?? 99), 'the detail starts where the title starts: no space is drawn before it').toBeLessThanOrEqual(1)
  })

  // A control keeps its word: at every text size, in the one-line form and in the open form, Dismiss is
  // drawn in one line, as wide as its word needs, inside its notice. The words beside it give way.
  for (const [sizeName, size] of SIZES) {
    for (const form of ['one-line', 'open'] as const) {
      test(`the Dismiss control keeps its word whole in one line in the ${form} form, on ${phone.label} at ${sizeName}`, async ({
        page
      }) => {
        await openWithNotices(page, phone, size)
        if (form === 'open') await openStack(page)
        const read = await wordOf(restartNotice(page).getByRole('button', { name: 'Dismiss' }))
        expect(read.lines, 'the lines its word is drawn in').toBe(1)
        expect(read.short, 'how far its word is wider than the room its box leaves').toBeLessThanOrEqual(0.5)
        expect(read.outside, 'how far its box lies outside its notice').toBeLessThanOrEqual(0.5)
      })
    }
  }
}

const SMALL = PHONES[1]
const LARGE = PHONES[0]

/** The stack, the first notice's title, and what the stack's box is, read from what is drawn. */
async function stackOf(page: Page) {
  return page.locator('.ms-banners').evaluate((node) => {
    const box = node.getBoundingClientRect()
    const title = node.querySelector<HTMLElement>('.ms-banners-lead strong')
    const head = title?.getBoundingClientRect() ?? null
    const pane = document.querySelector('.m-session')?.getBoundingClientRect()
    // How far a control that is drawn lies outside the stack's box.
    let outside = 0
    for (const control of Array.from(node.querySelectorAll('button'))) {
      const at = control.getBoundingClientRect()
      if (at.width === 0 || at.height === 0) continue
      outside = Math.max(outside, box.top - at.top, at.bottom - box.bottom)
    }
    const style = getComputedStyle(node)
    return {
      height: box.height,
      pane: pane?.height ?? 0,
      natural: node.scrollHeight,
      outside,
      above: node.hasAttribute('data-above'),
      below: node.hasAttribute('data-below'),
      // The soft edge as it is drawn: the stack's mask, which is 'none' where no edge is drawn.
      mask: style.getPropertyValue('mask-image') || style.getPropertyValue('-webkit-mask-image'),
      // The width of the scroll bar as the style says: 'none' where no bar is drawn, empty where the engine does not say.
      scrollbar: style.getPropertyValue('scrollbar-width'),
      top: node.scrollTop,
      more: node.scrollHeight - node.clientHeight,
      role: node.getAttribute('role'),
      name: node.getAttribute('aria-label'),
      tabindex: node.getAttribute('tabindex'),
      overscroll: style.overscrollBehaviorY,
      title: title?.textContent ?? null,
      // How far the first line of the title lies inside the stack's box: its top and its first line's end.
      titleStarts: head === null ? null : head.top - box.top,
      titleLineEnds: head === null || title === null ? null : head.top + parseFloat(getComputedStyle(title).lineHeight) - box.bottom
    }
  })
}

// The closed form (the first notice and the first one of the list) stands whole at rest, with no scroll
// range and every control inside the stack, wherever the session can give it the room: at the ordinary
// size on both phones always, and at 150 per cent where it fits in half of the session. Where it does
// not (a limit, named in the output under BANNER-STACK-LIMIT) the stack is half of the session and the
// first line of the first title is in view. Two more phones are read at 150 per cent so that the limit can
// be stated for them: the same line, and the same structure asserted for either result.
const OTHER_PHONES: readonly Phone[] = [
  { label: '375 by 667', width: 375, height: 667 },
  { label: '360 by 640', width: 360, height: 640 }
]
const CLOSED_FORMS = [
  ...PHONES.flatMap((phone) => SIZES.slice(0, 2).map((size) => [phone, size] as const)),
  ...OTHER_PHONES.map((phone) => [phone, SIZES[1]] as const)
]
for (const [phone, [sizeName, size]] of CLOSED_FORMS) {
  test(`the closed stack stands whole at rest on ${phone.label} at ${sizeName}`, async ({ page }) => {
    await openWithNotices(page, phone, size)
    const read = await stackOf(page)
    const whole = read.natural <= read.pane / 2 + 1
    console.log(
      `BANNER-STACK-LIMIT ${phone.label} at ${sizeName}: the closed form is ${String(read.natural)} px, half of the session is ${String(read.pane / 2)} px, ${whole ? 'whole' : 'cut'}`
    )
    if (size === '100%') expect(whole, 'the closed form fits in half of the session at the ordinary size').toBe(true)
    if (whole) {
      expect(read.more, 'the scroll range of the stack').toBeLessThanOrEqual(1)
      expect(read.outside, 'how far a control lies outside the stack').toBeLessThanOrEqual(1)
    } else {
      expect(Math.abs(read.height - read.pane / 2), "the stack's height against half of the session").toBeLessThanOrEqual(1)
      expect(read.titleLineEnds ?? 99, "where the title's first line ends against the end of the stack").toBeLessThanOrEqual(1)
    }
  })
}

// At the largest text the first notice alone passes half of the session: the stack is half of the session
// and the first line of the first title is in view at rest.
for (const phone of PHONES) {
  test(`at the largest text the stack is half of the session, with the first title line in view, on ${phone.label}`, async ({
    page
  }) => {
    await openAfterContactLost(page, phone, '312%')
    const rest = await stackOf(page)
    expect(rest.natural, 'the closed form against half of the session').toBeGreaterThan(rest.pane / 2)
    expect(Math.abs(rest.height - rest.pane / 2), "the stack's height against half of the session").toBeLessThanOrEqual(1)
    expect(rest.top, 'the stack rests at its top').toBe(0)
    expect(rest.titleLineEnds ?? 99, "where the title's first line ends against the end of the stack").toBeLessThanOrEqual(1)
  })
}

// A soft edge shows where more stands beyond the stack: at the lower edge while more stands below, at the
// upper edge while something stands above, at both in between, never at an end, and not at all while
// nothing scrolls.
test('at the largest text on 320 by 568 a soft edge shows where more stands beyond the stack, and not at an end', async ({
  page
}) => {
  await openWithNotices(page, SMALL, '312%')
  const edgesOf = async () => {
    const read = await stackOf(page)
    return `${read.above ? 'above' : 'no above'}, ${read.below ? 'below' : 'no below'}`
  }
  const rest = await stackOf(page)
  expect(rest.top, 'the stack rests at its top').toBe(0)
  expect(await edgesOf(), 'the edges at rest').toBe('no above, below')
  expect(rest.mask, 'the mask at rest').not.toBe('none')

  const stack = page.locator('.ms-banners')
  await stack.evaluate((node) => {
    node.scrollTop = (node.scrollHeight - node.clientHeight) / 2
  })
  await expect.poll(edgesOf, { message: 'the edges in the middle of the stack' }).toBe('above, below')
  expect((await stackOf(page)).mask, 'the mask in the middle').not.toBe('none')

  await stack.evaluate((node) => {
    node.scrollTop = node.scrollHeight
  })
  await expect.poll(edgesOf, { message: 'the edges at the end of the stack' }).toBe('above, no below')
  expect((await stackOf(page)).mask, 'the mask at the end, at its upper edge').not.toBe('none')
})

for (const phone of PHONES) {
  test(`no soft edge is drawn while nothing scrolls, on ${phone.label} at the ordinary text size`, async ({ page }) => {
    await openWithNotices(page, phone, '100%')
    const read = await stackOf(page)
    expect(read.more, 'the scroll range of the stack').toBeLessThanOrEqual(1)
    expect(read.above, 'a mark of more above').toBe(false)
    expect(read.below, 'a mark of more below').toBe(false)
    expect(read.mask, 'the mask').toBe('none')
  })
}

// A control that a key brings into view while only part of it shows is put clear of the soft edge: the
// edge covers neither its words nor its focus ring.
test('a key that brings Dismiss into view puts it clear of the soft edge, at the largest text on 320 by 568', async ({
  page
}) => {
  await openWithNotices(page, SMALL, '312%')
  const stack = page.locator('.ms-banners')
  await expect(stack).toHaveAttribute('role', 'region')
  // Scrolled so that only the top of Dismiss shows above the lower edge.
  await stack.evaluate((node) => {
    const control = Array.from(node.querySelectorAll('button')).find((each) => each.textContent === 'Dismiss')
    if (control === undefined) throw new Error('the stack holds no Dismiss control')
    const inside = control.getBoundingClientRect().top - node.getBoundingClientRect().top + node.scrollTop
    node.scrollTop = Math.max(0, inside - (node.clientHeight - 60))
  })
  await expect(stack).toHaveAttribute('data-below', '')
  await stack.focus()
  await page.keyboard.press('Tab')
  await expect(restartNotice(page).getByRole('button', { name: 'Dismiss' })).toBeFocused()
  // How far its box lies into the zone of an edge that is drawn: none where no edge is drawn.
  const intrusion = () =>
    page.evaluate(() => {
      const node = document.querySelector<HTMLElement>('.ms-banners')
      const control = document.activeElement
      if (node === null || control === null || control.textContent !== 'Dismiss') return 99
      const box = node.getBoundingClientRect()
      const at = control.getBoundingClientRect()
      const fade = parseFloat(node.style.getPropertyValue('--ms-fade')) || 0
      const lower = node.hasAttribute('data-below') ? at.bottom - (box.bottom - fade) : -1
      const upper = node.hasAttribute('data-above') ? box.top + fade - at.top : -1
      return Math.max(lower, upper)
    })
  await expect.poll(intrusion, { message: 'how far Dismiss lies into the zone of a soft edge' }).toBeLessThanOrEqual(1)
})

// Where forced colours or more contrast are asked for, the fade is not drawn and the system's scroll bar
// shows in its place: the cut text is not the only sign that the stack scrolls. Without either, no bar is drawn.
for (const [setting, query, media] of [
  ['forced colours', '(forced-colors: active)', { forcedColors: 'active' }],
  ['more contrast', '(prefers-contrast: more)', { contrast: 'more' }]
] as const) {
  test(`with ${setting} the stack draws no fade and shows the system's scroll bar while more stands below`, async ({
    page
  }) => {
    await openWithNotices(page, SMALL, '312%')
    const plain = await stackOf(page)
    expect(plain.below, 'more stands below').toBe(true)
    expect(plain.mask, 'the mask without the setting').not.toBe('none')
    // An engine that does not say the width says nothing here; the one that does draws no bar.
    if (plain.scrollbar !== '') expect(plain.scrollbar, 'the width of the scroll bar without the setting').toBe('none')

    await page.emulateMedia(media)
    expect(await page.evaluate((asked) => window.matchMedia(asked).matches, query), `the window asks for ${setting}`).toBe(true)
    await expect.poll(async () => (await stackOf(page)).mask, { message: `the mask with ${setting}` }).toBe('none')
    const asked = await stackOf(page)
    expect(asked.below, 'more stands below').toBe(true)
    expect(asked.more, 'the text that the stack holds beyond its box').toBeGreaterThan(1)
    expect(asked.scrollbar, `the width of the scroll bar with ${setting}`).not.toBe('none')
  })
}

// At the largest text on the smallest phone the first notice fills the pane unless the stack is bound:
// the stack keeps to half of the pane, its text scrolls to the end under a finger and a control at
// the end takes a tap, and the composer's field is reached and takes a tap.
test('at the largest text on 320 by 568 the stack keeps to half of the pane, scrolls to its end, and leaves the composer to the person', async ({
  page
}) => {
  await openWithNotices(page, SMALL, '312%')
  const rest = await stackOf(page)
  expect(rest.height, 'the height of the stack').toBeGreaterThan(0)
  expect(rest.height, "the stack's height against half of the pane").toBeLessThanOrEqual(rest.pane / 2 + 1)
  expect(rest.more, 'the text that the stack holds beyond its box').toBeGreaterThan(1)
  expect(rest.overscroll, 'a scroll that reaches its end stays in the stack').toBe('contain')

  // The composer: its field is reached by the page's own scroll, lies inside the window, is what a hit test
  // at its middle finds, and takes a tap.
  const field = page.getByLabel('Message this session')
  await field.scrollIntoViewIfNeeded()
  const reached = await field.evaluate((node) => {
    const box = node.getBoundingClientRect()
    const hit = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2)
    return { top: box.top, bottom: box.bottom, window: innerHeight, found: hit === node }
  })
  expect(reached.top, 'the top of the field against the window').toBeGreaterThanOrEqual(0)
  expect(reached.bottom, 'the end of the field against the window').toBeLessThanOrEqual(reached.window)
  expect(reached.found, 'a hit test at the middle of the field finds it').toBe(true)
  await field.click()
  await expect(field).toBeFocused()

  // The stack's text, by a finger's own scroll (a wheel turn over the stack), to its end.
  const stack = page.locator('.ms-banners')
  await stack.scrollIntoViewIfNeeded()
  const box = await stack.boundingBox()
  expect(box, 'the stack is drawn').not.toBeNull()
  await page.mouse.move((box?.x ?? 0) + (box?.width ?? 0) / 2, (box?.y ?? 0) + (box?.height ?? 0) / 2)
  await page.mouse.wheel(0, 5000)
  await expect
    .poll(() => stack.evaluate((node) => node.scrollHeight - node.clientHeight - node.scrollTop), {
      message: 'the text left under the stack after a scroll to its end'
    })
    .toBeLessThanOrEqual(1)
  // At the end the control of the last notice takes a tap: it is in the stack's box, and pressing it
  // does what it says.
  await restartNotice(page).getByRole('button', { name: 'Dismiss' }).click()
  await expect(restartNotice(page)).toHaveCount(0)
})

// The state of the fault itself: at the largest text on the smallest phone an open notice must not fill
// the pane. The open form keeps the stack's bound, scrolls inside it, and what lies beyond the edge (the
// control of the last notice and the toggle) is reached by the wheel.
test('at the largest text on 320 by 568 the open stack keeps to half of the pane, scrolls, and its controls are reached by the wheel', async ({
  page
}) => {
  await openWithNotices(page, SMALL, '312%')
  await openStack(page)
  const open = await stackOf(page)
  expect(open.height, 'the height of the open stack').toBeGreaterThan(0)
  expect(open.height, "the open stack's height against half of the pane").toBeLessThanOrEqual(open.pane / 2 + 1)
  expect(open.more, 'the text that the open stack holds beyond its box').toBeGreaterThan(1)

  const stack = page.locator('.ms-banners')
  await stack.scrollIntoViewIfNeeded()
  const box = await stack.boundingBox()
  expect(box, 'the stack is drawn').not.toBeNull()
  await page.mouse.move((box?.x ?? 0) + (box?.width ?? 0) / 2, (box?.y ?? 0) + (box?.height ?? 0) / 2)
  await page.mouse.wheel(0, 5000)
  await expect
    .poll(() => stack.evaluate((node) => node.scrollHeight - node.clientHeight - node.scrollTop), {
      message: 'the text left under the open stack after a scroll to its end'
    })
    .toBeLessThanOrEqual(1)
  // At the end the last notice's control and the toggle both lie inside the stack's box.
  const reached = await stack.evaluate((node) => {
    const box = node.getBoundingClientRect()
    return Array.from(node.querySelectorAll('button')).map((control) => {
      const at = control.getBoundingClientRect()
      return { name: control.textContent ?? '', inside: at.top >= box.top - 1 && at.bottom <= box.bottom + 1 }
    })
  })
  expect(reached.map((control) => control.name).sort(), 'the controls of the open stack').toEqual(['Dismiss', 'Less'])
  expect(
    reached.filter((control) => !control.inside).map((control) => control.name),
    'the controls that lie outside the open stack at its end'
  ).toEqual([])
})

// With the keyboard up at the largest text and the stack open, the stack takes nothing of the session's own
// controls: the control that shows the conversation lies clear of the stack's box, is what a hit test at
// its centre finds once the page is scrolled to it above the keyboard, and takes a tap.
for (const surface of ['ios', 'android'] as const) {
  test(`the open stack leaves the control that shows the conversation to a finger, with the keyboard up at the largest text on ${surface}`, async ({
    page
  }) => {
    await seedNotices(page, '312%')
    await page.setViewportSize({ width: 320, height: 720 })
    await page.goto(`/harness.html?surface=${surface}&session=${SESSION}`)
    await page.getByRole('tab', { name: 'Terminal' }).click()
    await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
    await expect(restartNotice(page)).toHaveCount(1)
    await page.locator('.ms-banners-toggle').click()
    await expect(page.locator('.ms-banners')).toHaveAttribute('data-open', '')
    await expect(restartNotice(page)).toBeVisible()

    // A keyboard stands only for a text field: here the program's own, once the person has taken control.
    await page.getByRole('switch', { name: 'Take control' }).click()
    await expect(page.getByRole('switch', { name: 'Take control', checked: true })).toBeVisible()
    await expect
      .poll(() => page.evaluate(() => window.krTestHost?.terminalViews.at(-1)?.control.state))
      .toBe('controlling')
    await page.getByLabel('Type to the program').focus()
    await keyboard(page, 260)

    // The control that shows the conversation is the Chat tab of the view switch: the tab by its role, since the link
    // to a send that is held names the conversation too, and a name alone would match both.
    const control = page.getByRole('tab', { name: 'Chat' })
    const seen = await bringAboveKeyboard(control, 260)
    expect(seen.centre, 'the control lies above the keyboard').toBeLessThan(720 - 260)
    expect(seen.lacking, `what of the control a person does not see: ${JSON.stringify(seen)}`).toBeLessThanOrEqual(1)
    expect(seen.found, `what a hit test at its centre finds: ${JSON.stringify(seen)}`).toBe(true)
    const apart = await page.evaluate(() => {
      const stack = document.querySelector('.ms-banners')?.getBoundingClientRect()
      const back = Array.from(document.querySelectorAll('[role="tab"]'))
        .find((tab) => (tab.textContent ?? '').trim() === 'Chat')
        ?.getBoundingClientRect()
      if (stack === undefined || back === undefined) return null
      // How far the control's box reaches into the stack's box: nothing, where the stack stands over none of it.
      const down = Math.min(stack.bottom, back.bottom) - Math.max(stack.top, back.top)
      const across = Math.min(stack.right, back.right) - Math.max(stack.left, back.left)
      return Math.max(0, Math.min(down, across))
    })
    expect(apart, "how far the control's box reaches into the stack's box").toBeLessThanOrEqual(0.5)
    await control.click()
    await expect(page.getByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
  })
}

// At the ordinary text size on the larger phone the notices are shorter than the bound: the open form
// is as tall as its words, and the stack neither scrolls nor takes the focus.
test('at the ordinary text size on 390 by 844 the open stack is as tall as its words', async ({ page }) => {
  await openWithNotices(page, LARGE, '100%')
  await openStack(page)
  const open = await stackOf(page)
  expect(open.more, 'the text that the stack holds beyond its box').toBeLessThanOrEqual(1)
  expect(open.height, "the stack's height against a third of the pane").toBeLessThan(open.pane / 3)
  expect(open.role, 'the stack is no region of its own').toBeNull()
  expect(open.tabindex, 'the stack takes no focus').toBeNull()
})

// A box that scrolls has a name and takes the focus while it scrolls, and says its notices once.
test('the stack that scrolls has a name and takes the focus, and says its notices once', async ({ page }) => {
  await openWithNotices(page, SMALL, '312%')
  const scrolling = await stackOf(page)
  expect(scrolling.more, 'the text that the stack holds beyond its box').toBeGreaterThan(1)
  expect(scrolling.role).toBe('region')
  expect(scrolling.name).toBe('Notices')
  const region = page.getByRole('region', { name: 'Notices' })
  await region.focus()
  await expect(region).toBeFocused()
  const said = await page.locator('.ms-banners [data-announcements] p').allTextContents()
  await expect(page.locator('.ms-banners [data-announcements]'), 'the one live region').toHaveCount(1)
  expect(new Set(said).size, 'each notice said once').toBe(said.length)
})

// The stack rests at its top, so the first notice's title is in view; after a scroll, a notice that comes
// or changes puts the title back in view.
test("the first notice's title is in view at rest, and a changed notice puts it back after a scroll", async ({ page }) => {
  await openAfterContactLost(page, SMALL, '312%')
  const rest = await stackOf(page)
  expect(rest.title).toBe('Connected again')
  expect(rest.top, 'the stack rests at its top').toBe(0)
  expect(rest.titleStarts ?? -99, 'where the title starts in the stack').toBeGreaterThanOrEqual(-1)
  expect(rest.titleLineEnds ?? 99, "where the title's first line ends against the end of the stack").toBeLessThanOrEqual(1)

  await page.locator('.ms-banners').evaluate((node) => {
    node.scrollTop = node.scrollHeight
  })
  expect((await stackOf(page)).top, 'the stack after a scroll').toBeGreaterThan(0)
  await page.evaluate(() => {
    window.krTestHost?.setConnected(false)
  })
  await expect.poll(async () => (await stackOf(page)).title, { message: 'the first notice after contact is lost' }).toBe(
    'Not in contact with this host'
  )
  await expect.poll(async () => (await stackOf(page)).top, { message: 'where the stack stands after the change' }).toBe(0)
  const changed = await stackOf(page)
  expect(changed.titleStarts ?? -99, 'where the new title starts in the stack').toBeGreaterThanOrEqual(-1)
  expect(changed.titleLineEnds ?? 99, "where the new title's first line ends against the end of the stack").toBeLessThanOrEqual(1)
})

/**
 * Keeps a picture of the page in the evidence folder. Where `KR_BANNER_PICTURES` is 1 it prints the
 * picture into the run's output too, as a `PNG-BEGIN` line, the picture in base64 text, and a `PNG-END`
 * line, so that a run on another machine hands the pictures back in its log.
 */
async function picture(page: Page, name: string): Promise<void> {
  const file = `banner-stack-${name}-${test.info().project.name}`
  await page.evaluate(() => Promise.all(document.getAnimations().map((each) => each.finished.catch(() => undefined))))
  const png: unknown = await page.screenshot({ path: screenshotPath(file) })
  if (!(png instanceof Uint8Array)) throw new Error('the screenshot is not a picture')
  if (env.KR_BANNER_PICTURES !== '1') return
  let binary = ''
  for (let at = 0; at < png.length; at += 0x8000) binary += String.fromCharCode(...png.subarray(at, at + 0x8000))
  const text = btoa(binary)
  const lines: string[] = []
  for (let at = 0; at < text.length; at += 120) lines.push(text.slice(at, at + 120))
  console.log([`PNG-BEGIN ${file}.png`, ...lines, 'PNG-END'].join('\n'))
}

// The closed form and the open form of the stack on the smallest phone at the ordinary size, at 150 per
// cent and at the largest text, and at the largest text the stack scrolled to its end.
for (const [sizeName, size] of SIZES) {
  test(`pictures of the stack's closed and open forms on 320 by 568 at ${sizeName}`, async ({ page }) => {
    const key = `320x568-${size.replace('%', '')}`
    await openWithNotices(page, SMALL, size)
    await picture(page, `${key}-closed`)
    if (size === '312%') {
      await page.locator('.ms-banners').evaluate((node) => {
        node.scrollTop = node.scrollHeight
      })
      await expect.poll(async () => (await stackOf(page)).below, { message: 'the mark of more below at the end' }).toBe(false)
      await picture(page, `${key}-end`)
      await page.locator('.ms-banners').evaluate((node) => {
        node.scrollTop = 0
      })
    }
    await openStack(page)
    await picture(page, `${key}-open`)
  })
}

// A banner on the desktop reads as it did: the title on a line of its own and the detail under it, flush
// with it, in a window narrow enough for the detail to take two lines.
test('pictures of a desktop banner: the title on a line of its own and the detail under it', async ({ page }) => {
  await seedNotices(page, '100%')
  await page.setViewportSize({ width: 760, height: 720 })
  await page.goto('/harness.html')
  await page.waitForSelector('.app-shell')
  await page.getByRole('button', { name: 'Sessions' }).click()
  await page.getByTestId('session-row-1').click()
  await page.getByTestId('conversation').waitFor()
  await page.evaluate(() => {
    window.krTestHost?.setConnected(false)
  })
  const banner = page.locator('.banner', { hasText: 'Not in contact with this host' }).first()
  await expect(banner).toBeVisible()
  const read = await titleAndDetail(banner)
  expect(read?.below ?? -99, 'the detail stands under the title').toBeGreaterThanOrEqual(-1)
  expect(Math.abs(read?.indent ?? 99), 'the detail starts where the title starts').toBeLessThanOrEqual(1)
  await picture(page, 'desktop-banner')
})
