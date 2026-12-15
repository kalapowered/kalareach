import { platform } from 'node:os'

import { expect, test, type Page } from './page-errors'
import { screenshotPath } from './evidence'

const session = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const erase = '\r\u001b[K'
const colour = '\u001b[0m'.repeat(32)
const reset = '\r\r\u001b[0m\u001b[27m\u001b[24m\u001b[J'

function clocks(count: number): string[] {
  return Array.from({ length: count }, (_, tick) => {
    const two = (value: number) => String(value).padStart(2, '0')
    return `host ~ % ${two(Math.floor(tick / 120) % 24)}:${two(Math.floor(tick / 2) % 60)}:${tick % 2 === 0 ? '00' : '30'}`
  })
}

async function open(page: Page, surface: string, output: string) {
  await page.goto(`/harness.html?surface=${surface}&session=${session}`)
  await page.getByRole('tab', { name: 'Terminal' }).click()
  await page.evaluate(({ id, output }) => {
    const records = window.krTestHost?.records
    if (!records) throw new Error('Missing output records')
    records.forgetOutput(id, records.outputEnd(id))
    records.appendOutput(id, output)
  }, { id: session, output })
  await page.getByRole('button', { name: 'More keys and options' }).click()
  await page.getByTestId('tray-output').click()
  await expect(page.locator('.output-text')).toBeVisible()
}

async function atLiveEnd(page: Page) {
  const scroll = page.getByTestId('output-scroll')
  await scroll.evaluate(() => new Promise<void>((resolve) => {
    requestAnimationFrame(() => requestAnimationFrame(() => resolve()))
  }))
  await expect(scroll).toHaveAttribute('data-following', 'true')
  await expect.poll(() => scroll.evaluate((node) => Math.abs(node.scrollHeight - node.clientHeight - node.scrollTop)))
    .toBeLessThanOrEqual(1)
  await expect(page.getByRole('button', { name: 'Latest', exact: true })).toHaveCount(0)
}

async function targets(page: Page, target: number, toolsOnly = false) {
  const area = toolsOnly ? page.locator('.ms-output-tools') : page.getByTestId('retained-output')
  const controls = area.getByRole('button')
  const values = await controls.evaluateAll((buttons) => buttons.map((button) => {
    const { width, height, left, top } = button.getBoundingClientRect()
    const hit = (x: number, y: number) => button.contains(document.elementFromPoint(x, y))
    return {
      name: button.getAttribute('aria-label') ?? button.textContent,
      width, height,
      whole: [1, height / 2, height - 1].every((y) => hit(left + width / 2, top + y)) &&
        [1, width - 1].every((x) => hit(left + x, top + height / 2))
    }
  }))
  expect(values.length).toBeGreaterThanOrEqual(4)
  for (const value of values) {
    expect(value.width, String(value.name)).toBeGreaterThanOrEqual(target)
    expect(value.height, String(value.name)).toBeGreaterThanOrEqual(target)
    expect(value.whole, String(value.name)).toBe(true)
  }
}

