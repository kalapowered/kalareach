/**
 * A software keyboard over the page, as a phone presents one.
 *
 * The visual viewport loses the keyboard's height and says so, and the page measures the keyboard
 * from it (`--keyboard`, written by `useKeyboardInset`). The measure is not written from here: the
 * page writes it again at every event of the visual viewport, from the viewport as it finds it, and
 * WebKit sends one such event soon after a page loads. A value written by hand just ahead of that
 * event was measured away to no keyboard, and the field stood under a keyboard that was no longer
 * there. A viewport that holds the keyboard is measured as holding it by every event after.
 *
 * A phone shows a keyboard while a text field has the focus and takes it away when none has: the
 * stand-in does the same. It comes up when a text field takes the focus (at once, when one has it
 * as the stand-in is set), stays while the focus goes from one text field to another, and goes when
 * the focus goes to anything else or is lost, after the time a phone's keyboard takes to leave
 * (`KEYBOARD_FALL_MS`). It never stands while no text field has the focus once that time has passed.
 */

import { expect, type Locator, type Page } from '@playwright/test'

/** Android reserves the keyboard outside the page and reports visibility separately. */
export async function androidWindow(page: Page, height: number, visible: boolean): Promise<void> {
  await page.setViewportSize({ width: 320, height })
  await page.evaluate((up) => {
    document.documentElement.toggleAttribute('data-native-ime', up)
  }, visible)
  await expect.poll(() => page.evaluate(() => [
    window.innerHeight,
    window.visualViewport?.height,
    document.documentElement.style.getPropertyValue('--keyboard')
  ])).toEqual([height, height, '0px'])
}

/**
 * What a phone's keyboard takes to leave once the focus has left a text field: about a quarter of a
 * second. The page learns that the keyboard has gone only when it has, which is after a press that
 * took the focus has ended; a stand-in that fell in the press's own task would carry the control from
 * under the pointer before the press ended, which no phone does. The one value of the stand-in: no
 * case sets its own. A keyboard comes up at once.
 */
export const KEYBOARD_FALL_MS = 250

/**
 * Sets the stand-in for a software keyboard that covers the bottom `inset` pixels of the screen
 * while a text field has the focus. An `inset` of 0 takes the stand-in away.
 */
export async function keyboard(page: Page, inset: number): Promise<void> {
  await page.evaluate(
    ([covered, fall]) => {
      const viewport = window.visualViewport
      if (viewport === null) throw new Error('the page has no visual viewport')
      const held = window as typeof window & { standInKeyboardOff?: () => void }
      held.standInKeyboardOff?.()
      let up = false
      let falling: number | null = null
      Object.defineProperty(viewport, 'height', {
        configurable: true,
        get: () => window.innerHeight - (up ? covered : 0)
      })
      const takesText = (node: Element | null): boolean =>
        node instanceof HTMLTextAreaElement ||
        (node instanceof HTMLInputElement &&
          /^(text|search|email|url|tel|password|number)$/.test(node.type)) ||
        (node instanceof HTMLElement && node.isContentEditable)
      const holdsText = (): boolean => covered > 0 && takesText(document.activeElement)
      const set = (now: boolean): void => {
        if (now === up) return
        up = now
        viewport.dispatchEvent(new Event('resize'))
      }
      // The focus is read once the engine has moved it: a focus that leaves one field for another
      // does not lower the keyboard, and one that leaves a field lowers it once the fall has passed,
      // unless a field has the focus again by then.
      const follow = (): void => {
        if (holdsText()) {
          if (falling !== null) window.clearTimeout(falling)
          falling = null
          set(true)
          return
        }
        if (!up || falling !== null) return
        falling = window.setTimeout(() => {
          falling = null
          if (!holdsText()) set(false)
        }, fall)
      }
      const later = (): void => {
        window.setTimeout(follow, 0)
      }
      document.addEventListener('focusin', later, true)
      document.addEventListener('focusout', later, true)
      held.standInKeyboardOff = () => {
        document.removeEventListener('focusin', later, true)
        document.removeEventListener('focusout', later, true)
        if (falling !== null) window.clearTimeout(falling)
        falling = null
      }
      up = holdsText()
      viewport.dispatchEvent(new Event('resize'))
    },
    [inset, KEYBOARD_FALL_MS] as const
  )
}

