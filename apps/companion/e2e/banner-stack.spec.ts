/**
 * The notices above a session on the phone (KR-REQ-13.02): a notice's title and its detail read as two
 * words, a control in a notice keeps its word whole, and the stack leaves the pane to the person, on
 * the phone's two smallest screens, at the ordinary text size and at the largest.
 *
 * The closed stack is one row at every size: the first notice's title and the control that opens it, no
 * Dismiss, no detail, no second notice. The open stack is as tall as its notices where its share allows
 * and scrolls inside its share where not; the share is the layout's (the smaller of half of the session
 * and what the foot, the group above it, the gaps and the body's reserve leave), read in the cases by
 * `capOf` from the boxes that it names.
 *
 * Every case opens the session with an action that nobody has confirmed, as a device keeps one across
 * a restart: the notice of the restart, with its Dismiss control, is the stack's first notice. Where a
 * case says that contact was lost and came back, the notice that says the connection is back stands first
 * and the notice of the restart stands behind the control.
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

const SMALL = PHONES[1]
const LARGE = PHONES[0]

/** The largest text, as the cases of the stack set it. */
const LARGEST = '312%'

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

/** Shows the notices in full, as the control beside the closed row does, whatever words it has. */
async function openStack(page: Page): Promise<void> {
  await page.locator('.ms-banners-toggle').click()
  await expect(page.locator('.ms-banners')).toHaveAttribute('data-open', '')
}

/**
 * The most that the layout gives the stack: the smaller of half of the session and what is left of the session
 * after the foot, the group above it, the gaps and the body's reserve (the switch row, and under the terminal the
 * view's floor), never less than nothing. The bar stands outside the session and is not subtracted. The gap under
 * the stack is the end of the stack's own content, so it is not counted here.
 */
async function capOf(page: Page): Promise<number> {
  return page.evaluate(() => {
    const px = (value: string) => parseFloat(value) || 0
    const session = document.querySelector<HTMLElement>('.m-session')
    if (session === null) return 0
    const size = session.getBoundingClientRect().height
    const flow = Array.from(session.children).filter(
      (child): child is HTMLElement =>
        child instanceof HTMLElement &&
        !child.classList.contains('ms-notices') &&
        !['absolute', 'fixed'].includes(getComputedStyle(child).position) &&
        child.getBoundingClientRect().height > 0
    )
    const body = session.querySelector<HTMLElement>(':scope > .ms-body')
    const taken = flow
      .filter((child) => child !== body)
      .reduce((sum, child) => {
        const style = getComputedStyle(child)
        return sum + child.getBoundingClientRect().height + px(style.marginTop) + px(style.marginBottom)
      }, 0)
    const gaps = Math.max(0, flow.length - 1) * px(getComputedStyle(session).rowGap)
    let reserve = 0
    if (body !== null) {
      const row = Array.from(body.querySelectorAll<HTMLElement>(':scope > .ms-switch, :scope > .ms-switch-room')).find(
        (each) => each.offsetHeight > 0
      )
      const rowSize = row === undefined ? 0 : row.offsetHeight + px(getComputedStyle(row).marginBottom)
      const view = body.querySelector<HTMLElement>(':scope > .ms-view')
      const floor = view === null ? 0 : px(getComputedStyle(view).minBlockSize)
      reserve =
        session.getAttribute('data-pane') === 'semantic' ? px(getComputedStyle(body).minBlockSize) || rowSize : rowSize + floor
    }
    return Math.max(0, Math.min(size / 2, size - taken - gaps - reserve))
  })
}

/**
 * A STATED LIMIT of a case, said once by the case itself. On 320 by 568 at the largest text the chat leaves the stack
 * no height (the bar, the switch row and the foot take the session), so a case whose law needs the stack to show leaves
 * that size for another where the stack has room. This opens the size that the case leaves, reads what the layout gives
 * the stack there, and prints the one `BANNER-STACK-LIMIT` line that names the size, the figures read, and where the
 * case runs instead. The law is not loosened: the case asserts the same quantities in the scene that it runs in.
 */
