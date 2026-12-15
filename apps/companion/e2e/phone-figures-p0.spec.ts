/**
 * The figures of the session screen's frame, read from the built page and printed as `figure:` lines:
 * the bar and the tab bar (where one stands), the status pill in the sessions list, the switch row
 * and whether its labels keep to one line, and the room that is left for a view, on both phone sizes
 * at the default and the largest text. The list keeps short status words whole
 * and their dots round.
 */

import { expect, test, type Page } from './page-errors'
import { brokenWords } from './layout'
import { SCREENS, TEXTS, withSystemTextScale } from './phone-sizes'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

interface Box {
  readonly height: number
  readonly width: number
}

interface Figures {
  readonly bar: number | null
  readonly tabBar: number | null
  readonly switchRow: Box | null
  readonly labels: readonly { readonly text: string; readonly box: Box; readonly overflow: number }[]
  readonly view: Box | null
  readonly foot: Box | null
  readonly body: { readonly client: number; readonly scroll: number } | null
  readonly told: { readonly columns: number; readonly rows: number } | null
  readonly window: Box
}

const tenth = (value: number): number => Math.round(value * 10) / 10

function read(page: Page): Promise<Figures> {
  return page.evaluate((): Figures => {
    const box = (element: Element | null): Box | null => {
      if (element === null) return null
      const frame = element.getBoundingClientRect()
      return { height: Math.round(frame.height * 10) / 10, width: Math.round(frame.width * 10) / 10 }
    }
    const row = document.querySelector('.ms-switch') ?? document.querySelector('.m-session .segmented')
    const labels = Array.from(row?.querySelectorAll<HTMLElement>('button, [role="tab"]') ?? []).map((label) => ({
      text: label.textContent.trim(),
      box: box(label) ?? { height: 0, width: 0 },
      overflow: label.scrollWidth - label.clientWidth
    }))
    const main = document.querySelector('.m-main')
    const host = (window as unknown as {
      krTestHost?: { terminalViews: readonly { grids: readonly { columns: number; rows: number }[] }[] }
    }).krTestHost
    const grid = host?.terminalViews.at(-1)?.grids.at(-1) ?? null
    return {
      bar: document.querySelector<HTMLElement>('.m-topbar')?.offsetHeight ?? null,
      tabBar: document.querySelector<HTMLElement>('.m-tabbar')?.offsetHeight ?? null,
      switchRow: box(row),
      labels,
      view: box(document.querySelector('.m-session > .m-pane, .m-session .m-pane')),
      foot: box(document.querySelector('.m-session > .m-composer')),
      body: main === null ? null : { client: main.clientHeight, scroll: main.scrollHeight },
      told: grid === null ? null : { columns: grid.columns, rows: grid.rows },
      window: { height: window.innerHeight, width: window.innerWidth }
    }
  })
}

for (const screen of SCREENS) {
  for (const text of TEXTS) {
    test(`prints the figures of the frame at ${screen.name} with ${text.name}`, async ({ page }, info) => {
      const where = `${info.project.name} ${screen.name} ${text.name}`
      await page.setViewportSize({ width: screen.width, height: screen.height })
      await withSystemTextScale(page, text.scale)

      // The list's own pill, which the bar's follows.
      await page.goto('/harness.html?surface=ios')
      await page.getByRole('button', { name: /^Sessions/ }).click()
      const pill = page.getByTestId('status-pill').first()
      await expect(pill).toBeVisible()
      await page.evaluate(() => document.fonts.ready)
      expect.soft(await brokenWords(page, '.pl-row .pl-status'), 'split status words').toEqual([])
      for (const [kind, words] of [['needs', 'Needs you'], ['working', 'Working']] as const) {
        const row = page.locator(`.pl-row[data-status="${kind}"]`).first()
        await expect(row).toHaveAccessibleName(new RegExp(words))
        const status = row.getByTestId('status-pill')
        await expect(status).toHaveText(words)
        const dot = status.locator('.pl-dot')
        await expect(dot).toHaveAttribute('aria-hidden', 'true')
        const { width, height } = await dot.evaluate((node) => {
          const box = node.getBoundingClientRect()
          return { width: box.width, height: box.height }
        })
        expect(height, words).toBeGreaterThan(0)
        expect.soft(Math.abs(width - height), `round status dot: ${words}`).toBeLessThan(0.5)
      }
      const pillBox = await pill.boundingBox()
      console.log(`figure: ${where}: list pill ${String(tenth(pillBox?.height ?? 0))} high, ${String(tenth(pillBox?.width ?? 0))} wide`)

      await page.goto(`/harness.html?surface=ios&session=${SESSION}`)
      await expect(page.locator('.m-session')).toBeVisible()
      await expect(page.locator('.m-pane')).toBeVisible()
      const figures = await read(page)
      expect(figures.bar).not.toBeNull()
      console.log(`figure: ${where}: bar ${String(figures.bar)}, tab bar ${String(figures.tabBar)}, window ${JSON.stringify(figures.window)}`)
      console.log(`figure: ${where}: switch row ${JSON.stringify(figures.switchRow)}`)
      for (const label of figures.labels) {
        console.log(`figure: ${where}: switch label ${label.text} ${JSON.stringify(label.box)} overflow ${String(label.overflow)}`)
      }
      console.log(`figure: ${where}: view ${JSON.stringify(figures.view)}, foot ${JSON.stringify(figures.foot)}`)
      console.log(`figure: ${where}: body scrolls ${JSON.stringify(figures.body)}, terminal told ${JSON.stringify(figures.told)}`)
    })
  }
}
