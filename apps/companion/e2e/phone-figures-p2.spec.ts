/**
 * The figures of the terminal view, read from the built page and printed as `figure:` lines: the
 * program's screen (its height, its share of the window, the cell and the size that the host was
 * told), the foot (the dock, the key row, the keys that stand whole in view, the control's switch)
 * and the bar, on both phone sizes at the default and the largest text. The case asserts each figure
 * against its bound (the window is the size set; the screen holds one row of its cell or more; the
 * size told fits the screen and the lines drawn are within it; the key row, the dock and the foot are
 * 44 px high or more, and each key is 44 px by 44 px or more; the rest are present and above zero);
 * the lines are what a person compares with the computed ones.
 */

import { expect, test, type Page } from './page-errors'

import { SCREENS, TARGET, TEXTS, withSystemTextScale } from './phone-sizes'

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
  readonly keys: {
    readonly all: number
    readonly whole: number
    readonly width: number
    /** The least width and the least height of any key of the row. */
    readonly least: Box
  }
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
        width: Math.round((keys[0]?.getBoundingClientRect().width ?? 0) * 10) / 10,
        // No key is a least of zero, so a row with no keys fails every bound on a key.
        least: {
          width: keys.length === 0 ? 0 : Math.round(Math.min(...keys.map((key) => key.getBoundingClientRect().width)) * 10) / 10,
          height: keys.length === 0 ? 0 : Math.round(Math.min(...keys.map((key) => key.getBoundingClientRect().height)) * 10) / 10
        }
      },
      control: box(document.querySelector('.ms-take-switch')),
      bar: document.querySelector<HTMLElement>('.m-topbar')?.offsetHeight ?? null,
      told: told === null ? null : { columns: told.columns, rows: told.rows },
      drawn: document.querySelectorAll('[data-testid="mobile-terminal-line"]').length,
      window: { height: window.innerHeight, width: window.innerWidth }
    }
  })
}

/**
 * The bounds of the figures that do not hold, each with what was read: none where every figure lies inside its
 * bound. A half pixel is allowed where a bound is a size, for the rounding that a layout does.
 */
function outOfBounds(figures: Figures, size: { readonly width: number; readonly height: number }): string[] {
  const broken: string[] = []
  const need = (holds: boolean, words: string): void => {
    if (!holds) broken.push(words)
  }
  const { surface, cell, padding, told, keys } = figures
  const least = TARGET.ios - 0.5
  need(figures.window.width === size.width && figures.window.height === size.height, `window ${JSON.stringify(figures.window)} is not the size set`)
  need(figures.bar !== null && figures.bar > 0, `bar ${String(figures.bar)} is not above zero`)
  need(cell !== null && cell.width > 0 && cell.height > 0, `cell ${JSON.stringify(cell)} is not above zero`)
  need(padding !== null && padding >= 0, `padding ${String(padding)} is below zero`)
  need(
    surface !== null && cell !== null && surface.height >= cell.height,
    `screen ${JSON.stringify(surface)} holds less than one row of cell ${JSON.stringify(cell)}`
  )
  need(
    surface !== null && surface.width > 0 && surface.width <= figures.window.width,
    `screen ${JSON.stringify(surface)} is not inside the window's width`
  )
  need(told !== null && told.rows >= 1 && told.columns >= 1, `told ${JSON.stringify(told)} is not one row and one column or more`)
  need(
    told !== null && cell !== null && surface !== null && padding !== null && told.rows * cell.height + padding <= surface.height + 1,
    `told ${JSON.stringify(told)} takes more than the screen ${JSON.stringify(surface)} has`
  )
  need(
    told !== null && figures.drawn >= 1 && figures.drawn <= told.rows,
    `lines drawn ${String(figures.drawn)} are not between one and the rows told ${JSON.stringify(told)}`
  )
  need(figures.foot !== null && figures.foot.height >= least, `foot ${JSON.stringify(figures.foot)} is under ${String(TARGET.ios)} px high`)
  need(figures.dock !== null && figures.dock.height >= least, `dock ${JSON.stringify(figures.dock)} is under ${String(TARGET.ios)} px high`)
  need(
    figures.keyRow !== null && figures.keyRow.height >= least,
    `key row ${JSON.stringify(figures.keyRow)} is under ${String(TARGET.ios)} px high`
  )
  need(keys.all > 0 && keys.whole > 0, `keys ${JSON.stringify(keys)}: none, or none that stands whole in view`)
  need(
    keys.least.width >= least && keys.least.height >= least,
    `a key of ${JSON.stringify(keys.least)} is under ${String(TARGET.ios)} px by ${String(TARGET.ios)} px`
  )
  need(figures.control !== null && figures.control.width > 0 && figures.control.height > 0, `switch ${JSON.stringify(figures.control)} is not above zero`)
  return broken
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
      // The figures are read again until the layout and the frame that the host returned for the size told have settled.
      let figures = await read(page)
      await expect
        .poll(
          async () => {
            figures = await read(page)
            return outOfBounds(figures, screen)
          },
          { message: `figures outside their bounds at ${where}` }
        )
        .toEqual([])
      const share = Math.round(((figures.surface?.height ?? 0) / figures.window.height) * 100)
      expect(share, `the screen's share of the window at ${where}`).toBeGreaterThan(0)
      expect(share, `the screen's share of the window at ${where}`).toBeLessThanOrEqual(100)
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
