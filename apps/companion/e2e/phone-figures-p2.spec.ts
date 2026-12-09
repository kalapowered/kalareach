/**
 * The figures of the terminal view, read from the built page and printed as `figure:` lines: the
 * program's screen (its height, its share of the window, the cell and the size that the host was
 * told), the foot (the dock, the key row, the keys that stand whole in view, the control's switch)
 * and the bar, on both phone sizes at the default and the largest text. The case asserts only that
 * each figure could be read; the lines are what a person compares with the computed ones.
 */

import { expect, test, type Page } from './page-errors'

import { SCREENS, TEXTS, withSystemTextScale } from './phone-sizes'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

interface Box {
  readonly height: number
  readonly width: number
}

interface Figures {
  readonly surface: Box | null
  readonly cell: Box | null
  readonly padding: number | null
  readonly dock: Box | null
  readonly foot: Box | null
  readonly keyRow: Box | null
  readonly keys: { readonly all: number; readonly whole: number; readonly width: number }
  readonly control: Box | null
  readonly bar: number | null
  readonly told: { readonly columns: number; readonly rows: number } | null
  readonly drawn: number
  readonly window: Box
}

function read(page: Page): Promise<Figures> {
  return page.evaluate((): Figures => {
    const box = (element: Element | null): Box | null => {
      if (element === null) return null
      const frame = element.getBoundingClientRect()
      return { height: Math.round(frame.height * 10) / 10, width: Math.round(frame.width * 10) / 10 }
    }
    const grid = document.querySelector<HTMLElement>('.m-terminal-grid')
    const probe = grid?.firstElementChild ?? null
    const style = grid === null ? null : getComputedStyle(grid)
    const line = style === null ? 0 : parseFloat(style.lineHeight)
    const scroller = document.querySelector<HTMLElement>('.ms-keys')
    const reach = scroller?.getBoundingClientRect() ?? null
    const keys = Array.from(document.querySelectorAll<HTMLElement>('.ms-keys .ms-key'))
    const whole = keys.filter((key) => {
      const frame = key.getBoundingClientRect()
      return reach !== null && frame.left >= reach.left - 0.5 && frame.right <= reach.right + 0.5
    })
    const host = (window as unknown as {
      krTestHost?: { terminalViews: readonly { grids: readonly { columns: number; rows: number }[] }[] }
    }).krTestHost
    const told = host?.terminalViews.at(-1)?.grids.at(-1) ?? null
    return {
      surface: box(document.querySelector('[data-testid="mobile-terminal"]')),
      cell:
        probe === null || Number.isNaN(line)
          ? null
          : { height: Math.round(line * 100) / 100, width: Math.round((probe.getBoundingClientRect().width / 10) * 100) / 100 },
      padding: style === null ? null : parseFloat(style.paddingTop) + parseFloat(style.paddingBottom),
      dock: box(document.querySelector('.ms-dock')),
      foot: box(document.querySelector('.m-session > .m-composer')),
      keyRow: box(document.querySelector('.ms-keys-row')),
      keys: {
        all: keys.length,
        whole: whole.length,
        width: Math.round((keys[0]?.getBoundingClientRect().width ?? 0) * 10) / 10
      },
      control: box(document.querySelector('.ms-take-switch')),
      bar: document.querySelector<HTMLElement>('.m-topbar')?.offsetHeight ?? null,
      told: told === null ? null : { columns: told.columns, rows: told.rows },
      drawn: document.querySelectorAll('[data-testid="mobile-terminal-line"]').length,
      window: { height: window.innerHeight, width: window.innerWidth }
    }
  })
}

for (const screen of SCREENS) {
  for (const text of TEXTS) {
    test(`prints the figures of the terminal view at ${screen.name} with ${text.name}`, async ({ page }, info) => {
      const where = `${info.project.name} ${screen.name} ${text.name}`
      await page.setViewportSize({ width: screen.width, height: screen.height })
      await withSystemTextScale(page, text.scale)
      await page.goto(`/harness.html?surface=ios&session=${SESSION}`)
      // The host serves the session's conversation, so the session opens on Chat: the terminal is one tap away.
      await page.getByRole('tab', { name: 'Terminal' }).click()
      await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
      await expect(page.getByTestId('mobile-terminal-line').first()).toBeVisible()
      const figures = await read(page)
      expect(figures.surface).not.toBeNull()
      expect(figures.told).not.toBeNull()
      const share = Math.round(((figures.surface?.height ?? 0) / figures.window.height) * 100)
      console.log(`figure: ${where}: window ${JSON.stringify(figures.window)}, bar ${String(figures.bar)}`)
      console.log(
        `figure: ${where}: screen ${JSON.stringify(figures.surface)} is ${String(share)} per cent of the window, cell ${JSON.stringify(figures.cell)}, padding ${String(figures.padding)}`
      )
      console.log(`figure: ${where}: told ${JSON.stringify(figures.told)}, lines drawn ${String(figures.drawn)}`)
      console.log(`figure: ${where}: foot ${JSON.stringify(figures.foot)}, dock ${JSON.stringify(figures.dock)}`)
      console.log(
        `figure: ${where}: key row ${JSON.stringify(figures.keyRow)}, keys ${JSON.stringify(figures.keys)}, switch ${JSON.stringify(figures.control)}`
      )
    })
  }
}
