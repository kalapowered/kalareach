import { expect, type Page } from './page-errors'

declare global {
  interface Window {
    checkNoticeRoom: () => string[]
    noticeSpace: { height: number; obstacles: number[][] }
  }
}

/** Check every candidate row against mounted controls and the browser's hit map. */
export async function installNoticeCheck(page: Page): Promise<void> {
  await page.evaluate(() => {
    window.checkNoticeRoom = () => {
      const bar = document.querySelector('.m-sessionbar')
      const toast = document.querySelector('.m-shell > .toast')
      if (bar === null || toast === null) return ['no session bar or notice']
      const failures: string[] = []
      const rect = toast.getBoundingClientRect()
      const boundary = bar.getBoundingClientRect().bottom
      const target = document.documentElement.dataset.surface === 'android' ? 48 : 44
      const insets = document.documentElement.style
      const left = parseFloat(insets.getPropertyValue('--safe-left')) || 0
      const right = innerWidth - (parseFloat(insets.getPropertyValue('--safe-right')) || 0)
      const edge = Math.min(innerHeight - (parseFloat(insets.getPropertyValue('--safe-bottom')) || 0),
        window.visualViewport?.height ?? innerHeight)
      const gutter = 2 * parseFloat(getComputedStyle(bar).rowGap)
      const obstacles: DOMRect[] = []
      const fail = (why: string, box: DOMRect) => {
        if (failures.length < 3) failures.push(JSON.stringify({ why, box, rect, edge, boundary }))
      }
      if (rect.top < 0 || rect.bottom > edge + 0.5 || rect.left < left || rect.right > right) fail('safe area', rect)
      const nodes = document.querySelectorAll<HTMLElement>(
        ':is(.m-sessionbar, .m-session) :is(button, input, a, summary, textarea, select, label[for], [tabindex], [role], .ms-tray-grab, [data-testid=mobile-terminal])'
      )
      for (const node of nodes) {
        if (node.tabIndex < 0 && !node.matches('button, input, textarea, select, label[for], a[href], [role=tab], [role=button], .ms-tray-grab, [data-testid=mobile-terminal]')) continue
        if (node.closest('[inert], .visually-hidden, .ms-switch-room') || getComputedStyle(node).pointerEvents === 'none') continue
        const box = node.getBoundingClientRect()
        let x1 = Math.max(0, box.left)
        let x2 = Math.min(innerWidth, box.right)
        let y1 = Math.max(0, box.top)
        let y2 = Math.min(edge, box.bottom)
        for (let parent = node.parentElement; parent !== null; parent = parent.parentElement) {
          const bounds = parent.getBoundingClientRect()
          const style = getComputedStyle(parent)
          if (style.overflowY !== 'visible') {
            y1 = Math.max(y1, bounds.top)
            y2 = Math.min(y2, bounds.bottom)
          }
          if (style.overflowX !== 'visible') {
            x1 = Math.max(x1, bounds.left)
            x2 = Math.min(x2, bounds.right)
          }
        }
        if (x1 >= x2 || y1 >= y2 || getComputedStyle(node).visibility !== 'visible') continue
        const visible = new DOMRect(x1, y1, x2 - x1, y2 - y1)
        const name = node.getAttribute('aria-label') ?? node.className
        if (x1 < rect.right && x2 > rect.left && y1 < rect.bottom && y2 > rect.top) fail(name, visible)
        if (toast.contains(document.elementFromPoint((x1 + x2) / 2, (y1 + y2) / 2))) fail('blocked ' + name, visible)
        if (!bar.contains(node) && x2 > left + gutter && x1 < right - gutter) obstacles.push(visible)
      }
      // A fitting row can always slide up to the bar or to another control's bottom.
      let height = 0
      for (const y of [boundary, ...obstacles.map((box) => box.bottom)]) {
        if (y < boundary || y > edge) continue
        let next = edge
        for (const box of obstacles) {
          if (box.bottom > y) next = Math.min(next, box.top)
        }
        height = Math.max(height, next - y)
      }
      window.noticeSpace = { height, obstacles: obstacles.slice(0, 24).map((box) => [box.top, box.bottom]) }
      if (rect.top < boundary - 0.5) {
        const title = bar.querySelector('.m-sessionbar-title')?.getBoundingClientRect()
        if (title === undefined || rect.left < title.left || rect.right > title.right || rect.bottom > boundary) fail('title', rect)
        if (height >= target) fail('available row', rect)
      }
      return failures
    }
  })
}

export async function expectNoticeRoom(page: Page): Promise<void> {
  await installNoticeCheck(page)
  expect(await page.evaluate(() => window.checkNoticeRoom())).toEqual([])
}

export function askForConfirmation(page: Page, reference: string): Promise<void> {
  return page.evaluate((key) => {
    window.krTestHost?.setConfirmations({
      ceremony: 'touch_id',
      requests: [
        {
          reference: key,
          host_name: 'studio',
          title: 'Pair a new device',
          detail: null,
          value: 'f3c1 46fd',
          facts: [],
          notice: null,
          statement: null,
          placement: null,
          reading: null,
          expires_at_ms: Date.now() + 600_000,
          checkable: true
        }
      ]
    })
  }, reference)
}
