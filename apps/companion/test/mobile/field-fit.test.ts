/**
 * The composer's field is as high as its value: one line while it is empty, whatever its hint says,
 * and one line more for each line the value takes, up to the most that the form allows (KR-REQ-13.19).
 *
 * A page under test has no layout, so the line is given by the field's own style and the engine's
 * measures are stood in for: the scroll height of a field with `height: auto` counts the lines of its
 * hint while it is empty, as an engine does.
 */

import { afterEach, describe, expect, it } from 'vitest'

import { fitField } from '../../src/mobile/session/field-fit'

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
    document.body.replaceChildren()
  })

  it('is one line high while empty, whatever the hint, and as high as its lines up to its most', () => {
    const area = fieldWithHint(4)
    expect(fitField(area, null)).toEqual({ lines: 1, whole: true })
    expect(area.style.height).toBe(`${String(LINE + 2 * PADDING)}px`)
    area.value = 'one\ntwo\nthree'
    expect(fitField(area, null)).toEqual({ lines: 3, whole: true })
    expect(area.style.height).toBe(`${String(3 * LINE + 2 * PADDING)}px`)
    expect(fitField(area, 2)).toEqual({ lines: 3, whole: false })
    expect(area.style.height).toBe(`${String(2 * LINE + 2 * PADDING)}px`)
  })

  it('holds the frame during measurement and releases it when the draft shrinks', () => {
    const area = fieldWithHint(1)
    const frame = document.createElement('div')
    frame.className = 'ms-field'
    document.body.append(frame)
    frame.append(area)
    area.value = 'one\ntwo\nthree'
    fitField(area, null)
    const full = area.style.height
    const rule = document.createElement('style')
    rule.textContent = `.ms-field { height: ${full}; }`
    document.body.append(rule)
    area.value = 'one'
    Object.defineProperty(area, 'scrollHeight', {
      get: () => {
        expect(frame.style.height).toBe(full)
        expect(area.style.alignSelf).toBe('start')
        return LINE + 2 * PADDING
      }
    })
    expect(fitField(area, null)).toEqual({ lines: 1, whole: true })
    expect(area.style.height).toBe(`${String(LINE + 2 * PADDING)}px`)
    expect(frame.style.height).toBe('')
    expect(area.style.alignSelf).toBe('')
  })
})
