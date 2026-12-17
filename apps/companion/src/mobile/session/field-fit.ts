/**
 * The composer's field grows with its text, and the line that holds the caret stays in view.
 *
 * A text field does not scroll to its caret when its height changes, so after each change of form and
 * each change of the field's height the field is scrolled to the line of its caret here.
 */

/** What `fitField` found: how many lines the text takes, and whether the field shows all of them. */
export interface Fit {
  readonly lines: number
  readonly whole: boolean
}

function copyTextStyle(copy: HTMLElement, style: CSSStyleDeclaration): void {
  for (const name of [
    'font-family',
    'font-size',
    'font-weight',
    'font-style',
    'letter-spacing',
    'line-height',
    'text-transform',
    'text-indent',
    'word-spacing',
    'tab-size',
    'white-space',
    'overflow-wrap',
    'word-break'
  ]) {
    copy.style.setProperty(name, style.getPropertyValue(name))
  }
  // Serialising the used height to pixels can change the line spacing in WebKit.
  const leading = style.getPropertyValue('--field-leading')
  if (leading) copy.style.lineHeight = leading
}

// The field can draw 46px rows for a computed 46.4px line height. Keep one
// measurement per field, independent of the draft and of its available width.
const rowSizes = new WeakMap<HTMLTextAreaElement, { line: number; size: string; height: number }>()
const sampleRows = 256
const sample = 'x\n'.repeat(sampleRows - 1) + 'x'

function rowHeight(area: HTMLTextAreaElement, style: CSSStyleDeclaration, line: number): number {
  const prior = rowSizes.get(area)
  const size = style.fontSize
  if (prior?.line === line && prior.size === size) return prior.height
  if (!area.isConnected || area.clientWidth === 0) return line

  // scrollHeight is an integer. A block of short lines preserves fractional
  // row heights as well as engines that round each row to a whole pixel.
  const copy = area.ownerDocument.createElement('textarea')
  copyTextStyle(copy, style)
  copy.style.position = 'fixed'
  copy.style.visibility = 'hidden'
  copy.style.inset = '0 auto auto 0'
  copy.style.width = '4em'
  copy.style.height = '1px'
  copy.style.padding = '0'
  copy.style.border = '0'
  copy.tabIndex = -1
  copy.setAttribute('aria-hidden', 'true')
  copy.value = sample
  area.ownerDocument.body.appendChild(copy)
  try {
    const height = copy.scrollHeight / sampleRows
    if (height <= 0) return line
    rowSizes.set(area, { line, size, height })
    return height
  } finally {
    copy.remove()
  }
}

// The end of a soft line and the start of the next line share an offset.
// Only a tap above the next glyph or an explicit End selects the earlier line.
export function tappedLineEnd(area: HTMLTextAreaElement, y: number): number | null {
  const at = area.selectionStart
  if (at === 0 || at !== area.selectionEnd || at === area.value.length) return null
  const style = getComputedStyle(area)
  const line = parseFloat(style.lineHeight)
  if (!(line > 0)) return null
  const stride = rowHeight(area, style, line)
  const point = y - area.getBoundingClientRect().top - area.clientTop - parseFloat(style.paddingTop) + area.scrollTop
  const next = caretTop(area, style, at, stride)
  return point >= next - stride && point < next ? at : null
}

// Keep the text after the caret: it can move the whole word to the next line.
function caretTop(area: HTMLTextAreaElement, style: CSSStyleDeclaration, position: number, stride: number): number {
  if (area.offsetWidth === 0 || area.value === '') return 0
  const doc = area.ownerDocument
  const copy = doc.createElement('div')
  copyTextStyle(copy, style)
  copy.style.direction = style.direction
  copy.style.unicodeBidi = style.unicodeBidi

  // The used border box keeps fractions that clientWidth rounds away. The
  // difference between the two integer widths includes a classic scrollbar.
  const sides = (parseFloat(style.paddingLeft) || 0) + (parseFloat(style.paddingRight) || 0)
  const column = parseFloat(style.width) - (area.offsetWidth - area.clientWidth) - sides
  copy.style.position = 'absolute'
  copy.style.visibility = 'hidden'
  copy.style.left = '-9999px'
  copy.style.top = '0'
  copy.style.boxSizing = 'content-box'
  copy.style.width = `${String(Math.max(0, column))}px`
  const text = doc.createTextNode(position === area.value.length ? area.value + '\u200b' : area.value)
  copy.appendChild(text)
  doc.body.appendChild(copy)
  try {
    const glyph = doc.createRange()
    glyph.setStart(text, position)
    glyph.setEnd(text, position + ((text.data.codePointAt(position) ?? 0) > 0xffff ? 2 : 1))
    // WebKit can also return a rectangle on the previous line after a newline.
    const rects = glyph.getClientRects()
    const last = rects[rects.length - 1]
    if (!last) return 0
    const bottom = last.bottom - copy.getBoundingClientRect().top
    return Math.max(0, Math.round(bottom / stride) - 1) * stride
  } finally {
    copy.remove()
  }
}

