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
  const height = copy.scrollHeight / sampleRows
  copy.remove()
  if (height <= 0) return line
  rowSizes.set(area, { line, size, height })
  return height
}

/** The distance from the top of `area`'s text to the top of the line that holds its caret. */
function caretTop(area: HTMLTextAreaElement, style: CSSStyleDeclaration): number {
  const copy = document.createElement('div')
  copyTextStyle(copy, style)
  const sides = (parseFloat(style.paddingLeft) || 0) + (parseFloat(style.paddingRight) || 0)
  copy.style.position = 'absolute'
  copy.style.visibility = 'hidden'
  copy.style.left = '-9999px'
  copy.style.top = '0'
  copy.style.boxSizing = 'content-box'
  copy.style.width = `${String(Math.max(0, area.clientWidth - sides))}px`
  copy.appendChild(document.createTextNode(area.value.slice(0, area.selectionStart)))
  const mark = document.createElement('span')
  mark.textContent = '​'
  copy.appendChild(mark)
  area.ownerDocument.body.appendChild(copy)
  const top = mark.offsetTop
  copy.remove()
  return top
}

/**
 * Sizes `area` to its text, to at most `most` lines, or as far as its style allows where `most` is
 * null, and scrolls it so that the line of its caret stands inside it. Says how many lines the text
 * takes and whether the field shows them all; a page with no layout says nothing.
 */
export function fitField(area: HTMLTextAreaElement, most: number | null): Fit | null {
  const style = getComputedStyle(area)
  const line = parseFloat(style.lineHeight)
  if (!(line > 0)) return null
  const above = (parseFloat(style.paddingTop) || 0) + (parseFloat(style.borderTopWidth) || 0)
  const below = (parseFloat(style.paddingBottom) || 0) + (parseFloat(style.borderBottomWidth) || 0)
  const inner = (parseFloat(style.paddingTop) || 0) + (parseFloat(style.paddingBottom) || 0)
  // Keep the frame at its current height during the one-row measurement. Otherwise the pane
  // briefly grows, the browser clamps its scroll position and the stream stops following.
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
    frame.style.height = height
    area.style.alignSelf = alignment
  }
  const shown = area.clientHeight
  if (area.value !== '' && area.selectionStart === area.value.length && area.ownerDocument.activeElement === area) {
    // At the end the field already knows where the caret is. A copy can wrap
    // differently and leave several lines below the visible part of the draft.
    const end = area.scrollHeight - shown
    if (area.scrollTop < end) area.scrollTop = end
  } else {
    const top = caretTop(area, style) + (parseFloat(style.paddingTop) || 0)
    const bottom = top + line + (parseFloat(style.paddingBottom) || 0)
    if (bottom > area.scrollTop + shown) area.scrollTop = bottom - shown
    else if (top < area.scrollTop) area.scrollTop = Math.max(0, top - (parseFloat(style.paddingTop) || 0))
  }
  const lines = area.value === '' ? 1 : Math.max(1, Math.round((taken - inner) / rowHeight(area, style, line)))
  return { lines, whole: taken <= shown + 1 }
}