for (const [surface, side] of [['ios', 'left'], ['android', 'right']] as const) {
  test(surface + ' reveals all five Zsh redraws with the clock on the ' + side, async ({ page }) => {
    await page.setViewportSize({ width: 360, height: 740 })
    await page.emulateMedia({ reducedMotion: 'reduce' })
    const mark = '\u001b[1m\u001b[7m%\u001b[27m\u001b[1m\u001b[0m' + ' '.repeat(79) + '\r '
    const prefix = '%' + ' '.repeat(79) + '\n \n'
    const stamps = ['09:00:00', '09:00:30', '09:01:00', '09:01:30', '09:02:00']
    const versions = stamps.map((time) => side === 'left' ? 'fixture ~ % ' + time + ' > ' : 'fixture ~ % > ' + time)
    const frames = stamps.map((time, i) => {
      const row = side === 'left' ? versions[i] + '\u001b[K' : 'fixture ~ % > \u001b[K\u001b[57C' + time + '\u001b[65D'
      return reset + row + (i === 0 ? '\u001b[?2004h' : '')
    })
    await open(page, surface, mark + frames.join(''))
    const reveal = page.getByRole('button', { name: 'Show 4 earlier versions' })
    await expect(reveal).toHaveAttribute('aria-expanded', 'false')
    const output = page.locator('.output-text')
    const shown = async () => (await output.locator('[data-after]').allTextContents()).join('')
    expect(await shown()).toBe(prefix + versions[4])
    await atLiveEnd(page)
    await reveal.focus()
    await reveal.press('Enter')
    const hide = page.getByRole('button', { name: 'Hide 4 earlier versions' })
    await expect(hide).toBeFocused()
    await expect(hide).toHaveAttribute('aria-expanded', 'true')
    expect(await shown()).toBe(prefix + versions.join('\n'))
    await hide.press('Space')
    await expect(reveal).toBeFocused()
    await atLiveEnd(page)
    let result = ''
    if (side === 'left') {
      const submitted = 'p\bprint -r -- FIXED_COMPLETE\u001b[?2004l\r\r\nFIXED_COMPLETE\r\n' +
        mark + frames[4] + '\u001b[?2004h'
      await page.evaluate(({ id, submitted }) => {
        const records = window.krTestHost?.records
        if (!records) throw new Error('Missing output records')
        records.appendOutput(id, submitted)
      }, { id: session, submitted })
      result = 'pprint -r -- FIXED_COMPLETE\nFIXED_COMPLETE\n' + prefix + versions[4]
      await expect.poll(shown).toBe(prefix + versions[4] + result)
      await expect(reveal).toBeFocused()
      await atLiveEnd(page)
    }
    await page.screenshot({ path: screenshotPath('output-zsh-' + side + '-' + test.info().project.name) })
    await page.getByRole('button', { name: 'All versions' }).click()
    expect(await output.textContent()).toBe(prefix + versions.join('\n') + result)
  })
}

test.describe('live phone output', () => {
  test.use({ hasTouch: true, reducedMotion: 'reduce', viewport: { width: 360, height: 740 } })

  for (const surface of ['ios', 'android']) {
    test(surface + ' follows Zsh output after one tap on Latest during a live read', async ({ page }) => {
      const files = Array.from({ length: 80 }, (_, i) => 'file ' + (i + 1) + ' OK')
      const progress = ['Indexing 10%', 'Indexing 50%', 'Indexing 100%']
      const log = (updates: string[]) => [...files.slice(0, 40), ...updates, ...files.slice(40)]
      const prompts = ['09:00:00', '09:00:30', '09:01:00', '09:01:30'].map((time) => 'work ' + time + ' % ')
      const frame = (prompt: string) => reset + prompt + '\u001b[K'
      const redraws = prompts.map((prompt, i) => frame(prompt) + (i === 0 ? '\u001b[?2004h' : '')).join('')
      const partial = 'work 09:02:'
      await open(page, surface, log([progress.join(erase)]).join('\r\n') + redraws + reset + partial)
      const scroll = page.getByTestId('output-scroll')
      const output = page.locator('.output-text')
      const progressButton = page.getByRole('button', { name: 'Show 2 earlier versions' })
      const shown = async () => (await output.locator('[data-after]').allTextContents()).join('')
      const compact = [...log(progress.slice(-1)), prompts[3], partial].join('\n')
      await expect.poll(shown).toBe(compact)
      await expect(page.getByRole('button', { name: 'Show 3 earlier versions' })).toBeInViewport()
      await atLiveEnd(page)

      // Hold the next live reply until the reader has scrolled back to the progress line.
      const scrollBack = async (chunk: string) => {
        const held = await page.evaluateHandle(({ id, chunk }) => {
          const host = window.krTestHost
          if (!host) throw new Error('Missing output records')
          host.records.appendOutput(id, chunk)
          return host.hold('historyPage')
        }, { id: session, chunk })
        await expect.poll(() => held.evaluate((read) => read.count)).toBe(1)
        await progressButton.scrollIntoViewIfNeeded()
        await expect(scroll).toHaveAttribute('data-following', 'false')
        await expect(progressButton).toBeInViewport()
        return held
      }
      const prompt = 'work 09:02:30 % '
      const first = await scrollBack(frame(prompt))
      const top = () => progressButton.evaluate((button) => button.getBoundingClientRect().top)
      const before = await top()
      await first.evaluate((read) => read.release())
      await expect.poll(shown).toBe(compact + '\n' + prompt)
      await expect(scroll).toHaveAttribute('data-following', 'false')
      expect(Math.abs((await top()) - before)).toBeLessThanOrEqual(1)
      await scroll.evaluate((node) => { node.scrollTop = node.scrollHeight })
      await atLiveEnd(page)

      // The command is in flight. Its result arrives while the reader is away and needs another read.
      const second = await scrollBack('print done\u001b[?2004l\r\r\n')
      await page.evaluate((id) => window.krTestHost?.records.appendOutput(id, 'done\r\n'), session)
      await page.getByRole('button', { name: 'Latest', exact: true }).tap()
      await second.evaluate((read) => read.release())
      const command = '\n' + prompt + 'print done\n'
      await expect.poll(shown).toContain(compact + command)
      await expect(scroll, 'One tap on Latest resumes following after the live reply')
        .toHaveAttribute('data-following', 'true')
      const result = command + 'done\n'
      await expect.poll(shown).toBe(compact + result)
      await atLiveEnd(page)
      await page.screenshot({ path: screenshotPath('output-latest-' + surface + '-' + test.info().project.name) })
      await page.getByRole('button', { name: 'All versions' }).tap()
      expect(await output.textContent()).toBe([...log(progress), ...prompts, partial].join('\n') + result)
    })
  }
})

