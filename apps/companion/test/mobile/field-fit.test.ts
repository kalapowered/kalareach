/**
 * The composer's field is as high as its value: one line while it is empty, whatever its hint says,
 * and one line more for each line the value takes, up to the most that the form allows (KR-REQ-13.19).
 *
 * A page under test has no layout, so the line is given by the field's own style and the engine's
 * measures are stood in for: the scroll height of a field with `height: auto` counts the lines of its
 * hint while it is empty, as an engine does.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { fitField, movesToLineEnd, readCaretAfterKey, tappedLineEnd } from '../../src/mobile/session/field-fit'

const LINE = 20
const PADDING = 8

/** The used height of each element that the page lays out here, which a page under test does not do itself. */
const laidOut = new WeakMap<Element, () => number>()

/** Told of each read of a laid-out element's computed style, for a case that checks what the page holds at the read. */
let readOf: ((element: Element) => void) | null = null

/** What `style` holds under `name`, a method bound to `style`: the form a proxy of a computed style hands out. */
function read(style: CSSStyleDeclaration, name: string | symbol): unknown {
  const value: unknown = Reflect.get(style, name)
  return typeof value === 'function' ? value.bind(style) : value
}

beforeEach(() => {
  const own = window.getComputedStyle.bind(window)
  // The computed height of a laid-out element is its used height, as an engine answers it; everything else is the page's own.
  vi.spyOn(window, 'getComputedStyle').mockImplementation((element, pseudo) => {
    const style = own(element, pseudo)
    const height = laidOut.get(element)
    if (height === undefined) return style
    readOf?.(element)
    return new Proxy(style, {
      get: (target, name) => (name === 'height' ? `${String(height())}px` : read(target, name))
    })
  })
})

/**
 * A field in the page whose engine measures are those of a 20 px line with 8 px of padding above and below. Its style may
 * give it a `least` height, which counts as text in its scroll height, as an engine counts it (a text field's scroll height
 * is never under its client height), and the engine draws one row `row` high. The field is one row high where its height is
 * `auto`, and as high as written otherwise, never under its least height.
 */
function fieldWithHint(hintLines: number, least = 0, row = LINE): HTMLTextAreaElement {
  const area = document.createElement('textarea')
  area.style.lineHeight = `${String(LINE)}px`
  area.style.paddingTop = `${String(PADDING)}px`
  area.style.paddingBottom = `${String(PADDING)}px`
  document.body.append(area)
  const lines = () => (area.value === '' ? hintLines : area.value.split('\n').length)
  const used = () => Math.max(least, parseFloat(area.style.height) || row + 2 * PADDING)
  const content = () => Math.max(least, lines() * LINE + 2 * PADDING)
  laidOut.set(area, used)
  Object.defineProperty(area, 'scrollHeight', { configurable: true, get: content })
  Object.defineProperty(area, 'clientHeight', { configurable: true, get: () => Math.min(used(), content()) })
  return area
}

/**
 * Puts `area` in a frame of the class the page gives the field's frame, as the composer does. The frame is as high as it is
 * written, and as high as its field where it is not.
 */
function framed(area: HTMLTextAreaElement): HTMLElement {
  const frame = document.createElement('div')
  frame.className = 'ms-field'
  document.body.append(frame)
  frame.append(area)
  laidOut.set(frame, () => parseFloat(frame.style.height) || (laidOut.get(area)?.() ?? 0))
  return frame
}

/** Every write to the frame's height from now on, with the height that the field has at the write. */
function writesToFrame(
  frame: HTMLElement,
  area: HTMLTextAreaElement
): { property: string; value: string | null; field: string }[] {
  const writes: { property: string; value: string | null; field: string }[] = []
  const set = frame.style.setProperty.bind(frame.style)
  vi.spyOn(frame.style, 'setProperty').mockImplementation((property, value, priority) => {
    writes.push({ property, value, field: area.style.height })
    set(property, value, priority)
  })
  const remove = frame.style.removeProperty.bind(frame.style)
  vi.spyOn(frame.style, 'removeProperty').mockImplementation((property) => {
    writes.push({ property, value: null, field: area.style.height })
    return remove(property)
  })
  return writes
}

