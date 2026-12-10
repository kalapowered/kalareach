/**
 * A probe of the tap on a tab that selects nothing: the steps of the case 'a finger can change the view with
 * the keyboard up on android at the largest text', with the page's pointer, mouse, focus, scroll and
 * viewport events written down around the second tap (the tab 'Terminal'). Every line holds the tab row's
 * box and the tab's box, the element under the press point, the active element, the visual viewport's height
 * and offset, the page's scroll, the session's pane and whether the stand-in keyboard stands.
 *
 * It is no part of the product's suite: its lines say where the row stood at each step of the tap, and the
 * file goes once they have said it. The suite's own run skips it; it runs where `KR_E2E_PROBE=1` is set.
 */

import { env } from 'node:process'

import { expect, test, type Page } from './page-errors'

import { keyboard } from './keyboard'

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** Sets a person's own text size on the page before it loads, as the case does. */
async function withTextSize(page: Page, size: string): Promise<void> {
  await page.addInitScript((scale) => {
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
  }, size)
}

/** Takes control of the open raw view, as the case does. */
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

/** What the page keeps of the tap: the lines written, the phase they belong to and where the press was. */
interface TapProbe {
  lines: string[]
  phase: string
  mark: number
  point: { x: number; y: number }
  note: (kind: string, event?: Event) => void
}

/** Starts writing down the events of the page, from the focus and the keyboard of the first tap on. */
async function listen(page: Page): Promise<void> {
  await page.evaluate(() => {
    const probe: TapProbe = {
      lines: [],
      phase: 'p1',
      mark: performance.now(),
      point: { x: 0, y: 0 },
      note: () => undefined
    }
    ;(window as unknown as { tapProbe: TapProbe }).tapProbe = probe
    const tenth = (value: number): string => String(Math.round(value * 10) / 10)
    const name = (node: Element | null): string => {
      if (node === null) return 'none'
      const classes = typeof node.className === 'string' ? node.className.trim().split(/\s+/).slice(0, 2).join('.') : ''
      const role = node.getAttribute('role')
      const text = (node.textContent ?? '').trim().slice(0, 12)
      return `${node.tagName.toLowerCase()}${classes === '' ? '' : `.${classes}`}${role === null ? '' : `[${role}]`}"${text}"`
    }
    const box = (node: Element | null | undefined): string => {
      if (node === null || node === undefined) return 'none'
      const rect = node.getBoundingClientRect()
      return `${tenth(rect.left)},${tenth(rect.top)} ${tenth(rect.width)}x${tenth(rect.height)}`
    }
    const tabOf = (): Element | null =>
      Array.from(document.querySelectorAll('[role="tab"]')).find((node) => (node.textContent ?? '').includes('Terminal')) ?? null
    const first = ['focusin', 'focusout', 'vvresize', 'click']
    probe.note = (kind, event) => {
      if (probe.phase === 'off') return
      if (probe.phase === 'p1' && !first.includes(kind)) return
      const tab = tabOf()
      if (event instanceof MouseEvent) probe.point = { x: event.clientX, y: event.clientY }
      if (kind === 'before' && tab !== null) {
        const rect = tab.getBoundingClientRect()
        probe.point = { x: rect.left + rect.width / 2, y: rect.top + rect.height / 2 }
      }
      const view = window.visualViewport
      const main = document.querySelector('.m-main')
      const under = document.elementFromPoint(probe.point.x, probe.point.y)
      const target = event?.target instanceof Element ? event.target : null
      const parts = [
        `t=${String(Math.round(performance.now() - probe.mark))}`,
        probe.phase,
        kind,
        event === undefined || event.target === null ? '' : `target=${name(target)}`,
        `under=${name(under)}@${tenth(probe.point.x)},${tenth(probe.point.y)}`,
        `row=${box(tab?.closest('[role="tablist"]') ?? tab?.parentElement)}`,
        `tab=${box(tab)} selected=${String(tab?.getAttribute('aria-selected'))}`,
        `active=${name(document.activeElement)}`,
        `vv=${view === null ? 'none' : `${tenth(view.height)}+${tenth(view.offsetTop)}`} inner=${String(window.innerHeight)}`,
        `scroll main=${String(main?.scrollTop)} doc=${String(document.scrollingElement?.scrollTop)} win=${String(window.scrollY)}`,
        `pane=${String(document.querySelector('.m-session')?.getAttribute('data-pane'))}`,
        `keyboard=${view !== null && view.height < window.innerHeight - 0.5 ? 'up' : 'down'}`,
        `--keyboard=${getComputedStyle(document.documentElement).getPropertyValue('--keyboard').trim()}`
      ]
      probe.lines.push(parts.filter((part) => part !== '').join(' | '))
    }
    for (const kind of ['pointerdown', 'pointerup', 'pointercancel', 'mousedown', 'mouseup', 'click', 'focusin', 'focusout', 'scroll']) {
      document.addEventListener(
        kind,
        (event) => {
          probe.note(kind, event)
        },
        true
      )
    }
    window.visualViewport?.addEventListener('resize', () => {
      probe.note('vvresize')
    })
  })
}