for (const [surface, width, height, target] of [['ios', 390, 844, 44], ['android', 360, 740, 48]] as const) {
  test(`${surface} keeps a printed clock across three pages and reveals each version`, async ({ page, browserName }) => {
    await page.setViewportSize({ width, height })
    await page.emulateMedia({ reducedMotion: 'reduce' })
    const versions = clocks(960)
    const printed = versions.join(erase + colour)
    expect(printed.length).toBeGreaterThan(2 * 65536)
    expect(printed.length).toBeLessThan(3 * 65536)
    await open(page, surface, 'result\n' + printed)
    const scroll = page.getByTestId('output-scroll')
    const reveal = page.getByRole('button', { name: 'Show 959 earlier versions' })
    await expect(reveal).toBeVisible()
    await expect(scroll).toContainText('result')
    await expect(scroll).toContainText(versions[959])
    await expect(scroll).not.toContainText(versions[0])
    await expect(page.getByTestId('output-gap')).toBeVisible()
    const pages = scroll.locator('[data-from]')
    await expect(pages).toHaveCount(3)
    const cursors = () => pages.evaluateAll((nodes) => nodes.map((node) => node.getAttribute('data-from')))
    const before = await cursors()
    expect((await reveal.boundingBox())?.height ?? 0).toBeGreaterThanOrEqual(target)
    await targets(page, target)
    await page.screenshot({ path: screenshotPath(`output-compact-${surface}-${test.info().project.name}`) })
    await reveal.focus()
    await reveal.press('Enter')
    const hide = page.getByRole('button', { name: 'Hide 959 earlier versions' })
    await expect(hide).toBeFocused()
    await expect(hide).toHaveAttribute('aria-expanded', 'true')
    await expect(hide).toBeInViewport()
    await expect(scroll).toHaveAttribute('data-following', 'false')
    expect(await scroll.textContent()).toContain(versions.join('\n'))
    await hide.press('Space')
    await expect(reveal).toBeFocused()
    await atLiveEnd(page)
    const all = page.getByRole('button', { name: 'All versions' })
    await all.focus()
    await all.press('Enter')
    await expect(all).toBeFocused()
    await atLiveEnd(page)
    expect(await page.locator('.output-text').textContent()).toBe('result\n' + versions.join('\n'))
    expect(await cursors()).toEqual(before)
    await page.setViewportSize({ width: 320, height: 568 })
    await page.evaluate(() => { document.documentElement.style.fontSize = '200%' })
    await atLiveEnd(page)
    await page.getByRole('button', { name: 'Compact' }).click()
    await expect(reveal).toBeVisible()
    await atLiveEnd(page)
    expect(await scroll.evaluate((node) => node.scrollWidth - node.clientWidth)).toBeLessThanOrEqual(1)
    expect(await scroll.evaluate((node) => node.clientHeight)).toBeGreaterThan(target)
    await targets(page, target)
    await page.screenshot({ path: screenshotPath(`output-large-${surface}-${test.info().project.name}`) })
    await page.setViewportSize({ width: 320, height: 720 })
    await page.evaluate(() => { document.documentElement.style.fontSize = '312%' })
    await atLiveEnd(page)
    await targets(page, target)
    await page.screenshot({ path: screenshotPath(`output-largest-${surface}-${test.info().project.name}`) })
    await page.setViewportSize({ width: 280, height: 844 })
    await atLiveEnd(page)
    await expect(reveal).toHaveAttribute('aria-expanded', 'false')
    await expect(scroll).toContainText(versions[959])
    await expect(scroll).not.toContainText(versions[0])
    expect(await cursors()).toEqual(before)
    expect(await scroll.evaluate((node) => node.scrollWidth - node.clientWidth)).toBeLessThanOrEqual(1)
    expect(await scroll.evaluate((node) => node.clientHeight)).toBeGreaterThan(target)
    await targets(page, target)
    await page.screenshot({ path: screenshotPath(`output-narrow-${surface}-${test.info().project.name}`) })
    await page.setViewportSize({ width: 844, height: 390 })
    await atLiveEnd(page)
    await page.setViewportSize({ width: 320, height: 720 })
    await atLiveEnd(page)
    const compact = page.getByRole('button', { name: 'Compact' })
    const close = page.getByTestId('close-output')
    const option = browserName === 'webkit' && platform() === 'darwin' ? 'Alt+' : ''
    await compact.focus()
    for (const control of [all, close, scroll, reveal]) {
      await page.keyboard.press(option + 'Tab')
      await expect(control).toBeFocused()
    }
    for (const control of [scroll, close, all, compact]) {
      await page.keyboard.press(option + 'Shift+Tab')
      await expect(control).toBeFocused()
    }
    await close.click()
    await expect(scroll).toHaveCount(0)
  })
}