describe("the composer's field fits its value (KR-REQ-13.19)", () => {
  afterEach(() => {
    readOf = null
    vi.restoreAllMocks()
    document.body.replaceChildren()
  })

  it('is one line high while empty, whatever the hint, and as high as its lines up to its most', () => {
    const area = fieldWithHint(4)
    expect(fitField(area, null, null)).toEqual({ lines: 1, whole: true })
    expect(area.style.height).toBe(`${String(LINE + 2 * PADDING)}px`)
    area.value = 'one\ntwo\nthree'
    expect(fitField(area, null, null)).toEqual({ lines: 3, whole: true })
    expect(area.style.height).toBe(`${String(3 * LINE + 2 * PADDING)}px`)
    expect(fitField(area, 2, null)).toEqual({ lines: 3, whole: false })
    expect(area.style.height).toBe(`${String(2 * LINE + 2 * PADDING)}px`)
  })

  it('holds the frame during measurement and gives it back to auto when the draft shrinks to one row', () => {
    const area = fieldWithHint(1)
    const frame = framed(area)
    area.value = 'one\ntwo\nthree'
    fitField(area, null, null)
    const full = `${String(3 * LINE + 2 * PADDING)}px`
    expect(frame.style.height).toBe(full)
    area.value = 'one'
    Object.defineProperty(area, 'scrollHeight', {
      get: () => {
        expect(frame.style.height).toBe(full)
        expect(area.style.alignSelf).toBe('start')
        return LINE + 2 * PADDING
      }
    })
    expect(fitField(area, null, null)).toEqual({ lines: 1, whole: true })
    expect(area.style.height).toBe(`${String(LINE + 2 * PADDING)}px`)
    expect(frame.style.height).toBe('')
    expect(area.style.alignSelf).toBe('')
  })

  it('keeps the frame at the height of a field taller than at the measure, and gives it the new height once the field has it', () => {
    const area = fieldWithHint(1)
    const frame = framed(area)
    area.value = 'one\ntwo\nthree'
    fitField(area, null, null)
    const full = `${String(3 * LINE + 2 * PADDING)}px`
    expect(area.style.height).toBe(full)
    expect(frame.style.height).toBe(full)

    // What the frame and the field hold at each read that makes a layout.
    const seen: { read: string; frame: string; field: string; align: string }[] = []
    readOf = (element) => {
      if (element === area) seen.push({ read: 'field style', frame: frame.style.height, field: area.style.height, align: area.style.alignSelf })
    }
    area.value = 'one\ntwo'
    Object.defineProperty(area, 'scrollHeight', {
      get: () => {
        seen.push({ read: 'scroll height', frame: frame.style.height, field: area.style.height, align: area.style.alignSelf })
        return 2 * LINE + 2 * PADDING
      }
    })
    expect(fitField(area, null, null)).toEqual({ lines: 2, whole: true })

    const two = `${String(2 * LINE + 2 * PADDING)}px`
    expect(area.style.height).toBe(two)
    expect(area.style.alignSelf).toBe('')
    expect(seen).toEqual([
      // The fit starts with the field as it stands.
      { read: 'field style', frame: full, field: full, align: '' },
      // The measure runs in the frame at its old height, with the field taking its row height alone: the field's height
      // at the measure is read there, and then the scroll height.
      { read: 'field style', frame: full, field: 'auto', align: 'start' },
      { read: 'scroll height', frame: full, field: 'auto', align: 'start' },
      // The field's used height is read with the field at its final height and the frame still at the old one,
      // and only then does the frame take the new height: it is never left to follow the field.
      { read: 'field style', frame: full, field: two, align: '' }
    ])
    expect(frame.style.height).toBe(two)
  })

  it('gives the frame back to auto where the field is no taller than at the measure, whatever the draft holds', () => {
    const area = fieldWithHint(1)
    const frame = framed(area)
    // An empty field and a field of one line are no taller than at the measure and never hold the frame.
    expect(fitField(area, null, null)).toEqual({ lines: 1, whole: true })
    expect(frame.style.height).toBe('')
    area.value = 'one'
    expect(fitField(area, null, null)).toEqual({ lines: 1, whole: true })
    expect(frame.style.height).toBe('')
    // A draft of three lines in a field that shows one (the short form's one line) is one row high too.
    area.value = 'one\ntwo\nthree'
    expect(fitField(area, 1, null)).toEqual({ lines: 3, whole: false })
    expect(area.style.height).toBe(`${String(LINE + 2 * PADDING)}px`)
    expect(frame.style.height).toBe('')
    // A frame that was held at the height of more rows is given back to auto when the field is cut to one.
    fitField(area, null, null)
    expect(frame.style.height).toBe(`${String(3 * LINE + 2 * PADDING)}px`)
    expect(fitField(area, 1, null)).toEqual({ lines: 3, whole: false })
    expect(frame.style.height).toBe('')
  })

  it("counts the style's least height as the field's own height and not as text, so a one-line draft never holds the frame", () => {
    // The scroll height of a text field is never under its client height, so under a least height of 50 px (the short
    // form's, with the keyboard up) the scroll height of one line is 50 px: 34 px over the padding, which is one line and
    // seven tenths of a 20 px line. The field is no taller than at the measure, whatever its scroll height says.
    const area = fieldWithHint(1, 50)
    const frame = framed(area)
    area.value = 'one'
    fitField(area, null, null)
    expect(area.style.height).toBe('50px')
    expect(frame.style.height).toBe('')
    // A draft that takes more than that least height is taller than at the measure, and holds the frame at its height.
    area.value = 'one\ntwo'
    fitField(area, null, null)
    expect(area.style.height).toBe(`${String(2 * LINE + 2 * PADDING)}px`)
    expect(frame.style.height).toBe(`${String(2 * LINE + 2 * PADDING)}px`)
  })

  it('holds the frame for a field that is more than a pixel taller than at the measure, and not for the rounding of a line', () => {
    // An engine that draws a row 0.4 px under the line (a line of 46.4 px drawn as 46 px) gives a field of one row that
    // is 0.4 px taller than at the measure: that is not a change of height.
    const rounded = fieldWithHint(1, 0, LINE - 0.4)
    const roundedFrame = framed(rounded)
    rounded.value = 'one'
    fitField(rounded, null, null)
    expect(rounded.style.height).toBe(`${String(LINE + 2 * PADDING)}px`)
    expect(roundedFrame.style.height).toBe('')
    // A field 2 px taller than at the measure is one.
    const taller = fieldWithHint(1, 0, LINE - 2)
    const tallerFrame = framed(taller)
    taller.value = 'one'
    fitField(taller, null, null)
    expect(tallerFrame.style.height).toBe(`${String(LINE + 2 * PADDING)}px`)
  })

  it('holds a frame that stands at auto at its own height through the measure', () => {
    const area = fieldWithHint(1)
    const frame = framed(area)
    // A field of two rows in a frame that follows it, as the frame stands once it was given back to auto.
    area.value = 'one\ntwo'
    area.style.height = `${String(2 * LINE + 2 * PADDING)}px`
    expect(frame.style.height).toBe('')
    area.value = 'one'
    const held: string[] = []
    Object.defineProperty(area, 'scrollHeight', {
      get: () => {
        held.push(frame.style.height)
        return LINE + 2 * PADDING
      }
    })
    fitField(area, null, null)
    // The frame was not left to follow the field down to one row while the field was measured.
    expect(held).toEqual([`${String(2 * LINE + 2 * PADDING)}px`])
    expect(frame.style.height).toBe('')
  })

  it('writes to the frame only where its height changes, after the field has its own, and a second fit writes nothing', () => {
    const area = fieldWithHint(1)
    const frame = framed(area)
    const writes = writesToFrame(frame, area)
    area.value = 'one\ntwo\nthree'
    fitField(area, null, null)
    const full = `${String(3 * LINE + 2 * PADDING)}px`
    // The frame is held at its own height before the measure, while the field has none of its own. The last write is the
    // field's height, made when the field already has it: the field's size is not the frame's to change.
    expect(writes).toEqual([
      { property: 'height', value: `${String(LINE + 2 * PADDING)}px`, field: '' },
      { property: 'height', value: full, field: full }
    ])
    expect(area.style.height).toBe(full)

    // The field's own watch fits again after the write: nothing differs, and nothing is written or changed.
    writes.length = 0
    expect(fitField(area, null, null)).toEqual({ lines: 3, whole: true })
    expect(writes).toEqual([])
    expect(area.style.height).toBe(full)
    expect(frame.style.height).toBe(full)

    // A field that grows takes one write for the frame, and a second fit after it writes none.
    area.value = 'one\ntwo\nthree\nfour'
    fitField(area, null, null)
    const four = `${String(4 * LINE + 2 * PADDING)}px`
    expect(writes).toEqual([{ property: 'height', value: four, field: four }])
    writes.length = 0
    fitField(area, null, null)
    expect(writes).toEqual([])
    expect(frame.style.height).toBe(four)
  })

  it('counts actual rows, including wrapped text, once per line height without retaining a measuring field', () => {
    const area = fieldWithHint(1)
    let rows = 1
    let stride = 46
    let samples = 0
    area.style.fontSize = '32px'
    area.style.lineHeight = '46.4px'
    Object.defineProperty(area, 'clientWidth', { value: 169 })
    Object.defineProperty(area, 'scrollHeight', { get: () => Math.round(rows * stride) + 2 * PADDING })
    vi.spyOn(Element.prototype, 'scrollHeight', 'get').mockImplementation(function (this: Element) {
      if (!(this instanceof HTMLTextAreaElement)) return 0
      expect(this.isConnected).toBe(true)
      expect(this.style.lineHeight).toBe(area.style.lineHeight)
      expect(this.style.fontSize).toBe(area.style.fontSize)
      expect(this.value).not.toContain('private')
      samples += 1
      return Math.round(this.value.split('\n').length * stride)
    })
    for (const [line, actual] of [[46.4, 46], [46.25, 46.25], [46.6, 47]]) {
      area.style.lineHeight = `${String(line)}px`
      stride = actual
      for (rows of [1, 20, 99, 100, 300]) {
        area.value = 'private\n'.repeat(rows - 1) + 'private'
        expect(fitField(area, 1, null)?.lines).toBe(rows)
        area.value = 'private'.repeat(rows)
        expect(fitField(area, 1, null)?.lines).toBe(rows)
        expect(document.querySelectorAll('textarea')).toHaveLength(1)
      }
    }
    expect(samples).toBe(3)
  })

  it('does not cache a hidden field or a missing layout', () => {
    const area = fieldWithHint(1)
    area.style.lineHeight = '46.4px'
    area.value = 'x\n'.repeat(99) + 'x'
    let width = 0
    Object.defineProperty(area, 'clientWidth', { get: () => width })
    Object.defineProperty(area, 'scrollHeight', { get: () => 4600 + 2 * PADDING })
    const height = vi.spyOn(Element.prototype, 'scrollHeight', 'get').mockReturnValue(0)
    expect(fitField(area, 1, null)?.lines).toBe(99)
    expect(height).not.toHaveBeenCalled()
    width = 120
    expect(fitField(area, 1, null)?.lines).toBe(99)
    height.mockImplementation(function (this: Element) {
      return this instanceof HTMLTextAreaElement ? 46 * this.value.split('\n').length : 0
    })
    expect(fitField(area, 1, null)?.lines).toBe(100)
    expect(document.querySelectorAll('textarea')).toHaveLength(1)
  })

  it('uses the live scroll range for the end caret without copying the draft', () => {
    const area = fieldWithHint(1)
    area.value = 'one\ntwo\nthree'
    area.focus()
    const inserted = vi.spyOn(document.body, 'appendChild')
    expect(fitField(area, 1, null)).toEqual({ lines: 3, whole: false })
    expect(area.scrollTop).toBe(2 * LINE)
    expect(inserted).not.toHaveBeenCalled()
    expect(area.selectionStart).toBe(area.value.length)
    expect(area.selectionEnd).toBe(area.value.length)
    expect(document.activeElement).toBe(area)
  })

  it('does not move an earlier selection to the end when the range includes the last character', () => {
    const area = fieldWithHint(1)
    area.value = 'one\ntwo\nthree'
    area.focus()
    area.setSelectionRange(1, area.value.length, 'backward')
    fitField(area, 1, null)
    expect(area.scrollTop).toBe(0)
    expect(area.selectionStart).toBe(1)
    expect(area.selectionEnd).toBe(area.value.length)
    expect(area.selectionDirection).toBe('backward')
    expect(document.activeElement).toBe(area)
  })

  it('keeps the fractional column and subtracts the borders and a classic scrollbar', () => {
    const area = fieldWithHint(1)
    area.style.boxSizing = 'border-box'
    area.style.width = '191.515625px'
    area.style.paddingLeft = '18px'
    area.style.paddingRight = '74.15625px'
    Object.defineProperty(area, 'offsetWidth', { value: 192 })
    Object.defineProperty(area, 'clientWidth', { value: 173 })
    area.value = 'one\ntwo\nthree'
    area.focus()
    area.setSelectionRange(1, 5, 'forward')
    const range = document.createRange()
    let measured = -1
    Object.defineProperty(range, 'getClientRects', {
      value: () => {
        measured = range.startOffset
        return [new DOMRect(0, 0, 0, 16), new DOMRect(0, 20, 8, 16)]
      }
    })
    vi.spyOn(document, 'createRange').mockReturnValue(range)
    const additions = vi.spyOn(document.body, 'appendChild')
    fitField(area, 1, null)
    const mirror = additions.mock.calls.find(([element]) => element instanceof HTMLDivElement)?.[0]
    // Computed CSS serialises 191.515625px as 191.516px in jsdom.
    const expected = 191.515625 - 2 - 17 - 18 - 74.15625
    const width = parseFloat((mirror as HTMLElement).style.width)
    expect(Math.abs(width - expected)).toBeLessThan(0.001)
    expect(mirror?.textContent).toBe(area.value)
    expect(measured).toBe(5)
    expect(mirror?.isConnected).toBe(false)
    expect(area.scrollTop).toBe(LINE)
  })

  it('keeps the side of a wrap at one shared offset and leaves the selection alone', () => {
    const area = fieldWithHint(1)
    area.value = 'Check the timeout.'
    area.focus()
    area.setSelectionRange(6, 6)
    area.style.width = '180px'
    Object.defineProperty(area, 'offsetWidth', { value: 180 })
    Object.defineProperty(area, 'scrollHeight', { get: () => 2 * LINE + 2 * PADDING })
    const range = document.createRange()
    Object.defineProperty(range, 'getClientRects', {
      value: () => [new DOMRect(0, range.startOffset < 6 ? 0 : LINE, 10, 16)]
    })
    vi.spyOn(document, 'createRange').mockReturnValue(range)
    const end = tappedLineEnd(area, PADDING + LINE / 2)
    const start = tappedLineEnd(area, PADDING + LINE * 1.5)
    expect(end).toBe(6)
    expect(start).toBeNull()
    fitField(area, 1, start)
    expect(area.scrollTop).toBe(LINE)
    fitField(area, 1, end)
    expect(area.scrollTop).toBe(0)
    expect([area.selectionStart, area.selectionEnd]).toEqual([6, 6])
    area.setSelectionRange(7, 7)
    fitField(area, 1, end)
    expect(area.scrollTop).toBe(LINE)
  })
})

