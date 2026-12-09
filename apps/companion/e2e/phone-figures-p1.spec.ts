/**
 * The figures of the conversation, read from the built page and printed as `figure:` lines: the room
 * that the stream has between the bar and the foot, the floor it never gives up, the height of twelve
 * lines of a row's text, a row's own box, and the least size of a control, on both phone sizes at the
 * default and the largest text. The case asserts only that each figure could be read; the lines are
 * what a person compares with the computed ones.
 */

import { expect, test, type Page } from './page-errors'

import { SCREENS, TEXTS, withSystemTextScale } from './phone-sizes'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

interface Figures {
  readonly bar: number | null
  readonly view: { readonly height: number; readonly width: number } | null
  readonly foot: number | null
  readonly floor: number | null
  readonly target: number | null
  readonly row: { readonly height: number; readonly width: number; readonly line: number; readonly twelve: number } | null
  readonly pane: { readonly client: number; readonly scroll: number } | null
  readonly page: { readonly client: number; readonly scroll: number } | null
}

function read(page: Page): Promise<Figures> {
  return page.evaluate((): Figures => {
    const tenth = (value: number): number => Math.round(value * 10) / 10
    // A custom property that holds a length is read by what it makes an element.
    const length = (name: string): number | null => {
      const probe = document.createElement('div')
      probe.style.cssText = `position:absolute;visibility:hidden;inline-size:0;block-size:var(${name})`
      document.querySelector('.m-session')?.append(probe)
      const height = probe.getBoundingClientRect().height
      probe.remove()
      return tenth(height)
    }
    const pane = document.querySelector<HTMLElement>('.m-session .m-pane')
    const row = document.querySelector<HTMLElement>('.m-session .m-node')
    const main = document.querySelector('.m-main')
    const frame = row?.getBoundingClientRect() ?? null
    const line = row === null ? 0 : Number.parseFloat(getComputedStyle(row).lineHeight)
    return {
      bar: document.querySelector<HTMLElement>('.m-topbar')?.offsetHeight ?? null,
      view: pane === null ? null : { height: tenth(pane.getBoundingClientRect().height), width: tenth(pane.getBoundingClientRect().width) },
      foot: document.querySelector<HTMLElement>('.m-session > .m-composer')?.offsetHeight ?? null,
      floor: length('--stream-floor'),
      target: length('--target'),
      row: frame === null ? null : { height: tenth(frame.height), width: tenth(frame.width), line: tenth(line), twelve: tenth(12 * line) },
      pane: pane === null ? null : { client: pane.clientHeight, scroll: pane.scrollHeight },
      page: main === null ? null : { client: main.clientHeight, scroll: main.scrollHeight }
    }
  })
}

for (const screen of SCREENS) {
  for (const text of TEXTS) {
    test(`prints the figures of the conversation at ${screen.name} with ${text.name}`, async ({ page }, info) => {
      const where = `${info.project.name} ${screen.name} ${text.name}`
      await page.setViewportSize({ width: screen.width, height: screen.height })
      await withSystemTextScale(page, text.scale)
      await page.goto(`/harness.html?surface=ios&session=${SESSION}`)
      await expect(page.getByTestId('mobile-conversation')).toBeVisible()
      await expect(page.locator('.m-session .m-node').first()).toBeVisible()
      const figures = await read(page)
      expect(figures.view).not.toBeNull()
      console.log(`figure: ${where}: bar ${String(figures.bar)}, foot ${String(figures.foot)}, least size ${String(figures.target)}`)
      console.log(`figure: ${where}: stream room ${JSON.stringify(figures.view)}, floor ${String(figures.floor)}, pane ${JSON.stringify(figures.pane)}, page ${JSON.stringify(figures.page)}`)
      console.log(`figure: ${where}: first row ${JSON.stringify(figures.row)}`)
    })
  }
}