test('a short compact window moves beyond the fill only on request', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 })
  // A clock alone repeats after 2880 updates. Keep the width and the same page cuts.
  const versions = clocks(4400).map((clock, i) => clock.replace('host', i < 2880 ? 'day1' : 'day2'))
  await open(page, 'ios', versions.join(erase + colour))
  const scroll = page.getByTestId('output-scroll')
  const pages = scroll.locator('[data-from]')
  await expect(pages).toHaveCount(8)
  await expect(scroll).toContainText(versions[4399])
  await expect(scroll).toHaveAttribute('data-following', 'true')
  const head = () => pages.first().getAttribute('data-from')
  const initial = await head()
  expect(initial).not.toBeNull()
  expect(await scroll.evaluate((node) => node.scrollHeight - node.clientHeight)).toBe(0)
  await page.getByRole('button', { name: 'Older', exact: true }).click()
  await expect.poll(head).toBe(String(BigInt(initial ?? '0') - 65536n))
  await expect(scroll).toHaveAttribute('data-following', 'false')
  // The page ends inside an erase. The incomplete run must stay unfolded.
  await expect(scroll).toContainText(versions[4399 - 2880])
  await expect(scroll).toContainText(versions[3959])
  await expect(scroll).not.toContainText(versions[4399])
  await page.getByRole('button', { name: 'Newer', exact: true }).click()
  // A newer read can stop at the edge of the host's resident memory.
  const latest = page.getByRole('button', { name: 'Latest', exact: true })
  await expect.poll(head).toBe(initial)
  await latest.click()
  await expect(scroll).toContainText(versions[4399])
  await expect(scroll).toHaveAttribute('data-following', 'true')
})