describe("the composer's keys that move to the end of a line (KR-REQ-13.19)", () => {
  afterEach(() => {
    vi.useRealTimers()
    document.body.replaceChildren()
  })

  const press = (key: string, held: { metaKey?: boolean; ctrlKey?: boolean; altKey?: boolean; shiftKey?: boolean } = {}) =>
    movesToLineEnd({ key, metaKey: false, ctrlKey: false, altKey: false, shiftKey: false, ...held })

  it('takes End, and on a Mac Command with Right Arrow, and no other press', () => {
    expect(press('End')).toBe(true)
    expect(press('ArrowRight', { metaKey: true })).toBe(true)
    expect(press('ArrowRight')).toBe(false)
    expect(press('ArrowRight', { metaKey: true, shiftKey: true })).toBe(false)
    expect(press('ArrowRight', { metaKey: true, altKey: true })).toBe(false)
    expect(press('ArrowRight', { metaKey: true, ctrlKey: true })).toBe(false)
    expect(press('ArrowLeft', { metaKey: true })).toBe(false)
    expect(press('a', { metaKey: true })).toBe(false)
  })

  it('says the caret the key moved to, in the next task and with no keyup', () => {
    vi.useFakeTimers()
    const area = fieldWithHint(1)
    area.value = 'Check the timeout.'
    area.focus()
    area.setSelectionRange(2, 2)
    const said: number[] = []
    // The page's key handler runs first; the engine then moves the caret as the key's default action.
    readCaretAfterKey(area, (offset) => said.push(offset))
    expect(said).toEqual([])
    area.setSelectionRange(6, 6)
    vi.runAllTimers()
    expect(said).toEqual([6])
  })

  it('leaves the caret unsaid where the text changed, the focus left or the selection is a range', () => {
    vi.useFakeTimers()
    const area = fieldWithHint(1)
    area.value = 'Check the timeout.'
    area.focus()
    area.setSelectionRange(2, 2)
    const said: number[] = []
    readCaretAfterKey(area, (offset) => said.push(offset))
    area.value = 'Check the timeouts.'
    area.setSelectionRange(6, 6)
    vi.runAllTimers()
    readCaretAfterKey(area, (offset) => said.push(offset))
    area.blur()
    vi.runAllTimers()
    area.focus()
    readCaretAfterKey(area, (offset) => said.push(offset))
    area.setSelectionRange(2, 6)
    vi.runAllTimers()
    expect(said).toEqual([])
  })
})