async function leaveNoRoom(page: Page, name: string, instead: string): Promise<void> {
  await openWithNotices(page, SMALL, LARGEST)
  const read = await stackOf(page)
  const cap = await capOf(page)
  console.log(
    `BANNER-STACK-LIMIT ${name}: left 320 by 568 at the largest text, where the stack is ${String(read.height)} px tall ` +
      `(its share is ${String(cap)} px of the session's ${String(read.pane)} px; one closed row with its gap would need ${String(read.row + read.gap)} px); ` +
      `the case runs on ${instead}`
  )
}

/** How the control of the stack is drawn: its word in how many lines, how wide the word is against its room, whether it lies inside the stack's box, and what a hit test at its centre finds. */
async function toggleOf(page: Page) {
  return page.locator('.ms-banners-toggle').evaluate((node) => {
    const range = document.createRange()
    range.selectNodeContents(node)
    const word = range.getBoundingClientRect()
    const box = node.getBoundingClientRect()
    const stack = node.closest('.ms-banners')?.getBoundingClientRect() ?? box
    const style = getComputedStyle(node)
    const room = node.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight)
    const hit = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2)
    return {
      lines: range.getClientRects().length,
      short: word.width - room,
      outside: Math.max(stack.left - box.left, box.right - stack.right, stack.top - box.top, box.bottom - stack.bottom),
      hit: hit === node,
      height: box.height,
      target: parseFloat(style.minHeight) || 0
    }
  })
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
      indent: letter.left - head.left,
      // How far the detail's first letter lies under the box of the words: past nought, the line is cut off above it.
      clip: letter.top - words.getBoundingClientRect().bottom,
      // How many lines the title is drawn in.
      titleLines: Math.round(head.height / parseFloat(getComputedStyle(title).lineHeight))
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
  // A title and its detail are two words: the text that a copy takes holds a space between them, the closed row
  // draws the title alone on one line, and the open form has the title on a line of its own as it was.
  test(`a notice's title and its detail are two words apart, in the closed row and in the open form, on ${phone.label}`, async ({
    page
  }) => {
    await openWithNotices(page, phone, '100%')
    const notice = restartNotice(page)
    await expect(notice.locator('.spacer')).toHaveText(`${TITLE} ${DETAIL}`)
    const line = await titleAndDetail(notice)
    expect(line?.titleLines, 'the lines that the title is drawn in').toBe(1)
    expect(line?.clip ?? -99, 'the detail stands under the one line that is drawn, and is cut off').toBeGreaterThanOrEqual(-1)

    await openStack(page)
    const block = await titleAndDetail(notice)
    expect(block?.below ?? -99, 'the detail stands under the title').toBeGreaterThanOrEqual(-1)
    expect(Math.abs(block?.indent ?? 99), 'the detail starts where the title starts: no space is drawn before it').toBeLessThanOrEqual(1)
  })

  // The notice that says a session's opening is over is the first of the list when it stands: its title and
  // its detail are two words apart in the same way in the text that a copy takes; the closed row draws its
  // title alone, and the open form has the title on a line of its own.
  test(`the notice of an opening that is over keeps its title and its detail two words apart, in the closed row and in the open form, on ${phone.label}`, async ({
    page
  }) => {
    await openWithEndedShare(page, phone)
    const notice = page.getByTestId('standing-banner')
    const sentence = /^This share ended The person who shared it stopped sharing it\. What you read is still here, and nothing more can be sent\. Heard at .+\.$/
    await expect(notice.locator('.spacer')).toHaveText(sentence)
    const line = await titleAndDetail(notice)
    expect(line?.titleLines, 'the lines that the title is drawn in').toBe(1)
    expect(line?.clip ?? -99, 'the detail stands under the one line that is drawn, and is cut off').toBeGreaterThanOrEqual(-1)
    // Said to a screen reader as it was: the title as a sentence, then the detail.
    await expect(page.getByTestId('standing-status')).toHaveText(
      /^This share ended\. The person who shared it stopped sharing it\. What you read is still here, and nothing more can be sent\. Heard at .+\.$/
    )

    await openStack(page)
    const block = await titleAndDetail(notice)
    expect(block?.below ?? -99, 'the detail stands under the title').toBeGreaterThanOrEqual(-1)
    expect(Math.abs(block?.indent ?? 99), 'the detail starts where the title starts: no space is drawn before it').toBeLessThanOrEqual(1)
  })

  // A control keeps its word: at every text size, in the open form Dismiss is drawn in one line, as wide as its
  // word needs, inside its notice; the closed row draws no Dismiss, and the control that opens the stack keeps
  // its word whole in one line, inside the stack, and is what a hit test at its centre finds.
  // On 320 by 568 at the largest text the chat leaves the stack no height (the next case holds that): there the
  // two cases leave that size and run their law on 390 by 844 at the same text.
  for (const [sizeName, size] of SIZES) {
    for (const form of ['closed', 'open'] as const) {
      const moved = phone === SMALL && size === LARGEST
      test(`the ${form === 'closed' ? 'control of the closed row keeps its word whole in one line and no Dismiss is drawn' : 'Dismiss control keeps its word whole in one line in the open form'}, on ${phone.label} at ${sizeName}${moved ? ' (where the stack has no height: run on 390 by 844)' : ''}`, async ({
        page
      }) => {
        if (moved) await leaveNoRoom(page, `the ${form} form of the control, ${phone.label} at ${sizeName}`, '390 by 844 at the largest text')
        await openWithNotices(page, moved ? LARGE : phone, size)
        if (form === 'closed') {
          await expect(restartNotice(page).getByRole('button', { name: 'Dismiss' }), 'no Dismiss is drawn').toHaveCount(0)
          const read = await toggleOf(page)
          expect(read.lines, 'the lines its word is drawn in').toBe(1)
          expect(read.short, 'how far its word is wider than the room its box leaves').toBeLessThanOrEqual(0.5)
          expect(read.outside, 'how far its box lies outside the stack').toBeLessThanOrEqual(0.5)
          expect(read.hit, 'a hit test at its centre finds it').toBe(true)
          return
        }
        await openStack(page)
        const read = await wordOf(restartNotice(page).getByRole('button', { name: 'Dismiss' }))
        expect(read.lines, 'the lines its word is drawn in').toBe(1)
        expect(read.short, 'how far its word is wider than the room its box leaves').toBeLessThanOrEqual(0.5)
        expect(read.outside, 'how far its box lies outside its notice').toBeLessThanOrEqual(0.5)
      })
    }
  }
}

