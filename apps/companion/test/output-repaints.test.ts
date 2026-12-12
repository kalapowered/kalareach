import { describe, expect, it } from 'vitest'
import { compactRuns, OUTPUT_PAGE_BYTES, OUTPUT_WINDOW_BYTES, textOfPages, type OutputPage } from '../src/model/output'

const bytes = (text: string) => new TextEncoder().encode(text)
const erase = '\r\u001b[K'
const three = ['a', 'b', 'c'].join(erase)

function page(bytes: Uint8Array, from = 0n): OutputPage {
  return { from: String(from), next: String(from + BigInt(bytes.length)), bytes }
}

function windowOf(text: string) {
  const source = bytes(text)
  const pages = []
  for (let i = 0; i < source.length; i += OUTPUT_PAGE_BYTES) {
    pages.push(page(source.slice(i, i + OUTPUT_PAGE_BYTES), BigInt(i)))
  }
  return pages
}

describe('retained output versions (KR-REQ-13.15)', () => {
  it('indexes four clocks at every byte boundary without changing page text', () => {
    const from = 9007199254740993n
    const versions = ['00', '01', '02', '03'].map((second) => 'user@host ~ % 10:00:' + second)
    const prefix = '𐐀 é\r\n'
    const source = bytes(prefix + versions.join(erase + '\u001b[1m') + '\u001b[0m\r\nerror')
    const key = String(from + BigInt(bytes(prefix + versions[0]).length))
    const lastKey = String(from + BigInt(bytes(prefix + versions.slice(0, 3).join(erase + '\u001b[1m')).length))
    const raw = '𐐀 é\n' + versions.join('\n') + '\nerror'
    function check(pages: OutputPage[]) {
      expect(textOfPages(pages, true).join('')).toBe(raw)
      expect(compactRuns(pages, true)).toEqual([
        { key, lastKey, start: 5, last: raw.lastIndexOf('user'), end: raw.indexOf('\nerror'), count: 4 }
      ])
      expect(textOfPages(pages, true).join('')).toBe(raw)
    }
    for (let i = 0; i <= source.length; i += 1) {
      check([page(source.slice(0, i), from), page(source.slice(i), from + BigInt(i))])
    }
    check(Array.from(source, (value, i) => page(Uint8Array.of(value), from + BigInt(i))))
  })

  it('keeps errors beside separate groups and counts errors inside a repaint', () => {
    const stream = 'error\none\r\u001b[2Kerror\r\u001b[0Kok\r\nerror\n' + three
    const pages = windowOf(stream)
    const raw = textOfPages(pages, true).join('')
    const runs = compactRuns(pages, true)
    expect(runs?.map(({ start, last, end, count }) => [raw.slice(start, last), raw.slice(last, end), count])).toEqual([
      ['one\nerror\n', 'ok', 3],
      ['a\nb\n', 'c', 3]
    ])
    expect(raw).toBe('error\none\nerror\nok\nerror\na\nb\nc')
  })

  it('keeps short, blank and uncertain lines intact', () => {
    for (const separator of [
      '\r', '\r\n', '\n', '\r \r', '\u001b[K\r', '\r\u001b[1K', '\r\u001b[J',
      '\r\u001b[1A\u001b[K', '\r\u001b[4C\u001b[K', '\r\u001b[?25l\u001b[K',
      '\r\u001b]0;title\u0007\u001b[K', '\r\u001b[!m\u001b[K', '\r' + erase,
      '\u0000' + erase, '\t' + erase, '\b' + erase, '\u0085' + erase
    ]) {
      expect(compactRuns(windowOf('ERROR' + separator + 'b' + erase + 'ok'), true)).toEqual([])
    }
    for (const text of [
      'error' + erase + 'ok',
      'a' + erase + '   ' + erase + 'c',
      'a' + erase + '\u200b' + erase + 'c',
      three + '\u001b[',
      three + erase
    ]) {
      expect(compactRuns(windowOf(text), true)).toEqual([])
    }
  })

  it('does not group malformed or unfinished UTF-8', () => {
    for (const byte of [0xff, 0xe2]) {
      expect(compactRuns([page(Uint8Array.of(...bytes(three), byte))], true)).toEqual([])
    }
  })

  it('leaves out the cut prefix and indexes only complete loaded versions', () => {
    const pages = windowOf('cut' + erase + three)
    expect(textOfPages(pages, false).join('')).toBe('a\nb\nc')
    expect(compactRuns(pages, false)).toEqual([{ start: 0, last: 4, end: 5, count: 3, key: '8', lastKey: '13' }])
    expect(compactRuns(windowOf(three), false)).toEqual([])
    expect(compactRuns(windowOf('cut\r\n' + three), false)).toEqual([
      { start: 0, last: 4, end: 5, count: 3, key: '6', lastKey: '11' }
    ])
  })

  it('shows a fragment at the oldest accessible byte and groups only after the next erase', () => {
    expect(compactRuns([page(bytes(three), 100n)], true)).toEqual([])
    const pages = [page(bytes('cut' + erase + three), 100n)]
    expect(compactRuns(pages, true)).toEqual([{ start: 4, last: 8, end: 9, count: 3, key: '108', lastKey: '113' }])
    expect(textOfPages(pages, true).join('')).toBe('cut\na\nb\nc')
  })

  it('never joins versions over a missing page or across a new access boundary', () => {
    const first = page(bytes('a' + erase))
    const rest = page(bytes('b' + erase + 'c'), 10n)
    expect(compactRuns([first, rest], true)).toEqual([])
    expect(compactRuns([rest], false)).toEqual([])
  })

  it('represents a full window of repaints with a single range', () => {
    const repeats = Math.floor((OUTPUT_WINDOW_BYTES - 1) / 5)
    const text = 'a' + (erase + 'b').repeat(repeats)
    const pages = windowOf(text.padEnd(OUTPUT_WINDOW_BYTES))
    expect(compactRuns(pages, true)).toEqual([
      {
        key: '1', lastKey: String(1 + (repeats - 1) * 5),
        start: 0, last: 2 * repeats, end: 2 * repeats + 1 + OUTPUT_WINDOW_BYTES - text.length, count: repeats + 1
      }
    ])
  })

  it('retains exactly 2048 groups and signals overflow for one more', () => {
    const full = (three + '\n').repeat(2048)
    expect(compactRuns(windowOf(full), true)).toHaveLength(2048)
    expect(compactRuns(windowOf(full + three), true)).toBeNull()
    expect(compactRuns(windowOf(full + three + '\n'), true)).toBeNull()
  })
})

