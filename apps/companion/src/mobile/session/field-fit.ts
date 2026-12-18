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
// Only a tap above the next glyph or a key that moves to the line's end selects the earlier line.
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

/**
 * Whether a key press moves the caret to the end of its line: End, and on a Mac Command with Right Arrow,
 * where End moves no caret. The arrow with Shift, Option or Control makes another move.
 */
export function movesToLineEnd(
  event: Pick<KeyboardEvent, 'key' | 'metaKey' | 'ctrlKey' | 'altKey' | 'shiftKey'>
): boolean {
  return (
    event.key === 'End' ||
    (event.key === 'ArrowRight' && event.metaKey && !event.ctrlKey && !event.altKey && !event.shiftKey)
  )
}

/**
 * Says where the caret of `area` stands once the engine has moved it for a key press. The move is the key's
 * default action and runs after the page's key handlers, so the caret is read in the next task. The key's release
 * cannot be the moment: a Mac sends no keyup for a key released while Command is down. The caret is left unsaid
 * where the text has changed, the field has lost the focus or the selection is a range.
 */
export function readCaretAfterKey(area: HTMLTextAreaElement, say: (offset: number) => void): void {
  const value = area.value
  setTimeout(() => {
    if (area.ownerDocument.activeElement !== area || area.value !== value) return
    if (area.selectionStart === area.selectionEnd) say(area.selectionStart)
  }, 0)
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
 * Gives the field's frame a height of its own, or none (`''`). A frame that already has the height is not written to, so
 * that a fit that changes nothing leaves the frame's style as it was. The field's height is a length of its own and does
 * not follow the frame's, so a write to the frame never changes the field's size.
 */
function setFrameHeight(frame: HTMLElement, value: string): void {
  if (frame.style.height === value) return
  if (value === '') frame.style.removeProperty('height')
  else frame.style.setProperty('height', value)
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
  // The frame holds its height through the whole fit. The measure makes the field one row high, and a frame that followed
  // it would shrink and the pane would grow, and a browser clamps the pane's scroll position when the pane grows. Where
  // the fit ends with a field taller than it was at the measure the frame also keeps the field's used height afterwards.
  // That second hold answers what WebKit has been seen to do when a draft grows a line: it puts the pane back at its
  // earlier end, and the stream stops following. The cause of that is not found. The hold keeps the frame, and so the
  // pane, from changing height in a fit, and only the pane's cases in WebKit can show that it is enough. A field no
  // taller than at the measure has nothing to hold: the frame is given back to auto and follows it.
  const frame = area.closest<HTMLElement>('.ms-field')
  const height = frame?.style.height ?? ''
  const alignment = area.style.alignSelf
  if (frame !== null) {
    // A frame that is held already stands at the height to keep through the measure.
    if (height === '') setFrameHeight(frame, getComputedStyle(frame).height)
    area.style.alignSelf = 'start'
  }
  // The text is measured at the field's own row height (`rows` is one), where a draft of several lines overflows and a
  // classic scroll bar takes its room. The count is shown only where the field then shows fewer lines than the
  // draft holds (the mark), and there the field overflows at its final height too: the scroll bar's room is the same in
  // the measure and in the short form while the mark stands, it does not come and go, and the count is that of the
  // column that stands. Where the draft is whole in the field no count is shown.
  area.style.height = 'auto'
  // The field's height at the measure: its one row, or the least height its style gives it. This is what the end of the fit
  // compares the field's used height with. (A field with no box reads as `auto`, which is not a number.)
  const measured = frame === null ? 0 : parseFloat(getComputedStyle(area).height)
  // The field's height follows its value alone. An empty field is one line high whatever its hint says:
  // the engine counts the hint's lines into the scroll height, and a hint that wraps would make the field
  // as high as the hint.
  const taken = area.value === '' ? line + inner : area.scrollHeight
  const content = taken + (parseFloat(style.borderTopWidth) || 0) + (parseFloat(style.borderBottomWidth) || 0)
  const wanted = most === null ? content : Math.min(content, most * line + above + below)
  area.style.height = `${String(wanted)}px`
  if (frame !== null) {
    area.style.alignSelf = alignment
    // The field takes its height here, in the frame that still holds the old one, and the pane does not change. The field's
    // used height is `wanted` unless the style's own least or most height says otherwise. A field more than a pixel taller
    // than it was at the measure (the engines' rounding of a line is less) is held: the frame is given the used height and
    // keeps it until the next fit. Any other field, and a field with no box, has the frame given back to auto, where the
    // frame is as high as the field is.
    const used = parseFloat(getComputedStyle(area).height)
    setFrameHeight(frame, used - measured > 1 ? `${String(used)}px` : '')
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