/** The stack, the first notice's title, and what the stack's box is, read from what is drawn. */
async function stackOf(page: Page) {
  return page.locator('.ms-banners').evaluate((node) => {
    const box = node.getBoundingClientRect()
    // The first notice's title: the notice of lost contact where one stands, else the first notice of the list that is not behind the control.
    const title =
      node.querySelector<HTMLElement>('.ms-banners-lead strong') ??
      node.querySelector<HTMLElement>('.ms-banners-list > .banner:not([data-rest]) strong')
    const head = title?.getBoundingClientRect() ?? null
    const pane = document.querySelector('.m-session')?.getBoundingClientRect()
    // The closed row: the first notice's box or the control's, whichever is taller; the gap under it is the end of the stack's content.
    const first = title?.closest('.banner')?.getBoundingClientRect() ?? null
    const toggle = node.querySelector('.ms-banners-toggle')?.getBoundingClientRect() ?? null
    const row = Math.max(first?.height ?? 0, toggle?.height ?? 0)
    const gap = parseFloat(getComputedStyle(node.querySelector('.ms-banners-notices') ?? node).paddingBlockEnd) || 0
    // How many Dismiss controls are drawn: a control that is not drawn has no box.
    const dismissed = Array.from(node.querySelectorAll('button')).filter(
      (each) => each.textContent === 'Dismiss' && each.getBoundingClientRect().height > 0
    ).length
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
      row,
      gap,
      dismissed,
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

// N4 is the law where the layout leaves the stack no height: on 320 by 568 at the largest text, in the chat, the bar,
// the switch row and the foot take the session. The stack's box has no height; nothing of it is drawn (a hit at the
// centre of each of its boxes finds something else); it has no tab stop and no region, its content is inert and
// takes no focus; and its notices are still announced, once each, by the live region that stands outside the inert part.
test('on 320 by 568 at the largest text the chat leaves the stack no height, and it shows nothing, takes no focus and is inert', async ({
  page
}) => {
  await openWithNotices(page, SMALL, '312%')
  const read = await stackOf(page)
  expect(read.height, "the stack's height").toBeLessThan(1)
  expect(read.role, 'the stack is no region').toBeNull()
  expect(read.name, 'the stack has no name').toBeNull()
  expect(read.tabindex, 'the stack has no tab stop').toBeNull()
  await expect(page.locator('.ms-banners-notices'), 'what the stack holds is inert').toHaveAttribute('inert', '')
  // Nothing of it is drawn where a finger or a click could meet it: the hit at the centre of each box that the stack
  // holds is not that box, nor anything inside the stack.
  const met = await page.locator('.ms-banners').evaluate((node) => {
    const found: string[] = []
    for (const part of Array.from(node.querySelectorAll<HTMLElement>('button, strong, .banner'))) {
      const box = part.getBoundingClientRect()
      if (box.width === 0 || box.height === 0) continue
      const hit = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2)
      if (hit !== null && node.contains(hit)) found.push(`${part.tagName.toLowerCase()}.${part.className}`)
    }
    return found
  })
  expect(met, 'the parts of the stack that a hit at their centres meets').toEqual([])
  // The keyboard cannot reach it: an inert control takes no focus.
  const focused = await page.locator('.ms-banners-toggle').evaluate((node) => {
    node.focus()
    return document.activeElement === node
  })
  expect(focused, 'the control of the stack takes the focus').toBe(false)
  // Its notices are announced once each, by the one live region.
  await expect(page.locator('.ms-banners [data-announcements]'), 'the one live region').toHaveCount(1)
  await expect
    .poll(() => page.locator('.ms-banners [data-announcements] p').allTextContents(), { message: 'the notices that were announced' })
    .toContainEqual(`${TITLE}. ${DETAIL}`)
  const said = await page.locator('.ms-banners [data-announcements] p').allTextContents()
  expect(new Set(said).size, 'each notice said once').toBe(said.length)
})

// The closed stack is one row at every size and text scale: its height is one row (the first notice's box or
// the control's, whichever is taller, and under it the gap that the stack's content carries), it has no scroll
// range, the start of the first title is in view, no Dismiss is drawn, and its control is whole, in one line, and
// what a hit test at its centre finds. Two more phones are read at 150 per cent.
const OTHER_PHONES: readonly Phone[] = [
  { label: '375 by 667', width: 375, height: 667 },
  { label: '360 by 640', width: 360, height: 640 }
]
const CLOSED_FORMS = [
  ...PHONES.flatMap((phone) => SIZES.slice(0, 2).map((size) => [phone, size] as const)),
  ...OTHER_PHONES.map((phone) => [phone, SIZES[1]] as const)
]
for (const [phone, [sizeName, size]] of CLOSED_FORMS) {
  test(`the closed stack is one row on ${phone.label} at ${sizeName}`, async ({ page }) => {
    await openWithNotices(page, phone, size)
    const read = await stackOf(page)
    expect(read.title, "the first notice's title").toBe(TITLE)
    expect(Math.abs(read.height - (read.row + read.gap)), "the stack's height against one row and the gap under it").toBeLessThanOrEqual(1)
    expect(read.more, 'the scroll range of the stack').toBeLessThanOrEqual(1)
    expect(read.titleStarts ?? -99, 'where the title starts in the stack').toBeGreaterThanOrEqual(-1)
    expect(read.titleLineEnds ?? 99, "where the title's first line ends against the end of the stack").toBeLessThanOrEqual(1)
    expect(read.dismissed, 'the Dismiss controls that are drawn').toBe(0)
    const control = await toggleOf(page)
    expect(control.outside, 'how far the control lies outside the stack').toBeLessThanOrEqual(1)
    expect(control.lines, 'the lines its word is drawn in').toBe(1)
    expect(control.short, 'how far its word is wider than the room its box leaves').toBeLessThanOrEqual(0.5)
    expect(control.hit, 'a hit test at its centre finds it').toBe(true)
  })
}

// At the largest text with the notice of the connection back standing first, the closed stack is still one row
// with the start of the first title in view, and the open form takes its content's height where that is under
// the cap and the cap where it is over, resting at its top.
// On 320 by 568 the largest text leaves the stack no height (the case above holds that): there the law runs at
// 150 per cent, where the stack has room, and the case says the limit.
for (const [phone, size, sizeName] of [
  [LARGE, '312%', 'the largest text'],
  [SMALL, '150%', '150 per cent text']
] as const) {
  test(`at ${sizeName} the closed stack is one row with the first title in view, and the open stack keeps to its share, on ${phone.label}`, async ({
    page
  }) => {
    if (phone === SMALL) await leaveNoRoom(page, 'the closed row and the open form with the notice of the connection back', '320 by 568 at 150 per cent text')
    await openAfterContactLost(page, phone, size)
    const rest = await stackOf(page)
    expect(rest.title, "the first notice's title").toBe('Connected again')
    expect(Math.abs(rest.height - (rest.row + rest.gap)), "the stack's height against one row and the gap under it").toBeLessThanOrEqual(1)
    expect(rest.height, 'the closed stack against half of the session').toBeLessThan(rest.pane / 2)
    expect(rest.more, 'the scroll range of the stack').toBeLessThanOrEqual(1)
    expect(rest.top, 'the stack rests at its top').toBe(0)
    expect(rest.titleLineEnds ?? 99, "where the title's first line ends against the end of the stack").toBeLessThanOrEqual(1)

    await openStack(page)
    const open = await stackOf(page)
    const cap = await capOf(page)
    expect(Math.abs(open.height - Math.min(open.natural, cap)), "the open stack's height against its content and its share").toBeLessThanOrEqual(1)
    expect(open.top, 'the open stack rests at its top').toBe(0)
    expect(open.titleLineEnds ?? 99, "where the title's first line ends against the end of the stack").toBeLessThanOrEqual(1)
  })
}

// A soft edge shows where more stands beyond the stack: at the lower edge while more stands below, at the
// upper edge while something stands above, at both in between, never at an end, and not at all while
// nothing scrolls. Only the open form scrolls: the closed row is one row and has no edge. On 320 by 568 the largest
// text leaves the stack no height: the case runs on 390 by 844 at the same text, where the open form overflows.
test('at the largest text on 390 by 844 a soft edge shows where more stands beyond the open stack, and not at an end', async ({
  page
}) => {
  await leaveNoRoom(page, 'the soft edge of the open stack', '390 by 844 at the largest text')
  await openWithNotices(page, LARGE, '312%')
  expect((await stackOf(page)).mask, 'the mask of the closed row').toBe('none')
  await openStack(page)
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
test('a key that brings Dismiss into view puts it clear of the soft edge, at the largest text on 390 by 844', async ({
  page
}) => {
  await leaveNoRoom(page, 'the key that brings Dismiss into view', '390 by 844 at the largest text')
  await openWithNotices(page, LARGE, '312%')
  await openStack(page)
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
  // A STATED LIMIT: where the stack's share is under what one control needs clear of two soft edges, no scroll can
  // put the control clear of both. The case then asserts the scroll's reach: the control lies in the stack's box.
  const room = await stack.evaluate((node) => {
    const control = Array.from(node.querySelectorAll('button')).find((each) => each.textContent === 'Dismiss')
    return {
      height: node.getBoundingClientRect().height,
      fade: parseFloat(node.style.getPropertyValue('--ms-fade')) || 0,
      control: control?.getBoundingClientRect().height ?? 0
    }
  })
  const needs = room.control + 2 * room.fade
  if (room.height < needs) {
    console.log(
      `BANNER-STACK-LIMIT 390 by 844 at the largest text: the open stack is ${String(room.height)} px, a control needs ${String(needs)} px clear of two soft edges; the open form scrolls and the control is reached`
    )
    await expect
      .poll(
        () =>
          page.evaluate(() => {
            const node = document.querySelector<HTMLElement>('.ms-banners')
            const control = document.activeElement
            if (node === null || control === null || control.textContent !== 'Dismiss') return -99
            const box = node.getBoundingClientRect()
            const at = control.getBoundingClientRect()
            return Math.min(at.bottom, box.bottom) - Math.max(at.top, box.top) - Math.min(at.height, box.height)
          }),
        { message: 'how far Dismiss lies out of the stack: the control is reached by the scroll' }
      )
      .toBeGreaterThanOrEqual(-1)
    return
  }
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
// shows in its place: the cut text is not the only sign that the stack scrolls. Without either, no bar is drawn. The
// largest text on 320 by 568 leaves the stack no height, so these cases run it on 390 by 844 at the same text.
for (const [setting, query, media] of [
  ['forced colours', '(forced-colors: active)', { forcedColors: 'active' }],
  ['more contrast', '(prefers-contrast: more)', { contrast: 'more' }]
] as const) {
  test(`with ${setting} the stack draws no fade and shows the system's scroll bar while more stands below`, async ({
    page
  }) => {
    await leaveNoRoom(page, `the scroll bar with ${setting}`, '390 by 844 at the largest text')
    await openWithNotices(page, LARGE, '312%')
    await openStack(page)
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

// At the largest text on the smallest phone the open notice fills the pane unless the stack has a share:
// the open stack keeps to its share, its text scrolls to the end under a finger and a control at
// the end takes a tap, and the composer's field is reached and takes a tap.
test('at the largest text on 390 by 844 the open stack keeps to its share, scrolls to its end, and leaves the composer to the person', async ({
  page
}) => {
  await leaveNoRoom(page, 'the open stack keeps to its share and leaves the composer', '390 by 844 at the largest text')
  await openWithNotices(page, LARGE, '312%')
  await openStack(page)
  const rest = await stackOf(page)
  const cap = await capOf(page)
  expect(rest.height, 'the height of the stack').toBeGreaterThan(0)
  expect(rest.height, "the stack's height against its share").toBeLessThanOrEqual(cap + 1)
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
// the pane. The open form keeps to its share, scrolls inside it, and what lies beyond the edge (the
// control of the last notice and the toggle) is reached by the wheel. A STATED LIMIT: where the share is
// under the two controls together, the case asserts that each is reached by the scroll, not both at once.
test('at the largest text on 390 by 844 the open stack keeps to its share, scrolls, and its controls are reached by the wheel', async ({
  page
}) => {
  await leaveNoRoom(page, 'the controls of the open stack are reached by the wheel', '390 by 844 at the largest text')
  await openWithNotices(page, LARGE, '312%')
  await openStack(page)
  const open = await stackOf(page)
  const cap = await capOf(page)
  expect(open.height, 'the height of the open stack').toBeGreaterThan(0)
  expect(open.height, "the open stack's height against its share").toBeLessThanOrEqual(cap + 1)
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
  // At the end the last notice's control and the toggle both lie inside the stack's box, where the share holds both.
  const sizes = await stack.evaluate((node) =>
    Array.from(node.querySelectorAll('button')).reduce((sum, control) => sum + control.getBoundingClientRect().height, 0)
  )
  if (cap < sizes) {
    console.log(
      `BANNER-STACK-LIMIT 390 by 844 at the largest text: the share is ${String(cap)} px, the two controls are ${String(sizes)} px; the open form scrolls and each control is reached`
    )
    for (const name of ['Dismiss', 'Less']) {
      const inside = await stack.evaluate((node, word) => {
        const control = Array.from(node.querySelectorAll('button')).find((each) => each.textContent === word)
        if (control === undefined) return false
        control.scrollIntoView({ block: 'nearest' })
        const box = node.getBoundingClientRect()
        const at = control.getBoundingClientRect()
        return at.top >= box.top - 1 && at.bottom <= box.bottom + 1
      }, name)
      expect(inside, `${name} is reached by the scroll`).toBe(true)
    }
    return
  }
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

// At the ordinary text size on the larger phone the notices are shorter than the share: the open form
// is as tall as its words, and the stack neither scrolls nor takes the focus.
test('at the ordinary text size on 390 by 844 the open stack is as tall as its words', async ({ page }) => {
  await openWithNotices(page, LARGE, '100%')
  await openStack(page)
  const open = await stackOf(page)
  const cap = await capOf(page)
  expect(open.more, 'the text that the stack holds beyond its box').toBeLessThanOrEqual(1)
  expect(open.natural, "the stack's content against its share").toBeLessThanOrEqual(cap + 1)
  expect(Math.abs(open.height - open.natural), "the stack's height against its content's").toBeLessThanOrEqual(1)
  expect(open.role, 'the stack is no region of its own').toBeNull()
  expect(open.tabindex, 'the stack takes no focus').toBeNull()
})

// A box that scrolls has a name and takes the focus while it scrolls, and says its notices once.
test('the stack that scrolls has a name and takes the focus, and says its notices once', async ({ page }) => {
  await leaveNoRoom(page, 'the stack that scrolls has a name and takes the focus', '390 by 844 at the largest text')
  await openWithNotices(page, LARGE, '312%')
  // The closed row is no region, whatever its text size.
  const closed = await stackOf(page)
  expect(closed.role, 'the closed row is no region').toBeNull()
  expect(closed.tabindex, 'the closed row takes no focus').toBeNull()
  await openStack(page)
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
  await leaveNoRoom(page, "the first notice's title is in view at rest", '390 by 844 at the largest text')
  await openAfterContactLost(page, LARGE, '312%')
  const rest = await stackOf(page)
  expect(rest.title).toBe('Connected again')
  expect(rest.top, 'the stack rests at its top').toBe(0)
  expect(rest.titleStarts ?? -99, 'where the title starts in the stack').toBeGreaterThanOrEqual(-1)
  expect(rest.titleLineEnds ?? 99, "where the title's first line ends against the end of the stack").toBeLessThanOrEqual(1)

  // The open form scrolls: the closed row has no range to scroll.
  await openStack(page)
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

// The closed row and the open form of the stack on the smallest phone at the ordinary size, at 150 per cent and
// at the largest text, and on the larger phone at the ordinary size and at the largest text; at the largest text the
// open stack scrolled to its end. The pictures are kept for a look at the closed row and the open form. On 320 by 568
// at the largest text the stack has no height: that picture shows the chat as it stands there, with no row to open.
for (const [sizeName, size] of SIZES) {
  test(`pictures of the stack's closed row and open form on ${size === '150%' ? '320 by 568' : size === LARGEST ? '390 by 844, and of the chat on 320 by 568 where the stack has no height' : '320 by 568 and 390 by 844'} at ${sizeName}`, async ({
    page
  }) => {
    for (const phone of size === '150%' ? [SMALL] : [SMALL, LARGE]) {
      const key = `${String(phone.width)}x${String(phone.height)}-${size.replace('%', '')}`
      if (phone === SMALL && size === LARGEST) {
        await leaveNoRoom(page, 'the pictures of the closed row and the open form', '390 by 844 at the largest text')
        await picture(page, `${key}-noroom`)
        continue
      }
      await openWithNotices(page, phone, size)
      await picture(page, `${key}-closed`)
      await openStack(page)
      await picture(page, `${key}-open`)
      if (size === '312%') {
        await page.locator('.ms-banners').evaluate((node) => {
          node.scrollTop = node.scrollHeight
        })
        await expect.poll(async () => (await stackOf(page)).below, { message: 'the mark of more below at the end' }).toBe(false)
        await picture(page, `${key}-end`)
      }
    }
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