/** Waits until the stand-in keyboard is down: the visual viewport has the height of the window. */
export async function expectKeyboardDown(page: Page, message: string): Promise<void> {
  await expect
    .poll(
      () =>
        page.evaluate(
          () => window.visualViewport !== null && Math.abs(window.visualViewport.height - window.innerHeight) < 0.5
        ),
      { message }
    )
    .toBe(true)
}

/**
 * Waits out the time the session takes to work out where its field rests after a change of the
 * keyboard (`SETTLE_MS`, 150 ms, in the session's view): a scroll made before that is undone when the
 * field is put on the keyboard's edge again.
 */
export async function settled(page: Page): Promise<void> {
  await page.evaluate(
    () =>
      new Promise<void>((resolve) => {
        const until = performance.now() + 300
        const frame = () => {
          if (performance.now() >= until) resolve()
          else requestAnimationFrame(frame)
        }
        requestAnimationFrame(frame)
      })
  )
}

/** What a person sees of one control once the page is scrolled to it above a keyboard. */
export interface Sighting {
  /**
   * Pixels of the control that lie outside the screen above the keyboard, or outside a box that clips it
   * (the ancestors on the control's containing-block chain: a fixed element is placed against the screen).
   */
  readonly lacking: number
  /** Whether a hit test at the control's centre finds the control or something inside it. */
  readonly found: boolean
  /** Where the control's centre lies, from the top of the screen. */
  readonly centre: number
  /** The control's height. */
  readonly height: number
  /** The height of the room the page shows above the keyboard: from the foot of what stands over the page to the keyboard. */
  readonly room: number
}

/**
 * Scrolls the page as a finger does, until `control` lies in the middle of the room that the page shows
 * above a keyboard that covers `inset` pixels of the screen (from the top of its scrolling area, under
 * the bar, to the keyboard), and reports what is then seen of it. The page's own scroll to a control
 * centres it in the whole window, which a keyboard covers the foot of and a bar the top of.
 */