describe('Zsh line editor redraws', () => {
  const reset = '\r\r\u001b[0m\u001b[27m\u001b[24m\u001b[J'
  const el = '\u001b[K'
  const paste = '\u001b[?2004h'
  const mark = '\u001b[1m\u001b[7m%\u001b[27m\u001b[1m\u001b[0m' + ' '.repeat(79) + '\r '
  const printedMark = '%' + ' '.repeat(79) + '\n \n'
  const stamps = ['09:00:00', '09:00:30', '09:01:00', '09:01:30', '09:02:00']
  const left = (text: string) => reset + text + el
  const right = (text: string, n = 57, m = 65) => left('fixture ~ % > ') + '\u001b[' + n + 'C' + text + '\u001b[' + m + 'D'
  const trio = left('one') + left('two') + left('three')

  // Zsh 5.9.2, xterm-256color, 80 columns. The first read on the left
  // ended between the two returns. An edit echoed D, backspace, DRAFT_KEEP.
  for (const scenario of ['left', 'right', 'prior', 'edit', 'submit']) {
    it('keeps the full ' + scenario + ' transcript at every byte split and on single-byte pages', () => {
      const from = 9007199254740993n
      const prior = scenario === 'prior' ? 'PRIOR_KEEP' : ''
      const edit = scenario === 'edit'
      const frames = stamps.map((stamp, i) => {
        const prompt = scenario === 'right' ? right(stamp) : left('fixture ~ % ' + stamp + ' > ' + (edit && i ? 'DRAFT_KEEP' : ''))
        return i === 0 ? prompt + paste + (edit ? 'D\bDRAFT_KEEP' : '') : prompt
      })
      const versions = stamps.map((stamp, i) => scenario === 'right'
        ? 'fixture ~ % > ' + stamp
        : 'fixture ~ % ' + stamp + ' > ' + (edit ? (i === 0 ? 'DDRAFT_KEEP' : 'DRAFT_KEEP') : ''))
      const submitted = scenario === 'submit'
        ? 'p\bprint -r -- FIXED_COMPLETE\u001b[?2004l\r\r\nFIXED_COMPLETE\r\n' + mark + frames[4] + paste
        : ''
      const result = scenario === 'submit'
        ? 'pprint -r -- FIXED_COMPLETE\nFIXED_COMPLETE\n' + printedMark + versions[4]
        : ''
      const source = bytes(prior + mark + frames.join('') + submitted)
      const prompts = prior + printedMark + versions.join('\n')
      const first = edit ? 1 : 0
      const prefix = prior + printedMark + (edit ? versions[0] + '\n' : '')
      const cursor = (i: number) => String(from + BigInt(bytes(prior + mark + frames.slice(0, i).join('')).length))
      const expected = {
        key: cursor(first + 1), lastKey: cursor(4), count: 5 - first,
        start: prefix.length, last: prompts.length - versions[4].length, end: prompts.length
      }
      function check(pages: OutputPage[]) {
        const runs = compactRuns(pages, true)
        expect(runs).toEqual([expected])
        const text = textOfPages(pages, true).join('')
        expect(text).toBe(prompts + result)
        const run = runs?.[0]
        expect(text.slice(0, run?.start) + text.slice(run?.last)).toBe(prefix + versions[4] + result)
      }
      for (let i = 0; i <= source.length; i += 1) {
        check([page(source.slice(0, i), from), page(source.slice(i), from + BigInt(i))])
      }
      check(Array.from(source, (value, i) => page(Uint8Array.of(value), from + BigInt(i))))
      for (let i = source.length - submitted.length; i < source.length; i += 1) {
        expect(compactRuns([page(source.slice(0, i), from)], true)).toEqual([expected])
      }
    })
  }

  it('keeps earlier groups as the next frame arrives one byte at a time', () => {
    for (const prompt of [left, right]) {
      const full = stamps.slice(0, 4).map((time) => prompt(time)).join('')
      const before = compactRuns(windowOf(full), true)
      expect(before?.map((run) => run.count)).toEqual([4])
      const next = prompt(stamps[4])
      for (let i = 0; i < next.length; i += 1) {
        expect(compactRuns(windowOf(full + next.slice(0, i)), true)).toEqual(before)
      }
      expect(compactRuns(windowOf(full + next), true)?.map((run) => run.count)).toEqual([5])
      for (const suffix of ['D\bDRAFT_KEEP', '\u001b[?2004l\r\noutput', '\r', '\n', '\u0000', '\u001b[A', '\u001b[']) {
        expect(compactRuns(windowOf(full + suffix), true)).toEqual(before)
      }
    }
  })

  it('requires three intact resets, each with exactly two returns and the measured escapes', () => {
    for (const boundary of [
      reset.slice(1), '\r' + reset, '\r\n' + reset.slice(1), '\r\u0000' + reset.slice(1),
      reset.replace('[27m', '[7m'), reset.replace('[0m', '[m'), reset.replace('[24m', ''),
      reset.replace('[J', '[0J'), reset.replace('[J', '[K'), reset.replace('[J', '[A')
    ]) {
      expect(compactRuns(windowOf(left('one') + boundary + 'two' + el + left('three')), true)).toEqual([])
    }
    expect(compactRuns(windowOf(left('one') + left('two')), true)).toEqual([])
    expect(compactRuns(windowOf('\u001b]0;' + trio + '\u0007'), true)).toEqual([])
  })

  it('keeps blanks, edits, partial frames, malformed bytes and other controls outside groups', () => {
    for (const middle of [
      ' ', '\u200b', '\u001b[31m ', 'x\u0000', 'x\u0085', 'x\t', 'x\b', 'x\r', 'x\r\n', 'x\n', 'x\u001b[2A',
      'x\u001b]0;title\u0007', 'x\u001b[!m', 'x\u001b[?31m', 'x\u001b[' + '1'.repeat(65) + 'm'
    ]) {
      expect(compactRuns(windowOf(left('one') + left(middle) + left('three')), true)).toEqual([])
    }
    for (const ending of ['', '\u001b[0K', '\u001b[2K', el + paste, el + 'input', el + '\u001b[?2004l', el + '\u0000']) {
      expect(compactRuns(windowOf(left('one') + reset + 'two' + ending + left('three')), true)).toEqual([])
    }
    for (const byte of [0xff, 0xe2]) {
      const damaged = Uint8Array.of(...bytes(left('one') + reset + 'two'), byte, ...bytes(el + left('three')))
      expect(compactRuns([page(damaged)], true)).toEqual([])
      expect(compactRuns([page(Uint8Array.of(...bytes(trio), byte))], true)).toEqual(compactRuns(windowOf(trio), true))
    }
    expect(compactRuns(windowOf(left('one') + paste + paste + left('two') + left('three')), true)).toEqual([])
  })

  it('requires stable, balanced and bounded right moves around nonblank ASCII', () => {
    for (const middle of [
      left('two'), right('        '), right('é2345678'), right('1234567'), right('12345678', 56, 64),
      right('123456789', 57, 66), right('12345678', 57, 64), right('12345678', 57, 66),
      right('12345678').replace('[57C', '[057C'), right('12345678').replace('[65D', '[065D'),
      right('12345678').replace('[57C', '[1;57C'), right('12345678').replace('[65D', '[65A')
    ]) {
      expect(compactRuns(windowOf(right(stamps[0]) + middle + right(stamps[2])), true)).toEqual([])
    }
    for (const n of [0, 2041, 10000]) {
      expect(compactRuns(windowOf(right('12345678', n, n + 8).repeat(3)), true)).toEqual([])
    }
    expect(compactRuns(windowOf(right('12345678', 2040, 2048).repeat(3)), true)?.[0].count).toBe(3)
    expect(compactRuns(windowOf(left('one') + left('two') + right(stamps[2])), true)).toEqual([])
  })

  it('keeps an edit and the last frame visible between separate groups on the same line', () => {
    const pages = windowOf('before' + trio + 'edit\bX' + left('four') + left('five') + left('six') + 'after')
    const raw = textOfPages(pages, true).join('')
    expect(raw).toBe('before\none\ntwo\nthreeeditX\nfour\nfive\nsixafter')
    const runs = compactRuns(pages, true)
    expect(runs?.map(({ start, last, end }) => [raw.slice(start, last), raw.slice(last, end)])).toEqual([
      ['one\ntwo\n', 'three'], ['four\nfive\n', 'six']
    ])
  })

  it('counts only complete frames within the window and separates byte keys from text offsets', () => {
    const first = left('𐐀\u001b[31m字\u001b[0m')
    const last = left('three') + left('four')
    const source = bytes('cut' + first + left('two') + last)
    const pages = [page(source, 100n)]
    const raw = '𐐀字\ntwo\nthree\nfour'
    expect(textOfPages(pages, false).join('')).toBe(raw)
    const key = 103n + BigInt(bytes(first).length)
    const lastKey = key + BigInt(bytes(left('two') + left('three')).length)
    expect(compactRuns(pages, false)).toEqual([
      { key: String(key), lastKey: String(lastKey), start: 0, last: raw.indexOf('four'), end: raw.length, count: 4 }
    ])
    const cut = page(source.slice(4), 104n)
    expect(compactRuns([cut], true)?.[0]).toEqual({
      key: String(key + BigInt(bytes(left('two')).length)), lastKey: String(lastKey),
      start: '𐐀字\n'.length + 1, last: raw.indexOf('four') + 1, end: raw.length + 1, count: 3
    })
    expect(compactRuns([page(bytes(first)), page(bytes(last), 100n)], true)).toEqual([])
    expect(compactRuns([page(bytes(last), 100n)], false)).toEqual([])
  })

  it('shares the limit with ordinary line erases and never overlaps them', () => {
    const pair = three + '\n' + trio + '\n'
    const pages = windowOf(pair.repeat(1024))
    const runs = compactRuns(pages, true)
    expect(runs).toHaveLength(2048)
    const raw = textOfPages(pages, true).join('')
    expect(runs?.map(({ start, last, end }) => [raw.slice(start, last), raw.slice(last, end)])).toEqual(
      Array.from({ length: 1024 }, () => [['a\nb\n', 'c'], ['one\ntwo\n', 'three']]).flat()
    )
    expect(compactRuns(windowOf(pair.repeat(1024) + trio), true)).toBeNull()
    expect(compactRuns(windowOf((trio + '\n').repeat(2049)), true)).toBeNull()
  })
})
