/**
 * Retained output, read a page at a time: the text it printed, and a window that moves both ways
 * within its bound.
 */

import { describe, expect, it, vi } from 'vitest'

import {
  atEnd,
  emptyOutput,
  OutputReader,
  placed,
  roomForOlder,
  textOfPages,
  withNewer,
  withOlder,
  type OutputPage
} from '../src/model/output'

const bytes = (text: string) => new TextEncoder().encode(text)

function page(from: number, text: string | Uint8Array): OutputPage {
  const content = typeof text === 'string' ? bytes(text) : text
  return { from: String(from), next: String(from + content.length), bytes: content }
}

describe('reading retained output as the text it printed (KR-REQ-13.15)', () => {
  it('keeps text, tabs and line ends, and leaves out what a terminal would act on', () => {
    const reader = new OutputReader()
    const read = reader.read(
      bytes(
        '\u001b]0;kalareach — zsh\u0007$ cargo test\r\ntest one ... \u001b[32mok\u001b[0m\r\n\ttabbed\u0007\u0008\r\n'
      )
    )
    expect(read).toBe('$ cargo test\ntest one ... ok\n\ttabbed\n')
  })

  it('leaves out a clipboard write and a device control string, however they end', () => {
    const reader = new OutputReader()
    expect(reader.read(bytes('a\u001b]52;c;c2VjcmV0\u001b\\b\u001bPq#0;2;0;0;0\u001b\\c'))).toBe('abc')
  })

  it('reads a line written over itself as each version of it', () => {
    const reader = new OutputReader()
    expect(reader.read(bytes('10%\r\u001b[K20%\r\u001b[Kdone\r\n'))).toBe('10%\n20%\ndone\n')
  })

  it('finishes a character and an escape sequence a page boundary cut in two', () => {
    const whole = bytes('é \u001b[31mred\u001b[0m\r\n')
    const reader = new OutputReader()
    // é is two bytes; the colour sequence is cut after its bracket; the line end after its return.
    const cuts = [1, 5, whole.length - 1]
    let read = ''
    let at = 0
    for (const cut of [...cuts, whole.length]) {
      read += reader.read(whole.subarray(at, cut))
      at = cut
    }
    expect(read).toBe('é red\n')
  })

  it('leaves out the bytes of a character the window begins partway through', () => {
    const encoded = bytes('éa')
    const [text] = textOfPages([page(10, encoded.subarray(1))], true)
    expect(text).toBe('a')
  })

  it('begins the text after the first line end where the window does not begin where the output does', () => {
    // The window begins three bytes into a return and an erase: the tail of the sequence, `K`, would
    // be the first row, then the line that was cut.
    const cutOff = [page(10, 'K\r\u001b[Khalf a line\r\nwhole line\r\n'), page(40, 'next\r\n')]
    expect(textOfPages(cutOff, true)).toEqual(['K\nhalf a line\nwhole line\n', 'next\n'])
    expect(textOfPages(cutOff, false)).toEqual(['half a line\nwhole line\n', 'next\n'])
  })

  it('shows a window whose text holds no line end whole: it is all one line, and its start is not held', () => {
    expect(textOfPages([page(10, 'one line, cut at both ends')], false)).toEqual(['one line, cut at both ends'])
    expect(textOfPages([page(10, 'one line, cut'), page(23, ' at both ends')], false)).toEqual([
      'one line, cut',
      ' at both ends'
    ])
  })

  it('cuts at the first line end of the window, across pages, and not of its first page', () => {
    // The first page holds no line end: a long line cut at both ends runs into the next page.
    expect(textOfPages([page(10, 'tail of a long line, '), page(31, 'and its end\r\nnext\r\n')], false)).toEqual([
      '',
      'next\n'
    ])
    // The first page ends in a return, and the second begins with a line feed: one line end, after the `K`.
    expect(textOfPages([page(10, 'K\r'), page(12, '\nOK\r\n')], false)).toEqual(['', 'OK\n'])
    // Where the window begins where the output does, nothing is cut.
    expect(textOfPages([page(0, 'K\r'), page(2, '\nOK\r\n')], true)).toEqual(['K', '\nOK\n'])
  })
})