test('an aligned full window stays compact and pages only by request', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 })
  const versions = clocks(4400).map((clock, i) => clock.replace('host', String(i).padStart(4, '0')) + ' % ')
  const printed = versions.map((version) => erase + '\u001b[0m'.repeat(26) + version).join('')
  expect(printed.length).toBe(4400 * 128)
  await open(page, 'ios', printed)
  const scroll = page.getByTestId('output-scroll')
  const pages = scroll.locator('[data-from]')
  await expect(pages).toHaveCount(8)
  const initial = BigInt((await pages.first().getAttribute('data-from')) ?? '0')
  const show = page.getByRole('button', { name: 'Show 4095 earlier versions' })
  await expect(show).toBeVisible()
  await targets(page, 44)
  await expect(scroll).toContainText(versions[4399])
  await page.getByRole('button', { name: 'Older', exact: true }).click()
  // Older reaches the grant boundary and drops one full page at the live end.
  await expect(pages.first()).toHaveAttribute('data-from', String(initial - 304n * 128n))
  await expect(pages).toHaveCount(8)
  await expect(scroll).toContainText(versions[3887])
  await expect(scroll).not.toContainText(versions[4399])
  await expect(page.getByRole('button', { name: 'Show 3887 earlier versions' })).toBeVisible()
  expect(await scroll.evaluate((node) => node.scrollHeight - node.clientHeight)).toBe(0)
  await expect(scroll).toHaveAttribute('data-following', 'false')
  await page.setViewportSize({ width: 320, height: 720 })
  await page.evaluate(() => { document.documentElement.style.fontSize = '312%' })
  for (const name of ['Older', 'Newer', 'Latest']) {
    const control = page.getByRole('button', { name, exact: true })
    await expect(control.locator('svg')).toBeVisible()
    await expect(control.locator('span')).toBeHidden()
  }
  await targets(page, 44, true)
  await expect(scroll).toHaveAttribute('data-following', 'false')
  await expect(pages.first()).toHaveAttribute('data-from', String(initial - 304n * 128n))
  await page.screenshot({ path: screenshotPath(`output-pages-${test.info().project.name}`) })
  await page.getByRole('button', { name: 'Latest', exact: true }).click()
  await expect(scroll).toContainText(versions[4399])
  await expect(scroll).toHaveAttribute('data-following', 'true')
})

test('a mode change keeps a visible source character between two groups', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 })
  const group = clocks(100).join(erase)
  const rows = 'unchanged\n'.repeat(60)
  await open(page, 'ios', `${group}\n${rows}marker\n${rows}${group}`)
  const scroll = page.getByTestId('output-scroll')
  const marker = () => scroll.evaluate((node) => {
    const walker = document.createTreeWalker(node, NodeFilter.SHOW_TEXT)
    for (let next = walker.nextNode(); next; next = walker.nextNode()) {
      const index = next.textContent?.indexOf('marker') ?? -1
      if (index < 0) continue
      const range = document.createRange()
      range.setStart(next, index)
      range.setEnd(next, index + 1)
      return range.getBoundingClientRect().top - node.getBoundingClientRect().top
    }
    throw new Error('Missing marker')
  })
  await scroll.evaluate((node, by) => { node.scrollTop += by }, (await marker()) - 2)
  await expect(scroll).toHaveAttribute('data-following', 'false')
  const before = await marker()
  for (const name of ['All versions', 'Compact']) {
    await page.getByRole('button', { name, exact: true }).click()
    expect(Math.abs((await marker()) - before)).toBeLessThanOrEqual(2)
  }
  await page.getByRole('button', { name: 'Close the output' }).click()
  await page.getByRole('button', { name: 'More keys and options' }).click()
  await page.getByTestId('tray-output').click()
  await expect(scroll).toHaveAttribute('data-following', 'false')
  expect(Math.abs((await marker()) - before)).toBeLessThanOrEqual(2)
})