export async function bringAboveKeyboard(control: Locator, inset: number): Promise<Sighting> {
  await settled(control.page())
  return control.evaluate((node, covered) => {
    const keyboardTop = window.innerHeight - covered
    node.scrollIntoView({ block: 'center' })
    let scroller: Element | null = node.parentElement
    while (scroller !== null) {
      const style = getComputedStyle(scroller)
      if (/^(auto|scroll)$/.test(style.overflowY) && scroller.scrollHeight > scroller.clientHeight) break
      scroller = scroller.parentElement
    }
    const shown = (scroller ?? document.scrollingElement)?.getBoundingClientRect()
    const roomTop = Math.max(0, shown?.top ?? 0)
    const roomBottom = Math.min(keyboardTop, shown?.bottom ?? keyboardTop)
    const first = node.getBoundingClientRect()
    // A whole number of pixels: an engine may report a place with a part of a pixel twice, cut down at once and
    // rounded a frame later, and a case that reads the place in between would see it move.
    ;(scroller ?? document.scrollingElement)?.scrollBy(0, Math.round(first.top + first.height / 2 - (roomTop + roomBottom) / 2))
    const box = node.getBoundingClientRect()
    let top = 0
    let bottom = keyboardTop
    let left = 0
    let right = window.innerWidth
    // An ancestor clips an element only on its containing-block chain: from a fixed element the chain goes on at the nearest ancestor that makes a containing block for fixed elements, or ends at the screen; from an absolute one, at the nearest positioned ancestor.
    const makesBlock = (style: CSSStyleDeclaration) =>
      ['transform', 'translate', 'rotate', 'scale', 'perspective', 'filter', 'backdrop-filter', '-webkit-backdrop-filter']
        .some((name) => !['', 'none'].includes(style.getPropertyValue(name))) ||
      /layout|paint|strict|content/.test(style.getPropertyValue('contain')) ||
      /transform|translate|rotate|scale|perspective|filter/.test(style.getPropertyValue('will-change')) ||
      style.getPropertyValue('content-visibility') === 'auto'
    const containing = (inner: Element): Element | null => {
      const kind = getComputedStyle(inner).position
      let up = inner.parentElement
      while (up !== null && (kind === 'fixed' || kind === 'absolute')) {
        const style = getComputedStyle(up)
        if (makesBlock(style) || (kind === 'absolute' && style.position !== 'static')) break
        up = up.parentElement
      }
      return up
    }
    for (let around = containing(node); around !== null; around = containing(around)) {
      const style = getComputedStyle(around)
      if (style.overflowY === 'visible' && style.overflowX === 'visible') continue
      const clip = around.getBoundingClientRect()
      top = Math.max(top, clip.top)
      bottom = Math.min(bottom, clip.bottom)
      left = Math.max(left, clip.left)
      right = Math.min(right, clip.right)
    }
    const lacking =
      Math.max(0, top - box.top) +
      Math.max(0, box.bottom - bottom) +
      Math.max(0, left - box.left) +
      Math.max(0, box.right - right)
    const centre = box.top + box.height / 2
    const hit = document.elementFromPoint(box.left + box.width / 2, centre)
    return {
      lacking: Math.round(lacking * 10) / 10,
      found: hit !== null && (hit === node || node.contains(hit)),
      centre,
      height: Math.round(box.height * 10) / 10,
      room: Math.round((roomBottom - roomTop) * 10) / 10
    }
  }, inset)
}

/** Where the line of a text field that holds the caret lies, and the part of the field that shows. */
export interface CaretLine {
  readonly top: number
  readonly bottom: number
  readonly fieldTop: number
  readonly fieldBottom: number
}

/**
 * Measures the line of `field` that holds its caret, from the screen's top edge: the text before the
 * caret is laid out again in a copy of the field's width and type, and the copy's last line is the
 * caret's. The field's own scroll is taken off, so a line the field has scrolled away reads outside it.
 *
 * The copy is not the field. Where the two break a line differently (WebKit with a web face at a large
 * text size does), the copy puts the caret's line a line too low, and the reading says a line is out of
 * view that a person sees. A caret at the end of the text is therefore read from the field itself
 * (`fieldReading`); this measure serves a caret that stands elsewhere, and its limit stands with it.
 */
export async function caretLine(field: Locator): Promise<CaretLine> {
  return field.evaluate((node) => {
    const area = node as HTMLTextAreaElement
    const style = getComputedStyle(area)
    const pad = (name: string): number => parseFloat(style.getPropertyValue(name)) || 0
    const copy = document.createElement('div')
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
    copy.style.position = 'absolute'
    copy.style.visibility = 'hidden'
    copy.style.left = '-9999px'
    copy.style.top = '0'
    copy.style.boxSizing = 'content-box'
    copy.style.width = `${String(area.clientWidth - pad('padding-left') - pad('padding-right'))}px`
    copy.appendChild(document.createTextNode(area.value.slice(0, area.selectionStart)))
    const mark = document.createElement('span')
    mark.textContent = '​'
    copy.appendChild(mark)
    document.body.appendChild(copy)
    const lineTop = mark.offsetTop
    const lineHeight = mark.getBoundingClientRect().height
    copy.remove()
    const box = area.getBoundingClientRect()
    const inner = box.top + area.clientTop
    const top = inner + pad('padding-top') + lineTop - area.scrollTop
    return {
      top,
      bottom: top + lineHeight,
      fieldTop: inner,
      fieldBottom: inner + area.clientHeight
    }
  })
}