/**
 * Sizes `area` to its text, to at most `most` lines, or as far as its style allows where `most` is
 * null, and scrolls it so that the line of its caret stands inside it. Says how many lines the text
 * takes and whether the field shows them all; a page with no layout says nothing.
 */
export function fitField(area: HTMLTextAreaElement, most: number | null, lineEnd: number | null): Fit | null {
  const style = getComputedStyle(area)
  const line = parseFloat(style.lineHeight)
  if (!(line > 0)) return null
  const above = (parseFloat(style.paddingTop) || 0) + (parseFloat(style.borderTopWidth) || 0)
  const below = (parseFloat(style.paddingBottom) || 0) + (parseFloat(style.borderBottomWidth) || 0)
  const inner = (parseFloat(style.paddingTop) || 0) + (parseFloat(style.paddingBottom) || 0)
  // The frame holds its height through the whole fit and is not given back to the field's own afterwards, so that the
  // stream's pane changes size once, from the old height to the new. The measure makes the field one row high, and a frame
  // that followed it would shrink and the pane would grow. A frame given back to the field after the measure was laid out
  // at the one-row height for a moment: WebKit took the pane's scroll position back to the end of that larger pane, in
  // every fit of a field of more than one row, also where the field's height did not change.
  const frame = area.closest<HTMLElement>('.ms-field')
  const height = frame?.style.height ?? ''
  const alignment = area.style.alignSelf
  if (frame !== null) {
    frame.style.height = getComputedStyle(frame).height
    area.style.alignSelf = 'start'
  }
  // The text is measured at the field's own row height (`rows` is one), where a draft of several lines overflows and a
  // classic scroll bar takes its room. The count is shown only where the field then shows fewer lines than the
  // draft holds (the mark), and there the field overflows at its final height too: the scroll bar's room is the same in
  // the measure and in the short form while the mark stands, it does not come and go, and the count is that of the
  // column that stands. Where the draft is whole in the field no count is shown.
  area.style.height = 'auto'
  // The field's height follows its value alone. An empty field is one line high whatever its hint says:
  // the engine counts the hint's lines into the scroll height, and a hint that wraps would make the field
  // as high as the hint.
  const taken = area.value === '' ? line + inner : area.scrollHeight
  const content = taken + (parseFloat(style.borderTopWidth) || 0) + (parseFloat(style.borderBottomWidth) || 0)
  const wanted = most === null ? content : Math.min(content, most * line + above + below)
  area.style.height = `${String(wanted)}px`
  if (frame !== null) {
    area.style.alignSelf = alignment
    // The field takes its height here, in the frame that still holds the old one, and the pane does not change. The frame
    // is then given the field's used height, which is `wanted` unless the style's own least or most height says otherwise.
    // A field with no box leaves the frame as it was.
    const used = parseFloat(getComputedStyle(area).height)
    frame.style.height = used > 0 ? `${String(used)}px` : height
  }
  const shown = area.clientHeight
  const stride = revealFieldCaret(area, lineEnd, style)
  const lines = Math.max(1, Math.round((taken - inner) / stride))
  return { lines, whole: taken <= shown + 1 }
}

/** Keep the active end of the selection visible without changing the field's size. */
export function revealFieldCaret(
  area: HTMLTextAreaElement,
  lineEnd: number | null,
  style = getComputedStyle(area)
): number {
  const line = parseFloat(style.lineHeight)
  if (!(line > 0)) return 0
  const shown = area.clientHeight
  const stride = area.value === '' ? line : rowHeight(area, style, line)
  const caret = area.selectionDirection === 'forward' ? area.selectionEnd : area.selectionStart
  if (area.value !== '' && caret === area.value.length && area.ownerDocument.activeElement === area) {
    // At the end the field already knows where the caret is. A copy can wrap
    // differently and leave several lines below the visible part of the draft.
    const end = area.scrollHeight - shown
    if (area.scrollTop < end) area.scrollTop = end
  } else {
    const upstream = caret === lineEnd && caret > 0 && area.selectionStart === area.selectionEnd &&
      area.value[caret - 1] !== '\n' && area.ownerDocument.activeElement === area
    const top = caretTop(area, style, upstream ? caret - 1 : caret, stride) + (parseFloat(style.paddingTop) || 0)
    const bottom = top + line + (parseFloat(style.paddingBottom) || 0)
    if (bottom > area.scrollTop + shown) area.scrollTop = bottom - shown
    else if (top < area.scrollTop) area.scrollTop = Math.max(0, top - (parseFloat(style.paddingTop) || 0))
  }
  return stride
}