test('Android Back closes Settings and Output in turn and keeps the reading position', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 })
  await page.emulateMedia({ reducedMotion: 'reduce' })
  await open(page, 'android', 'begin\n' + clocks(100).join(erase) + '\nend')
  const all = page.getByRole('button', { name: 'All versions' })
  await all.press('Enter')
  await atLiveEnd(page)
  const scroll = page.getByTestId('output-scroll')
  await scroll.evaluate((node) => { node.scrollTop = (node.scrollHeight - node.clientHeight) / 2 })
  await expect(scroll).toHaveAttribute('data-following', 'false')
  const position = () => scroll.evaluate((node) => node.scrollTop)
  const before = await position()
  expect(before).toBeGreaterThan(0)

  // The stack commits each Back before it returns. Read the pane or the destination of the session's Back.
  const back = () => page.evaluate(() => {
    window.krTestHost?.pressBack()
    return document.querySelector<HTMLElement>('.m-session')?.dataset.pane ?? document.querySelector('h1')?.textContent
  })
  const settings = page.getByRole('button', { name: 'Settings' })
  await settings.press('Enter')
  await expect(page.getByTestId('sheet')).toHaveAttribute('data-presentation', 'here')
  expect(await back()).toBe('output')
  await expect(page.getByTestId('sheet')).toHaveCount(0)
  await expect(settings).toBeFocused()
  await expect(all).toHaveAttribute('aria-pressed', 'true')
  expect(await position()).toBe(before)

  await all.focus()
  expect(await back(), 'Back from Output keeps the session open').toBe('terminal')
  await expect(scroll).toHaveCount(0)
  await expect(page.locator('.ms-view')).toBeFocused()
  const more = page.getByRole('button', { name: 'More keys and options' })
  await expect(more).toHaveAttribute('aria-expanded', 'false')
  await more.click()
  await page.getByTestId('tray-output').click()
  await expect(all).toHaveAttribute('aria-pressed', 'true')
  await expect(scroll).toHaveAttribute('data-following', 'false')
  expect(Math.abs((await position()) - before)).toBeLessThanOrEqual(1)

  await page.getByTestId('close-output').click()
  await expect(scroll).toHaveCount(0)
  expect(await back()).toBe('Sessions')
  expect(await page.evaluate(() => window.krTestHost?.appLeft.count)).toBe(0)
})