describe('a character or a byte that a page edge leaves unfinished (KR-REQ-13.15)', () => {
  const characters = ['é', '€', '😀']

  it('finishes each character at each cut of its bytes, and shows it once', () => {
    for (const character of characters) {
      const encoded = bytes(`a${character}b`)
      for (let cut = 2; cut < encoded.length - 1; cut += 1) {
        const texts = textOfPages([page(0, encoded.subarray(0, cut)), page(cut, encoded.subarray(cut))], true)
        expect(texts.join('')).toBe(`a${character}b`)
        // The bytes held at the edge are not shown on the page they end, and the next page shows the character.
        expect(texts[0]).toBe('a')
        expect(texts[1]).toBe(`${character}b`)
      }
    }
  })

  it('shows a byte that cannot begin a character, or an invalid start of one, as soon as it is read', () => {
    const replacement = '�'
    // A lone byte that is no first byte, and a first byte that begins no character, end a window at once.
    expect(textOfPages([page(0, new Uint8Array([0x61, 0xff]))], true)).toEqual([`a${replacement}`])
    expect(textOfPages([page(0, new Uint8Array([0x61, 0xc0]))], true)).toEqual([`a${replacement}`])
    expect(textOfPages([page(0, new Uint8Array([0x61, 0xf5]))], true)).toEqual([`a${replacement}`])
    // A first byte followed by a byte that its sequence cannot take is invalid, and is not held back.
    expect(textOfPages([page(0, new Uint8Array([0x61, 0xe0, 0x80]))], true)).toEqual([`a${replacement}${replacement}`])
    expect(textOfPages([page(0, new Uint8Array([0x61, 0xed, 0xa0]))], true)).toEqual([`a${replacement}${replacement}`])
    expect(textOfPages([page(0, new Uint8Array([0x61, 0xf0, 0x80, 0x80]))], true)).toEqual([
      `a${replacement}${replacement}${replacement}`
    ])
    // A valid start of a sequence is held back for the next page, and shows nothing yet.
    expect(textOfPages([page(0, new Uint8Array([0x61, 0xe2, 0x82]))], true)).toEqual(['a'])
    expect(textOfPages([page(0, new Uint8Array([0x61, 0xf0, 0x9f, 0x98]))], true)).toEqual(['a'])
  })

  it('shows what a next page that does not continue the held bytes makes of them', () => {
    const texts = textOfPages([page(0, new Uint8Array([0x61, 0xe2, 0x82])), page(3, 'b')], true)
    expect(texts).toEqual(['a', '�b'])
  })

  it('reads a page again as the first of the window when the page before it, which held bytes, has gone', () => {
    const euro = bytes('€')
    const before = page(0, new Uint8Array([0x61, euro[0] ?? 0]))
    const after = page(2, new Uint8Array([...euro.subarray(1), 0x62]))
    expect(textOfPages([before, after], true)).toEqual(['a', '€b'])
    // The first page left the window: the continuation bytes at the start of the next belong to a
    // character the window does not hold, and are left out.
    expect(textOfPages([after], true)).toEqual(['b'])
  })

  it('keeps a byte-order mark that a page begins with, as the character it is', () => {
    // Each page is decoded by itself; the decoder's default would drop a U+FEFF at the start of each.
    expect(textOfPages([page(0, 'a'), page(1, '﻿b')], true).join('')).toBe('a﻿b')
    expect(new OutputReader().read(bytes('﻿a'))).toBe('﻿a')
  })
})