/** What a person sees of a text field whose caret stands at the end of its text: how far it has scrolled and where its box lies. */
export interface FieldReading {
  /** Whether the caret stands at the end of the text with nothing selected. */
  readonly atEnd: boolean
  /** Pixels of text the field has still to scroll to show its last line: none where it is at its end or has nothing to scroll. */
  readonly toEnd: number
  /** How far the field has scrolled, and the most it can scroll. */
  readonly scrolled: number
  readonly scrollRange: number
  /** The field's box, from the screen's top edge. */
  readonly top: number
  readonly bottom: number
  /** Where the top bar ends, or 0 where no bar is drawn. */
  readonly barFoot: number
}

/** Reads `field` as it stands: where the caret is, how far the field has scrolled and where its box lies. */
export async function fieldReading(field: Locator): Promise<FieldReading> {
  return field.evaluate((node) => {
    const area = node as HTMLTextAreaElement
    const box = area.getBoundingClientRect()
    const scrollRange = Math.max(0, area.scrollHeight - area.clientHeight)
    return {
      atEnd: area.selectionStart === area.selectionEnd && area.selectionEnd === area.value.length,
      toEnd: Math.max(0, scrollRange - area.scrollTop),
      scrolled: area.scrollTop,
      scrollRange,
      top: box.top,
      bottom: box.bottom,
      barFoot: document.querySelector('.m-topbar')?.getBoundingClientRect().bottom ?? 0
    }
  })
}

/** A pixel count for a failure message, to a tenth. */
function tenths(value: number): string {
  return String(Math.round(value * 10) / 10)
}

/**
 * Waits until the line of `field` that holds the caret is in view above a keyboard that covers `covered`
 * pixels (the layout may take a moment to settle after the keyboard comes up), and where it never is,
 * fails with the numbers of what was read.
 *
 * With the caret at the end of the text the field itself is read, as a person sees it: the field has
 * scrolled to its end, to within a pixel, so that the last line is the one that shows, and its box lies
 * whole above the keyboard and below the top bar. With the caret elsewhere the line is read from a copy
 * of the field (`caretLine`) and must stand inside the field and above the keyboard.
 */
export async function expectCaretInView(field: Locator, covered: number): Promise<void> {
  await settled(field.page())
  let last = 'no reading'
  try {
    await expect
      .poll(
        async () => {
          const screen = await field.page().evaluate(() => window.innerHeight)
          const seen = await fieldReading(field)
          if (seen.atEnd) {
            last = `caret at the end of the text, field scrolled ${tenths(seen.scrolled)} of ${tenths(seen.scrollRange)}, field ${tenths(seen.top)} to ${tenths(seen.bottom)}, top bar ends ${tenths(seen.barFoot)}, keyboard from ${String(screen - covered)}`
            return (
              (seen.toEnd > 1 ? seen.toEnd : 0) +
              Math.max(0, seen.barFoot - seen.top) +
              Math.max(0, seen.bottom - (screen - covered))
            )
          }
          const line = await caretLine(field)
          last = `line ${String(Math.round(line.top))} to ${String(Math.round(line.bottom))}, field ${String(Math.round(line.fieldTop))} to ${String(Math.round(line.fieldBottom))}, keyboard from ${String(screen - covered)}`
          return (
            Math.max(0, line.fieldTop - line.top) +
            Math.max(0, line.bottom - line.fieldBottom) +
            Math.max(0, -line.top) +
            Math.max(0, line.bottom - (screen - covered))
          )
        },
        { timeout: 4_000 }
      )
      .toBeLessThanOrEqual(0.5)
  } catch (error) {
    throw new Error(`the line that holds the caret is not in view above the keyboard: ${last}`, { cause: error })
  }
}
