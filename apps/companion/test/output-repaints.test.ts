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