test('Android Back keeps the inline version and the same session after rotation', async ({ page }) => {
  await page.setViewportSize({ width: 412, height: 915 })
  await page.emulateMedia({ reducedMotion: 'reduce' })
  const versions = clocks(100)
  await open(page, 'android', 'begin\n' + versions.join(erase) + '\nend')
  const opening = () => page.evaluate((id) => window.krTestHost?.standings.tokenOf(id), session)
  const original = await opening()
  expect(original).toBeDefined()
  const back = () => page.evaluate(() => window.krTestHost?.pressBack())
  const scroll = page.getByTestId('output-scroll')
  const hide = page.getByRole('button', { name: 'Hide 99 earlier versions' })
  await page.getByRole('button', { name: 'Show 99 earlier versions' }).press('Enter')
  await expect(hide).toBeFocused()
  const portrait = await scroll.evaluate((node) => node.clientHeight)
  await page.setViewportSize({ width: 915, height: 412 })
  await expect.poll(() => scroll.evaluate((node) => node.clientHeight)).toBeLessThan(portrait)
  await expect(hide).toBeFocused()

  // Read a particular clock line inside the expanded group, away from both ends.
  const lineTop = () => scroll.evaluate((node, clock) => {
    const text = node.querySelector('[data-version]')?.firstChild
    if (!(text instanceof Text)) throw new Error('Missing earlier versions')
    const start = text.data.indexOf(clock)
    if (start < 0) throw new Error('Missing clock line')
    const range = document.createRange()
    range.setStart(text, start)
    range.setEnd(text, start + clock.length)
    return range.getBoundingClientRect().top - node.getBoundingClientRect().top
  }, versions[50])
  await scroll.evaluate((node, by) => { node.scrollTop += by }, (await lineTop()) - 12)
  await expect(scroll).toHaveAttribute('data-following', 'false')
  const before = await lineTop()
  expect(Math.abs(before - 12)).toBeLessThanOrEqual(1)

  const settings = page.getByRole('button', { name: 'Settings' })
  await settings.press('Enter')
  await expect(page.getByRole('dialog', { name: 'Settings' })).toHaveAttribute('data-presentation', 'here')
  await back()
  await expect(page.getByTestId('sheet')).toHaveCount(0)
  await expect(settings).toBeFocused()
  await scroll.focus()
  await expect(scroll).toBeFocused()
  expect(Math.abs((await lineTop()) - before)).toBeLessThanOrEqual(1)

  const more = page.getByRole('button', { name: 'More keys and options' })
  const backToTerminal = async () => {
    await back()
    await expect(scroll).toHaveCount(0)
    await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
    await expect(page.locator('.ms-view')).toBeFocused()
    await expect(more).toHaveAttribute('aria-expanded', 'false')
    expect(await opening()).toBe(original)
  }
  await backToTerminal()
  await more.press('Enter')
  await page.getByTestId('tray-output').press('Enter')
  await expect(hide).toHaveAttribute('aria-expanded', 'true')
  await expect(scroll).toHaveAttribute('data-following', 'false')
  expect(Math.abs((await lineTop()) - before)).toBeLessThanOrEqual(1)
  await page.screenshot({ path: screenshotPath(`output-back-rotated-${test.info().project.name}`) })
  await backToTerminal()

  await back()
  await expect(page.getByRole('heading', { level: 1, name: 'Sessions' })).toBeVisible()
  await expect.poll(opening).toBeUndefined()
  const actions = await page.evaluate((token) => {
    const host = window.krTestHost
    return {
      leaves: host?.standings.leaves.filter((item) => item.opening === token).length,
      closes: host?.standings.carried.filter((call) => call.command === 'sessionClose').length,
      exits: host?.appLeft.count
    }
  }, original)
  expect(actions).toEqual({ leaves: 1, closes: 0, exits: 0 })
})

