/**
 * The notices above a session on the phone (KR-REQ-13.02): a notice's title and its detail read as two
 * words, a control in a notice keeps its word whole, and the stack leaves the pane to the person, on
 * the phone's two smallest screens, at the ordinary text size and at the largest.
 *
 * Every case opens the session with an action that nobody has confirmed, as a device keeps one across
 * a restart: the first notice says the connection is back, and the notice of the restart, with its
 * Dismiss control, stands in the list under it.
 */

import { expect, test, type Locator, type Page } from './page-errors'

import { RECORD_VERSION, SUBMISSIONS_KEY } from '../src/mobile/model/store'
import type { Submission } from '../src/model/receipts'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

const PHONES = [
  { label: '390 by 844', width: 390, height: 844 },
  { label: '320 by 568', width: 320, height: 568 }
] as const

type Phone = (typeof PHONES)[number]

/** The words of the notice of the restart, as the phone writes them. */
const TITLE = 'Started'
const DETAIL = '1 action with no confirmed outcome. Nothing was sent again.'

/** Opens the session on the phone, at the text size, with the notices of an action that has no outcome. */
async function openWithNotices(page: Page, phone: Phone, size: string): Promise<void> {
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
  await page.setViewportSize({ width: phone.width, height: phone.height })
  await page.goto(`/harness.html?surface=ios&session=${SESSION}`)
  await page.getByRole('tab', { name: 'Conversation' }).click()
  await expect(page.locator('.ms-banners-list > .banner', { hasText: DETAIL })).toHaveCount(1)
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

/** Where the notice's detail starts, against its title: read from the drawn boxes. */
async function titleAndDetail(notice: Locator) {
  return notice.evaluate((node) => {
    const words = node.querySelector<HTMLElement>('.spacer')
    const title = words?.querySelector<HTMLElement>('strong') ?? null
    if (words === null || title === null) return null
    const walker = document.createTreeWalker(words, NodeFilter.SHOW_TEXT)
    let detail: Text | null = null
    for (let at = walker.nextNode(); at !== null; at = walker.nextNode()) {
      if ((at.textContent ?? '').includes('action with no confirmed outcome')) {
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
}