describe('reading each page once (KR-REQ-13.15)', () => {
  const spy = () => vi.spyOn(TextDecoder.prototype, 'decode')

  it('reads only the page that comes in after the last', () => {
    const decode = spy()
    try {
      const first = page(0, 'one\r\n')
      const second = page(5, 'two\r\n')
      textOfPages([first, second], true)
      expect(decode).toHaveBeenCalledTimes(2)
      decode.mockClear()
      const third = page(10, 'three')
      expect(textOfPages([first, second, third], true)).toEqual(['one\n', 'two\n', 'three'])
      expect(decode).toHaveBeenCalledTimes(1)
    } finally {
      decode.mockRestore()
    }
  })

  it('reads only the page that comes in before the first, where nothing is left pending between them', () => {
    const decode = spy()
    try {
      const first = page(6, 'one\r\n')
      const second = page(11, 'two\r\n')
      textOfPages([first, second], true)
      decode.mockClear()
      const before = page(0, 'zero\r\n')
      expect(textOfPages([before, first, second], true)).toEqual(['zero\n', 'one\n', 'two\n'])
      expect(decode).toHaveBeenCalledTimes(1)
    } finally {
      decode.mockRestore()
    }
  })

  it('reads again the pages whose start is not the state they were read in, and no more', () => {
    const decode = spy()
    try {
      const first = page(6, 'one\r\n')
      const second = page(11, 'two\r\n')
      const third = page(16, 'three\r\n')
      expect(textOfPages([first, second, third], true)).toEqual(['one\n', 'two\n', 'three\n'])
      decode.mockClear()
      // The page before ends in a return that has nothing after it yet: the first page now begins
      // with a line end, and what it leaves is what the others were read from.
      const before = page(0, 'zero\r')
      expect(textOfPages([before, first, second, third], true)).toEqual(['zero', '\none\n', 'two\n', 'three\n'])
      expect(decode).toHaveBeenCalledTimes(2)
    } finally {
      decode.mockRestore()
    }
  })

  it('finishes a character that a page edge cuts, and shows nothing of one that ends the window', () => {
    const encoded = bytes('aé€')
    // The edge is after the first byte of the three of the euro sign.
    const cut = page(0, encoded.subarray(0, 4))
    const rest = page(4, encoded.subarray(4))
    expect(textOfPages([cut, rest], true)).toEqual(['aé', '€'])
    expect(textOfPages([cut], true)).toEqual(['aé'])
  })
})

describe('a carriage return that follows a carriage return starts no line (KR-REQ-13.15)', () => {
  const read = (text: string) => new OutputReader().read(bytes(text))

  it('reads a run of returns that ends in a line feed as one line end', () => {
    expect(read('a\r\r\nb')).toBe('a\nb')
    expect(read('a\r\r\r\r\nb')).toBe('a\nb')
    expect(read('a\r\nb')).toBe('a\nb')
  })

  it('reads a run of returns that ends in text as one line end', () => {
    expect(read('a\r\rb')).toBe('a\nb')
    expect(read('a\rb')).toBe('a\nb')
  })

  it('does not let an escape sequence between two returns start a line', () => {
    expect(read('a\r\u001b[K\r\nb')).toBe('a\nb')
    expect(read('a\r\u001b[K\r\u001b]0;title\u0007\r\u001b(B\rb')).toBe('a\nb')
  })

  it('does not let a control that prints nothing between two returns start a line', () => {
    // The host puts a NUL in place of each byte of a string it withholds from a device.
    expect(read('a\r\u0000\u0000\u0000\r\nb')).toBe('a\nb')
    expect(read('a\r\u0007\r\nb')).toBe('a\nb')
    expect(read('a\r\u0008\u007f\u0085\u000b\r\nb')).toBe('a\nb')
    // Nor one between a return and a line feed.
    expect(read('a\r\u0000\nb')).toBe('a\nb')
  })

  it('keeps each version of a line written over itself, and a pending return at the end', () => {
    expect(read('10%\r20%\r')).toBe('10%\n20%')
    expect(read('10%\r\u001b[K20%\r\u001b[K')).toBe('10%\n20%')
    expect(read('a\rb\rc')).toBe('a\nb\nc')
  })

  it('keeps each version of a prompt that a shell paints again with a new clock', () => {
    // The prompt is printed, then each second the shell returns, erases the line and prints it again.
    const painted = (clock: string) => `\r\u001b[K\u001b[1muser@host\u001b[0m ~ % ${clock}`
    expect(read(`user@host ~ % 10:00:00${painted('10:00:01')}${painted('10:00:02')}${painted('10:00:03')}`)).toBe(
      'user@host ~ % 10:00:00\nuser@host ~ % 10:00:01\nuser@host ~ % 10:00:02\nuser@host ~ % 10:00:03'
    )
  })

  it('keeps repeated line feeds, and what is printed between returns', () => {
    expect(read('a\n\n\nb')).toBe('a\n\n\nb')
    expect(read('a\r\n\r\n\r\nb')).toBe('a\n\n\nb')
    expect(read('a\r\t\rb')).toBe('a\n\t\nb')
    expect(read('a\r \rb')).toBe('a\n \nb')
  })

  it('keeps a pending return across the edge of a page', () => {
    const texts = textOfPages([page(0, 'a\r'), page(2, '\r\nb'), page(5, '\rc\r'), page(8, '\u0000\r\nd')], true)
    expect(texts).toEqual(['a', '\nb', '\nc', '\nd'])
    expect(texts.join('')).toBe('a\nb\nc\nd')
  })

  it('keeps a pending return across a sequence that a page edge cuts in two', () => {
    const texts = textOfPages(
      [page(0, 'a\r\u001b['), page(4, 'K\r\u001b]0;ti'), page(12, 'tle\u0007\r\nb')],
      true
    )
    expect(texts.join('')).toBe('a\nb')
  })

  it('breaks no line at the edge of a page where the bytes hold no line feed', () => {
    const texts = textOfPages([page(0, 'abc'), page(3, 'def'), page(6, 'ghi\n')], true)
    expect(texts).toEqual(['abc', 'def', 'ghi\n'])
    expect(texts.join('')).toBe('abcdefghi\n')
  })
})

