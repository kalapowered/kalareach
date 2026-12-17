/**
 * The composer's field is as high as its value: one line while it is empty, whatever its hint says,
 * and one line more for each line the value takes, up to the most that the form allows (KR-REQ-13.19).
 *
 * A page under test has no layout, so the line is given by the field's own style and the engine's
 * measures are stood in for: the scroll height of a field with `height: auto` counts the lines of its
 * hint while it is empty, as an engine does.
 */

import { afterEach, describe, expect, it, vi } from 'vitest'

import { fitField, tappedLineEnd } from '../../src/mobile/session/field-fit'

const LINE = 20
const PADDING = 8

/** A field in the page whose engine measures are those of a 20 px line with 8 px of padding above and below. */
function fieldWithHint(hintLines: number): HTMLTextAreaElement {
  const area = document.createElement('textarea')
  area.style.lineHeight = `${String(LINE)}px`
  area.style.paddingTop = `${String(PADDING)}px`
  area.style.paddingBottom = `${String(PADDING)}px`
  document.body.append(area)
  const lines = () => (area.value === '' ? hintLines : area.value.split('\n').length)
  Object.defineProperty(area, 'scrollHeight', { configurable: true, get: () => lines() * LINE + 2 * PADDING })
  Object.defineProperty(area, 'clientHeight', {
    configurable: true,
    get: () => Math.min(parseFloat(area.style.height) || 0, lines() * LINE + 2 * PADDING)
  })
  return area
}

describe("the composer's field fits its value (KR-REQ-13.19)", () => {
  afterEach(() => {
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

  it('holds the frame while the field is measured and takes its final height, and gives the frame that height once', () => {
    const area = fieldWithHint(1)
    const frame = document.createElement('div')
    frame.className = 'ms-field'
    document.body.append(frame)
    frame.append(area)
    area.value = 'one\ntwo\nthree'
    fitField(area, null, null)
    const full = `${String(3 * LINE + 2 * PADDING)}px`
    expect(area.style.height).toBe(full)
    expect(frame.style.height).toBe(full)

    // What the frame and the field hold at each read that makes a layout.
    const seen: { read: string; frame: string; field: string; align: string }[] = []
    const real = window.getComputedStyle.bind(window)
    vi.spyOn(window, 'getComputedStyle').mockImplementation((element, pseudo) => {
      if (element === area) seen.push({ read: 'field style', frame: frame.style.height, field: area.style.height, align: area.style.alignSelf })
      return real(element, pseudo)
    })
    area.value = 'one'
    Object.defineProperty(area, 'scrollHeight', {
      get: () => {
        seen.push({ read: 'scroll height', frame: frame.style.height, field: area.style.height, align: area.style.alignSelf })
        return LINE + 2 * PADDING
      }
    })
    expect(fitField(area, null, null)).toEqual({ lines: 1, whole: true })

    const short = `${String(LINE + 2 * PADDING)}px`
    expect(area.style.height).toBe(short)
    expect(area.style.alignSelf).toBe('')
    // The measure runs in the frame at its old height, with the field taking its row height alone.
    expect(seen.find((each) => each.read === 'scroll height')).toEqual({ read: 'scroll height', frame: full, field: 'auto', align: 'start' })
    // The field's used height is read with the field at its final height and the frame still at the old one,
    // and only then does the frame take the new height: it is never left to follow the field.
    const last = seen[seen.length - 1]
    expect(last).toEqual({ read: 'field style', frame: full, field: short, align: '' })
    expect(frame.style.height).toBe(short)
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