test('Cancel and Android Back keep the expanded Output line after a close question', async ({ page }) => {
  await page.setViewportSize({ width: 360, height: 740 })
  await page.emulateMedia({ reducedMotion: 'reduce' })
  const versions = clocks(100)
  await open(page, 'android', 'begin\n' + versions.join(erase) + '\nend')
  const opening = await page.evaluate((id) => window.krTestHost!.standings.tokenOf(id), session)
  expect(opening).toBeDefined()
  const scroll = page.getByTestId('output-scroll')
  await scroll.getByRole('button', { name: 'Show 99 earlier versions' }).press('Enter')
  const expanded = scroll.getByRole('button', { name: 'Hide 99 earlier versions' })
  await expect(expanded).toBeFocused()
  await expect(scroll).toHaveAttribute('data-following', 'false')
  await expect(page.getByRole('tab', { name: 'Terminal' })).toHaveAttribute('aria-selected', 'true')
  await page.evaluate(async () => { await document.fonts.ready })

  // Track a particular earlier clock reading. The same scroll offset could show a different line.
  const line = () => scroll.evaluate((node, clock) => {
    const part = node.querySelector('[data-version]')
    const text = part?.firstChild
    if (!part || !(text instanceof Text)) throw new Error('Missing expanded output')
    const start = text.data.indexOf(clock)
    if (start < 0) throw new Error('Missing earlier clock reading')
    const range = document.createRange()
    range.setStart(text, start)
    range.setEnd(text, start + clock.length)
    const box = range.getBoundingClientRect()
    const pane = node.getBoundingClientRect()
    return {
      version: part.getAttribute('data-version'),
      top: box.top - pane.top,
      visible: box.top >= pane.top && box.bottom <= pane.bottom &&
        part.contains(document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2))
    }
  }, versions[50])
  await scroll.evaluate((node, by) => { node.scrollTop += by }, (await line()).top - 12)
  const before = await line()
  expect(before.visible).toBe(true)
  expect(Math.abs(before.top - 12)).toBeLessThanOrEqual(1)
  const back = () => page.evaluate(() => window.krTestHost!.pressBack())
  const actions = page.getByRole('button', { name: 'Session actions' })
  for (const step of ['Cancel', 'Back', 'reopen'] as const) {
    if (step === 'reopen') {
      await back()
      await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'terminal')
      await expect(scroll).toHaveCount(0)
      await expect(page.locator('.ms-view')).toBeFocused()
      await page.getByRole('button', { name: 'More keys and options' }).press('Enter')
      await page.getByTestId('tray-output').press('Enter')
    } else {
      await actions.press('Enter')
      const list = page.getByRole('dialog', { name: 'Session actions' })
      await expect(list).toHaveAttribute('data-presentation', 'here')
      await list.getByTestId('close-session-action').press('Enter')
      const question = page.getByRole('dialog', { name: 'Close this session?' })
      const cancel = question.getByRole('button', { name: 'Cancel', exact: true })
      await expect(cancel).toBeFocused()
      await expect(cancel).toBeInViewport({ ratio: 1 })
      await expect(question.getByTestId('close-session-confirm')).toBeEnabled()
      if (step === 'Cancel') await cancel.click()
      else await back()
      await expect(page.getByTestId('sheet')).toHaveCount(0)
      await expect(actions).toBeFocused()
    }
    await expect(page.locator('.m-session')).toHaveAttribute('data-pane', 'output')
    await expect(expanded).toHaveAttribute('aria-expanded', 'true')
    await expect(scroll).toHaveAttribute('data-following', 'false')
    const current = await line()
    expect(current.version, step).toBe(before.version)
    expect(current.visible, step).toBe(true)
    expect(Math.abs(current.top - before.top), step).toBeLessThanOrEqual(1)
    expect(await page.evaluate((id) => window.krTestHost!.standings.tokenOf(id), session)).toBe(opening)
    await page.screenshot({ path: screenshotPath(`output-close-${step}-${test.info().project.name}`) })
  }
  const effects = await page.evaluate((token) => {
    const host = window.krTestHost!
    return {
      leaves: host.standings.leaves.filter((item) => item.opening === token).length,
      closes: host.standings.carried.filter((call) => call.command === 'sessionClose').length,
      exits: host.appLeft.count,
      launches: host.launches.length,
      submissions: host.submissions,
      inputs: host.terminalViews.flatMap((view) => view.inputs)
    }
  }, opening)
  expect(effects).toEqual({ leaves: 0, closes: 0, exits: 0, launches: 0, submissions: 0, inputs: [] })
})

test('a keyboard mode change preserves a selected earlier version and its place', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 })
  const versions = clocks(100)
  await open(page, 'ios', 'begin\n' + versions.join(erase) + '\nend')
  await page.getByRole('button', { name: 'All versions' }).click()
  const compact = page.getByRole('button', { name: 'Compact' })
  await compact.focus()
  const scroll = page.getByTestId('output-scroll')
  await scroll.evaluate((node, value) => {
    const text = node.querySelector('[data-version]')?.firstChild
    if (!(text instanceof Text)) throw new Error('Missing earlier versions')
    const start = text.data.indexOf(value)
    const selection = window.getSelection()
    selection?.setBaseAndExtent(text, start, text, start + value.length)
    node.scrollTop += (selection?.getRangeAt(0).getBoundingClientRect().top ?? 0) - node.getBoundingClientRect().top - 4
  }, versions[50])
  await expect(scroll).toHaveAttribute('data-following', 'false')
  const selected = () => page.evaluate(() => window.getSelection()?.toString())
  const top = () => page.evaluate(() => window.getSelection()?.getRangeAt(0).getBoundingClientRect().top ?? 0)
  expect(await selected()).toBe(versions[50])
  const before = await top()
  await compact.press('Enter')
  await expect(compact).toBeFocused()
  await expect(page.getByRole('button', { name: 'Hide 99 earlier versions' })).toBeVisible()
  expect(await selected()).toBe(versions[50])
  expect(Math.abs((await top()) - before)).toBeLessThanOrEqual(2)
})