describe('the window over retained output (KR-REQ-13.15)', () => {
  const answer = { oldest: '100', end: '400', gap: null }

  it('moves towards newer and older output, and only to the next page along', () => {
    let window = withNewer(emptyOutput(), page(200, 'b'.repeat(100)), answer)
    window = withOlder(window, page(100, 'a'.repeat(100)), answer)
    expect(window.pages.map((each) => each.from)).toEqual(['100', '200'])
    // A page that does not end where the first begins is not the next one along.
    expect(withOlder(window, page(0, 'x'.repeat(50)), answer)).toBe(window)
    window = withNewer(window, page(300, 'c'.repeat(100)), answer)
    expect(atEnd(window)).toBe(true)
    expect(withNewer(window, page(450, 'd'), answer)).toBe(window)
  })

  it('lets pages go from the far end to stay inside its bound', () => {
    let window = withNewer(emptyOutput(), page(100, 'a'.repeat(100)), answer, 250)
    window = withNewer(window, page(200, 'b'.repeat(100)), answer, 250)
    window = withNewer(window, page(300, 'c'.repeat(100)), answer, 250)
    expect(window.pages.map((each) => each.from)).toEqual(['200', '300'])
    // Going back, the newest page goes, so the reader there is no longer at the live end.
    window = withOlder(window, page(100, 'a'.repeat(100)), answer, 250)
    expect(window.pages.map((each) => each.from)).toEqual(['100', '200'])
    expect(window.following).toBe(false)
  })

  it('keeps what the host said it no longer keeps, and where the output ends', () => {
    const gap = { from_cursor: '0', to_cursor: '100', cause: 'retention' as const }
    const window = withOlder(
      withNewer(emptyOutput(), page(100, 'a'), { oldest: '100', end: '101', gap: null }),
      page(100, ''),
      { oldest: '100', gap }
    )
    expect(window.gap).toEqual(gap)
    expect(window.end).toBe('101')
  })

  it('starts again where the host now begins when it let go of what came after the window', () => {
    let window = withNewer(emptyOutput(), page(100, 'a'.repeat(100)), answer)
    window = placed(window, false, { from: '100', offset: 4 })
    const gap = { from_cursor: '200', to_cursor: '260', cause: 'retention' as const }
    const again = withNewer(window, page(260, 'c'.repeat(40)), { oldest: '260', end: '300', gap })
    expect(again.pages.map((each) => each.from)).toEqual(['260'])
    expect(again.gap).toEqual(gap)
    expect(again.anchor).toBeNull()
    // Without the host saying why, a page from elsewhere is not the next one along.
    expect(withNewer(window, page(260, 'c'), { oldest: '100', end: '300', gap: null })).toBe(window)
  })

  it('is at the live end when it holds nothing and the host has said where the output ends', () => {
    expect(atEnd(emptyOutput())).toBe(false)
    expect(atEnd({ ...emptyOutput(), end: '300' })).toBe(true)
  })

  it('has room for an older page only while no page would go from the live end', () => {
    const window = withNewer(emptyOutput(), page(100, 'a'.repeat(100)), answer, 250)
    expect(roomForOlder(window, 150, 250)).toBe(true)
    expect(roomForOlder(window, 151, 250)).toBe(false)
    expect(roomForOlder(emptyOutput(), 250, 250)).toBe(true)
  })

  it('records where the reader is, and nothing at the live end', () => {
    const window = withNewer(emptyOutput(), page(100, 'a'), answer)
    expect(placed(window, false, { from: '100', offset: 12 }).anchor).toEqual({ from: '100', offset: 12 })
    expect(placed(window, true, { from: '100', offset: 12 }).anchor).toBeNull()
  })
})