/** Writes one line now, for the phase the page is in. */
async function note(page: Page, kind: string, phase?: string): Promise<void> {
  await page.evaluate(
    ([what, next]) => {
      const probe = (window as unknown as { tapProbe: TapProbe }).tapProbe
      if (next !== '') {
        probe.phase = next
        probe.mark = performance.now()
      }
      probe.note(what)
    },
    [kind, phase ?? ''] as const
  )
}

test.describe('the tap on a tab with the keyboard up (probe)', () => {
  // The suite's own run skips the probe: it runs only where the run sets `KR_E2E_PROBE=1`.
  test.skip(env.KR_E2E_PROBE !== '1', 'the probe runs only where KR_E2E_PROBE=1 is set')

  test('the second tap of the case that changes the view, with the events around it', async ({ page }) => {
    await withTextSize(page, '312%')
    await page.setViewportSize({ width: 320, height: 720 })
    await page.goto(`/harness.html?surface=android&session=${SESSION_MAIN}`)
    await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
    await expect(page.getByTestId('mobile-terminal-line').first()).toContainText('$ cargo')
    await takeControl(page)
    await page.getByLabel('Type to the program').focus()
    await keyboard(page, 260)
    await listen(page)
    const control = page.getByRole('button', { name: 'Show the conversation' })
    await control.evaluate((node) => {
      node.scrollIntoView({ block: 'center' })
    })
    await control.click()
    await expect(page.getByRole('tab', { name: 'Conversation' })).toHaveAttribute('aria-selected', 'true')
    // The wait of the case: until the page's scroll and the places of the tab and the composer have not changed for ten frames.
    await page.evaluate(
      () =>
        new Promise<void>((resolve) => {
          const place = (): string => {
            const tab = document.querySelector('[role="tab"][aria-selected="false"]')?.getBoundingClientRect()
            const composer = document.querySelector('.m-composer')?.getBoundingClientRect()
            const main = document.querySelector('.m-main')
            return [main?.scrollTop, tab?.top, tab?.height, composer?.top, composer?.height].join(' ')
          }
          let last = place()
          let steady = 0
          let frames = 0
          const look = (): void => {
            const now = place()
            steady = now === last ? steady + 1 : 0
            last = now
            frames += 1
            if (steady >= 10 || frames >= 600) resolve()
            else requestAnimationFrame(look)
          }
          requestAnimationFrame(look)
        })
    )
    await note(page, 'before', 'p2')
    const round = `${test.info().project.name} round ${String(test.info().repeatEachIndex)}`
    try {
      await page.getByRole('tab', { name: 'Terminal' }).click({ timeout: 10_000 })
      // 300 ms after the lift.
      await page.evaluate(
        () =>
          new Promise<void>((resolve) => {
            const until = performance.now() + 300
            const frame = (): void => {
              if (performance.now() >= until) resolve()
              else requestAnimationFrame(frame)
            }
            requestAnimationFrame(frame)
          })
      )
      await note(page, 'later')
      await expect(page.getByRole('tab', { name: 'Terminal' })).toHaveAttribute('aria-selected', 'true')
      console.log(`TAP-PROBE ${round} result: selected`)
    } catch (failure) {
      console.log(`TAP-PROBE ${round} result: not selected`)
      throw failure
    } finally {
      const lines = await page.evaluate(() => (window as unknown as { tapProbe: TapProbe }).tapProbe.lines)
      for (const line of lines) console.log(`TAP-PROBE ${round} ${line}`)
    }
  })
})
