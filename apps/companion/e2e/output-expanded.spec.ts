import { screenshotPath } from './evidence'
import { expect, test } from './page-errors'

const session = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

// The left clock and command echo from the Zsh fixture in output-versions.spec.ts.
const reset = '\r\r\u001b[0m\u001b[27m\u001b[24m\u001b[J'
const mark = '\u001b[1m\u001b[7m%\u001b[27m\u001b[1m\u001b[0m' + ' '.repeat(79) + '\r '
const printedMark = '%' + ' '.repeat(79) + '\n \n'
const frame = (text: string) => reset + text + '\u001b[K'
const prompt = (tick: number) => {
  const minute = String(Math.floor(tick / 2)).padStart(2, '0')
  return 'fixture ~ % 09:' + minute + (tick % 2 ? ':30' : ':00') + ' > '
}
const start = (text: string) => mark + frame(text) + '\u001b[?2004h'

test.use({ hasTouch: true, reducedMotion: 'reduce', viewport: { width: 360, height: 740 } })

for (const surface of ['ios', 'android']) {
  test(surface + ' keeps the expanded Zsh prompt in place across a redraw and All versions until Latest', async ({ page }) => {
    // The command finishes in the same clock tick. The erase must not join the two identical prompts.
    const before = Array.from({ length: 5 }, (_, i) => prompt(i))
    const after = Array.from({ length: 41 }, (_, i) => prompt(before.length - 1 + i))
    const refresh = prompt(before.length - 1 + after.length)
    const latest = prompt(before.length + after.length)
    const echo = 'p\bprint -r -- FIXED_COMPLETE\u001b[?2004l\r\u001b[K\r\r\nFIXED_COMPLETE\r\n'
    const prefix = start(before[0]) + before.slice(1).map(frame).join('') + echo + start(after[0])
    const result = 'pprint -r -- FIXED_COMPLETE\nFIXED_COMPLETE\n' + printedMark
    const compact = printedMark + before[before.length - 1] + result
    const all = printedMark + before.join('\n') + result

    await page.goto('/harness.html?surface=' + surface + '&session=' + session)
    await page.getByRole('tab', { name: 'Terminal' }).tap()
    const key = await page.evaluate(({ session, prefix, rest }) => {
      const records = window.krTestHost?.records
      if (!records) throw new Error('Missing output records')
      records.forgetOutput(session, records.outputEnd(session))
      records.appendOutput(session, prefix)
      const key = String(records.outputEnd(session))
      records.appendOutput(session, rest)
      return key
    }, { session, prefix, rest: after.slice(1).map(frame).join('') })
    await page.getByRole('button', { name: 'More keys and options' }).tap()
    await page.getByTestId('tray-output').tap()
    const scroll = page.getByTestId('output-scroll')
    const output = scroll.locator('.output-text')
    const shown = async () => (await output.locator('[data-after]').allTextContents()).join('')
    await expect.poll(shown).toBe(compact + after[after.length - 1])

    // Let a live read reach the phone only after the reader expands the second group.
    const held = await page.evaluateHandle(({ session, tick }) => {
      const host = window.krTestHost
      if (!host) throw new Error('Missing output records')
      host.records.appendOutput(session, tick)
      return host.hold('historyPage')
    }, { session, tick: frame(refresh) })
    await expect.poll(() => held.evaluate((read) => read.count)).toBe(1)
    await scroll.getByRole('button', { name: 'Show 40 earlier versions' }).tap()
    await expect(scroll).toHaveAttribute('data-following', 'false')
    expect(await shown()).toBe(compact + after.join('\n'))

    // Identify the prompt after the command by its source cursor, even when both copies are visible.
    const anchor = output.locator('[data-version="' + key + '"]').filter({ hasText: after[0] })
    const rowTop = () => anchor.evaluate((part, text) => {
      const node = part.firstChild
      if (!(node instanceof Text) || !node.data.startsWith(text)) throw new Error('Missing prompt after the command')
      const row = document.createRange()
      row.setStart(node, 0)
      row.setEnd(node, text.length)
      return row.getBoundingClientRect().top
    }, after[0])
    const paneTop = await scroll.evaluate((node) => node.getBoundingClientRect().top + node.clientTop)
    await scroll.evaluate((node, by) => { node.scrollTop += by }, (await rowTop()) - paneTop - 4)
    const top = await rowTop()
    expect(Math.abs(top - paneTop - 4)).toBeLessThanOrEqual(1)
    const picture = (stage: string) => page.screenshot({
      path: screenshotPath(['output-expanded', surface, stage, test.info().project.name].join('-'))
    })
    await picture('compact')
    await held.evaluate((read) => read.release())
    const refreshed = [...after, refresh].join('\n')
    await expect.poll(shown).toBe(compact + refreshed)
    await expect(scroll.getByRole('button', { name: 'Hide 41 earlier versions' })).toHaveAttribute('aria-expanded', 'true')
    expect(Math.abs((await rowTop()) - top)).toBeLessThanOrEqual(1)

    const versions = page.getByRole('button', { name: 'All versions' })
    await versions.tap()
    await expect(versions).toHaveAttribute('aria-pressed', 'true')
    expect(await output.textContent()).toBe(all + refreshed)
    await expect(scroll).toHaveAttribute('data-following', 'false')
    expect(Math.abs((await rowTop()) - top)).toBeLessThanOrEqual(1)
    await picture('all')

    await page.evaluate(({ session, tick }) => {
      window.krTestHost?.records.appendOutput(session, tick)
    }, { session, tick: frame(latest) })
    await page.getByRole('button', { name: 'Latest', exact: true }).tap()
    await expect.poll(() => output.textContent()).toBe(all + refreshed + '\n' + latest)
    await expect(scroll).toHaveAttribute('data-following', 'true')
    await expect.poll(() => scroll.evaluate((node) => Math.abs(node.scrollHeight - node.scrollTop - node.clientHeight)))
      .toBeLessThanOrEqual(1)
    expect(await rowTop()).toBeLessThan(paneTop)
  })
}
